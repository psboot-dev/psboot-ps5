//! The PS5's PCI devices, as sysfs lists them.
use std::fs;
use std::path::{Path, PathBuf};

pub const DEVICES: &str = "/sys/bus/pci/devices";
pub const AMD: &str = "0x1002";
pub const SONY: &str = "0x104d";
/// Salina, the PS5's south bridge.
pub const SALINA: &str = "0x9107";
/// The PS5 Pro's GPU, Viola.
pub const VIOLA: [&str; 2] = ["0x13da", "0x13dc"];
/// The class of display controllers, as the start of a device's `class`.
pub const DISPLAY: &str = "0x03";

/// One of a device's sysfs attributes, trimmed; empty when it cannot be read.
pub fn attr(dev: &Path, name: &str) -> String {
    fs::read_to_string(dev.join(name)).unwrap_or_default().trim().to_string()
}

/// The first device in `dir` (a [`DEVICES`]) that `wanted` takes.
pub fn find(dir: impl AsRef<Path>, wanted: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten().map(|d| d.path()).find(|d| wanted(d))
}

/// Whether `dev` is from `vendor` and one of `devices`.
pub fn is(dev: &Path, vendor: &str, devices: &[&str]) -> bool {
    attr(dev, "vendor") == vendor && devices.contains(&attr(dev, "device").as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_by_id() {
        let d = std::env::temp_dir().join(format!("ps5-pci-{}", std::process::id()));
        for (name, vendor, device) in [("0000:00:01.0", SONY, SALINA), ("0000:03:00.0", AMD, VIOLA[1])] {
            fs::create_dir_all(d.join(name)).unwrap();
            fs::write(d.join(name).join("vendor"), format!("{vendor}\n")).unwrap();
            fs::write(d.join(name).join("device"), format!("{device}\n")).unwrap();
        }
        assert_eq!(find(&d, |p| is(p, AMD, &VIOLA)), Some(d.join("0000:03:00.0")));
        assert_eq!(find(&d, |p| is(p, SONY, &[SALINA])), Some(d.join("0000:00:01.0")));
        assert_eq!(find(&d, |p| is(p, AMD, &[SALINA])), None);
        assert_eq!(find(d.join("none"), |_| true), None);
        fs::remove_dir_all(&d).unwrap();
    }
}
