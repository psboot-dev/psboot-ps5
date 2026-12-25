//! The installer's settings (psboot_images::settings), which the payload puts at the front of the installer's
//! initramfs, with the time.

use psboot_formats::cpio;
use std::io;

/// The installer's settings in its initramfs.
pub const INSTALL: &str = "ps5-install.conf";
/// The time in unix seconds, beside them.
pub const TIME: &str = "ps5-install.time";

/// What ps5-install is called by, in psboot-ps5's menu and in ps5-install itself: the catalog's list, its command,
/// and the payload's way to store an image on a USB drive.
pub const WORDS: psboot_images::installer::Words = psboot_images::installer::Words {
    list: "ps5",
    command: "ps5-install",
    download: Some("the payload's \"Download to the USB drive for an offline install\""),
};

/// The installer's settings as an archive.
pub fn settings_cpio(data: &[u8]) -> io::Result<Vec<u8>> {
    cpio::write([cpio::Entry::new(INSTALL, cpio::FILE | 0o600, data)])
}

/// What the loader starts for the installer, where it looks for the UKI: the settings, then the UKI, then the
/// installer's initramfs, which U-Boot gives the UKI's kernel after its own; zeros to a multiple of 4, where the
/// kernel looks for the archives after it.
pub fn installer(settings: &[u8], uki: &[u8], img: &[u8]) -> io::Result<Vec<u8>> {
    let pad = [0; 3];
    let settings = settings_cpio(settings)?;
    Ok([&settings, uki, img, &pad[..img.len().next_multiple_of(4) - img.len()]].concat())
}

/// What [`has_settings`] reads: the first entry's header and name.
pub const HEAD: usize = cpio::HEADER + INSTALL.len() + 1;

/// Whether a file whose first [`HEAD`] bytes are `head` has the installer's settings in front.
pub fn has_settings(head: &[u8]) -> bool {
    head.len() >= HEAD
        && cpio::header(head).is_ok_and(|h| h.namesize as usize == INSTALL.len() + 1)
        && head[cpio::HEADER..].starts_with(INSTALL.as_bytes())
}

/// The installer's settings in front of the UKI, and what follows them.
pub fn split_settings(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let (entries, rest) = cpio::first(b).ok()?;
    entries.first().filter(|e| e.name == INSTALL).map(|e| (e.data, rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use psboot_formats::pe;

    #[test]
    fn the_installer_after_the_uki() {
        // An EFI binary whose one section ends it.
        let mut uki = vec![9; 0x1235];
        uki[..0x200].fill(0);
        uki[..2].copy_from_slice(b"MZ");
        uki[0x3c] = 0x40;
        uki[0x40..0x44].copy_from_slice(b"PE\0\0");
        (uki[0x46], uki[0x54]) = (1, 0xf0);
        uki[0x58..0x5a].copy_from_slice(&[0x0b, 2]);
        uki[0x158..0x160].copy_from_slice(&[0x35, 0x10, 0, 0, 0, 2, 0, 0]);
        assert_eq!(pe::end(&uki), Some(uki.len()));
        let file = installer(b"image=x\n", &uki, &[7; 5]).unwrap();
        // As uboot-shim takes it apart: the archive, the UKI up to its last section's end, the rest for its kernel.
        let (settings, rest) = split_settings(&file).unwrap();
        assert_eq!(settings, b"image=x\n");
        assert_eq!((file.len() - rest.len()) % 4, 0);
        assert_eq!(pe::end(rest), Some(uki.len()));
        assert_eq!(rest[uki.len()..], [7, 7, 7, 7, 7, 0, 0, 0]);
        assert!(split_settings(&uki).is_none());
        assert!(has_settings(&file[..HEAD]) && !has_settings(&uki[..HEAD]) && !has_settings(&file[..HEAD - 1]));
    }
}
