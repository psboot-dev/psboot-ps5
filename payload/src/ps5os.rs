//! What the payload asks of PS5 OS.
use crate::log;
use crate::port;
use ps5::sys::{sceSystemServiceLaunchWebBrowser, sceUserServiceInitialize};

#[link(name = "SceSystemService")]
unsafe extern "C" {
    fn sceSystemServicePowerTick() -> i32;
}
#[link(name = "SceRegMgr")]
unsafe extern "C" {
    fn sceRegMgrGetInt(key: i64, v: *mut i32) -> i32;
    fn sceRegMgrGetStr(key: i64, v: *mut u8, n: i32) -> i32;
    fn sceRegMgrGetBin(key: i64, v: *mut u8, n: i32) -> i32;
}

pub fn toast(msg: &str) {
    let _ = ps5::Toast::new(msg).sub("psboot").send();
}

unsafe extern "C" {
    fn arc4random_buf(buf: *mut u8, n: usize);
}

pub fn random(buf: &mut [u8]) {
    unsafe { arc4random_buf(buf.as_mut_ptr(), buf.len()) };
}

pub fn power_tick() {
    unsafe { sceSystemServicePowerTick() };
}

pub fn open_browser() {
    static INIT: std::sync::Once = std::sync::Once::new();
    // Once, before the browser opens, as ps5-payload-manager does.
    INIT.call_once(|| {
        let mut prio: i32 = 256;
        unsafe { sceUserServiceInitialize(&mut prio as *mut i32 as *mut _) };
    });
    let url = std::ffi::CString::new(format!("http://127.0.0.1:{}/", port())).unwrap();
    let r = unsafe { sceSystemServiceLaunchWebBrowser(url.as_ptr(), std::ptr::null_mut()) };
    if r != 0 {
        log(&format!("could not open the browser: {:#x}", r as u32));
    }
}

fn reg_bytes(key: i64, n: usize) -> Option<Vec<u8>> {
    let mut b = vec![0u8; n];
    (unsafe { sceRegMgrGetStr(key, b.as_mut_ptr(), n as i32) } == 0).then_some(b)
}

/// Registry keys of PS5 OS's network settings (ps5-payload-dev/regdump). A profile's key is
/// `(profile - 1) * PROFILE_STEP + key`, for profiles 1..=PROFILES.
const CURRENT_PROFILE: i64 = 0x1419_0B00;
const PROFILE_STEP: i64 = 0x10000;
const PROFILES: i64 = 10;
/// 1: a Wi-Fi profile.
const PROFILE_DEVICE: i64 = 0x143C_0200;
/// The SSID, 32 bytes and a NUL.
const PROFILE_SSID: (i64, usize) = (0x143C_4001, 33);
/// The passphrase, NUL-terminated.
const PROFILE_PSK: (i64, usize) = (0x143C_4006, 260);

/// The PS5 OS network profiles' Wi-Fi names, the one in use first, and the passphrases.
fn wifi_profiles() -> impl Iterator<Item = (String, Option<String>)> {
    let key = |p: i64, key: i64| (p - 1) * PROFILE_STEP + key;
    let mut cur = 0;
    unsafe { sceRegMgrGetInt(CURRENT_PROFILE, &mut cur) };
    let cur = cur as i64;
    let text = |b: Vec<u8>| String::from_utf8(b.split(|&c| c == 0).next()?.to_vec()).ok().filter(|s| !s.is_empty());
    let profiles = std::iter::once(cur).chain((1..=PROFILES).filter(move |&p| p != cur));
    profiles.filter(|p| (1..=PROFILES).contains(p)).filter_map(move |p| {
        let mut dev = 0;
        (unsafe { sceRegMgrGetInt(key(p, PROFILE_DEVICE), &mut dev) } == 0 && dev == 1).then_some(())?;
        let (ssid_key, ssid_len) = PROFILE_SSID;
        let ssid = reg_bytes(key(p, ssid_key), ssid_len).filter(|b| b[ssid_len - 1] == 0).and_then(text)?;
        Some((ssid, reg_bytes(key(p, PROFILE_PSK.0), PROFILE_PSK.1).and_then(text)))
    })
}

/// The Wi-Fi PS5 OS uses (its name only).
pub fn wifi() -> Option<String> {
    wifi_profiles().map(|(ssid, _)| ssid).find(|s| !s.contains(['\r', '\n']))
}

/// Every Wi-Fi network PS5 OS knows, for Linux.
pub fn networks() -> Vec<(String, Option<String>)> {
    wifi_profiles().collect()
}

/// The Bluetooth pairings: 32 registry slots from this key on, 0x10000 apart (ps5-linux-loader's bluetooth.c).
const BT_INFO_KEY: i64 = 0x1201_0100;
const BT_SLOTS: i64 = 32;

/// The registry's Bluetooth pairing slots, the unreadable ones left out.
pub fn bluetooth_slots() -> Vec<Vec<u8>> {
    (0..BT_SLOTS)
        .filter_map(|i| {
            let mut b = vec![0u8; crate::handoff::BT_SLOT_SIZE];
            let key = BT_INFO_KEY + i * 0x10000;
            (unsafe { sceRegMgrGetBin(key, b.as_mut_ptr(), b.len() as i32) } == 0).then_some(b)
        })
        .collect()
}

unsafe extern "C" {
    fn set_offsets() -> i32;
    fn init_global_vars() -> i32;
    fn dump_device_firmwares(boot_file_path: *const std::ffi::c_char) -> i32;
}

/// ps5-linux-loader's dump of the Wi-Fi (and PS5 Pro GPU) firmware into `dir`, beside the boot files.
pub fn dump(dir: &std::path::Path) {
    static READY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*READY.get_or_init(|| unsafe { set_offsets() == 0 && init_global_vars() == 0 }) {
        log("ps5-linux-loader has no offsets for this firmware: no firmware for Linux");
        return;
    }
    let Ok(path) = std::ffi::CString::new(dir.join(ps5_platform::BZIMAGE).into_os_string().into_encoded_bytes()) else {
        return;
    };
    if unsafe { dump_device_firmwares(path.as_ptr()) } < 0 {
        log("could not dump the device firmware for Linux");
    }
}

unsafe extern "C" {
    fn sync();
    fn getfsstat(buf: *mut u8, size: i64, mode: i32) -> i32;
    fn unmount(dir: *const std::ffi::c_char, flags: i32) -> i32;
    fn sysctl(name: *const i32, namelen: u32, old: *mut u8, oldlen: *mut usize, new: *const u8, newlen: usize) -> i32;
}

/// `struct statfs` of the SDK (FreeBSD 11): its size, and f_mntfromname and f_mntonname.
const STATFS_SIZE: usize = 472;
const STATFS_FROM: usize = 296;
const STATFS_ON: usize = 384;
const MNAMELEN: usize = 88;
const MNT_NOWAIT: i32 = 2;

/// The mount table: (from, on) of each mount.
fn mounts() -> Vec<(String, std::ffi::CString)> {
    let n = unsafe { getfsstat(std::ptr::null_mut(), 0, MNT_NOWAIT) };
    // Room for mounts made between the two calls.
    let mut buf = vec![0u8; (n.max(0) as usize + 16) * STATFS_SIZE];
    let n = unsafe { getfsstat(buf.as_mut_ptr(), buf.len() as i64, MNT_NOWAIT) };
    let name =
        |m: &[u8], o: usize| std::ffi::CStr::from_bytes_until_nul(&m[o..o + MNAMELEN]).ok().map(|c| c.to_owned());
    buf.chunks(STATFS_SIZE)
        .take(n.max(0) as usize)
        .filter_map(|m| Some((name(m, STATFS_FROM)?.to_string_lossy().into_owned(), name(m, STATFS_ON)?)))
        .collect()
}

/// PS5 OS's volumes on the M.2 SSD: ssd1..9 (ssd0 is the internal one).
fn m2_mounts() -> Vec<(String, std::ffi::CString)> {
    let m2 = |from: &str| {
        let d = from.strip_prefix("/dev/").unwrap_or(from).as_bytes();
        d.starts_with(b"ssd") && matches!(d.get(3), Some(b'1'..=b'9'))
    };
    mounts().into_iter().filter(|(from, _)| m2(from)).collect()
}

fn sysctl_bytes(mib: &[i32]) -> Option<Vec<u8>> {
    let mut len = 0;
    unsafe { sysctl(mib.as_ptr(), mib.len() as u32, std::ptr::null_mut(), &mut len, std::ptr::null(), 0) };
    // Room for what changes between the two calls.
    let mut buf = vec![0u8; len + 64 * 1024];
    len = buf.len();
    (unsafe { sysctl(mib.as_ptr(), mib.len() as u32, buf.as_mut_ptr(), &mut len, std::ptr::null(), 0) } == 0).then(
        || {
            buf.truncate(len);
            buf
        },
    )
}

/// Records of a kern.proc sysctl, each led by its size.
fn records(buf: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = buf;
    std::iter::from_fn(move || {
        let len = i32::from_ne_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let (r, next) = (rest.get(..len.max(4))?, &rest[len.max(4)..]);
        rest = next;
        (len > 0).then_some(r)
    })
}

/// `p` is `dir` or under it.
fn inside(p: &str, dir: &str) -> bool {
    p.strip_prefix(dir).is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

/// Mounts inside `on` or of a path in it (nullfs, such as /mnt/original_m2 of /mnt/ext1),
/// the deepest first.
fn inner_mounts(on: &str) -> Vec<(String, std::ffi::CString)> {
    let mut m: Vec<_> = mounts()
        .into_iter()
        .filter(|(from, o)| {
            let o = o.to_string_lossy();
            o != on && (inside(&o, on) || inside(from, on))
        })
        .collect();
    m.sort_by_key(|(_, o)| std::cmp::Reverse(o.as_bytes().len()));
    m
}

const CTL_KERN: i32 = 1;
const KERN_PROC: i32 = 14;
const KERN_PROC_PROC: i32 = 8;
const KERN_PROC_FILEDESC: i32 = 33;
/// `struct kinfo_proc` as this kernel has it (ps5-payload-dev/shsrv): ki_pid and ki_comm.
const KI_PID: usize = 72;
const KI_COMM: std::ops::Range<usize> = 447..464;

/// What keeps `on` busy: mounts inside it or from it, and processes with files (or their
/// working directory) in it.
fn holders(on: &str) -> Vec<String> {
    let inside = |p: &str| inside(p, on);
    let mut out: Vec<String> =
        inner_mounts(on).iter().map(|(from, o)| format!("mount {from} on {}", o.to_string_lossy())).collect();
    let Some(procs) = sysctl_bytes(&[CTL_KERN, KERN_PROC, KERN_PROC_PROC, 0]) else {
        out.push(format!("no process list: {}", std::io::Error::last_os_error()));
        return out;
    };
    let needle = on.as_bytes();
    for p in records(&procs).filter(|p| p.len() >= KI_COMM.end) {
        let pid = i32::from_ne_bytes(p[KI_PID..KI_PID + 4].try_into().unwrap());
        let name = std::ffi::CStr::from_bytes_until_nul(&p[KI_COMM]).map(|c| c.to_string_lossy()).unwrap_or_default();
        let Some(files) = sysctl_bytes(&[CTL_KERN, KERN_PROC, KERN_PROC_FILEDESC, pid]) else { continue };
        // The path anywhere in a kinfo_file record, so its layout does not matter.
        let mut paths: Vec<String> = records(&files)
            .filter_map(|f| {
                let at = f.windows(needle.len()).position(|w| w == needle)?;
                let path = std::ffi::CStr::from_bytes_until_nul(&f[at..]).ok()?.to_string_lossy().into_owned();
                inside(&path).then_some(path)
            })
            .collect();
        paths.sort();
        paths.dedup();
        if !paths.is_empty() {
            out.push(format!("{name} ({pid}): {}", paths.join(" ")));
        }
    }
    out
}

/// At start: whether PS5 OS has the M.2 SSD mounted and what keeps it busy. Reads only.
pub fn m2_report() {
    for (from, on) in m2_mounts() {
        let on = on.to_string_lossy();
        let h = holders(&on);
        log(&format!(
            "M.2 SSD: PS5 OS has {from} on {on}; in use by: {}",
            if h.is_empty() { "nothing".into() } else { h.join("; ") }
        ));
    }
}

/// Unmounts PS5 OS's volumes on the M.2 SSD, mounts of them first (shcheglovnd/ps5-m2unmount
/// unmounts the volume alone). Linux starts from rest mode, so PS5 OS never unmounts them,
/// and without this its next boot repairs the M.2. Never forced. False if one stays mounted.
pub fn unmount_m2() -> bool {
    unsafe { sync() };
    let mut ok = true;
    for (from, on) in m2_mounts() {
        let on_s = on.to_string_lossy();
        for (f, o) in inner_mounts(&on_s) {
            let r = if unsafe { unmount(o.as_ptr(), 0) } == 0 {
                "unmounted".into()
            } else {
                format!("stays: {}", std::io::Error::last_os_error())
            };
            log(&format!("M.2 SSD: {f} on {}: {r}", o.to_string_lossy()));
        }
        if unsafe { unmount(on.as_ptr(), 0) } == 0 {
            log(&format!("M.2 SSD: unmounted {on_s} ({from})"));
        } else {
            let err = std::io::Error::last_os_error();
            log(&format!("M.2 SSD: {on_s} ({from}) stays mounted: {err}; in use by: {}", holders(&on_s).join("; ")));
            ok = false;
        }
    }
    ok
}
