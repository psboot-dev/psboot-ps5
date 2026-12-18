//! The FAT with the boot files: psboot's directory there.
use ps5_platform::boot_files;
use ps5_platform::probe::probe;
use ps5_platform::root::{Disks, Sysfs};
use psboot::disk::{mount_at, umount};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const FAT: &str = "/fat";

/// The FAT with the boot files, mounted on /fat: its node, and their folder on it as the loader looks.
fn mount_fat() -> Option<(PathBuf, &'static str)> {
    fs::create_dir_all(FAT).ok();
    for dev in Sysfs.devices() {
        if !probe(&dev).is_some_and(|f| f.kind == "vfat") {
            continue;
        }
        if mount_at(&dev, FAT, libc::MS_RDONLY).is_err() {
            continue;
        }
        let dir = ["", "PS5/Linux"].into_iter().find(|d| boot_files(&Path::new(FAT).join(d)).is_some());
        if let Some(d) = dir {
            return Some((dev, d));
        }
        umount(c"/fat");
    }
    None
}

/// `text` as `name` next to the boot files.
#[cfg(feature = "display-debug")]
pub fn write(name: &str, text: &str) {
    let Some((_, dir)) = mount_fat() else { return };
    let ok = psboot::disk::remount_rw_at(c"/fat") && fs::write(Path::new(FAT).join(dir).join(name), text).is_ok();
    psboot::log!("{} {name} next to the boot files", if ok { "wrote" } else { "could not write" });
    unsafe { libc::sync() };
    umount(c"/fat");
}

/// psboot's directory: `psboot` where the boot files' layout starts, the top of the FAT or their folder.
pub fn home() -> Option<(PathBuf, PathBuf)> {
    static HOME: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    if HOME.get().is_none() {
        let (dev, dir) = mount_fat()?;
        umount(c"/fat");
        let _ = HOME.set((dev, Path::new(dir).join("psboot")));
    }
    HOME.get().cloned()
}
