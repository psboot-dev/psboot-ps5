//! Start Linux: ps5-linux-loader, sent to the ELF loader, then what Linux starts with, on the same connection.
use crate::config::{ELF_LOADER, RETRY_WAIT, TRIES};
use crate::settings::data_dir;
use crate::{data_dir_boot, disk, handoff, log, ps5os, registry, site};
use ps5_platform::{BZIMAGE, CMDLINE_TXT, DEFAULT_CMDLINE, DEFAULT_VRAM, INITRD, SHIM, UKI, VRAM_TXT};
use serde::Deserialize;
use sha2::Digest;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The loader from PSBOOT_LOADER at build time, zstd-compressed; empty: downloaded from the site.
const LOADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ps5-linux-loader.elf.zst"));

/// Where the boot files come from for one start: in the loader's order (a USB drive's first), or as picked.
#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    #[serde(rename = "")]
    Order,
    Usb,
    DataDir,
}

/// What the patched loader reads after itself (payload/loader/handoff.patch): this header, the kernel, the initrd.
const MAGIC: &[u8; 8] = b"PSBPS5-1";
const CMDLINE_MAX: usize = 2048;
const KERNEL_MAX: usize = 64 << 20;
const INITRD_MAX: usize = 512 << 20;

/// The kernel and initrd the loader starts from `dir`: psboot's shim and the UKI, else bzImage with the UKI or
/// initrd.img beside it.
fn boot_files(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let file = |f: &str| Some(dir.join(f)).filter(|p| p.is_file());
    if let (Some(shim), Some(uki)) = (file(SHIM), file(UKI)) {
        return Some((shim, uki));
    }
    Some((file(BZIMAGE)?, file(UKI).or_else(|| file(INITRD))?))
}

/// VRAM the patched loader accepts: whole 16 MiB, as the GPU's frame buffer registers count it, up to VRAM_MAX.
const VRAM_STEP: u64 = 16 << 20;
const VRAM_MAX: u64 = 8 << 30;

/// vram.txt: a size in hex, as upstream reads it; without one, or with a size the loader refuses, the default.
fn vram(dir: &Path) -> u64 {
    let Ok(text) = std::fs::read_to_string(dir.join(VRAM_TXT)) else { return DEFAULT_VRAM };
    let hex = text.trim_start();
    let hex = hex.strip_prefix("0x").or_else(|| hex.strip_prefix("0X")).unwrap_or(hex);
    let end = hex.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(hex.len());
    match u64::from_str_radix(&hex[..end], 16) {
        Ok(v) if v != 0 && v <= VRAM_MAX && v % VRAM_STEP == 0 => v,
        _ => {
            log(&format!("{VRAM_TXT}: {} is not a multiple of 16 MiB up to 8 GiB in hex: the default", text.trim()));
            DEFAULT_VRAM
        }
    }
}

/// cmdline.txt's first line, else the default, with `once` after it.
fn cmdline(dir: &Path, once: &str) -> String {
    let text = std::fs::read(dir.join(CMDLINE_TXT)).map(|b| String::from_utf8_lossy(&b).into_owned());
    let line = text.map_or_else(|_| DEFAULT_CMDLINE.to_string(), |t| ps5_platform::cmdline::line(&t).to_string());
    [line.as_str(), once].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ")
}

/// What follows the loader on the connection.
struct Handoff {
    header: Vec<u8>,
    kernel: Vec<u8>,
    initrd: Vec<u8>,
}

impl Handoff {
    /// From the boot files in `dir`, with `cpio` in front of the initrd and `once` after the kernel arguments.
    fn new(dir: &Path, cpio: &[u8], once: &str) -> Result<Self, String> {
        let (k, i) = boot_files(dir).ok_or_else(|| format!("no boot files in {}", dir.display()))?;
        let read = |p: &Path| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
        let (kernel, initrd) = (read(&k)?, read(&i)?);
        let h = Self::of(kernel, cpio, &initrd, &cmdline(dir, once), vram(dir))?;
        log(&format!("boot files: {} and {}", k.display(), i.display()));
        Ok(h)
    }

    /// From the bytes: `kernel`, `cpio` and `initrd` as the initrd, and the kernel arguments and VRAM, if the loader
    /// takes them.
    fn of(kernel: Vec<u8>, cpio: &[u8], initrd: &[u8], cmdline: &str, vram: u64) -> Result<Self, String> {
        if kernel.is_empty() || kernel.len() > KERNEL_MAX {
            return Err(format!("the kernel: {} bytes, more than the loader takes or none", kernel.len()));
        }
        let size = cpio.len() + initrd.len();
        if initrd.is_empty() || size > INITRD_MAX {
            return Err(format!("the initrd: {size} bytes, more than the loader takes or none"));
        }
        if cmdline.len() >= CMDLINE_MAX || cmdline.contains('\0') {
            return Err(format!("the kernel arguments do not fit the loader ({} bytes)", cmdline.len()));
        }
        let initrd = [cpio, initrd].concat();
        let mut header = MAGIC.to_vec();
        for n in [kernel.len() as u64, initrd.len() as u64, vram] {
            header.extend(n.to_le_bytes());
        }
        header.extend(cmdline.as_bytes());
        header.resize(MAGIC.len() + 3 * 8 + CMDLINE_MAX, 0);
        Ok(Handoff { header, kernel, initrd })
    }

    /// All but the last byte, then `before_last`, then that byte. The loader only reads until it has the last byte;
    /// when it gave up before, a write here fails and `before_last` is not run.
    fn send(&self, to: &mut impl Write, before_last: impl FnOnce()) -> std::io::Result<()> {
        to.write_all(&self.header)?;
        to.write_all(&self.kernel)?;
        let (rest, last) = self.initrd.split_at(self.initrd.len().saturating_sub(1));
        to.write_all(rest)?;
        before_last();
        to.write_all(last)
    }
}

/// How much of `elf` the ELF loader reads before the connection becomes the loader's stdin: up to the end of
/// its section headers or its last section, whichever is further.
fn elf_len(elf: &[u8]) -> Option<usize> {
    let at = |o: usize, n: usize| -> Option<u64> {
        let b = elf.get(o..o.checked_add(n)?)?;
        Some(b.iter().rev().fold(0, |v, &c| v << 8 | c as u64))
    };
    let (shoff, shnum) = (at(0x28, 8)? as usize, at(0x3c, 2)? as usize);
    let mut end = shoff.checked_add(shnum * 64)?;
    for i in 0..shnum {
        let sh = shoff + i * 64;
        if at(sh + 4, 4)? != 8 {
            end = end.max(at(sh + 0x18, 8)?.checked_add(at(sh + 0x20, 8)?)? as usize);
        }
    }
    (end <= elf.len()).then_some(end)
}

/// The sha256 of the loader on the site, from the build that published it.
fn pinned() -> Option<String> {
    option_env!("PSBOOT_LOADER_SHA256").map(str::to_string).or_else(|| registry::test_hook("PSBOOT_LOADER_SHA256"))
}

/// The loader from the site, if it is the one this payload was built with.
fn download() -> Result<Vec<u8>, String> {
    let want = pinned().ok_or("this payload has no ps5-linux-loader built in, nor its sha256 to check a download")?;
    let elf = registry::get_bytes(&site("ps5-linux-loader.elf"))?;
    let got = format!("{:x}", sha2::Sha256::digest(&elf));
    if got != want {
        return Err(format!(
            "the downloaded ps5-linux-loader is not the one this payload was built for (sha256 {got})"
        ));
    }
    Ok(elf)
}

fn loader() -> Result<Vec<u8>, String> {
    let elf = if LOADER.is_empty() {
        download()?
    } else {
        let mut elf = vec![];
        ruzstd::decoding::StreamingDecoder::new(LOADER)
            .map_err(|e| e.to_string())
            .and_then(|mut d| std::io::Read::read_to_end(&mut d, &mut elf).map_err(|e| e.to_string()))
            .map_err(|e| format!("the built-in loader: {e}"))?;
        elf
    };
    if !elf.starts_with(b"\x7fELF") {
        return Err("ps5-linux-loader is not an ELF file".into());
    }
    Ok(elf)
}

fn elf_loader() -> Result<TcpStream, String> {
    let at = registry::test_hook("PSBOOT_ELF_LOADER").unwrap_or_else(|| ELF_LOADER.to_string());
    for _ in 0..TRIES {
        match TcpStream::connect(&at) {
            Ok(s) => return Ok(s),
            Err(_) => std::thread::sleep(RETRY_WAIT),
        }
    }
    Err(format!("no ELF loader at {at}"))
}

/// Starts Linux with `once` after the kernel arguments, from the boot files `source` picks.
pub fn start(once: &str, source: Source) -> Result<(), String> {
    let (boot, from_data_dir) = match (source, disk::fat_dir()) {
        (Source::Usb, None) => return Err("no USB drive with boot files".into()),
        (Source::DataDir, _) | (_, None) => (data_dir(), true),
        (_, Some(d)) => (d, false),
    };
    if from_data_dir && let Err(e) = data_dir_boot::refresh_settings() {
        log(&format!("installer settings left as they were: {e}"));
    }
    // Stage-1 cannot tell a start from /data by itself.
    let once = &if from_data_dir { ps5_platform::arg::from_data_dir(once) } else { once.to_string() };
    if !once.is_empty() {
        log(&format!("for this start: {once}"));
    }
    send(&boot, from_data_dir, |cpio| Handoff::new(&boot, cpio, once))
}

/// Starts Linux with the installer for a USB drive, from memory: U-Boot `shim`, then `installer` as its initrd, with
/// the default kernel arguments. The firmware is dumped into data_dir, as for a start from there.
pub fn start_installer(shim: Vec<u8>, installer: &[u8]) -> Result<(), String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    send(&dir, true, |cpio| {
        let h = Handoff::of(shim, cpio, installer, DEFAULT_CMDLINE, DEFAULT_VRAM)?;
        log("boot files: U-Boot and the installer, from memory");
        Ok(h)
    })
}

/// The loader, then what `make` makes of the archive for Linux, the firmware dumped into `dir` and read from
/// there (`from_data_dir`: its Wi-Fi firmware too, as Linux cannot read /data).
fn send(dir: &Path, from_data_dir: bool, make: impl FnOnce(&[u8]) -> Result<Handoff, String>) -> Result<(), String> {
    let elf = loader()?;
    let elf = &elf[..elf_len(&elf).ok_or("ps5-linux-loader is not a whole ELF file")?];
    ps5os::dump(dir);
    // The pairings go in memory: none in a file, where loaders before this one put them.
    for d in disk::fat_dir().into_iter().chain([data_dir()]) {
        let _ = std::fs::remove_file(d.join(handoff::BT_SYNC));
    }
    let handoff = make(&handoff::archive(dir, from_data_dir)?)?;
    let mut sock = elf_loader()?;
    let out = sock.try_clone().map_err(|e| format!("the ELF loader's connection: {e}"))?;
    sock.write_all(elf).map_err(|e| format!("send: {e}"))?;
    let busy = Arc::new(AtomicBool::new(false));
    let m2_busy = busy.clone();
    // The ELF loader hands the connection to the loader as its stdin and stdout, and closes it when the loader ends.
    // Whether it said it goes to rest mode, and its last line.
    let output = std::thread::spawn(move || {
        let (mut rest, mut last) = (false, String::new());
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let line = line.trim_end();
            log(&format!("loader: {line}"));
            // "Going to rest mode in 5 seconds": once more if the M.2 was busy.
            if line.contains("rest mode") {
                rest = true;
                if m2_busy.load(Ordering::Relaxed) {
                    ps5os::unmount_m2();
                }
            }
            if !line.is_empty() {
                last = line.to_string();
            }
        }
        (rest, last)
    });
    // The M.2 SSD's volumes stay mounted until the loader has the boot files: a start that fails before leaves them
    // to PS5 OS.
    let unmount = || busy.store(!ps5os::unmount_m2(), Ordering::Relaxed);
    handoff.send(&mut sock, unmount).map_err(|e| format!("the boot files to the loader: {e}"))?;
    log("ps5-linux-loader has the boot files; Linux starts once the PS5 is in rest mode");
    // The job runs until the loader ends, so that nothing else starts meanwhile.
    let (rest, last) = output.join().map_err(|_| "the loader's output could not be read")?;
    if rest {
        return Ok(());
    }
    let said = if last.is_empty() { "nothing".to_string() } else { format!("\"{last}\"") };
    Err(format!(
        "ps5-linux-loader ended without rest mode, its last line {said}; the M.2 SSD stays unmounted until the PS5 \
         restarts"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_matches_the_loader() {
        let patch = include_str!("../loader/handoff.patch");
        assert!(patch.contains(&format!("\"{}\"", std::str::from_utf8(MAGIC).unwrap())));
        assert!(patch.contains(&format!("char cmdline[{CMDLINE_MAX}];")));
        assert!(patch.contains(&format!("h.bzimage_size > ({}u << 20)", KERNEL_MAX >> 20)));
        assert!(patch.contains(&format!("h.initrd_size > ({}u << 20)", INITRD_MAX >> 20)));
        assert!(patch.contains(&format!("h.vram_size > ({}ull << 30)", VRAM_MAX >> 30)));
        assert!(patch.contains(&format!("(h.vram_size & (({}u << 20) - 1))", VRAM_STEP >> 20)));
    }

    /// The folders the loader looks in for boot files, as far as the patch's context shows them: USB_DIRS's order.
    #[test]
    fn usb_dirs_as_the_loader_has_them() {
        let patch = include_str!("../loader/handoff.patch");
        let list = patch.split_once("const char *file_paths[] = {\n").unwrap().1;
        let lines = list.lines().take_while(|l| l.starts_with(' ') && l.contains('"'));
        let dirs: Vec<&str> = lines.flat_map(|l| l.split('"').skip(1).step_by(2)).collect();
        assert!(dirs.len() >= 4 && crate::config::USB_DIRS.starts_with(&dirs), "{dirs:?}");
    }

    /// Takes `room` bytes, then fails as a closed connection does.
    struct Conn<'a>(&'a std::cell::Cell<usize>, usize);

    impl Write for Conn<'_> {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.0.get() + b.len() > self.1 {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            self.0.set(self.0.get() + b.len());
            Ok(b.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// `before_last` runs once all but the last byte is written, and not when the connection closed before.
    #[test]
    fn before_the_last_byte() {
        let h = Handoff { header: vec![1; 8], kernel: vec![2; 8], initrd: vec![3; 8] };
        let (sent, at) = (std::cell::Cell::new(0), std::cell::Cell::new(None));
        h.send(&mut Conn(&sent, 24), || at.set(Some(sent.get()))).unwrap();
        assert_eq!((sent.get(), at.get()), (24, Some(23)));
        let (sent, at) = (std::cell::Cell::new(0), std::cell::Cell::new(None));
        assert!(h.send(&mut Conn(&sent, 20), || at.set(Some(sent.get()))).is_err());
        assert_eq!(at.get(), None);
    }

    #[test]
    fn elf_len_as_the_elf_loader_reads() {
        let mut elf = vec![0; 0x200];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[0x28..0x30].copy_from_slice(&0x80u64.to_le_bytes());
        elf[0x3c..0x3e].copy_from_slice(&2u16.to_le_bytes());
        // A section at 0x100 of 0x40 bytes, and a NOBITS one past the end.
        elf[0x80 + 0x18..0x80 + 0x20].copy_from_slice(&0x100u64.to_le_bytes());
        elf[0x80 + 0x20..0x80 + 0x28].copy_from_slice(&0x40u64.to_le_bytes());
        elf[0xc0 + 4] = 8;
        elf[0xc0 + 0x18..0xc0 + 0x20].copy_from_slice(&0x1000u64.to_le_bytes());
        assert_eq!(elf_len(&elf), Some(0x140));
        assert_eq!(elf_len(&elf[..0x13f]), None);
        // A section that ends past what a u64 counts.
        elf[0x80 + 0x18..0x80 + 0x20].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(elf_len(&elf), None);
    }

    #[test]
    fn vram_as_upstream_reads_it() {
        let dir = std::env::temp_dir().join(format!("psboot-vram-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(vram(&dir), DEFAULT_VRAM);
        for (text, v) in [
            ("40000000\n", 0x4000_0000),
            ("0x20000000", 0x2000_0000),
            ("0x1000000", VRAM_STEP),
            ("0x200000000", VRAM_MAX),
            ("0", DEFAULT_VRAM),
            ("zz", DEFAULT_VRAM),
            ("0x10", DEFAULT_VRAM),
            ("0x20100000", DEFAULT_VRAM),
            ("0x201000000", DEFAULT_VRAM),
        ] {
            std::fs::write(dir.join(VRAM_TXT), text).unwrap();
            assert_eq!(vram(&dir), v, "{text}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
