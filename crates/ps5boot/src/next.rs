//! The deployment the next boot starts, when it is not the running one (`bootc upgrade` staged one, or a
//! rollback is queued): a warm reboot kexecs its kernel and stage-1, so the menu is the new image's. And the
//! one booted before this one, whose boot files the FAT may still have.
use psboot::log;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MNT: &str = "/run/ps5boot-next";

#[derive(Debug, PartialEq)]
pub enum Deployment {
    /// Its checkout, under /sysroot.
    Ostree(PathBuf),
    /// Its EROFS image's digest, in /sysroot/composefs.
    Composefs(String),
}

/// From `bootc status --json`.
fn pick(status: &Value) -> Option<Deployment> {
    let s = &status["status"];
    if s["rollbackQueued"].as_bool() == Some(true) {
        deployment(&s["rollback"])
    } else if s["staged"]["downloadOnly"].as_bool() != Some(true) {
        deployment(&s["staged"])
    } else {
        None
    }
}

fn deployment(entry: &Value) -> Option<Deployment> {
    let o = &entry["ostree"];
    if let (Some(root), Some(sum), Some(serial)) =
        (o["stateroot"].as_str(), o["checksum"].as_str(), o["deploySerial"].as_u64())
    {
        return Some(Deployment::Ostree(format!("/sysroot/ostree/deploy/{root}/deploy/{sum}.{serial}").into()));
    }
    let verity = entry["composefs"]["verity"].as_str()?;
    verity.bytes().all(|b| b.is_ascii_hexdigit()).then(|| Deployment::Composefs(verity.into()))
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

pub fn find() -> Option<Next> {
    open(pick(&status()?)?, "next")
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
    }
}
