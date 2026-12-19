//! The PS5's roots; finding one is psboot's.
pub use psboot_blk::root::*;

/// The root of a USB drive: its partition's name, and its label unless the settings name one.
pub const USB_ROOT: &str = "ps5root";
/// The M.2 SSD's.
pub const M2_ROOT: &str = "ps5root-m2";
/// The M.2 SSD's ESP: psboot's boot files, and the composefs backend's kernels and entries.
pub const M2_ESP: &str = "ps5esp-m2";
/// The FAT partition's GPT name on a USB drive.
pub const USB_FAT: &str = "ps5boot";

/// Whether a block device, a disk or a partition by its name, is the M.2 SSD or on it: the PS5's only NVMe disk.
pub fn is_m2(name: &str) -> bool {
    name.starts_with("nvme")
}

/// What the payload, or ps5-install partitioning a USB drive, leaves at the start of its root for the installer in
/// stage-1: no file system.
pub const PENDING: &[u8] = b"ps5-install: Linux installs the root here at its next start\n";

// Paths relative to a root.

/// psboot as an image ships it, from this repository's rootfs.tar: the UKI of psboot's kernel and stage-1, with
/// U-Boot (uboot-shim) beside it, where psboot's psboot-update.service takes it from.
pub const PSBOOT_EFI: &str = "usr/lib/psboot/psboot.efi";
pub const INSTALLER: &str = "usr/bin/ps5-install";
/// The image list's runtime an image names for `ps5-install` in it (`ps5-install method`), one line.
pub const RUNTIME: &str = "usr/lib/ps5-install/runtime";
/// Where Linux mounts the FAT partition, or the ESP.
pub const EFI_MOUNT: &str = "boot/efi";
/// What the loader hands over in the initramfs: the PS5 OS's Wi-Fi networks and pairings.
pub const CONNECTION: &str = "psboot/connection.json";
