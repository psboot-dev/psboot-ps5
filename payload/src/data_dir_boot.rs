//! The boot files in data_dir= (/data/ps5-linux/), where our loader looks when no USB drive has them.
use crate::config::{ART_INSTALL, ART_SHIM, ART_UKI, CONF};
use crate::settings::{self, InstallTarget, conf, data_dir, data_dir_str, install_conf, with_label, with_root};
use crate::{disk, log, registry};
use ps5_platform::conf::{HEAD, INSTALL, has_settings, settings_cpio, split_settings};
use ps5_platform::{BZIMAGE, CMDLINE_TXT, DEFAULT_CMDLINE, INSTALL_IMG, SHIM, UKI, write_boot_files};
use psboot_formats::pe;
use psboot_images::settings::{RUNTIME, get};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

fn write(name: &str, parts: &[&[u8]]) -> Result<(), String> {
    write_in(&data_dir(), name, parts)
}

fn write_in(dir: &Path, name: &str, parts: &[&[u8]]) -> Result<(), String> {
    let dst = dir.join(name);
    ps5_platform::replace(&dst, &parts.concat()).map_err(|e| format!("{}: {e}", dst.display()))
}

/// The boot files `boot=` names: a tag or a reference; none, those this payload was built with. Those named by a digest
/// are checked against it as they are downloaded, before anything is written.
fn boot_ref(r: &str) -> String {
    match r.trim() {
        "" => crate::images::boot_files().unwrap_or_else(|| crate::psboot_ps5(None)),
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
    if pe::end(uki) != Some(uki.len()) {
        return Err(format!("{r}: psboot.efi does not end with its last section, so the installer cannot follow it"));
    }
    Ok(files)
}

/// The installer file ([`ps5_platform::conf::installer`]) of these boot files.
pub fn installer(files: &HashMap<String, Vec<u8>>, settings: &[u8]) -> Result<Vec<u8>, String> {
    ps5_platform::conf::installer(settings, &files[ART_UKI], &files[ART_INSTALL]).map_err(|e| format!("{INSTALL}: {e}"))
}

/// The installer's settings from /data/psboot.conf, the file they are in rewritten only when they changed. An old
/// installer ([`HANDS_OVER`]) knows no runtime but the one its settings name, which stays.
pub fn refresh_settings() -> Result<(), String> {
    let Ok(uki) = std::fs::read(data_dir().join(UKI)) else { return Ok(()) };
    let Some((old, rest)) = split_settings(&uki) else { return Ok(()) };
    let mut text = from_conf()?;
    if get(&text, RUNTIME).is_none() && noted().1 {
        let was = String::from_utf8_lossy(old);
        text += &get(&was, RUNTIME).map_or(String::new(), |r| format!("{RUNTIME}={r}\n"));
    }
    let cmdline = std::fs::read_to_string(data_dir().join(CMDLINE_TXT)).ok();
    let fit = with_label(cmdline.as_deref().unwrap_or(DEFAULT_CMDLINE));
    let cmdline = cmdline.unwrap_or_default();
    if old == text.as_bytes() && fit == cmdline {
        return Ok(());
    }
    if old != text.as_bytes() {
        write(UKI, &[&settings_cpio(text.as_bytes()).map_err(|e| format!("{INSTALL}: {e}"))?, rest])?;
    }
    if fit != cmdline {
        write(CMDLINE_TXT, &[fit.as_bytes()])?;
    }
    log("installer settings from /data/psboot.conf");
    Ok(())
}

/// The settings for the installer waiting in /data, from /data/psboot.conf.
fn from_conf() -> Result<String, String> {
    Ok(settings::installer(&install_conf()?.0, InstallTarget::M2))
}

/// U-Boot of `files` and `uki` in `dir`.
fn put(dir: &Path, files: &HashMap<String, Vec<u8>>, uki: &[u8]) -> Result<(), String> {
    write_boot_files(dir, &files[ART_SHIM], uki).map(drop).map_err(|e| format!("{}: {e}", dir.display()))
}

/// New boot files in `dir`. An installer waiting there stays one: what `settings` makes of its settings in front of
/// the new UKI and installer.
fn update_in(
    dir: &Path,
    files: &HashMap<String, Vec<u8>>,
    settings: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    let old = std::fs::read(dir.join(UKI)).unwrap_or_default();
    let waiting = split_settings(&old).map(|(was, _)| installer(files, &settings(was)?)).transpose()?;
    put(dir, files, waiting.as_ref().unwrap_or(&files[ART_UKI]))
}

/// Beside /data's boot files: the psboot-ps5 artifact they are from and its [`registry::digests`].
const GOT: &str = "psboot-ps5.txt";
/// The line after it in [`GOT`]. Boot files without it can be old: a psboot that does not hand over to the one on the
/// M.2 SSD's ESP, which its Linux updates, and an installer without a runtime of its own.
const HANDS_OVER: &str = "hands over\n";

/// The [`GOT`] line of /data's boot files, and whether they can be old ([`HANDS_OVER`]).
fn noted() -> (Option<String>, bool) {
    let text = std::fs::read_to_string(data_dir().join(GOT)).ok();
    match text.as_deref().and_then(|t| t.strip_suffix(HANDS_OVER)) {
        Some(line) => (Some(line.to_string()), false),
        None => (text, true),
    }
}

/// The [`GOT`] line of what `boot=` names now. Asked for before the files: a push between the two leaves an older line,
/// so that [`behind`] gets the files again.
fn got(r: &str) -> Result<String, String> {
    let r = boot_ref(r);
    Ok(format!("{r} {}\n", registry::digests(&r)?))
}

/// Notes in /data what its boot files are from now.
fn note(got: &str) {
    if let Err(e) = write(GOT, &[got.as_bytes(), HANDS_OVER.as_bytes()]) {
        log(&e);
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
/// USB drive that has boot files in, as the loader starts those. Without boot_follow=1 only old
/// ones ([`HANDS_OVER`]) are replaced, so once; the others stay, and the log says so.
pub fn behind() -> bool {
    has_boot_files(&data_dir()) && disk::fat_dir().is_none() && {
        let conf = conf();
        let r = get(&conf, "boot").unwrap_or("").to_string();
        let (have, old) = noted();
        match got(&r) {
            Ok(now) if have.as_deref() == Some(&now) => false,
            Ok(now) if !settings::replaces_boot_files(&conf, old) => {
                let what = change(have.as_deref(), Some(&now));
                log(&format!("boot files in {}: kept, without boot_follow=1 not replaced: {what}", data_dir_str()));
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

/// When the payload starts and they are [`behind`]: /data's boot files follow the Advanced tag, and the page and the
/// log say what they were and are.
pub fn follow() -> Result<(), String> {
    let conf = conf();
    let r = get(&conf, "boot").unwrap_or("").to_string();
    let before = noted().0;
    let now = got(&r)?;
    update_in(&data_dir(), &boot_files(&r)?, |_| from_conf().map(String::into_bytes))?;
    note(&now);
    let what = format!("replaced the boot files in {}: {}", data_dir_str(), change(before.as_deref(), Some(&now)));
    let why = if settings::boot_follow(&conf) { "boot_follow=1 in" } else { "once, without boot_follow= in" };
    log(&format!("{what} ({why} {CONF})"));
    *REPLACED.lock().unwrap() = Some(what);
    crate::toast(&format!("The boot files in {} were replaced: see the page", data_dir_str()));
    Ok(())
}

pub fn update(r: &str) -> Result<(), String> {
    let fat = disk::fat_dir_to_write()?;
    let now = got(r)?;
    let files = boot_files(r)?;
    let mut places = 0;
    if let Some(dir) = fat {
        update_in(&dir, &files, |as_they_are| Ok(as_they_are.to_vec()))?;
        write_in(&dir, INSTALL_IMG, &[&files[ART_INSTALL]])?;
        log(&format!("updated the boot files in {}", dir.display()));
        places += 1;
    }
    if has_boot_files(&data_dir()) {
        update_in(&data_dir(), &files, |_| from_conf().map(String::into_bytes))?;
        note(&now);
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

/// Whether an installer waits in `dir`: its settings are in front of the UKI. Only their entry's header and name
/// are read, not the kernel, stage-1 and installer after them.
pub fn has_installer(dir: &Path) -> bool {
    let mut head = [0; HEAD];
    let read = File::open(dir.join(UKI)).and_then(|mut f| f.read_exact(&mut head));
    read.is_ok() && has_settings(&head)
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
    let r = get(&conf(), "boot").unwrap_or("").to_string();
    let now = got(&r)?;
    let files = boot_files(&r)?;
    let (image, fit): (_, fn(&str) -> String) = match m2 {
        M2::Install => {
            let (conf, image) = install_conf()?;
            let settings = settings::installer(&conf, InstallTarget::M2);
            put(&data_dir(), &files, &installer(&files, settings.as_bytes())?)?;
            (Some(image), with_label)
        }
        M2::Keep => {
            put(&data_dir(), &files, &files[ART_UKI])?;
            (None, with_root)
        }
    };
    note(&now);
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
    fn an_installer_waits() {
        let uki = b"MZ".repeat(0x100);
        let file = ps5_platform::conf::installer(b"image=x\n", &uki, &[7; 5]).unwrap();
        // Its head alone says it, for the file and for the UKI by itself.
        let dir = std::env::temp_dir().join(format!("psboot-installer-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("EFI/BOOT")).unwrap();
        for (b, waits) in [(&file[..], true), (&uki[..], false), (&file[..HEAD - 1], false)] {
            std::fs::write(dir.join(UKI), b).unwrap();
            assert_eq!(has_installer(&dir), waits);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
