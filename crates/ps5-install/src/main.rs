//! ps5-install: the M.2 SSD's partitions and an install onto them, and stage-1's installer (`auto`).
use ps5_install::root::{self, Root};
use ps5_install::runtime::PLATFORM;
use ps5_install::{Res, auto, config, log, m2, me, method, net, target};
use ps5_platform::root::M2_ROOT;
use ps5_registry::{disk, find_layer};
use std::path::Path;
use std::process::{Command, exit};

const USAGE: &str = "\
Installs a Linux image from an image list on the PS5's M.2 SSD. Run it on a PS5 started from a USB drive.

Usage:
  ps5-install init               partition the SSD, erasing it
  ps5-install install [IMAGE]    install IMAGE (default: the image this install follows) and boot from the SSD
  ps5-install method ARGS...     the image list's own commands, in its runtime (see the list's README);
                                 --target m2|usb in ARGS names the drive

Options:
  -y, --yes                     do not ask
  --disk DEV                    the SSD (on a PS5, /dev/nvme0n1)
  --dry-run                     install: only look IMAGE up in its registry
  --filesystem ext4|btrfs|xfs   install: the root's file system (default ext4)
  --label NAME                  install: the root's label (default ps5root-m2)
  --backend ostree|composefs    install: bootc's backend (default ostree); composefs needs the ESP init makes
  Roots but ext4 on ostree come from the image list's runtime.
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
                "-h" | "--help" => a.help = switch()?,
                "--filesystem" => a.fs = value()?,
                "--label" => a.label = Some(value()?),
                "--backend" => a.backend = value()?,
                "--disk" => a.disk = Some(value()?),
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

fn main() {
    ps5_registry::set_hooks(ps5_registry::Hooks { log, progress: |_, _, _| {}, tick: || {} });
    // The copy in the runtime, which the method runs for the PS5's steps.
    if me() == Path::new(PLATFORM) {
        let step: Vec<String> = std::env::args().skip(1).collect();
        if let Err(e) = method::platform(&step) {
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
    config::set(c);
    let (yes, dry, label) = (a.yes, a.dry, a.label.as_deref().unwrap_or(M2_ROOT));
    let r = match a.words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["udev", name] => {
            for (k, v) in ps5_platform::udev::props(name) {
                println!("{k}={v}");
            }
            Ok(())
        }
        _ if unsafe { libc::geteuid() } != 0 => Err("run as root".into()),
        ["init"] => m2::init(yes),
        ["install", ref image @ ..] if image.len() < 2 => {
            Root::parse(&a.fs, label, &a.backend, None).and_then(|r| install(image.first().copied(), yes, dry, &r))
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

/// `install`: on the M.2 SSD, the one target the command line has.
fn install(image: Option<&str>, yes: bool, dry: bool, root: &Root) -> Res {
    let image = match image {
        Some(i) => i.to_string(),
        None => followed_image()?,
    };
    if dry {
        let blob = find_layer(&disk(&image)?)?;
        log(&format!("{image}: {} MiB disk image; dry run, nothing written", blob.size >> 20));
        if root.via_runtime() {
            root::find_runtime(root)?;
        }
        return Ok(());
    }
    target::install(&mut m2::M2::new(config::config().fat.clone()), &image, yes, root)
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
        let p = |v: &[&str]| Args::parse(v.iter().map(|s| s.to_string()));
        let a = p(&["install", "--label=x", "--filesystem", "btrfs", "-y", "img"]).unwrap();
        assert_eq!(
            (a.words, a.label.as_deref(), a.fs.as_str(), a.yes),
            (vec!["install".into(), "img".into()], Some("x"), "btrfs", true)
        );
        assert_eq!(p(&["--", "-x"]).unwrap().words, ["-x"]);
        assert_eq!(p(&["-y", "method", "migrate", "--finish"]).unwrap().words, ["method", "migrate", "--finish"]);
        assert_eq!(p(&["install", "--frobnicate"]).err().as_deref(), Some("unknown option --frobnicate"));
        assert_eq!(p(&["install", "--label"]).err().as_deref(), Some("--label needs a value"));
        assert_eq!(p(&["install", "--yes=1"]).err().as_deref(), Some("--yes takes no value"));
    }
}
