//! The boot files in data_dir= (/data/ps5-linux/), where our loader looks when no USB drive has them.
use crate::config::{ART_INSTALL, ART_SHIM, ART_UKI};
use crate::settings::{self, InstallTarget, conf, data_dir, data_dir_str, install_conf, with_label, with_root};
use crate::{disk, log, registry};
use ps5_platform::conf::{INSTALL, get};
use ps5_platform::{BZIMAGE, CMDLINE_TXT, DEFAULT_CMDLINE, INSTALL_IMG, SHIM, UKI, write_boot_files};
use std::collections::HashMap;
use std::path::Path;

fn write(name: &str, parts: &[&[u8]]) -> Result<(), String> {
    write_in(&data_dir(), name, parts)
}

pub fn write_in(dir: &Path, name: &str, parts: &[&[u8]]) -> Result<(), String> {
    let dst = dir.join(name);
    ps5_platform::replace(&dst, &parts.concat()).map_err(|e| format!("{}: {e}", dst.display()))
}

pub fn cpio(name: &str, data: &[u8]) -> Vec<u8> {
    crate::handoff::cpio(&[(name, 0o100600, data)])
}

fn boot_ref(r: &str) -> String {
    match r.trim() {
        "" => crate::psboot_ps5(None),
        r if r.contains('/') => crate::images::normalize(r),
        tag => crate::psboot_ps5(Some(tag)),
    }
}

pub fn boot_files(r: &str) -> Result<HashMap<String, Vec<u8>>, String> {
    let r = boot_ref(r);
    log(&format!("getting the boot files of {r}"));
    let files: HashMap<_, _> = registry::files(&r, &[ART_SHIM, ART_UKI, ART_INSTALL])?.into_iter().collect();
    let shim = files.get(ART_SHIM).is_some_and(|k| k.len() > 0x210 && &k[0x202..0x206] == b"HdrS");
    let inst = files.get(ART_INSTALL).is_some_and(|i| i.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]));
    let Some(uki) = files.get(ART_UKI).filter(|_| shim && inst) else {
        return Err(format!("{r} lacks uboot-shim, psboot.efi or install.img: boot files from before UEFI"));
    };
    if pe_end(uki) != Some(uki.len()) {
        return Err(format!("{r}: psboot.efi does not end with its last section, so the installer cannot follow it"));
    }
    Ok(files)
}

/// Where the EFI binary `b` ends, as uboot-shim finds it: its last section or its signature, the headers in its
/// first page.
fn pe_end(b: &[u8]) -> Option<usize> {
    let u16 = |at: usize| Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize);
    let u32 = |at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize);
    let pe = u32(0x3c)?;
    if u16(0)? != 0x5a4d || pe + 0x108 > 0x1000 || u32(pe)? != 0x4550 || u16(pe + 0x18)? != 0x20b {
        return None;
    }
    let (n, opt) = (u16(pe + 6)?, u16(pe + 0x14)?);
    let sections = pe + 0x18 + opt;
    if sections + n * 40 > 0x1000 {
        return None;
    }
    let signature = if opt >= 0x98 { u32(pe + 0x18 + 0x90)? + u32(pe + 0x18 + 0x94)? } else { 0 };
    (0..n).try_fold(signature, |end, i| {
        let s = sections + i * 40;
        Some(end.max(u32(s + 20)? + u32(s + 16)?))
    })
}

/// What the loader starts for the installer, where it looks for the UKI: the settings, then the UKI, then the
/// installer's initramfs, which U-Boot gives the UKI's kernel after its own; zeros to a multiple of 4, where the
/// kernel looks for the archives after it.
pub fn installer(files: &HashMap<String, Vec<u8>>, settings: &[u8]) -> Vec<u8> {
    let img = &files[ART_INSTALL];
    let pad = [0; 3];
    [&cpio(INSTALL, settings), &files[ART_UKI][..], img, &pad[..img.len().next_multiple_of(4) - img.len()]].concat()
}

/// The installer's settings in front of the UKI, and what follows them.
fn split_settings(b: &[u8]) -> Option<(&[u8], &[u8])> {
    fn hex(h: &[u8], i: usize) -> Option<usize> {
        usize::from_str_radix(std::str::from_utf8(h.get(6 + i * 8..14 + i * 8)?).ok()?, 16).ok()
    }
    let (mut p, mut settings) = (0, &[][..]);
    loop {
        let h = b.get(p..p + 110).filter(|h| h.starts_with(b"070701"))?;
        let (size, namesize) = (hex(h, 6)?, hex(h, 11)?);
        let name = b.get(p + 110..p + 109 + namesize)?;
        if p == 0 && name != INSTALL.as_bytes() {
            return None;
        }
        let data = (p + 110 + namesize).next_multiple_of(4);
        if p == 0 {
            settings = b.get(data..data + size)?;
        }
        p = (data + size).next_multiple_of(4);
        if name == b"TRAILER!!!" {
            return Some((settings, b.get(p..)?));
        }
    }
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
        write(UKI, &[&cpio(INSTALL, text.as_bytes()), rest])?;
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
        .map(|(as_they_are, _)| installer(files, &settings.map_or(as_they_are.to_vec(), String::into_bytes)));
    let uki = waiting.as_ref().unwrap_or(&files[ART_UKI]);
    let written = write_boot_files(dir, &files[ART_SHIM], uki);
    written.map(drop).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Beside /data's boot files: the psboot-ps5 artifact they are from and its [`registry::digests`].
const GOT: &str = "psboot-ps5.txt";

fn got(r: &str) -> Result<String, String> {
    let r = boot_ref(r);
    Ok(format!("{r} {}\n", registry::digests(&r)?))
}

/// Notes in /data what its boot files are from now.
fn note(r: &str) {
    if let Err(e) = got(r).and_then(|g| write(GOT, &[g.as_bytes()])) {
        log(&format!("{GOT}: {e}"));
    }
}

/// Whether /data's boot files are not those of the Advanced tag (latest: main) any more, or not known to be. Only
/// /data with boot files, which only an M.2 SSD install puts there, and only for a start from there: none with a
/// USB drive that has boot files in, as the loader starts those.
pub fn behind() -> bool {
    has_boot_files(&data_dir()) && disk::fat_dir().is_none() && {
        let r = get(&conf(), "boot").unwrap_or("").to_string();
        let have = std::fs::read_to_string(data_dir().join(GOT)).ok();
        match got(&r) {
            Ok(now) => have.as_deref() != Some(&now),
            Err(e) => {
                log(&format!("boot files in {}: not checked: {e}", data_dir_str()));
                false
            }
        }
    }
}

/// When the payload starts: /data's boot files follow the Advanced tag, as the OS keeps a USB drive's.
pub fn follow() -> Result<(), String> {
    let r = get(&conf(), "boot").unwrap_or("").to_string();
    let files = boot_files(&r)?;
    let installer = waiting_installer()?;
    update_in(&data_dir(), &files, installer)?;
    note(&r);
    log(&format!("updated the boot files in {}", data_dir().display()));
    Ok(())
}

pub fn update(r: &str) -> Result<(), String> {
    let files = boot_files(r)?;
    let mut places = 0;
    if let Some(dir) = disk::fat_dir() {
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

pub fn has_installer() -> bool {
    std::fs::read(data_dir().join(UKI)).is_ok_and(|b| split_settings(&b).is_some())
}

/// The settings for the installer waiting in /data, from /data/psboot.conf; None: none waits there.
fn waiting_installer() -> Result<Option<String>, String> {
    has_installer().then(|| install_conf().map(|c| settings::installer(&c.0, InstallTarget::M2))).transpose()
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
            write(UKI, &[&installer(&files, settings.as_bytes())])?;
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
        assert_eq!(pe_end(&uki), Some(uki.len()));
        assert_eq!(pe_end(&[&uki[..], b"more"].concat()), Some(uki.len()), "what follows is not its own");
        assert_eq!(pe_end(&uki[..0x150]), None);
        assert_eq!(pe_end(b"MZ"), None);

        let files = [(ART_UKI, uki.clone()), (ART_INSTALL, vec![7; 5])].map(|(k, v)| (k.to_string(), v));
        let file = installer(&files.into(), b"image=x\n");
        // As uboot-shim takes it apart: the archive, the UKI up to its last section's end, the rest for its kernel.
        let (settings, rest) = split_settings(&file).unwrap();
        assert_eq!(settings, b"image=x\n");
        assert_eq!((file.len() - rest.len()) % 4, 0);
        assert_eq!(pe_end(rest), Some(uki.len()));
        assert_eq!(rest[uki.len()..], [7, 7, 7, 7, 7, 0, 0, 0]);
        assert!(split_settings(&uki).is_none());
    }
}
