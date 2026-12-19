//! ps5-install: the M.2 SSD's partitions and an install onto them, and stage-1's installer (`auto`).
use ps5_install::m2;
use ps5_install::platform::PS5;
use ps5_platform::gpt::ps5_table;
use ps5_platform::root::M2_ROOT;
use psboot_install::platform::{self, Platform, names};
use psboot_install::root::{self, Root};
use psboot_install::runtime::PLATFORM;
use psboot_install::target::Target;
use psboot_install::{Res, auto, config, log, me, method, net, store, target, udev};
use psboot_registry::size;
use std::path::Path;
use std::process::{Command, exit};

const USAGE: &str = "\
Installs a Linux image from an image list on the PS5's M.2 SSD. Run it on a PS5 started from a USB drive.

Usage:
  ps5-install init               partition the SSD, erasing it
  ps5-install install [IMAGE]    install IMAGE (default: the image this install follows) and boot from the SSD
  ps5-install method ARGS...     the image list's own commands, in its runtime (see the list's README);
                                 --target m2|usb in ARGS names the drive
  ps5-install store IMAGE --to DRIVE [--live]
                                 store IMAGE and the installer runtime, by the catalog's digests, in the image
                                 store (psboot/images/) on DRIVE, a FAT, exFAT or ext4 partition or the directory
                                 one is mounted on, for an install without the network
  ps5-install kernel [ROOT]      the platform kernel, which an image without a PS5 kernel boots, into the /var of
                                 ROOT (an install's root, mounted), else of this system; nothing when it is current

Options:
  -y, --yes                     do not ask
  --disk DEV                    the SSD (on a PS5, /dev/nvme0n1)
  --dry-run                     install: only look IMAGE and the runtime up in their registries
  --filesystem ext4|btrfs|xfs   install: the root's file system (default ext4)
  --label NAME                  install: the root's label (default ps5root-m2)
  --backend ostree|composefs    install: bootc's backend (default ostree); composefs needs the ESP init makes
  --to DRIVE                    store: where the image store is
  --catalog URL                 store: the catalog to read (default: the image list's)
  --live                        store: and IMAGE's live files beside it, for psboot's Try Linux… to boot it
                                from the drive without installing it
  --settings FILE               auto: the settings to follow (default: the loader's, at the initramfs' root)
  --net IFACE                   auto: the network is up on IFACE already (a loader's menu): no Wi-Fi or DHCP
  Images and runtimes in image stores on other drives are installed from there.
  Roots come from the image list's runtime.
  -h, --help                    show this";

/// sysexits.h's EX_USAGE. Not 2, which `auto` exits with for stage-1 to reboot.
const EXIT_USAGE: i32 = 64;

#[derive(Default)]
struct Args {
    yes: bool,
    dry: bool,
    help: bool,
    fs: String,
    label: Option<String>,
    backend: String,
    disk: Option<String>,
    to: Option<String>,
    catalog: Option<String>,
    settings: Option<String>,
    net: Option<String>,
    live: bool,
    words: Vec<String>,
}

impl Args {
    fn parse(argv: impl IntoIterator<Item = String>) -> Res<Args> {
        let mut a = Args::default();
        let mut argv = argv.into_iter();
        while let Some(arg) = argv.next() {
            if a.words.first().is_some_and(|w| w == "method") {
                a.words.push(arg);
                a.words.extend(argv);
                break;
            }
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
                _ => (arg.as_str(), None),
            };
            let mut value = || inline.clone().or_else(|| argv.next()).ok_or_else(|| format!("{name} needs a value"));
            let switch = || inline.is_none().then_some(true).ok_or_else(|| format!("{name} takes no value"));
            match name {
                "-y" | "--yes" => a.yes = switch()?,
                "--dry-run" => a.dry = switch()?,
                "--live" => a.live = switch()?,
                "-h" | "--help" => a.help = switch()?,
                "--filesystem" => a.fs = value()?,
                "--label" => a.label = Some(value()?),
                "--backend" => a.backend = value()?,
                "--disk" => a.disk = Some(value()?),
                "--to" => a.to = Some(value()?),
                "--catalog" => a.catalog = Some(value()?),
                "--settings" => a.settings = Some(value()?),
                "--net" => a.net = Some(value()?),
                "--" => {
                    a.words.extend(argv);
                    break;
                }
                n if n.starts_with('-') && n.len() > 1 => return Err(format!("unknown option {n}")),
                _ => a.words.push(arg),
            }
        }
        Ok(a)
    }
}

fn usage_error(msg: &str) -> ! {
    eprintln!("ps5-install: {msg}\n\n{USAGE}");
    exit(EXIT_USAGE)
}

/// What udev takes as it is in a property's value, besides letters and digits.
const UDEV_SAFE: &str = "#+-.:=@_";

/// A property's value as udev's blkid builtin gives it, so that no name or label on a disk starts a line of its own:
/// \xNN for what is not safe in a partition's name or type and in the _ENC values, `_` for it in the others.
fn udev_value(key: &str, v: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || UDEV_SAFE.contains(c) || !c.is_ascii();
    if !matches!(key, "ID_PART_ENTRY_NAME" | "ID_PART_ENTRY_TYPE") && !key.ends_with("_ENC") {
        let words: Vec<&str> = v.split_whitespace().collect();
        return words.join("_").chars().map(|c| if plain(c) || "/$%?,".contains(c) { c } else { '_' }).collect();
    }
    // A \xNN already there stays: a value encoded before is not encoded again.
    let hex = |at: usize| {
        v.as_bytes().get(at + 1..at + 4).is_some_and(|h| h[0] == b'x' && h[1..].iter().all(u8::is_ascii_hexdigit))
    };
    v.char_indices()
        .map(|(i, c)| match plain(c) || (c == '\\' && hex(i)) {
            true => c.to_string(),
            false => format!("\\x{:02x}", c as u8),
        })
        .collect()
}

fn main() {
    platform::set(&PS5);
    psboot_registry::set_hooks(psboot_registry::Hooks { log, progress: |_, _, _| {}, tick: || {} });
    // The copy in the runtime, which the method runs for the PS5's steps.
    if me() == Path::new(PLATFORM) {
        let step: Vec<String> = std::env::args().skip(1).collect();
        if let Err(e) = PS5.step(&step) {
            log(&e);
            exit(1);
        }
        exit(0);
    }
    let a = Args::parse(std::env::args().skip(1)).unwrap_or_else(|e| usage_error(&e));
    if a.help {
        println!("{USAGE}");
        exit(0);
    }
    let mut c = config::Config::from_env();
    c.disk = a.disk.clone().or(c.disk);
    c.settings = a.settings.clone().map_or(c.settings, Into::into);
    c.net = a.net.clone().or(c.net);
    config::set(c);
    let (yes, dry, label) = (a.yes, a.dry, a.label.as_deref().unwrap_or(M2_ROOT));
    let r = match a.words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["udev", name] => {
            for (k, v) in udev::props(name, ps5_table) {
                println!("{k}={}", udev_value(&k, &v));
            }
            Ok(())
        }
        // Root only for a partition, which it mounts.
        ["store", image] => match &a.to {
            Some(to) => store::command(image, to, a.catalog.as_deref(), a.live),
            None => usage_error("store needs --to DRIVE"),
        },
        // Writes where its user may.
        ["kernel", ref root @ ..] if root.len() < 2 => {
            psboot_install::kernel::command(root.first().copied(), Some(&ps5_install::platform::kernel_bundle()))
        }
        _ if unsafe { libc::geteuid() } != 0 => Err("run as root".into()),
        ["init"] => m2::init(yes),
        ["install", ref image @ ..] if image.len() < 2 => {
            Root::parse(&a.fs, label, &a.backend, None).and_then(|r| install(image.first().copied(), yes, dry, r))
        }
        ["method", ref args @ ..] if !args.is_empty() => method::run(args),
        ["auto", root] => auto::run(root),
        ["serve-log"] => auto::serve_log(),
        [event @ ("deconfig" | "bound" | "renew" | "leasefail" | "nak")] => {
            net::dhcp_event(event);
            Ok(())
        }
        [] => usage_error("no command"),
        _ => usage_error(&format!("unknown command: {}", a.words.join(" "))),
    };
    if let Err(e) = r {
        log(&e);
        exit(1);
    }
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
        return root::find_runtime(&root);
    }
    if let Some((what, e)) = root.look_up_the_rest(&image).first() {
        return Err(format!("{what}: {e}; it is in no image store either: {}", names().store_how));
    }
    target::install(&mut m2, &image, yes, &root)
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

    /// A name or label with a newline stays one property.
    #[test]
    fn udev_values_stay_on_their_line() {
        let name = "a root\nSYSTEMD_WANTS=x.service\\";
        assert_eq!(udev_value("ID_PART_ENTRY_NAME", name), "a\\x20root\\x0aSYSTEMD_WANTS=x.service\\x5c");
        assert_eq!(udev_value("ID_FS_LABEL", " a root\nX=1\t"), "a_root_X=1");
        for enc in ["ID_FS_LABEL_ENC", "ID_PART_ENTRY_NAME"] {
            assert_eq!(udev_value(enc, "a\\x20root/é\r"), "a\\x20root\\x2fé\\x0d");
        }
        for (k, v) in [("ID_PART_ENTRY_DISK", "259:0"), ("ID_FS_UUID", "1A2B-3C4D"), ("ID_PART_ENTRY_TYPE", "c12a-b")] {
            assert_eq!(udev_value(k, v), v);
        }
    }

    #[test]
    fn args() {
        let p = |v: &[&str]| Args::parse(v.iter().map(|s| s.to_string()));
        let a = p(&["install", "--label=x", "--filesystem", "btrfs", "-y", "img"]).unwrap();
        assert_eq!(
            (a.words, a.label.as_deref(), a.fs.as_str(), a.yes),
            (vec!["install".into(), "img".into()], Some("x"), "btrfs", true)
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
