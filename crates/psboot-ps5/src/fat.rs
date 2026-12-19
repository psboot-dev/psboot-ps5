//! The FAT with the boot files: psboot's directory there.
use crate::trampoline::STARTED_FROM;
use ps5_platform::boot_files;
use ps5_platform::probe::probe;
use ps5_platform::root::{Disks, Sysfs};
use psboot::disk::{mount_at, umount};
use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const FAT: &CStr = c"/fat";

/// `dev` mounted read-only on `at` when it is a FAT with the boot files: their folder on it as the loader looks.
pub fn mount_with_boot_files(dev: &Path, at: &CStr) -> Option<&'static str> {
    if !probe(dev).is_some_and(|f| f.kind == "vfat") {
        return None;
    }
    let path = at.to_str().ok()?;
    fs::create_dir_all(path).ok();
    mount_at(dev, path, libc::MS_RDONLY).ok()?;
    let dir = ["", "PS5/Linux"].into_iter().find(|d| boot_files(&Path::new(path).join(d)).is_some());
    if dir.is_none() {
        umount(at);
    }
    dir
}

/// The first FAT with the boot files that `with` takes, mounted on /fat: its node, and their folder on it.
fn mount_fat(with: impl Fn(&Path) -> bool) -> Option<(PathBuf, &'static str)> {
    mount_fat_in(Sysfs.devices(), with)
}

fn mount_fat_in(devices: Vec<PathBuf>, with: impl Fn(&Path) -> bool) -> Option<(PathBuf, &'static str)> {
    devices.into_iter().filter(|d| with(d)).find_map(|d| Some((d.clone(), mount_with_boot_files(&d, FAT)?)))
}

/// `text` as `name` next to the boot files.
#[cfg(feature = "display-debug")]
pub fn write(name: &str, text: &str) {
    let Some((_, dir)) = mount_fat(|_| true) else { return };
    let ok =
        psboot::disk::remount_rw_at(FAT) && fs::write(Path::new(crate::text(FAT)).join(dir).join(name), text).is_ok();
    psboot::log!("{} {name} next to the boot files", if ok { "wrote" } else { "could not write" });
    unsafe { libc::sync() };
    umount(FAT);
}

/// psboot's directory: `psboot` where the boot files' layout starts, the top of the FAT or their folder.
pub fn home() -> Option<(PathBuf, PathBuf)> {
    static HOME: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    // The devices when none had the boot files: they are not mounted again until a device comes or goes.
    static MISSED: Mutex<Vec<PathBuf>> = Mutex::new(vec![]);
    if HOME.get().is_none() {
        let devices = Sysfs.devices();
        let mut missed = MISSED.lock().unwrap_or_else(|e| e.into_inner());
        if *missed == devices {
            return None;
        }
        let Some((dev, dir)) = mount_fat_in(devices.clone(), |_| true) else {
            *missed = devices;
            return None;
        };
        umount(FAT);
        let _ = HOME.set((dev, Path::new(dir).join("psboot")));
    }
    HOME.get().cloned()
}

/// The FAT this psboot was started from: the one psboot.ps5.started_from= names (a warm reboot's), else the first
/// with the boot files off the M.2 SSD, which the loader never reads. None from /data: the loader hands over the
/// IW620's Wi-Fi firmware only from there (a first PS5's), or when no FAT has the boot files.
pub fn started_from() -> Option<PathBuf> {
    if let Some(spec) = psboot_core::kernel_option(STARTED_FROM.trim_start_matches("psboot.")) {
        return psboot::disk::node(&spec);
    }
    if Path::new("/lib/firmware").join(crate::firmware::IW620).exists() {
        return None;
    }
    let m2 = |d: &Path| d.file_name().is_some_and(|n| ps5_platform::root::is_m2(&n.to_string_lossy()));
    let (dev, _) = mount_fat(|d| !m2(d))?;
    umount(FAT);
    Some(dev)
}
