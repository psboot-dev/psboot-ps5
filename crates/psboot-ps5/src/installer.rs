//! The root to boot, and the payload's installer when this initramfs has it and its settings.
use ps5_platform::conf;
use ps5_platform::root::{INSTALLER, M2_ROOT, USB_ROOT};
use psboot::{Opts, Plugin, fail, log};
use psboot_images::settings::{self, get, on};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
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

/// psboot.root=, else the USB drive's root, then the SSD's; the installer's settings may name another, or
/// have the installer put it there first.
fn find_root(o: &Opts) -> PathBuf {
    let (mut root, mut fallback) = match &o.root {
        Some(r) => (r.clone(), None),
        None => (format!("LABEL={USB_ROOT}"), Some(format!("LABEL={M2_ROOT}"))),
    };
    let conf = settings();
    let mut install = conf.is_some();
    let wait = o.wait.unwrap_or(if install { WAIT_INSTALLING } else { WAIT });
    if let Some(conf) = &conf {
        let label = get(conf, settings::LABEL);
        if get(conf, settings::TARGET) == Some("usb") {
            (root, fallback) = (format!("LABEL={}", label.unwrap_or(USB_ROOT)), None);
        } else if let Some(l) = label {
            (root, fallback) = (format!("LABEL={l}"), None);
        } else if let Some(f) = fallback.take() {
            root = f;
        }
        if on(conf, settings::DRYRUN) {
            if !run(&root) {
                log!("the dry run failed");
            }
            log!("booting on in {} s", PAUSE.as_secs());
            sleep(PAUSE);
            install = false;
        }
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
}
