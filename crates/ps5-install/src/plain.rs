//! `plain`: the M.2 SSD's GPT from the PS5's form to an ordinary disk's and back ([`Place`]). Only the LBAs in it
//! change; it stays where it is, as do the partitions and what is on them, which may be mounted.
use crate::m2::disk_path;
use ps5_platform::gpt::{self, PS5_MBR_LBA, Place, crc32, le, put};
use ps5_platform::root::INSTALLER;
use psboot_install::{Res, ask, log, warn};
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::Path;

const SECTOR: usize = 512;

/// One copy of the GPT: its header's sector and its entries' sectors, with LBAs that count from the protective MBR.
#[derive(Clone, PartialEq)]
struct Copy {
    header: Vec<u8>,
    entries: Vec<u8>,
}

/// The header fields that are LBAs: its own, the other copy's, the first and last usable, the entries'.
const LBAS: [usize; 5] = [24, 32, 40, 48, 72];

impl Copy {
    /// Whose header is `at` sectors after the protective MBR at `mbr`, and the LBA its own LBAs count from. None
    /// unless it passes its checks.
    fn read(f: &File, mbr: u64, at: u64) -> Option<(Copy, u64)> {
        let mut header = vec![0; SECTOR];
        f.read_exact_at(&mut header, (mbr + at) * SECTOR as u64).ok()?;
        let mut own = header.clone();
        gpt::seal(&mut own);
        let from = le(&header, 24, 8).checked_sub(at).filter(|b| [0, PS5_MBR_LBA].contains(b))?;
        if !header.starts_with(gpt::SIGNATURE) || own != header || le(&header, 84, 4) != 128 {
            return None;
        }
        let len = le(&header, 80, 4).checked_mul(128).filter(|&n| (1..=1 << 20).contains(&n))? as usize;
        let mut entries = vec![0; len.next_multiple_of(SECTOR)];
        f.read_exact_at(&mut entries, (le(&header, 72, 8).checked_sub(from)? + mbr) * SECTOR as u64).ok()?;
        if crc32(&entries[..len]) as u64 != le(&header, 88, 4) {
            return None;
        }
        let mut c = Copy { header, entries };
        c.moved(|lba| lba.checked_sub(from))?;
        Some((c, from))
    }

    /// Each LBA in it through `f`, and the CRC32s made right.
    fn moved(&mut self, f: impl Fn(u64) -> Option<u64>) -> Option<()> {
        let len = le(&self.header, 80, 4) as usize * 128;
        let (entries, _) = self.entries[..len].as_chunks_mut::<128>();
        for e in entries.iter_mut().filter(|e| e[..16].iter().any(|&b| b != 0)) {
            for at in [32, 40] {
                let lba = f(le(e, at, 8))?;
                put(e, at, lba, 8);
            }
        }
        for at in LBAS {
            let lba = f(le(&self.header, at, 8))?;
            put(&mut self.header, at, lba, 8);
        }
        put(&mut self.header, 88, crc32(&self.entries[..len]) as u64, 4);
        gpt::seal(&mut self.header);
        Some(())
    }

    /// The same table as the copy whose header is at `at`, its entries at `entries`, the other's header at `other`.
    fn placed(&self, at: u64, other: u64, entries: u64) -> Copy {
        let mut c = self.clone();
        for (field, lba) in [(24, at), (32, other), (72, entries)] {
            put(&mut c.header, field, lba, 8);
        }
        gpt::seal(&mut c.header);
        c
    }
}

/// The GPT of the SSD `f`, which the kernel shows as `place` says, in the plain form, else in the PS5's. False when it
/// is already. Started again after it was cut short, it goes on from the copy that passes its checks.
pub fn convert(f: &File, place: Place, plain: bool) -> Res<bool> {
    let Some(writes) = converted(f, place, plain).map_err(|e| format!("{e}; nothing written"))? else {
        return Ok(false);
    };
    for (lba, b) in writes {
        f.write_all_at(&b, lba * SECTOR as u64).and_then(|()| f.sync_all()).map_err(|e| {
            format!("{e}; the partition table may be written in part: run this command again before a restart")
        })?;
    }
    Ok(true)
}

/// A table made just now, for no system from before, in the plain form from the next start on, where this kernel can show
/// it so. It stays as it is otherwise: every tool takes both.
pub fn new_table() {
    let done = disk_path().and_then(|path| {
        let f = File::options().read(true).write(true).open(&path).map_err(|e| format!("{path}: {e}"))?;
        Ok(gpt::nvme(&f).is_some_and(|d| d.join("ps5_plain").exists()) && convert(&f, Place::of(&f), true)?)
    });
    match done {
        Ok(true) => log("from the next start on, the M.2 SSD is a disk like any other, without PS5 OS's areas"),
        Ok(false) => {}
        Err(e) => warn(&format!("the M.2 SSD is not made a disk like any other: {e}")),
    }
}

/// Whether the system in `tree` finds its partitions on a plain SSD: one with a ps5-install of its own has its own
/// kernel, from the same revision; any other starts on the platform's.
pub fn known_to(tree: &Path) -> bool {
    let own = fs::read(tree.join(INSTALLER));
    own.map_or(true, |b| b.windows(9).any(|w| w == b"ps5_plain"))
}

/// The two copies of the table and the LBAs [`convert`] writes them at, the primary first.
type Writes = [(u64, Vec<u8>); 2];

/// What [`convert`] writes; None when the table is so already.
fn converted(f: &File, place: Place, plain: bool) -> Res<Option<Writes>> {
    let io = |e: std::io::Error| e.to_string();
    let (mbr, last) = (place.mbr, place.last - place.mbr);
    let to = if plain { 0 } else { PS5_MBR_LBA };
    let (first, second) = (Copy::read(f, mbr, 1), Copy::read(f, mbr, last));
    let source = first.as_ref().or(second.as_ref()).ok_or("its partition table does not pass its checks")?;
    let size = (source.0.entries.len() / SECTOR) as u64;
    let (from, until) = (le(&source.0.header, 40, 8), le(&source.0.header, 48, 8));
    if from < 2 + size || until >= last - size {
        return Err("its partition table leaves no room for its two copies".into());
    }
    let primary = source.0.placed(1, last, 2);
    let backup = source.0.placed(last, 1, last - size);
    if first == Some((primary.clone(), to)) && second == Some((backup.clone(), to)) {
        return Ok(None);
    }

    let mut start = vec![0; SECTOR];
    f.read_exact_at(&mut start, mbr * SECTOR as u64).map_err(io)?;
    let kind = |i: usize| start[450 + 16 * i];
    if start[510..] != [0x55, 0xaa] || kind(0) != 0xee || (1..4).any(|i| kind(i) != 0) {
        return Err("its MBR is not a protective one alone".into());
    }
    put(&mut start, 454, to + 1, 4);
    let numbered = |mut c: Copy| c.moved(|lba| lba.checked_add(to)).map(|()| c).ok_or("its LBAs are out of range");
    let (primary, backup) = (numbered(primary)?, numbered(backup)?);
    // In one write: cut short after its header, the kernel takes neither copy until this is run again.
    let start = [start, primary.header, primary.entries].concat();
    Ok(Some([(mbr, start), (mbr + last - size, [backup.entries, backup.header].concat())]))
}

/// `plain [--undo]`.
pub fn command(undo: bool, yes: bool) -> Res {
    let path = disk_path()?;
    // Not exclusive: nothing on its partitions changes.
    let f = File::options().read(true).write(true).open(&path).map_err(|e| format!("{path}: {e}"))?;
    let place = Place::of(&f);
    if !undo && gpt::nvme(&f).is_some_and(|d| !d.join("ps5_plain").exists()) {
        return Err(format!("this kernel would find no partitions on {path} then; update the system first"));
    }
    if !undo {
        ask(
            yes,
            &format!(
                "{path} becomes a disk like any other for the installers of other systems. Everything on it stays. \
                 A psboot or a system on it with an older kernel no longer finds its partitions; undo it with \
                 `ps5-install plain --undo`. It needs a GPT from then on: what an installer puts on the whole SSD \
                 without one is not found after a restart, and PS5 OS's areas show again."
            ),
            "yes",
        )?;
    }
    match convert(&f, place, !undo).map_err(|e| format!("{path}: {e}"))? {
        true => log("done: restart now"),
        false => log(&format!("{path} is so already")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::m2::{self, parts};
    use ps5_platform::gpt::PS5_TAIL;

    const SIZE: u64 = 8 << 30;

    fn read(f: &File, lba: u64, sectors: u64) -> Vec<u8> {
        let mut b = vec![0; sectors as usize * SECTOR];
        f.read_exact_at(&mut b, lba * SECTOR as u64).unwrap();
        b
    }

    fn image(name: &str, size: u64) -> (std::path::PathBuf, File) {
        let p = std::env::temp_dir().join(format!("ps5-plain-{name}-{}.img", std::process::id()));
        let f = File::options().read(true).write(true).create(true).truncate(true).open(&p).unwrap();
        f.set_len(size).unwrap();
        (p, f)
    }

    #[test]
    fn there_and_back() {
        let (img, f) = image("whole", SIZE);
        let whole = Place::whole(SIZE / 512);
        for lba in [0, PS5_MBR_LBA - 1, PS5_MBR_LBA + 10, 67_584, whole.last - 9, whole.last + 1, SIZE / 512 - 1] {
            f.write_all_at(b"kept", lba * 512).unwrap();
        }
        let table = parts(whole, true).unwrap();
        m2::write_table(&f, whole, &table, &m2::guid().unwrap()).unwrap();
        let around = || [read(&f, 0, PS5_MBR_LBA), read(&f, whole.last + 1, PS5_TAIL)].concat();
        let all = || (around(), read(&f, PS5_MBR_LBA, 2048 + 8), read(&f, whole.last - 16, 17));
        let before = all();
        assert_eq!(convert(&f, whole, false), Ok(false));

        assert_eq!(convert(&f, whole, true), Ok(true));
        assert_eq!(convert(&f, whole, true), Ok(false));
        assert!(around() == before.0);
        assert_eq!(read(&f, PS5_MBR_LBA + 10, 1), read(&f, 67_584, 1), "outside the table");
        assert!(gpt::read_at(&f, gpt::PS5_HEADER_LBA, 512).is_none());
        // Until the next start the kernel has the partitions where they were.
        assert_eq!(gpt::other_form(&f, whole).unwrap(), table);
        assert_eq!(gpt::ps5_table(&img, 512).unwrap(), table);

        // As the kernel shows it then: an ordinary disk.
        let (inner, g) = image("plain", (whole.last + 1 - PS5_MBR_LBA) * 512);
        let copy = |to: &File, from: &File, by: u64, back: u64| {
            for (lba, n) in [(0, 2048 + 8), (whole.last - PS5_MBR_LBA - 16, 17)] {
                to.write_all_at(&read(from, lba + by, n), (lba + back) * 512).unwrap();
            }
        };
        copy(&g, &f, PS5_MBR_LBA, 0);
        let place = Place::of(&g);
        assert_eq!(place, Place::plain(whole.last + 1 - PS5_MBR_LBA));
        let now = gpt::table(&inner, 512);
        let shifted = |t: &[gpt::Entry]| {
            let less = |e: &gpt::Entry| gpt::Entry {
                first_lba: e.first_lba - PS5_MBR_LBA,
                last_lba: e.last_lba - PS5_MBR_LBA,
                ..e.clone()
            };
            t.iter().map(less).collect::<Vec<_>>()
        };
        assert_eq!(now, shifted(&table));
        assert_eq!(psboot_blk::gpt::read_at(&g, place.last, 512).unwrap(), now, "its backup");
        assert!(gpt::ps5_table(&inner, 512).is_none(), "udev's own to read");
        assert_eq!((now[0].last_lba, now[1].last_lba), (m2::layout(place).1, m2::layout(place).2));

        assert_eq!(convert(&g, place, false), Ok(true));
        copy(&f, &g, 0, PS5_MBR_LBA);
        assert!(all() == before, "back, byte for byte");
        for p in [img, inner] {
            let _ = std::fs::remove_file(p);
        }
    }

    /// Cut short after any part of its writes, it is done by running it again.
    #[test]
    fn goes_on_from_the_copy_that_is_whole() {
        let (img, f) = image("cut", SIZE);
        let whole = Place::whole(SIZE / 512);
        let write = |b: &[u8], lba: u64| f.write_all_at(b, lba * 512).unwrap();
        m2::write_table(&f, whole, &parts(whole, true).unwrap(), &m2::guid().unwrap()).unwrap();
        let state = || (read(&f, PS5_MBR_LBA, 10), read(&f, whole.last - 8, 9));
        let old = state();
        let unwritable = File::open(&img).unwrap();
        assert!(convert(&unwritable, whole, true).unwrap_err().ends_with("run this command again before a restart"));
        convert(&f, whole, true).unwrap();
        let new = state();
        for sectors in 1..=10 {
            write(&old.0, PS5_MBR_LBA);
            write(&old.1, whole.last - 8);
            write(&new.0[..sectors * 512], PS5_MBR_LBA);
            assert_eq!(convert(&f, whole, true), Ok(true), "{sectors} sectors of the first write");
            assert!(state() == new);
        }
        for sectors in 1..9 {
            write(&old.1, whole.last - 8);
            write(&new.1[..sectors * 512], whole.last - 8);
            assert_eq!(convert(&f, whole, true), Ok(true), "{sectors} sectors of the second");
            assert!(state() == new);
        }
        // Neither copy whole: nothing to go by.
        write(b"X", PS5_MBR_LBA + 2);
        write(b"X", whole.last - 8);
        let broken = state();
        assert!(convert(&f, whole, true).unwrap_err().ends_with("its checks; nothing written") && state() == broken);
        let _ = std::fs::remove_file(img);
    }
}
