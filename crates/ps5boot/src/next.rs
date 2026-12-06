//! The deployment the next boot starts, when it is not the running one (`bootc upgrade` staged one, or a
//! rollback is queued): a warm reboot kexecs its kernel and stage-1, so the menu is the new image's.
use ps5_bootc_common::bls;
use psboot::log;
use psboot_core::bls::Root;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const MNT: &str = "/run/ps5boot-next";
const DEPLOY: &str = "/sysroot/ostree/deploy";
const IMAGES: &str = "/sysroot/composefs/images";

#[derive(Debug, PartialEq)]
pub enum Deployment {
    /// Its checkout, under /sysroot.
    Ostree(PathBuf),
    /// Its EROFS image's digest, in /sysroot/composefs.
    Composefs(String),
}

impl Deployment {
    /// Its name in ps5boot's state: `<stateroot>/<checksum>.<serial>`, or the digest.
    pub fn id(&self) -> Option<String> {
        match self {
            Deployment::Ostree(p) => {
                let name = |p: &Path| p.file_name()?.to_str().map(String::from);
                Some(format!("{}/{}", name(p.parent()?.parent()?)?, name(p)?))
            }
            Deployment::Composefs(v) => Some(v.clone()),
        }
    }

    pub fn named(id: &str) -> Option<Deployment> {
        match id.split_once('/') {
            Some((stateroot, name)) => ostree(stateroot, name),
            None => composefs(id),
        }
    }

    pub fn there(&self) -> bool {
        match self {
            Deployment::Ostree(p) => p.is_dir(),
            Deployment::Composefs(v) => Path::new(IMAGES).join(v).is_file(),
        }
    }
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

/// What the default entry on the root `top` boots, in psboot's order, and whether that is the running deployment
/// (its root is `root`, its command line `cmdline`). None with no entry of a deployment to go by.
fn by_entries(top: &Path, sysroot: &Path, root: &Path, cmdline: &str) -> Option<(Deployment, bool)> {
    let options = Root(top).entries().first()?.1.options.join(" ");
    let d = match bls::Deployment::of(&options)? {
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
    Some((d, running))
}

/// [`by_entries`] of this system: bootc's entries are in ostree's /boot, or on composefs' ESP mounted there. An
/// ostree root may be a composefs mount, not the checkout itself: bootc status then says which one is booted.
pub fn default_entry() -> Option<(Deployment, bool)> {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let (d, running) = by_entries(Path::new("/"), Path::new("/sysroot"), Path::new("/"), &cmdline)?;
    let booted = || status().and_then(|s| deployment(&s["status"]["booted"]));
    let running = running || matches!(d, Deployment::Ostree(_)) && booted().as_ref() == Some(&d);
    Some((d, running))
}

fn composefs(verity: &str) -> Option<Deployment> {
    let hex = !verity.is_empty() && verity.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then(|| Deployment::Composefs(verity.into()))
}

/// A stateroot's deployment `<checksum>.<serial>`; None when a name would lead elsewhere.
fn ostree(stateroot: &str, name: &str) -> Option<Deployment> {
    let plain = |s: &str| !s.is_empty() && !s.starts_with('.') && !s.contains('/');
    let (sum, serial) = name.rsplit_once('.')?;
    let ok = plain(stateroot) && composefs(sum).is_some() && serial.parse::<u32>().is_ok();
    ok.then(|| Deployment::Ostree(Path::new(DEPLOY).join(stateroot).join("deploy").join(name)))
}

fn deployment(entry: &Value) -> Option<Deployment> {
    let o = &entry["ostree"];
    if let (Some(root), Some(sum), Some(serial)) =
        (o["stateroot"].as_str(), o["checksum"].as_str(), o["deploySerial"].as_u64())
    {
        return ostree(root, &format!("{sum}.{serial}"));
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
    let d = match default_entry() {
        Some((_, true)) => return None,
        Some((d, false)) => d,
        None => pick(&status()?)?,
    };
    open(d, "next")
}

/// bootc's rollback slot: the first deployment that is neither booted nor staged, so the one before this one
/// only while this one is the default.
pub fn rollback() -> Option<Next> {
    open(deployment(&status()?["status"]["rollback"])?, "previous")
}

fn status() -> Option<Value> {
    let out = Command::new("bootc").args(["status", "--json"]).output().ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

pub fn open(deployment: Deployment, name: &str) -> Option<Next> {
    match &deployment {
        Deployment::Ostree(root) => {
            let root = root.clone();
            root.is_dir().then_some(Next { deployment, root, mounts: vec![] })
        }
        Deployment::Composefs(d) => {
            let image = format!("{IMAGES}/{d}");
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
        for (root, sum) in [("../..", "ab12"), ("default", "../../../etc"), ("", "ab12"), ("a/b", "ab12")] {
            let o = json!({"ostree": {"stateroot": root, "checksum": sum, "deploySerial": 0}});
            assert_eq!(pick(&json!({"status": {"staged": o}})), None, "{root} {sum}");
        }
        assert_eq!(pick(&json!({"status": {"booted": cfs}})), None);
        let s =
            json!({"status": {"staged": cfs, "rollback": {"composefs": {"verity": "0ld"}}, "rollbackQueued": true}});
        assert_eq!(pick(&s), Some(Deployment::Composefs("c0ffee".into())), "finalized");
        for id in ["default/ab12.0", "c0ffee"] {
            assert_eq!(Deployment::named(id).and_then(|d| d.id()).as_deref(), Some(id));
        }
        assert_eq!(Deployment::named("../ab12.0"), None);
    }

    #[test]
    fn default_entry() {
        let t = std::env::temp_dir().join(format!("ps5boot-next-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        let (dir, sysroot) = (t.join("boot/loader/entries"), t.join("sysroot"));
        let (old, new) = (sysroot.join("ostree/deploy/d/deploy/a.0"), sysroot.join("ostree/deploy/d/deploy/b.0"));
        for d in [&dir, &old, &new] {
            fs::create_dir_all(d).unwrap();
        }
        fs::create_dir_all(sysroot.join("ostree/boot.1/d/k")).unwrap();
        std::os::unix::fs::symlink("../../../deploy/d/deploy/b.0", sysroot.join("ostree/boot.1/d/k/0")).unwrap();
        let entry = |name: &str, text: &str| fs::write(dir.join(name), format!("linux /vmlinuz\n{text}")).unwrap();
        entry("ostree-2.conf", "version 2\noptions rw ostree=/ostree/boot.1/d/k/0\n");
        entry("ostree-1.conf", "version 1\noptions rw ostree=/ostree/boot.1/d/k/1\n");
        let new = Deployment::Ostree(fs::canonicalize(&new).unwrap());
        assert_eq!(by_entries(&t, &sysroot, &old, ""), Some((new, false)));
        assert!(by_entries(&t, &sysroot, &sysroot.join("ostree/deploy/d/deploy/b.0"), "").unwrap().1, "running");
        entry("ostree-2+0-3.conf", "version 2\noptions rw composefs=bad\n");
        fs::remove_file(dir.join("ostree-2.conf")).unwrap();
        assert_eq!(by_entries(&t, &sysroot, &old, ""), None, "no tries left: last, and ostree-1's link leads nowhere");
        fs::remove_file(dir.join("ostree-2+0-3.conf")).unwrap();

        entry("ostree-2.conf", "version 3\noptions rw composefs.digest=v1-sha512-12:c0ffee\n");
        let cfs = Deployment::Composefs("c0ffee".into());
        let running = "root=x composefs.digest=v1-sha512-12:0ld";
        assert_eq!(by_entries(&t, &sysroot, &old, running), Some((cfs, false)));
        assert!(by_entries(&t, &sysroot, &old, "composefs=c0ffee").unwrap().1);
        assert_eq!(by_entries(&t.join("none"), &sysroot, &old, running), None);
        fs::remove_dir_all(&t).unwrap();
    }
}
