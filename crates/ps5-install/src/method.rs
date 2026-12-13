//! `ps5-install method ARGS`: the image list's method at the terminal, for the list's own commands (converting a
//! root in place, for one). `--target m2|usb` in ARGS names a drive, which the method gets as devices; the PS5's
//! steps it asks for while it runs are [`platform`]'s.
use crate::config::config;
use crate::m2::{self, disk_path, layout, open_disk, part};
use crate::root::image_psboot;
use crate::runtime::{METHOD, TREE, bind_source, inside_code, with_runtime};
use crate::store::{self, Found};
use crate::{Res, log, shipped_boot_files, with_mounted};
use ps5_platform::dev_name;
use ps5_platform::gpt;
use ps5_platform::root::{M2_ESP, M2_ROOT, USB_FAT, USB_ROOT};
use std::fs::{self, File};
use std::path::Path;

/// What `--target` stands for: the method's arguments, and the USB drive's FAT, whose psboot goes back after the
/// method.
#[derive(Debug, PartialEq)]
struct Drive {
    args: Vec<String>,
    fat: Option<String>,
    /// What the method may write: no image store is looked for there.
    parts: Vec<String>,
}

/// convert's options that take a value.
const CONVERT_OPTS: [&str; 7] =
    ["--root", "--esp", "--label", "--shrink-for-esp", "--filesystem", "--backend", "--source"];

/// The IMAGE `convert` installs beside the old install (to another `--backend`), when the command names one and no
/// `--source`.
fn convert_image(args: &[String]) -> Option<String> {
    if args.first().is_none_or(|a| a != "convert") {
        return None;
    }
    let (mut words, mut backend, mut source) = (vec![], false, false);
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let name = a.split_once('=').map_or(a.as_str(), |(n, _)| n);
        if a == "--" {
            break;
        } else if CONVERT_OPTS.contains(&name) {
            if !a.contains('=') {
                it.next();
            }
            backend |= name == "--backend";
            source |= name == "--source";
        } else if !a.starts_with('-') {
            words.push(a.clone());
        }
    }
    (backend && !source && words.len() == 1).then(|| words.remove(0))
}

pub fn run(args: &[&str]) -> Res {
    let (mut args, target) = take_target(args)?;
    let d = target.as_deref().map(drive).transpose()?;
    let again = match &target {
        Some(t) => format!("sudo ps5-install method {} --target {t}", args[0]),
        None => format!("sudo ps5-install method {}", args[0]),
    };
    if let Some(d) = &d {
        args.splice(1..1, d.args.iter().cloned());
    }
    let (mut found, mut runtime) = (Found::default(), config().runtime.clone());
    if let Some(image) = convert_image(&args) {
        found = store::find(&image, runtime.as_deref(), d.as_ref().map_or(&[][..], |d| &d.parts))?;
        runtime = found.runtime.clone();
    }
    let mut code = 0;
    with_runtime(runtime.as_deref(), found.runtime_layout.as_ref(), |root| {
        if let Some(l) = &found.image {
            args.splice(1..1, ["--source".to_string(), bind_source(root, l)?]);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        code = inside_code(root, METHOD, &args, true, &[("METHOD_COMMAND", &again)])?;
        let tree = root.join(TREE.trim_start_matches('/'));
        if let (0, Some(fat), Ok(tree)) = (code, d.as_ref().and_then(|d| d.fat.as_deref()), fs::read_to_string(&tree)) {
            // bootctl put systemd-boot on the FAT, which is the loader's: psboot goes back, from the new install.
            let efi = image_psboot(&root.join(tree.trim().trim_start_matches('/')))?;
            log("FAT partition: the new install's psboot");
            with_mounted(fat, |m| shipped_boot_files(m, &efi))?;
        }
        Ok(())
    })?;
    match code {
        0 => Ok(()),
        c => Err(format!("{METHOD} {} failed (exit status: {c})", args.join(" "))),
    }
}

/// args without `--target T` (before `--`), and T.
fn take_target(args: &[&str]) -> Res<(Vec<String>, Option<String>)> {
    let (mut rest, mut target) = (vec![], None);
    let mut it = args.iter();
    while let Some(&a) = it.next() {
        match a.split_once('=') {
            _ if a == "--" => {
                rest.push(a.to_string());
                rest.extend(it.map(|a| a.to_string()));
                break;
            }
            _ if a == "--target" => target = Some(it.next().ok_or("--target needs a value")?.to_string()),
            Some(("--target", t)) => target = Some(t.to_string()),
            _ => rest.push(a.to_string()),
        }
    }
    if rest.is_empty() {
        return Err("no command for the method".into());
    }
    Ok((rest, target))
}

fn drive(target: &str) -> Res<Drive> {
    match target {
        "m2" => m2_drive(),
        "usb" => {
            let (root, fat) = (usb_part(USB_ROOT)?, usb_part(USB_FAT)?);
            let args = ["--root", &root, "--esp", &fat, "--label", USB_ROOT].map(String::from).to_vec();
            Ok(Drive { args, parts: vec![root, fat.clone()], fat: Some(fat) })
        }
        _ => Err(format!("target {target}: m2 or usb")),
    }
}

/// The M.2 SSD's root and ESP as `ps5-install init` makes them, which the method may format; without the ESP
/// (an older init), how far the root shrinks for the one [`platform`]'s `esp` adds.
fn m2_drive() -> Res<Drive> {
    let disk = disk_path()?;
    let (d, last_lba) = open_disk(false)?;
    drop(d);
    // Checked as the kernel checks it, before anything is changed: add_esp writes only such a table again. Not
    // on a disk with an ordinary GPT, which is the one the kernel reads there.
    let table = gpt::ps5_table(Path::new(&disk), 512)
        .and_then(|_| gpt::read_layout(&File::open(&disk).ok()?, gpt::PS5_HEADER_LBA, 512));
    let (_, table) = table.ok_or_else(|| format!("{disk} has no PS5 M.2 GPT that passes its checks"))?;
    let p1 = table.iter().find(|e| e.n == 1 && e.name == M2_ROOT).ok_or_else(|| format!("{disk} has no {M2_ROOT}"))?;
    let has_esp = table.iter().any(|e| e.n == 2 && e.kind == gpt::ESP && e.name == M2_ESP);
    let (start, end, esp_end) = layout(last_lba);
    if p1.first_lba != start || (!has_esp && p1.last_lba < end) || table.iter().any(|e| e.n > 2) {
        return Err(format!("{disk}'s partitions are not as ps5-install init makes them"));
    }
    let mut args =
        ["--root", &part(1)?, "--esp", &part(2)?, "--label", M2_ROOT, "--format-esp"].map(String::from).to_vec();
    if has_esp {
        kernel_parts(&[(1, start, end), (2, end + 1, esp_end)])?;
    } else {
        args.extend(["--shrink-for-esp".into(), (end - start + 1).to_string()]);
    }
    Ok(Drive { args, fat: None, parts: vec![disk] })
}

/// The partition named name on a disk other than the M.2 SSD, as the kernel lists it.
fn usb_part(name: &str) -> Res<String> {
    let mut found = vec![];
    for e in fs::read_dir("/sys/class/block").into_iter().flatten().flatten() {
        let uevent = fs::read_to_string(e.path().join("uevent")).unwrap_or_default();
        let dev = e.file_name().to_string_lossy().into_owned();
        if !dev.starts_with("nvme") && uevent.lines().any(|l| l == format!("PARTNAME={name}")) {
            found.push(format!("/dev/{dev}"));
        }
    }
    match &found[..] {
        [one] => Ok(one.clone()),
        [] => Err(format!("no USB drive with a partition named {name}")),
        _ => Err(format!("more than one partition named {name}; unplug all USB drives but one")),
    }
}

/// The steps the method asks for, run as the runtime's [`crate::runtime::PLATFORM`] (METHOD_PLATFORM) inside it:
/// `devices DEV`, udev's database for DEV's disk, which lsblk and bootc read and udev cannot write for the M.2
/// SSD's GPT; `esp`, the M.2 SSD's ESP after its root, which the method has shrunk to make room.
pub fn platform(step: &[String]) -> Res {
    match step.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["devices", dev] => match dev_name(dev) {
            Some(name) => {
                ps5_platform::udev::write_db(Path::new("/"), &name).map(drop).map_err(|e| format!("udev database: {e}"))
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
    crate::blkpg::kernel_parts(&disk_path()?, 512, parts).map_err(|e| format!("{e}; boot again and run convert again"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        let t = |v: &[&str]| take_target(v);
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(t(&["convert", "--target", "m2", "-y"]), Ok((s(&["convert", "-y"]), Some("m2".into()))));
        assert_eq!(t(&["convert", "--target=usb", "img"]), Ok((s(&["convert", "img"]), Some("usb".into()))));
        assert_eq!(t(&["x", "--", "--target", "m2"]), Ok((s(&["x", "--", "--target", "m2"]), None)));
        assert_eq!(t(&["convert", "--target"]).err().as_deref(), Some("--target needs a value"));
        assert_eq!(drive("ssd").err().as_deref(), Some("target ssd: m2 or usb"));
        let image = |v: &[&str]| convert_image(&s(v));
        let i = Some("ghcr.io/o/x:1".to_string());
        assert_eq!(image(&["convert", "--root", "r", "--backend", "composefs", "-y", "ghcr.io/o/x:1"]), i);
        assert_eq!(image(&["convert", "--backend=composefs", "--label", "l", "ghcr.io/o/x:1"]), i);
        assert_eq!(image(&["convert", "--root", "r", "--filesystem", "btrfs", "ghcr.io/o/x:1"]), None);
        assert_eq!(image(&["convert", "--backend", "composefs", "--source", "oci:/s", "ghcr.io/o/x:1"]), None);
        assert_eq!(image(&["convert", "--backend", "composefs"]), None);
        assert_eq!(image(&["install", "--backend", "composefs", "x"]), None);
    }
}
