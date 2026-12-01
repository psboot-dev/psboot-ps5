//! The FAT with the boot files: every root's entries there, for the payload.
use kboot::disk::{Root, mount_at, remount_rw_at, spec, umount};
use kboot::log;
use ps5_bootc_common::entries;
use ps5_bootc_common::probe::probe;
use ps5_bootc_common::root::{Disks, Sysfs};
use std::fs;
use std::path::{Path, PathBuf};

const FAT: &str = "/fat";

/// The FAT with the boot files, mounted on /fat: their folder, as the loader looks.
fn mount_fat() -> Option<(PathBuf, String)> {
    fs::create_dir_all(FAT).ok();
    let parts = Sysfs.partitions();
    for dev in Sysfs.devices() {
        let Some(f) = probe(&dev).filter(|f| f.kind == "vfat") else {
            continue;
        };
        if mount_at(&dev, FAT, libc::MS_RDONLY).is_err() {
            continue;
        }
        let dir = ["", "PS5/Linux"]
            .iter()
            .map(|d| Path::new(FAT).join(d))
            .find(|d| ["bzImage", "initrd.img"].iter().all(|f| d.join(f).is_file()));
        if let Some(d) = dir {
            return Some((d, spec(&dev, parts.iter().find(|p| p.dev == dev), &f)));
        }
        umount(c"/fat");
    }
    None
}

/// Every root's BLS entries into ps5boot-entries.txt on the FAT.
/// Returns how ps5boot.efi= names the FAT, for Linux to mount it on /boot/efi.
pub fn write_entries(roots: &[Root]) -> Option<String> {
    let (fat, efi) = mount_fat()?;
    let list: Vec<_> = roots
        .iter()
        .flat_map(|r| {
            r.entries.iter().map(|(id, title)| entries::Entry {
                root: r.spec.clone(),
                name: r.name.clone(),
                id: id.clone(),
                title: title.clone(),
            })
        })
        .collect();
    let out = entries::format(&list);
    let path = fat.join(entries::FILE);
    if fs::read_to_string(&path).ok().as_deref() != Some(out.as_str()) {
        let ok = remount_rw_at(c"/fat") && fs::write(&path, &out).is_ok();
        log!("{} the boot entries in {}", if ok { "wrote" } else { "could not write" }, entries::FILE);
    }
    unsafe { libc::sync() };
    umount(c"/fat");
    Some(efi)
}
