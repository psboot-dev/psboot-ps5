//! GPT (psboot's), and the one the PS5 kernel reads on the M.2 SSD.
use crate::root::{M2_ESP, is_m2};
pub use psboot_blk::gpt::*;
use std::fs::{self, File};
use std::io::{Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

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

/// Where the M.2 SSD's GPT is on the disk as the kernel shows it, and what its LBAs count from.
///
/// Two forms, told by the LBA the header names as its own. The PS5's: 65537, LBAs of the whole SSD, a GPT that only
/// the PS5 kernel looks for. The plain one: 1, and the kernel (kernel/patches/ps5-m2-plain.patch) shows the SSD
/// without PS5 OS's areas from its next start on, a disk like any other. The bytes are at the same place in both.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// The protective MBR's LBA, the header's after it.
    pub mbr: u64,
    /// The backup header's LBA.
    pub last: u64,
}

impl Place {
    /// On a disk of `sectors` shown whole.
    pub fn whole(sectors: u64) -> Place {
        Place { mbr: PS5_MBR_LBA, last: sectors.saturating_sub(1 + PS5_TAIL) }
    }

    /// On one shown without PS5 OS's areas.
    pub fn plain(sectors: u64) -> Place {
        Place { mbr: 0, last: sectors.saturating_sub(1) }
    }

    /// On the open M.2 SSD; a disk that is no NVMe one (a test's) is plain when it has an ordinary GPT.
    pub fn of(f: &File) -> Place {
        let mut disk = f;
        let sectors = disk.seek(SeekFrom::End(0)).unwrap_or(0) / 512;
        let plain = match nvme(f) {
            Some(d) => fs::read_to_string(d.join("ps5_plain")).is_ok_and(|s| s.trim() == "1"),
            None => table_at(f, 1, 512).is_some(),
        };
        if plain { Place::plain(sectors) } else { Place::whole(sectors) }
    }

    pub fn is_plain(&self) -> bool {
        self.mbr == 0
    }

    pub fn header(&self) -> u64 {
        self.mbr + 1
    }
}

/// The open NVMe disk's directory in sysfs, whose `ps5_plain` says whether the kernel shows it without PS5 OS's areas;
/// none in a kernel that cannot. None for another disk or a file.
pub fn nvme(f: &File) -> Option<PathBuf> {
    let dev = fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd())).ok()?;
    let name = dev.strip_prefix("/dev").ok()?.to_str().filter(|n| is_m2(n))?;
    Some(Path::new("/sys/class/block").join(name))
}

/// The header `h`'s CRC32 made right.
pub fn seal(h: &mut [u8]) {
    put(h, 16, 0, 4);
    let crc = crc32(&h[..92]);
    put(h, 16, crc as u64, 4);
}

/// The entries of an M.2 SSD whose GPT has changed its form since the kernel read it, with their LBAs on the disk as
/// it is shown until the next start. None: no such GPT, or it fails its checks.
pub fn other_form(f: &File, place: Place) -> Option<Vec<Entry>> {
    let mut b = vec![0; 34 * 512];
    f.read_exact_at(&mut b, place.mbr * 512).ok()?;
    let theirs = PS5_MBR_LBA - place.mbr;
    let h = &mut b[512..1024];
    let mut own = h[..].to_vec();
    seal(&mut own);
    if !h.starts_with(SIGNATURE) || own != h || le(h, 24, 8) != theirs + 1 {
        return None;
    }
    let at = le(h, 72, 8).checked_sub(theirs)?;
    put(h, 24, 1, 8);
    put(h, 72, at, 8);
    seal(h);
    let mut entries = in_image(&b)?;
    for e in &mut entries {
        e.first_lba = (e.first_lba + place.mbr).checked_sub(theirs)?;
        e.last_lba = (e.last_lba + place.mbr).checked_sub(theirs)?;
    }
    Some(entries)
}

/// The entries of a GPT that only the PS5 kernel reads, none for a disk with an ordinary one.
pub fn ps5_table(disk: &Path, sector: u64) -> Option<Vec<Entry>> {
    let f = File::open(disk).ok()?;
    let place = Place::of(&f);
    if let Some(t) = other_form(&f, place) {
        return Some(t);
    }
    match place.is_plain() || table_at(&f, 1, sector).is_some() {
        true => None,
        false => table_at(&f, PS5_HEADER_LBA, sector),
    }
}
