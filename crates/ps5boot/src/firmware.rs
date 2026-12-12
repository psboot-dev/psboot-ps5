//! What the loader put into the initramfs, kept in the deployment's /var:
//! Linux cannot read /data. The Viola GPU firmware goes on to amdgpu too.
use ps5_platform::pci;
use ps5_platform::root::PSBOOT_EFI;
use psboot::disk::{mount_at, node, remount_rw_at, umount};
use psboot::{Boot, Plugin, log};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const VIOLA: [&str; 8] = ["ce", "me", "mec", "mec2", "pfp", "rlc", "sdma", "sdma1"];
const IW620: &str = "nxp/pcieuartiw620_combo_v1.bin";

/// Where the root is mounted when the entries came from another file system (composefs: the ESP).
const ROOT: &str = "/run/ps5boot-root";
const ROOT_C: &std::ffi::CStr = c"/run/ps5boot-root";
const BT_SYNC: &str = "/ps5-bt-sync.json";
pub const KEPT_CONNECTION: &str = "lib/ps5boot/connection.json";

/// The deployment's /var: in ostree's tree, or in composefs' state on the root, which `root=` names.
/// Found once per boot: the plugins that keep files share it.
pub fn var(options: &[String]) -> Option<PathBuf> {
    static VAR: OnceLock<Option<PathBuf>> = OnceLock::new();
    VAR.get_or_init(|| find_var(options)).clone()
}

/// Only an ostree deployment, which `ostree=` links to, has stage-1. composefs' is in an
/// EROFS image, not looked into.
fn find_var(options: &[String]) -> Option<PathBuf> {
    if let Some(o) = options.iter().find_map(|a| a.strip_prefix("ostree=/")).filter(|o| o.starts_with("ostree/boot.")) {
        let s = o.split('/').nth(2)?;
        let ours = Path::new(psboot::MNT).join(o).join(PSBOOT_EFI).is_file();
        return Some(Path::new(psboot::MNT).join("ostree/deploy").join(s).join("var")).filter(|v| ours && v.is_dir());
    }
    if !composefs(options) {
        return None;
    }
    let state = |root: &Path| Some(root.join("state/os/default/var")).filter(|v| v.is_dir());
    state(Path::new(psboot::MNT)).or_else(|| {
        let dev = options.iter().find_map(|a| a.strip_prefix("root=")).and_then(node)?;
        fs::create_dir_all(ROOT).ok()?;
        mount_at(&dev, ROOT, 0).map_err(|e| log!("{}: {e}", dev.display())).ok()?;
        state(Path::new(ROOT))
    })
}

/// An entry of bootc's composefs backend.
pub fn composefs(options: &[String]) -> bool {
    options.iter().any(|a| a.starts_with("composefs=") || a.starts_with("composefs.digest="))
}

/// `v` writable: /mnt is mounted read-only, the root on its own read-write.
fn writable(v: &Path) -> bool {
    !v.starts_with(psboot::MNT) || remount_rw_at(c"/mnt")
}

/// dir, symlinks resolved, is in var: the OS's users can put symlinks in /var.
fn inside(var: &Path, dir: &Path) -> io::Result<()> {
    let existing = dir.ancestors().find(|d| d.exists()).unwrap_or(dir);
    match fs::canonicalize(existing)?.starts_with(fs::canonicalize(var)?) {
        true => Ok(()),
        false => Err(io::Error::other(format!("{} is not in {}", dir.display(), var.display()))),
    }
}

/// from to the file to under var, neither through a symlink nor out of var.
fn copy(var: &Path, from: &Path, to: &Path, mode: u32) -> io::Result<()> {
    let dir = to.parent().unwrap();
    inside(var, dir)?;
    fs::create_dir_all(dir)?;
    inside(var, dir)?;
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true).mode(mode).custom_flags(libc::O_NOFOLLOW);
    let mut out = o.open(to)?;
    io::copy(&mut File::open(from)?, &mut out)?;
    out.set_permissions(fs::Permissions::from_mode(mode))?;
    out.sync_all()?;
    File::open(to.parent().unwrap())?.sync_all()
}

pub fn same(a: &Path, b: &Path) -> bool {
    matches!((fs::read(a), fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

pub fn keep(var: Option<&Path>, what: &str, from: &Path, to: &str, mode: u32) {
    let ok = var.is_some_and(|v| writable(v) && copy(v, from, &v.join(to), mode).is_ok());
    log!("{} {what} in /var", if ok { "kept" } else { "could not keep" });
}

fn is_pro() -> bool {
    let dir = std::env::var("PS5BOOT_PCI").unwrap_or_else(|_| pci::DEVICES.into());
    pci::find(dir, |d| pci::is(d, pci::AMD, &pci::VIOLA)).is_some()
}

fn has_viola(dir: &Path, like: Option<&Path>) -> bool {
    VIOLA.iter().all(|n| {
        let f = dir.join(format!("viola_{n}.bin"));
        f.metadata().is_ok_and(|m| m.len() > 0) && like.is_none_or(|l| same(&f, &l.join(format!("viola_{n}.bin"))))
    })
}

fn viola_initrd(fw: &Path, initrd: &Path, out: &Path) -> io::Result<()> {
    let mut items = vec![];
    for d in ["usr", "usr/lib", "usr/lib/firmware", "usr/lib/firmware/amdgpu"] {
        items.push((cpio::newc::Builder::new(d).mode(0o040755), io::Cursor::new(vec![])));
    }
    for n in VIOLA {
        let name = format!("viola_{n}.bin");
        let b = cpio::newc::Builder::new(&format!("usr/lib/firmware/amdgpu/{name}")).mode(0o100644);
        items.push((b, io::Cursor::new(fs::read(fw.join(name))?)));
    }
    let mut f = cpio::write_cpio(items.into_iter(), File::create(out)?)?;
    let len = f.metadata()?.len() as usize;
    f.write_all(&vec![0; (512 - len % 512) % 512])?;
    io::copy(&mut File::open(initrd)?, &mut f)?;
    Ok(())
}

/// On a PS5 Pro, the initrd with the Viola GPU firmware in front: amdgpu loads it
/// from the initramfs. /var keeps a copy for warm reboots.
pub fn viola(var: Option<&Path>, initrd: &Path) -> Option<PathBuf> {
    if !is_pro() {
        return None;
    }
    let fw = Path::new("/lib/firmware/amdgpu");
    let kept = var.map(|v| (v, v.join("lib/ps5boot/firmware/amdgpu")));
    let src = if has_viola(fw, None) {
        if let Some((v, k)) = kept.as_ref().filter(|(_, k)| !has_viola(k, Some(fw))) {
            let ok = writable(k)
                && VIOLA.iter().all(|n| {
                    copy(v, &fw.join(format!("viola_{n}.bin")), &k.join(format!("viola_{n}.bin")), 0o644).is_ok()
                });
            log!("{} the Viola GPU firmware in /var", if ok { "kept" } else { "could not keep" });
        }
        Some(fw.to_path_buf())
    } else {
        kept.map(|(_, k)| k).filter(|k| has_viola(k, None))
    };
    let Some(fw) = src else {
        log!("PS5 Pro without the Viola GPU firmware; amdgpu uses the Cyan Skillfish one");
        return None;
    };
    match viola_initrd(&fw, initrd, Path::new("/initrd.img")) {
        Ok(()) => {
            log!("passing the Viola GPU firmware to amdgpu");
            Some("/initrd.img".into())
        }
        Err(e) => {
            log!("could not pass the Viola GPU firmware to amdgpu: {e}");
            None
        }
    }
}

pub fn keep_wifi(var: Option<&Path>) {
    let iw = Path::new("/lib/firmware").join(IW620);
    let to = format!("lib/ps5boot/firmware/{IW620}");
    if iw.metadata().is_ok_and(|m| m.len() > 0) && var.is_some_and(|v| !same(&iw, &v.join(&to))) {
        keep(var, "the Wi-Fi firmware", &iw, &to, 0o644);
    }
}

/// Keeps what the loader handed over in /var, last of the plugins that keep files: it unmounts the root it
/// mounted for them. kexec unmounts only /mnt.
pub struct Handed;

impl Plugin for Handed {
    fn name(&self) -> &'static str {
        "ps5-handed"
    }

    fn prepare(&self, b: &mut Boot) {
        let var = var(&b.options);
        let var = var.as_deref();
        if Path::new(BT_SYNC).exists() {
            keep(var, "the Bluetooth pairings", Path::new(BT_SYNC), "lib/ps5boot/ps5-bt-sync.json", 0o600);
            let _ = fs::remove_file(BT_SYNC);
        }
        let handed = Path::new("/").join(ps5_platform::root::CONNECTION);
        if handed.exists() && var.is_some_and(|v| !same(&handed, &v.join(KEPT_CONNECTION))) {
            keep(var, "the PS5 OS's pairings and Wi-Fi networks", &handed, KEPT_CONNECTION, 0o600);
        }
        if let Some(i) = viola(var, &b.initrd) {
            b.initrd = i;
        }
        keep_wifi(var);
        if var.is_some_and(|v| v.starts_with(ROOT)) {
            umount(ROOT_C);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn copy_stays_in_var() {
        let t = std::env::temp_dir().join(format!("ps5boot-copy-{}", std::process::id()));
        let (var, out) = (t.join("var"), t.join("out"));
        fs::create_dir_all(var.join("lib")).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(t.join("from"), "x").unwrap();
        let from = t.join("from");
        copy(&var, &from, &var.join("lib/ps5boot/a/kept"), 0o600).unwrap();
        assert_eq!(fs::read_to_string(var.join("lib/ps5boot/a/kept")).unwrap(), "x");
        fs::set_permissions(var.join("lib/ps5boot/a/kept"), fs::Permissions::from_mode(0o644)).unwrap();
        copy(&var, &from, &var.join("lib/ps5boot/a/kept"), 0o600).unwrap();
        let mode = fs::metadata(var.join("lib/ps5boot/a/kept")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "an existing file readable by all");
        symlink(&out, var.join("lib/out")).unwrap();
        assert!(copy(&var, &from, &var.join("lib/out/new/kept"), 0o600).is_err());
        assert!(!out.join("new").exists());
        symlink(out.join("target"), var.join("lib/link")).unwrap();
        assert!(copy(&var, &from, &var.join("lib/link"), 0o600).is_err());
        assert!(!out.join("target").exists());
        fs::remove_dir_all(&t).unwrap();
    }
}
