//! ps5-install: the M.2 SSD's partitions and an install onto them, and stage-1's installer (`auto`).
use ps5_install::platform::PS5;
use ps5_install::{m2, plain, switch};
use ps5_platform::gpt::ps5_table;
use ps5_platform::root::M2_ROOT;
use psboot_install::{
    Args, Config, Program, Res, Root, Target, as_root, find_runtime, get_partitioner, log, main_with, names, udev_props,
};
use psboot_registry::size;
use std::process::Command;

const USAGE: &str = "\
Installs a Linux image (bootc) on the PS5's M.2 SSD. Run it on a PS5 started from a USB drive.

Usage:
  ps5-install init               partition the SSD, erasing it
  ps5-install plain [--undo]     make the SSD a disk like any other to the kernel, for other systems' own installers;
                                 what is on it stays
  ps5-install partitioner        download the partitioning tool into RAM
  ps5-install partition DRIVE [--erase] [-- PROGRAM ARGS...]
                                 run it, or PROGRAM, on the SSD's free space and Linux partitions (PSBOOT_DISKS:
                                 their nodes); with --erase, the SSD, which has no Linux yet, erased first
  ps5-install install [IMAGE]    install IMAGE (default: the image this install follows) and boot from the SSD
  ps5-install method ARGS...     the runtime's own commands (psboot's docs/contracts.md);
                                 --target m2|usb in ARGS names the drive
  ps5-install store IMAGE --to DRIVE [--live]
                                 store IMAGE, the installer runtime and, if IMAGE needs it, the platform kernel in
                                 the image store (psboot/images/) on DRIVE, a FAT, exFAT or ext4 partition or the
                                 directory one is mounted on, for an install without the network
  ps5-install kernel [ROOT]      the platform kernel, which an image without a PS5 kernel boots, into the /var of
                                 ROOT (an install's root, mounted), else of this system; nothing when it is current
  ps5-install kernel --to DIR    the same into psboot's directory on the FAT, DIR, for other systems' installer images
  ps5-install switch [IMAGE]     this ps5-* system onto the image it is made from (or IMAGE), on the platform kernel:
                                 the bundle, then bootc switch, for the next start

Options:
  -y, --yes                     do not ask
  --disk DEV                    the SSD (on a PS5, /dev/nvme0n1)
  --dry-run                     install: only look IMAGE and the runtime up in their registries
  --filesystem ext4|btrfs|xfs   install: the root's file system (default ext4)
  --label NAME                  install: the root's label (default ps5root-m2)
  --backend ostree|composefs    install: bootc's backend (default ostree); composefs needs the ESP init makes
  --to DRIVE                    store: where the image store is
  --live                        store: and IMAGE's live files beside it, for psboot's \"Try without installing\" to
                                boot it from the drive
  --settings FILE               auto: the settings to follow (default: the loader's, at the initramfs' root)
  --net IFACE                   auto: the network is up on IFACE already (a loader's menu): no Wi-Fi or DHCP
  Images and runtimes in image stores on other drives are installed from there.
  -h, --help                    show this";

/// The PS5's installer program: the M.2 SSD's commands beside every installer's.
struct Ps5Install;

impl Program for Ps5Install {
    fn command(&self) -> &'static str {
        "ps5-install"
    }

    fn usage(&self) -> &'static str {
        USAGE
    }

    fn options(&self) -> &'static [(&'static str, bool)] {
        &[
            ("--dry-run", false),
            ("--filesystem", true),
            ("--label", true),
            ("--backend", true),
            ("--disk", true),
            ("--erase", false),
            ("--undo", false),
        ]
    }

    /// Its lines in the log, and no progress lines.
    fn registry_hooks(&self) -> psboot_registry::Hooks {
        psboot_registry::Hooks { log, progress: |_, _, _| {}, tick: || {} }
    }

    /// A line of the log, as the method's own lines are.
    fn step_failed(&self, e: &str) {
        log(e);
    }

    fn kernel_bundle(&self, _: &Args) -> Option<String> {
        Some(ps5_install::platform::ours(std::env::var(ps5_install::platform::ENV).ok().as_deref()))
    }

    fn config(&self, a: &Args, c: &mut Config) {
        c.disk = a.value("--disk").map(String::from).or(c.disk.take());
    }

    fn run(&self, a: &Args, words: &[&str]) -> Option<Res> {
        let r = match words {
            ["udev", name] => {
                for (k, v) in udev_props(name, ps5_table) {
                    println!("{k}={v}");
                }
                if m2::kept_from_live(name, &std::fs::read_to_string("/proc/cmdline").unwrap_or_default()) {
                    println!("PS5_M2_READ_ONLY=1");
                }
                Ok(())
            }
            ["init"] => as_root().and_then(|()| m2::init(a.yes)),
            ["plain"] => as_root().and_then(|()| plain::command(a.switch("--undo"), a.yes)),
            ["partitioner"] => as_root().and_then(|()| get_partitioner()),
            ["partition", drive, program @ ..] => {
                as_root().and_then(|()| ps5_install::partition(drive, a.switch("--erase"), program))
            }
            ["install", image @ ..] if image.len() < 2 => as_root().and_then(|()| {
                let (fs, backend) = (a.value("--filesystem").unwrap_or(""), a.value("--backend").unwrap_or(""));
                let label = a.value("--label").unwrap_or(M2_ROOT);
                Root::parse(fs, label, backend, None)
                    .and_then(|r| install(image.first().copied(), a.yes, a.switch("--dry-run"), r))
            }),
            ["switch", image @ ..] if image.len() < 2 => {
                as_root().and_then(|()| switch::command(image.first().copied(), a.yes, followed_image))
            }
            _ => return None,
        };
        Some(r)
    }
}

fn main() {
    main_with(&PS5, &Ps5Install)
}

/// `install`: on the M.2 SSD, the one target the command line has; what image stores have from them.
fn install(image: Option<&str>, yes: bool, dry: bool, mut root: Root) -> Res {
    let image = match image {
        Some(i) => i.to_string(),
        None => followed_image()?,
    };
    let mut m2 = m2::M2::new(m2::Fat::from_env());
    root.look_in_stores(&image, &m2.parts())?;
    if dry {
        match &root.stored.image {
            Some(l) => log(&format!("{image}: {} MiB in {l}; dry run, nothing written", l.size() >> 20)),
            None => log(&format!("{image}: {} MiB to download; dry run, nothing written", size(&image)? >> 20)),
        }
        return find_runtime(&root);
    }
    if let Some((what, e)) = root.look_up_the_rest(&image).first() {
        return Err(format!("{what}: {e}; it is in no image store either: {}", names().words.store_how()));
    }
    psboot_install::install(&mut m2, &image, yes, &root)
}

fn followed_image() -> Res<String> {
    Command::new("bootc")
        .args(["status", "--format=json"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
        .and_then(|v| v["spec"]["image"]["image"].as_str().map(str::to_string))
        .ok_or_else(|| "cannot tell which image this install follows (bootc status); name one".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        let p = |v: &[&str]| Args::parse(v.iter().map(|s| s.to_string()), Ps5Install.options());
        let a = p(&["install", "--label=x", "--filesystem", "btrfs", "-y", "img"]).unwrap();
        assert_eq!(
            (a.value("--label"), a.value("--filesystem"), a.yes, a.words.clone()),
            (Some("x"), Some("btrfs"), true, vec!["install".to_string(), "img".into()])
        );
        assert_eq!(p(&["--", "-x"]).unwrap().words, ["-x"]);
        let a = p(&["auto", "LABEL=ps5root", "--settings", "/run/x.conf", "--net=eth0"]).unwrap();
        assert_eq!((a.settings.as_deref(), a.net.as_deref()), (Some("/run/x.conf"), Some("eth0")));
        assert_eq!(p(&["-y", "method", "migrate", "--finish"]).unwrap().words, ["method", "migrate", "--finish"]);
        assert_eq!(p(&["install", "--frobnicate"]).err().as_deref(), Some("unknown option --frobnicate"));
        assert_eq!(p(&["install", "--label"]).err().as_deref(), Some("--label needs a value"));
        assert_eq!(p(&["install", "--yes=1"]).err().as_deref(), Some("--yes takes no value"));
        let a = p(&["store", "img", "--to", "/dev/sdb1", "--live"]).unwrap();
        assert_eq!((a.words, a.to.as_deref(), a.live), (vec!["store".into(), "img".into()], Some("/dev/sdb1"), true));
        // As psboot's menu starts it.
        let a = p(&["store", "--to", "/dev/sda2", "--live", "--", "img"]).unwrap();
        assert_eq!((a.words, a.to.as_deref(), a.live), (vec!["store".into(), "img".into()], Some("/dev/sda2"), true));
    }
}
