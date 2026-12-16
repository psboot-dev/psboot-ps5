//! Just enough ext4 to read a bootc root's boot entries and origin files: extents, no inline data.
use std::fs::File;
use std::os::unix::fs::FileExt;

pub struct Fs {
    f: File,
    bs: u64,
    ipg: u64,
    isize: u64,
    dsize: u64,
    first: u64,
    is64: bool,
}

fn le(p: &[u8]) -> u64 {
    p.iter().rev().fold(0, |v, &b| v << 8 | b as u64)
}

const ROOT: u64 = 2;
/// Index and leaf blocks of one file's extent tree: a file is at most 1 MiB here.
const EXTENT_NODES: u64 = 64;
/// Symlinks followed in one path, as Linux allows.
const MAX_LINKS: u32 = 40;

struct Inode(Vec<u8>);

impl Inode {
    fn kind(&self) -> u64 {
        le(&self.0[..2]) & 0xf000
    }

    fn size(&self) -> u64 {
        le(&self.0[4..8]) | le(&self.0[0x6c..0x70]) << 32
    }

    fn mtime(&self) -> u64 {
        le(&self.0[0x10..0x14])
    }
}

impl Fs {
    pub fn open(f: File) -> Result<Fs, String> {
        let fs0 = Fs { f, bs: 0, ipg: 0, isize: 0, dsize: 0, first: 0, is64: false };
        let sb = fs0.rd(1024, 1024)?;
        if le(&sb[0x38..0x3a]) != 0xef53 {
            return Err("ext4: no superblock".into());
        }
        let is64 = le(&sb[0x60..0x64]) & 0x80 != 0;
        let fs = Fs {
            bs: 1024 << le(&sb[0x18..0x1c]).min(7),
            ipg: le(&sb[0x28..0x2c]),
            isize: le(&sb[0x58..0x5a]),
            first: le(&sb[0x14..0x18]),
            dsize: if is64 { le(&sb[0xfe..0x100]) } else { 32 },
            is64,
            ..fs0
        };
        let dsize = if is64 { 64..=1024 } else { 32..=32 };
        if fs.bs > 65536 || fs.ipg == 0 || !(128..=1024).contains(&fs.isize) || !dsize.contains(&fs.dsize) {
            return Err("ext4: unsupported superblock".into());
        }
        Ok(fs)
    }

    /// Raw disk devices on PS5 OS only take whole sectors.
    fn rd(&self, n: u64, off: u64) -> Result<Vec<u8>, String> {
        let base = off & !511;
        let len = (off.checked_add(n).ok_or("ext4: bad offset")? - base).div_ceil(512) * 512;
        let mut buf = vec![0; len as usize];
        self.f.read_exact_at(&mut buf, base).map_err(|e| format!("ext4: read: {e}"))?;
        Ok(buf[(off - base) as usize..][..n as usize].to_vec())
    }

    fn block(&self, n: u64) -> Result<u64, String> {
        n.checked_mul(self.bs).ok_or_else(|| "ext4: bad block number".into())
    }

    fn inode(&self, ino: u64) -> Result<Inode, String> {
        let ino = ino.checked_sub(1).ok_or("ext4: inode 0")?;
        let (g, i) = (ino / self.ipg, ino % self.ipg);
        let gd_at = g.checked_mul(self.dsize).and_then(|o| o.checked_add((self.first + 1) * self.bs));
        let gd = self.rd(self.dsize, gd_at.ok_or("ext4: bad inode number")?)?;
        let mut table = le(&gd[8..12]);
        if self.is64 {
            table |= le(&gd[0x28..0x2c]) << 32;
        }
        let at = self.block(table)?.checked_add(i * self.isize).ok_or("ext4: bad inode table")?;
        Ok(Inode(self.rd(self.isize, at)?))
    }

    /// Its data; a short symlink's target is in the inode itself.
    fn data(&self, i: &Inode) -> Result<Vec<u8>, String> {
        let (flags, size) = (le(&i.0[0x20..0x24]), i.size());
        if i.kind() == 0xa000 && size < 60 && flags & 0x80000 == 0 {
            return Ok(i.0[0x28..0x28 + size as usize].to_vec());
        }
        if flags & 0x80000 == 0 || flags & 0x1000_0000 != 0 {
            return Err("ext4: not an extent file".into());
        }
        if size > 1 << 20 {
            return Err("ext4: file too big".into());
        }
        let mut data = vec![0; size as usize];
        let mut reads = EXTENT_NODES + size.div_ceil(self.bs);
        self.extents(&i.0[0x28..0x28 + 60], &mut data, 0, &mut reads)?;
        Ok(data)
    }

    /// `n` bytes of a block, while `reads` allows: a tree made to point at itself or to map a block many times ends.
    fn counted(&self, n: u64, block: u64, reads: &mut u64) -> Result<Vec<u8>, String> {
        *reads = reads.checked_sub(1).ok_or("ext4: bad extent tree")?;
        self.rd(n, self.block(block)?)
    }

    fn extents(&self, node: &[u8], out: &mut [u8], level: u32, reads: &mut u64) -> Result<(), String> {
        if le(&node[..2]) != 0xf30a || level > 5 {
            return Err("ext4: bad extent tree".into());
        }
        let (n, depth) = (le(&node[2..4]), le(&node[6..8]));
        if 12 + 12 * n as usize > node.len() {
            return Err("ext4: bad extent tree".into());
        }
        for e in 0..n as usize {
            let x = &node[12 + 12 * e..][..12];
            if depth > 0 {
                let leaf = le(&x[4..8]) | le(&x[8..10]) << 32;
                let below = self.counted(self.bs, leaf, reads)?;
                self.extents(&below, out, level + 1, reads)?;
                continue;
            }
            let (lblk, len, start) = (le(&x[..4]), le(&x[4..6]), le(&x[6..8]) << 32 | le(&x[8..12]));
            if len > 32768 {
                continue; // uninitialized: zeros
            }
            for b in 0..len {
                let at = (lblk + b) * self.bs;
                if at >= out.len() as u64 {
                    break;
                }
                let take = (out.len() as u64 - at).min(self.bs);
                out[at as usize..][..take as usize].copy_from_slice(&self.counted(take, start + b, reads)?);
            }
        }
        Ok(())
    }

    fn dir(&self, ino: u64) -> Result<Vec<(String, u64)>, String> {
        let d = self.inode(ino)?;
        if d.kind() != 0x4000 {
            return Err("ext4: not a directory".into());
        }
        let (d, mut out, mut off) = (self.data(&d)?, Vec::new(), 0);
        while off + 8 <= d.len() {
            let (child, rec, nlen) = (le(&d[off..off + 4]), le(&d[off + 4..off + 6]) as usize, d[off + 6] as usize);
            if rec < 8 || off + rec > d.len() || 8 + nlen > rec {
                break;
            }
            let name = String::from_utf8_lossy(&d[off + 8..off + 8 + nlen]).into_owned();
            if child != 0 && name != "." && name != ".." {
                out.push((name, child));
            }
            off += rec;
        }
        Ok(out)
    }

    fn lookup(&self, ino: u64, name: &str) -> Result<u64, String> {
        self.dir(ino)?.into_iter().find(|(n, _)| n == name).map(|(_, i)| i).ok_or_else(|| format!("ext4: no {name}"))
    }

    /// `path`'s inode and its path without symlinks, from the root.
    fn walk(&self, path: &str) -> Result<(u64, String), String> {
        let mut at: Vec<(String, u64)> = vec![];
        let mut todo: Vec<String> = path.split('/').rev().map(String::from).collect();
        let mut links = 0;
        while let Some(name) = todo.pop() {
            match name.as_str() {
                "" | "." => continue,
                ".." => {
                    at.pop();
                    continue;
                }
                _ => {}
            }
            let ino = self.lookup(at.last().map_or(ROOT, |a| a.1), &name).map_err(|e| format!("{e} in {path}"))?;
            let i = self.inode(ino)?;
            if i.kind() != 0xa000 {
                at.push((name, ino));
                continue;
            }
            links += 1;
            if links > MAX_LINKS {
                return Err(format!("ext4: {path}: too many symlinks"));
            }
            let target = String::from_utf8_lossy(&self.data(&i)?).into_owned();
            if target.starts_with('/') {
                at.clear();
            }
            todo.extend(target.split('/').rev().map(String::from));
        }
        let ino = at.last().map_or(ROOT, |a| a.1);
        Ok((ino, at.into_iter().map(|a| format!("/{}", a.0)).collect()))
    }

    /// `path` without symlinks.
    pub fn canonical(&self, path: &str) -> Result<String, String> {
        self.walk(path).map(|(_, p)| p)
    }

    /// A file's data and mtime.
    pub fn read(&self, path: &str) -> Result<(Vec<u8>, u64), String> {
        let i = self.inode(self.walk(path)?.0)?;
        Ok((self.data(&i)?, i.mtime()))
    }

    /// The file `name` in the directory `dir`, which is not a symlink itself, of at most `max` bytes.
    pub fn read_file(&self, dir: &str, name: &str, max: u64) -> Result<Vec<u8>, String> {
        let i = self.inode(self.lookup(self.walk(dir)?.0, name)?)?;
        if i.kind() != 0x8000 {
            return Err(format!("ext4: {dir}/{name}: not a file"));
        }
        if i.size() > max {
            return Err(format!("ext4: {dir}/{name}: more than {max} bytes"));
        }
        self.data(&i)
    }

    /// The names in a directory.
    pub fn list(&self, path: &str) -> Result<Vec<String>, String> {
        Ok(self.dir(self.walk(path)?.0)?.into_iter().map(|(n, _)| n).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_extent_tree_ends() {
        let path = std::env::temp_dir().join(format!("ps5-ext4-wide-{}", std::process::id()));
        // Block 1: an index whose 340 entries all name block 2, an empty leaf. The inode names block 1 four times.
        let node = |entries: u16, depth: u8, child: u8| {
            let mut b = vec![0u8; 4096];
            b[..8].copy_from_slice(&[0x0a, 0xf3, entries as u8, (entries >> 8) as u8, 0, 0, depth, 0]);
            (0..entries as usize).for_each(|e| b[12 + 12 * e + 4] = child);
            b
        };
        std::fs::write(&path, [vec![0; 4096], node(340, 1, 2), node(0, 0, 0)].concat()).unwrap();
        let f = File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let fs = Fs { f, bs: 4096, ipg: 1, isize: 256, dsize: 32, first: 0, is64: false };
        let (mut out, mut reads) = (vec![0; 1 << 20], EXTENT_NODES + 256);
        assert!(fs.extents(&node(4, 2, 1)[..60], &mut out, 0, &mut reads).is_err());
        let mut reads = EXTENT_NODES;
        assert_eq!(fs.extents(&node(1, 1, 2)[..60], &mut out, 0, &mut reads), Ok(()));
        assert_eq!(reads, EXTENT_NODES - 1);
    }

    /// An inode table at the last block a u64 can address: an inode past its first block is refused, not read from
    /// the start of the disk.
    #[test]
    fn an_inode_past_what_a_u64_counts() {
        let path = std::env::temp_dir().join(format!("ps5-ext4-table-{}", std::process::id()));
        let mut gd = vec![0u8; 4096];
        let table = u64::MAX / 4096;
        gd[8..12].copy_from_slice(&(table as u32).to_le_bytes());
        gd[0x28..0x2c].copy_from_slice(&((table >> 32) as u32).to_le_bytes());
        std::fs::write(&path, [vec![0; 4096], gd].concat()).unwrap();
        let f = File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let fs = Fs { f, bs: 4096, ipg: 32, isize: 256, dsize: 64, first: 0, is64: true };
        assert_eq!(fs.inode(17).err().as_deref(), Some("ext4: bad inode table"));
        assert_eq!(fs.inode(u64::MAX).err().as_deref(), Some("ext4: bad inode number"));
    }
}
