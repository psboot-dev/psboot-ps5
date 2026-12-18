//! The platform kernel's bundle (README) in a root's /var: `ps5-install platform`, which the OS's timer runs on
//! the platform kernel, and an install of an image without a PS5 kernel.
use ps5_platform::kernel::{BUNDLE, FILES, has_ps5_kernel, root_var};
use psboot_install::root::image_root;
use psboot_install::{Res, log};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Beside the bundle's files: the layers they came from, which a newer artifact changes, and that artifact.
const DIGESTS: &str = "digests";
const IMAGE: &str = "image";

/// The artifact: PSBOOT_PS5_PLATFORM, else the one a bundle in `var` came from, else the one this repository's CI
/// pushes from main.
pub fn image(var: Option<&Path>) -> String {
    let env = std::env::var("PSBOOT_PS5_PLATFORM").ok().filter(|i| !i.is_empty());
    let kept = || fs::read_to_string(var?.join(BUNDLE).join(IMAGE)).ok().map(|i| i.trim().to_string());
    env.or_else(kept).filter(|i| !i.is_empty()).unwrap_or_else(|| default_image(env!("CARGO_PKG_REPOSITORY")))
}

fn default_image(repository: &str) -> String {
    let owner = repository.trim_end_matches('/').rsplit('/').nth(1).unwrap_or_default();
    format!("ghcr.io/{}/psboot-ps5-platform:latest", owner.to_lowercase())
}

/// `ps5-install platform [ROOT]`: the bundle in the /var of ROOT (an install's root, mounted), else of this system.
pub fn command(root: Option<&str>) -> Res {
    let var = match root {
        Some(r) => root_var(Path::new(r))?,
        None => PathBuf::from("/var"),
    };
    fetch(&image(Some(&var)), &var).map(drop)
}

/// After an install: the bundle in the root's /var when the image in `tree` (the method's, as the root on /target
/// beside it) has no PS5 kernel.
pub fn for_install(tree: &Path) -> Res {
    if has_ps5_kernel(&image_root(tree)?) != Some(false) {
        return Ok(());
    }
    let image = image(None);
    let target = tree.parent().map(|p| p.join("target")).ok_or("the installed tree has no parent")?;
    log(&format!("the image has no PS5 kernel: the platform kernel from {image}"));
    fetch(&image, &root_var(&target)?)
        .map(drop)
        .map_err(|e| format!("the platform kernel, which the image needs on the PS5: {e}"))
}

/// image's files into var's bundle, unless it has them already: written beside it, then swapped in whole. Whether
/// they were new.
pub fn fetch(image: &str, var: &Path) -> Res<bool> {
    let dir = var.join(BUNDLE);
    let digests = psboot_registry::digests(image)?;
    if fs::read_to_string(dir.join(DIGESTS)).is_ok_and(|d| d.trim() == digests)
        && FILES.iter().all(|f| dir.join(f).is_file())
    {
        log(&format!("{}: the platform kernel from {image} is current", dir.display()));
        return Ok(false);
    }
    let files = psboot_registry::files(image, &FILES)?;
    if let Some(f) = FILES.iter().find(|f| !files.iter().any(|(n, _)| n == *f)) {
        return Err(format!("{image} has no {f}"));
    }
    let new = dir.with_file_name("kernel.new");
    let at = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let _ = fs::remove_dir_all(&new);
    fs::create_dir_all(&new).map_err(|e| at(&new, e))?;
    let (digests, named) = (format!("{digests}\n"), format!("{image}\n"));
    let kept = [(DIGESTS, digests.as_bytes()), (IMAGE, named.as_bytes())];
    for (name, data) in files.iter().map(|(n, d)| (n.as_str(), d.as_slice())).chain(kept) {
        let p = new.join(name);
        File::create(&p).and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all())).map_err(|e| at(&p, e))?;
    }
    File::open(&new).and_then(|d| d.sync_all()).map_err(|e| at(&new, e))?;
    if dir.is_dir() {
        exchange(&new, &dir).map_err(|e| at(&dir, e))?;
        fs::remove_dir_all(&new).map_err(|e| at(&new, e))?;
    } else {
        fs::rename(&new, &dir).map_err(|e| at(&dir, e))?;
    }
    File::open(var.join(BUNDLE).parent().unwrap()).and_then(|d| d.sync_all()).map_err(|e| at(&dir, e))?;
    let release =
        files.iter().find(|(n, _)| n == "release").map(|(_, d)| String::from_utf8_lossy(d).trim().to_string());
    log(&format!("{}: the platform kernel {} from {image}", dir.display(), release.unwrap_or_default()));
    Ok(true)
}

/// Swaps two directories in one step (renameat2 RENAME_EXCHANGE): psboot finds the old bundle or the new one.
fn exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(std::io::Error::other);
    let (a, b) = (c(a)?, c(b)?);
    let r = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_artifact_is_the_repositorys_owners() {
        assert_eq!(
            default_image("https://github.com/psboot-dev/psboot-ps5"),
            "ghcr.io/psboot-dev/psboot-ps5-platform:latest"
        );
        assert_eq!(
            default_image("https://github.com/Someone/psboot-ps5/"),
            "ghcr.io/someone/psboot-ps5-platform:latest"
        );
    }

    #[test]
    fn directories_swap() {
        let t = std::env::temp_dir().join(format!("ps5-install-exchange-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        for (d, f) in [("a", "old"), ("b", "new")] {
            fs::create_dir_all(t.join(d)).unwrap();
            fs::write(t.join(d).join(f), "").unwrap();
        }
        exchange(&t.join("a"), &t.join("b")).unwrap();
        assert!(t.join("a/new").is_file() && t.join("b/old").is_file());
        fs::remove_dir_all(&t).unwrap();
    }
}
