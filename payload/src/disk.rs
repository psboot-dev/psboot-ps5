//! USB drives: their roots, the boot files on their FAT, and the installer for them. Of the nodes, only daNpM are
//! written; whole USB disks (daN) are only read, for their GPT and size. Never the SSD or the flash: a USB drive
//! without a root is the installer's to partition.
use crate::config::{USB_DIRS, USB_DISKS, USB_PARTITIONS, USB_STORES};
use crate::{log, sys};
use ps5_platform::cmdline;
use ps5_platform::probe::{PROBE, fs_in, probe};
use ps5_platform::root::{Disks, PENDING, USB_ROOT};
use psboot_images::settings::{Backend, EXT4, Filesystem, USB_DATA_GIB, usb_data_gib};
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

pub struct Root {
    pub dev: PathBuf,
    pub size: u64,
    /// ext4, btrfs, xfs, "pending" (Linux installs it at the next start) or "none".
    pub fs: &'static str,
    /// Its GPT partition GUID, if it has one.
    uuid: Option<String>,
}

#[cfg(target_vendor = "sie")]
fn media_size(f: &File) -> Option<u64> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn ioctl(fd: i32, req: u64, ...) -> i32;
    }
    /// FreeBSD <sys/disk.h>: _IOR('d', 129, off_t).
    const DIOCGMEDIASIZE: u64 = 0x4008_6481;
    let mut size: i64 = 0;
    (unsafe { ioctl(f.as_raw_fd(), DIOCGMEDIASIZE, &mut size as *mut i64) } == 0).then_some(size as u64)
}

#[cfg(not(target_vendor = "sie"))]
fn media_size(f: &File) -> Option<u64> {
    f.metadata().ok().map(|m| m.len())
}

/// USB drives as PS5 OS has them: /dev/daN, their partitions /dev/daNpM.
struct Usb;

impl Disks for Usb {
    fn disks(&self) -> Vec<(PathBuf, u64)> {
        (0..USB_DISKS).map(|d| sys(&format!("/dev/da{d}"))).filter(|d| d.exists()).map(|d| (d, 512)).collect()
    }

    fn partition(&self, disk: &Path, n: u32) -> Option<PathBuf> {
        Some(PathBuf::from(format!("{}p{n}", disk.display()))).filter(|p| p.exists())
    }

    fn devices(&self) -> Vec<PathBuf> {
        (0..USB_DISKS)
            .flat_map(|d| (1..=USB_PARTITIONS).map(move |p| sys(&format!("/dev/da{d}p{p}"))))
            .filter(|d| d.exists())
            .collect()
    }
}

/// A USB disk's or partition's node, with its size and time.
pub type Node = (PathBuf, u64, Option<std::time::SystemTime>);

/// The USB drives' nodes as they are now: other ones once a drive is plugged in or pulled out.
pub fn nodes() -> Vec<Node> {
    let all = Usb.disks().into_iter().map(|d| d.0).chain(Usb.devices());
    all.filter_map(|d| d.metadata().ok().map(|m| (d, m.len(), m.modified().ok()))).collect()
}

/// What is on a root: its file system, "pending" or "none".
fn what(dev: &Path) -> Option<&'static str> {
    let mut b = vec![0u8; PROBE];
    File::open(dev).ok()?.read_exact_at(&mut b, 0).ok()?;
    if b.starts_with(PENDING) {
        return Some("pending");
    }
    Some(fs_in(&b).filter(|f| Filesystem::named(f.kind).is_ok()).map_or("none", |f| f.kind))
}

/// A file system labelled ps5root, or a root reinstall() or the installer emptied.
fn labelled(dev: &Path) -> bool {
    what(dev).is_some_and(|w| w == "pending" || w != "none" && probe(dev).is_some_and(|f| f.label == USB_ROOT))
}

/// A file system labelled ps5root or a root left for the installer; else the partition named ps5root the installer
/// made, whatever is on it.
pub fn find_root() -> Result<Root, String> {
    let mut found: Vec<PathBuf> = Usb.devices().into_iter().filter(|d| labelled(d)).collect();
    if found.is_empty() {
        found = Usb.partitions().into_iter().filter(|p| p.entry.name == USB_ROOT).map(|p| p.dev).collect();
    }
    let dev = match &found[..] {
        [] => return Err("no USB drive with a ps5root partition".into()),
        [one] => one.clone(),
        _ => return Err("more than one ps5root partition; unplug all USB drives but one".into()),
    };
    let f = File::open(&dev).map_err(|e| format!("{}: {e}", dev.display()))?;
    let size = media_size(&f).ok_or_else(|| format!("{}: no media size", dev.display()))?;
    Ok(Root { fs: what(&dev).unwrap_or("none"), uuid: part_uuid(&dev), dev, size })
}

fn part_uuid(dev: &Path) -> Option<String> {
    Usb.partitions().into_iter().find(|p| p.dev == dev).map(|p| p.entry.uuid)
}

/// The root opened for writing, if its node still has the partition find_root() found: after a long download
/// it may be another drive's.
fn open_rw(root: &Root) -> Result<File, String> {
    let dev = root.dev.display();
    let f = OpenOptions::new().read(true).write(true).open(&root.dev).map_err(|e| format!("{dev}: {e}"))?;
    if media_size(&f) != Some(root.size) || part_uuid(&root.dev) != root.uuid {
        return Err(format!("{dev} is no longer the ps5root partition it was at the start; was a USB drive swapped?"));
    }
    Ok(f)
}

/// The folder on a USB drive the loader boots from: the first with a kernel, in its order.
pub fn fat_dir() -> Option<PathBuf> {
    USB_DIRS.iter().map(|d| sys(d)).find(|d| crate::data_dir_boot::has_boot_files(d))
}

/// fat_dir() for a write: refused when more than one USB drive has boot files, as nothing tells which one has the
/// root.
pub fn fat_dir_to_write() -> Result<Option<PathBuf>, String> {
    let found: Vec<&str> = USB_DIRS.iter().copied().filter(|d| crate::data_dir_boot::has_boot_files(&sys(d))).collect();
    let drives = USB_STORES.iter().filter(|top| found.iter().any(|d| Path::new(d).starts_with(top))).count();
    if drives > 1 {
        return Err("more than one USB drive with boot files; unplug all USB drives but one".into());
    }
    Ok(found.first().map(|d| sys(d)))
}

/// The image reinstall() last wrote, on the FAT: after a failed run the root no longer says.
const LAST: &str = "ps5-reinstall.last";

pub fn usb_image(root: &Root) -> Result<String, String> {
    let esp = fat_dir();
    let ext4 =
        File::open(&root.dev).map_err(|e| e.to_string()).and_then(|f| crate::installed::image(f, esp.as_deref()));
    ext4.or_else(|e| {
        fat_dir()
            .and_then(|d| std::fs::read_to_string(d.join(LAST)).ok())
            .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string))
            .ok_or(e)
    })
}

/// `image` as `fs` on `backend` by the installer at the next start: on the USB drive's root; or, with `drive`, on
/// that USB drive, which has none and which the installer erases, Linux started now to do it.
pub fn reinstall(image: &str, fs: &str, backend: &str, drive: &str) -> Result<(), String> {
    let fs = if fs.is_empty() { &EXT4 } else { Filesystem::named(fs)? };
    let backend = if backend.is_empty() { Backend::default() } else { backend.parse()? };
    if !drive.is_empty() {
        return erase(Path::new(drive), image, fs.name, backend.name());
    }
    let root = find_root()?;
    let fat = fat_dir_to_write()?;
    let dev = root.dev.display().to_string();
    let image = match image {
        "" => usb_image(&root).map_err(|e| format!("cannot tell which image {dev} has ({e}); name one"))?,
        i => i.to_string(),
    };
    log(&format!("looking up {image}"));
    crate::registry::find_layer(&image)?;
    if let Some(d) = &fat {
        let saved = std::fs::write(d.join(LAST), format!("# psboot: the image it installs here\n{image}\n"));
        if let Err(e) = saved {
            log(&format!("cannot save {LAST}: {e}"));
        }
    }
    in_linux(&root, fat, &image, fs.name, backend.name())
}

/// A USB drive as the page lists it.
pub struct Drive {
    pub dev: PathBuf,
    /// In bytes: what the installer finds the drive by.
    pub size: u64,
    /// It has a ps5root partition, or a file system labelled ps5root: Linux, which a reinstall keeps the drive of.
    pub linux: bool,
}

/// The USB drives PS5 OS has, whole.
pub fn drives() -> Vec<Drive> {
    let (parts, devices) = (Usb.partitions(), Usb.devices());
    Usb.disks()
        .into_iter()
        .filter_map(|(dev, _)| {
            let size = File::open(&dev).ok().and_then(|f| media_size(&f))?;
            let on = format!("{}p", dev.display());
            let named = parts.iter().any(|p| p.dev.to_string_lossy().starts_with(&on) && p.entry.name == USB_ROOT);
            let linux = named || devices.iter().any(|d| d.to_string_lossy().starts_with(&on) && labelled(d));
            Some(Drive { dev, size, linux })
        })
        .collect()
}

/// Linux started with the installer for `drive`, which has no root: it finds the drive by its size, erases and
/// partitions it, and installs `image`. PS5 OS cannot write a FAT the loader reads.
fn erase(drive: &Path, image: &str, fs: &str, backend: &str) -> Result<(), String> {
    let all = drives();
    let dev = drive.display();
    let d = all.iter().find(|d| d.dev == drive).ok_or_else(|| format!("{dev} is not a USB drive here"))?;
    if d.linux {
        return Err(format!("{dev} has Linux (a ps5root partition): reinstall it without picking the drive"));
    }
    let same = all.iter().filter(|o| o.size == d.size).count();
    if same > 1 {
        return Err(format!(
            "{same} USB drives of {} bytes, which the installer cannot tell apart: unplug all but the one to erase",
            d.size
        ));
    }
    if image.is_empty() {
        return Err("no image named for the USB drive".into());
    }
    let (data, and) = match usb_data_gib(&crate::settings::conf())? {
        0 => (String::new(), String::new()),
        n => (format!("{USB_DATA_GIB}={n}\n"), format!(" beside a data partition of {n} GiB")),
    };
    log(&format!("looking up {image}"));
    crate::registry::find_layer(image)?;
    let mut files = crate::data_dir_boot::boot_files("")?;
    let settings = crate::settings::installer(
        &format!("image={image}\nfilesystem={fs}\nbackend={backend}\n{data}"),
        crate::settings::InstallTarget::Usb(Some(d.size)),
    );
    let installer = crate::data_dir_boot::installer(&files, settings.as_bytes())?;
    let shim = files.remove(crate::config::ART_SHIM).unwrap_or_default();
    drop(files);
    let net = crate::settings::first_wifi().map_or(String::new(), |s| format!(" or in reach of the Wi-Fi {s}"));
    log(&format!(
        "Linux starts the installer: with the ethernet cable in{net}, it ERASES {dev} ({} MiB), installs {image} on \
         it as {fs} on {backend}{and}, then boots it.",
        d.size >> 20
    ));
    crate::toast(&format!("Starting Linux to erase the USB drive and install {image}."));
    crate::loader::start_installer(shim, &installer)
}

/// PS5 OS cannot make these: the installer in stage-1 does, at the next start, from the FAT in `fat`.
fn in_linux(root: &Root, fat: Option<PathBuf>, image: &str, fs: &str, backend: &str) -> Result<(), String> {
    let dir = fat.ok_or("the USB drive's FAT partition is not mounted")?;
    let files = crate::data_dir_boot::boot_files("")?;
    let cmdline = std::fs::read_to_string(dir.join(ps5_platform::CMDLINE_TXT)).unwrap_or_default();
    if let Some(r) = cmdline::get(&cmdline, cmdline::ROOT).filter(|r| *r != format!("LABEL={USB_ROOT}")) {
        log(&format!(
            "cmdline.txt has {}={r}: after the install, Linux starts from there, not from the USB drive",
            cmdline::ROOT
        ));
    }
    let settings = crate::settings::installer(
        &format!("image={image}\nfilesystem={fs}\nbackend={backend}\n"),
        crate::settings::InstallTarget::Usb(None),
    );
    let installer = crate::data_dir_boot::installer(&files, settings.as_bytes())?;
    arm(&dir, root, &files[crate::config::ART_SHIM], &installer)?;
    let net = crate::settings::first_wifi().map_or(String::new(), |s| format!(" or in reach of the Wi-Fi {s}"));
    log(&format!(
        "Start Linux with the ethernet cable in{net}: it installs {image} on the USB drive as {fs} on {backend}, then boots it."
    ));
    crate::toast(&format!("Start Linux to install {image} on the USB drive as {fs} on {backend}."));
    Ok(())
}

/// The installer on the FAT in `dir` and the root left for it, or neither: the root is opened before anything is
/// written, and the FAT's boot files are put back as they were when the root cannot be written.
fn arm(dir: &Path, root: &Root, shim: &[u8], installer: &[u8]) -> Result<(), String> {
    let f = open_rw(root)?;
    let names = [ps5_platform::UKI, ps5_platform::SHIM];
    let before = names.map(|n| std::fs::read(dir.join(n)).ok());
    let mut head = PENDING.to_vec();
    head.resize(1 << 20, 0);
    let mark =
        || f.write_all_at(&head, 0).and_then(|()| f.sync_all()).map_err(|e| format!("{}: {e}", root.dev.display()));
    let armed = ps5_platform::write_boot_files(dir, shim, installer).map_err(|e| format!("{}: {e}", dir.display()));
    let Err(e) = armed.and_then(|_| mark()) else { return Ok(()) };
    let back = names.iter().zip(&before).try_for_each(|(n, b)| match b {
        Some(b) => ps5_platform::replace(&dir.join(n), b),
        None => match std::fs::remove_file(dir.join(n)) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    });
    Err(match back {
        Ok(()) => e,
        Err(b) => format!("{e}; the installer stays in {} ({b}): the next start of Linux runs it", dir.display()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_swapped() {
        let dev = std::env::temp_dir().join(format!("psboot-root-{}", std::process::id()));
        File::create(&dev).unwrap().set_len(1 << 20).unwrap();
        let root = Root { dev: dev.clone(), size: 1 << 20, fs: "none", uuid: None };
        assert!(open_rw(&root).is_ok());
        assert!(open_rw(&Root { uuid: Some("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".into()), ..root }).is_err());
        File::options().write(true).open(&dev).unwrap().set_len(2 << 20).unwrap();
        let root = Root { dev: dev.clone(), size: 1 << 20, fs: "none", uuid: None };
        assert!(open_rw(&root).is_err(), "another size");
        std::fs::remove_file(dev).unwrap();
    }

    /// The installer goes on the FAT only with the root left for it.
    #[test]
    fn armed_or_not_at_all() {
        use ps5_platform::{SHIM, UKI};
        let tmp = std::env::temp_dir().join(format!("psboot-arm-{}", std::process::id()));
        let fat = tmp.join("fat");
        std::fs::create_dir_all(fat.join("EFI/BOOT")).unwrap();
        std::fs::write(fat.join(UKI), b"old uki").unwrap();
        let read = |n: &str| std::fs::read(fat.join(n)).ok();
        let dev = tmp.join("root");
        std::fs::write(&dev, vec![7; 2 << 20]).unwrap();

        let swapped = Root { dev: dev.clone(), size: 1 << 20, fs: "ext4", uuid: None };
        assert!(arm(&fat, &swapped, b"shim", b"installer").unwrap_err().contains("swapped"));
        assert_eq!((read(UKI), read(SHIM)), (Some(b"old uki".to_vec()), None), "nothing written");

        // A root that takes no write.
        let full = Root { dev: "/dev/full".into(), size: 0, fs: "ext4", uuid: None };
        assert!(arm(&fat, &full, b"shim", b"installer").is_err());
        assert_eq!((read(UKI), read(SHIM)), (Some(b"old uki".to_vec()), None), "put back as it was");

        let root = Root { dev: dev.clone(), size: 2 << 20, fs: "ext4", uuid: None };
        arm(&fat, &root, b"shim", b"installer").unwrap();
        assert_eq!((read(UKI), read(SHIM)), (Some(b"installer".to_vec()), Some(b"shim".to_vec())));
        let now = std::fs::read(&dev).unwrap();
        assert!(now.starts_with(PENDING) && now[PENDING.len()..1 << 20].iter().all(|&b| b == 0));
        assert!(now[1 << 20..].iter().all(|&b| b == 7));
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
