//! Installs a Linux image on the PS5's M.2 SSD, or, run by stage-1, on a USB drive: the targets, the disk image,
//! the runtime that makes other roots, and the boot files. An image list's own installer builds on it.
pub mod auto;
pub mod config;
pub mod m2;
pub mod net;
pub mod root;
pub mod runtime;
pub mod target;
pub mod usb;

use ps5_platform::mounts::mount_points;
use ps5_platform::root::INSTALLER;
use ps5_platform::{
    CMDLINE_TXT, DEFAULT_CMDLINE, PSBOOT_STUB, SHIM, UBOOT_SHIM, UKI, cmdline, dev_name, replace, write_boot_files,
};
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread::sleep;
use std::time::{Duration, Instant};

const BLKRRPART: libc::Ioctl = 0x125f;

pub type Res<T = ()> = Result<T, String>;

pub static LOG_FILE: OnceLock<File> = OnceLock::new();

pub fn out(line: &str) {
    println!("{line}");
    if let Some(mut f) = LOG_FILE.get() {
        let _ = writeln!(f, "{line}");
    }
}

/// A line of the log, after the program's name.
pub fn log(msg: &str) {
    static NAME: OnceLock<String> = OnceLock::new();
    let name = NAME.get_or_init(|| me().file_name().map_or("ps5-install".into(), |n| n.to_string_lossy().into_owned()));
    out(&format!("{name}: {msg}"));
}

pub fn confirm(yes: bool, what: &str) -> Res {
    ask(yes, what, "ERASE")
}

pub fn ask(yes: bool, what: &str, word: &str) -> Res {
    if yes {
        return Ok(());
    }
    print!("{what} Type {word} to go on: ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    (answer.trim() == word).then_some(()).ok_or_else(|| "nothing written".into())
}

pub fn sysfs(dev: &str, file: &str) -> Option<String> {
    let name = dev_name(dev)?;
    fs::read_to_string(format!("/sys/class/block/{name}/{file}")).ok().map(|s| s.trim().to_string())
}

pub struct Dev {
    pub f: File,
    pub size: u64,
    pub block: bool,
}

/// O_EXCL makes it fail on a block device while anything on it is mounted. Read-only unless writing: when a
/// writer closes a disk, udev re-reads its partitions, and only the PS5 kernel can read the M.2 SSD's.
pub fn open(path: &str, missing: &str, write: bool) -> Res<Dev> {
    let block = fs::metadata(path).map_err(|_| format!("no {path}: {missing}"))?.file_type().is_block_device();
    let mut o = OpenOptions::new();
    o.read(true).write(write);
    if block {
        o.custom_flags(libc::O_EXCL);
    }
    let mut f = o.open(path).map_err(|e| match e.raw_os_error() {
        Some(libc::EBUSY) => format!("{path} is in use: something on it is mounted"),
        _ => format!("{path}: {e}"),
    })?;
    let size = f.seek(SeekFrom::End(0)).map_err(|e| format!("{path}: {e}"))?;
    Ok(Dev { f, size, block })
}

pub fn mounted(dir: &Path) -> bool {
    mount_points().iter().any(|m| m == dir)
}

pub fn run(cmd: &str, args: &[&str], ok_up_to: i32) -> Res {
    let o = Command::new(cmd).args(args).output().map_err(|e| format!("{cmd}: {e}"))?;
    String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).lines().for_each(out);
    let s = o.status;
    match s.code() {
        Some(c) if c <= ok_up_to => Ok(()),
        _ => Err(format!("{cmd} {} failed ({s})", args.join(" "))),
    }
}

pub fn ok(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Polls there until it is true, for up to secs seconds.
pub fn wait_for(secs: u32, mut there: impl FnMut() -> bool) -> bool {
    const POLL: Duration = Duration::from_millis(100);
    let until = Instant::now() + Duration::from_secs(secs.into());
    loop {
        if there() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        sleep(POLL);
    }
}

pub fn me() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_else(|_| Path::new("/").join(INSTALLER))
}

/// The loader's kernel and the UKI it starts, so that the OS boots on UEFI: U-Boot (uboot-shim), and the kernel
/// and stage-1 on psboot-stub.efi. Both are beside stage-1.
pub fn built(kernel: &Path, stage1: &Path) -> Res<[Vec<u8>; 2]> {
    let read = |p: &Path| fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
    let (shim, stub) = (stage1.with_file_name(UBOOT_SHIM), stage1.with_file_name(PSBOOT_STUB));
    if !(shim.is_file() && stub.is_file()) {
        return Err(format!("{}: no {UBOOT_SHIM} and {PSBOOT_STUB} beside it", stage1.display()));
    }
    let (initrd, linux) = (read(stage1)?, read(kernel)?);
    let version = ps5_platform::build_version().unwrap_or_default();
    let mut parts = vec![(".initrd", &initrd[..]), (".linux", &linux[..])];
    if !version.is_empty() {
        parts.insert(0, (psboot_core::uki::VERSION, version.as_bytes()));
    }
    let uki = psboot_core::uki::build(&read(&stub)?, &parts).map_err(|e| format!("{}: {e}", stub.display()))?;
    Ok([read(&shim)?, uki])
}

/// An image's psboot, [`ps5_platform::root::PSBOOT_EFI`] and uboot-shim beside it, into dir as the boot files.
pub fn shipped_boot_files(dir: &Path, efi: &Path) -> Res {
    let read = |p: &Path| fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
    let (shim, uki) = (read(&efi.with_file_name(UBOOT_SHIM))?, read(efi)?);
    if write_boot_files(dir, &shim, &uki).map_err(|e| format!("{}: {e}", dir.display()))? {
        File::open(dir).and_then(|d| d.sync_all()).map_err(|e| format!("{}: {e}", dir.display()))?;
        log(&format!("{}: boot files from {}", dir.display(), efi.display()));
    }
    Ok(())
}

/// Writes [`built`] into dir ([`write_boot_files`]). With was, only when dir holds what that kernel and stage-1
/// make, or already part of the new files: files put there by hand (a test build) stay.
pub fn boot_files(dir: &Path, kernel: &Path, stage1: &Path, was: Option<(&Path, &Path)>) -> Res {
    let new = built(kernel, stage1)?;
    let have = [SHIM, UKI].map(|f| fs::read(dir.join(f)).ok());
    if have.iter().zip(&new).all(|(h, n)| h.as_ref() == Some(n)) {
        return Ok(());
    }
    if let Some((k, s)) = was {
        // A deployment without U-Boot made neither.
        let was = built(k, s).ok();
        let ours =
            |i: usize| have[i].as_ref().is_some_and(|h| *h == new[i] || was.as_ref().is_some_and(|w| *h == w[i]));
        if !(ours(0) && ours(1)) {
            log(&format!("{}: boot files not made from {}; left alone", dir.display(), s.display()));
            return Ok(());
        }
    }
    if write_boot_files(dir, &new[0], &new[1]).map_err(|e| format!("{}: {e}", dir.display()))? {
        File::open(dir).and_then(|d| d.sync_all()).map_err(|e| format!("{}: {e}", dir.display()))?;
        log(&format!("{}: boot files from {}", dir.display(), stage1.display()));
    }
    Ok(())
}

/// Sets the root in the FAT dir's cmdline.txt (the default one when there is none) to the one labelled label;
/// returns the new line.
pub fn set_root_arg(dir: &Path, label: &str) -> Res<String> {
    let file = dir.join(CMDLINE_TXT);
    let old = match fs::read_to_string(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DEFAULT_CMDLINE.into(),
        r => r.map_err(|e| format!("{}: {e}", file.display()))?,
    };
    let line = cmdline::set(&old, cmdline::ROOT, &format!("LABEL={label}"));
    replace(&file, format!("{line}\n").as_bytes()).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(line)
}

/// Runs f with dev mounted on a new directory in /run, not /tmp, where another user could plant a symlink.
pub fn with_mounted(dev: &str, f: impl FnOnce(&Path) -> Res) -> Res {
    with_mounted_as(dev, &[], f)
}

/// [`with_mounted`] with mount's options, such as `-o ro`.
pub fn with_mounted_as(dev: &str, opts: &[&str], f: impl FnOnce(&Path) -> Res) -> Res {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let m = Path::new("/run").join(format!("ps5-install.{}.{n}", std::process::id()));
    fs::create_dir_all("/run").and_then(|_| fs::create_dir(&m)).map_err(|e| format!("{}: {e}", m.display()))?;
    let dir = m.to_string_lossy().into_owned();
    let r = run("mount", &[opts, &[dev, &dir]].concat(), 0).and_then(|_| {
        let r = f(&m);
        r.and(run("umount", &[&dir], 0))
    });
    let _ = fs::remove_dir(&m);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_arg() {
        let d = std::env::temp_dir().join(format!("ps5-install-root-arg-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        assert_eq!(set_root_arg(&d, "a").unwrap(), format!("{DEFAULT_CMDLINE} psboot.root=LABEL=a"));
        fs::write(d.join("cmdline.txt"), "quiet psboot.root=LABEL=a psboot.menu=0\r\n").unwrap();
        assert_eq!(set_root_arg(&d, "b").unwrap(), "quiet psboot.menu=0 psboot.root=LABEL=b");
        assert_eq!(fs::read_to_string(d.join("cmdline.txt")).unwrap(), "quiet psboot.menu=0 psboot.root=LABEL=b\n");
        fs::remove_dir_all(&d).unwrap();
    }
}
