//! The root to boot, and the payload's installer when this initramfs has it and its settings; the same installer
//! for psboot's "Install Linux…".
use ps5_platform::conf;
use ps5_platform::root::{INSTALLER, M2_ROOT, USB_ROOT};
use psboot::install::{Drive, Target};
use psboot::{Opts, Plugin, fail, log};
use psboot_images::settings::{self, get, on};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

/// Seconds to wait for the root: the installer's own SSD shows up at once.
const WAIT: u64 = 30;
const WAIT_INSTALLING: u64 = 10;
/// Seconds before the SSD's root is tried too, when no root was named.
const M2_AFTER: u64 = 10;
/// The installer's exit code for "no network": stage-1 reboots, PS5 OS starts again.
const OFFLINE: i32 = 2;
const PAUSE: Duration = Duration::from_secs(5);
/// The settings "Install Linux…" chose, which the installer follows.
const MENU_SETTINGS: &str = "/run/psboot-ps5-install.conf";

pub struct Installer;

fn installer() -> PathBuf {
    Path::new("/").join(INSTALLER)
}

/// The payload's settings for the installer, when this initramfs has both.
fn settings() -> Option<String> {
    let conf = fs::read_to_string(Path::new("/").join(conf::INSTALL)).ok();
    conf.filter(|_| installer().exists())
}

fn run(root: &str) -> bool {
    match Command::new(installer()).args(["auto", root]).status().map(|s| s.code()) {
        Ok(Some(0)) => true,
        Ok(Some(OFFLINE)) => {
            log!("rebooting in {} s", PAUSE.as_secs());
            sleep(PAUSE);
            fail(psboot::power(psboot::Power::Restart))
        }
        _ => false,
    }
}

/// The root the settings install, as psboot.root= names it: what the installer checks it was started for.
fn installs(conf: &str) -> String {
    let label = get(conf, settings::LABEL);
    match get(conf, settings::TARGET) {
        Some("usb") => format!("LABEL={}", label.unwrap_or(USB_ROOT)),
        _ => format!("LABEL={}", label.unwrap_or(M2_ROOT)),
    }
}

/// The root to wait for, and the one tried too after [`M2_AFTER`]: psboot.root= (`named`), else the USB drive's
/// root, then the SSD's. The installer's settings `conf` name the root it installs when they name a USB drive or a
/// label, over psboot.root= too; other settings, the SSD's root unless psboot.root= names one.
fn wanted(named: Option<&str>, conf: Option<&str>) -> (String, Option<String>) {
    let m2 = format!("LABEL={M2_ROOT}");
    match (named, conf) {
        (_, Some(c)) if get(c, settings::TARGET) == Some("usb") || get(c, settings::LABEL).is_some() => {
            (installs(c), None)
        }
        (Some(r), _) => (r.into(), None),
        (None, Some(_)) => (m2, None),
        (None, None) => (format!("LABEL={USB_ROOT}"), Some(m2)),
    }
}

/// The root [`wanted`] names, waited for. When it does not come: the installer puts it there when this initramfs has
/// the installer and its settings, else a root found by its partition type stands in for one not named.
fn find_root(o: &Opts) -> PathBuf {
    let conf = settings();
    let (root, fallback) = wanted(o.root.as_deref(), conf.as_deref());
    let mut install = conf.is_some();
    let wait = o.wait.unwrap_or(if install { WAIT_INSTALLING } else { WAIT });
    if conf.as_deref().is_some_and(|c| on(c, settings::DRYRUN)) {
        if !run(&root) {
            log!("the dry run failed");
        }
        log!("booting on in {} s", PAUSE.as_secs());
        sleep(PAUSE);
        install = false;
    }
    let named = o.root.is_some();
    let (wait, m2_after) = (Duration::from_secs(wait), Duration::from_secs(M2_AFTER));
    let dev = match &fallback {
        Some(f) => psboot::find_root(&[&root], m2_after.min(wait)).or_else(|| {
            let dev = psboot::find_root(&[&root, f], wait.saturating_sub(m2_after))?;
            if psboot::disk::find(&root).is_none() {
                log!("no psboot.root= and no {root}; booting {f}");
            }
            Some(dev)
        }),
        None => psboot::find_root(&[&root], wait),
    };
    if let Some(dev) = dev {
        return dev;
    }
    let wait = wait.as_secs();
    // The installer puts the root where it was asked to; a named root has no stand-in.
    if !install
        && !named
        && let Some(dev) = psboot::disk::by_type()
    {
        log!("no {root}; booting {} by its partition type", dev.display());
        return dev;
    }
    if install {
        log!("root {root} not found after {wait}s; running the installer");
        if !run(&root) {
            fail("the installer failed");
        }
        if let Some(dev) = psboot::disk::find(&root) {
            return dev;
        }
    }
    fail(format!("root {root} not found after {wait}s"))
}

impl Plugin for Installer {
    fn name(&self) -> &'static str {
        "ps5-installer"
    }

    fn no_menu(&self) -> bool {
        settings().is_some()
    }

    /// A network root is the network plugin's.
    fn find_root(&self, o: &Opts) -> Option<PathBuf> {
        (o.root.as_deref() != Some("net")).then(|| find_root(o))
    }

    fn installer(&self) -> Option<&'static dyn psboot::install::Installer> {
        installer().exists().then_some(&MENU as &dyn psboot::install::Installer)
    }
}

/// ps5-install for psboot's "Install Linux…": the M.2 SSD and USB drives, `auto` with the menu's settings on
/// psboot's network; and `store`, which saves an image (with its live files, for "Try Linux…") in the image store on
/// a USB drive's partition.
struct Menu;

static MENU: Menu = Menu;

/// What the installer installs to of `drives`: the M.2 SSD, the PS5's only NVMe disk, and USB drives.
fn targets(drives: &[Drive]) -> Vec<Target> {
    let target = |d: &Drive| {
        let (what, target) = match (ps5_platform::root::is_m2(&d.name), d.usb) {
            (true, _) => ("M.2 SSD", "m2"),
            (false, true) => ("USB drive", "usb"),
            _ => return None,
        };
        let (drive, size) = (settings::DRIVE, settings::DRIVE_SIZE);
        let settings = format!("{}={target}\n{drive}={}\n{size}={}\n", settings::TARGET, d.name, d.size);
        Some(Target { drive: d.name.clone(), what: what.into(), settings, running: false })
    };
    drives.iter().filter_map(target).collect()
}

/// Readable by root only.
fn write_private(path: &str, text: &str) -> std::io::Result<()> {
    let _ = fs::remove_file(path);
    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(text.as_bytes())
}

impl psboot::install::Installer for Menu {
    fn list(&self) -> &'static str {
        "ps5"
    }

    fn store_how(&self) -> &'static str {
        "store one on a USB drive (the payload's \"Download to the USB drive for an offline install\", or \
         ps5-install store IMAGE --to DRIVE in Linux)"
    }

    fn targets(&self, drives: &[Drive]) -> Vec<Target> {
        targets(drives)
    }

    fn start(&self, conf: &str, net: Option<&str>) -> Result<Child, String> {
        write_private(MENU_SETTINGS, conf).map_err(|e| format!("{MENU_SETTINGS}: {e}"))?;
        let mut c = Command::new(installer());
        c.args(["auto", &installs(conf), "--settings", MENU_SETTINGS]);
        if let Some(n) = net {
            c.args(["--net", n]);
        }
        spawn(c)
    }

    /// Both `auto` and `store` stop at their next safe point.
    fn cancel(&self) {
        let _ = fs::write(psboot_install::auto::CANCEL, "");
    }

    fn stores(&self) -> bool {
        true
    }

    /// On psboot's network, up already: its resolv.conf is the system's.
    fn store(&self, image: &str, dev: &str, live: bool) -> Result<Child, String> {
        let mut c = Command::new(installer());
        c.args(store_args(image, dev, live));
        spawn(c)
    }
}

/// `ps5-install store IMAGE --to DEV [--live]`; `--` before IMAGE, which is the catalog's.
fn store_args(image: &str, dev: &str, live: bool) -> Vec<String> {
    let mut a: Vec<String> = ["store", "--to", dev].map(String::from).into();
    if live {
        a.push("--live".into());
    }
    a.extend(["--".into(), image.into()]);
    a
}

fn spawn(mut c: Command) -> Result<Child, String> {
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c.spawn().map_err(|e| format!("{}: {e}", installer().display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(name: &str, size: u64, usb: bool) -> Drive {
        Drive { name: name.into(), size, usb, ..Default::default() }
    }

    #[test]
    fn the_ssd_and_usb_drives() {
        let drives =
            [drive("nvme0n1", 2_000_398_934_016, false), drive("sda", 32_017_047_552, true), drive("sdb", 1, false)];
        let t = targets(&drives);
        let got: Vec<(&str, &str, &str)> =
            t.iter().map(|t| (t.drive.as_str(), t.what.as_str(), t.settings.as_str())).collect();
        assert_eq!(
            got,
            [
                ("nvme0n1", "M.2 SSD", "target=m2\ndrive=nvme0n1\ndrive_size=2000398934016\n"),
                ("sda", "USB drive", "target=usb\ndrive=sda\ndrive_size=32017047552\n"),
            ]
        );
        assert!(t.iter().all(|t| !t.running));
        assert_eq!(installs(&format!("image=x\n{}", t[0].settings)), "LABEL=ps5root-m2");
        assert_eq!(installs(&format!("image=x\n{}", t[1].settings)), "LABEL=ps5root");
        assert_eq!(installs("target=usb\nlabel=mine\n"), "LABEL=mine");
        assert_eq!(installs("target=m2\nlabel=mine\n"), "LABEL=mine");
    }

    #[test]
    fn the_root_wanted() {
        let (usb, m2) = ("LABEL=ps5root".to_string(), "LABEL=ps5root-m2".to_string());
        assert_eq!(wanted(None, None), (usb.clone(), Some(m2.clone())));
        assert_eq!(wanted(Some("UUID=a"), None), ("UUID=a".into(), None));
        assert_eq!(wanted(None, Some("target=m2\n")), (m2.clone(), None));
        assert_eq!(wanted(Some("UUID=a"), Some("target=m2\n")), ("UUID=a".into(), None), "psboot.root= stays");
        assert_eq!(wanted(Some("UUID=a"), Some("target=usb\n")), (usb, None));
        assert_eq!(wanted(Some("UUID=a"), Some("target=m2\nlabel=mine\n")), ("LABEL=mine".into(), None));
        assert_eq!(wanted(None, Some("label=mine\n")), ("LABEL=mine".into(), None));
    }

    #[test]
    fn the_store_command() {
        assert_eq!(
            store_args("ghcr.io/o/ps5-bazzite:stable", "/dev/sda2", true),
            ["store", "--to", "/dev/sda2", "--live", "--", "ghcr.io/o/ps5-bazzite:stable"]
        );
        assert_eq!(store_args("-x", "/dev/sdb1", false), ["store", "--to", "/dev/sdb1", "--", "-x"]);
    }
}
