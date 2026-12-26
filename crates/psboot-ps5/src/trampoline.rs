//! The trampoline to the psboot on an ESP, which the OS on that disk keeps. It is kexec'd as the loader starts one:
//! its uboot-shim, what the loader handed over in front of its UKI, its cmdline.txt.
//!
//! From /data, the psboot on the disk of the root found takes over before the menu, with this one's options
//! ([`hand_over`]). An entry on a disk with an ESP other than the FAT this psboot was started from boots through that
//! ESP's ([`boot`]), directly: psboot.root=, psboot.entry= and psboot.ps5.chained=1, under which it goes nowhere
//! further.
use crate::firmware::{IW620, in_front};
use crate::{fat, opt};
use ps5_platform::gpt::ESP;
use ps5_platform::probe::probe;
use ps5_platform::root::{CONNECTION, Disks, Sysfs, disk_of};
use ps5_platform::{CMDLINE_TXT, DEFAULT_CMDLINE, VIOLA_FIRMWARE, boot_files, cmdline, conf};
use psboot::cpio::{DIR, Entry, FILE};
use psboot::disk::{remount_ro_at, remount_rw_at, umount};
use psboot::{Boot, Plugin, bls, log};
use std::cell::Cell;
use std::ffi::CStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const MOUNT_C: &CStr = c"/run/psboot-ps5-esp";
const MOUNT: &str = crate::text(MOUNT_C);
const WORK: &str = "/run/psboot-ps5-trampoline";

/// Goes on in the psboot on the ESP of the disk of `dev`, the root found, when this one is /data's; returns when it
/// does not. `picture` readies the screen for the kexec.
pub fn hand_over(dev: &Path, plugins: &[&'static dyn Plugin], picture: impl FnOnce()) {
    let from_data = psboot::kernel_option(opt::STARTED_FROM).as_deref() == Some(ps5_platform::arg::NO_FAT);
    if !from_data || opt::kernel_on(opt::CHAINED) || psboot::kexec::locked_down() {
        return;
    }
    let Some(esp) = esp_of(dev) else { return };
    let Some(uuid) = probe(&esp).map(|f| f.uuid).filter(|u| !u.is_empty()) else { return };
    let Some(dir) = fat::mount_with_boot_files(&esp, MOUNT_C) else { return };
    log!("started from /data: on in {}'s psboot", esp.display());
    let held = psboot::ui::key_down();
    let staged = stage(&Path::new(MOUNT).join(dir), |line| handed_over(line, &psboot::kernel_cmdline(), &uuid, held));
    umount(MOUNT_C);
    match staged {
        Ok(s) => {
            picture();
            start(s, &esp, plugins, &|| Ok(()), "going on here")
        }
        Err(e) => gone(format!("{}: its psboot not staged ({e}): going on here", esp.display())),
    }
}

/// The command line of the psboot that takes over: `line`, its cmdline.txt's, with the psboot options of `own` over
/// it, started from the ESP `uuid`; its menu when a key is `held`, as it sees only keyboards up by then.
fn handed_over(line: &str, own: &str, uuid: &str, held: bool) -> String {
    let own = own.split_whitespace().filter(|w| w.starts_with("psboot."));
    let line = own.fold(line.to_string(), |l, w| match w.split_once('=') {
        Some((k, v)) => cmdline::set(&l, k, v),
        None => format!("{l} {w}"),
    });
    let line = if held {
        cmdline::set(&line, ps5_platform::arg::MENU, &ps5_platform::arg::MENU_WAITS.to_string())
    } else {
        line
    };
    cmdline::set(&line, ps5_platform::arg::STARTED_FROM, &format!("UUID={uuid}"))
}

/// Boots `b` through its disk's ESP's psboot; returns when it does not. `plugins`: psboot's, whose kexec hooks run.
pub fn boot(b: &Boot, plugins: &[&'static dyn Plugin]) {
    if opt::kernel_on(opt::CHAINED) || psboot::kexec::locked_down() {
        return;
    }
    let Some(esp) = esp_of(&b.dev) else { return };
    if fat::started_from().as_deref() == Some(&*esp) {
        return;
    }
    let Some(dir) = fat::mount_with_boot_files(&esp, MOUNT_C) else { return };
    let staged = as_on_disk(b).then(|| stage(&Path::new(MOUNT).join(dir), |line| args(line, &b.spec, &b.id)));
    umount(MOUNT_C);
    match staged {
        Some(Ok(s)) => {
            log!("{} is on {}'s disk: booting it by that ESP's psboot", b.id, esp.display());
            start(s, &esp, plugins, &|| uncount(&b.file), &format!("booting {} here", b.id))
        }
        Some(Err(e)) => gone(format!("{}: its psboot not staged ({e}): booting {} here", esp.display(), b.id)),
        None => gone(format!("{} is edited for this boot: booted here, not by {}'s psboot", b.id, esp.display())),
    }
}

/// The shim, the initrd and the command line of [`stage`].
type Staged = (PathBuf, PathBuf, String);

/// Starts `esp`'s psboot, `ready` run once it is loaded; returns when it does not start, to go on as `instead` says.
fn start(
    (shim, initrd, args): Staged,
    esp: &Path,
    plugins: &[&'static dyn Plugin],
    ready: &dyn Fn() -> io::Result<()>,
    instead: &str,
) {
    let args = opt::with_gpu_on(&args, opt::gpu_on());
    let let_go = Cell::new(false);
    let loaded = || {
        // The kernel has its copy of what the loader handed over.
        let _ = fs::remove_dir_all(WORK);
        ready()
    };
    let last = || {
        let_go.set(true);
        plugins.iter().for_each(|p| p.kexec());
    };
    let err = psboot::kexec::exec(&shim, &initrd, &args, None, &loaded, &psboot::stop, &last).err();
    let err = err.map_or_else(|| "returned".into(), |e| e.to_string());
    if let_go.get() {
        psboot::fail(format!("kexec of {}'s psboot failed: {err}", esp.display()));
    }
    gone(format!("{}'s psboot not started ({err}): {instead}", esp.display()));
}

fn gone(why: String) {
    log!("{why}");
    let _ = fs::remove_dir_all(WORK);
}

/// The FAT ESP on `dev`'s disk that has the boot files, else its first by its number. A distribution's
/// installer may have made one of its own.
fn esp_of(dev: &Path) -> Option<PathBuf> {
    let mut fats = fats_of(dev);
    let ours = |d: &PathBuf| fat::mount_with_boot_files(d, MOUNT_C).map(|_| umount(MOUNT_C)).is_some();
    // Only one: whoever asks mounts it.
    let n = if fats.len() > 1 { fats.iter().position(ours).unwrap_or(0) } else { 0 };
    (!fats.is_empty()).then(|| fats.swap_remove(n))
}

fn fats_of(dev: &Path) -> Vec<PathBuf> {
    let Some(name) = dev.file_name() else { return vec![] };
    let disk = disk_of(&name.to_string_lossy());
    let on = |p: &Path| p.file_name().is_some_and(|n| disk_of(&n.to_string_lossy()) == disk);
    let mut esps: Vec<_> = Sysfs.partitions().into_iter().filter(|p| p.entry.kind == ESP && on(&p.dev)).collect();
    esps.sort_by_key(|p| p.entry.n);
    esps.into_iter().map(|p| p.dev).filter(|d| probe(d).is_some_and(|f| f.kind == "vfat")).collect()
}

/// Whether `b` is its entry as on its disk, which the next psboot would boot.
fn as_on_disk(b: &Boot) -> bool {
    let own = bls::mounted().entries().into_iter().find(|(conf, e)| bls::mounted().entry_id(conf, e) == b.id);
    own.is_some_and(|(_, e)| unedited(&bls::options(&e), &b.options, &b.extra))
}

/// In [`WORK`]: the shim of the boot files in `dir`, their UKI behind what the loader handed over, and the
/// command line, `args` of their cmdline.txt's.
fn stage(dir: &Path, args: impl FnOnce(&str) -> String) -> io::Result<Staged> {
    let (shim, uki) = boot_files(dir).ok_or(io::ErrorKind::NotFound)?;
    let work = Path::new(WORK);
    fs::create_dir_all(work)?;
    fs::copy(&shim, work.join("shim"))?;
    with_handed(Path::new("/"), &uki, &work.join("initrd.img"))?;
    let text = fs::read(dir.join(CMDLINE_TXT)).map(|t| String::from_utf8_lossy(&t).into_owned());
    let args = args(text.as_deref().map_or(DEFAULT_CMDLINE, cmdline::line));
    Ok((work.join("shim"), work.join("initrd.img"), args))
}

/// Whether `options` are the entry's `own` with only `extra` added: not edited, no one-shot arguments.
fn unedited(own: &[String], options: &[String], extra: &[String]) -> bool {
    own.iter().all(|a| options.contains(a)) && options.iter().all(|a| own.contains(a) || extra.contains(a))
}

/// The next psboot's command line: the ESP's cmdline.txt, booting entry `id` on root `spec` directly.
fn args(base: &str, spec: &str, id: &str) -> String {
    let line = cmdline::set(base, cmdline::ROOT, spec);
    let line = cmdline::set(&line, "psboot.entry", id);
    cmdline::set(&line, &opt::arg(opt::CHAINED), "1")
}

/// Takes back the count of this boot (the entry `file`, renamed +LEFT-DONE before the boot), which the next psboot
/// counts: one boot, one count. Its error unloads the kernel.
fn uncount(file: &Path) -> io::Result<()> {
    take_back(file, &|rw| if rw { remount_rw_at(psboot::MNT_C) } else { remount_ro_at(psboot::MNT_C) })
}

/// [`uncount`], with `remount` making the root read-write (true) and read-only again.
fn take_back(file: &Path, remount: &dyn Fn(bool) -> bool) -> io::Result<()> {
    let Some(counted) = counted_name(file) else { return Ok(()) };
    if file.exists() || !counted.exists() {
        return Ok(());
    }
    if !remount(true) {
        return Err(io::Error::other(format!("{} is read-only: the boot stays counted here", psboot::MNT)));
    }
    let r = bls::rename_new(&counted, file);
    unsafe { libc::sync() };
    remount(false);
    r
}

/// The name a boot of the entry `file` gives it, as systemd-boot counts: a try fewer left, one more done.
fn counted_name(file: &Path) -> Option<PathBuf> {
    let name = file.file_name()?.to_string_lossy();
    let (plain, (left, done)) = match bls::counter(&name) {
        (p, Some(t)) => (p, t),
        _ => return None,
    };
    let (base, ext) = plain.rsplit_once('.')?;
    Some(file.with_file_name(format!("{base}+{}-{}.{ext}", left.saturating_sub(1), done.saturating_add(1))))
}

/// `uki` with what the loader handed over (as `root` has it) in front, as the loader puts it, at `out`.
fn with_handed(root: &Path, uki: &Path, out: &Path) -> io::Result<()> {
    let iw620 = format!("lib/firmware/{IW620}");
    let viola = VIOLA_FIRMWARE.map(|n| format!("lib/firmware/amdgpu/viola_{n}.bin"));
    let names = [CONNECTION, conf::TIME, &iw620].into_iter().chain(viola.iter().map(String::as_str));
    let mut files = vec![];
    for n in names.filter(|n| root.join(n).is_file()) {
        files.push((n, fs::read(root.join(n))?));
    }
    let mut dirs: Vec<String> = files
        .iter()
        .flat_map(|(n, _)| Path::new(n).ancestors().skip(1).map(|a| a.to_string_lossy().into_owned()))
        .filter(|d| !d.is_empty())
        .collect();
    dirs.sort();
    dirs.dedup();
    let mode = |n: &str| if n == CONNECTION { 0o600 } else { 0o644 };
    let entries = dirs
        .iter()
        .map(|d| Entry::new(d, DIR | 0o755, &[]))
        .chain(files.iter().map(|(n, b)| Entry::new(n, FILE | mode(n), b)));
    in_front(entries, uki, out, 0o600)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn edited_entries_boot_here() {
        let own = words("root=LABEL=r rw ostree=/ostree/boot.1/default/new/0");
        let extra = words("console=tty0 psboot.counted=x");
        let as_is = words("root=LABEL=r rw ostree=/ostree/boot.1/default/new/0 console=tty0 psboot.counted=x");
        assert!(unedited(&own, &as_is, &extra));
        assert!(unedited(&own, &own, &[]), "edited back to what it was");
        let one_shot = words("root=LABEL=r rw ostree=/ostree/boot.1/default/new/0 console=tty0 single");
        assert!(!unedited(&own, &one_shot, &extra));
        let dropped = words("root=LABEL=r ostree=/ostree/boot.1/default/new/0 console=tty0");
        assert!(!unedited(&own, &dropped, &extra));
    }

    #[test]
    fn next_command_line() {
        let a = args("console=tty0 psboot.root=LABEL=ps5root-m2 idle=halt", "LABEL=ps5root-m2", "c0ffee.0");
        assert_eq!(a, "console=tty0 idle=halt psboot.root=LABEL=ps5root-m2 psboot.entry=c0ffee.0 psboot.ps5.chained=1");
        let a = args(DEFAULT_CMDLINE, "/dev/nvme0n1p3", "ostree-1");
        assert!(a.starts_with(DEFAULT_CMDLINE) && a.contains(" psboot.root=/dev/nvme0n1p3 "), "{a}");
    }

    #[test]
    fn the_command_line_handed_over() {
        let own = "console=tty0 mitigations=off psboot.root=LABEL=a psboot.menu=0 psboot.ps5.rollback=1 \
                   psboot.ps5.started_from=none quiet";
        let a = handed_over("console=tty0 psboot.root=LABEL=b psboot.uefi=0", own, "AB-CD", false);
        let want = "console=tty0 psboot.uefi=0 psboot.root=LABEL=a psboot.menu=0 psboot.ps5.rollback=1 \
                    psboot.ps5.started_from=UUID=AB-CD";
        assert_eq!(a, want);
        let a = handed_over("quiet", "psboot.menu=0", "AB-CD", true);
        assert_eq!(a, format!("quiet psboot.menu={} psboot.ps5.started_from=UUID=AB-CD", u64::MAX));
    }

    #[test]
    fn count_taken_back() {
        let d = std::env::temp_dir().join(format!("psboot-ps5-uncount-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let file = d.join("ostree-2+3.conf");
        assert_eq!(counted_name(&file), Some(d.join("ostree-2+2-1.conf")));
        assert_eq!(counted_name(&d.join("ostree-2+0-3.conf")), Some(d.join("ostree-2+0-4.conf")));
        assert_eq!(counted_name(&d.join("ostree-2.conf")), None);
        let never = |_| panic!("remounted");
        // Not counted: nothing to do.
        fs::write(&file, "").unwrap();
        take_back(&file, &never).unwrap();
        take_back(&d.join("ostree-2.conf"), &never).unwrap();
        fs::rename(&file, d.join("ostree-2+2-1.conf")).unwrap();
        assert!(take_back(&file, &|rw| !rw).is_err(), "read-only");
        assert!(d.join("ostree-2+2-1.conf").exists());
        take_back(&file, &|_| true).unwrap();
        assert!(file.exists() && !d.join("ostree-2+2-1.conf").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn handed_in_front() {
        let d = std::env::temp_dir().join(format!("psboot-ps5-trampoline-{}", std::process::id()));
        let root = d.join("root");
        for (n, b) in [(CONNECTION, "{}"), (conf::TIME, "1\n"), ("lib/firmware/amdgpu/viola_ce.bin", "ce")] {
            fs::create_dir_all(root.join(n).parent().unwrap()).unwrap();
            fs::write(root.join(n), b).unwrap();
        }
        fs::write(root.join("lib/firmware/amdgpu/other.bin"), "stage-1's own").unwrap();
        let (uki, out) = (d.join("BOOTX64.EFI"), d.join("initrd.img"));
        fs::write(&uki, b"MZ uki").unwrap();
        with_handed(&root, &uki, &out).unwrap();
        let got = fs::read(&out).unwrap();
        // The shim finds the UKI right after the archive's end, as after the loader's.
        let (archive, rest) = got.split_at(got.len() - 6);
        assert!(rest == b"MZ uki" && archive.len() % 4 == 0);
        let entries = psboot::cpio::read(archive).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name).collect();
        let want = ["lib", "lib/firmware", "lib/firmware/amdgpu", "psboot", CONNECTION, conf::TIME];
        assert_eq!(names, [&want[..], &["lib/firmware/amdgpu/viola_ce.bin"]].concat());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&d).unwrap();
    }
}
