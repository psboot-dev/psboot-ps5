//! psboot.ps5.boot_logs=1: the shim's log and psboot's kernel log, kept in psboot's directory on the FAT with the
//! boot files at each boot: the OS reads them after the kexec, and so does a computer the USB drive is put into.
use crate::fat;
use psboot::disk::{hibernated, mount_at, umount};
use psboot::{Boot, Plugin, log};
use std::ffi::CStr;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;

/// Where the shim leaves its log (uboot_shim::SCRATCH): "PS5SHIM1", the text's length (u32), the text from +16.
const SHIM_LOG: u64 = 0x8d_0000;
const SHIM_LOG_SIZE: usize = 0x1_0000;
const SHIM_KEPT: &str = "shim.log";
const DMESG_KEPT: &str = "dmesg.txt";
/// The most of the kernel's log kept, its end: more than its ring buffer holds.
const DMESG_MAX: usize = 256 << 10;
/// Where the FAT is mounted to keep them.
const AT: &str = "/run/psboot-ps5-logs";
const AT_C: &CStr = c"/run/psboot-ps5-logs";
const FLAGS: libc::c_ulong = libc::MS_NODEV | libc::MS_NOSUID | libc::MS_NOEXEC;

/// This kernel's log as dmesg prints it, from /dev/kmsg ("<prio>,<seq>,<usec>,<flags>;<text>").
fn dmesg() -> io::Result<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut kmsg = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg")?;
    let mut out = String::new();
    let mut rec = vec![0; 8192];
    loop {
        let n = match kmsg.read(&mut rec) {
            Ok(n) => n,
            // EPIPE: a record overwritten before it was read.
            Err(e) if e.raw_os_error() == Some(libc::EPIPE) => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e),
        };
        let rec = String::from_utf8_lossy(&rec[..n]);
        let Some((head, text)) = rec.split_once(';') else { continue };
        let us = head.split(',').nth(2).and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
        // Continuation lines (" KEY=value") are left out.
        let text = text.lines().next().unwrap_or("");
        out.push_str(&format!("[{:5}.{:06}] {text}\n", us / 1_000_000, us % 1_000_000));
    }
    Ok(out)
}

fn shim_log() -> io::Result<Vec<u8>> {
    let mem = File::open("/dev/mem")?;
    let mut head = [0; 16];
    mem.read_exact_at(&mut head, SHIM_LOG)?;
    if &head[..8] != b"PS5SHIM1" {
        return Err(io::Error::other("no shim log"));
    }
    let n = (u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize).min(SHIM_LOG_SIZE - 16);
    let mut text = vec![0; n];
    mem.read_exact_at(&mut text, SHIM_LOG + 16)?;
    Ok(text)
}

/// At most `max` bytes of `text`: its last whole lines.
fn last(text: &str, max: usize) -> Vec<u8> {
    let mut out: String = text.lines().flat_map(|l| [l, "\n"]).collect();
    if out.len() > max {
        let cut = out.len() - max;
        // A line that starts at the cut is whole.
        let cut = out.as_bytes()[cut - 1..].iter().position(|&c| c == b'\n').map_or(out.len(), |n| cut + n);
        out.drain(..cut);
    }
    out.into_bytes()
}

/// Of `logs`, the ones that `dir` does not hold as they are.
fn changed<'a>(dir: &Path, logs: &'a [(&'a str, Vec<u8>)]) -> Vec<&'a (&'a str, Vec<u8>)> {
    logs.iter().filter(|(name, data)| fs::read(dir.join(name)).ok().as_ref() != Some(data)).collect()
}

/// Whether `name` in `dir` may share its clusters with the copy it was renamed from, which is there too with the same
/// text: vfat renames in two steps, the new name's entry first, and the power went between them. Removing either
/// would free the other's clusters; only fsck.fat puts that right.
fn shared(dir: &Path, name: &str) -> bool {
    let new = dir.join(format!(".{name}.new"));
    matches!((fs::read(new), fs::read(dir.join(name))), (Ok(a), Ok(b)) if a == b)
}

/// Each of `logs` in `dir`, each beside the one there and renamed over it, synced with the directory.
fn write(dir: &Path, logs: &[&(&str, Vec<u8>)]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    logs.iter().try_for_each(|(name, data)| psboot_core::config::replace(&dir.join(name), data))
}

/// Whether the file system on the block device `dev` (major:minor) is mounted read-write somewhere, in mountinfo.
fn writable_in(info: &str, dev: &str) -> bool {
    info.lines().filter(|l| l.split(' ').nth(2) == Some(dev)).any(|l| {
        let options = l.split_once(" - ").and_then(|(_, fs)| fs.split(' ').nth(2));
        options.is_some_and(|o| o.split(',').any(|o| o == "rw"))
    })
}

/// Something else has `dev` mounted read-write: not to be written under it, nor made read-only.
fn in_use(dev: &Path) -> bool {
    let Ok(rdev) = fs::metadata(dev).map(|m| m.rdev()) else { return false };
    let id = format!("{}:{}", libc::major(rdev), libc::minor(rdev));
    fs::read_to_string("/proc/self/mountinfo").is_ok_and(|info| writable_in(&info, &id))
}

fn remount(flags: libc::c_ulong) -> io::Result<()> {
    let r = unsafe {
        libc::mount(std::ptr::null(), AT_C.as_ptr(), std::ptr::null(), libc::MS_REMOUNT | flags, std::ptr::null())
    };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// `logs` in psboot's directory `dir` on the FAT `dev`, which is read-write only while they are written, each
/// synchronously, and is left unmounted, or read-only where it was mounted already (composefs' entries on /mnt).
/// The names of those written: none when it has them already.
fn keep<'a>(dev: &Path, dir: &Path, logs: &'a [(&'a str, Vec<u8>)]) -> Result<Vec<&'a str>, String> {
    if logs.is_empty() {
        return Ok(vec![]);
    }
    if hibernated() {
        return Err("the system hibernated".into());
    }
    if in_use(dev) {
        return Err(format!("{} is mounted read-write", dev.display()));
    }
    fs::create_dir_all(AT).map_err(|e| format!("{AT}: {e}"))?;
    mount_at(dev, AT, libc::MS_RDONLY | FLAGS).map_err(|e| format!("{}: {e}", dev.display()))?;
    let at = Path::new(AT).join(dir);
    let (cut, new): (Vec<_>, Vec<_>) = changed(&at, logs).into_iter().partition(|l| shared(&at, l.0));
    for (name, _) in cut {
        let file = dir.join(name);
        log!("{}: not written: it may share its clusters with .{name}.new; run fsck.fat", file.display());
    }
    let r = match new.is_empty() {
        true => Ok(vec![]),
        // MS_SYNCHRONOUS: each change on the disk before the next, the rename too (FAT has no journal).
        false => remount(libc::MS_SYNCHRONOUS | FLAGS)
            .and_then(|()| write(&at, &new))
            .map(|()| new.iter().map(|l| l.0).collect())
            .map_err(|e| format!("{}: {e}", dir.display())),
    };
    if !new.is_empty()
        && let Err(e) = remount(libc::MS_RDONLY | FLAGS)
    {
        log!("{AT}: read-only again: {e}");
    }
    umount(AT_C);
    r
}

pub struct BootLogs;

impl Plugin for BootLogs {
    fn name(&self) -> &'static str {
        "ps5-boot-logs"
    }

    fn options(&self) -> &'static [&'static str] {
        &["ps5.boot_logs"]
    }

    fn prepare(&self, _: &mut Boot) {
        if psboot_core::option("ps5.boot_logs").as_deref() != Some("1") {
            return;
        }
        let Some((dev, dir)) = fat::home() else {
            return log!("no FAT with the boot files: the boot logs are not kept");
        };
        let mut logs = vec![];
        if let Ok(text) = shim_log() {
            logs.push((SHIM_KEPT, last(&String::from_utf8_lossy(&text), SHIM_LOG_SIZE)));
        }
        if let Ok(text) = dmesg() {
            logs.push((DMESG_KEPT, last(&text, DMESG_MAX)));
        }
        match keep(&dev, &dir, &logs) {
            Ok(names) if names.is_empty() => {}
            Ok(names) => log!("kept {} in {} on {}", names.join(" and "), dir.display(), dev.display()),
            Err(e) => log!("the boot logs are not kept: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_whole_lines() {
        let text = "one\ntwo\nthree\n";
        assert_eq!(last(text, 100), text.as_bytes());
        assert_eq!(last(text, 6), b"three\n");
        assert_eq!(last(text, 9), b"three\n", "not part of two");
        assert_eq!(last(text, 10), b"two\nthree\n");
        assert_eq!(last(text, 4), b"");
        assert_eq!(last("aé\nb\n", 3), b"b\n", "cut in a character");
    }

    #[test]
    fn read_write_mounts() {
        let info = "\
36 1 8:2 / /mnt ro,relatime - ext4 /dev/sda2 ro
37 1 8:1 / /mnt ro,relatime - vfat /dev/sda1 ro,fmask=0022
38 1 8:3 / /fat ro,relatime - vfat /dev/sda3 rw,fmask=0022
";
        assert!(!writable_in(info, "8:1"));
        assert!(writable_in(info, "8:3"), "read-only here, read-write elsewhere: the super block's");
        assert!(!writable_in(info, "8:4"));
    }

    #[test]
    fn written_beside_and_renamed_only_when_changed() {
        let d = std::env::temp_dir().join(format!("psboot-ps5-logs-{}", std::process::id()));
        let dir = d.join("psboot");
        let logs = [(SHIM_KEPT, b"shim\n".to_vec()), (DMESG_KEPT, b"kernel\n".to_vec())];
        let names = |n: &[&(&str, Vec<u8>)]| n.iter().map(|l| l.0.to_string()).collect::<Vec<_>>();
        assert_eq!(names(&changed(&dir, &logs)), [SHIM_KEPT, DMESG_KEPT], "none there");
        write(&dir, &changed(&dir, &logs)).unwrap();
        assert_eq!(fs::read(dir.join(SHIM_KEPT)).unwrap(), b"shim\n");
        assert!(changed(&dir, &logs).is_empty(), "a warm reboot's same logs");
        let before = fs::metadata(dir.join(SHIM_KEPT)).unwrap().ino();
        // What a power cut while writing leaves.
        fs::write(dir.join(".dmesg.txt.new"), "half").unwrap();
        assert!(!shared(&dir, DMESG_KEPT));
        let logs = [(SHIM_KEPT, b"shim\n".to_vec()), (DMESG_KEPT, b"next boot\n".to_vec())];
        assert_eq!(names(&changed(&dir, &logs)), [DMESG_KEPT]);
        write(&dir, &changed(&dir, &logs)).unwrap();
        assert_eq!(fs::read(dir.join(DMESG_KEPT)).unwrap(), b"next boot\n");
        assert_eq!(fs::metadata(dir.join(SHIM_KEPT)).unwrap().ino(), before, "not written again");
        let mut there: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        there.sort();
        assert_eq!(there, [DMESG_KEPT, SHIM_KEPT]);
        // And one cut off while renamed.
        fs::copy(dir.join(SHIM_KEPT), dir.join(".shim.log.new")).unwrap();
        assert!(shared(&dir, SHIM_KEPT) && !shared(&dir, DMESG_KEPT));
        fs::remove_dir_all(&d).unwrap();
    }
}
