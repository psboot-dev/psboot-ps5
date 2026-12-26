//! `psboot-ps5 load`, before a reboot: the kernel it kexecs into.
use crate::count::COUNTER;
use crate::firmware::{BUNDLE_FIRMWARE, HANDED_ON, IW620, KEPT_PAIRINGS, bt_sync, in_front};
use crate::{fat, opt};
use ps5_platform::root::{CONNECTION, PSBOOT_EFI};
use ps5_platform::{CMDLINE_TXT, DEFAULT_CMDLINE, boot_files};
use psboot::cpio::{Entry, FILE, with_dirs};
use psboot::{cmdline, kexec, log};
use psboot_bootc_layout::next;
use psboot_bootc_layout::reboot::{self as warm, PARAM};
use psboot_formats::kernel_bundle;
use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};

/// psboot's arguments `args` with the reboot parameter `param` (`systemctl reboot --reboot-argument=<param>`) applied.
/// The word [`FIRMWARE`] gives None. [`load`] acts on the word `psboot-shim` itself.
fn with_param(args: &str, param: &str) -> Option<String> {
    warm::with_param(args, param, &[FIRMWARE], &[SHIM])
}

/// `reboot ps5`: a firmware reboot, back to the PS5 OS.
const FIRMWARE: &str = "ps5";
/// `reboot psboot-shim`: the FAT's uboot-shim, U-Boot and psboot.efi as at a cold boot, the display off first: tests
/// the shim without the PS5 OS.
const SHIM: &str = "psboot-shim";

/// Where [`load`] mounts a FAT the system does not.
const OTHER_FAT: &CStr = c"/run/psboot-ps5-fat";

/// This command where an image has it: its psboot is the PS5's.
const COMMAND: &str = "usr/libexec/ps5/psboot-ps5";

/// The uboot-shim and psboot.efi beside each other.
fn pair(efi: PathBuf) -> Option<(PathBuf, PathBuf)> {
    let shim = efi.with_file_name(ps5_platform::UBOOT_SHIM);
    (efi.is_file() && shim.is_file()).then_some((shim, efi))
}

/// A deployment's psboot: the uboot-shim and psboot.efi it ships, None when it has none for the PS5.
fn shipped(root: &Path) -> Option<(PathBuf, PathBuf)> {
    pair(root.join(PSBOOT_EFI)).filter(|_| root.join(COMMAND).is_file())
}

/// The deployment the next boot starts, the staged or queued rollback one, and the uboot-shim and psboot.efi it
/// ships, else the running one's or the platform kernel's bundle's. The returned Next keeps a composefs one mounted.
fn next_boot() -> (Option<(PathBuf, PathBuf)>, Option<next::Next>) {
    let n = next::find(Path::new("/run/psboot-ps5-next/next"));
    let files = next_files(n.as_ref().map(|n| n.root.as_path()), Path::new("/"));
    (files.or_else(|| pair(Path::new("/var").join(kernel_bundle::DIR).join(kernel_bundle::EFI[0]))), n)
}

/// The psboot that deployment `next` ships, else the one of the running root `running`.
fn next_files(next: Option<&Path>, running: &Path) -> Option<(PathBuf, PathBuf)> {
    let files = next.and_then(shipped);
    match (next, &files) {
        (Some(n), Some(_)) => log!("the next deployment's psboot: {}", n.display()),
        (Some(n), None) => log!("{}: no psboot; the running one's", n.display()),
        (None, _) => {}
    }
    files.or_else(|| shipped(running))
}

/// Reboots kexec into stage-1, so they stay in Linux; `--firmware-setup` and `reboot ps5` are a firmware reboot,
/// back to the PS5 OS. A poweroff loads nothing. Either way a deployment not booted yet gets its tries.
pub fn load() -> Result<(), String> {
    let mut b = ps5_platform::fat_dir();
    COUNTER.forget_inherited();
    // next keeps the next deployment mounted until the kernel is loaded.
    let (mut next_files, next) = next_boot();
    if let Some(n) = &next {
        COUNTER.add_tries(n);
    }
    if warm::shutdown_powers_off() {
        log!("powering off: no kernel to load");
        return Ok(());
    }
    let param = fs::read_to_string(PARAM).unwrap_or_default();
    if let Some(why) = firmware(warm::firmware_setup_asked(), &param) {
        log!("{why}: firmware reboot");
        return warm::unload().map_err(|e| format!("kexec unload: {e}"));
    }
    let mut fat = boot_files(&b);
    let cmdline = cmdline();
    let txt = |fat: &Option<_>, b: &Path| fat.as_ref().and_then(|_| fs::read_to_string(b.join(CMDLINE_TXT)).ok());
    let mut txt_there = txt(&fat, &b);
    // A live image, or a system that its own installer just put there, has no psboot and mounts no FAT of ours.
    if fat.is_none()
        && next_files.is_none()
        && let Some(dir) = fat::mount_any(OTHER_FAT)
    {
        log!("no psboot in this system: the one on a FAT");
        match root(&cmdline) {
            Some(_) => next_files = boot_files(&dir),
            // As a cold boot of that FAT.
            None => {
                (fat, b) = (boot_files(&dir), dir);
                txt_there = txt(&fat, &b).or_else(|| Some(DEFAULT_CMDLINE.into()));
            }
        }
    }
    let shim = param.split_whitespace().any(|w| w == SHIM);
    if shim {
        cold_display(fat.is_some(), &b);
    }
    let missing = match (fat.is_some(), txt_there.is_some()) {
        (true, true) => None,
        (true, false) => Some(CMDLINE_TXT),
        (false, _) => Some("boot files"),
    };
    let found = Found { fat, txt: txt_there, next: next_files, cmdline: &cmdline, param: &param };
    let Some(Load { kernel, initrd, args }) = plan(found, |a| started_from(a, &b), psboot::ui::key_down) else {
        let m = missing.unwrap_or_default();
        log!("no {m} in {}, and no psboot shipped or no root=; the reboot will not use kexec", b.display());
        return Ok(());
    };
    if let Some(m) = missing {
        log!("no {m} in {}, using {}", b.display(), kernel.display());
    }
    let args = opt::with_gpu_on(&args, !shim && opt::gpu_on());
    // On the platform kernel's bundle they are in memory only.
    let handed = Path::new("/run").join(HANDED_ON);
    let kept = if handed.is_file() { handed } else { Path::new("/var").join(KEPT_PAIRINGS) };
    let joined = Path::new("/run/psboot-ps5-initrd.img");
    let loaded = kexec::load(&kernel, &with_handed(&initrd, &kept, Path::new(BUNDLE_FIRMWARE), joined), &args);
    // The kernel has its copy: the link keys stay in no other file.
    let _ = fs::remove_file(joined);
    loaded.map_err(|e| format!("kexec: {e}"))?;
    // Last: a pad's held key is read above. A MediaTek chip that was left on may not come up on USB again.
    psboot_bt::stop();
    Ok(())
}

/// Why the reboot goes to the firmware: `--firmware-setup`, or [`FIRMWARE`] in the reboot parameter `param`.
fn firmware(setup: bool, param: &str) -> Option<&'static str> {
    if setup {
        Some("the firmware's setup asked for")
    } else {
        param.split_whitespace().any(|w| w == FIRMWARE).then_some("reboot ps5")
    }
}

/// The root on this kernel's command line, None for a live image's.
fn root(cmdline: &str) -> Option<&str> {
    cmdline.split_whitespace().filter_map(|a| a.strip_prefix("root=")).next_back().filter(|r| !r.starts_with("live:"))
}

/// What [`load`] found for [`plan`].
struct Found<'a> {
    /// The FAT's boot files, and its cmdline.txt when it has them.
    fat: Option<(PathBuf, PathBuf)>,
    txt: Option<String>,
    /// The next deployment's shipped psboot, else the running one's.
    next: Option<(PathBuf, PathBuf)>,
    /// This kernel's command line, and the reboot parameter.
    cmdline: &'a str,
    param: &'a str,
}

/// The shim, the UKI it starts and psboot's arguments.
#[derive(Debug, PartialEq)]
struct Load {
    kernel: PathBuf,
    initrd: PathBuf,
    args: String,
}

/// The FAT's psboot with its cmdline.txt, which `started_from` names the FAT on; without cmdline.txt the next
/// deployment's psboot (`reboot psboot-shim`: the FAT's) with this kernel's root= as psboot.root=. Then the reboot
/// parameter, and psboot's menu when `held`. None when there is no psboot or no root= for it.
fn plan(f: Found, started_from: impl FnOnce(&str) -> String, held: impl FnOnce() -> bool) -> Option<Load> {
    let shim = f.param.split_whitespace().any(|w| w == SHIM);
    let ((kernel, initrd), args) = match (f.fat, f.txt) {
        (Some(files), Some(txt)) => (files, started_from(ps5_platform::cmdline::line(&txt))),
        (fat, _) => {
            let files = if shim && fat.is_some() { fat } else { f.next }?;
            (files, format!("psboot.root={}", root(f.cmdline)?))
        }
    };
    let mut args = with_param(&args, f.param).unwrap_or(args);
    // Held as the reboot goes, as a key held as psboot starts: the next psboot sees only keyboards up by then.
    if held() {
        log!("a key is held: psboot's menu next");
        args = with_param(&args, &format!("menu={}", ps5_platform::arg::MENU_WAITS)).unwrap_or(args);
    }
    Some(Load { kernel, initrd, args })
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
        Some(u) => ps5_platform::cmdline::set(args, &opt::arg(opt::STARTED_FROM), &format!("UUID={u}")),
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
    let p = Path::new(opt::KEEP_DISPLAY_PARAM);
    if p.exists()
        && let Err(e) = fs::write(p, "0")
    {
        log!("reboot psboot-shim: {}: {e}", p.display());
    }
    log!("reboot psboot-shim: {}'s shim, the display off first", b.display());
}

/// The initrd with what the loader hands over in front, as it does: psboot knows it after a warm reboot too. The
/// pairings stage-1 kept or handed on, Wi-Fi networks only from a psboot/connection.json the user put next to psboot;
/// and the IW620 firmware in `firmware`, which a system on the bundle may have in memory only.
fn with_handed(initrd: &Path, kept: &Path, firmware: &Path, out: &Path) -> PathBuf {
    let json = fs::read(kept).ok().and_then(|k| bt_sync(&k));
    let fw = fs::read(firmware.join(IW620)).ok().filter(|d| !d.is_empty());
    let name = format!("lib/firmware/{IW620}");
    let json = json.iter().map(|d| Entry::new(CONNECTION, FILE | 0o600, d));
    let entries: Vec<_> = json.chain(fw.iter().map(|d| Entry::new(&name, FILE | 0o644, d))).collect();
    if entries.is_empty() {
        return initrd.into();
    }
    match in_front(with_dirs(entries), initrd, out, 0o600) {
        Ok(_) => out.into(),
        Err(e) => {
            log!("{}: {e}; the pairings and the Wi-Fi firmware are not handed over", out.display());
            initrd.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_reboot() {
        assert_eq!(firmware(true, ""), Some("the firmware's setup asked for"));
        assert_eq!(firmware(false, "psboot.entry=a ps5\n"), Some("reboot ps5"));
        assert_eq!(firmware(false, "ps5x psboot.root=ps5 psboot-shim"), None);
        assert_eq!(firmware(false, ""), None);
    }

    #[test]
    fn what_a_reboot_loads() {
        let files = |d: &str| Some((PathBuf::from(format!("{d}/shim")), PathBuf::from(format!("{d}/uki"))));
        let load = |d: &str, args: &str| {
            let (kernel, initrd) = files(d).unwrap();
            Some(Load { kernel, initrd, args: args.into() })
        };
        let from = |a: &str| format!("{a} psboot.ps5.started_from=UUID=F");
        let plan = |fat: &str, txt: Option<&str>, next: &str, cmdline: &str, param: &str, held: bool| {
            let found = Found {
                fat: files(fat).filter(|_| !fat.is_empty()),
                txt: txt.map(String::from),
                next: files(next).filter(|_| !next.is_empty()),
                cmdline,
                param,
            };
            plan(found, from, || held)
        };
        let root = "BOOT_IMAGE=x root=UUID=a rw root=UUID=r";
        let with_txt = "quiet psboot.root=LABEL=x\r\nquiet psboot.menu=0\n";
        let fat_args = "quiet psboot.root=LABEL=x psboot.ps5.started_from=UUID=F";
        assert_eq!(plan("fat", Some(with_txt), "next", root, "", false), load("fat", fat_args));
        assert_eq!(
            plan("fat", Some(with_txt), "", "", "psboot.entry=e root=LABEL=y nonsense", false),
            load("fat", "quiet psboot.ps5.started_from=UUID=F psboot.entry=e psboot.root=LABEL=y"),
            "the reboot parameter"
        );
        assert_eq!(plan("fat", None, "next", root, "", false), load("next", "psboot.root=UUID=r"), "no cmdline.txt");
        assert_eq!(plan("", None, "next", root, "", false), load("next", "psboot.root=UUID=r"), "no FAT");
        assert_eq!(plan("fat", None, "next", root, "psboot-shim", false), load("fat", "psboot.root=UUID=r"));
        assert_eq!(plan("", None, "next", root, "psboot-shim", false), load("next", "psboot.root=UUID=r"));
        assert_eq!(plan("fat", None, "next", "rw", "", false), None, "no root=");
        assert_eq!(plan("fat", None, "", root, "", false), None, "no psboot shipped");
        assert_eq!(super::root("root=UUID=a rd.live.image root=live:CDLABEL=Fedora-WS-Live-45"), None);
        let menu = format!("{fat_args} psboot.menu={}", u64::MAX);
        assert_eq!(plan("fat", Some(with_txt), "", "", "menu=3", true), load("fat", &menu), "a key held");
    }

    #[test]
    fn next_deployments_psboot() {
        let d = std::env::temp_dir().join(format!("psboot-ps5-next-{}", std::process::id()));
        let (next, running, bare) = (d.join("next"), d.join("running"), d.join("bare"));
        let shim = Path::new(PSBOOT_EFI).with_file_name(ps5_platform::UBOOT_SHIM);
        let write = |f: PathBuf| {
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "").unwrap();
        };
        for r in [&next, &running] {
            [Path::new(PSBOOT_EFI), &shim, Path::new(COMMAND)].into_iter().for_each(|f| write(r.join(f)));
        }
        // psboot's own package, for a PC.
        [Path::new(PSBOOT_EFI), &shim].into_iter().for_each(|f| write(bare.join(f)));
        let of = |r: &Path| shipped(r).unwrap();
        assert_eq!(next_files(Some(&next), &running), Some(of(&next)));
        assert_eq!(next_files(Some(&bare), &running), Some(of(&running)), "a next deployment without psboot");
        assert_eq!(next_files(None, &running), Some(of(&running)));
        assert_eq!(next_files(Some(&bare), &bare), None);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn pairings_in_front() {
        let d = std::env::temp_dir().join(format!("psboot-ps5-reboot-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let (initrd, kept, out) = (d.join("initrd.img"), d.join("ps5-bt-sync.json"), d.join("out.img"));
        let fw = d.join("firmware");
        fs::write(&initrd, b"MZ rest").unwrap();
        assert_eq!(with_handed(&initrd, &kept, &fw, &out), initrd, "nothing kept");
        fs::write(&kept, br#"{"version":2,"devices":[]}"#).unwrap();
        assert_eq!(with_handed(&initrd, &kept, &fw, &out), initrd, "no pairings");
        let pad = r#"{"peer":"A0:5A:5E:01:02:03","type":4,"key":"00112233445566778899AABBCCDDEEFF"}"#;
        let edited = format!(r#"{{"version":2,"devices":[{pad}],"networks":[{{"ssid":"Home","psk":"secret"}}]}}"#);
        fs::write(&kept, &edited).unwrap();
        let got = fs::read(with_handed(&initrd, &kept, &fw, &out)).unwrap();
        // The shim finds the UKI right after the archive's end, as after the loader's.
        let (archive, rest) = got.split_at(got.len() - 7);
        assert!(rest == b"MZ rest" && archive.len() % 4 == 0);
        let entries = psboot::cpio::read(archive).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name).collect();
        assert_eq!(names, ["psboot", "psboot/connection.json"]);
        let j: serde_json::Value = serde_json::from_slice(entries[1].data).unwrap();
        assert_eq!(j["devices"], serde_json::from_str::<serde_json::Value>(&format!("[{pad}]")).unwrap());
        assert!(j.get("networks").is_none(), "never Wi-Fi networks: {j}");
        fs::create_dir_all(fw.join("nxp")).unwrap();
        fs::write(fw.join(IW620), "firmware").unwrap();
        let got = fs::read(with_handed(&initrd, &d.join("none"), &fw, &out)).unwrap();
        let entries = psboot::cpio::read(got.strip_suffix(b"MZ rest").unwrap()).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name).collect();
        assert_eq!(names, ["lib", "lib/firmware", "lib/firmware/nxp", &format!("lib/firmware/{IW620}")]);
        fs::remove_dir_all(&d).unwrap();
    }
}
