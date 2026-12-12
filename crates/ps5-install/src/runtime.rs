//! Roots the disk image does not make (another file system, or bootc's composefs backend): the image list's
//! runtime, unpacked into RAM, makes them with its [`METHOD`].
use crate::config::{METHOD_DISK, config};
use crate::root::Root;
use crate::{Res, log, out, run};
use ps5_platform::dev_name;
use ps5_platform::filesystem::Filesystem;
use ps5_platform::mounts::mount_points;
use ps5_registry::{checked, find_layer};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

const DIR: &str = "/run/ps5-install-runtime";
/// In the runtime: `METHOD install --image IMAGE --part PART [--esp ESP] --filesystem FS --backend BACKEND
/// --label LABEL [-- ARGS]` makes the root's file system on PART (and a FAT on ESP), mounts it on [`TARGET`]
/// writable, installs IMAGE there, and writes to [`TREE`] where the installed system's tree is. It leaves its
/// mounts; the label is the installer's to set, last: a root without it is unfinished.
pub const METHOD: &str = "/usr/libexec/ps5-install/method";
pub const TARGET: &str = "/target";
pub const TREE: &str = "/run/ps5-install/tree";
const FS_IOC_SETFSLABEL: libc::Ioctl = 0x4100_9432;
const WATCH_INTERVAL: Duration = Duration::from_secs(20);

fn mounts_under(dir: &Path) -> Vec<PathBuf> {
    mount_points().into_iter().filter(|p| p.starts_with(dir)).collect()
}

/// Unmounts what is mounted under dir, deepest first: umount -R, which busybox has not.
pub fn unmount(dir: &Path) -> Res {
    let mut m = mounts_under(dir);
    m.sort_by_key(|p| std::cmp::Reverse(p.as_os_str().len()));
    for p in &m {
        let _ = Command::new("umount").arg(p).status();
    }
    match mounts_under(dir).first() {
        Some(p) => Err(format!("{} is still mounted", p.display())),
        None => Ok(()),
    }
}

/// Unmounts what is under dir; removes dir only when nothing is left.
fn clean(dir: &Path) -> Res {
    unmount(dir)?;
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(format!("{}: {e}", dir.display())),
        _ => Ok(()),
    }
}

fn unpack(r: impl Read, dir: &Path) -> io::Result<()> {
    let mut a = tar::Archive::new(r);
    a.set_preserve_permissions(true);
    a.set_preserve_ownerships(true);
    a.unpack(dir)
}

/// The runtime into dir, by way of a file beside it: unpacked as root only once its digest is checked.
fn fetch(runtime: &str, dir: &Path) -> Res {
    log(&format!("getting the installer runtime {runtime}"));
    if !runtime.contains("@sha256:") {
        log("it is named by a tag, not a digest: whatever the registry has under it now");
    }
    let blob = find_layer(runtime)?;
    let packed = dir.with_extension("tar.zst");
    let r = checked(&blob, &packed).and_then(|tar| unpack(tar, dir).map_err(|e| e.to_string()));
    let _ = fs::remove_file(&packed);
    r.map_err(|e| format!("{runtime}: {e}"))
}

/// Runs cmd chrooted into the runtime, logging its output as it comes.
pub fn inside(root: &Path, cmd: &str, args: &[&str]) -> Res {
    match inside_code(root, cmd, args, false)? {
        0 => Ok(()),
        c => Err(format!("{cmd} {} failed (exit status: {c})", args.join(" "))),
    }
}

/// Like [`inside`], but returns the exit status instead of failing on one that is not 0. At the terminal: with
/// its stdin, output not logged. The disk, when one is named, goes along.
pub fn inside_code(root: &Path, cmd: &str, args: &[&str], terminal: bool) -> Res<i32> {
    let dir = CString::new(root.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let mut c = Command::new(cmd);
    c.args(args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin")
        .env("HOME", "/root")
        .env("TERM", if terminal { "linux" } else { "dumb" })
        .env("LANG", "C.UTF-8")
        .envs(config().disk.as_deref().map(|d| (METHOD_DISK, d)));
    if !terminal {
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    unsafe {
        c.pre_exec(move || {
            if libc::chroot(dir.as_ptr()) != 0 || libc::chdir(c"/".as_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    };
    let mut child = c.spawn().map_err(|e| format!("{cmd}: {e}"))?;
    if !terminal {
        let err = child.stderr.take().unwrap();
        let t = thread::spawn(move || BufReader::new(err).lines().map_while(Result::ok).for_each(|l| out(&l)));
        BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok).for_each(|l| out(&l));
        let _ = t.join();
    }
    let s = child.wait().map_err(|e| format!("{cmd}: {e}"))?;
    s.code().ok_or_else(|| format!("{cmd} {} failed ({s})", args.join(" ")))
}

/// `ps5-install method ARGS`: the runtime's [`METHOD`] with ARGS, at the terminal, for an image list's own
/// commands (ps5-bootc's migration, for one).
pub fn method(args: &[&str]) -> Res {
    let mut code = 0;
    with_runtime(config().runtime.as_deref(), |root| {
        code = inside_code(root, METHOD, args, true)?;
        Ok(())
    })?;
    match code {
        0 => Ok(()),
        c => Err(format!("{METHOD} {} failed (exit status: {c})", args.join(" "))),
    }
}

/// Bytes the network interfaces have received.
fn received() -> u64 {
    let nets = fs::read_dir("/sys/class/net").into_iter().flatten().flatten().filter(|e| e.file_name() != "lo");
    nets.filter_map(|e| fs::read_to_string(e.path().join("statistics/rx_bytes")).ok()?.trim().parse::<u64>().ok()).sum()
}

/// Bytes written to part: its stat's seventh field, in sectors.
fn written(part: &str) -> u64 {
    let stat = dev_name(part).and_then(|n| fs::read_to_string(format!("/sys/class/block/{n}/stat")).ok());
    stat.and_then(|s| s.split_whitespace().nth(6)?.parse::<u64>().ok()).map_or(0, |s| s * 512)
}

/// Logs what was downloaded and written to part every WATCH_INTERVAL while f runs: bootc, for one, prints no
/// progress without a terminal. The registry knows only the compressed size, so the write has no total.
fn watch<T>(image: &str, part: &str, f: impl FnOnce() -> T) -> T {
    let total = ps5_registry::size(image).ok().filter(|&t| t > 0);
    let (tx, rx) = mpsc::channel::<()>();
    let part = part.to_string();
    let t = thread::spawn(move || {
        let (r0, w0) = (received(), written(&part));
        let (mut last, mut at) = ((0, 0), Instant::now());
        while rx.recv_timeout(WATCH_INTERVAL) == Err(RecvTimeoutError::Timeout) {
            let (r, w) = (received().saturating_sub(r0), written(&part).saturating_sub(w0));
            let s = at.elapsed().as_secs_f64() * (1 << 20) as f64;
            let rate = |now: u64, then: u64| now.saturating_sub(then) as f64 / s;
            let of = total.map_or(String::new(), |t| format!(" of {} MiB ({}%)", t >> 20, (r * 100 / t).min(100)));
            log(&format!(
                "download: {} MiB{of}, {:.1} MiB/s; write: {} MiB to {part}, {:.1} MiB/s",
                r >> 20,
                rate(r, last.0),
                w >> 20,
                rate(w, last.1)
            ));
            (last, at) = ((r, w), Instant::now());
        }
    });
    let r = f();
    drop(tx);
    let _ = t.join();
    r
}

pub fn set_label(dir: &Path, label: &str) -> Res {
    let f = File::open(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut buf = [0u8; 256];
    buf[..label.len()].copy_from_slice(label.as_bytes());
    if unsafe { libc::ioctl(f.as_raw_fd(), FS_IOC_SETFSLABEL, buf.as_ptr()) } != 0 {
        return Err(format!("label {label}: {}", io::Error::last_os_error()));
    }
    Ok(())
}

/// Mounts under dir stay there. The bind of /dev would otherwise share the host's peer group where / is
/// shared (systemd), and the runtime's tmpfs on dev/shm would cover the host's /dev/shm.
fn make_private(dir: &Path) -> Res {
    let path = CString::new(dir.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let flags = libc::MS_REC | libc::MS_PRIVATE;
    match unsafe { libc::mount(std::ptr::null(), path.as_ptr(), std::ptr::null(), flags, std::ptr::null()) } {
        0 => Ok(()),
        _ => Err(format!("{}: {}", dir.display(), io::Error::last_os_error())),
    }
}

/// Runs f with the runtime unpacked at DIR, ready to chroot into; removes it after.
pub fn with_runtime(runtime: Option<&str>, f: impl FnOnce(&Path) -> Res) -> Res {
    let runtime = runtime.ok_or("no runtime named: this needs the image list's (runtime= in the settings)")?;
    let root = Path::new(DIR);
    clean(root)?;
    fs::create_dir_all(root).map_err(|e| format!("{DIR}: {e}"))?;
    let r = (|| {
        fetch(runtime, root)?;
        // bootc's podman wants cgroup v2 and /dev/shm.
        for (at, how) in [
            ("dev", ["-o", "bind", "/dev"]),
            ("dev/shm", ["-t", "tmpfs", "tmpfs"]),
            ("proc", ["-t", "proc", "proc"]),
            ("sys", ["-t", "sysfs", "sysfs"]),
            ("sys/fs/cgroup", ["-t", "cgroup2", "cgroup2"]),
            // Without nosuid, which /run has: SELinux lets bootc's copy of itself there enter install_t.
            ("tmp", ["-t", "tmpfs", "tmpfs"]),
        ] {
            let at = root.join(at);
            fs::create_dir_all(&at).map_err(|e| format!("{}: {e}", at.display()))?;
            run("mount", &[&how[..], &[&*at.to_string_lossy()]].concat(), 0)?;
            make_private(&at)?;
        }
        // bootc bind-mounts these from PID 1's root, which in stage-1 does not have them.
        for d in ["/var/lib/containers", "/var/tmp", "/run/udev"] {
            fs::create_dir_all(d).map_err(|e| format!("{d}: {e}"))?;
        }
        let resolv = root.join("etc/resolv.conf");
        let _ = fs::remove_file(&resolv);
        let _ = fs::copy("/etc/resolv.conf", &resolv);
        f(root)
    })();
    let c = clean(root);
    r.and(c)
}

/// Makes root on part (and esp) with the runtime's [`METHOD`], labels it, then runs then on the installed tree,
/// mounted.
pub fn install(image: &str, part: &str, esp: Option<&str>, r: &Root, then: impl FnOnce(&Path) -> Res) -> Res {
    with_runtime(r.runtime.as_deref(), |root| {
        // The method finds the ESP with lsblk, which reads udev's database; udev cannot read the M.2 SSD's GPT.
        if let Some(name) = dev_name(part) {
            ps5_platform::udev::write_db(root, &name).map_err(|e| format!("udev database: {e}"))?;
        }
        let (fs, backend) = (r.fs.name, r.backend.name());
        let mut args = vec!["install", "--image", image, "--part", part, "--filesystem", fs, "--backend", backend];
        args.extend(["--label", &r.label]);
        if let Some(esp) = esp {
            args.extend(["--esp", esp]);
        }
        if !config().method_args.is_empty() {
            args.push("--");
            args.extend(config().method_args.iter().map(String::as_str));
        }
        watch(image, part, || inside(root, METHOD, &args))?;
        // Without its label the root is an unfinished install, which the next one overwrites.
        crate::auto::cancel_point()?;
        set_label(&root.join(TARGET.trim_start_matches('/')), &r.label)?;
        let tree = root.join(TREE.trim_start_matches('/'));
        let tree = fs::read_to_string(&tree).map_err(|e| format!("{}: {e}", tree.display()))?;
        then(&root.join(tree.trim().trim_start_matches('/')))?;
        unsafe { libc::sync() };
        Ok(())
    })
}

pub fn mkfs_esp(root: &Path, esp: &str) -> Res {
    log(&format!("making a FAT file system on {esp}, the ESP"));
    inside(root, "mkfs.vfat", &["-F", "32", esp])
}

/// part mounted at the runtime's [`TARGET`].
pub fn mount_target(root: &Path, part: &str, fs: &Filesystem) -> Res<PathBuf> {
    let target = root.join(TARGET.trim_start_matches('/'));
    fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
    run("mount", &["-t", fs.name, "-o", fs.mount_options, part, &target.to_string_lossy()], 0)?;
    Ok(target)
}
