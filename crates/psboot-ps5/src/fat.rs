//! The FAT with the boot files: psboot's directory there; the ESP for Linux.
use crate::firmware;
use ps5_platform::boot_files;
use ps5_platform::probe::probe;
use ps5_platform::root::{Disks, Sysfs};
use psboot::Boot;
use psboot::disk::{mount_at, spec, umount};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const FAT: &str = "/fat";

/// The FAT with the boot files, mounted on /fat: its node, their folder on it as the loader looks, its name.
fn mount_fat() -> Option<(PathBuf, &'static str, String)> {
    fs::create_dir_all(FAT).ok();
    let parts = Sysfs.partitions();
    for dev in Sysfs.devices() {
        let Some(f) = probe(&dev).filter(|f| f.kind == "vfat") else {
            continue;
        };
        if mount_at(&dev, FAT, libc::MS_RDONLY).is_err() {
            continue;
        }
        let dir = ["", "PS5/Linux"].into_iter().find(|d| boot_files(&Path::new(FAT).join(d)).is_some());
        if let Some(d) = dir {
            let name = spec(&dev, parts.iter().find(|p| p.dev == dev), &f);
            return Some((dev, d, name));
        }
        umount(c"/fat");
    }
    None
}

/// How Linux names the FAT to mount it.
pub fn name() -> Option<String> {
    let (_, _, name) = mount_fat()?;
    umount(c"/fat");
    Some(name)
}

/// `text` as `name` next to the boot files.
#[cfg(feature = "display-debug")]
pub fn write(name: &str, text: &str) {
    let Some((_, dir, _)) = mount_fat() else { return };
    let ok = psboot::disk::remount_rw_at(c"/fat") && fs::write(Path::new(FAT).join(dir).join(name), text).is_ok();
    psboot::log!("{} {name} next to the boot files", if ok { "wrote" } else { "could not write" });
    unsafe { libc::sync() };
    umount(c"/fat");
}

/// psboot's directory: `psboot` where the boot files' layout starts, the top of the FAT or their folder.
pub fn home() -> Option<(PathBuf, PathBuf)> {
    static HOME: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    if HOME.get().is_none() {
        let (dev, dir, _) = mount_fat()?;
        umount(c"/fat");
        let _ = HOME.set((dev, Path::new(dir).join("psboot")));
    }
    HOME.get().cloned()
}

/// systemd.mount-extra= for an ostree or composefs deployment: the ESP of the root's disk (bootc's composefs
/// backend keeps the entries there), else `fat`, on /boot/efi or on composefs' empty /boot.
pub fn esp_mount(b: &mut Boot, fat: Option<&str>) {
    let vfat = |d: &Path| probe(d).is_some_and(|f| f.kind == "vfat");
    let esp = Sysfs.colocated(&b.dev, &vfat).and_then(|d| probe(&d)).filter(|f| !f.uuid.is_empty());
    let Some(what) = esp.map(|f| format!("UUID={}", f.uuid)).or(fat.map(String::from)) else { return };
    let composefs = psboot_bootc_layout::composefs(&b.options);
    if !composefs && firmware::var(&b.options).is_none() {
        return;
    }
    let at = if composefs { "/boot" } else { "/boot/efi" };
    let arg =
        format!("systemd.mount-extra={what}:{at}:vfat:umask=0077,shortname=winnt,nofail,x-systemd.device-timeout=30s");
    for args in [&mut b.options, &mut b.extra] {
        let i = args.iter().position(|a| a == "--").unwrap_or(args.len());
        args.insert(i, arg.clone());
    }
}
