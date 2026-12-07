//! Boot counting, as systemd-boot does it, for a deployment not blessed yet: `ps5boot load` gives its entry tries
//! (`x+3.conf`), psboot takes one off at each boot (`x+2-1.conf`) and boots another entry first once none are
//! left, and `ps5boot bless`, after boot-complete.target, takes the counter off. systemd-bless-boot can't: it
//! leaves kexec boots alone, and ostree's entries are on the root, not an ESP.
use crate::next::{self, Deployment, Next};
use crate::reboot;
use ps5_bootc_common::bls;
use psboot::log;
use psboot_core::bls::{Root, counter};
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const TRIES: u32 = 3;
/// Where `ps5boot bless` mounts the file system psboot.counted= names.
const MNT: &str = "/run/ps5boot-bless";
/// Where `ps5boot load` binds an entries directory whose mount is read-only.
const ENTRIES: &str = "/run/ps5boot-entries";
/// How long a health check may take: systemd's default for a unit's start.
const CHECK_TIMEOUT: Duration = Duration::from_secs(90);
const BLESS_UNIT: &str = "usr/lib/systemd/system/ps5-bootc-bless.service";
/// The deployments that had a good boot as the default entry, the latest last: the FAT's boot files are its.
const BLESSED: &str = "/var/lib/ps5-bootc/blessed";
/// The deployments that got tries, the latest last.
const TRIED: &str = "/var/lib/ps5-bootc/tried";

/// psboot.ps5.boot_tries= on this boot's command line, else /etc/kernel/tries as kernel-install reads it; 0
/// turns counting off.
fn tries() -> u32 {
    tries_of(psboot_core::kernel_option("ps5.boot_tries"), fs::read_to_string("/etc/kernel/tries").ok())
}

fn tries_of(option: Option<String>, file: Option<String>) -> u32 {
    let number = |s: String| s.trim().parse().ok();
    option.and_then(number).or(file.and_then(number)).unwrap_or(TRIES)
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

/// Whether a deployment's boots are counted: one that had no good boot as the default yet (not one rolled back
/// to, or the default again after another was picked in the menu), with the unit that takes the counter off.
fn counts(id: Option<&str>, blessed: &[String], root: &Path) -> bool {
    id.is_some_and(|id| !blessed.iter().any(|b| b == id)) && root.join(BLESS_UNIT).is_file()
}

/// The entry of `next` gets its tries, unless it has a counter (it is being counted, or failed) or counting is off.
pub fn add_tries(next: &Next) {
    let id = next.deployment.id();
    if !counts(id.as_deref(), &blessed(), &next.root) {
        return;
    }
    match add_tries_in(Path::new("/"), &next.deployment, Path::new("/sysroot"), tries()) {
        Ok(Some(to)) => {
            log!("{}: counting its boots", to.display());
            let there = |id: &str| Deployment::named(id).is_some_and(|d| d.there());
            let tried = with(lines(TRIED), &id.unwrap_or_default(), there);
            if let Err(e) = ps5_bootc_common::replace(Path::new(TRIED), tried.as_bytes()) {
                log!("{TRIED}: {e}");
            }
        }
        Ok(None) => {}
        Err(e) => log!("the next deployment's boots are not counted: {e}"),
    }
}

/// On the root `top`: bootc's type 1 entries are in ostree's /boot, or on composefs' ESP mounted there.
fn add_tries_in(top: &Path, d: &Deployment, sysroot: &Path, tries: u32) -> std::io::Result<Option<PathBuf>> {
    let entries = Root(top).entries();
    let conf = |f: &Path| f.extension().is_some_and(|x| x == "conf");
    let Some((file, e)) = entries.iter().find(|(f, e)| conf(f) && boots(&e.options.join(" "), d, sysroot)) else {
        return Ok(None);
    };
    let (Some(stem), None, true) = (file.file_stem(), e.tries, tries > 0) else { return Ok(None) };
    let to = file.with_file_name(format!("{}+{tries}.conf", stem.to_string_lossy()));
    rename(file, &to).map(|()| Some(to))
}

/// ostree keeps an entry's file, counter and all, when another deployment takes its place with the same kernel,
/// arguments and version: the counter is the earlier one's, and a failed one's would keep the new deployment
/// from booting. It goes for a deployment that got no tries; before the next deployment is looked for, which
/// is the default entry's. The first time, the counters there are taken as their deployments' own.
pub fn forget_inherited() {
    let (top, sysroot) = (Path::new("/"), Path::new("/sysroot"));
    if !Path::new(TRIED).is_file() {
        let ids: Vec<String> = counting(top, sysroot).into_iter().map(|c| c.1 + "\n").collect();
        if let Err(e) = ps5_bootc_common::replace(Path::new(TRIED), ids.concat().as_bytes()) {
            log!("{TRIED}: {e}");
        }
        return;
    }
    for to in forget_in(top, sysroot, &lines(TRIED)) {
        log!("{}: its counter was another deployment's", to.display());
    }
}

/// The type 1 entries with a counter: the name without one, the deployment it boots, and the file.
fn counting(top: &Path, sysroot: &Path) -> Vec<(PathBuf, String, PathBuf)> {
    let id = |options: &str| match bls::Deployment::of(options)? {
        bls::Deployment::Ostree(link) => {
            Deployment::Ostree(fs::canonicalize(sysroot.join(link.trim_start_matches('/'))).ok()?).id()
        }
        bls::Deployment::Composefs(v) => Some(v),
    };
    let entries = Root(top).entries().into_iter().filter(|(f, _)| f.extension().is_some_and(|x| x == "conf"));
    entries.filter_map(|(f, e)| Some((good(&f)?, id(&e.options.join(" "))?, f))).collect()
}

fn forget_in(top: &Path, sysroot: &Path, tried: &[String]) -> Vec<PathBuf> {
    let stale = counting(top, sysroot).into_iter().filter(|(_, id, _)| !tried.contains(id));
    stale.filter_map(|(to, _, file)| rename(&file, &to).inspect_err(|e| log!("{e}")).ok().map(|()| to)).collect()
}

/// Renames an entry's file; in a directory whose mount is read-only, through a writable bind of it.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let renamed = match fs::rename(from, to) {
        Err(e) if e.raw_os_error() == Some(libc::EROFS) => rename_bound(from, to, Path::new(ENTRIES)).map_err(|_| e),
        r => r,
    };
    renamed.map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", from.display())))?;
    let _ = File::open(to.parent().unwrap()).and_then(|d| d.sync_all());
    Ok(())
}

/// The rename in a directory whose mount is read-only while its file system is not, as ostree keeps /sysroot
/// and, from 2026.1, the /boot it binds from there: through a writable bind of the directory at `at`.
fn rename_bound(from: &Path, to: &Path, at: &Path) -> std::io::Result<()> {
    let (Some(dir), Some(from), Some(to)) = (from.parent(), from.file_name(), to.file_name()) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    fs::create_dir_all(at)?;
    let mount = |args: &[&str]| Command::new("mount").args(args).arg(at).status().is_ok_and(|s| s.success());
    if !mount(&["--bind", &dir.to_string_lossy()]) {
        return Err(std::io::Error::other("not bound"));
    }
    let r = match mount(&["-o", "remount,bind,rw"]) {
        true => fs::rename(at.join(from), at.join(to)),
        false => Err(std::io::Error::other("not writable")),
    };
    let _ = Command::new("umount").arg(at).status();
    r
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

fn blessed() -> Vec<String> {
    lines(BLESSED)
}

fn lines(file: &str) -> Vec<String> {
    fs::read_to_string(file).unwrap_or_default().lines().map(String::from).collect()
}

/// A list of deployments ([`BLESSED`], [`TRIED`]) with `me` the latest: without those that are gone.
fn with(list: Vec<String>, me: &str, there: impl Fn(&str) -> bool) -> String {
    let mut list: Vec<String> = list.into_iter().filter(|id| id != me && there(id)).collect();
    list.push(me.into());
    list.join("\n") + "\n"
}

/// `ps5boot bless`: this boot reached boot-complete.target. The entry psboot counted loses its counter. When
/// this deployment is the default entry's (not one picked in the menu while another is), the boot files
/// follow it, once: over those of the deployment they followed before.
pub fn bless() -> Result<(), String> {
    if let Some((uuid, path)) = counted(&psboot_core::kernel_cmdline()) {
        mark(&uuid, &path)?;
    }
    let Some((Some(me), true)) = next::default_entry().map(|(d, running)| (d.id(), running)) else {
        log!("not the default entry's deployment: the boot files stay");
        return Ok(());
    };
    let list = blessed();
    if list.last() == Some(&me) {
        return Ok(());
    }
    let was = match list.last() {
        Some(id) => Deployment::named(id).and_then(|d| next::open(d, "previous")),
        None => next::rollback(),
    };
    if let (Some(id), None) = (list.last(), &was) {
        log!("{id}, whose boot files the FAT followed, is gone: the FAT's are left alone");
    }
    if !boot_files(was.as_ref()) {
        return Err("the boot files are not this deployment's yet".into());
    }
    let there = |id: &str| Deployment::named(id).is_some_and(|d| d.there());
    ps5_bootc_common::replace(Path::new(BLESSED), with(list, &me, there).as_bytes())
        .map_err(|e| format!("{BLESSED}: {e}"))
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

/// The FAT's boot files become this deployment's, as a bootloader update would, when they are `was`'s: a test
/// build placed there stays. So does psboot on an ESP without them. False when the FAT's could not be written.
fn boot_files(was: Option<&Next>) -> bool {
    let new = reboot::running();
    let was = was.and_then(|p| Some((next::kernel(&p.root)?, p.root.join(ps5_bootc_common::root::STAGE1))));
    let ok = was.as_ref().is_none_or(|was| reboot::update_fat(&reboot::fat_dir(), &new, was));
    reboot::update_esp(&new);
    ok
}

/// Runs one check: an error when it fails, or has not ended after `limit` (it is killed).
fn check(file: &Path, limit: Duration) -> Result<(), String> {
    let mut child = Command::new(file).spawn().map_err(|e| e.to_string())?;
    let end = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => return Err(s.to_string()),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(100)),
            r => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(r.map_or_else(|e| e.to_string(), |_| format!("not done after {} s", limit.as_secs())));
            }
        }
    }
}

/// `ps5boot health`: what /usr/lib/ps5-bootc/health.d and /etc/ps5-bootc/health.d hold (/etc's in place of
/// one of the same name) runs before boot-complete.target; one that fails keeps the boot from counting as good.
pub fn health() -> Result<(), String> {
    health_in(&["/usr/lib/ps5-bootc/health.d", "/etc/ps5-bootc/health.d"].map(Path::new), CHECK_TIMEOUT)
}

fn health_in(dirs: &[&Path], limit: Duration) -> Result<(), String> {
    let mut checks = std::collections::BTreeMap::new();
    for dir in dirs {
        for f in fs::read_dir(dir).into_iter().flatten().flatten() {
            checks.insert(f.file_name(), f.path());
        }
    }
    let mut failed = vec![];
    for file in checks.values() {
        let ok = fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        if !ok {
            continue;
        }
        match check(file, limit) {
            Ok(()) => log!("{}: good", file.display()),
            Err(e) => {
                log!("{}: failed: {e}", file.display());
                failed.push(file.display().to_string());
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
        let entry = |name: &str, text: &str| fs::write(entries.join(name), format!("linux /vmlinuz\n{text}")).unwrap();
        fs::create_dir_all(&entries).unwrap();
        fs::create_dir_all(&deploy).unwrap();
        fs::create_dir_all(t.join("ostree/boot.1/default/cd")).unwrap();
        std::os::unix::fs::symlink("../../../deploy/default/deploy/ab.0", t.join("ostree/boot.1/default/cd/0"))
            .unwrap();
        entry("ostree-1.conf", "options root=x ostree=/ostree/boot.1/default/cd/1\n");
        entry("ostree-2.conf", "options root=x ostree=/ostree/boot.1/default/cd/0\n");
        let d = Deployment::Ostree(deploy.clone());
        assert_eq!(add_tries_in(&t, &d, &t, 0).unwrap(), None);
        assert_eq!(add_tries_in(&t, &d, &t, 3).unwrap(), Some(entries.join("ostree-2+3.conf")));
        assert!(entries.join("ostree-1.conf").is_file());
        assert_eq!(add_tries_in(&t, &d, &t, 3).unwrap(), None, "counted already");
        let c = Deployment::Composefs("c0ffee".into());
        entry("bootc_x-1.conf", "options composefs=?c0ffee rw\n");
        assert_eq!(add_tries_in(&t, &c, &t, 2).unwrap(), Some(entries.join("bootc_x-1+2.conf")));
        entry("bootc_x-2.conf", "options rw composefs.digest=v1-sha512-12:beef\n");
        let v1 = Deployment::Composefs("beef".into());
        assert_eq!(add_tries_in(&t, &v1, &t, 3).unwrap(), Some(entries.join("bootc_x-2+3.conf")));
        // A /boot that cannot be written (read-only): the file named, nothing renamed.
        entry("bootc_x-3.conf", "options rw composefs=f00d\n");
        let mode = |m| fs::set_permissions(&entries, fs::Permissions::from_mode(m)).unwrap();
        mode(0o555);
        let f00d = Deployment::Composefs("f00d".into());
        if fs::write(entries.join("probe"), "").is_err() {
            let e = add_tries_in(&t, &f00d, &t, 3).unwrap_err().to_string();
            assert!(e.contains("bootc_x-3.conf") && entries.join("bootc_x-3.conf").is_file(), "{e}");
        }
        mode(0o755);
        fs::remove_dir_all(&t).unwrap();
    }

    /// ostree swapped another deployment in under an entry it left as it was.
    #[test]
    fn a_counter_of_the_deployment_before() {
        let t = tmp("inherited");
        let (entries, deploy) = (t.join("boot/loader/entries"), t.join("ostree/deploy/default/deploy"));
        fs::create_dir_all(&entries).unwrap();
        fs::create_dir_all(deploy.join("ab.0")).unwrap();
        fs::create_dir_all(deploy.join("cd.0")).unwrap();
        fs::create_dir_all(t.join("ostree/boot.1/default/ef")).unwrap();
        for (n, d) in [("0", "ab.0"), ("1", "cd.0")] {
            let to = format!("../../../deploy/default/deploy/{d}");
            std::os::unix::fs::symlink(to, t.join("ostree/boot.1/default/ef").join(n)).unwrap();
            let text = format!("linux /vmlinuz\noptions root=x ostree=/ostree/boot.1/default/ef/{n}\n");
            fs::write(entries.join(format!("ostree-{n}+0-3.conf")), text).unwrap();
        }
        let mut ids: Vec<String> = counting(&t, &t).into_iter().map(|c| c.1).collect();
        ids.sort();
        assert_eq!(ids, ["default/ab.0", "default/cd.0"]);
        let tried = ["default/cd.0".to_string()];
        assert_eq!(forget_in(&t, &t, &tried), [entries.join("ostree-0.conf")]);
        assert!(entries.join("ostree-1+0-3.conf").is_file(), "its own counter stays");
        assert_eq!(forget_in(&t, &t, &tried), [] as [PathBuf; 0]);
        fs::remove_dir_all(&t).unwrap();
    }

    fn mount(args: &[&str]) -> bool {
        Command::new("mount").args(args).status().is_ok_and(|s| s.success())
    }

    /// ostree's /boot from 2026.1: a read-only mount of a file system that is not. Needs root.
    #[test]
    fn tries_on_a_read_only_mount() {
        let t = tmp("ro");
        let entries = t.join("boot/loader/entries");
        fs::create_dir_all(&entries).unwrap();
        fs::write(entries.join("bootc_x-1.conf"), "linux /vmlinuz\noptions rw composefs=f00d\n").unwrap();
        let dir = entries.to_str().unwrap();
        if !(mount(&["--bind", dir, dir]) && mount(&["-o", "remount,bind,ro", dir])) {
            let _ = Command::new("umount").arg(dir).status();
            return;
        }
        let r = add_tries_in(&t, &Deployment::Composefs("f00d".into()), &t, 3);
        let still = fs::write(entries.join("probe"), "").is_err();
        let _ = Command::new("umount").arg(dir).status();
        assert_eq!(r.unwrap(), Some(entries.join("bootc_x-1+3.conf")));
        assert!(still && entries.join("bootc_x-1+3.conf").is_file() && !entries.join("bootc_x-1.conf").exists());
        fs::remove_dir_all(&t).unwrap();
    }

    /// The disk tests/bootc-test.sh installed with the ostree backend, mounted at $PS5BOOT_INSTALLED as ostree
    /// mounts /sysroot (read-only), from $PS5BOOT_INSTALLED_DEV.
    fn installed() -> Option<(PathBuf, PathBuf)> {
        Some((std::env::var_os("PS5BOOT_INSTALLED")?.into(), std::env::var_os("PS5BOOT_INSTALLED_DEV")?.into()))
    }

    fn one<T>(mut all: Vec<T>) -> T {
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    #[test]
    fn installed_load() {
        let Some((top, _)) = installed() else { return };
        let stateroot = one(fs::read_dir(top.join("ostree/deploy")).unwrap().flatten().collect()).path();
        let deploys = fs::read_dir(stateroot.join("deploy")).unwrap().flatten().map(|d| d.path());
        let d = Deployment::Ostree(one(deploys.filter(|p| p.is_dir()).collect()));
        let to = add_tries_in(&top, &d, &top, 3).unwrap().expect("the deployment's entry");
        assert!(to.to_string_lossy().ends_with("+3.conf"), "{}", to.display());
        assert!(fs::write(to.with_file_name("probe"), "").is_err(), "still read-only");
        assert_eq!(one(Root(&top).entries()).1.tries, Some((3, 0)));
        assert_eq!(add_tries_in(&top, &d, &top, 3).unwrap(), None, "counted already");
    }

    /// psboot counts a boot of that entry (on its own writable mount) and names it; bless takes the counter off.
    #[test]
    fn installed_bless() {
        let Some((top, dev)) = installed() else { return };
        let (file, _) = one(Root(&top).entries());
        let fs = ps5_bootc_common::probe::probe(&dev).unwrap();
        // As psboot names it: from the file system's top, a btrfs one's top level.
        let subvol = psboot_core::disk::fs_root(&top).unwrap();
        let rel = Path::new(&subvol).join(file.strip_prefix(&top).unwrap());
        let rw = tmp("psboot");
        let opts = if fs.kind == "btrfs" { "rw,subvolid=5" } else { "rw" };
        assert!(mount(&["-o", opts, dev.to_str().unwrap(), rw.to_str().unwrap()]));
        let to = psboot_core::bls::count_boot(&rw.join(rel.strip_prefix("/").unwrap())).unwrap();
        let _ = Command::new("umount").arg(&rw).status();
        let name = to.unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with("+2-1.conf"), "{name}");
        let arg = format!("rw psboot.counted={}:{}", fs.uuid, rel.with_file_name(&name).display());
        let (uuid, path) = counted(&arg).unwrap();
        mark(&uuid, &path).unwrap();
        let (good, e) = one(Root(&top).entries());
        assert_eq!((e.tries, good), (None, file.with_file_name(counter(&name).0)));
    }

    #[test]
    fn counted_deployments() {
        let t = tmp("counts");
        let blessed = ["default/ab.0".to_string()];
        assert!(!counts(Some("default/cd.0"), &blessed, &t), "an image without the unit");
        fs::create_dir_all(t.join(BLESS_UNIT).parent().unwrap()).unwrap();
        fs::write(t.join(BLESS_UNIT), "").unwrap();
        assert!(counts(Some("default/cd.0"), &blessed, &t));
        assert!(!counts(Some("default/ab.0"), &blessed, &t), "a rollback");
        assert!(!counts(None, &blessed, &t));
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn tries_set() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(tries_of(None, None), TRIES);
        assert_eq!(tries_of(None, s("5\n")), 5);
        assert_eq!(tries_of(s("0"), s("5\n")), 0, "the command line first");
        assert_eq!(tries_of(s("x"), s("")), TRIES);
    }

    #[test]
    fn health_checks() {
        let t = tmp("health");
        let (lib, etc) = (t.join("lib"), t.join("etc"));
        let script = |dir: &Path, name: &str, body: &str| {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        };
        let run = || health_in(&[&lib, &etc], Duration::from_millis(300));
        assert_eq!(run(), Ok(()), "no checks");
        script(&lib, "10-ok", "true");
        script(&lib, "20-net", "exit 3");
        fs::write(lib.join("notes"), "not a check").unwrap();
        assert!(run().unwrap_err().ends_with("lib/20-net"));
        script(&etc, "20-net", "true");
        assert_eq!(run(), Ok(()), "/etc's in its place");
        script(&etc, "30-hangs", "sleep 30");
        let start = Instant::now();
        assert!(run().unwrap_err().ends_with("etc/30-hangs"));
        assert!(start.elapsed() < Duration::from_secs(5));
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn blessed_list() {
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(with(vec![], "b", |_| true), "b\n");
        assert_eq!(with(list(&["a", "b", "c"]), "b", |id| id != "a"), "c\nb\n", "a is gone; b the latest");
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
