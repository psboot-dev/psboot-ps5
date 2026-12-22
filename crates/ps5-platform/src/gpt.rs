//! GPT (psboot's), and the one the PS5 kernel reads on the M.2 SSD.
use crate::root::M2_ESP;
pub use psboot_blk::gpt::*;
use std::fs::File;
use std::path::Path;

/// ps5-linux-tools' m2_init layout of an M.2 SSD: PS5 OS keeps the first 32 MiB and the last [`PS5_TAIL`] sectors;
/// the GPT the PS5 kernel reads starts after the first, with its protective MBR.
pub const PS5_MBR_LBA: u64 = 65536;
pub const PS5_HEADER_LBA: u64 = PS5_MBR_LBA + 1;
pub const PS5_TAIL: u64 = 34224;

/// The used entries of a disk's GPT, the PS5 M.2 SSD's too: each checked as UEFI checks one.
pub fn table(disk: &Path, sector: u64) -> Vec<Entry> {
    table_or(disk, sector, &|_| Some(PS5_HEADER_LBA))
}

/// The number of the M.2 SSD's ESP, as ps5-install makes it, in the table `t`.
pub fn m2_esp(t: &[Entry]) -> Option<u32> {
    t.iter().find(|e| e.kind == ESP && e.name == M2_ESP).map(|e| e.n)
}

/// The entries of a GPT only the PS5 kernel reads, none for a disk with an ordinary one.
pub fn ps5_table(disk: &Path, sector: u64) -> Option<Vec<Entry>> {
    let f = File::open(disk).ok()?;
    match table_at(&f, 1, sector) {
        Some(_) => None,
        None => table_at(&f, PS5_HEADER_LBA, sector),
    }
}
