//! `ps5-install switch [IMAGE]`: an installed ps5-* system onto the image it is made from, which boots on the
//! platform kernel's bundle. The bundle comes first; the switch itself is bootc's, a new deployment for the next
//! start, with the running one kept for a rollback.
use crate::platform::NATIVE;
use psboot_install::{Res, ask, log, me, run};
use psboot_registry::size;
use std::path::Path;
use std::process::Command;

const BUNDLE: &str = "/var/lib/psboot/kernel";

/// The label an image list's images name the image they are made from with.
const BASE: &str = "dev.psboot.images.base";

/// The image `followed` is made from, by its label in the registry.
fn upstream(followed: &str) -> Res<String> {
    let (format, image) = (format!("{{{{index .Labels \"{BASE}\"}}}}"), format!("docker://{followed}"));
    let o = Command::new("skopeo").args(["inspect", "--format", &format, &image]).output();
    let o = o.map_err(|e| format!("skopeo: {e}"))?;
    if !o.status.success() {
        return Err(format!("{followed}: {}", String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().into())
}

/// `image` as bootc takes it: a registry's reference.
fn to(image: Option<&str>, base: impl FnOnce() -> Res<String>) -> Res<String> {
    match image {
        Some(i) if i.starts_with('-') || !i.contains('/') => Err(format!("{i}: not an image")),
        Some(i) => Ok(i.into()),
        None => match base() {
            Ok(b) if b.contains('/') => Ok(b),
            Ok(_) => Err("not known what the system's image is made from; name the image to switch to".into()),
            Err(e) => Err(format!("{e}; name the image to switch to")),
        },
    }
}

pub fn command(image: Option<&str>, yes: bool, followed: impl FnOnce() -> Res<String>) -> Res {
    let image = to(image, || upstream(&followed()?))?;
    let mib = size(&image)? >> 20;
    log(&format!("{image}: {mib} MiB at most to download"));
    log(&format!("1. the platform kernel's bundle into {BUNDLE}: an image without {NATIVE} boots on it"));
    log("2. its psboot onto the boot partition, when newer");
    log("3. bootc switch: the image for the next start; /etc, /var and the users stay");
    ask(yes, "The running system stays as the rollback (sudo bootc rollback, or psboot's menu).", "switch")?;
    run(&me().to_string_lossy(), &["kernel"], 0)?;
    // An older bundle's: the image's own psboot, which is on the boot partition already.
    let efi = format!("{BUNDLE}/psboot.efi");
    if Path::new(&efi).is_file() {
        run("psbootctl", &["--graceful", "update", &efi], 0)?;
    }
    // Its progress is the person's to see.
    match Command::new("bootc").args(["switch", &image]).status() {
        Ok(s) if s.success() => {}
        Ok(s) => return Err(format!("bootc switch {image}: {s}; the system boots as before")),
        Err(e) => return Err(format!("bootc: {e}")),
    }
    log(&format!("{image} starts at the next restart: sudo systemctl reboot"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_to() {
        let none = || Err("not asked".into());
        assert_eq!(to(Some("ghcr.io/x/y:z"), none).as_deref(), Ok("ghcr.io/x/y:z"));
        assert_eq!(to(Some("--apply"), none), Err("--apply: not an image".into()));
        let base = "ghcr.io/ublue-os/bazzite:stable";
        assert_eq!(to(None, || Ok(base.into())).as_deref(), Ok(base));
        // Without the label, skopeo prints an empty line or, by its version, "<no value>".
        for base in [Ok(""), Ok("<no value>"), Err("skopeo: not found")] {
            let e = to(None, || base.map(String::from).map_err(String::from)).unwrap_err();
            assert!(e.contains("name the image"), "{e}");
        }
    }
}
