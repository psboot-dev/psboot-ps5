//! The M.2 SSD as a loop device whose partitions the kernel is told, as its table is where only a PS5's kernel looks.
use psboot_test::standin::{Loop, Work};
use std::process::Command;

/// Without the kernel's partition scan, with which udev's reading the device again would drop them. They go with it:
/// the kernel keeps them for the device's next user.
pub struct Ssd(pub Loop);

impl Ssd {
    pub fn new(w: &Work, file: &str) -> Ssd {
        Ssd(Loop::new(w, file))
    }
}

impl Drop for Ssd {
    fn drop(&mut self) {
        let _ = Command::new("partx").args(["-d", &self.0.0]).status();
    }
}
