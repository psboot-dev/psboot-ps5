//! The deployment the next boot starts, when it is not the running one (`bootc upgrade` staged one, or a
//! rollback is queued): a warm reboot kexecs its kernel and stage-1, so the menu is the new image's. And the
//! one booted before this one, whose boot files the FAT may still have.
use ps5_bootc_common::bls;
use psboot::log;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const MNT: &str = "/run/ps5boot-next";
/// bootc's entries: ostree's /boot, or composefs' ESP mounted there.
pub const ENTRIES: &str = "/boot/loader/entries";

#[derive(Debug, PartialEq)]
pub enum Deployment {
    /// Its checkout, under /sysroot.
    Ostree(PathBuf),
    /// Its EROFS image's digest, in /sysroot/composefs.
    Composefs(String),
}

/// From `bootc status --json`. A finalized composefs deployment is still staged there, with a rollback queued.
fn pick(status: &Value) -> Option<Deployment> {
    let s = &status["status"];
    if s["staged"].is_object() {
        (s["staged"]["downloadOnly"].as_bool() != Some(true)).then(|| deployment(&s["staged"]))?
    } else if s["rollbackQueued"].as_bool() == Some(true) {
        deployment(&s["rollback"])
    } else {
        None
    }
}

/// What the default entry in `dir` boots: inner None when that is the running deployment (its root is `root`,
/// its command line `cmdline`), outer None with no entry to go by.
fn by_entries(dir: &Path, sysroot: &Path, root: &Path, cmdline: &str) -> Option<Option<Deployment>> {
    let entries: Vec<bls::Entry> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|f| {
            let name = f.file_name().into_string().ok().filter(|n| n.ends_with(".conf"))?;
            Some(bls::parse(&name, &fs::read_to_string(f.path()).ok()?))
        })
        .collect();
    let d = match bls::Deployment::of(&bls::default(&entries)?.options)? {
        bls::Deployment::Ostree(link) => {
            Deployment::Ostree(fs::canonicalize(sysroot.join(link.trim_start_matches('/'))).ok()?)
        }
        bls::Deployment::Composefs(v) => composefs(&v)?,
    };
    let running = match &d {
        Deployment::Ostree(p) => {
            let id = |p: &Path| fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
            id(p).is_some() && id(p) == id(root)
        }
        Deployment::Composefs(v) => bls::Deployment::of(cmdline) == Some(bls::Deployment::Composefs(v.clone())),
    };
    Some((!running).then_some(d))
}

fn composefs(verity: &str) -> Option<Deployment> {
    let hex = !verity.is_empty() && verity.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then(|| Deployment::Composefs(verity.into()))
}

fn deployment(entry: &Value) -> Option<Deployment> {
    let o = &entry["ostree"];
    if let (Some(root), Some(sum), Some(serial)) =
        (o["stateroot"].as_str(), o["checksum"].as_str(), o["deploySerial"].as_u64())
    {
        return Some(Deployment::Ostree(format!("/sysroot/ostree/deploy/{root}/deploy/{sum}.{serial}").into()));
    }
    composefs(entry["composefs"]["verity"].as_str()?)
}

/// The next deployment's root while it lives: a composefs image is mounted (its metadata, then an overlay with
/// the objects as its data) and unmounted when dropped.
pub struct Next {
    pub deployment: Deployment,
    pub root: PathBuf,
    mounts: Vec<PathBuf>,
}

impl Drop for Next {
    fn drop(&mut self) {
        for m in self.mounts.iter().rev() {
            let _ = Command::new("umount").arg(m).status();
        }
    }
}

fn mount(args: &[&str], at: &Path) -> bool {
    let _ = fs::create_dir_all(at);
    Command::new("mount").args(args).arg(at).status().is_ok_and(|s| s.success())
}

/// The deployment the next boot starts, when it is not the running one: the one the default entry boots once
/// finalizing wrote the entries, else the one bootc status names.
pub fn find() -> Option<Next> {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let d = match by_entries(Path::new(ENTRIES), Path::new("/sysroot"), Path::new("/"), &cmdline) {
        Some(d) => d?,
        None => pick(&status()?)?,
    };
    open(d, "next")
}

/// The rollback deployment: before a new one is blessed, the one booted before it.
pub fn previous() -> Option<Next> {
    open(deployment(&status()?["status"]["rollback"])?, "previous")
}

fn status() -> Option<Value> {
    let out = Command::new("bootc").args(["status", "--json"]).output().ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

fn open(deployment: Deployment, name: &str) -> Option<Next> {
    match &deployment {
        Deployment::Ostree(root) => {
            let root = root.clone();
            root.is_dir().then_some(Next { deployment, root, mounts: vec![] })
        }
        Deployment::Composefs(d) => {
            let image = format!("/sysroot/composefs/images/{d}");
            let at = Path::new(MNT).join(name);
            let (meta, root) = (at.join("meta"), at.join("root"));
            let mut next = Next { deployment, root: root.clone(), mounts: vec![] };
            if !mount(&["-t", "erofs", "-o", "ro,loop", &image], &meta) {
                log!("{image}: not mounted");
                return None;
            }
            next.mounts.push(meta.clone());
            let o = format!("ro,metacopy=on,redirect_dir=on,lowerdir={}::/sysroot/composefs/objects", meta.display());
            if !mount(&["-t", "overlay", "overlay", "-o", &o], &root) {
                log!("{image}: overlay not mounted");
                return None;
            }
            next.mounts.push(root);
            Some(next)
        }
    }
}

/// The kernel in a root's /usr/lib/modules: the one directory there with a vmlinuz.
pub fn kernel(root: &Path) -> Option<PathBuf> {
    let dirs = fs::read_dir(root.join("usr/lib/modules")).ok()?;
    let mut k: Vec<PathBuf> = dirs.flatten().map(|d| d.path().join("vmlinuz")).filter(|v| v.is_file()).collect();
    (k.len() == 1).then(|| k.remove(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn which() {
        let ostree = json!({"ostree": {"stateroot": "default", "checksum": "ab12", "deploySerial": 0}});
        let s = json!({"status": {"staged": ostree, "booted": {}}});
        assert_eq!(pick(&s), Some(Deployment::Ostree("/sysroot/ostree/deploy/default/deploy/ab12.0".into())));
        let s = json!({"status": {"staged": {"downloadOnly": true, "ostree": ostree["ostree"]}}});
        assert_eq!(pick(&s), None);
        let cfs = json!({"composefs": {"verity": "c0ffee"}});
        let s = json!({"status": {"staged": null, "rollback": cfs, "rollbackQueued": true}});
        assert_eq!(pick(&s), Some(Deployment::Composefs("c0ffee".into())));
        assert_eq!(pick(&json!({"status": {"staged": {"composefs": {"verity": "../x"}}}})), None);
        assert_eq!(pick(&json!({"status": {"booted": cfs}})), None);
        let s =
            json!({"status": {"staged": cfs, "rollback": {"composefs": {"verity": "0ld"}}, "rollbackQueued": true}});
        assert_eq!(pick(&s), Some(Deployment::Composefs("c0ffee".into())), "finalized");
    }

    #[test]
    fn default_entry() {
        let t = std::env::temp_dir().join(format!("ps5boot-next-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        let (dir, sysroot) = (t.join("entries"), t.join("sysroot"));
        let (old, new) = (sysroot.join("ostree/deploy/d/deploy/a.0"), sysroot.join("ostree/deploy/d/deploy/b.0"));
        for d in [&dir, &old, &new] {
            fs::create_dir_all(d).unwrap();
        }
        fs::create_dir_all(sysroot.join("ostree/boot.1/d/k")).unwrap();
        std::os::unix::fs::symlink("../../../deploy/d/deploy/b.0", sysroot.join("ostree/boot.1/d/k/0")).unwrap();
        fs::write(dir.join("ostree-2.conf"), "version 2\noptions rw ostree=/ostree/boot.1/d/k/0\n").unwrap();
        fs::write(dir.join("ostree-1.conf"), "version 1\noptions rw ostree=/ostree/boot.1/d/k/1\n").unwrap();
        let found = by_entries(&dir, &sysroot, &old, "");
        assert_eq!(found, Some(Some(Deployment::Ostree(fs::canonicalize(&new).unwrap()))));
        assert_eq!(by_entries(&dir, &sysroot, &new, ""), Some(None), "running");

        let cfs = "options rw composefs.digest=v1-sha512-12:c0ffee\n";
        fs::write(dir.join("ostree-2.conf"), format!("version 3\n{cfs}")).unwrap();
        let running = "root=x composefs.digest=v1-sha512-12:0ld";
        assert_eq!(by_entries(&dir, &sysroot, &old, running), Some(Some(Deployment::Composefs("c0ffee".into()))));
        assert_eq!(by_entries(&dir, &sysroot, &old, "composefs=c0ffee"), Some(None));
        assert_eq!(by_entries(&t.join("none"), &sysroot, &old, running), None);
        fs::remove_dir_all(&t).unwrap();
    }
}
