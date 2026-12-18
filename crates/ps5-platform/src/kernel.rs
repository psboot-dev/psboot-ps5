//! The platform kernel (README): what an image without a PS5 kernel boots, from a bundle in its root's /var.
use crate::root::PSBOOT_EFI;
use std::fs;
use std::path::{Path, PathBuf};

/// The bundle, in the root's /var.
pub const BUNDLE: &str = "lib/psboot-ps5/kernel";
/// Its files, as the platform artifact names them (kernel/platform-bundle.sh).
pub const FILES: [&str; 4] = ["vmlinuz", "platform.img", "cmdline", "release"];

/// Whether the tree of an image boots a PS5 kernel: its modules' config says CONFIG_X86_PS5, or it is an image
/// list's with psboot-ps5's boot files. None when that cannot be told.
pub fn has_ps5_kernel(tree: &Path) -> Option<bool> {
    if !tree.is_dir() {
        return None;
    }
    if tree.join(PSBOOT_EFI).is_file() {
        return Some(true);
    }
    let kernels = fs::read_dir(tree.join("usr/lib/modules")).ok()?;
    let ps5 = |d: &fs::DirEntry| {
        fs::read_to_string(d.path().join("config")).is_ok_and(|c| c.lines().any(|l| l == "CONFIG_X86_PS5=y"))
    };
    Some(kernels.flatten().any(|d| ps5(&d)))
}

/// The /var of the root mounted on `root`: an ostree install's (its one stateroot), a composefs install's, else
/// the root's own.
pub fn root_var(root: &Path) -> Result<PathBuf, String> {
    let deploy = root.join("ostree/deploy");
    if deploy.is_dir() {
        let states: Vec<PathBuf> = fs::read_dir(&deploy)
            .map_err(|e| format!("{}: {e}", deploy.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join("var").is_dir())
            .collect();
        return match &states[..] {
            [one] => Ok(one.join("var")),
            _ => Err(format!("{}: not one stateroot with a /var", deploy.display())),
        };
    }
    let composefs = root.join("state/os/default/var");
    if root.join("composefs").is_dir() || composefs.is_dir() {
        return Ok(composefs);
    }
    Ok(root.join("var"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ps5-platform-kernel-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_tree_shows_its_kernel() {
        let t = dir("tree");
        assert_eq!(has_ps5_kernel(&t.join("gone")), None);
        let (stock, ps5, ours) = (t.join("stock"), t.join("ps5"), t.join("ours"));
        for (tree, kver, config) in
            [(&stock, "7.3.8-300.fc45.x86_64", "CONFIG_X86=y\n"), (&ps5, "7.3.3", "CONFIG_X86_PS5=y\n")]
        {
            fs::create_dir_all(tree.join("usr/lib/modules").join(kver)).unwrap();
            fs::write(tree.join("usr/lib/modules").join(kver).join("config"), config).unwrap();
        }
        fs::create_dir_all(ours.join(PSBOOT_EFI).parent().unwrap()).unwrap();
        fs::write(ours.join(PSBOOT_EFI), "").unwrap();
        assert_eq!(has_ps5_kernel(&stock), Some(false));
        assert_eq!(has_ps5_kernel(&ps5), Some(true));
        assert_eq!(has_ps5_kernel(&ours), Some(true));
        fs::create_dir_all(t.join("bare/usr")).unwrap();
        assert_eq!(has_ps5_kernel(&t.join("bare")), None);
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn the_var_of_each_root() {
        let t = dir("var");
        let (ostree, composefs, plain) = (t.join("ostree-root"), t.join("composefs-root"), t.join("plain"));
        fs::create_dir_all(ostree.join("ostree/deploy/default/var")).unwrap();
        fs::create_dir_all(ostree.join("ostree/deploy/default/deploy")).unwrap();
        fs::create_dir_all(composefs.join("composefs")).unwrap();
        fs::create_dir_all(plain.join("var")).unwrap();
        assert_eq!(root_var(&ostree), Ok(ostree.join("ostree/deploy/default/var")));
        assert_eq!(root_var(&composefs), Ok(composefs.join("state/os/default/var")));
        assert_eq!(root_var(&plain), Ok(plain.join("var")));
        fs::create_dir_all(ostree.join("ostree/deploy/other/var")).unwrap();
        assert!(root_var(&ostree).is_err());
        fs::remove_dir_all(&t).unwrap();
    }
}
