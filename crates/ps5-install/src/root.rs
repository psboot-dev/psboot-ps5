//! The root file system: ext4 on ostree from the disk image, the others through the runtime's method.
use crate::auto::{Step, cancel_point};
use crate::config::config;
use crate::{Dev, Res, confirm, log, out, run, runtime, with_mounted};
use ps5_platform::backend::Backend;
use ps5_platform::filesystem::{EXT4, Filesystem, is_disk_image};
use ps5_platform::replace;
use ps5_platform::root::{PENDING, PSBOOT_EFI, USB_ROOT};
use ps5_registry::{Image, disk, find_layer, partition, write_partition};
use psboot_bootc_layout::Bootc;
use psboot_core::bls::Layout;
use std::fs;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// The root to make: its file system, label and bootc backend, and the runtime that makes it when the disk image
/// does not.
pub struct Root {
    pub fs: &'static Filesystem,
    pub label: String,
    pub backend: Backend,
    pub runtime: Option<String>,
}

impl Root {
    pub fn new(fs: &'static Filesystem, label: &str, backend: Backend, runtime: Option<String>) -> Res<Root> {
        fs.check_label(label)?;
        let runtime = runtime.or_else(|| config().runtime.clone());
        Ok(Root { fs, label: label.into(), backend, runtime })
    }

    /// From settings, where empty means the default.
    pub fn parse(fs: &str, label: &str, backend: &str, runtime: Option<String>) -> Res<Root> {
        let fs = if fs.is_empty() { &EXT4 } else { Filesystem::named(fs)? };
        let backend = if backend.is_empty() { Backend::default() } else { backend.parse()? };
        Root::new(fs, label, backend, runtime)
    }

    pub fn via_runtime(&self) -> bool {
        !is_disk_image(self.fs, self.backend)
    }
}

/// The runtime, where the registry has it.
pub fn find_runtime(r: &Root) -> Res {
    let runtime = r.runtime.as_deref().ok_or("no runtime named (runtime= in the settings)")?;
    find_layer(runtime)?;
    log(&format!("{runtime}: there"));
    Ok(())
}

/// image's root on part as root says: ext4 on ostree from the disk image, the
/// others through the runtime, which formats esp first when given. then runs
/// with the installed tree mounted (see [`image_root`]).
pub fn write_root(
    image: &str,
    part: &str,
    p: Dev,
    root: &Root,
    esp: Option<&str>,
    yes: bool,
    then: impl FnOnce(&Path) -> Res,
) -> Res {
    let label = root.label.as_str();
    let _step = Step::start("writing the image")?;
    if root.via_runtime() {
        let (fs, backend) = (root.fs.name, root.backend.name());
        log(&format!("installs {image} as {fs} on {backend} to {part} ({} MiB)", p.size >> 20));
        let what = esp.map_or(part.to_string(), |e| format!("{part} and {e}"));
        confirm(yes, &format!("This erases {what}."))?;
        drop(p);
        return runtime::install(image, part, esp, root, then);
    }
    let blob = find_layer(&disk(image)?)?;
    log(&format!("installs {image} ({} MiB download) to {part} ({} MiB)", blob.size >> 20, p.size >> 20));
    confirm(yes, &format!("This erases {part}."))?;
    let mut img = Image::new(&blob);
    let mut first = vec![0; 1 << 20];
    img.read_exact(&mut first).map_err(|e| format!("download: {e}"))?;
    let (start, size) = partition(&first, USB_ROOT)?;
    if size > p.size {
        return Err(format!("the image's root ({} MiB) does not fit into {part}", size >> 20));
    }
    // Until the download is in and checked: no file system, and the payload's mark, with which a run that was cut
    // short starts again.
    let mut empty = PENDING.to_vec();
    empty.resize(size.min(1 << 20) as usize, 0);
    p.f.write_all_at(&empty, 0).map_err(|e| format!("{part}: {e}"))?;
    let head = write_partition(&mut img, start, size, &p.f, part)?;
    cancel_point()?;
    p.f.write_all_at(&head, 0).and_then(|_| p.f.sync_all()).map_err(|e| format!("{part}: {e}"))?;
    drop(p);

    log(&format!("root written; new UUID, label {label}, grow to the partition"));
    run("e2fsck", &["-f", "-y", part], 1)?;
    // The USB drive's root is a copy of the same image: same UUID, same label.
    run("tune2fs", &["-U", "random", "-L", label, part], 0)?;
    run("resize2fs", &[part], 0)?;
    // ostree copies the current entry's arguments into new deployments, so the label stays.
    with_mounted(part, |m| fix_entries(&m.join("boot/loader/entries"), label).and_then(|_| then(m)))?;
    unsafe { libc::sync() };
    Ok(())
}

/// Where the image's /usr is: an ostree root's one deployment, else dir itself.
pub fn image_root(dir: &Path) -> Res<PathBuf> {
    if !dir.join("ostree").is_dir() {
        return Ok(dir.to_path_buf());
    }
    Bootc.trees(dir).into_iter().find(|p| p.is_dir()).ok_or_else(|| "no deployment in the new root".into())
}

/// The psboot.efi the image ships, in the deployment under dir.
pub fn image_psboot(dir: &Path) -> Res<PathBuf> {
    let efi = image_root(dir)?.join(PSBOOT_EFI);
    if !efi.is_file() {
        return Err(format!("{}: the image has no psboot ({PSBOOT_EFI})", efi.display()));
    }
    Ok(efi)
}

fn fix_entries(dir: &Path, label: &str) -> Res {
    let err = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut n = 0;
    for e in fs::read_dir(dir).map_err(err)? {
        let p = e.map_err(err)?.path();
        if p.extension().is_none_or(|x| x != "conf") {
            continue;
        }
        let text = fs::read_to_string(&p).map_err(err)?;
        let fixed: String = text
            .lines()
            .map(|l| match l.strip_prefix("options ") {
                Some(o) => {
                    let args: Vec<String> = o
                        .split_whitespace()
                        .map(|a| if a.starts_with("root=") { format!("root=LABEL={label}") } else { a.to_string() })
                        .collect();
                    let l = format!("options {}", args.join(" "));
                    out(&l);
                    l + "\n"
                }
                None => format!("{l}\n"),
            })
            .collect();
        replace(&p, fixed.as_bytes()).map_err(err)?;
        n += 1;
    }
    if n == 0 {
        return Err(format!("no boot entries in {}", dir.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// image_root as it was before psboot-bootc-layout listed the deployments.
    fn old_image_root(dir: &Path) -> Option<PathBuf> {
        if !dir.join("ostree").is_dir() {
            return Some(dir.to_path_buf());
        }
        fs::read_dir(dir.join("ostree/deploy"))
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|os| fs::read_dir(os.path().join("deploy")).into_iter().flatten().flatten())
            .map(|d| d.path())
            .find(|p| p.is_dir())
    }

    #[test]
    fn image_root_as_before() {
        let t = std::env::temp_dir().join(format!("ps5-install-image-root-{}", std::process::id()));
        let same = |want: Option<PathBuf>| {
            assert_eq!(image_root(&t).ok(), old_image_root(&t));
            assert_eq!(image_root(&t).ok(), want);
        };
        fs::create_dir_all(&t).unwrap();
        same(Some(t.clone()));
        fs::create_dir_all(t.join("ostree/deploy/default/deploy")).unwrap();
        same(None);
        fs::write(t.join("ostree/deploy/default/deploy/ab.0.origin"), "").unwrap();
        same(None);
        fs::create_dir_all(t.join("ostree/deploy/default/deploy/ab.0")).unwrap();
        same(Some(t.join("ostree/deploy/default/deploy/ab.0")));
        fs::remove_dir_all(&t).unwrap();
    }
}
