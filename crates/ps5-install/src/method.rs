//! The PS5's part of `ps5-install method ARGS` (psboot_install::method): `--target m2|usb` names a drive, which the
//! method gets as devices; the PS5's steps it asks for while it runs are [`step`]'s.
use crate::m2::{self, disk_path, layout, open_disk, part};
use crate::{keep_cmdline, shipped_boot_files};
use ps5_platform::gpt::{self, Entry};
use ps5_platform::probe::probe;
use ps5_platform::root::{M2_ESP, M2_ROOT, USB_FAT, USB_ROOT, is_m2};
use ps5_platform::{boot_files, write_boot_files};
use psboot_install::Drive;
use psboot_install::image_psboot;
use psboot_install::write_udev_db as write_db;
use psboot_install::{Res, dev_name, log, with_mounted};
use std::fs::{self, File};
use std::path::Path;

/// What `--target` stands for: the method's arguments; for the USB drive, its FAT, whose psboot goes back after
/// the method.
pub fn drive(target: &str) -> Res<Drive> {
    match target {
        "m2" => m2_drive(),
        "usb" => {
            let (root, fat) = (usb_part(USB_ROOT)?, usb_part(USB_FAT)?);
            let args = ["--root", &root, "--esp", &fat, "--label", USB_ROOT].map(String::from).to_vec();
            let parts = vec![root, fat.clone()];
            // The method formats the FAT, which is the loader's, and bootctl puts systemd-boot on it: psboot goes back,
            // the new install's, else (an image that boots the platform kernel) the one there before, with the default
            // cmdline.txt.
            let mut before: Option<(Vec<u8>, Vec<u8>)> = None;
            let _ = with_mounted(&fat, |m| {
                if let Some((s, u)) = boot_files(m) {
                    before = fs::read(s).and_then(|s| Ok((s, fs::read(u)?))).ok();
                }
                Ok(())
            });
            let then = move |tree: &Path| match (image_psboot(tree), &before) {
                (Ok(efi), _) => {
                    log("FAT partition: the new install's psboot");
                    with_mounted(&fat, |m| shipped_boot_files(m, &efi).and_then(|()| keep_cmdline(m)))
                }
                (Err(e), Some((shim, uki))) => {
                    log(&format!("FAT partition: its psboot from before the install ({e})"));
                    with_mounted(&fat, |m| {
                        write_boot_files(m, shim, uki).map_err(|e| format!("{}: {e}", m.display()))?;
                        keep_cmdline(m)
                    })
                }
                (Err(e), None) => Err(e),
            };
            Ok(Drive { args, parts, then: Some(Box::new(then)) })
        }
        _ => Err(format!("target {target}: m2 or usb")),
    }
}

/// The M.2 SSD's root and ESP as `ps5-install init` makes them, which the method may format; without the ESP
/// (an older init), how far the root shrinks for the one [`step`]'s `esp` adds. A new install's psboot goes onto
/// the ESP, with the root's label in its cmdline.txt.
fn m2_drive() -> Res<Drive> {
    let disk = disk_path()?;
    let (d, last_lba) = open_disk(false)?;
    drop(d);
    // Checked as the kernel checks it, before anything is changed: add_esp writes only such a table again. Not
    // on a disk with an ordinary GPT, which is the one the kernel reads there.
    let table = gpt::ps5_table(Path::new(&disk), 512)
        .and_then(|_| gpt::read_layout(&File::open(&disk).ok()?, gpt::PS5_HEADER_LBA, 512));
    let (_, table) = table.ok_or_else(|| format!("{disk} has no PS5 M.2 GPT that passes its checks"))?;
    let root =
        table.iter().find(|e| e.n == 1 && e.name == M2_ROOT).ok_or_else(|| format!("{disk} has no {M2_ROOT}"))?;
    let parts = init_parts(&table, root, last_lba)
        .ok_or_else(|| format!("{disk}'s partitions are not as ps5-install init makes them"))?;
    let mut args =
        ["--root", &part(1)?, "--esp", &part(2)?, "--label", M2_ROOT, "--format-esp"].map(String::from).to_vec();
    if parts.len() == 2 {
        kernel_parts(&parts)?;
    } else {
        let (start, end, _) = layout(last_lba);
        args.extend(["--shrink-for-esp".into(), (end - start + 1).to_string()]);
    }
    let then = |tree: &Path| {
        let (esp, root) = (part(2)?, part(1)?);
        let label = probe(Path::new(&root)).map(|f| f.label).filter(|l| !l.is_empty());
        m2::esp_files(&esp, tree, label.as_deref())
    };
    Ok(Drive { args, parts: vec![disk], then: Some(Box::new(then)) })
}

/// (n, first LBA, last LBA) of `root`, partition 1, and of the ESP when there is one, as `table` has them. A person may
/// have made the root smaller. None when there is another partition, or no ESP and no room for one within the root.
fn init_parts(table: &[Entry], root: &Entry, last_lba: u64) -> Option<Vec<(u32, u64, u64)>> {
    let (start, end, _) = layout(last_lba);
    let esp = table.iter().find(|e| e.n == 2 && e.kind == gpt::ESP && e.name == M2_ESP);
    let parts: Vec<_> = [Some(root), esp].into_iter().flatten().map(|e| (e.n, e.first_lba, e.last_lba)).collect();
    let as_made = root.first_lba == start && (esp.is_some() || root.last_lba >= end) && parts.len() == table.len();
    as_made.then_some(parts)
}

/// The partition named name on a disk other than the M.2 SSD, as the kernel lists it.
fn usb_part(name: &str) -> Res<String> {
    let mut found = vec![];
    for e in fs::read_dir("/sys/class/block").into_iter().flatten().flatten() {
        let uevent = fs::read_to_string(e.path().join("uevent")).unwrap_or_default();
        let dev = e.file_name().to_string_lossy().into_owned();
        if !is_m2(&dev) && uevent.lines().any(|l| l == format!("PARTNAME={name}")) {
            found.push(format!("/dev/{dev}"));
        }
    }
    match &found[..] {
        [one] => Ok(one.clone()),
        [] => Err(format!("no USB drive with a partition named {name}")),
        _ => Err(format!("more than one partition named {name}; unplug all USB drives but one")),
    }
}

/// The steps the method asks for, run as the runtime's METHOD_PLATFORM (psboot_install::METHOD_PLATFORM) inside
/// it: `devices DEV`, udev's database for DEV's disk, which lsblk and bootc read and udev cannot write for the M.2
/// SSD's GPT; `esp`, the M.2 SSD's ESP after its root, which the method has shrunk to make room.
pub fn step(step: &[String]) -> Res {
    match step.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["devices", dev] => match dev_name(dev) {
            Some(name) => {
                write_db(Path::new("/"), &name, gpt::ps5_table).map(drop).map_err(|e| format!("udev database: {e}"))
            }
            None => Ok(()),
        },
        ["esp"] => {
            let (dev, last_lba) = open_disk(true)?;
            let (start, end, esp_end) = layout(last_lba);
            log(&format!("adding {}, the ESP", part(2)?));
            m2::add_esp(&dev.f, last_lba, m2::guid()?)
                .map_err(|e| format!("{}: {e}", disk_path().unwrap_or_default()))?;
            drop(dev);
            kernel_parts(&[(1, start, end), (2, end + 1, esp_end)])
        }
        _ => Err(format!("unknown step: {}", step.join(" "))),
    }
}

/// The M.2 SSD's partitions n, first..=last (LBA), as its table now says: the PS5 kernel re-reads the table when
/// the writer closes the SSD, others (a test's loop disk) cannot read it.
fn kernel_parts(parts: &[(u32, u64, u64)]) -> Res {
    psboot_install::kernel_parts(&disk_path()?, 512, parts)
        .map_err(|e| format!("{e}; boot again and run convert again"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        assert_eq!(drive("ssd").err().as_deref(), Some("target ssd: m2 or usb"));
    }

    #[test]
    fn the_partitions_as_the_table_has_them() {
        let last = (8 << 30) / 512 - 1 - gpt::PS5_TAIL;
        let (start, end, esp_end) = layout(last);
        let table = m2::parts(last, true).unwrap();
        let root = |last_lba| Entry { last_lba, ..table[0].clone() };
        let parts = |t: &[Entry]| init_parts(t, &t[0], last);
        let esp = (2, end + 1, esp_end);
        assert_eq!(parts(&table), Some(vec![(1, start, end), esp]));
        let smaller = [root(end - 2048), table[1].clone()];
        assert_eq!(parts(&smaller), Some(vec![(1, start, end - 2048), esp]));
        let third = Entry { n: 3, first_lba: end - 2047, last_lba: end, ..root(end) };
        assert_eq!(parts(&[&smaller[..], std::slice::from_ref(&third)].concat()), None);
        // Without the ESP: the root as an older init made it, one with no room for the ESP, and one before another
        // partition 2.
        assert_eq!(parts(&[root(esp_end)]), Some(vec![(1, start, esp_end)]));
        assert_eq!(parts(&[root(end - 2048)]), None);
        assert_eq!(parts(&[root(end), Entry { n: 2, first_lba: end + 1, last_lba: esp_end, ..third }]), None);
    }
}
