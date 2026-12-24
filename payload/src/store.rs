//! An image store on a USB drive PS5 OS has mounted (psboot_images::store, written by psboot-registry): the picked
//! image, the installer runtime and the platform kernel's bundle, for ps5-install to install without the network.
use crate::config::USB_STORES;
use crate::data_dir_boot::has_boot_files;
use crate::{images, log, sys, toast};
use psboot_images::store::{DIR, FileSystem};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The file system of a USB drive's folder. PS5 OS does not say which, so FAT, which holds files up to 4 GiB;
/// PSBOOT_STORE_FS (tests): fat, exfat or ext4.
fn file_system() -> FileSystem {
    match crate::registry::test_hook("PSBOOT_STORE_FS").as_deref() {
        Some("exfat") => FileSystem::ExFat,
        Some("ext4") => FileSystem::Ext4,
        _ => FileSystem::Fat,
    }
}

/// psboot's boot files in it or in its PS5/Linux: the FAT partition of the USB drive with Linux.
fn boot(d: &Path) -> bool {
    has_boot_files(d) || has_boot_files(&d.join("PS5/Linux"))
}

/// Which of the USB drives' folders PS5 OS has mounted.
pub fn mounted() -> Vec<bool> {
    USB_STORES.iter().map(|d| sys(d).is_dir()).collect()
}

/// The USB drives' folders: `{dir, boot, store}`, whether it has psboot's boot files and an image store (a layout
/// in psboot/images).
pub fn folders() -> Vec<Value> {
    let there = USB_STORES.iter().map(|d| (d, sys(d))).filter(|(_, p)| p.is_dir());
    let store = |p: &Path| !psboot_registry::store::layouts(&p.join(DIR)).is_empty();
    there.map(|(d, p)| json!({ "dir": d, "boot": boot(&p), "store": store(&p) })).collect()
}

/// The folder of a USB drive to store on.
pub fn folder(to: &str) -> Result<PathBuf, String> {
    if !USB_STORES.contains(&to) {
        return Err(format!("{to}: not a USB drive's folder ({})", USB_STORES.join(", ")));
    }
    let d = sys(to);
    if !d.is_dir() {
        return Err(format!("{to}: no USB drive there"));
    }
    if boot(&d) {
        return Err(format!("{to} has psboot's boot files: the installer writes that USB drive; store on another one"));
    }
    Ok(d)
}

/// `image`, the runtime and the platform kernel's bundle into the image store on the USB drive at `to`. The bundle
/// whatever the image: only ps5-install reads its layers to tell whether it has a PS5 kernel.
pub fn run(image: &str, to: &str) -> Result<(), String> {
    if image.is_empty() {
        return Err("no image picked".into());
    }
    let d = folder(to)?;
    let fs = file_system();
    if fs == FileSystem::Fat {
        log(&format!("{to}: taken for FAT, which holds files up to 4 GiB"));
    }
    psboot_registry::store::store(&d, fs, None, image, &images::runtime())?;
    psboot_registry::store::store_bundle(&d, fs, None, &images::bundle())?;
    toast(&format!("{image} is on the USB drive in {to}: it installs without the network"));
    Ok(())
}
