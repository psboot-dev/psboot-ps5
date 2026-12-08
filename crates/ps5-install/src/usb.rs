//! Reinstalling the USB drive from its own stage-1, for roots PS5 OS cannot make.
use crate::auto::cancel_point;
use crate::config::config;
use crate::root::{Root, image_boot};
use crate::target::{Target, fs_on, pending, unfinished};
use crate::{BLKRRPART, Dev, Res, log, open, set_root_arg, sysfs, wait_for, with_mounted};
use ps5_platform::gpt;
use ps5_platform::root::{USB_FAT, USB_ROOT};
use std::fs;
use std::os::fd::AsRawFd;
use std::path::Path;

struct Drive {
    disk: String,
    part: String,
    fat: String,
}

/// (partition, disk) of each partition named name, the M.2 SSD left out.
fn named(name: &str) -> Vec<(String, String)> {
    let Ok(dir) = fs::read_dir(&config().sys_block) else {
        return vec![];
    };
    let mut v: Vec<(String, String)> = dir
        .flatten()
        .filter(|e| {
            fs::read_to_string(e.path().join("uevent"))
                .is_ok_and(|u| u.lines().any(|l| l == format!("PARTNAME={name}")))
        })
        .filter_map(|e| {
            let disk = fs::canonicalize(e.path()).ok()?.parent()?.file_name()?.to_string_lossy().into_owned();
            Some((format!("/dev/{}", e.file_name().to_string_lossy()), format!("/dev/{disk}")))
        })
        .filter(|(_, d)| !d.starts_with("/dev/nvme"))
        .collect();
    v.sort();
    v
}

fn find() -> Res<Drive> {
    let mut roots = vec![];
    wait_for(15, || {
        roots = named(USB_ROOT);
        !roots.is_empty()
    });
    let (part, disk) = match &roots[..] {
        [one] => one.clone(),
        [] => return Err(format!("no USB drive with a partition named {USB_ROOT}")),
        _ => return Err(format!("more than one partition named {USB_ROOT}; unplug all USB drives but one")),
    };
    let fat = named(USB_FAT).into_iter().find(|(_, d)| *d == disk).map(|(p, _)| p);
    let fat = fat.ok_or_else(|| format!("{disk} has no partition named {USB_FAT}"))?;
    Ok(Drive { disk, part, fat })
}

/// Grows the partition to the end of the drive, as ps5-grow-root does on first boot.
fn grow(s: &Drive) -> Res {
    let d = open(&s.disk, "", true)?;
    let ss = sysfs(&s.disk, "queue/logical_block_size").and_then(|v| v.parse().ok()).unwrap_or(512u64);
    // A table that is broken stays so: writing it again would make it pass for good.
    let (mut l, mut parts) = gpt::read_layout(&d.f, 1, ss)
        .ok_or_else(|| format!("{}: no GPT whose checksums are right; not changing it", s.disk))?;
    let root =
        parts.iter().position(|p| p.name == USB_ROOT).ok_or_else(|| format!("{}: no {USB_ROOT} entry", s.disk))?;
    let (first, last) = (parts[root].first_lba, parts[root].last_lba);
    let alt = d.size / ss - 1;
    let last_usable = alt - (l.entries as u64 * 128).div_ceil(ss) - 1;
    let align = (1 << 20) / ss;
    let end = (last_usable + 1) / align * align - 1;
    if parts.iter().any(|p| p.first_lba > first) || end <= last {
        return Ok(());
    }
    log(&format!("{}: {USB_ROOT} grows to the end of the drive ({} MiB)", s.disk, ((end - first + 1) * ss) >> 20));
    parts[root].last_lba = end;
    (l.backup, l.last_usable) = (alt, last_usable);
    gpt::write(&d.f, &l, &parts).map_err(|e| format!("{}: {e}", s.disk))?;
    if !d.block {
        return Ok(());
    }
    // udev may still be probing a partition the writes changed: EBUSY a moment.
    let mut failed = None;
    wait_for(5, || {
        failed = (unsafe { libc::ioctl(d.f.as_raw_fd(), BLKRRPART) } != 0).then(std::io::Error::last_os_error);
        failed.as_ref().is_none_or(|e| e.raw_os_error() != Some(libc::EBUSY))
    });
    if let Some(e) = failed {
        return Err(format!("{}: the kernel did not re-read the partition table: {e}", s.disk));
    }
    drop(d);
    wait_for(10, || Path::new(&s.part).exists());
    Ok(())
}

/// A USB drive the payload emptied, or one an earlier run left unlabelled; found by `prepare`.
#[derive(Default)]
pub struct Usb(Option<Drive>);

impl Usb {
    fn drive(&self) -> Res<&Drive> {
        self.0.as_ref().ok_or_else(|| "no USB drive found yet".into())
    }
}

impl Target for Usb {
    fn name(&self) -> &'static str {
        USB_ROOT
    }

    fn prepare(&mut self, _image: &str, _root: &Root) -> Res {
        let s = find()?;
        let (t, l) = fs_on(&s.part);
        if t == "?" && !pending(&s.part) {
            return Err(format!(
                "{} is not a root the payload emptied; reinstall the USB drive from the payload",
                s.part
            ));
        }
        if !unfinished(t, &l) {
            return Err(format!("{} has a {t} file system labelled '{l}'; not touching it", s.part));
        }
        log(&format!("installing to {}", s.part));
        cancel_point()?;
        grow(&s)?;
        self.0 = Some(s);
        Ok(())
    }

    fn open_root(&self, _root: &Root) -> Res<(String, Dev, Option<String>)> {
        let s = self.drive()?;
        Ok((s.part.clone(), open(&s.part, "", true)?, None))
    }

    /// The new deployment's kernel and stage-1 replace the installer on the FAT.
    /// Stage-1 finds a root labelled ps5root itself; cmdline.txt names any other.
    fn boot_files(&mut self, dir: &Path, root: &Root) -> Res {
        let fat = &self.drive()?.fat;
        let (kdir, stage1) = image_boot(dir)?;
        let kernel = kdir.join("vmlinuz");
        log("FAT partition: the image's kernel and stage-1");
        with_mounted(fat, |m| {
            crate::boot_files(m, &kernel, &stage1, None)?;
            if root.label != USB_ROOT {
                log(&format!("cmdline.txt: {}", set_root_arg(m, &root.label)?));
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::FileExt;
    use std::process::{Command, Stdio};

    fn sfdisk(img: &Path, args: &[&str], input: &str) -> String {
        let mut c =
            Command::new("sfdisk").args(args).arg(img).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        assert!(o.status.success());
        String::from_utf8(o.stdout).unwrap()
    }

    #[test]
    #[ignore = "needs sfdisk"]
    fn grows_to_the_end() {
        let img = std::env::temp_dir().join(format!("ps5-grow-{}.img", std::process::id()));
        fs::File::create(&img).unwrap().set_len(69 << 20).unwrap();
        sfdisk(
            &img,
            &["--quiet"],
            "label: gpt\nstart=8192, size=131072, type=linux, name=ps5root\nstart=2048, size=6144, type=uefi, name=ps5boot\n",
        );
        fs::File::options().write(true).open(&img).unwrap().set_len(300 << 20).unwrap();
        let s = Drive { disk: img.to_string_lossy().into(), part: String::new(), fat: String::new() };
        let f = fs::File::options().read(true).write(true).open(&img).unwrap();
        let mut name = [0u8; 2];
        f.read_exact_at(&mut name, 2 * 512 + 56).unwrap();
        f.write_all_at(b"q\0", 2 * 512 + 56).unwrap();
        let before = fs::read(&img).unwrap();
        assert!(grow(&s).unwrap_err().contains("checksums"));
        assert!(fs::read(&img).unwrap() == before, "a broken table is not signed again");
        f.write_all_at(&name, 2 * 512 + 56).unwrap();
        grow(&s).unwrap();
        sfdisk(&img, &["--verify"], "");
        let dump = sfdisk(&img, &["--dump"], "");
        let _ = fs::remove_file(&img);
        // 300 MiB less 1 MiB for the backup GPT, from 4 MiB.
        assert!(dump.contains("start=        8192, size=      604160,"), "{dump}");
        assert!(dump.contains("last-lba: 614366"), "{dump}");
    }

    /// The drive's table grown is, byte for byte, what the writer before psboot's made of it (the CRC32s are that
    /// one's), but for the old backup's header, which that one left where the drive used to end.
    #[test]
    fn grown_as_it_was_before() {
        use ps5_platform::gpt::{Entry, Layout, crc32};
        let img = std::env::temp_dir().join(format!("ps5-grow-table-{}.img", std::process::id()));
        let f = fs::File::options().read(true).write(true).create(true).truncate(true).open(&img).unwrap();
        f.set_len(69 << 20).unwrap();
        let part = |n: u32, kind: &str, first_lba, last_lba, name: &str, attrs| Entry {
            n,
            kind: kind.into(),
            uuid: format!("01234567-89ab-4def-8123-4567890000{n:02x}"),
            name: name.into(),
            first_lba,
            last_lba,
            attrs,
        };
        let was = (69 << 20) / 512 - 1;
        let l = Layout::new(512, 0, was, 128, "01234567-89ab-4def-8123-456789000000");
        let root = part(1, gpt::LINUX_DATA, 8192, 139263, USB_ROOT, 1 << 60);
        let fat = part(2, gpt::ESP, 2048, 8191, USB_FAT, 0);
        gpt::write(&f, &l, &[root.clone(), fat.clone()]).unwrap();
        f.set_len(300 << 20).unwrap();
        let s = Drive { disk: img.to_string_lossy().into(), part: String::new(), fat: String::new() };
        let read = |lba: u64, n: u64| {
            let mut b = vec![0; (n * 512) as usize];
            f.read_exact_at(&mut b, lba * 512).unwrap();
            b
        };
        let alt = (300 << 20) / 512 - 1;
        // The protective MBR, the primary header, its entries, the backup's entries, its header.
        let crcs = || [(0, 1), (1, 1), (2, 32), (alt - 32, 32), (alt, 1)].map(|(at, n)| crc32(&read(at, n)));
        for _ in 0..2 {
            grow(&s).unwrap();
            assert_eq!(crcs(), [0x20a8bab8, 0x36d77d28, 0x0a0acec8, 0x0a0acec8, 0xc76f5080]);
        }
        assert!(read(was, 1).iter().all(|&b| b == 0));
        let grown = Layout { backup: alt, last_usable: 614366, ..l };
        let parts = vec![Entry { last_lba: 612351, ..root }, fat];
        assert_eq!(gpt::read_layout(&f, 1, 512), Some((grown, parts)));
        let _ = fs::remove_file(&img);
    }
}
