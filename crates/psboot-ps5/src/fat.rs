//! The FAT with the boot files: psboot's directory there.
use crate::opt;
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
    mount_with(dev, at, with_boot_files)
}

fn mount_with(dev: &Path, at: &CStr, find: fn(&Path) -> Option<&'static str>) -> Option<&'static str> {
    if !probe(dev).is_some_and(|f| f.kind == "vfat") {
        return None;
    }
    let path = at.to_str().ok()?;
    fs::create_dir_all(path).ok();
    // Writable where it is already mounted so: a file system is either everywhere.
    let busy = |e: &std::io::Error| e.raw_os_error() == Some(libc::EBUSY);
    mount_at(dev, path, libc::MS_RDONLY).or_else(|e| if busy(&e) { mount_at(dev, path, 0) } else { Err(e) }).ok()?;
    let dir = find(Path::new(path));
    if dir.is_none() {
        umount(at);
    }
    dir
}

fn with_boot_files(fat: &Path) -> Option<&'static str> {
    ["", "PS5/Linux"].into_iter().find(|d| boot_files(&fat.join(d)).is_some())
}

/// The top, with a kernel for installer images: an M.2 SSD's ESP can have that (`ps5-install kernel --to`) and no
/// uboot-shim, as the PS5 starts from /data.
fn with_kernel(fat: &Path) -> Option<&'static str> {
    fat.join("psboot/kernel/vmlinuz").is_file().then_some("")
}

/// The first FAT with the boot files that `with` takes, mounted on /fat: its node, and their folder on it.
fn mount_fat(with: impl Fn(&Path) -> bool) -> Option<(PathBuf, &'static str)> {
    mount_fat_in(Sysfs.devices().iter().filter(|d| with(d)), FAT, with_boot_files)
}

/// For a system that has no FAT of its own mounted: the first with the boot files, mounted on `at`; their folder there.
pub fn mount_any(at: &CStr) -> Option<PathBuf> {
    let (_, dir) = mount_fat_in(&Sysfs.devices(), at, with_boot_files)?;
    Some(Path::new(at.to_str().ok()?).join(dir))
}

fn mount_fat_in<'a>(
    devices: impl IntoIterator<Item = &'a PathBuf>,
    at: &CStr,
    find: fn(&Path) -> Option<&'static str>,
) -> Option<(PathBuf, &'static str)> {
    devices.into_iter().find_map(|d| Some((d.clone(), mount_with(d, at, find)?)))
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

/// psboot's directory: `psboot` where the boot files' layout starts, the top of the FAT or their folder. Where no FAT
/// has them, the one on a FAT with a kernel in it.
pub fn home() -> Option<(PathBuf, PathBuf)> {
    static HOME: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    // The devices when none had it: they are not mounted again until a device comes or goes.
    static MISSED: Mutex<Vec<PathBuf>> = Mutex::new(vec![]);
    if HOME.get().is_none() {
        let devices = Sysfs.devices();
        let mut missed = MISSED.lock().unwrap_or_else(|e| e.into_inner());
        if *missed == devices {
            return None;
        }
        let found = [with_boot_files, with_kernel].into_iter().find_map(|find| mount_fat_in(&devices, FAT, find));
        let Some((dev, dir)) = found else {
            *missed = devices;
            return None;
        };
        umount(FAT);
        let _ = HOME.set((dev, Path::new(dir).join("psboot")));
    }
    HOME.get().cloned()
}

/// The FAT this psboot was started from: the one psboot.ps5.started_from= names (a warm reboot's; none, the payload's
/// from /data), else the first with the boot files off the M.2 SSD, which the loader never reads. None when no FAT
/// has the boot files.
pub fn started_from() -> Option<PathBuf> {
    match psboot::kernel_option(opt::STARTED_FROM) {
        Some(spec) if spec == ps5_platform::arg::NO_FAT => return None,
        Some(spec) => return psboot::disk::node(&spec),
        None => {}
    }
    let m2 = |d: &Path| d.file_name().is_some_and(|n| ps5_platform::root::is_m2(&n.to_string_lossy()));
    let (dev, _) = mount_fat(|d| !m2(d))?;
    umount(FAT);
    Some(dev)
}

#[cfg(test)]
mod tests {
    use super::{with_boot_files, with_kernel};
    use std::fs;

    #[test]
    fn a_kernel_and_no_shim() {
        let fat = std::env::temp_dir().join(format!("psboot-ps5-fat-{}", std::process::id()));
        fs::create_dir_all(fat.join("psboot/kernel")).unwrap();
        assert_eq!((with_boot_files(&fat), with_kernel(&fat)), (None, None));
        fs::write(fat.join("psboot/kernel/vmlinuz"), "").unwrap();
        assert_eq!((with_boot_files(&fat), with_kernel(&fat)), (None, Some("")));
        fs::remove_dir_all(fat).unwrap();
    }
}
