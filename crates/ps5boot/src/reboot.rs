//! `ps5boot load`, before a reboot: the kernel it kexecs into.
use crate::firmware::KEPT_CONNECTION;
use crate::{count, next};
use ps5_platform::UKI;
use ps5_platform::cmdline::{old, set};
use ps5_platform::root::{CONNECTION, INSTALLER, STAGE1};
use psboot::{cmdline, kexec, log};
use psboot_core::cpio::{self, DIR, Entry, FILE};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `systemctl reboot <param>`: `entry=`, `root=` and `menu=` become psboot.*
/// for that start, psboot.*= words go on as they are (psboot.ps5.shim_mode= for the shim); None for `ps5`, a
/// firmware reboot. `psboot-shim` is [`load`]'s.
fn with_param(args: &str, param: &str) -> Option<String> {
    let mut args = args.to_string();
    for w in param.split_whitespace() {
        match w.split_once('=') {
            None if w == "ps5" => return None,
            None if w == SHIM => {}
            Some((k @ ("entry" | "root" | "menu"), v)) => {
                let key = format!("psboot.{k}");
                // The FAT's stage-1 may be from before psboot.<key>: both spellings.
                args = format!("{} {}", set(&args, &key, v), old(&key, v));
            }
            Some((k, v)) if k.starts_with("psboot.") => args = set(&args, k, v),
            _ => log!("reboot parameter {w} not known"),
        }
    }
    Some(args)
}

/// `systemctl reboot psboot-shim`: through the FAT's shim (psboot's uboot-shim), U-Boot and psboot.efi as a cold
/// boot from the loader goes, with the display off first, also without a cmdline.txt there: tests the shim without
/// the PS5 OS.
const SHIM: &str = "psboot-shim";

/// The targets a shutdown ends in.
const OFF: [&str; 2] = ["poweroff.target", "halt.target"];
const AGAIN: [&str; 2] = ["reboot.target", "kexec.target"];

/// Whether systemd is going down to a poweroff or halt, not a reboot, from `systemctl show -p Id -p Job` of
/// those targets: a unit's properties on a line each, an empty line between units, Job= a number when one is
/// queued for it.
fn powering_off(show: &str) -> bool {
    let queued = |names: &[&str]| {
        show.split("\n\n").any(|unit| {
            let value = |key: &str| unit.lines().find_map(|l| l.strip_prefix(key));
            value("Job=").is_some_and(|j| !j.is_empty()) && value("Id=").is_some_and(|id| names.contains(&id))
        })
    };
    queued(&OFF) && !queued(&AGAIN)
}

/// The running deployment's kernel and stage-1.
pub fn running() -> (PathBuf, PathBuf) {
    let kver = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    (format!("/usr/lib/modules/{}/vmlinuz", kver.trim()).into(), Path::new("/").join(STAGE1))
}

/// The kernel and stage-1 of the deployment the next boot starts: the staged or queued rollback one's, else
/// the running one's. The returned Next keeps a composefs one mounted.
fn next_boot() -> (PathBuf, PathBuf, Option<next::Next>) {
    let running = running();
    let Some(n) = next::find() else { return (running.0, running.1, None) };
    let stage1 = n.root.join(STAGE1);
    match next::kernel(&n.root).filter(|_| stage1.is_file()) {
        Some(k) => {
            log!("the next deployment's stage-1: {}", n.root.display());
            (k, stage1, Some(n))
        }
        None => {
            log!("{}: no kernel or stage-1; the running one's", n.root.display());
            (running.0, running.1, None)
        }
    }
}

/// The FAT's boot files become `new`'s kernel and stage-1 when they are `was`'s; others (a test build) stay. An
/// M.2 SSD's always follow: the loader does not start them, `reboot psboot-shim` does. False when they could not
/// be written.
pub fn update_fat(b: &Path, new: &(PathBuf, PathBuf), was: Option<&(PathBuf, PathBuf)>) -> bool {
    let files = [b.join("bzImage"), b.join(UKI), new.0.clone(), new.1.clone()];
    let was = if on_m2(b) { None } else { Some(was) };
    if !files.iter().all(|f| f.is_file()) || was.is_some_and(|w| w.is_none()) {
        return true;
    }
    let installer = Path::new("/").join(INSTALLER);
    let mut args = vec![b, new.0.as_path(), new.1.as_path()];
    args.extend(was.flatten().into_iter().flat_map(|w| [w.0.as_path(), w.1.as_path()]));
    let r = Command::new(&installer).arg("boot-files").args(args).status();
    if !r.as_ref().is_ok_and(|s| s.success()) {
        log!("{}: boot files not updated: {r:?}", b.display());
    }
    r.is_ok_and(|s| s.success())
}

/// psboot's UKI of `new` where a PC's UEFI and bootctl look, on a PS5's ESP that the loader does not boot from
/// (an M.2 SSD's: it starts /data's files; its bzImage is `reboot psboot-shim`'s): over the systemd-boot that
/// bootc put there, or an earlier psboot. `new` is the running deployment's: stage-1 from /data boots it when it is
/// newer ([`crate::chain`]).
pub fn update_esp(new: &(PathBuf, PathBuf)) {
    let esp = ["/boot/efi", "/boot"].into_iter().map(Path::new).find(|d| d.join("EFI").is_dir());
    let Some(esp) = esp.filter(|d| on_m2(d) && ps5_platform::is_ps5()) else { return };
    let to = esp.join(UKI);
    match head(&to) {
        Ok(h) if !replaceable(&h) => return,
        Err(e) if e.kind() != io::ErrorKind::NotFound => return log!("{}: {e}", to.display()),
        _ => {}
    }
    let Some(ours) = uki(new) else { return };
    if fs::metadata(&to).is_ok_and(|m| m.len() == ours.len() as u64) && fs::read(&to).is_ok_and(|h| h == ours) {
        return;
    }
    let dir = || File::open(to.parent().unwrap())?.sync_all();
    match ps5_platform::replace(&to, &ours).and_then(|()| dir()) {
        Ok(()) => log!("{}: psboot of this deployment", to.display()),
        Err(e) => log!("{}: {e}", to.display()),
    }
}

/// Whether the file system at dir is on an M.2 SSD.
fn on_m2(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(dev) = fs::metadata(dir).map(|m| m.dev()) else { return false };
    let sys = format!("/sys/dev/block/{}:{}", libc::major(dev), libc::minor(dev));
    fs::canonicalize(sys).is_ok_and(|p| p.file_name().is_some_and(|n| crate::m2(&n.to_string_lossy())))
}

/// The start of an EFI binary, where its own sections are: a UKI's kernel and initrd come after the stub's.
fn head(file: &Path) -> io::Result<Vec<u8>> {
    let mut h = vec![];
    File::open(file)?.take(1 << 20).read_to_end(&mut h)?;
    Ok(h)
}

/// Whether an EFI binary is one to put psboot over: bootc's systemd-boot, or psboot.
fn replaceable(head: &[u8]) -> bool {
    loader_info(head).is_some_and(|i| i.starts_with("systemd-boot ") || i.starts_with("psboot-stub "))
}

/// The UKI of a kernel and stage-1, on the psboot-stub beside stage-1, with [`crate::chain::SECTION`] when this
/// build knows its commit and the stub's headers have room for it.
fn uki((kernel, stage1): &(PathBuf, PathBuf)) -> Option<Vec<u8>> {
    let stub = fs::read(stage1.with_file_name("psboot-stub.efi")).ok()?;
    let (linux, initrd) = (fs::read(kernel).ok()?, fs::read(stage1).ok()?);
    let parts = [(".initrd", &initrd[..]), (".linux", &linux[..])];
    let id = crate::chain::section();
    let with = id.as_deref().map(|id| [&[(crate::chain::SECTION, id)][..], &parts].concat());
    with.and_then(|p| psboot_core::uki::build(&stub, &p).ok()).or_else(|| psboot_core::uki::build(&stub, &parts).ok())
}

/// What an EFI binary's `#### LoaderInfo: … ####` marker says, as bootctl reads it.
fn loader_info(b: &[u8]) -> Option<&str> {
    const MARK: &[u8] = b"#### LoaderInfo: ";
    let at = b.windows(MARK.len()).position(|w| w == MARK)? + MARK.len();
    let len = b[at..].windows(5).take(256).position(|w| w == b" ####")?;
    std::str::from_utf8(&b[at..at + len]).ok()
}

/// Where the FAT with the boot files is mounted: the ESP's place, /boot on composefs.
pub fn fat_dir() -> PathBuf {
    match std::env::var("PS5BOOT_EFI") {
        Ok(b) => PathBuf::from(b),
        Err(_) => ["/boot/efi", "/boot"]
            .into_iter()
            .map(PathBuf::from)
            .find(|b| b.join("bzImage").is_file())
            .unwrap_or("/boot/efi".into()),
    }
}

/// Reboots kexec into stage-1, so they stay in Linux; `systemctl reboot ps5` is a firmware reboot, back to the
/// PS5 OS. A poweroff loads nothing. Either way a deployment not booted yet gets its tries.
pub fn load() -> Result<(), String> {
    let b = fat_dir();
    count::forget_inherited();
    // next keeps the next deployment mounted until the kernel is loaded.
    let (next_kernel, next_stage1, next) = next_boot();
    if let Some(n) = &next {
        count::add_tries(n);
    }
    let targets = Command::new("systemctl").args(["show", "-p", "Id", "-p", "Job"]).args(OFF).args(AGAIN).output();
    if targets.is_ok_and(|o| powering_off(&String::from_utf8_lossy(&o.stdout))) {
        log!("powering off: no kernel to load");
        return Ok(());
    }
    let param = fs::read_to_string("/run/systemd/reboot-param").unwrap_or_default();
    if with_param("", &param).is_none() {
        log!("reboot ps5: firmware reboot");
        return unload().map_err(|e| format!("kexec unload: {e}"));
    }
    let (mut kernel, mut initrd) = (b.join("bzImage"), b.join(UKI));
    let on_fat = kernel.is_file() && initrd.is_file();
    let shim = param.split_whitespace().any(|w| w == SHIM);
    if shim {
        cold_display(on_fat, &b);
    }
    let fat = fs::read_to_string(b.join("cmdline.txt")).ok();
    let args = match fat.filter(|_| on_fat) {
        Some(c) => c.split_whitespace().collect::<Vec<_>>().join(" "),
        None => {
            if !(shim && on_fat) {
                (kernel, initrd) = (next_kernel, next_stage1);
            }
            let cmdline = cmdline();
            let root = cmdline.split_whitespace().filter_map(|a| a.strip_prefix("root=")).next_back();
            let Some(root) = root.filter(|_| kernel.is_file() && initrd.is_file()) else {
                log!(
                    "no boot files in {} and no {}, {} or root=; the reboot will not use kexec",
                    b.display(),
                    kernel.display(),
                    initrd.display()
                );
                return Ok(());
            };
            log!("no boot files in {}, using {}", b.display(), kernel.display());
            format!("psboot.root={root}")
        }
    };
    let mut args = with_param(&args, &param).unwrap_or(args);
    if shim && on_fat {
        // Its stage-1 is the one to test, not the ESP UKI's it would boot over itself.
        args += " psboot.ps5.chain=0";
    }
    let kept = Path::new("/var").join(KEPT_CONNECTION);
    let joined = Path::new("/run/ps5boot-initrd.img");
    let loaded = kexec::load(&kernel, &with_connection(&initrd, &kept, joined), &args);
    // The kernel has its copy: the Wi-Fi passphrases and link keys do not stay in a file.
    let _ = fs::remove_file(joined);
    loaded.map_err(|e| format!("kexec: {e}"))
}

/// For `reboot psboot-shim`: amdgpu shuts the display down at the kexec (the OS may keep it,
/// psboot.ps5.keep_display), so the shim lights it from off as at a cold boot. Not quite one: the bridge was not
/// reset by a rest-mode resume.
fn cold_display(on_fat: bool, b: &Path) {
    if !on_fat {
        log!("reboot psboot-shim: no bzImage and {UKI} in {}; stage-1 as usual", b.display());
        return;
    }
    let p = Path::new("/sys/module/amdgpu/parameters/keep_display");
    if p.exists()
        && let Err(e) = fs::write(p, "0")
    {
        log!("reboot psboot-shim: {}: {e}", p.display());
    }
    log!("reboot psboot-shim: {}'s bzImage, the display off first", b.display());
}

/// Drops a kernel loaded earlier, so the reboot is the firmware's.
fn unload() -> io::Result<()> {
    const KEXEC_FILE_UNLOAD: libc::c_ulong = 1;
    let r = unsafe { libc::syscall(libc::SYS_kexec_file_load, -1, -1, 0, std::ptr::null::<u8>(), KEXEC_FILE_UNLOAD) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// The initrd with what the loader handed over at the cold boot in front, as the loader puts it: psboot joins the
/// PS5 OS's Wi-Fi and knows its pairings after a warm reboot too. In memory only.
fn with_connection(initrd: &Path, kept: &Path, out: &Path) -> PathBuf {
    let Ok(json) = fs::read(kept) else { return initrd.into() };
    let written = cpio::write([Entry::new("psboot", DIR | 0o755, &[]), Entry::new(CONNECTION, FILE | 0o600, &json)])
        .and_then(|archive| {
            let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(out)?;
            f.write_all(&archive)?;
            io::copy(&mut File::open(initrd)?, &mut f)
        });
    match written {
        Ok(_) => out.into(),
        Err(e) => {
            log!("{}: {e}; Wi-Fi is not handed over", out.display());
            initrd.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker() {
        assert_eq!(loader_info(b"MZ..#### LoaderInfo: systemd-boot 258.2 ####\0.."), Some("systemd-boot 258.2"));
        assert_eq!(loader_info(b"MZ #### LoaderInfo: psboot-stub 0.1.0 ####"), Some("psboot-stub 0.1.0"));
        assert_eq!(loader_info(b"MZ no marker"), None);
        assert!(replaceable(b"MZ..#### LoaderInfo: systemd-boot 258.2 ####"));
        assert!(replaceable(b"MZ #### LoaderInfo: psboot-stub 0.1.0 ####"));
        assert!(!replaceable(b"MZ #### LoaderInfo: rEFInd 0.14 ####") && !replaceable(b"MZ no marker"));
    }

    #[test]
    fn param() {
        assert_eq!(with_param("a ps5boot.root=X", ""), Some("a ps5boot.root=X".into()));
        let both = "a psboot.entry=2 ps5boot.entry=2 psboot.menu=0 ps5boot.menu=0";
        assert_eq!(with_param("a psboot.entry=1", "entry=2 menu=0"), Some(both.into()));
        assert_eq!(with_param("a ps5boot.entry=1", "entry=2 menu=0"), Some(both.into()));
        assert_eq!(with_param("a", " ps5\n"), None);
        let shim = "psboot-shim psboot.ps5.shim_mode=1080p120 psboot.ps5.shim_hdcp=none";
        assert_eq!(
            with_param("a psboot.ps5.shim_mode=2160p60", shim),
            Some("a psboot.ps5.shim_mode=1080p120 psboot.ps5.shim_hdcp=none".into())
        );
    }

    #[test]
    fn poweroff() {
        let show = |jobs: [&str; 4]| {
            let unit = |(id, job): (&&str, &str)| format!("Id={id}\nJob={job}\n");
            OFF.iter().chain(&AGAIN).zip(jobs).map(unit).collect::<Vec<_>>().join("\n")
        };
        assert!(powering_off(&show(["1203", "", "", ""])));
        assert!(powering_off(&show(["", "7", "", ""])));
        assert!(!powering_off(&show(["", "", "1180", ""])));
        assert!(!powering_off(&show(["", "", "", "90"])));
        assert!(!powering_off(&show(["12", "", "13", ""])));
        // `systemctl stop` by hand, or no systemd: loaded as before.
        assert!(!powering_off(&show(["", "", "", ""])));
        assert!(!powering_off(""));
        assert!(powering_off("Job=5\nId=halt.target\n\nId=reboot.target\n"), "no Job= line for none");
    }

    #[test]
    fn connection_in_front() {
        let d = std::env::temp_dir().join(format!("ps5boot-reboot-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let (initrd, kept, out) = (d.join("initrd.img"), d.join("connection.json"), d.join("out.img"));
        fs::write(&initrd, b"MZ rest").unwrap();
        assert_eq!(with_connection(&initrd, &kept, &out), initrd, "nothing kept");
        fs::write(&kept, br#"{"networks":[]}"#).unwrap();
        let got = fs::read(with_connection(&initrd, &kept, &out)).unwrap();
        // The shim finds the UKI right after the archive's end, as after the loader's.
        let (archive, rest) = got.split_at(got.len() - 7);
        assert!(rest == b"MZ rest" && archive.len() % 4 == 0);
        let entries = cpio::read(archive).unwrap();
        assert!(entries.iter().any(|e| e.name == "psboot/connection.json" && e.data == br#"{"networks":[]}"#));
        fs::remove_dir_all(&d).unwrap();
    }
}
