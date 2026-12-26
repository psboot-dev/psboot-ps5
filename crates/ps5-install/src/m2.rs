//! The M.2 SSD: its partition table (init) and an install onto it.
use crate::{DEVICE_WAIT, keep_cmdline, own_kernel, plain, set_root_arg, shipped_boot_files};
use ps5_platform::gpt::{self, Entry, Layout, PS5_MBR_LBA, PS5_TAIL, Place};
use ps5_platform::root::{M2_ESP, M2_ROOT, disk_of, is_m2};
use ps5_platform::{boot_files, cmdline, fat_dir, is_ps5};
use psboot_install::cancel_point;
use psboot_install::udev_props as props;
use psboot_install::{
    BLKRRPART, Dev, Res, confirm, dev_name, log, mounted, open, part_path, sysfs, wait_for, with_mounted,
};
use psboot_install::{Root, image_psboot};
use psboot_install::{Target, fs_on, unfinished};
use psboot_install::{config, test_hook as hook};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, FileTypeExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

/// The slots of the table init makes in the PS5's form; an ordinary disk's has 128.
const ENTRIES: u32 = 32;
/// The ESP after the root: psboot's boot files, and the composefs backend's kernels and entries.
const ESP_SECTORS: u64 = 2048 * 1024;
/// The least room for the root.
const ROOT_MIN_SECTORS: u64 = 4 * 2048 * 1024;
const PS5_DISK: &str = "/dev/nvme0n1";
/// How long `auto` waits before it erases the SSD for its first install, and how often it says so.
const ERASE_DELAY: Duration = Duration::from_secs(30);
const ERASE_NOTICE: Duration = Duration::from_secs(5);

/// Where the boot files go after an M.2 SSD install.
#[derive(Clone)]
pub enum Fat {
    /// The FAT partition, which has to be mounted here.
    Mounted(PathBuf),
    /// A directory standing in for it.
    Dir(PathBuf),
    /// No FAT partition: stage-1's installer, booted from /data.
    None,
}

impl Fat {
    /// The FAT partition where Linux mounts it ([`fat_dir`]), unless PSBOOT_INSTALL_EFI names a directory or
    /// `none` (the tests).
    pub fn from_env() -> Fat {
        match hook("EFI") {
            None => Fat::Mounted(fat_dir()),
            Some(n) if n == "none" => Fat::None,
            Some(d) => Fat::Dir(d.into()),
        }
    }
}

/// The M.2 SSD, unless one is named: on a PS5 only, where it is the one NVMe disk.
pub fn disk_path() -> Res<String> {
    match &config().disk {
        Some(d) => Ok(d.clone()),
        None if is_ps5() => Ok(PS5_DISK.into()),
        None => Err("this is not a PS5: name the disk with --disk".into()),
    }
}

/// Whether `name`, the M.2 SSD or a partition of it, is to be read-only: in a distribution's live image, by the
/// kernel's command line, unless the SSD's GPT is in the plain form. The image's installer finds no other, takes the
/// SSD for an empty one and erases it.
pub fn kept_from_live(name: &str, cmdline: &str) -> bool {
    let disk = Path::new("/dev").join(disk_of(name));
    let plain = || File::open(&disk).is_ok_and(|f| Place::of(&f).is_plain());
    is_m2(name) && live(cmdline) && !plain()
}

/// Fedora's and Anaconda's own, Ubuntu's and Debian's, Arch's, and those that name the file an image is in. Ubuntu's
/// menus have `---` alone: its installers write what follows it to the installed system's command line, not the word.
fn live(cmdline: &str) -> bool {
    const LIVE_KEYS: [&str; 6] =
        ["root=live:", "inst.stage2=", "archisobasedir=", "iso-scan/filename=", "findiso=", "img_loop="];
    let is = |a: &str| {
        matches!(a, "rd.live.image" | "boot=casper" | "boot=live" | "---") || LIVE_KEYS.iter().any(|k| a.starts_with(k))
    };
    cmdline.split_ascii_whitespace().any(is)
}

pub fn part(n: u32) -> Res<String> {
    Ok(part_path(&disk_path()?, n))
}

/// The SSD and where its GPT is.
pub fn open_disk(write: bool) -> Res<(Dev, Place)> {
    let path = disk_path()?;
    let d = open(&path, "is the M.2 SSD in?", write)?;
    if d.block && sysfs(&path, "queue/logical_block_size").as_deref() != Some("512") {
        return Err(format!("{path} does not have 512-byte sectors"));
    }
    if d.size / 512 < PS5_MBR_LBA + ROOT_MIN_SECTORS + PS5_TAIL + 2 {
        return Err(format!("{path} is too small"));
    }
    let place = Place::of(&d.f);
    if gpt::other_form(&d.f, place).is_some() {
        return Err(format!("{path}'s partition table has another form from the next start on: restart first"));
    }
    Ok((d, place))
}

fn zeros(f: &File, off: u64, len: u64) -> Res<bool> {
    let mut buf = vec![0; 1 << 20];
    for at in (off..off + len).step_by(buf.len()) {
        let n = (off + len - at).min(buf.len() as u64) as usize;
        f.read_exact_at(&mut buf[..n], at).map_err(|e| format!("read: {e}"))?;
        if buf[..n].iter().any(|&b| b != 0) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn guid() -> Res<String> {
    let mut g = [0; 16];
    File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut g)).map_err(|e| format!("/dev/urandom: {e}"))?;
    g[7] = g[7] & 0x0f | 0x40;
    g[8] = g[8] & 0x3f | 0x80;
    Ok(gpt::guid(&g))
}

/// Where init puts the root and the ESP after it: first, last LBA of the root, last of the ESP.
pub fn layout(place: Place) -> (u64, u64, u64) {
    let t = table(place, "");
    let start = t.first_usable.div_ceil(2048) * 2048;
    let esp_end = (t.last_usable + 1) / 2048 * 2048 - 1;
    (start, esp_end - ESP_SECTORS, esp_end)
}

/// The SSD's GPT: an ordinary disk's, or the one the PS5 kernel reads, as m2_init lays it out: 32 entries, and
/// partitions right after them.
fn table(place: Place, disk_guid: &str) -> Layout {
    if place.is_plain() {
        return Layout::new(512, 0, place.last, 128, disk_guid);
    }
    let sectors = ENTRIES as u64 * 128 / 512;
    Layout {
        first_usable: place.header() + 1 + sectors,
        last_usable: place.last - sectors - 1,
        ..Layout::new(512, place.mbr, place.last, ENTRIES, disk_guid)
    }
}

pub fn write_table(f: &File, place: Place, parts: &[Entry], disk_guid: &str) -> io::Result<()> {
    gpt::write(f, &table(place, disk_guid), parts)
}

fn entry(n: u32, kind: &str, uuid: String, first_lba: u64, last_lba: u64, name: &str) -> Entry {
    Entry { n, kind: kind.into(), uuid, name: name.into(), first_lba, last_lba, attrs: 0 }
}

/// The table's root made to end where init ends it and the ESP put after it; what else the table says of the root
/// and of the disk stays.
pub fn add_esp(f: &File, place: Place, esp_guid: String) -> Res {
    let (was, mut parts) =
        gpt::read_layout(f, place.header(), 512).ok_or("the PS5 GPT does not pass its checks; not changing it")?;
    let (_, end, esp_end) = layout(place);
    parts.retain(|p| p.n == 1);
    parts.first_mut().ok_or("the PS5 GPT has no partition 1")?.last_lba = end;
    parts.push(entry(2, gpt::ESP, esp_guid, end + 1, esp_end, M2_ESP));
    write_table(f, place, &parts, &was.disk_guid).map_err(|e| e.to_string())
}

/// The SSD opened as init opens it, refused as init refuses it before it writes.
fn init_ready(write: bool) -> Res<(Dev, Place)> {
    let path = disk_path()?;
    let (d, place) = open_disk(write)?;
    // Never formatted by PS5 OS: it would ask to, erasing this.
    if !place.is_plain() && zeros(&d.f, 0, PS5_MBR_LBA * 512)? && zeros(&d.f, (place.last + 1) * 512, PS5_TAIL * 512)? {
        return Err(format!("{path} looks blank. Format it in PS5 OS first: Settings > Storage > M.2 SSD Storage."));
    }
    Ok((d, place))
}

/// Whether a GPT on the disk has the root init makes as its partition 1. Read from the disk, not from the kernel's
/// partitions, which may not be there yet: an ordinary GPT and the one at `place`, each with its backup. An error
/// when that cannot be told: the disk is not read, a table on it fails its checks, or the one at `place` holds
/// partitions init did not make (another tool's Linux, a distribution's own installer's).
fn root_in(f: &File, sectors: u64, place: Place) -> Res<bool> {
    let (mut failed, mut others) = (false, false);
    let ps5 = [place.header(), place.last];
    for lba in [1, sectors.saturating_sub(1), ps5[0], ps5[1]] {
        if lba == 0 || lba >= sectors {
            continue;
        }
        let mut h = [0; 512];
        f.read_exact_at(&mut h, lba * 512).map_err(|e| format!("read: {e}"))?;
        if !h.starts_with(gpt::SIGNATURE) {
            continue;
        }
        match gpt::read_at(f, lba, 512) {
            Some(t) if t.iter().any(|e| e.n == 1 && e.name == M2_ROOT) => return Ok(true),
            // init_empty's, with nothing in it yet.
            Some(t) => others |= ps5.contains(&lba) && t.iter().any(|e| Some(e.n) != gpt::m2_esp(&t)),
            None => failed = true,
        }
    }
    let why = match (failed, others) {
        (false, false) => return Ok(false),
        (true, _) => "a partition table on it does not pass its checks",
        (false, true) => "its partitions are not the ones ps5-install init makes",
    };
    Err(format!("{why}, so Linux may be on it; not erasing it. To erase it all the same: sudo ps5-install init"))
}

/// [`root_in`] for the disk at `path`.
fn has_root(path: &str) -> Res<bool> {
    let size = File::open(path).and_then(|mut f| Ok((f.seek(SeekFrom::End(0))?, f)));
    let (size, f) = size.map_err(|e| format!("{path}: {e}"))?;
    root_in(&f, size / 512, Place::of(&f)).map_err(|e| format!("{path}: {e}"))
}

pub fn init(yes: bool) -> Res {
    init_as(yes, false, true)?;
    plain::new_table();
    log("done: start PS5 OS once; if it asks to format the M.2 SSD, do not, the SSD cannot be used this way");
    log("then start Linux from the USB drive again and run: sudo ps5-install install");
    Ok(())
}

/// [`init`] without the root, on an SSD with no Linux partition, for a person to divide: the ESP is formatted.
pub fn init_empty() -> Res {
    init_as(true, true, false)?;
    let esp = esp()?;
    wait_for(DEVICE_WAIT, || Path::new(&esp).exists());
    let o = Command::new("mkfs.vfat").arg(&esp).output().map_err(|e| format!("mkfs.vfat: {e}"))?;
    match o.status.success() {
        true => Ok(()),
        false => Err(format!("mkfs.vfat {esp}: {}", String::from_utf8_lossy(&o.stderr).trim())),
    }
}

/// The partitions init makes: the root, unless a person makes it, and the ESP.
pub fn parts(place: Place, root: bool) -> Res<Vec<Entry>> {
    let (start, end, esp_end) = layout(place);
    let mut v = vec![entry(2, gpt::ESP, guid()?, end + 1, esp_end, M2_ESP)];
    if root {
        v.insert(0, entry(1, gpt::ROOT_X86_64, guid()?, start, end, M2_ROOT));
    }
    Ok(v)
}

/// [`init`]; with `first`, only while the SSD still has no Linux partition, looked for through the handle that
/// writes the table; without the `root`, only the ESP is made.
fn init_as(yes: bool, first: bool, root: bool) -> Res {
    let path = disk_path()?;
    let (d, place) = init_ready(true)?;
    if first && root_in(&d.f, d.size / 512, place).map_err(|e| format!("{path}: {e}"))? {
        return Err(format!("{path} has a Linux partition now; not erasing it"));
    }
    let (start, end, esp_end) = layout(place);
    let model = sysfs(&path, "device/model").map(|m| format!(" ({m})")).unwrap_or_default();
    log(&format!("{path}{model} {} GiB", d.size >> 30));
    if root {
        log(&format!("partition 1: LBA {start}..{end} ({} GiB), named {M2_ROOT}", (end - start + 1) >> 21));
    }
    log(&format!("partition 2: LBA {}..{esp_end} ({} GiB), the ESP, named {M2_ESP}", end + 1, ESP_SECTORS >> 21));
    confirm(yes, &format!("This erases what PS5 OS stored on {path} (games, apps) and Linux on it, if any."))?;
    let mut parts = parts(place, root)?;
    // Without the ESP, as older versions made it: PSBOOT_INSTALL_ESP=0 (the migration test).
    if root && hook("ESP").is_some_and(|e| e == "0") {
        parts.truncate(1);
        parts[0].last_lba = esp_end;
    }
    write_table(&d.f, place, &parts, &guid()?).map_err(|e| format!("{path}: {e}"))?;
    if d.block {
        drop(d);
        let rr = File::open(&path).map(|f| unsafe { libc::ioctl(f.as_raw_fd(), BLKRRPART) });
        if !matches!(rr, Ok(0)) {
            log("the kernel did not re-read the partition table; reboot before installing");
        }
    }
    Ok(())
}

/// The ESP init makes: psboot's boot files, and the composefs backend's kernels and entries.
pub fn esp() -> Res<String> {
    let disk = disk_path()?;
    gpt::m2_esp(&gpt::table(Path::new(&disk), 512)).map(|n| part_path(&disk, n)).ok_or_else(|| {
        format!("{disk} has no ESP after the root; init makes one (and erases the SSD): sudo ps5-install init")
    })
}

/// The partition's GPT name: the PS5 kernel's, else ours (a test's disk).
pub fn part_name(part: &str) -> Option<String> {
    let name = dev_name(part)?;
    sysfs(part, "uevent")
        .and_then(|u| u.lines().find_map(|l| l.strip_prefix("PARTNAME=").map(str::to_string)))
        .or_else(|| props(&name, gpt::ps5_table).into_iter().find(|(k, _)| k == "ID_PART_ENTRY_NAME").map(|p| p.1))
}

/// Partition 1 holds nothing to keep: no file system, or a root whose install did not finish.
fn unfinished_root(part: &str) -> Res {
    match fs_on(part) {
        (t, l) if unfinished(t, &l) => Ok(()),
        (t, l) => Err(format!("{part} has a {t} file system labelled '{l}'; not touching it")),
    }
}

/// The image's psboot onto the FAT partition, and the root in its cmdline.txt; returns that line. An image without
/// psboot (one that boots the platform kernel) keeps the FAT's.
fn fat_files(efi: &Path, dir: &Path, root: &Root) -> Res<String> {
    match image_psboot(dir) {
        Ok(psboot) => {
            log(&format!("FAT partition: the image's psboot, {}=LABEL={}", cmdline::ROOT, root.label));
            shipped_boot_files(efi, &psboot)?;
        }
        Err(e) if boot_files(efi).is_some() => log(&format!("FAT partition: its own psboot stays ({e})")),
        Err(e) => return Err(e),
    }
    set_root_arg(efi, &root.label)
}

/// The image's psboot onto the ESP after the root, `esp`, with the root labelled `label` (else the default) in its
/// cmdline.txt: the installed system mounts that ESP and updates its psboot, and stage-1 started from elsewhere boots
/// the root through it. An image without psboot leaves it as the method made it.
pub fn esp_files(esp: &str, tree: &Path, label: Option<&str>) -> Res {
    let psboot = match image_psboot(tree) {
        Ok(p) => p,
        Err(e) => {
            log(&format!("{esp}: no psboot for it ({e})"));
            return Ok(());
        }
    };
    log(&format!("{esp}: the image's psboot"));
    with_mounted(esp, |m| {
        shipped_boot_files(m, &psboot)?;
        match label {
            Some(l) => set_root_arg(m, l).map(drop),
            None => keep_cmdline(m),
        }?;
        own_kernel(m);
        Ok(())
    })
}

/// What `prepare` does first, as `init` does: erase the SSD, which has no Linux partition yet, or partition it again
/// for the ESP.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Init {
    No,
    Erase,
    Esp,
}

/// The M.2 SSD's partition 1, or the one config names. Its boot files go to fat.
pub struct M2 {
    fat: Fat,
    line: String,
    init: Init,
}

impl M2 {
    pub fn new(fat: Fat) -> M2 {
        M2 { fat, line: String::new(), init: Init::No }
    }
}

impl Target for M2 {
    fn name(&self) -> &'static str {
        M2_ROOT
    }

    fn find(&mut self, _image: &str, _root: &Root) -> Res {
        let (disk, part) = (disk_path()?, part(1)?);
        if !wait_for(DEVICE_WAIT, || Path::new(&disk).exists()) {
            return Err(format!("no M.2 SSD ({disk})"));
        }
        let ready = || init_ready(false).map(drop).map_err(|e| format!("could not partition the SSD: {e}"));
        if !has_root(&disk)? {
            ready()?;
            log("the M.2 SSD has no Linux partition yet: it is erased once the image and the runtime are found");
            self.init = Init::Erase;
            return Ok(());
        }
        if !wait_for(DEVICE_WAIT, || Path::new(&part).exists()) {
            return Err(format!("{disk} has a Linux partition, but there is no {part}; not touching it"));
        }
        unfinished_root(&part)?;
        log(&format!("{part} holds an install that did not finish; installing again"));
        // Partitioned before init made an ESP: nothing on it to keep.
        if esp().is_err() {
            ready()?;
            self.init = Init::Esp;
        }
        Ok(())
    }

    fn prepare(&mut self, image: &str, _root: &Root) -> Res {
        let part = part(1)?;
        match self.init {
            Init::No => {}
            Init::Erase => {
                log("the M.2 SSD has no Linux partition yet.");
                log(&format!("It will be ERASED for {image}: games and apps PS5 OS keeps on it too."));
                let mut left = ERASE_DELAY;
                while !left.is_zero() {
                    log(&format!("erasing in {} s; turn the PS5 off to keep the SSD as it is", left.as_secs()));
                    sleep(ERASE_NOTICE);
                    left = left.saturating_sub(ERASE_NOTICE);
                }
                cancel_point()?;
                init_as(true, true, true).map_err(|e| format!("could not partition the SSD: {e}"))?;
                wait_for(DEVICE_WAIT, || Path::new(&part).exists());
            }
            Init::Esp => {
                log("the M.2 SSD has no ESP after the root; partitioning it again");
                cancel_point()?;
                unfinished_root(&part)?;
                init_as(true, false, true).map_err(|e| format!("could not partition the SSD: {e}"))?;
                wait_for(DEVICE_WAIT, || Path::new(&part).exists() && esp().is_ok_and(|e| Path::new(&e).exists()));
            }
        }
        Ok(())
    }

    fn open_root(&self, _root: &Root) -> Res<(String, Dev, Option<String>)> {
        let (part, esp) = match config().part.clone() {
            Some(p) => (p, None),
            None => {
                open_disk(false)?;
                (part(1)?, Some(esp()?))
            }
        };
        if fs::metadata(&part).is_ok_and(|m| m.file_type().is_block_device())
            && part_name(&part).is_none_or(|n| n != M2_ROOT)
        {
            return Err(format!("{part} is not the partition ps5-install init makes. Run: sudo ps5-install init"));
        }
        let p = open(&part, "run: sudo ps5-install init", true)?;
        if let Fat::Mounted(d) = &self.fat
            && !mounted(d)
        {
            return Err(format!("the FAT partition is not mounted at {}", d.display()));
        }
        Ok((part, p, esp))
    }

    fn parts(&self) -> Vec<String> {
        disk_path().into_iter().chain(config().part.clone()).collect()
    }

    /// The FAT's, and the M.2 SSD's ESP's unless the root is a partition config names.
    fn boot_files(&mut self, dir: &Path, root: &Root) -> Res {
        if let Fat::Mounted(efi) | Fat::Dir(efi) = &self.fat {
            self.line = fat_files(efi, dir, root)?;
        }
        if config().part.is_none() {
            esp_files(&esp()?, dir, Some(&root.label))?;
        }
        // Last: nothing finds the partitions in the table again before the next start.
        if self.init != Init::No && plain::known_to(dir) {
            plain::new_table();
        }
        Ok(())
    }

    fn done(&self, root: &Root) {
        if let Fat::None = self.fat {
            log("done");
            return;
        }
        unsafe { libc::sync() };
        println!("{}", self.line);
        log("done: reboot to start from the M.2 SSD");
        let arg = format!("{}=LABEL={}", cmdline::ROOT, root.label);
        log(&format!("to start from the USB drive again, remove {arg} from cmdline.txt on the FAT partition"));
        log("to start without it, start from the SSD once, then run the payload's \"Keep the Linux on the M.2 SSD\"");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ps5_platform::gpt::crc32;

    #[test]
    fn a_live_image_does_not_write_to_the_ssd() {
        for line in [
            "root=live:CDLABEL=Fedora-WS-Live-45 rd.live.image quiet",
            // Ubuntu's loopback.cfg and grub.cfg, desktop and server.
            "iso-scan/filename=/isos/ubuntu-26.04.1-desktop-amd64.iso --- quiet splash",
            "--- quiet splash",
            "iso-scan/filename=/isos/ubuntu-24.04.5-live-server-amd64.iso --- console=tty0",
            "---",
            "boot=casper quiet splash --",
            "boot=live components findiso=/isos/debian.iso",
            "archisobasedir=arch img_dev=UUID=1 img_loop=/isos/arch.iso",
            "inst.stage2=hd:LABEL=AlmaLinux-10-3-x86_64-dvd",
        ] {
            assert!(live(line), "{line}");
        }
        for line in [
            "root=UUID=1 ro rootflags=subvol=root boot=UUID=2 rhgb quiet",
            "BOOT_IMAGE=/boot/vmlinuz-7.0.0-14-generic root=UUID=1 ro quiet splash crashkernel=2G-4G:320M",
            "root=LABEL=ps5root-m2 rw ostree=/ostree/boot.1/default/0/0 psboot.counted=x",
            "root=UUID=1 rw composefs=0123",
            include_str!("../../../platform/cmdline"),
        ] {
            assert!(!live(line), "{line}");
        }
        let line = "rd.live.image";
        assert!(kept_from_live("nvme9n9p1", line) && !kept_from_live("sda", line));
    }

    /// The headers and entries are, byte for byte, what the writer before psboot's made of the same partitions
    /// and GUIDs (their CRC32s, taken from it); its protective MBR had zeros for the partition's CHS.
    #[test]
    fn the_table_as_it_was_written_before() {
        let img = std::env::temp_dir().join(format!("ps5-m2-table-{}.img", std::process::id()));
        let f = File::options().read(true).write(true).create(true).truncate(true).open(&img).unwrap();
        f.set_len(8 << 30).unwrap();
        let place = Place::whole((8 << 30) / 512);
        let last = place.last;
        let (start, end, esp_end) = layout(place);
        assert_eq!((last, start, end, esp_end), (16742991, 67584, 14645247, 16742399));
        let g = |n: u8| format!("01234567-89ab-4def-8123-4567890000{n:02x}");
        let read = |lba: u64, n: u64| {
            let mut b = vec![0; (n * 512) as usize];
            f.read_exact_at(&mut b, lba * 512).unwrap();
            b
        };
        // The primary header, its entries, the backup's entries, its header.
        let crcs = || {
            [(PS5_MBR_LBA + 1, 1), (PS5_MBR_LBA + 2, 8), (last - 8, 8), (last, 1)].map(|(at, n)| crc32(&read(at, n)))
        };
        let both = [0x84fc987b, 0xad15532d, 0xad15532d, 0x161e787f];

        // init without the ESP, as older versions made it, then migrate's edit: as init makes it now.
        let alone = entry(1, gpt::ROOT_X86_64, g(1), start, esp_end, M2_ROOT);
        write_table(&f, place, std::slice::from_ref(&alone), &g(0)).unwrap();
        assert_eq!(crcs(), [0xd6a2bdde, 0xde913abe, 0xde913abe, 0x44405dda]);
        add_esp(&f, place, g(2)).unwrap();
        assert_eq!(crcs(), both);
        let root = Entry { last_lba: end, ..alone.clone() };
        let parts = [root.clone(), entry(2, gpt::ESP, g(2), end + 1, esp_end, M2_ESP)];
        write_table(&f, place, &parts, &g(0)).unwrap();
        assert_eq!(crcs(), both);
        // What the PS5 plugin and the kernel take: both copies, checked.
        assert_eq!(gpt::read_at(&f, gpt::PS5_HEADER_LBA, 512).as_deref(), Some(&parts[..]));
        assert_eq!(gpt::read_at(&f, last, 512).as_deref(), Some(&parts[..]));

        let mbr = read(PS5_MBR_LBA, 1);
        assert!(mbr[..446].iter().chain(&mbr[462..510]).all(|&b| b == 0) && mbr[510..] == [0x55, 0xaa]);
        // Type 0xee from LBA 65537, 16677455 sectors; before: 0, 0, 0, 0, 0xee, 0, 0, 0 and the same LBAs.
        assert_eq!(mbr[446..462], [0, 0, 2, 0, 0xee, 0xff, 0xff, 0xff, 1, 0, 1, 0, 0x4f, 0x7a, 0xfe, 0]);
        // PS5 OS's first 32 MiB and its end are not written.
        assert!(zeros(&f, 0, PS5_MBR_LBA * 512).unwrap() && zeros(&f, (last + 1) * 512, PS5_TAIL * 512).unwrap());

        // The root's attributes and GUID stay when the ESP is added.
        let marked = Entry { attrs: 1 << 63 | 1 << 2, ..alone };
        write_table(&f, place, std::slice::from_ref(&marked), &g(0)).unwrap();
        add_esp(&f, place, g(2)).unwrap();
        let now = gpt::read_at(&f, gpt::PS5_HEADER_LBA, 512).unwrap();
        assert_eq!(now, [Entry { last_lba: end, ..marked }, parts[1].clone()]);

        // A table that fails its checks is not written again.
        f.write_all_at(b"X", (PS5_MBR_LBA + 2) * 512 + 56).unwrap();
        let broken = (crcs(), read(PS5_MBR_LBA, 1));
        assert!(add_esp(&f, place, g(3)).unwrap_err().contains("checks"));
        assert!((crcs(), read(PS5_MBR_LBA, 1)) == broken);
        let _ = fs::remove_file(&img);
    }

    /// The disk's tables say whether Linux is on it; one that fails its checks, or a disk that is not read, does
    /// not say there is none.
    #[test]
    fn a_linux_root_is_looked_for_on_the_disk() {
        let img = std::env::temp_dir().join(format!("ps5-m2-root-{}.img", std::process::id()));
        let f = File::options().read(true).write(true).create(true).truncate(true).open(&img).unwrap();
        f.set_len(8 << 30).unwrap();
        let sectors = (8 << 30) / 512;
        let place = Place::whole(sectors);
        let last = place.last;
        let (start, end, _) = layout(place);
        let g = |n: u8| format!("01234567-89ab-4def-8123-4567890000{n:02x}");
        let named = |name: &str| [entry(1, gpt::ROOT_X86_64, g(1), start, end, name)];
        assert_eq!(root_in(&f, sectors, Place::of(&f)), Ok(false), "no table");
        write_table(&f, place, &[], &g(0)).unwrap();
        assert_eq!(root_in(&f, sectors, Place::of(&f)), Ok(false), "an empty table");
        write_table(&f, place, &named("other"), &g(0)).unwrap();
        let refused = root_in(&f, sectors, Place::of(&f)).unwrap_err();
        assert!(refused.contains("not the ones ps5-install init makes") && refused.ends_with("sudo ps5-install init"));
        write_table(&f, place, &named(M2_ROOT), &g(0)).unwrap();
        assert_eq!(root_in(&f, sectors, Place::of(&f)), Ok(true));
        let unread = File::options().write(true).open(&img).unwrap();
        assert!(root_in(&unread, sectors, place).unwrap_err().starts_with("read: "));
        // The primary gone: the backup says it still.
        f.write_all_at(&[0; 512], (PS5_MBR_LBA + 1) * 512).unwrap();
        assert_eq!(root_in(&f, sectors, Place::of(&f)), Ok(true));
        // The backup's entries changed under its CRC32: no table says there is a root, and none that there is not.
        f.write_all_at(b"X", (last - 8) * 512 + 56).unwrap();
        assert!(root_in(&f, sectors, Place::of(&f)).unwrap_err().contains("does not pass its checks"));

        // An ordinary disk's table, a distribution's installer's or init's on one.
        f.set_len(0).unwrap();
        f.set_len(8 << 30).unwrap();
        let place = Place::plain(sectors);
        write_table(&f, place, &named("root"), &g(0)).unwrap();
        assert_eq!(Place::of(&f), place);
        assert!(root_in(&f, sectors, place).unwrap_err().contains("not the ones ps5-install init makes"));
        write_table(&f, place, &parts(place, true).unwrap(), &g(0)).unwrap();
        assert_eq!(root_in(&f, sectors, place), Ok(true));
        let _ = fs::remove_file(&img);
    }
}
