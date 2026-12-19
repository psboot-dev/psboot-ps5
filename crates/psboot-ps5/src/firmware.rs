//! What the loader put into the initramfs, kept in the deployment's /var:
//! Linux cannot read /data. The Viola GPU firmware goes on to amdgpu too.
use ps5_platform::VIOLA_FIRMWARE;
use ps5_platform::pci;
use ps5_platform::root::PSBOOT_EFI;
use psboot::disk::{mount_at, node, remount_rw_at, umount};
use psboot::{Boot, Plugin, log};
use psboot_bootc_layout::Bootc;
use psboot_core::bls::Layout;
use psboot_core::cpio::{self, DIR, Entry, FILE};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const IW620: &str = "nxp/pcieuartiw620_combo_v1.bin";

/// Where the root is mounted when the entries came from another file system (composefs: the ESP).
const ROOT_C: &std::ffi::CStr = c"/run/psboot-ps5-root";
const ROOT: &str = crate::text(ROOT_C);
/// The handed pairings, which the image's ps5-bt-sync-stage1.service imports into BlueZ.
pub const KEPT_PAIRINGS: &str = "lib/psboot-ps5/ps5-bt-sync.json";
/// Made in /var by psboot-ps5's image (rootfs/usr/lib/tmpfiles.d/psboot-ps5.conf), which has the units that read
/// what stage-1 keeps: a composefs install's /var without it is not written.
const IMAGE_MARK: &str = "lib/psboot-ps5/stage1-keeps";
/// An older stage-1's copy of the handed connection.json, with the Wi-Fi passphrases.
const OLD_CONNECTION: &str = "lib/psboot-ps5/connection.json";

/// The deployment's /var ([`psboot_bootc_layout::var`]), on the root, or for composefs on the one `root=` names
/// when the entries came from the ESP. Found once per boot: the plugins that keep files share it.
pub fn var(options: &[String]) -> Option<PathBuf> {
    static VAR: OnceLock<Option<PathBuf>> = OnceLock::new();
    VAR.get_or_init(|| find_var(options).inspect(|v| crate::state::moved(v, || writable(v)))).clone()
}

fn find_var(options: &[String]) -> Option<PathBuf> {
    var_on(Path::new(psboot::MNT), options, || {
        let dev = options.iter().find_map(|a| a.strip_prefix("root=")).and_then(node)?;
        fs::create_dir_all(ROOT).ok()?;
        mount_at(&dev, ROOT, 0).map_err(|e| log!("{}: {e}", dev.display())).ok()?;
        Some(ROOT.into())
    })
}

/// On the root `top`, else composefs' on the one `root` mounts; only psboot-ps5's image's. An ostree deployment,
/// which `ostree=` names, has stage-1 in its tree; composefs' tree is in an EROFS image, not looked into, so its /var
/// has [`IMAGE_MARK`].
fn var_on(top: &Path, options: &[String], root: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    let var = psboot_bootc_layout::var(options)?;
    let args: Vec<&str> = options.iter().map(String::as_str).collect();
    if let Some(tree) = Bootc.tree(&args) {
        let ours = top.join(tree.trim_start_matches('/')).join(PSBOOT_EFI).is_file();
        return Some(top.join(var)).filter(|v| ours && v.is_dir());
    }
    let there = |r: &Path| Some(r.join(&var)).filter(|v| v.join(IMAGE_MARK).is_file());
    there(top).or_else(|| there(&root()?))
}

/// `v` writable: /mnt is mounted read-only, the root on its own read-write.
fn writable(v: &Path) -> bool {
    !v.starts_with(psboot::MNT) || remount_rw_at(psboot_core::MNT_C)
}

/// dir, symlinks resolved, is in var: the OS's users can put symlinks in /var.
pub fn inside(var: &Path, dir: &Path) -> io::Result<()> {
    let existing = dir.ancestors().find(|d| d.exists()).unwrap_or(dir);
    match fs::canonicalize(existing)?.starts_with(fs::canonicalize(var)?) {
        true => Ok(()),
        false => Err(io::Error::other(format!("{} is not in {}", dir.display(), var.display()))),
    }
}

/// from to the file to under var, neither through a symlink nor out of var. It goes through `<to>.new`: after a
/// power cut the old file or the new one is there.
fn copy(var: &Path, mut from: impl io::Read, to: &Path, mode: u32) -> io::Result<()> {
    let dir = to.parent().unwrap();
    inside(var, dir)?;
    fs::create_dir_all(dir)?;
    inside(var, dir)?;
    if fs::symlink_metadata(to).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(io::Error::from_raw_os_error(libc::ELOOP));
    }
    let mut new = to.as_os_str().to_owned();
    new.push(".new");
    let new = PathBuf::from(new);
    let _ = fs::remove_file(&new);
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true).mode(mode).custom_flags(libc::O_NOFOLLOW);
    let written = o.open(&new).and_then(|mut out| {
        io::copy(&mut from, &mut out)?;
        out.set_permissions(fs::Permissions::from_mode(mode))?;
        out.sync_all()
    });
    if let Err(e) = written.and_then(|()| fs::rename(&new, to)) {
        let _ = fs::remove_file(&new);
        return Err(e);
    }
    File::open(dir)?.sync_all()
}

pub fn same(a: &Path, b: &Path) -> bool {
    matches!((fs::read(a), fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

pub fn keep(var: Option<&Path>, what: &str, from: &Path, to: &str, mode: u32) {
    match File::open(from) {
        Ok(f) => keep_from(var, what, f, to, mode),
        Err(_) => log!("could not keep {what} in /var"),
    }
}

fn keep_from(var: Option<&Path>, what: &str, from: impl io::Read, to: &str, mode: u32) {
    let ok = var.is_some_and(|v| writable(v) && copy(v, from, &v.join(to), mode).is_ok());
    log!("{} {what} in /var", if ok { "kept" } else { "could not keep" });
}

fn is_pro() -> bool {
    let dir = crate::test_hook("PSBOOT_PS5_PCI").unwrap_or_else(|| pci::DEVICES.into());
    pci::find(dir, |d| pci::is(d, pci::AMD, &pci::VIOLA)).is_some()
}

fn has_viola(dir: &Path, like: Option<&Path>) -> bool {
    VIOLA_FIRMWARE.iter().all(|n| {
        let f = dir.join(format!("viola_{n}.bin"));
        f.metadata().is_ok_and(|m| m.len() > 0) && like.is_none_or(|l| same(&f, &l.join(format!("viola_{n}.bin"))))
    })
}

/// `entries` as a cpio archive, then `initrd`, as `out` (made with `mode`): the kernel unpacks both.
pub fn in_front<'a>(
    entries: impl IntoIterator<Item = Entry<'a>>,
    initrd: &Path,
    out: &Path,
    mode: u32,
) -> io::Result<()> {
    let archive = cpio::write(entries)?;
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(out)?;
    f.write_all(&archive)?;
    io::copy(&mut File::open(initrd)?, &mut f).map(drop)
}

fn viola_initrd(fw: &Path, initrd: &Path, out: &Path) -> io::Result<()> {
    let names: Vec<_> = VIOLA_FIRMWARE.iter().map(|n| format!("usr/lib/firmware/amdgpu/viola_{n}.bin")).collect();
    let data =
        VIOLA_FIRMWARE.iter().map(|n| fs::read(fw.join(format!("viola_{n}.bin")))).collect::<io::Result<Vec<_>>>()?;
    let dirs =
        ["usr", "usr/lib", "usr/lib/firmware", "usr/lib/firmware/amdgpu"].map(|d| Entry::new(d, DIR | 0o755, &[]));
    let files = names.iter().zip(&data).map(|(n, d)| Entry::new(n, FILE | 0o644, d));
    in_front(dirs.into_iter().chain(files), initrd, out, 0o644)
}

/// On a PS5 Pro, the initrd with the Viola GPU firmware in front: amdgpu loads it
/// from the initramfs. /var keeps a copy for warm reboots.
pub fn viola(var: Option<&Path>, initrd: &Path) -> Option<PathBuf> {
    if !is_pro() {
        return None;
    }
    let fw = Path::new("/lib/firmware/amdgpu");
    let kept = var.map(|v| (v, v.join("lib/psboot-ps5/firmware/amdgpu")));
    let src = if has_viola(fw, None) {
        if let Some((v, k)) = kept.as_ref().filter(|(_, k)| !has_viola(k, Some(fw))) {
            let ok = writable(k)
                && VIOLA_FIRMWARE.iter().all(|n| {
                    let name = format!("viola_{n}.bin");
                    File::open(fw.join(&name)).and_then(|f| copy(v, f, &k.join(&name), 0o644)).is_ok()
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
    let to = format!("lib/psboot-ps5/firmware/{IW620}");
    if iw.metadata().is_ok_and(|m| m.len() > 0) && var.is_some_and(|v| !same(&iw, &v.join(&to))) {
        keep(var, "the Wi-Fi firmware", &iw, &to, 0o644);
    }
}

/// ps5-bt-sync.json as ps5-linux-loader writes it, with a connection.json's pairings and never its Wi-Fi
/// networks; None without pairings.
pub fn bt_sync(connection: &[u8]) -> Option<Vec<u8>> {
    let j: serde_json::Value = serde_json::from_slice(connection).ok()?;
    let devices = j.get("devices")?.as_array().filter(|d| !d.is_empty())?;
    let v = serde_json::json!({ "version": 2, "adapter": null, "devices": devices, "skipped": 0 });
    let mut out = serde_json::to_vec(&v).ok()?;
    out.push(b'\n');
    Some(out)
}

/// Whether `kept` is a file only root reads that holds `data`.
fn kept_as(kept: &Path, data: &[u8]) -> bool {
    let private = fs::symlink_metadata(kept)
        .is_ok_and(|m| m.is_file() && m.len() == data.len() as u64 && m.permissions().mode() & 0o777 == 0o600);
    private && fs::read(kept).is_ok_and(|k| k == data)
}

/// The handed pairings in /var, for the OS and for warm reboots; the Wi-Fi networks stay in memory.
fn keep_pairings(var: Option<&Path>, handed: Option<&[u8]>) {
    if let Some(v) = var {
        forget_networks(v);
    }
    let Some(pairings) = handed.and_then(bt_sync) else { return };
    if !var.is_some_and(|v| kept_as(&v.join(KEPT_PAIRINGS), &pairings)) {
        keep_from(var, "the Bluetooth pairings", pairings.as_slice(), KEPT_PAIRINGS, 0o600);
    }
}

/// Removes the copy of connection.json an older stage-1 kept: it has the PS5 OS's Wi-Fi passphrases.
fn forget_networks(var: &Path) {
    let old = var.join(OLD_CONNECTION);
    if fs::symlink_metadata(&old).is_err() {
        return;
    }
    let ok = inside(var, old.parent().unwrap()).is_ok() && writable(var) && fs::remove_file(&old).is_ok();
    log!("{} the Wi-Fi networks an older stage-1 kept in /var", if ok { "removed" } else { "could not remove" });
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
        let handed = fs::read(Path::new("/").join(ps5_platform::root::CONNECTION)).ok();
        keep_pairings(var, handed.as_deref());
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
    fn var_found() {
        let t = std::env::temp_dir().join(format!("psboot-ps5-var-{}", std::process::id()));
        let (ostree, cfs, other) = (t.join("ostree"), t.join("cfs"), t.join("other"));
        for d in ["ostree/deploy/default/var", "ostree/deploy/fedora/var", "ostree/boot.1/fedora/cd/0"] {
            fs::create_dir_all(ostree.join(d)).unwrap();
        }
        let efi = ostree.join("ostree/boot.1/default/ab/0").join(PSBOOT_EFI);
        fs::create_dir_all(efi.parent().unwrap()).unwrap();
        fs::write(efi, "").unwrap();
        fs::create_dir_all(cfs.join("state/os/default/var/lib/psboot-ps5")).unwrap();
        fs::write(cfs.join("state/os/default/var").join(IMAGE_MARK), "").unwrap();
        fs::create_dir_all(other.join("state/os/default/var/lib/psboot-ps5")).unwrap();
        let cases = [
            "root=x ostree=/ostree/boot.1/default/ab/0 rw",
            "ostree=/ostree/boot.1/fedora/cd/0",
            "ostree=/ostree/boot.1/gone/ef/0",
            "ostree=/ostree/boot.1",
            "ostree=/elsewhere/x",
            "rw composefs=c0ffee",
            "composefs.digest=v1-sha512-12:c0ffee",
            "root=x rw",
            "",
        ];
        let mut found = vec![];
        for (name, top) in [("ostree", &ostree), ("cfs", &cfs), ("none", &other.join("none"))] {
            for (with, root) in [("other", Some(other.clone())), ("cfs", Some(cfs.clone())), ("-", None)] {
                for (i, c) in cases.iter().enumerate() {
                    let o: Vec<String> = c.split_whitespace().map(String::from).collect();
                    found.extend(var_on(top, &o, || root.clone()).map(|v| (name, with, i, v)));
                }
            }
        }
        let ours = ostree.join("ostree/deploy/default/var");
        let state = |r: &Path| r.join("state/os/default/var");
        // Not other's: its /var has no IMAGE_MARK.
        let want = [
            ("ostree", "other", 0, ours.clone()),
            ("ostree", "cfs", 0, ours.clone()),
            ("ostree", "cfs", 5, state(&cfs)),
            ("ostree", "cfs", 6, state(&cfs)),
            ("ostree", "-", 0, ours),
            ("cfs", "other", 5, state(&cfs)),
            ("cfs", "other", 6, state(&cfs)),
            ("cfs", "cfs", 5, state(&cfs)),
            ("cfs", "cfs", 6, state(&cfs)),
            ("cfs", "-", 5, state(&cfs)),
            ("cfs", "-", 6, state(&cfs)),
            ("none", "cfs", 5, state(&cfs)),
            ("none", "cfs", 6, state(&cfs)),
        ];
        assert_eq!(found, want);
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn copy_stays_in_var() {
        let t = std::env::temp_dir().join(format!("psboot-ps5-copy-{}", std::process::id()));
        let (var, out) = (t.join("var"), t.join("out"));
        fs::create_dir_all(var.join("lib")).unwrap();
        fs::create_dir_all(&out).unwrap();
        let from = b"x".as_slice();
        copy(&var, from, &var.join("lib/psboot-ps5/a/kept"), 0o600).unwrap();
        assert_eq!(fs::read_to_string(var.join("lib/psboot-ps5/a/kept")).unwrap(), "x");
        fs::set_permissions(var.join("lib/psboot-ps5/a/kept"), fs::Permissions::from_mode(0o644)).unwrap();
        copy(&var, from, &var.join("lib/psboot-ps5/a/kept"), 0o600).unwrap();
        let mode = fs::metadata(var.join("lib/psboot-ps5/a/kept")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "an existing file readable by all");
        // Not in place: the old file stays whole for whoever has it open.
        fs::hard_link(var.join("lib/psboot-ps5/a/kept"), t.join("old")).unwrap();
        symlink(out.join("new-target"), var.join("lib/psboot-ps5/a/kept.new")).unwrap();
        copy(&var, b"yz".as_slice(), &var.join("lib/psboot-ps5/a/kept"), 0o600).unwrap();
        assert_eq!(fs::read_to_string(var.join("lib/psboot-ps5/a/kept")).unwrap(), "yz");
        assert_eq!(fs::read_to_string(t.join("old")).unwrap(), "x");
        assert!(!out.join("new-target").exists() && !var.join("lib/psboot-ps5/a/kept.new").exists());
        symlink(&out, var.join("lib/out")).unwrap();
        assert!(copy(&var, from, &var.join("lib/out/new/kept"), 0o600).is_err());
        assert!(!out.join("new").exists());
        symlink(out.join("target"), var.join("lib/link")).unwrap();
        assert!(copy(&var, from, &var.join("lib/link"), 0o600).is_err());
        assert!(!out.join("target").exists());
        fs::remove_dir_all(&t).unwrap();
    }

    /// A firmware directory with every Viola file, each holding its own name, and an initrd.
    fn viola_dir(t: &Path) -> (PathBuf, PathBuf) {
        let fw = t.join("amdgpu");
        fs::create_dir_all(&fw).unwrap();
        for n in VIOLA_FIRMWARE {
            fs::write(fw.join(format!("viola_{n}.bin")), format!("firmware {n}")).unwrap();
        }
        fs::write(t.join("initrd"), b"\x28\xb5\x2f\xfd compressed").unwrap();
        (fw, t.join("initrd"))
    }

    #[test]
    fn viola_in_front() {
        let t = std::env::temp_dir().join(format!("psboot-ps5-viola-{}", std::process::id()));
        let (fw, initrd) = viola_dir(&t);
        viola_initrd(&fw, &initrd, &t.join("out")).unwrap();
        let got = fs::read(t.join("out")).unwrap();
        let archive = got.strip_suffix(&fs::read(&initrd).unwrap()[..]).unwrap();
        assert_eq!(archive.len() % 4, 0);
        let entries = cpio::read(archive).unwrap();
        let got: Vec<_> = entries.iter().map(|e| (e.name.to_string(), e.mode, e.data.to_vec())).collect();
        let dirs = ["usr", "usr/lib", "usr/lib/firmware", "usr/lib/firmware/amdgpu"];
        let mut want: Vec<_> = dirs.iter().map(|d| (d.to_string(), DIR | 0o755, vec![])).collect();
        for n in VIOLA_FIRMWARE {
            let file = format!("usr/lib/firmware/amdgpu/viola_{n}.bin");
            want.push((file, FILE | 0o644, format!("firmware {n}").into_bytes()));
        }
        assert_eq!(got, want);
        fs::remove_dir_all(&t).unwrap();
    }

    const HANDED: &str = r#"{"version":2,"devices":[{"peer":"A0:5A:5E:01:02:03","name":"Wireless Controller","type":4,"class":9480,"key":"00112233445566778899AABBCCDDEEFF"}],"networks":[{"ssid":"Home","psk":"secret passphrase"}]}"#;

    /// Every file under `dir`, with its contents.
    fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = vec![];
        for e in fs::read_dir(dir).unwrap().flatten() {
            match e.file_type().unwrap().is_dir() {
                true => out.extend(files(&e.path())),
                false => out.push((e.path(), fs::read(e.path()).unwrap())),
            }
        }
        out
    }

    #[test]
    fn only_the_pairings_are_kept() {
        let var = std::env::temp_dir().join(format!("psboot-ps5-pairings-{}", std::process::id()));
        fs::create_dir_all(var.join("lib/psboot-ps5")).unwrap();
        fs::write(var.join(OLD_CONNECTION), HANDED).unwrap();
        keep_pairings(Some(&var), Some(HANDED.as_bytes()));
        let kept = files(&var);
        assert_eq!(kept.len(), 1, "{kept:?}");
        let (path, data) = &kept[0];
        assert_eq!(path, &var.join(KEPT_PAIRINGS));
        let has = |s: &str| data.windows(s.len()).any(|w| w == s.as_bytes());
        assert!(!has("secret passphrase") && !has("Home") && !has("networks"), "{}", String::from_utf8_lossy(data));
        let j: serde_json::Value = serde_json::from_slice(data).unwrap();
        let handed: serde_json::Value = serde_json::from_str(HANDED).unwrap();
        assert_eq!((&j["version"], &j["devices"], &j["skipped"]), (&handed["version"], &handed["devices"], &0.into()));
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(kept_as(path, data), "the same pairings are not written again");

        fs::write(var.join(OLD_CONNECTION), HANDED).unwrap();
        keep_pairings(Some(&var), None);
        assert!(!var.join(OLD_CONNECTION).exists(), "removed without a handed connection.json too");
        keep_pairings(Some(&var), Some(br#"{"devices":[],"networks":[{"ssid":"a","psk":"b"}]}"#));
        assert_eq!(files(&var), kept, "no pairings: the kept ones stay");
        fs::remove_dir_all(&var).unwrap();
    }

    #[test]
    fn old_networks_removed_only_in_var() {
        let t = std::env::temp_dir().join(format!("psboot-ps5-forget-{}", std::process::id()));
        let (var, out) = (t.join("var"), t.join("out"));
        fs::create_dir_all(var.join("lib")).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("connection.json"), "theirs").unwrap();
        symlink(&out, var.join("lib/psboot-ps5")).unwrap();
        forget_networks(&var);
        assert!(out.join("connection.json").exists(), "not through a symlink out of var");
        fs::remove_file(var.join("lib/psboot-ps5")).unwrap();
        fs::create_dir_all(var.join("lib/psboot-ps5")).unwrap();
        symlink(out.join("connection.json"), var.join(OLD_CONNECTION)).unwrap();
        forget_networks(&var);
        assert!(fs::symlink_metadata(var.join(OLD_CONNECTION)).is_err(), "a symlink is removed itself");
        assert!(out.join("connection.json").exists(), "not what it points to");
        fs::remove_dir_all(&t).unwrap();
    }
}
