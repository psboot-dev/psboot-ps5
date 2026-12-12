//! The PS5 facts that stage-1, the installer and the payload agree on.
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
pub mod pci;
pub use psboot_blk::probe;
pub mod root;
pub mod udev;

/// This build's version, `<crate version>+nightly.<build>-g<commit>`, which stage1/build.sh compiles in
/// (PS5BOOT_BUILD: the commit's UTC time, YYYYMMDDhhmmss, and the commit); none outside a git checkout. psboot.efi
/// carries it in its `.psbver` section, by which `psbootctl update` orders builds.
pub fn build_version() -> Option<String> {
    let build = option_env!("PS5BOOT_BUILD").filter(|b| !b.is_empty())?;
    Some(format!("{}+{build}", env!("CARGO_PKG_VERSION")))
}

/// Stage-1's options the payload sets for one start; `cmdline::ROOT` names the root.
pub mod arg {
    /// Seconds the menu waits for a pick.
    pub const MENU: &str = "psboot.menu";
    /// The entry to boot.
    pub const ENTRY: &str = "psboot.entry";
    /// `=1`: the deployment before the default one.
    pub const ROLLBACK: &str = "psboot.ps5.rollback";
}

/// Next to the boot files, optional: the kernel arguments' first line, and VRAM in hex.
pub const CMDLINE_TXT: &str = "cmdline.txt";
pub const VRAM_TXT: &str = "vram.txt";
/// The kernel and initrd as upstream's loader has them, read when [`SHIM`] is missing.
pub const BZIMAGE: &str = "bzImage";
pub const INITRD: &str = "initrd.img";
/// The installer U-Boot gives the UKI's kernel after its own initrd (an 8.3 name for the payload's FAT reader).
pub const INSTALL_IMG: &str = "install.img";

/// The PS5 Pro's GPU firmware, `amdgpu/viola_<name>.bin`.
pub const VIOLA_FIRMWARE: [&str; 8] = ["ce", "me", "mec", "mec2", "pfp", "rlc", "sdma", "sdma1"];

/// Kernel arguments without a cmdline.txt next to the boot files.
pub const DEFAULT_CMDLINE: &str = "console=tty0 idle=halt preempt=full";
/// VRAM without a vram.txt there.
pub const DEFAULT_VRAM: u64 = 512 << 20;

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Sony's Salina, the PS5's south bridge, is on the PCI bus.
pub fn is_ps5() -> bool {
    pci::find(pci::DEVICES, |d| pci::is(d, pci::SONY, &[pci::SALINA])).is_some()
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
/// starts it with [`SHIM`], else with a bzImage beside it.
pub const UKI: &str = "EFI/BOOT/BOOTX64.EFI";
/// psboot's uboot-shim on a FAT, which the loader starts first when [`UKI`] is there too; a bzImage at the top is
/// from before it.
pub const SHIM: &str = "psboot/uboot-shim";
/// Beside stage-1 as stage1/build.sh makes it, and beside an image's psboot.efi: U-Boot, which becomes [`SHIM`].
pub const UBOOT_SHIM: &str = "uboot-shim";
/// Beside stage-1 as stage1/build.sh makes it: the stub `ps5-install boot-files` makes psboot.efi on.
pub const PSBOOT_STUB: &str = "psboot-stub.efi";

/// What an EFI binary's `#### LoaderInfo: … ####` marker says, as bootctl reads it.
pub fn loader_info(b: &[u8]) -> Option<&str> {
    const MARK: &[u8] = b"#### LoaderInfo: ";
    let at = b.windows(MARK.len()).position(|w| w == MARK)? + MARK.len();
    let len = b[at..].windows(5).take(256).position(|w| w == b" ####")?;
    std::str::from_utf8(&b[at..at + len]).ok()
}

/// The start of an EFI binary, where its own sections are: a UKI's kernel and initrd come after the stub's.
pub fn efi_head(file: &Path) -> io::Result<Vec<u8>> {
    let mut h = vec![];
    File::open(file)?.take(1 << 20).read_to_end(&mut h)?;
    Ok(h)
}

/// The shim and UKI the loader starts from `dir`, as it picks them: [`SHIM`], else bzImage, with [`UKI`]. None
/// without both, or when UKI is not psboot (bootc's systemd-boot on an M.2 SSD's ESP).
pub fn boot_files(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let uki = dir.join(UKI);
    let shim = [SHIM, "bzImage"].into_iter().map(|f| dir.join(f)).find(|f| f.is_file())?;
    let psboot = efi_head(&uki).is_ok_and(|h| loader_info(&h).is_some_and(|i| i.starts_with("psboot-stub ")));
    psboot.then_some((shim, uki))
}

/// `dir`'s boot files become `uki` as [`UKI`], then `shim` as [`SHIM`], which starts it. A file that holds the
/// same already stays, so a run that was cut short is finished by the next. Whether anything changed.
pub fn write_boot_files(dir: &Path, shim: &[u8], uki: &[u8]) -> io::Result<bool> {
    let mut changed = false;
    for (name, data) in [(UKI, uki), (SHIM, shim)] {
        let to = dir.join(name);
        if fs::read(&to).ok().as_deref() != Some(data) {
            replace(&to, data)?;
            changed = true;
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
    fn write_boot_files() {
        use super::{SHIM, UKI, write_boot_files as write};
        let d = std::env::temp_dir().join(format!("ps5-boot-files-{}", std::process::id()));
        let read = |n: &str| std::fs::read(d.join(n)).ok();
        std::fs::create_dir_all(&d).unwrap();
        // From an earlier layout: the loader starts the UKI, whatever this is.
        std::fs::write(d.join("initrd.img"), b"stage1").unwrap();
        std::fs::write(d.join("bzImage"), b"old").unwrap();
        assert!(write(&d, b"shim", b"uki").unwrap());
        assert_eq!(
            (read(SHIM), read(UKI), read("bzImage"), read("initrd.img")),
            (Some(b"shim".to_vec()), Some(b"uki".to_vec()), Some(b"old".to_vec()), Some(b"stage1".to_vec()))
        );
        assert!(!write(&d, b"shim", b"uki").unwrap(), "the same again");
        // Cut short after the UKI: the next run writes the rest.
        std::fs::write(d.join(UKI), b"uki2").unwrap();
        assert!(write(&d, b"shim2", b"uki2").unwrap());
        assert_eq!(read(SHIM), Some(b"shim2".to_vec()));
        assert!(!write(&d, b"shim2", b"uki2").unwrap());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn boot_files() {
        use super::{SHIM, UKI, boot_files};
        let d = std::env::temp_dir().join(format!("ps5-boot-pick-{}", std::process::id()));
        let put = |n: &str, b: &[u8]| {
            std::fs::create_dir_all(d.join(n).parent().unwrap()).unwrap();
            std::fs::write(d.join(n), b).unwrap();
        };
        put("bzImage", b"old");
        assert_eq!(boot_files(&d), None, "no UKI");
        put(UKI, b"MZ #### LoaderInfo: systemd-boot 262.2 ####");
        assert_eq!(boot_files(&d), None, "not psboot");
        put(UKI, b"MZ #### LoaderInfo: psboot-stub 0.1.0 ####");
        assert_eq!(boot_files(&d), Some((d.join("bzImage"), d.join(UKI))));
        put(SHIM, b"new");
        assert_eq!(boot_files(&d), Some((d.join(SHIM), d.join(UKI))));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn loader_info() {
        use super::loader_info;
        assert_eq!(loader_info(b"MZ..#### LoaderInfo: systemd-boot 258.2 ####\0.."), Some("systemd-boot 258.2"));
        assert_eq!(loader_info(b"MZ #### LoaderInfo: psboot-stub 0.1.0 ####"), Some("psboot-stub 0.1.0"));
        assert_eq!(loader_info(b"MZ no marker"), None);
    }
}
