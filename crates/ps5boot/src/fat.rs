//! The FAT with the boot files: every root's entries there, for the payload.
use ps5_bootc_common::entries;
use ps5_bootc_common::probe::probe;
use ps5_bootc_common::root::{Disks, Sysfs};
use psboot::Boot;
use psboot::disk::{Root, mount_at, remount_rw_at, spec, umount};
use psboot::log;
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
        let dir = ["", "PS5/Linux"]
            .into_iter()
            .find(|d| ["bzImage", "initrd.img"].iter().all(|f| Path::new(FAT).join(d).join(f).is_file()));
        if let Some(d) = dir {
            let name = spec(&dev, parts.iter().find(|p| p.dev == dev), &f);
            return Some((dev, d, name));
        }
        umount(c"/fat");
    }
    None
}

/// Every root's BLS entries into ps5boot-entries.txt on the FAT.
/// Returns how psboot.efi= names the FAT, for Linux to mount it on /boot/efi.
pub fn write_entries(roots: &[Root]) -> Option<String> {
    let (_, dir, efi) = mount_fat()?;
    let fat = Path::new(FAT).join(dir);
    let list: Vec<_> = roots
        .iter()
        .flat_map(|r| {
            r.entries.iter().map(|e| entries::Entry {
                root: r.spec.clone(),
                name: r.name.clone(),
                id: e.id.clone(),
                title: e.title.clone(),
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

/// `text` as `name` next to the boot files.
pub fn write(name: &str, text: &str) {
    let Some((_, dir, _)) = mount_fat() else { return };
    let ok = remount_rw_at(c"/fat") && fs::write(Path::new(FAT).join(dir).join(name), text).is_ok();
    log!("{} {name} next to the boot files", if ok { "wrote" } else { "could not write" });
    unsafe { libc::sync() };
    umount(c"/fat");
}

/// psboot's directory: the boot files' folder, or `psboot` when they are at the top of the FAT.
pub fn home() -> Option<(PathBuf, PathBuf)> {
    static HOME: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    if HOME.get().is_none() {
        let (dev, dir, _) = mount_fat()?;
        umount(c"/fat");
        let _ = HOME.set((dev, if dir.is_empty() { "psboot" } else { dir }.into()));
    }
    HOME.get().cloned()
}

/// psboot.efi=<spec>, the FAT or ESP Linux mounts on /boot/efi; also as ps5boot.efi= for deployments whose
/// mount generator predates psboot.efi= (images from before 2026-12-06), until none are left to roll back to.
pub fn efi_args(spec: &str) -> [String; 2] {
    [format!("psboot.efi={spec}"), format!("ps5boot.efi={spec}")]
}

/// /boot/efi is the ESP on the disk of the root `b` boots (where bootc's composefs backend keeps the entries),
/// in place of the loader's FAT that write_entries names; that stays where the disk has none.
pub fn esp_for(b: &mut Boot) {
    let vfat = |d: &Path| probe(d).is_some_and(|f| f.kind == "vfat");
    let Some(f) = Sysfs.colocated(&b.dev, &vfat).and_then(|d| probe(&d)).filter(|f| !f.uuid.is_empty()) else {
        return;
    };
    let new = efi_args(&format!("UUID={}", f.uuid));
    for args in [&mut b.options, &mut b.extra] {
        args.retain(|a| !a.starts_with("psboot.efi=") && !a.starts_with("ps5boot.efi="));
        let at = args.iter().position(|a| a == "--").unwrap_or(args.len());
        args.splice(at..at, new.iter().cloned());
    }
}
