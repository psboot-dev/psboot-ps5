//! Boot counting, as systemd-boot does it, for a deployment not blessed yet: `ps5boot load` gives its entry tries
//! (`x+3.conf`), psboot takes one off at each boot (`x+2-1.conf`) and boots another entry first once none are
//! left, and `ps5boot bless`, after boot-complete.target, takes the counter off. systemd-bless-boot can't: it
//! leaves kexec boots alone, and ostree's entries are on the root, not an ESP.
use crate::next::{self, Deployment, ENTRIES, Next};
use crate::reboot;
use ps5_bootc_common::bls;
use psboot::log;
use psboot_core::bls::counter;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const TRIES: u32 = 3;
/// Where `ps5boot bless` mounts the file system psboot.counted= names.
const MNT: &str = "/run/ps5boot-bless";

/// psboot.ps5.boot_tries= on this boot's command line; 0 turns counting off.
fn tries() -> u32 {
    psboot_core::kernel_option("ps5.boot_tries").and_then(|t| t.parse().ok()).unwrap_or(TRIES)
}

/// Whether entry options boot `d`: ostree= links, under /sysroot, to its checkout; composefs= is its digest.
fn boots(options: &str, d: &Deployment, sysroot: &Path) -> bool {
    match (bls::Deployment::of(options), d) {
        (Some(bls::Deployment::Ostree(link)), Deployment::Ostree(root)) => {
            let real = |p: &Path| fs::canonicalize(p).ok();
            let link = real(&sysroot.join(link.trim_start_matches('/')));
            link.is_some() && link == real(root)
        }
        (Some(bls::Deployment::Composefs(v)), Deployment::Composefs(w)) => &v == w,
        _ => false,
    }
}

/// The entry of `next` gets its tries, unless it has a counter (it is being counted, or failed) or counting is off.
pub fn add_tries(next: &Next) {
    match add_tries_in(Path::new(ENTRIES), &next.deployment, Path::new("/sysroot"), tries()) {
        Ok(Some(to)) => log!("{}: counting its boots", to.display()),
        Ok(None) => {}
        Err(e) => log!("{ENTRIES}: no tries for the next deployment: {e}"),
    }
}

fn add_tries_in(dir: &Path, d: &Deployment, sysroot: &Path, tries: u32) -> std::io::Result<Option<PathBuf>> {
    if tries == 0 {
        return Ok(None);
    }
    for f in fs::read_dir(dir)?.flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".conf") else { continue };
        let Ok(text) = fs::read_to_string(f.path()) else { continue };
        if !boots(&bls::parse(&name, &text).options, d, sysroot) {
            continue;
        }
        if counter(&name).1.is_some() {
            return Ok(None);
        }
        let to = dir.join(format!("{stem}+{tries}.conf"));
        fs::rename(f.path(), &to)?;
        File::open(dir)?.sync_all()?;
        return Ok(Some(to));
    }
    Ok(None)
}

/// `psboot.counted=<file system UUID>:<path from its top>`: the file psboot renamed when it counted this boot.
fn counted(cmdline: &str) -> Option<(String, PathBuf)> {
    let v = cmdline.split_whitespace().rev().find_map(|a| a.strip_prefix("psboot.counted="))?;
    let (uuid, path) = v.split_once(':')?;
    let path = PathBuf::from(path);
    let plain = path.components().skip(1).all(|c| matches!(c, Component::Normal(_)));
    let ok = path.has_root() && plain && path.extension().is_some_and(|e| e == "conf") && !uuid.contains('/');
    ok.then(|| (uuid.to_string(), path))
}

/// The name a counted entry's file gets once its boot is good: without the counter.
fn good(file: &Path) -> Option<PathBuf> {
    let (plain, tries) = counter(file.file_name()?.to_str()?);
    tries.map(|_| file.with_file_name(plain))
}

/// Renames the counted file under `top` to its good name; already done when only that is there.
fn bless_in(top: &Path, path: &Path) -> std::io::Result<Option<PathBuf>> {
    let file = top.join(path.strip_prefix("/").unwrap_or(path));
    let Some(to) = good(&file) else { return Ok(None) };
    if fs::symlink_metadata(&file).is_err() && fs::symlink_metadata(&to).is_ok() {
        return Ok(None);
    }
    if fs::symlink_metadata(&to).is_ok() {
        return Err(std::io::Error::other(format!("{} is there already", to.display())));
    }
    fs::rename(&file, &to)?;
    File::open(to.parent().unwrap())?.sync_all()?;
    Ok(Some(to))
}

/// `ps5boot bless`: this boot reached boot-complete.target. The entry psboot counted loses its counter, and the
/// FAT's boot files, when they are still the previous deployment's, become this one's.
pub fn bless() -> Result<(), String> {
    let marked = match counted(&psboot_core::kernel_cmdline()) {
        Some((uuid, path)) => mark(&uuid, &path),
        None => Ok(()),
    };
    fat();
    marked
}

fn mark(uuid: &str, path: &Path) -> Result<(), String> {
    let dev = Path::new("/dev/disk/by-uuid").join(uuid);
    let btrfs = ps5_bootc_common::probe::probe(&dev).is_some_and(|f| f.kind == "btrfs");
    let _ = fs::create_dir_all(MNT);
    let _ = fs::set_permissions(MNT, fs::Permissions::from_mode(0o700));
    // A btrfs one's path is from its top level.
    let opts = if btrfs { "rw,subvolid=5" } else { "rw" };
    let mounted = Command::new("mount").args(["-o", opts]).arg(&dev).arg(MNT).status();
    if !mounted.is_ok_and(|s| s.success()) {
        return Err(format!("{}: not mounted", dev.display()));
    }
    let r = bless_in(Path::new(MNT), path);
    unsafe { libc::sync() };
    let _ = Command::new("umount").arg(MNT).status();
    if let Ok(Some(to)) = &r {
        log!("{}: good", to.display());
    }
    r.map(|_| ()).map_err(|e| format!("{}: {e}", path.display()))
}

/// The FAT's boot files follow this deployment once it is good, as a bootloader update would; only over the
/// previous one's, so a test build placed there stays. So does psboot on an ESP without them.
fn fat() {
    let prev = next::previous();
    let was = prev.as_ref().and_then(|p| Some((next::kernel(&p.root)?, p.root.join(ps5_bootc_common::root::STAGE1))));
    if let Some(was) = &was {
        reboot::update_fat(&reboot::fat_dir(), &reboot::running(), was);
    }
    reboot::update_esp(&reboot::running(), was.as_ref());
}

/// `ps5boot health`: what /usr/lib/ps5-bootc/health.d and /etc/ps5-bootc/health.d hold (/etc's in place of
/// one of the same name) runs before boot-complete.target; one that fails keeps the boot from counting as good.
pub fn health() -> Result<(), String> {
    let mut checks = std::collections::BTreeMap::new();
    for dir in ["/usr/lib/ps5-bootc/health.d", "/etc/ps5-bootc/health.d"] {
        for f in fs::read_dir(dir).into_iter().flatten().flatten() {
            checks.insert(f.file_name(), f.path());
        }
    }
    let mut failed = vec![];
    for check in checks.values() {
        let ok = fs::metadata(check).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        if !ok {
            continue;
        }
        match Command::new(check).status() {
            Ok(s) if s.success() => log!("{}: good", check.display()),
            r => {
                log!("{}: failed: {r:?}", check.display());
                failed.push(check.display().to_string());
            }
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(format!("failed: {}", failed.join(" "))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let t = std::env::temp_dir().join(format!("ps5boot-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        fs::create_dir_all(&t).unwrap();
        t
    }

    #[test]
    fn tries_for_the_next_one() {
        let t = tmp("tries");
        let (entries, deploy) = (t.join("boot/loader/entries"), t.join("ostree/deploy/default/deploy/ab.0"));
        fs::create_dir_all(&entries).unwrap();
        fs::create_dir_all(&deploy).unwrap();
        fs::create_dir_all(t.join("ostree/boot.1/default/cd")).unwrap();
        std::os::unix::fs::symlink("../../../deploy/default/deploy/ab.0", t.join("ostree/boot.1/default/cd/0"))
            .unwrap();
        fs::write(entries.join("ostree-1.conf"), "options root=x ostree=/ostree/boot.1/default/cd/1\n").unwrap();
        fs::write(entries.join("ostree-2.conf"), "options root=x ostree=/ostree/boot.1/default/cd/0\n").unwrap();
        let d = Deployment::Ostree(deploy.clone());
        assert_eq!(add_tries_in(&entries, &d, &t, 0).unwrap(), None);
        assert_eq!(add_tries_in(&entries, &d, &t, 3).unwrap(), Some(entries.join("ostree-2+3.conf")));
        assert!(entries.join("ostree-1.conf").is_file());
        assert_eq!(add_tries_in(&entries, &d, &t, 3).unwrap(), None, "counted already");
        let c = Deployment::Composefs("c0ffee".into());
        fs::write(entries.join("bootc_x-1.conf"), "options composefs=?c0ffee rw\n").unwrap();
        assert_eq!(add_tries_in(&entries, &c, &t, 2).unwrap(), Some(entries.join("bootc_x-1+2.conf")));
        fs::write(entries.join("bootc_x-2.conf"), "options rw composefs.digest=v1-sha512-12:beef\n").unwrap();
        let v1 = Deployment::Composefs("beef".into());
        assert_eq!(add_tries_in(&entries, &v1, &t, 3).unwrap(), Some(entries.join("bootc_x-2+3.conf")));
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn counted_arg() {
        let c = |s: &str| counted(s);
        let file = "/root/boot/loader/entries/ostree-2+2-1.conf";
        assert_eq!(c(&format!("rw psboot.counted=ab-cd:{file}")), Some(("ab-cd".into(), file.into())));
        assert_eq!(c("psboot.counted=ab:/loader/entries/../../etc/x.conf"), None);
        assert_eq!(c("psboot.counted=ab:loader/entries/x+1.conf"), None);
        assert_eq!(c("psboot.counted=ab:/loader/entries/x+1"), None);
        assert_eq!(c("rw quiet"), None);
    }

    #[test]
    fn blessed() {
        let t = tmp("bless");
        let entries = t.join("loader/entries");
        fs::create_dir_all(&entries).unwrap();
        fs::write(entries.join("a+1-2.conf"), "x").unwrap();
        let p = Path::new("/loader/entries/a+1-2.conf");
        assert_eq!(bless_in(&t, p).unwrap(), Some(entries.join("a.conf")));
        assert_eq!(bless_in(&t, p).unwrap(), None, "done before");
        fs::write(entries.join("b+0-3.conf"), "x").unwrap();
        fs::write(entries.join("b.conf"), "x").unwrap();
        assert!(bless_in(&t, Path::new("/loader/entries/b+0-3.conf")).is_err());
        assert_eq!(bless_in(&t, Path::new("/loader/entries/c.conf")).unwrap(), None);
        fs::remove_dir_all(&t).unwrap();
    }
}
