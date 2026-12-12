//! Only daNpM nodes are written; whole USB disks (daN) are only read, for
//! their GPT. Never the SSD or the flash.
use crate::config::{USB_DIRS, USB_DISKS, USB_PARTITIONS};
use crate::registry::{Blob, Image, partition, write_partition};
use crate::{log, sys};
use ps5_platform::backend::Backend;
use ps5_platform::filesystem::{EXT4, Filesystem, is_disk_image};
use ps5_platform::probe::{PROBE, fs_in, probe};
use ps5_platform::root::{Disks, PENDING, USB_ROOT};
use ps5_platform::{cmdline, entries};
use std::fs::{File, OpenOptions};
use std::io::Read;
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

/// What is on a root: its file system, "pending" or "none".
fn what(dev: &Path) -> Option<&'static str> {
    let mut b = vec![0u8; PROBE];
    File::open(dev).ok()?.read_exact_at(&mut b, 0).ok()?;
    if b.starts_with(PENDING) {
        return Some("pending");
    }
    Some(fs_in(&b).filter(|f| Filesystem::named(f.kind).is_ok()).map_or("none", |f| f.kind))
}

/// A file system labelled ps5root or one reinstall() emptied; else the
/// disk image's partition named ps5root, whatever is on it.
pub fn find_root() -> Result<Root, String> {
    let labelled = |dev: &Path| {
        what(dev).is_some_and(|w| w == "pending" || w != "none" && probe(dev).is_some_and(|f| f.label == USB_ROOT))
    };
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

/// Stage-1's list of every root's boot entries, as of the last start of Linux with the USB drive in.
pub fn boot_entries() -> Vec<entries::Entry> {
    let text = fat_dir().and_then(|d| std::fs::read_to_string(d.join(entries::FILE)).ok()).unwrap_or_default();
    entries::parse(&text)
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

/// `image` to the USB drive's root: the disk image now when it has `fs` on `backend`, else the installer at the
/// next start.
pub fn reinstall(image: &str, fs: &str, backend: &str) -> Result<(), String> {
    let root = find_root()?;
    let dev = root.dev.display().to_string();
    let image = match image {
        "" => usb_image(&root).map_err(|e| format!("cannot tell which image {dev} has ({e}); name one"))?,
        i => i.to_string(),
    };
    let fs = if fs.is_empty() { &EXT4 } else { Filesystem::named(fs)? };
    let backend = if backend.is_empty() { Backend::default() } else { backend.parse()? };
    let pinned = is_disk_image(fs, backend).then(|| crate::images::pinned_disk(&image)).flatten();
    log(&format!("looking up {image}{}", pinned.as_ref().map_or(String::new(), |p| format!(" as {p}"))));
    let disk = pinned.map_or_else(|| crate::registry::disk(&image), Ok)?;
    let blob: Blob = crate::registry::find_layer(&disk)?;
    if let Some(d) = fat_dir() {
        let saved = std::fs::write(d.join(LAST), format!("# psboot: the image it installs here\n{image}\n"));
        if let Err(e) = saved {
            log(&format!("cannot save {LAST}: {e}"));
        }
    }
    match is_disk_image(fs, backend) {
        true => write_image(&root, &image, &blob),
        false => in_linux(&root, &image, fs.name, backend.name()),
    }
}

/// The disk image's root, written over the USB drive's; its first MiB last, once the rest is in and checked.
fn write_image(root: &Root, image: &str, blob: &Blob) -> Result<(), String> {
    let dev = root.dev.display().to_string();
    let mut img = Image::new(blob);
    let mut gpt = vec![0; 1 << 20];
    img.read_exact(&mut gpt).map_err(|e| format!("download: {e}"))?;
    let (start, size) = partition(&gpt, USB_ROOT)?;
    if size > root.size {
        return Err(format!("the image's root ({} MiB) does not fit {dev} ({} MiB)", size >> 20, root.size >> 20));
    }
    let f = open_rw(root)?;
    crate::toast(&format!("Installing {image} to {dev}. Keep the PS5 on."));
    log(&format!("{}: {} MiB download, root {} MiB", blob.title, blob.size >> 20, size >> 20));
    let head = write_partition(&mut img, start, size, &f, &dev)?;
    f.write_all_at(&head, 0).map_err(|e| format!("{dev}: writing the first MiB: {e}"))?;
    let _ = f.sync_all();
    let mut check = vec![0; head.len()];
    f.read_exact_at(&mut check, 0).map_err(|e| format!("{dev}: {e}"))?;
    if check != head {
        return Err(format!("{dev}: the first MiB reads back differently"));
    }
    crate::toast(&format!("{image} is installed. Start Linux to boot it."));
    Ok(())
}

/// PS5 OS cannot make these: the installer in stage-1 does, at the next start.
fn in_linux(root: &Root, image: &str, fs: &str, backend: &str) -> Result<(), String> {
    let dir = fat_dir().ok_or("the USB drive's FAT partition is not mounted")?;
    let files = crate::data_dir_boot::boot_files("")?;
    crate::registry::find_layer(&crate::images::runtime()?)?;
    let cmdline = std::fs::read_to_string(dir.join(ps5_platform::CMDLINE_TXT)).unwrap_or_default();
    if let Some(r) = cmdline::get(&cmdline, cmdline::ROOT).filter(|r| *r != format!("LABEL={USB_ROOT}")) {
        log(&format!(
            "cmdline.txt has {}={r}: after the install, Linux starts from there, not from the USB drive",
            cmdline::ROOT
        ));
    }
    let backend = if backend.is_empty() { "ostree" } else { backend };
    let settings = crate::settings::installer(
        &format!("image={image}\nfilesystem={fs}\nbackend={backend}\n"),
        crate::settings::InstallTarget::Usb,
    );
    let installer = crate::data_dir_boot::installer(&files, settings.as_bytes());
    ps5_platform::write_boot_files(&dir, &files[crate::config::ART_SHIM], &installer)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let f = open_rw(root)?;
    let mut head = PENDING.to_vec();
    head.resize(1 << 20, 0);
    f.write_all_at(&head, 0).and_then(|_| f.sync_all()).map_err(|e| format!("{}: {e}", root.dev.display()))?;
    let net = crate::settings::first_wifi().map_or(String::new(), |s| format!(" or in reach of the Wi-Fi {s}"));
    log(&format!(
        "Start Linux with the ethernet cable in{net}: it installs {image} on the USB drive as {fs} on {backend}, then boots it."
    ));
    crate::toast(&format!("Start Linux to install {image} on the USB drive as {fs} on {backend}."));
    Ok(())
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
}
