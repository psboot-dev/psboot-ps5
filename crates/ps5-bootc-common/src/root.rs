//! The PS5's roots; finding one is psboot's.
pub use psboot_blk::root::*;

/// The root of a USB drive: its partition's name, and its label unless the settings name one.
pub const USB_ROOT: &str = "ps5root";
/// The M.2 SSD's.
pub const M2_ROOT: &str = "ps5root-m2";
/// The M.2 SSD's ESP, for the composefs backend.
pub const M2_ESP: &str = "ps5esp-m2";
