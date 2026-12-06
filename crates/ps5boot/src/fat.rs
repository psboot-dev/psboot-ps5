//! The FAT with the boot files: every root's entries there, for the payload; the ESP for Linux.
use crate::firmware;
use ps5_bootc_common::probe::probe;
use ps5_bootc_common::root::{Disks, Sysfs};
use ps5_bootc_common::{entries, initrd_in};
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
        let dir = ["", "PS5/Linux"].into_iter().find(|d| {
            let at = Path::new(FAT).join(d);
            at.join("bzImage").is_file() && initrd_in(&at).is_file()
        });
        if let Some(d) = dir {
            let name = spec(&dev, parts.iter().find(|p| p.dev == dev), &f);
            return Some((dev, d, name));
        }
        umount(c"/fat");
    }
    None
}

/// Every root's BLS entries into ps5boot-entries.txt on the FAT. Returns how Linux names the FAT to mount it.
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

/// systemd.mount-extra= for a ps5-bootc or composefs deployment: the ESP of the root's disk (bootc's composefs
/// backend keeps the entries there), else `fat`, on /boot/efi or on composefs' empty /boot. psboot.efi= and
/// ps5boot.efi= go: older images' generator would mount it again.
pub fn esp_mount(b: &mut Boot, fat: Option<&str>) {
    let vfat = |d: &Path| probe(d).is_some_and(|f| f.kind == "vfat");
    let esp = Sysfs.colocated(&b.dev, &vfat).and_then(|d| probe(&d)).filter(|f| !f.uuid.is_empty());
    let Some(what) = esp.map(|f| format!("UUID={}", f.uuid)).or(fat.map(String::from)) else { return };
    let composefs = firmware::composefs(&b.options);
    if !composefs && firmware::var(&b.options).is_none() {
        return;
    }
    let at = if composefs { "/boot" } else { "/boot/efi" };
    let arg =
        format!("systemd.mount-extra={what}:{at}:vfat:umask=0077,shortname=winnt,nofail,x-systemd.device-timeout=30s");
    for args in [&mut b.options, &mut b.extra] {
        args.retain(|a| !a.starts_with("psboot.efi=") && !a.starts_with("ps5boot.efi="));
        let i = args.iter().position(|a| a == "--").unwrap_or(args.len());
        args.insert(i, arg.clone());
    }
}
