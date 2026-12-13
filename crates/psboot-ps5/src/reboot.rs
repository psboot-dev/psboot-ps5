//! `psboot-ps5 load`, before a reboot: the kernel it kexecs into.
use crate::firmware::{KEPT_PAIRINGS, bt_sync, in_front};
use crate::{count, next};
use ps5_platform::boot_files;
use ps5_platform::cmdline::set;
use ps5_platform::root::{CONNECTION, PSBOOT_EFI};
use psboot::{cmdline, kexec, log};
use psboot_core::cpio::{DIR, Entry, FILE};
use psboot_core::efivar;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `reboot <param>` (`systemctl reboot --reboot-argument=<param>`): `entry=`, `root=` and `menu=` become psboot.*
/// for that start, psboot.*= words go on as they are (psboot.ps5.shim_mode= for the shim); None for `ps5`, a
/// firmware reboot. `psboot-shim` is [`load`]'s.
fn with_param(args: &str, param: &str) -> Option<String> {
    let mut args = args.to_string();
    for w in param.split_whitespace() {
        match w.split_once('=') {
            None if w == "ps5" => return None,
            None if w == SHIM => {}
            Some((k @ ("entry" | "root" | "menu"), v)) => args = set(&args, &format!("psboot.{k}"), v),
            Some((k, v)) if k.starts_with("psboot.") => args = set(&args, k, v),
            _ => log!("reboot parameter {w} not known"),
        }
    }
    Some(args)
}

/// `reboot psboot-shim`: the FAT's uboot-shim, U-Boot and psboot.efi as at a cold boot, the display off first: tests
/// the shim without the PS5 OS.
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
    let Some(n) = next::find() else { return (running(), None) };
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
    count::forget_inherited();
    // next keeps the next deployment mounted until the kernel is loaded.
    let (next_files, next) = next_boot();
    if let Some(n) = &next {
        count::add_tries(n);
    }
    let targets = Command::new("systemctl").args(["show", "-p", "Id", "-p", "Job"]).args(OFF).args(AGAIN).output();
    if targets.is_ok_and(|o| powering_off(&String::from_utf8_lossy(&o.stdout))) {
        log!("powering off: no kernel to load");
        return Ok(());
    }
    let param = fs::read_to_string("/run/systemd/reboot-param").unwrap_or_default();
    let setup = firmware_setup(&efivar::path(&efivar::name("OsIndications", efivar::GLOBAL)));
    if setup || with_param("", &param).is_none() {
        log!("{}: firmware reboot", if setup { "the firmware's setup asked for" } else { "reboot ps5" });
        return unload().map_err(|e| format!("kexec unload: {e}"));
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
        Some(c) => c.split_whitespace().collect::<Vec<_>>().join(" "),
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

/// OsIndications' boot into the firmware's setup.
const BOOT_TO_FW_UI: u64 = 1;

/// Whether the OS asked for the firmware's setup (`systemctl reboot --firmware-setup`), which on the PS5 is its own
/// OS: OsIndications, at `var`, with BOOT_TO_FW_UI, which is cleared so that the next boot does not ask again.
fn firmware_setup(var: &Path) -> bool {
    let Some((attr, value)) = fs::read(var).ok().and_then(|v| Some((v.get(..4)?.to_vec(), v.get(4..12)?.to_vec())))
    else {
        return false;
    };
    let asked = u64::from_le_bytes(value.try_into().unwrap_or_default());
    if asked & BOOT_TO_FW_UI == 0 {
        return false;
    }
    let rest = asked & !BOOT_TO_FW_UI;
    let cleared =
        if rest == 0 { efivar::unset(var) } else { efivar::set(var, &[attr, rest.to_le_bytes().to_vec()].concat()) };
    if let Err(e) = cleared {
        log!("cannot clear OsIndications: {e}");
    }
    true
}

/// Drops a kernel loaded earlier, so the reboot is the firmware's.
fn unload() -> io::Result<()> {
    const KEXEC_FILE_UNLOAD: libc::c_ulong = 1;
    let r = unsafe { libc::syscall(libc::SYS_kexec_file_load, -1, -1, 0, std::ptr::null::<u8>(), KEXEC_FILE_UNLOAD) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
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
    fn param() {
        assert_eq!(with_param("a psboot.root=X", ""), Some("a psboot.root=X".into()));
        let want = "a psboot.entry=2 psboot.menu=0";
        assert_eq!(with_param("a psboot.entry=1", "entry=2 menu=0"), Some(want.into()));
        assert_eq!(with_param("a", " ps5\n"), None);
        let shim = "psboot-shim psboot.ps5.shim_mode=1080p120 psboot.ps5.shim_hdcp=none";
        assert_eq!(
            with_param("a psboot.ps5.shim_mode=2160p60", shim),
            Some("a psboot.ps5.shim_mode=1080p120 psboot.ps5.shim_hdcp=none".into())
        );
    }

    #[test]
    fn firmware_setup_asked() {
        let d = std::env::temp_dir().join(format!("psboot-ps5-efivars-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let var = d.join(format!("OsIndications-{}", efivar::GLOBAL));
        let value = |n: u64| [&efivar::NV_BS_RT.to_le_bytes()[..], &n.to_le_bytes()].concat();
        assert!(!firmware_setup(&var), "no variable");
        fs::write(&var, value(4)).unwrap();
        assert!(!firmware_setup(&var));
        assert_eq!(fs::read(&var).unwrap(), value(4), "other indications stay");
        fs::write(&var, value(BOOT_TO_FW_UI | 4)).unwrap();
        assert!(firmware_setup(&var));
        assert_eq!(fs::read(&var).unwrap(), value(4), "only the setup's bit cleared");
        fs::write(&var, value(BOOT_TO_FW_UI)).unwrap();
        assert!(firmware_setup(&var));
        assert!(!var.exists(), "nothing else asked: removed");
        fs::write(&var, [7, 0, 0, 0, 1]).unwrap();
        assert!(!firmware_setup(&var), "too short");
        fs::remove_dir_all(&d).unwrap();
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
