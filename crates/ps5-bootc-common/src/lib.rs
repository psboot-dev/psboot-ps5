//! What stage-1, the installer and the payload agree on.
pub mod backend;
pub mod bls;
pub mod cmdline;
pub mod conf;
pub mod entries;
pub mod filesystem;
pub mod gpt;
pub mod kmod;
pub mod mounts;
pub mod origin;
pub use psboot_blk::probe;
pub mod root;
pub mod udev;

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Sony's Salina, the PS5's south bridge, is on the PCI bus.
pub fn is_ps5() -> bool {
    const SALINA: (&str, &str) = ("0x104d", "0x9107");
    let read = |d: &Path, f: &str| fs::read_to_string(d.join(f)).unwrap_or_default().trim().to_string();
    let devices = fs::read_dir("/sys/bus/pci/devices").into_iter().flatten().flatten();
    devices.map(|d| d.path()).any(|d| (read(&d, "vendor").as_str(), read(&d, "device").as_str()) == SALINA)
}

/// The path of a disk's partition n: the kernel puts a p between a name ending in a digit and n.
pub fn part_path(disk: &str, n: u32) -> String {
    match disk.ends_with(|c: char| c.is_ascii_digit()) {
        true => format!("{disk}p{n}"),
        false => format!("{disk}{n}"),
    }
}

/// The kernel's name for a block device, as in /sys/class/block: `nvme0n1p1` for `/dev/disk/by-label/x`.
pub fn dev_name(path: impl AsRef<Path>) -> Option<String> {
    Some(fs::canonicalize(path).ok()?.file_name()?.to_string_lossy().into_owned())
}

/// Writes `path` through `<path>.new`: a reader finds the old file or the new one.
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".new");
    let r = File::create(&tmp)
        .and_then(|mut f| f.write_all(data).and_then(|_| f.sync_all()))
        .and_then(|_| fs::rename(&tmp, path));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// psboot's UKI on a FAT, where UEFI looks for a boot loader and bootctl lists it; the loader (uefi-initrd.patch)
/// takes it beside bzImage when there is no initrd.img.
pub const UKI: &str = "EFI/BOOT/BOOTX64.EFI";

/// The initrd the loader starts beside bzImage in `dir`: initrd.img, else the UKI.
pub fn initrd_in(dir: &Path) -> PathBuf {
    let img = dir.join("initrd.img");
    if img.is_file() || !dir.join(UKI).is_file() { img } else { dir.join(UKI) }
}

/// `dir`'s boot files become `kernel` as bzImage and `initrd` as `name` (initrd.img or [`UKI`]): the initrd, then
/// bzImage, which starts it, then with a UKI no initrd.img, which the loader would take for it. A file that
/// holds the same already stays, so a run that was cut short is finished by the next. Whether anything changed.
pub fn write_boot_files(dir: &Path, kernel: &[u8], name: &str, initrd: &[u8]) -> io::Result<bool> {
    let mut changed = false;
    for (name, data) in [(name, initrd), ("bzImage", kernel)] {
        let to = dir.join(name);
        if fs::read(&to).ok().as_deref() != Some(data) {
            replace(&to, data)?;
            changed = true;
        }
    }
    if name == UKI {
        match fs::remove_file(dir.join("initrd.img")) {
            Ok(()) => changed = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    #[test]
    fn part_path() {
        assert_eq!(super::part_path("/dev/nvme0n1", 2), "/dev/nvme0n1p2");
        assert_eq!(super::part_path("/dev/sda", 1), "/dev/sda1");
    }

    #[test]
    fn initrd_in() {
        let d = std::env::temp_dir().join(format!("ps5-initrd-in-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(super::initrd_in(&d), d.join("initrd.img"));
        super::replace(&d.join(super::UKI), b"MZ").unwrap();
        assert_eq!(super::initrd_in(&d), d.join(super::UKI));
        std::fs::write(d.join("initrd.img"), b"installer").unwrap();
        assert_eq!(super::initrd_in(&d), d.join("initrd.img"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn write_boot_files() {
        use super::{UKI, write_boot_files as write};
        let d = std::env::temp_dir().join(format!("ps5-boot-files-{}", std::process::id()));
        let read = |n: &str| std::fs::read(d.join(n)).ok();
        std::fs::create_dir_all(&d).unwrap();
        assert!(write(&d, b"kernel", "initrd.img", b"stage1").unwrap());
        assert_eq!((read("bzImage"), read("initrd.img")), (Some(b"kernel".to_vec()), Some(b"stage1".to_vec())));
        assert!(!write(&d, b"kernel", "initrd.img", b"stage1").unwrap(), "the same again");
        assert!(write(&d, b"shim", UKI, b"uki").unwrap());
        assert_eq!(
            (read("bzImage"), read(UKI), read("initrd.img")),
            (Some(b"shim".to_vec()), Some(b"uki".to_vec()), None)
        );
        // Cut short after the UKI: the next run writes the rest.
        std::fs::write(d.join(UKI), b"uki2").unwrap();
        assert!(write(&d, b"shim2", UKI, b"uki2").unwrap());
        assert_eq!(read("bzImage"), Some(b"shim2".to_vec()));
        assert!(!write(&d, b"shim2", UKI, b"uki2").unwrap());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
