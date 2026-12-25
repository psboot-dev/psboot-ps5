//! The USB drive, from stage-1: the one whose root the payload emptied, found by the root's partition name, or the
//! one the payload named by its size, which is partitioned here when it does not have the layout yet.
use crate::m2::guid;
use crate::{DEVICE_WAIT, set_root_arg};
use ps5_platform::gpt::{self, Entry, Layout};
use ps5_platform::probe::probe;
use ps5_platform::root::{PENDING, USB_FAT, USB_ROOT, is_m2};
use psboot_install::cancel_point;
use psboot_install::config;
use psboot_install::{BLKRRPART, Dev, Res, log, open, part_path, run, sysfs, wait_for, with_mounted};
use psboot_install::{Root, image_psboot};
use psboot_install::{Target, fs_on, unfinished};
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
/// A USB drive's layout: the FAT from 1 MiB to 500 MiB, the root after it to the end of the drive.
const FAT_START: u64 = MIB;
const ROOT_START: u64 = 500 * MIB;
/// The least room for the root.
const ROOT_MIN: u64 = 4 << 30;
/// The data partition a store can be on, at the end of a drive partitioned here when the settings ask for one.
pub const DATA: &str = "psbootdata";
/// Microsoft basic data: what PS5 OS, Windows and macOS take an exFAT partition for.
const BASIC_DATA: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
/// How long the drive takes to show up, and how long the USB drives stay as they are before one is picked.
const DRIVE_WAIT: u32 = 20;
const SETTLED: Duration = Duration::from_secs(3);
/// How long the root the payload emptied takes to show up.
const ROOT_WAIT: u32 = 15;
/// The FAT file system's label.
const FAT_LABEL: &str = "boot";

struct Drive {
    disk: String,
    part: String,
    fat: String,
    /// The data partition, when this run makes the table.
    data: Option<String>,
    /// The drive's logical sector size, when `prepare` partitions it.
    blank: Option<u64>,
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
        .filter(|(_, d)| !d.strip_prefix("/dev/").is_some_and(is_m2))
        .collect();
    v.sort();
    v
}

/// The root and the FAT of the one USB drive that has the layout, its root waited for `wait` seconds.
pub(crate) fn partitioned(wait: u32) -> Res<(String, String)> {
    find(wait).map(|d| (d.part, d.fat))
}

fn find(wait: u32) -> Res<Drive> {
    let mut roots = vec![];
    wait_for(wait, || {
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
    Ok(Drive { disk, part, fat, data: None, blank: None })
}

/// The whole disks on a USB bus, and those `also` names, with their sizes in bytes: never the M.2 SSD (nvme), nor a
/// disk built in.
fn usb_disks(sys: &Path, also: &[String]) -> Vec<(String, u64)> {
    let on_usb = |dir: &Path| {
        let usb = |c: std::path::Component| {
            c.as_os_str().to_str().and_then(|c| c.strip_prefix("usb")).is_some_and(|n| n.parse::<u32>().is_ok())
        };
        fs::canonicalize(dir).is_ok_and(|d| d.components().any(usb))
    };
    let mut v: Vec<(String, u64)> = fs::read_dir(sys)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.path().join("partition").exists())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if is_m2(&name) || !(on_usb(&e.path()) || also.contains(&name)) {
                return None;
            }
            let sectors = fs::read_to_string(e.path().join("size")).ok()?.trim().parse::<u64>().ok()?;
            Some((name, sectors * 512))
        })
        .collect();
    v.sort();
    v
}

/// The one disk of `size` bytes, as /dev/<name>: none or two are refused.
fn pick(disks: &[(String, u64)], size: u64) -> Res<String> {
    let of_size: Vec<&str> = disks.iter().filter(|d| d.1 == size).map(|d| d.0.as_str()).collect();
    match of_size[..] {
        [one] => Ok(format!("/dev/{one}")),
        [] => {
            let seen: Vec<String> = disks.iter().map(|(n, s)| format!("{n} ({s} bytes)")).collect();
            let seen = if seen.is_empty() { "none".into() } else { seen.join(", ") };
            Err(format!("no USB drive of {size} bytes, the one the payload named; USB drives here: {seen}"))
        }
        _ => Err(format!(
            "{} USB drives of {size} bytes ({}): unplug all but the one to erase and install again from the payload",
            of_size.len(),
            of_size.join(", ")
        )),
    }
}

/// The USB drive of `size` bytes, once the USB drives have stayed as they are for a moment: a second one of that
/// size may still be coming.
fn chosen(size: u64) -> Res<String> {
    let (sys, also) = (&config().sys_block, &config().usb);
    let (mut seen, mut since) = (vec![], Instant::now());
    wait_for(DRIVE_WAIT, || {
        let now = usb_disks(sys, also);
        if now != seen {
            (seen, since) = (now, Instant::now());
        }
        seen.iter().any(|d| d.1 == size) && since.elapsed() >= SETTLED
    });
    pick(&seen, size)
}

/// What is on disk, for the log before it is erased: its maker's names and its partitions.
fn describe(disk: &str) -> String {
    let mut words: Vec<String> =
        ["device/vendor", "device/model"].iter().filter_map(|f| sysfs(disk, f)).filter(|w| !w.is_empty()).collect();
    let name = disk.trim_start_matches("/dev/");
    let mut parts: Vec<String> = fs::read_dir(config().sys_block.join(name))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("partition").exists())
        .map(|e| {
            let p = e.file_name().to_string_lossy().into_owned();
            let (t, l) = fs_on(&format!("/dev/{p}"));
            if l.is_empty() { format!("{p} ({t})") } else { format!("{p} ({t} '{l}')") }
        })
        .collect();
    parts.sort();
    words.push(if parts.is_empty() { "no partitions".into() } else { format!("partitions {}", parts.join(", ")) });
    words.join(", ")
}

/// The table [`write_layout`] writes on a disk of `bytes` with sectors of `sector` bytes, with a data partition of
/// `data` bytes at its end unless that is 0.
fn layout(bytes: u64, sector: u64, data: u64) -> Res<(Layout, Vec<Entry>)> {
    let l = Layout::new(sector, 0, bytes / sector - 1, 128, &guid()?);
    let mib = MIB / sector;
    let end = (l.last_usable + 1) / mib * mib;
    let data_first = end.saturating_sub(data.div_ceil(sector)) / mib * mib;
    let (root_first, root_last) = (ROOT_START / sector, data_first.saturating_sub(1));
    if root_last < root_first || (root_last + 1 - root_first) * sector < ROOT_MIN {
        let and = if data > 0 { format!(" and before a data partition of {} MiB", data >> 20) } else { String::new() };
        return Err(format!(
            "{} MiB is too small: the root needs {} GiB after the FAT{and}",
            bytes >> 20,
            ROOT_MIN >> 30
        ));
    }
    let part = |n, kind: &str, first_lba, last_lba, name: &str| -> Res<Entry> {
        Ok(Entry { n, kind: kind.into(), uuid: guid()?, name: name.into(), first_lba, last_lba, attrs: 0 })
    };
    let mut parts = vec![
        part(1, gpt::ROOT_X86_64, root_first, root_last, USB_ROOT)?,
        part(2, gpt::ESP, FAT_START / sector, root_first - 1, USB_FAT)?,
    ];
    if data > 0 {
        parts.push(part(3, BASIC_DATA, data_first, end - 1, DATA)?);
    }
    Ok((l, parts))
}

/// Our layout on the whole disk `f`: the root's first MiB as the payload leaves it and no file system's signature
/// before the FAT or at its start, then the table. Returns the partitions.
fn write_layout(f: &File, bytes: u64, sector: u64, data: u64) -> Res<Vec<Entry>> {
    let (l, parts) = layout(bytes, sector, data)?;
    let w = |b: &[u8], at: u64| f.write_all_at(b, at).map_err(|e| format!("write at {at}: {e}"));
    w(&vec![0; sector as usize], 0)?;
    let gap = l.first_usable * sector;
    w(&vec![0; (FAT_START - gap) as usize], gap)?;
    w(&vec![0; MIB as usize], FAT_START)?;
    let mut pending = PENDING.to_vec();
    pending.resize(MIB as usize, 0);
    w(&pending, ROOT_START)?;
    if let Some(d) = parts.get(2) {
        w(&vec![0; MIB as usize], d.first_lba * sector)?;
    }
    gpt::write(f, &l, &parts).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    Ok(parts)
}

/// The kernel's partitions of d as its table now says.
fn reread(d: &Dev, disk: &str) -> Res {
    // udev may still be probing a partition the writes changed: EBUSY a moment.
    let mut failed = None;
    wait_for(5, || {
        failed = (unsafe { libc::ioctl(d.f.as_raw_fd(), BLKRRPART) } != 0).then(std::io::Error::last_os_error);
        failed.as_ref().is_none_or(|e| e.raw_os_error() != Some(libc::EBUSY))
    });
    match failed {
        Some(e) => Err(format!("{disk}: the kernel did not re-read the partition table: {e}")),
        None => Ok(()),
    }
}

/// The partition named name in a table: (number, first LBA, last LBA).
fn in_table(t: &[Entry], name: &str) -> Option<(u32, u64, u64)> {
    t.iter().find(|e| e.name == name).map(|e| (e.n, e.first_lba, e.last_lba))
}

/// The kernel's partitions of disk as `table` names them: root, FAT and the data partition when there is one.
fn kernel_parts(disk: &str, sector: u64, table: &[Entry], data: bool) -> Res {
    let (Some(root), Some(fat)) = (in_table(table, USB_ROOT), in_table(table, USB_FAT)) else {
        return Err(format!("{disk}: no {USB_ROOT} and {USB_FAT} partition"));
    };
    let data = in_table(table, DATA).filter(|_| data);
    if ps5_platform::root::is_block(Path::new(disk)) {
        psboot_install::kernel_parts(disk, sector, &[&[root, fat][..], data.as_slice()].concat())?;
    }
    Ok(())
}

/// The logical sector size of the disk at `disk`, a /dev path. Its GPT is laid out in it, so none is assumed.
fn sector_of(disk: &str) -> Res<u64> {
    sysfs(disk, "queue/logical_block_size")
        .and_then(|s| s.parse().ok())
        .filter(|s| [512, 4096].contains(s))
        .ok_or_else(|| format!("{disk}: could not tell its sector size; not changing it"))
}

/// The USB drive of `size` bytes, with a GPT of a FAT named ps5boot and a root named ps5root: as it is when it
/// has them, else one that [`partition`] erases and partitions so, with a data partition of `data` bytes at its end
/// unless that is 0. Writes nothing.
fn by_size(size: u64, data: u64) -> Res<Drive> {
    let disk = chosen(size)?;
    let sector = sector_of(&disk)?;
    let table = gpt::table(Path::new(&disk), sector);
    if let (Some(root), Some(fat)) = (in_table(&table, USB_ROOT), in_table(&table, USB_FAT)) {
        log(&format!("{disk} has a {USB_FAT} and a {USB_ROOT} partition already"));
        if data > 0 && in_table(&table, DATA).is_none() {
            log(&format!(
                "its partitions stay as they are: no {DATA} partition is added to a drive partitioned before"
            ));
        }
        kernel_parts(&disk, sector, &table, false)?;
        let (part, fat) = (part_path(&disk, root.0), part_path(&disk, fat.0));
        return Ok(Drive { part, fat, data: None, blank: None, disk });
    }
    log(&format!("the USB drive the payload named: {disk}, {} MiB; {}", size >> 20, describe(&disk)));
    to_erase(disk, size, sector, data)
}

/// The USB drive a menu named by its kernel name and size (the settings' drive=), which [`partition`] erases and
/// partitions whatever is on it, with a data partition of `data` bytes at its end unless that is 0. Writes nothing.
fn by_name(name: &str, size: u64, data: u64) -> Res<Drive> {
    let (sys, also) = (&config().sys_block, &config().usb);
    if !usb_disks(sys, also).contains(&(name.to_string(), size)) {
        return Err(format!("{name} is not a USB drive of {size} bytes; not changing it"));
    }
    let disk = format!("/dev/{name}");
    log(&format!("the USB drive the menu named: {disk}, {} MiB; {}", size >> 20, describe(&disk)));
    let sector = sector_of(&disk)?;
    to_erase(disk, size, sector, data)
}

/// `disk`, to be erased and partitioned: not one with an image store, nor one too small.
fn to_erase(disk: String, size: u64, sector: u64, data: u64) -> Res<Drive> {
    if let Some(p) = psboot_install::store_on_disk(&disk) {
        return Err(format!(
            "{disk} holds an image store on {p} (psboot/images): erasing the drive would lose it; not changing it. \
             Pick a USB drive without one, or move the store to another drive"
        ));
    }
    // Checked before the image stores and the network: refused now, not once they are found.
    layout(size, sector, data).map_err(|e| format!("{disk}: {e}"))?;
    log(&format!("{disk} is erased and partitioned once the image and the runtime are found"));
    let (part, fat) = (part_path(&disk, 1), part_path(&disk, 2));
    let data = (data > 0).then(|| part_path(&disk, 3));
    Ok(Drive { part, fat, data, blank: Some(sector), disk })
}

/// The blank drive [`by_size`] found, erased and partitioned, with a data partition of `data` bytes unless 0.
fn partition(s: &Drive, size: u64, sector: u64, data: u64) -> Res {
    let disk = &s.disk;
    let and = match data {
        0 => String::new(),
        d => format!(", and at its end {} MiB of exFAT named {DATA} for image stores", d >> 20),
    };
    log(&format!("partitioning {disk}, erasing all of it: a FAT named {USB_FAT}, the rest the root, {USB_ROOT}{and}"));
    cancel_point()?;
    let d = open(disk, "was the USB drive unplugged?", true)?;
    if d.size != size {
        return Err(format!("{disk} has {} bytes now, not {size}; not changing it", d.size));
    }
    let table = write_layout(&d.f, size, sector, data).map_err(|e| format!("{disk}: {e}"))?;
    if d.block {
        reread(&d, disk)?;
    }
    kernel_parts(disk, sector, &table, true)
}

/// The FAT the boot files go to: made on a drive partitioned here, or partitioned by an earlier run that stopped
/// before it.
fn fat_on(fat: &str) -> Res {
    if probe(Path::new(fat)).is_some_and(|f| f.kind == "vfat") {
        return Ok(());
    }
    log(&format!("{fat}: a FAT file system for the boot files"));
    run("mkfs.vfat", &["-F", "32", "-n", FAT_LABEL, fat], 0)
}

/// The data partition this run made: exFAT, unless something is on it already.
fn data_on(data: &str) -> Res {
    if probe(Path::new(data)).is_some() {
        return Ok(());
    }
    log(&format!("{data}: an exFAT file system named {DATA}, which installs leave as it is"));
    run("mkfs.exfat", &["-L", DATA, data], 0)
}

/// The payload's mark on a root it emptied for the installer.
fn pending(part: &str) -> bool {
    let mut b = [0; PENDING.len()];
    File::open(part).and_then(|mut f| f.read_exact(&mut b)).is_ok() && b == PENDING
}

/// The root is one to install to: one the payload emptied, or an install that did not finish.
fn ready(s: &Drive) -> Res {
    if !wait_for(DEVICE_WAIT, || Path::new(&s.part).exists() && Path::new(&s.fat).exists()) {
        return Err(format!("{} has no {} and {} yet", s.disk, s.part, s.fat));
    }
    let (t, l) = fs_on(&s.part);
    if t == "?" && !pending(&s.part) {
        return Err(format!("{} is not a root the payload emptied; reinstall the USB drive from the payload", s.part));
    }
    if !unfinished(t, &l) {
        return Err(format!("{} has a {t} file system labelled '{l}'; not touching it", s.part));
    }
    Ok(())
}

/// The USB drive the payload emptied, found by `find`: by its root's partition name, or, with a size, the drive the
/// payload named, or by its kernel name too, the drive a menu named; with a data partition of `data` bytes when
/// `prepare` partitions it.
pub struct Usb {
    size: Option<u64>,
    name: Option<String>,
    data: u64,
    drive: Option<Drive>,
}

impl Usb {
    pub fn new(size: Option<u64>, data: u64) -> Usb {
        Usb { size, name: None, data, drive: None }
    }

    /// The drive `name` of `size` bytes, erased whatever is on it.
    pub fn named(name: &str, size: u64, data: u64) -> Usb {
        Usb { size: Some(size), name: Some(name.into()), data, drive: None }
    }

    fn drive(&self) -> Res<&Drive> {
        self.drive.as_ref().ok_or_else(|| "no USB drive found yet".into())
    }
}

impl Target for Usb {
    fn name(&self) -> &'static str {
        USB_ROOT
    }

    fn find(&mut self, _image: &str, _root: &Root) -> Res {
        let s = match (&self.name, self.size) {
            (Some(name), Some(size)) => by_name(name, size, self.data)?,
            (_, Some(size)) => by_size(size, self.data)?,
            _ => find(ROOT_WAIT)?,
        };
        if s.blank.is_none() {
            ready(&s)?;
        }
        self.drive = Some(s);
        Ok(())
    }

    fn prepare(&mut self, _image: &str, _root: &Root) -> Res {
        let s = self.drive()?;
        if let (Some(sector), Some(size)) = (s.blank, self.size) {
            partition(s, size, sector, self.data)?;
            ready(s)?;
        }
        log(&format!("installing to {}", s.part));
        cancel_point()?;
        if self.size.is_some() {
            fat_on(&s.fat)?;
        }
        if let Some(d) = s.data.as_deref().filter(|_| s.blank.is_some()) {
            data_on(d)?;
        }
        Ok(())
    }

    /// Its root and FAT: a data partition after them is not the install's. All of a drive that is partitioned.
    fn parts(&self) -> Vec<String> {
        match &self.drive {
            Some(d) if d.blank.is_some() => vec![d.disk.clone()],
            Some(d) => vec![d.part.clone(), d.fat.clone()],
            None => vec![],
        }
    }

    fn open_root(&self, _root: &Root) -> Res<(String, Dev, Option<String>)> {
        let s = self.drive()?;
        Ok((s.part.clone(), open(&s.part, "", true)?, None))
    }

    /// The image's psboot replaces the installer on the FAT; an image without psboot (one that boots the platform
    /// kernel) keeps the FAT's. Stage-1 finds a root labelled ps5root itself; cmdline.txt names any other, and is
    /// there either way.
    fn boot_files(&mut self, dir: &Path, root: &Root) -> Res {
        let fat = &self.drive()?.fat;
        let efi = image_psboot(dir);
        with_mounted(fat, |m| {
            match &efi {
                Ok(efi) => {
                    log("FAT partition: the image's psboot");
                    crate::shipped_boot_files(m, efi)?;
                }
                Err(e) if ps5_platform::boot_files(m).is_some() => {
                    log(&format!("FAT partition: its own psboot stays ({e})"));
                }
                Err(e) => return Err(e.clone()),
            }
            if root.label != USB_ROOT {
                log(&format!("cmdline.txt: {}", set_root_arg(m, &root.label)?));
            }
            crate::keep_cmdline(m)?;
            crate::own_kernel(m);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    /// A sysfs with block devices: (name, its device's path under devices/, size in sectors, a partition).
    fn sysfs_with(dir: &Path, devs: &[(&str, &str, u64, bool)]) -> std::path::PathBuf {
        let block = dir.join("class/block");
        fs::create_dir_all(&block).unwrap();
        for (name, at, sectors, partition) in devs {
            let d = dir.join("devices").join(at).join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("size"), format!("{sectors}\n")).unwrap();
            if *partition {
                fs::write(d.join("partition"), "1\n").unwrap();
            }
            symlink(&d, block.join(name)).unwrap();
        }
        block
    }

    #[test]
    fn the_drive_of_that_size_or_none() {
        let t = std::env::temp_dir().join(format!("ps5-install-usb-disks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        let usb = "pci0000:00/0000:00:14.0/usb2/2-1/2-1:1.0/host6/target6:0:0/6:0:0:0/block";
        let sys = sysfs_with(
            &t,
            &[
                ("sda", usb, 60_062_500, false),
                ("sda1", &format!("{usb}/sda"), 1_000, true),
                ("sdb", "pci0000:00/0000:00:17.0/ata1/host0/target0:0:0/0:0:0:0/block", 60_062_500, false),
                ("nvme0n1", "pci0000:00/0000:00:1d.0/usb3/nvme/nvme0", 60_062_500, false),
                ("loop3", "virtual/block", 4_000_000, false),
                ("sdc", &usb.replace("2-1", "2-2"), 120_000_000, false),
            ],
        );
        let size = 60_062_500 * 512;
        // A disk on SATA, the M.2 SSD (even one that looks as if it were on a USB bus) and a partition are not USB
        // drives.
        let disks = usb_disks(&sys, &[]);
        assert_eq!(disks, [("sda".to_string(), size), ("sdc".to_string(), 120_000_000 * 512)]);
        assert_eq!(pick(&disks, size).as_deref(), Ok("/dev/sda"));
        let none = pick(&disks, size + 512).unwrap_err();
        assert!(none.starts_with(&format!("no USB drive of {}", size + 512)) && none.contains("sda ("), "{none}");
        assert!(pick(&[], size).unwrap_err().ends_with("USB drives here: none"));
        let also = ["loop3".to_string(), "nvme0n1".to_string(), "sdb".to_string()];
        let two = usb_disks(&sys, &also);
        assert_eq!(two.iter().map(|d| d.0.as_str()).collect::<Vec<_>>(), ["loop3", "sda", "sdb", "sdc"]);
        let refused = pick(&two, size).unwrap_err();
        assert!(refused.starts_with(&format!("2 USB drives of {size} bytes (sda, sdb)")), "{refused}");
        assert_eq!(pick(&two, 4_000_000 * 512).as_deref(), Ok("/dev/loop3"));
        fs::remove_dir_all(&t).unwrap();
    }

    /// A disk whose sector size is not found, as one named without /dev, is not taken to have 512-byte sectors.
    #[test]
    fn no_sector_size_assumed() {
        for disk in ["psboot-none", "/dev/psboot-none"] {
            assert!(sector_of(disk).unwrap_err().ends_with("could not tell its sector size; not changing it"));
        }
    }

    fn sfdisk(img: &Path, args: &[&str]) -> String {
        let o = Command::new("sfdisk").args(args).arg(img).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    }

    /// The FAT from 1 MiB, the root from 500 MiB to the end of the drive; nothing left of the file systems before
    /// it.
    #[test]
    #[ignore = "needs sfdisk"]
    fn as_make_disk_laid_it_out() {
        let img = std::env::temp_dir().join(format!("ps5-usb-layout-{}.img", std::process::id()));
        let size = (6 << 30) + 12345 * 512;
        let f = File::options().read(true).write(true).create(true).truncate(true).open(&img).unwrap();
        f.set_len(size).unwrap();
        // An old MBR and a FAT where the new FAT starts, and data in the new root.
        f.write_all_at(&[0x55, 0xaa], 510).unwrap();
        f.write_all_at(b"MSWIN4.1", FAT_START + 3).unwrap();
        f.write_all_at(&[0xee; 4096], ROOT_START).unwrap();
        assert!(layout(ROOT_START + (4 << 30) - MIB, 512, 0).unwrap_err().contains("too small"));
        assert!(layout(size, 512, 2 << 30).unwrap_err().ends_with("before a data partition of 2048 MiB"));
        write_layout(&f, size, 512, 0).unwrap();
        sfdisk(&img, &["--verify"]);
        let dump = sfdisk(&img, &["--dump"]);
        let _ = fs::remove_file(&img);
        let line = |name: &str| dump.lines().find(|l| l.contains(&format!("name=\"{name}\""))).unwrap().to_string();
        let mib = MIB / 512;
        let root = line(USB_ROOT);
        assert!(
            root.contains("1 : start=     1024000, size=    11571200, type=4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709"),
            "{root}"
        );
        let fat = line(USB_FAT);
        assert!(
            fat.contains("2 : start=        2048, size=     1021952, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B"),
            "{fat}"
        );
        assert_eq!((1_024_000 + 11_571_200) % mib, 0);
        let mut b = vec![0; MIB as usize];
        f.read_exact_at(&mut b, FAT_START).unwrap();
        assert!(b.iter().all(|&c| c == 0), "the old FAT's signature is gone");
        f.read_exact_at(&mut b, ROOT_START).unwrap();
        assert!(b.starts_with(PENDING) && b[PENDING.len()..].iter().all(|&c| c == 0));
    }

    /// With a data partition: the root up to it, it to the end, each on a MiB.
    #[test]
    #[ignore = "needs sfdisk"]
    fn a_data_partition_at_the_end() {
        let img = std::env::temp_dir().join(format!("ps5-usb-data-{}.img", std::process::id()));
        let size = (12 << 30) + 12345 * 512;
        let f = File::options().read(true).write(true).create(true).truncate(true).open(&img).unwrap();
        f.set_len(size).unwrap();
        f.write_all_at(&[0xee; 4096], size - (3 << 30)).unwrap();
        let parts = write_layout(&f, size, 512, 3 << 30).unwrap();
        sfdisk(&img, &["--verify"]);
        let dump = sfdisk(&img, &["--dump"]);
        let _ = fs::remove_file(&img);
        let line = |name: &str| dump.lines().find(|l| l.contains(&format!("name=\"{name}\""))).unwrap().to_string();
        let data = line(DATA);
        let mib = MIB / 512;
        let (first, last) = (parts[2].first_lba, parts[2].last_lba);
        assert!(
            data.contains(&format!(
                "3 : start={first:>12}, size={:>12}, type=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7",
                last + 1 - first
            )),
            "{data}"
        );
        assert_eq!((first % mib, (last + 1) % mib), (0, 0));
        assert!((last + 1 - first) * 512 >= 3 << 30 && (last + 1 - first) * 512 < (3 << 30) + MIB);
        assert_eq!(parts[0].last_lba + 1, first, "the root up to it");
        assert!((size / 512 - 34) - last < mib, "it to the end");
        let mut b = vec![0; MIB as usize];
        f.read_exact_at(&mut b, first * 512).unwrap();
        assert!(b.iter().all(|&c| c == 0), "nothing of an old file system at its start");
    }
}
