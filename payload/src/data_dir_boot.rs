//! The boot files in data_dir= (/data/ps5-linux/), where our loader looks when no USB drive has them.
use crate::config::{ART_INSTALL, ART_SHIM, ART_UKI, CONF};
use crate::settings::{self, InstallTarget, conf, data_dir, data_dir_str, install_conf, with_label, with_root};
use crate::{disk, log, registry};
use ps5_platform::conf::INSTALL;
use ps5_platform::{BZIMAGE, CMDLINE_TXT, DEFAULT_CMDLINE, INSTALL_IMG, SHIM, UKI, write_boot_files};
use psboot_formats::{cpio, pe};
use psboot_images::settings::get;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::{Mutex, Once};

fn write(name: &str, parts: &[&[u8]]) -> Result<(), String> {
    write_in(&data_dir(), name, parts)
}

fn write_in(dir: &Path, name: &str, parts: &[&[u8]]) -> Result<(), String> {
    let dst = dir.join(name);
    ps5_platform::replace(&dst, &parts.concat()).map_err(|e| format!("{}: {e}", dst.display()))
}

/// The installer's settings as an archive.
fn settings_cpio(data: &[u8]) -> Result<Vec<u8>, String> {
    cpio::write([cpio::Entry::new(INSTALL, cpio::FILE | 0o600, data)]).map_err(|e| format!("{INSTALL}: {e}"))
}

/// The boot files `boot=` names: a tag or a reference; none, those the image list pins, else PSBOOT_BOOT_TAG's or
/// latest. Those named by a digest are checked against it as they are downloaded, before anything is written.
fn boot_ref(r: &str) -> Result<String, String> {
    Ok(match r.trim() {
        "" => pinned()?.unwrap_or_else(|| crate::psboot_ps5(None)),
        r if r.contains('/') => crate::images::normalize(r),
        tag => crate::psboot_ps5(Some(tag)),
    })
}

/// The boot files the image list pins, for a payload built without a tag of its own (a pull request's has one).
fn pinned() -> Result<Option<String>, String> {
    static SAID: Once = Once::new();
    if option_env!("PSBOOT_BOOT_TAG").is_some_and(|t| !t.is_empty()) {
        return Ok(None);
    }
    let r = match crate::images::has_catalog() {
        true => crate::images::boot_files().map_err(|e| format!("the boot files the image list pins: {e}"))?,
        false => None,
    };
    if r.is_none() {
        SAID.call_once(|| {
            log(&format!("the image list pins no boot files: {}, as it is now", crate::psboot_ps5(None)))
        });
    }
    Ok(r)
}

pub fn boot_files(r: &str) -> Result<HashMap<String, Vec<u8>>, String> {
    let r = boot_ref(r)?;
    log(&format!("getting the boot files of {r}"));
    let files: HashMap<_, _> = registry::files(&r, &[ART_SHIM, ART_UKI, ART_INSTALL])?.into_iter().collect();
    let shim = files.get(ART_SHIM).is_some_and(|k| k.len() > 0x210 && &k[0x202..0x206] == b"HdrS");
    let inst = files.get(ART_INSTALL).is_some_and(|i| i.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]));
    let Some(uki) = files.get(ART_UKI).filter(|_| shim && inst) else {
        return Err(format!("{r} lacks uboot-shim, psboot.efi or install.img: boot files from before UEFI"));
    };
    if pe::end(uki) != Some(uki.len()) {
        return Err(format!("{r}: psboot.efi does not end with its last section, so the installer cannot follow it"));
    }
    Ok(files)
}

/// What the loader starts for the installer, where it looks for the UKI: the settings, then the UKI, then the
/// installer's initramfs, which U-Boot gives the UKI's kernel after its own; zeros to a multiple of 4, where the
/// kernel looks for the archives after it.
pub fn installer(files: &HashMap<String, Vec<u8>>, settings: &[u8]) -> Result<Vec<u8>, String> {
    let img = &files[ART_INSTALL];
    let pad = [0; 3];
    let settings = settings_cpio(settings)?;
    Ok([&settings, &files[ART_UKI][..], img, &pad[..img.len().next_multiple_of(4) - img.len()]].concat())
}

/// The installer's settings in front of the UKI, and what follows them.
fn split_settings(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let (entries, rest) = cpio::first(b).ok()?;
    entries.first().filter(|e| e.name == INSTALL).map(|e| (e.data, rest))
}

/// The installer's settings from /data/psboot.conf, the file they are in rewritten only when they changed.
pub fn refresh_settings() -> Result<(), String> {
    let Ok(uki) = std::fs::read(data_dir().join(UKI)) else { return Ok(()) };
    let Some((old, rest)) = split_settings(&uki) else { return Ok(()) };
    let (conf, _) = install_conf()?;
    let text = settings::installer(&conf, InstallTarget::M2);
    let cmdline = std::fs::read_to_string(data_dir().join(CMDLINE_TXT)).ok();
    let fit = with_label(cmdline.as_deref().unwrap_or(DEFAULT_CMDLINE));
    let cmdline = cmdline.unwrap_or_default();
    if old == text.as_bytes() && fit == cmdline {
        return Ok(());
    }
    if old != text.as_bytes() {
        write(UKI, &[&settings_cpio(text.as_bytes())?, rest])?;
    }
    if fit != cmdline {
        write(CMDLINE_TXT, &[fit.as_bytes()])?;
    }
    log("installer settings from /data/psboot.conf");
    Ok(())
}

/// New boot files in `dir`. An installer waiting there stays one: its settings (`settings`, or as they are) in
/// front of the new UKI and installer.
fn update_in(dir: &Path, files: &HashMap<String, Vec<u8>>, settings: Option<String>) -> Result<(), String> {
    let old = std::fs::read(dir.join(UKI)).unwrap_or_default();
    let waiting = split_settings(&old)
        .map(|(as_they_are, _)| installer(files, &settings.map_or(as_they_are.to_vec(), String::into_bytes)))
        .transpose()?;
    let uki = waiting.as_ref().unwrap_or(&files[ART_UKI]);
    let written = write_boot_files(dir, &files[ART_SHIM], uki);
    written.map(drop).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Beside /data's boot files: the psboot-ps5 artifact they are from and its [`registry::digests`].
const GOT: &str = "psboot-ps5.txt";

fn got(r: &str) -> Result<String, String> {
    let r = boot_ref(r)?;
    Ok(format!("{r} {}\n", registry::digests(&r)?))
}

/// Notes in /data what its boot files are from now; the line noted.
fn note(r: &str) -> Option<String> {
    match got(r).and_then(|g| write(GOT, &[g.as_bytes()]).map(|()| g)) {
        Ok(g) => Some(g),
        Err(e) => {
            log(&format!("{GOT}: {e}"));
            None
        }
    }
}

/// From what to what, of two [`GOT`] lines: the artifacts, and for one not named by its digest, the layers that
/// changed.
fn change(old: Option<&str>, new: Option<&str>) -> String {
    let parts = |l: Option<&str>| {
        let mut w = l.unwrap_or("").split_whitespace();
        (w.next().unwrap_or("unknown").to_string(), w.map(str::to_string).collect::<Vec<_>>())
    };
    let ((or, od), (nr, nd)) = (parts(old), parts(new));
    if (or.contains('@') && nr.contains('@')) || od == nd {
        return format!("{or} -> {nr}");
    }
    let only = |a: &[String], b: &[String]| {
        let short = |d: &String| d.trim_start_matches("sha256:").get(..12).unwrap_or(d).to_string();
        let s: Vec<String> = a.iter().filter(|d| !b.contains(d)).map(short).collect();
        if s.is_empty() { "none".to_string() } else { s.join(" ") }
    };
    format!("{or} -> {nr}, layers {} -> {}", only(&od, &nd), only(&nd, &od))
}

/// What the payload replaced in /data by itself since it started, for the page.
static REPLACED: Mutex<Option<String>> = Mutex::new(None);

pub fn replaced() -> Option<String> {
    REPLACED.lock().unwrap().clone()
}

/// Whether /data's boot files are not those [`boot_ref`] names (the Advanced tag) any more, or not known to be. Only
/// /data with boot files, which only an M.2 SSD install puts there, and only for a start from there: none with a
/// USB drive that has boot files in, as the loader starts those. With boot_follow=0, they stay, and the log says so.
pub fn behind() -> bool {
    has_boot_files(&data_dir()) && disk::fat_dir().is_none() && {
        let conf = conf();
        let r = get(&conf, "boot").unwrap_or("").to_string();
        let have = std::fs::read_to_string(data_dir().join(GOT)).ok();
        match got(&r) {
            Ok(now) if have.as_deref() == Some(&now) => false,
            Ok(now) if !settings::boot_follow(&conf) => {
                let what = change(have.as_deref(), Some(&now));
                log(&format!("boot files in {}: kept, as boot_follow=0 says, not replaced: {what}", data_dir_str()));
                false
            }
            Ok(_) => true,
            Err(e) => {
                log(&format!("boot files in {}: not checked: {e}", data_dir_str()));
                false
            }
        }
    }
}

/// When the payload starts: /data's boot files follow the Advanced tag, as the OS keeps a USB drive's, and the page
/// and the log say what they were and are.
pub fn follow() -> Result<(), String> {
    let r = get(&conf(), "boot").unwrap_or("").to_string();
    let before = std::fs::read_to_string(data_dir().join(GOT)).ok();
    let files = boot_files(&r)?;
    let installer = waiting_installer()?;
    update_in(&data_dir(), &files, installer)?;
    let now = note(&r);
    let what = format!("replaced the boot files in {}: {}", data_dir_str(), change(before.as_deref(), now.as_deref()));
    log(&format!("{what} (boot_follow=0 in {CONF} keeps them)"));
    *REPLACED.lock().unwrap() = Some(what);
    crate::toast(&format!("The boot files in {} were replaced: see the page", data_dir_str()));
    Ok(())
}

pub fn update(r: &str) -> Result<(), String> {
    let fat = disk::fat_dir_to_write()?;
    let files = boot_files(r)?;
    let mut places = 0;
    if let Some(dir) = fat {
        update_in(&dir, &files, None)?;
        write_in(&dir, INSTALL_IMG, &[&files[ART_INSTALL]])?;
        log(&format!("updated the boot files in {}", dir.display()));
        places += 1;
    }
    if has_boot_files(&data_dir()) {
        let installer = waiting_installer()?;
        update_in(&data_dir(), &files, installer)?;
        note(r);
        log(&format!("updated the boot files in {}", data_dir().display()));
        places += 1;
    }
    if places == 0 {
        return Err(format!("no USB drive and nothing in {} to update", data_dir_str()));
    }
    crate::toast("Boot files updated.");
    Ok(())
}

/// Whether the loader finds a kernel in dir: U-Boot where psboot keeps it, or a bzImage from before.
pub fn has_boot_files(dir: &Path) -> bool {
    [SHIM, BZIMAGE].iter().any(|f| dir.join(f).is_file())
}

/// Whether an installer waits in `dir`: its settings are the first entry in front of the UKI. Only that entry's
/// header and name are read, not the kernel, stage-1 and installer after them.
pub fn has_installer(dir: &Path) -> bool {
    let mut head = [0; cpio::HEADER + INSTALL.len() + 1];
    let read = File::open(dir.join(UKI)).and_then(|mut f| f.read_exact(&mut head));
    read.is_ok()
        && cpio::header(&head).is_ok_and(|h| h.namesize as usize == INSTALL.len() + 1)
        && head[cpio::HEADER..].starts_with(INSTALL.as_bytes())
}

/// The settings for the installer waiting in /data, from /data/psboot.conf; None: none waits there.
fn waiting_installer() -> Result<Option<String>, String> {
    has_installer(&data_dir()).then(|| install_conf().map(|c| settings::installer(&c.0, InstallTarget::M2))).transpose()
}

/// What the boot files in /data start on the M.2 SSD.
#[derive(Clone, Copy)]
pub enum M2 {
    /// The installer for image= in the settings, which erases an SSD without Linux.
    Install,
    /// The Linux on it.
    Keep,
}

/// The boot files from psboot-ps5 for `m2`.
pub fn run(m2: M2) -> Result<(), String> {
    let files = boot_files(get(&conf(), "boot").unwrap_or(""))?;
    let (image, fit): (_, fn(&str) -> String) = match m2 {
        M2::Install => {
            let (conf, image) = install_conf()?;
            let settings = settings::installer(&conf, InstallTarget::M2);
            write(UKI, &[&installer(&files, settings.as_bytes())?])?;
            (Some(get(&settings, "image").map_or(image, str::to_string)), with_label)
        }
        M2::Keep => {
            write(UKI, &[&files[ART_UKI]])?;
            (None, with_root)
        }
    };
    write(SHIM, &[&files[ART_SHIM]])?;
    note(get(&conf(), "boot").unwrap_or(""));
    // The root for stage-1, which looks for the USB drive's first.
    let old = std::fs::read_to_string(data_dir().join(CMDLINE_TXT)).ok().filter(|s| !s.trim().is_empty());
    write(CMDLINE_TXT, &[fit(old.as_deref().unwrap_or(DEFAULT_CMDLINE)).as_bytes()])?;
    let Some(image) = image else {
        crate::toast("Boot files ready. Start Linux to boot the Linux on the M.2 SSD.");
        return Ok(());
    };
    let net = settings::first_wifi().map_or(String::new(), |s| format!(" or in reach of the Wi-Fi {s}"));
    log(&format!(
        "The boot files and the installer for {image} are in {}. Start Linux with the ethernet cable in{net}: \
         if the M.2 SSD has no Linux yet, it ERASES the SSD, installs the image and boots it.",
        data_dir_str()
    ));
    crate::toast("Boot files ready. Start Linux to install to the M.2 SSD.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_what_to_what() {
        let (a, b, c) = ["a", "b", "c"].map(|x| format!("sha256:{}", x.repeat(64))).into();
        let (r, p) = ("ghcr.io/o/psboot-ps5:latest", "ghcr.io/o/psboot-ps5@sha256:");
        let was = format!("{r} {a} {b}\n");
        assert_eq!(
            change(Some(&was), Some(&format!("{r} {a} {c}\n"))),
            format!("{r} -> {r}, layers bbbbbbbbbbbb -> cccccccccccc")
        );
        assert_eq!(change(Some(&was), Some(&format!("{p}1 {a} {b}\n"))), format!("{r} -> {p}1"));
        assert_eq!(change(Some(&format!("{p}1 {a}")), Some(&format!("{p}2 {b}"))), format!("{p}1 -> {p}2"));
        assert_eq!(change(None, Some(&was)), format!("unknown -> {r}, layers none -> aaaaaaaaaaaa bbbbbbbbbbbb"));
    }

    #[test]
    fn the_installer_after_the_uki() {
        // An EFI binary whose one section ends it.
        let mut uki = vec![9; 0x1235];
        uki[..0x200].fill(0);
        uki[..2].copy_from_slice(b"MZ");
        uki[0x3c] = 0x40;
        uki[0x40..0x44].copy_from_slice(b"PE\0\0");
        (uki[0x46], uki[0x54]) = (1, 0xf0);
        uki[0x58..0x5a].copy_from_slice(&[0x0b, 2]);
        uki[0x158..0x160].copy_from_slice(&[0x35, 0x10, 0, 0, 0, 2, 0, 0]);
        assert_eq!(pe::end(&uki), Some(uki.len()));
        let files = [(ART_UKI, uki.clone()), (ART_INSTALL, vec![7; 5])].map(|(k, v)| (k.to_string(), v));
        let file = installer(&files.into(), b"image=x\n").unwrap();
        // As uboot-shim takes it apart: the archive, the UKI up to its last section's end, the rest for its kernel.
        let (settings, rest) = split_settings(&file).unwrap();
        assert_eq!(settings, b"image=x\n");
        assert_eq!((file.len() - rest.len()) % 4, 0);
        assert_eq!(pe::end(rest), Some(uki.len()));
        assert_eq!(rest[uki.len()..], [7, 7, 7, 7, 7, 0, 0, 0]);
        assert!(split_settings(&uki).is_none());
        // Its head alone says the same, for the file and for the UKI by itself.
        let dir = std::env::temp_dir().join(format!("psboot-installer-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("EFI/BOOT")).unwrap();
        for (b, waits) in [(&file[..], true), (&uki, false), (&file[..cpio::HEADER], false)] {
            std::fs::write(dir.join(UKI), b).unwrap();
            assert_eq!(has_installer(&dir), waits);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
