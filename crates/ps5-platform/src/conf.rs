//! The installer's settings (psboot_images::settings), which the payload puts at the front of the installer's
//! initramfs, with the time.

/// The installer's settings in its initramfs.
pub const INSTALL: &str = "ps5-install.conf";
/// The time in unix seconds, beside them.
pub const TIME: &str = "ps5-install.time";
