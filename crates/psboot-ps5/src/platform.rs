//! The platform kernel (README): an entry whose image has no PS5 kernel boots the one in its root's
//! /var/lib/psboot-ps5/kernel, made by kernel/platform-bundle.sh, with the image's own initramfs and the bundle's
//! archive after it: the kernel's modules and firmware, and the files the OS takes from /run.
use ps5_platform::kernel::{BUNDLE, has_ps5_kernel};
use psboot::disk::{mount_at, node, umount};
use psboot::{Boot, Plugin, log};
use psboot_bootc_layout::Bootc;
use psboot_core::bls::{Layout, joined};
use std::fs;
use std::path::{Path, PathBuf};

/// Where the root is mounted when the entries came from another file system (composefs: the ESP).
const ROOT: &str = "/run/psboot-ps5-platform-root";
const ROOT_C: &std::ffi::CStr = c"/run/psboot-ps5-platform-root";

/// psboot.ps5.kernel=: `auto` (the default) boots the platform kernel for an image whose tree shows no PS5 kernel,
/// `platform` for any entry, `entry` never.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Auto,
    Platform,
    Entry,
}

impl Mode {
    /// psboot's own option, else the entry's.
    fn of(options: &[String]) -> Mode {
        let entry = || options.iter().rev().find_map(|a| a.strip_prefix("psboot.ps5.kernel=")).map(String::from);
        match psboot_core::option("ps5.kernel").or_else(entry).as_deref() {
            Some("platform") => Mode::Platform,
            Some("entry") => Mode::Entry,
            Some("auto") | None => Mode::Auto,
            Some(other) => {
                log!("psboot.ps5.kernel={other}: not auto, platform or entry; auto");
                Mode::Auto
            }
        }
    }
}

/// The bundle's files: the kernel, the archive and its kernel arguments.
struct Bundle {
    kernel: PathBuf,
    archive: PathBuf,
    args: Vec<String>,
}

impl Bundle {
    fn at(dir: &Path) -> Option<Bundle> {
        let (kernel, archive) = (dir.join("vmlinuz"), dir.join("platform.img"));
        if !kernel.is_file() || !archive.is_file() {
            return None;
        }
        let text = fs::read_to_string(dir.join("cmdline")).unwrap_or_default();
        Some(Bundle { kernel, archive, args: words(&text) })
    }
}

/// The arguments of a cmdline file: its words, but comments.
fn words(text: &str) -> Vec<String> {
    let line = |l: &str| l.split('#').next().unwrap_or_default().to_string();
    text.lines().map(line).flat_map(|l| l.split_whitespace().map(String::from).collect::<Vec<_>>()).collect()
}

/// `more` added to `b`'s arguments, each whose key the entry does not name already; as extra arguments too, which
/// leave the entry unedited for the trampoline.
fn add_args(options: &mut Vec<String>, extra: &mut Vec<String>, more: &[String]) {
    let key = |a: &str| a.split_once('=').map_or(a, |(k, _)| k).to_string();
    let named: Vec<String> = options.iter().map(|a| key(a)).collect();
    for a in more.iter().filter(|a| !named.contains(&key(a))) {
        options.push(a.clone());
        extra.push(a.clone());
    }
}

/// The root's file system for `options`: on /mnt when `has` finds it there, else the one `root=` names, mounted on
/// [`ROOT`].
fn root(options: &[String], has: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    if has(Path::new(psboot::MNT)) {
        return Some(psboot::MNT.into());
    }
    let dev = options.iter().find_map(|a| a.strip_prefix("root=")).and_then(node)?;
    fs::create_dir_all(ROOT).ok()?;
    mount_at(&dev, ROOT, libc::MS_RDONLY).map_err(|e| log!("{}: {e}", dev.display())).ok()?;
    Some(PathBuf::from(ROOT)).filter(|r| has(r))
}

/// An entry's root and image: an ostree deployment's or a composefs one's, else a plain root's (no bootc), whose
/// image is the root itself, its kernel the release the entry's kernel file is named by.
struct Image {
    var: Option<PathBuf>,
    /// Whether it boots a PS5 kernel; None when that cannot be told (composefs).
    ps5: Option<bool>,
}

impl Image {
    fn of(b: &Boot, mode: Mode) -> Image {
        let args: Vec<&str> = b.options.iter().map(String::as_str).collect();
        if let Some(rel) = psboot_bootc_layout::var(&b.options) {
            let tree = Bootc.tree(&args).map(|t| Path::new(psboot::MNT).join(t.trim_start_matches('/')));
            let ps5 = tree.as_deref().and_then(has_ps5_kernel);
            if mode == Mode::Auto && ps5 != Some(false) {
                return Image { var: None, ps5 };
            }
            let var = root(&b.options, |r| r.join(&rel).is_dir()).map(|r| r.join(&rel));
            return Image { var, ps5 };
        }
        let Some(release) = release(&b.kernel) else { return Image { var: None, ps5: None } };
        let Some(root) = root(&b.options, |r| r.join("usr/lib/modules").join(&release).is_dir()) else {
            return Image { var: None, ps5: None };
        };
        let configs = [
            root.join("usr/lib/modules").join(&release).join("config"),
            b.kernel.with_file_name(format!("config-{release}")),
        ];
        let ps5 =
            configs.iter().find_map(|c| fs::read_to_string(c).ok()).map(|c| c.lines().any(|l| l == "CONFIG_X86_PS5=y"));
        Image { var: Some(root.join("var")), ps5 }
    }
}

/// The release of a kernel named as distributions install them: `vmlinuz-<release>`, or `<release>/linux` (BLS
/// Type 1 as kernel-install lays it out).
fn release(kernel: &Path) -> Option<String> {
    let name = kernel.file_name()?.to_str()?;
    match name.strip_prefix("vmlinuz-") {
        Some(r) => Some(r.to_string()),
        None if name == "linux" => kernel.parent()?.file_name()?.to_str().map(String::from),
        None => None,
    }
}

/// Boots the platform kernel for an image without a PS5 one; ahead of the plugins that change the initrd.
pub struct Platform;

impl Plugin for Platform {
    fn name(&self) -> &'static str {
        "ps5-platform-kernel"
    }

    fn options(&self) -> &'static [&'static str] {
        &["ps5.kernel"]
    }

    fn prepare(&self, b: &mut Boot) {
        let mode = Mode::of(&b.options);
        if mode == Mode::Entry {
            return;
        }
        let Image { var, ps5 } = Image::of(b, mode);
        let swap = mode == Mode::Platform || ps5 == Some(false);
        let bundle = var.as_deref().filter(|_| swap).and_then(|v| Bundle::at(&v.join(BUNDLE)));
        let staged = bundle.as_ref().map(|bundle| stage(bundle, &b.initrd));
        if var.as_deref().is_some_and(|v| v.starts_with(ROOT)) {
            umount(ROOT_C);
        }
        if !swap {
            return;
        }
        match (bundle, staged) {
            (Some(bundle), Some(Ok((kernel, initrd)))) => {
                log!("{}: no PS5 kernel in its image; booting the platform kernel", b.title);
                (b.kernel, b.initrd) = (kernel, initrd);
                add_args(&mut b.options, &mut b.extra, &bundle.args);
            }
            (_, Some(Err(e))) => log!("the platform kernel not staged ({e}): booting the entry's"),
            _ => log!("{}: no PS5 kernel in its image and none in its /var/{BUNDLE}", b.title),
        }
    }
}

/// The bundle's kernel and the entry's `initrd` with its archive after it, in psboot's scratch directory: the root
/// it is on may be unmounted before the kexec.
fn stage(bundle: &Bundle, initrd: &Path) -> Result<(PathBuf, PathBuf), String> {
    let scratch = Path::new(psboot_core::SCRATCH);
    let (kernel, out) = (scratch.join("platform-vmlinuz"), scratch.join("platform-initrd.img"));
    fs::create_dir_all(scratch).map_err(|e| at(scratch, e))?;
    fs::copy(&bundle.kernel, &kernel).map_err(|e| at(&bundle.kernel, e))?;
    joined(&[initrd.to_path_buf(), bundle.archive.clone()], &out).map_err(|e| at(&bundle.archive, e))?;
    Ok((kernel, out))
}

fn at(p: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", p.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("psboot-ps5-platform-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn modes() {
        let o = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert_eq!(Mode::of(&o("root=x")), Mode::Auto);
        assert_eq!(Mode::of(&o("psboot.ps5.kernel=platform")), Mode::Platform);
        assert_eq!(Mode::of(&o("psboot.ps5.kernel=platform psboot.ps5.kernel=entry")), Mode::Entry);
        assert_eq!(Mode::of(&o("psboot.ps5.kernel=what")), Mode::Auto);
    }

    #[test]
    fn the_entrys_own_arguments_stay() {
        let o = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let (mut options, mut extra) = (o("root=x amdgpu.dpm=1 quiet"), o("quiet"));
        add_args(&mut options, &mut extra, &o("amdgpu.dpm=0 idle=halt quiet systemd.gpt_auto=no"));
        assert_eq!(options, o("root=x amdgpu.dpm=1 quiet idle=halt systemd.gpt_auto=no"));
        assert_eq!(extra, o("quiet idle=halt systemd.gpt_auto=no"));
    }

    #[test]
    fn a_kernels_release() {
        assert_eq!(release(Path::new("/mnt/boot/vmlinuz-6.12.48+deb13-amd64")).as_deref(), Some("6.12.48+deb13-amd64"));
        assert_eq!(
            release(Path::new("/mnt/boot/abc/7.3.9-200.fc44.x86_64/linux")).as_deref(),
            Some("7.3.9-200.fc44.x86_64")
        );
        assert_eq!(release(Path::new("/mnt/boot/bzImage")), None);
    }

    #[test]
    fn cmdline_words() {
        assert_eq!(words("# kargs\na b=1 # c\n\n  d\n"), ["a", "b=1", "d"]);
    }

    #[test]
    fn a_bundle_needs_its_kernel_and_archive() {
        let t = dir("bundle");
        assert!(Bundle::at(&t).is_none());
        fs::write(t.join("vmlinuz"), "k").unwrap();
        assert!(Bundle::at(&t).is_none());
        fs::write(t.join("platform.img"), "a").unwrap();
        let b = Bundle::at(&t).unwrap();
        assert!(b.args.is_empty());
        fs::write(t.join("cmdline"), "x=1\n").unwrap();
        assert_eq!(Bundle::at(&t).unwrap().args, ["x=1"]);
        fs::remove_dir_all(&t).unwrap();
    }
}
