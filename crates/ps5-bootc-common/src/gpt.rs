//! GPT (psboot's), and the one the PS5 kernel reads on the M.2 SSD.
pub use psboot_blk::gpt::*;
use std::fs::File;
use std::path::Path;

/// The PS5 kernel's GPT header on an M.2 SSD: after PS5 OS's first 32 MiB.
pub const PS5_HEADER_LBA: u64 = 65537;

/// The used entries of a disk's GPT, the PS5 M.2 SSD's too: each checked as UEFI checks one.
pub fn table(disk: &Path, sector: u64) -> Vec<Entry> {
    table_or(disk, sector, &|_| Some(PS5_HEADER_LBA))
}

/// The entries of a GPT only the PS5 kernel reads, none for a disk with an ordinary one.
pub fn ps5_table(disk: &Path, sector: u64) -> Option<Vec<Entry>> {
    let f = File::open(disk).ok()?;
    match table_at(&f, 1, sector) {
        Some(_) => None,
        None => table_at(&f, PS5_HEADER_LBA, sector),
    }
}

/// A protective MBR: its first partition entry's fields, the type that marks a GPT disk, its signature.
pub const MBR_TYPE: usize = 446 + 4;
pub const MBR_FIRST_LBA: usize = 446 + 8;
pub const MBR_SECTORS: usize = 446 + 12;
pub const MBR_PROTECTIVE: u8 = 0xee;
pub const MBR_SIGNATURE: [u8; 2] = [0x55, 0xaa];
