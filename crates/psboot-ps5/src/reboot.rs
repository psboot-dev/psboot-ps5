//! `psboot-ps5 load`, before a reboot: the kernel it kexecs into.
use crate::count::COUNTER;
use crate::firmware::{KEPT_PAIRINGS, bt_sync, in_front};
use crate::trampoline::STARTED_FROM;
use ps5_platform::boot_files;
use ps5_platform::root::{CONNECTION, PSBOOT_EFI};
use psboot::{cmdline, kexec, log};
use psboot_bootc_layout::next;
use psboot_core::cpio::{DIR, Entry, FILE};
use psboot_core::reboot::{self as warm, PARAM};
use std::fs;
use std::path::{Path, PathBuf};

/// psboot's arguments `args` with the reboot parameter `param` (`systemctl reboot --reboot-argument=<param>`) applied.
/// The word `ps5` asks for a firmware reboot and gives None. [`load`] acts on the word `psboot-shim` itself.
fn with_param(args: &str, param: &str) -> Option<String> {
    warm::with_param(args, param, &["ps5"], &[SHIM])
}

/// `reboot psboot-shim`: the FAT's uboot-shim, U-Boot and psboot.efi as at a cold boot, the display off first: tests
/// the shim without the PS5 OS.
const SHIM: &str = "psboot-shim";

/// A deployment's psboot: the uboot-shim and psboot.efi it ships, None when it has none.
fn shipped(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let efi = root.join(PSBOOT_EFI);
    let shim = efi.with_file_name(ps5_platform::UBOOT_SHIM);
    (efi.is_file() && shim.is_file()).then_some((shim, efi))
}

/// The uboot-shim and psboot.efi of the deployment the next boot starts: the staged or queued rollback one's, else
/// the running one's. The returned Next keeps a composefs one mounted.
fn next_boot() -> (Option<(PathBuf, PathBuf)>, Option<next::Next>) {
    let running = || shipped(Path::new("/"));
    let Some(n) = next::find(Path::new("/run/psboot-ps5-next/next")) else { return (running(), None) };
    match shipped(&n.root) {
        Some(files) => {
            log!("the next deployment's psboot: {}", n.root.display());
            (Some(files), Some(n))
        }
        None => {
            log!("{}: no psboot; the running one's", n.root.display());
            (running(), None)
        }
    }
}

/// Where the FAT with the boot files is mounted: the ESP's place, /boot on composefs.
pub fn fat_dir() -> PathBuf {
    ["/boot/efi", "/boot"]
        .into_iter()
        .map(PathBuf::from)
        .find(|b| boot_files(b).is_some())
        .unwrap_or("/boot/efi".into())
}

/// Reboots kexec into stage-1, so they stay in Linux; `--firmware-setup` and `reboot ps5` are a firmware reboot,
/// back to the PS5 OS. A poweroff loads nothing. Either way a deployment not booted yet gets its tries.
pub fn load() -> Result<(), String> {
    let b = fat_dir();
    COUNTER.forget_inherited();
    // next keeps the next deployment mounted until the kernel is loaded.
    let (next_files, next) = next_boot();
    if let Some(n) = &next {
        COUNTER.add_tries(n);
    }
    if warm::shutdown_powers_off() {
        log!("powering off: no kernel to load");
        return Ok(());
    }
    let param = fs::read_to_string(PARAM).unwrap_or_default();
    let setup = warm::firmware_setup_asked();
    if setup || with_param("", &param).is_none() {
        log!("{}: firmware reboot", if setup { "the firmware's setup asked for" } else { "reboot ps5" });
        return warm::unload().map_err(|e| format!("kexec unload: {e}"));
    }
    let files = boot_files(&b);
    let on_fat = files.is_some();
    let (mut kernel, mut initrd) = files.unwrap_or_default();
    let shim = param.split_whitespace().any(|w| w == SHIM);
    if shim {
        cold_display(on_fat, &b);
    }
    let fat = fs::read_to_string(b.join("cmdline.txt")).ok();
    let args = match fat.filter(|_| on_fat) {
        Some(c) => started_from(&c.split_whitespace().collect::<Vec<_>>().join(" "), &b),
        None => {
            if !(shim && on_fat) {
                (kernel, initrd) = next_files.unwrap_or_default();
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
    // Held as the reboot goes, as a key held as psboot starts: the next psboot sees only keyboards up by then.
    if psboot::ui::key_down() {
        log!("a key is held: psboot's menu next");
        args = with_param(&args, &format!("menu={}", u64::MAX)).unwrap_or(args);
    }
    let kept = Path::new("/var").join(KEPT_PAIRINGS);
    let joined = Path::new("/run/psboot-ps5-initrd.img");
    let loaded = kexec::load(&kernel, &with_pairings(&initrd, &kept, joined), &args);
    // The kernel has its copy: the link keys stay in no other file.
    let _ = fs::remove_file(joined);
    loaded.map_err(|e| format!("kexec: {e}"))
}

/// `args` naming the FAT `dir` is on as the one psboot starts from (psboot.ps5.started_from=): no trampoline to
/// it for the running root's disk.
fn started_from(args: &str, dir: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    let uuid = fs::metadata(dir).ok().and_then(|m| {
        let (major, minor) = (libc::major(m.dev()), libc::minor(m.dev()));
        let uevent = fs::read_to_string(format!("/sys/dev/block/{major}:{minor}/uevent")).ok()?;
        let name = uevent.lines().find_map(|l| l.strip_prefix("DEVNAME="))?;
        ps5_platform::probe::probe(&Path::new("/dev").join(name)).map(|f| f.uuid).filter(|u| !u.is_empty())
    });
    match uuid {
        Some(u) => ps5_platform::cmdline::set(args, STARTED_FROM, &format!("UUID={u}")),
        None => args.into(),
    }
}

/// For `reboot psboot-shim`: amdgpu shuts the display down at the kexec (the OS may keep it,
/// psboot.ps5.keep_display), so the shim lights it from off as at a cold boot. Not quite one: the bridge was not
/// reset by a rest-mode resume.
fn cold_display(on_fat: bool, b: &Path) {
    if !on_fat {
        log!("reboot psboot-shim: no psboot boot files in {}; stage-1 as usual", b.display());
        return;
    }
    let p = Path::new("/sys/module/amdgpu/parameters/keep_display");
    if p.exists()
        && let Err(e) = fs::write(p, "0")
    {
        log!("reboot psboot-shim: {}: {e}", p.display());
    }
    log!("reboot psboot-shim: {}'s shim, the display off first", b.display());
}

/// The initrd with the pairings stage-1 kept in front, as the connection.json the loader hands over: psboot knows
/// them after a warm reboot too. Wi-Fi networks only from a psboot/connection.json the user put next to psboot.
fn with_pairings(initrd: &Path, kept: &Path, out: &Path) -> PathBuf {
    let Some(json) = fs::read(kept).ok().and_then(|k| bt_sync(&k)) else { return initrd.into() };
    let entries = [Entry::new("psboot", DIR | 0o755, &[]), Entry::new(CONNECTION, FILE | 0o600, &json)];
    match in_front(entries, initrd, out, 0o600) {
        Ok(_) => out.into(),
        Err(e) => {
            log!("{}: {e}; the pairings are not handed over", out.display());
            initrd.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairings_in_front() {
        let d = std::env::temp_dir().join(format!("psboot-ps5-reboot-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let (initrd, kept, out) = (d.join("initrd.img"), d.join("ps5-bt-sync.json"), d.join("out.img"));
        fs::write(&initrd, b"MZ rest").unwrap();
        assert_eq!(with_pairings(&initrd, &kept, &out), initrd, "nothing kept");
        fs::write(&kept, br#"{"version":2,"devices":[]}"#).unwrap();
        assert_eq!(with_pairings(&initrd, &kept, &out), initrd, "no pairings");
        let pad = r#"{"peer":"A0:5A:5E:01:02:03","type":4,"key":"00112233445566778899AABBCCDDEEFF"}"#;
        let edited = format!(r#"{{"version":2,"devices":[{pad}],"networks":[{{"ssid":"Home","psk":"secret"}}]}}"#);
        fs::write(&kept, &edited).unwrap();
        let got = fs::read(with_pairings(&initrd, &kept, &out)).unwrap();
        // The shim finds the UKI right after the archive's end, as after the loader's.
        let (archive, rest) = got.split_at(got.len() - 7);
        assert!(rest == b"MZ rest" && archive.len() % 4 == 0);
        let entries = psboot_core::cpio::read(archive).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name).collect();
        assert_eq!(names, ["psboot", "psboot/connection.json"]);
        let j: serde_json::Value = serde_json::from_slice(entries[1].data).unwrap();
        assert_eq!(j["devices"], serde_json::from_str::<serde_json::Value>(&format!("[{pad}]")).unwrap());
        assert!(j.get("networks").is_none(), "never Wi-Fi networks: {j}");
        fs::remove_dir_all(&d).unwrap();
    }
}
