//! psboot.ps5.boot_logs=1: the shim's log and psboot's kernel log, kept in psboot's directory on the FAT with the
//! boot files at each boot: the OS reads them after the kexec, and so does a computer the USB drive is put into.
use crate::{fat, firmware};
use psboot::disk::{hibernated, mount_at, umount};
use psboot::{Boot, Plugin, log};
use std::ffi::CStr;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;

/// Where the shim leaves its log (uboot_shim::SCRATCH): "PS5SHIM1", the text's length (u32), the text from +16.
const SHIM_LOG: u64 = 0x8d_0000;
const SHIM_LOG_SIZE: usize = 0x1_0000;
const SHIM_KEPT: &str = "shim.log";
const DMESG_KEPT: &str = "dmesg.txt";
/// The most of the kernel's log kept, its end: more than its ring buffer holds.
const DMESG_MAX: usize = 256 << 10;
/// Where the FAT is mounted to keep them.
const AT: &str = "/run/psboot-ps5-logs";
const AT_C: &CStr = c"/run/psboot-ps5-logs";
/// Where an older stage-1 kept them, in the deployment's /var.
const OLD: [&str; 2] = ["lib/psboot-ps5/shim.log", "lib/psboot-ps5/psboot-dmesg.txt"];
const FLAGS: libc::c_ulong = libc::MS_NODEV | libc::MS_NOSUID | libc::MS_NOEXEC;

/// This kernel's log as dmesg prints it, from /dev/kmsg ("<prio>,<seq>,<usec>,<flags>;<text>").
fn dmesg() -> io::Result<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut kmsg = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg")?;
    let mut out = String::new();
    let mut rec = vec![0; 8192];
    loop {
        let n = match kmsg.read(&mut rec) {
            Ok(n) => n,
            // EPIPE: a record overwritten before it was read.
            Err(e) if e.raw_os_error() == Some(libc::EPIPE) => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e),
        };
        let rec = String::from_utf8_lossy(&rec[..n]);
        let Some((head, text)) = rec.split_once(';') else { continue };
        let us = head.split(',').nth(2).and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
        // Continuation lines (" KEY=value") are left out.
        let text = text.lines().next().unwrap_or("");
        out.push_str(&format!("[{:5}.{:06}] {text}\n", us / 1_000_000, us % 1_000_000));
    }
    Ok(out)
}

fn shim_log() -> io::Result<Vec<u8>> {
    let mem = File::open("/dev/mem")?;
    let mut head = [0; 16];
    mem.read_exact_at(&mut head, SHIM_LOG)?;
    if &head[..8] != b"PS5SHIM1" {
        return Err(io::Error::other("no shim log"));
    }
    let n = (u32::from_le_bytes(head[8..12].try_into().unwrap()) as usize).min(SHIM_LOG_SIZE - 16);
    let mut text = vec![0; n];
    mem.read_exact_at(&mut text, SHIM_LOG + 16)?;
    Ok(text)
}

/// psboot's lines with "Wi-Fi" in them that name no network.
const WIFI_SAID: [&str; 5] = [
    "Wi-Fi: no wpa_supplicant",
    "Looking for Wi-Fi networks…",
    "kept the Wi-Fi firmware in /var",
    "could not keep the Wi-Fi firmware in /var",
    "removed the Wi-Fi networks an older stage-1 kept in /var",
];

/// Whether `t` is `<b><sep><b>…` six times, two hex digits each: a hardware address.
fn address_at(t: &[u8]) -> bool {
    t.len() >= 17
        && (0..17).all(|i| if i % 3 == 2 { t[i] == t[2] && b":-".contains(&t[i]) } else { t[i].is_ascii_hexdigit() })
}

/// A line a FAT is not to have, which anyone holding the USB drive reads: one that names a Wi-Fi network (psboot's
/// that ask for or join one, list the networks around or may name one; any other line with "Wi-Fi"), one with a
/// hardware address (a Bluetooth adapter's or pad's, a Wi-Fi access point's), and the kernel's of a Bluetooth pad
/// (bus 0005), which carry its name from the pairing.
fn private(line: &str) -> bool {
    let said = line.split_once("psboot-ps5: ").map(|(_, s)| s);
    let wifi = line.contains("Wi-Fi") && !said.is_some_and(|s| WIFI_SAID.contains(&s) || interface_wifi(s));
    let b = line.as_bytes();
    wifi || line.contains("Passphrase for ")
        || line.contains("Connecting to ")
        || line.contains("0005:")
        || (0..b.len()).any(|i| address_at(&b[i..]))
}

/// "Wi-Fi: no control socket for <interface>" and "Wi-Fi: <interface>, <n> networks known".
fn interface_wifi(s: &str) -> bool {
    let link = |l: &str| !l.is_empty() && l.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c));
    if let Some(l) = s.strip_prefix("Wi-Fi: no control socket for ") {
        return link(l);
    }
    let known =
        s.strip_prefix("Wi-Fi: ").and_then(|r| r.strip_suffix(" networks known")).and_then(|r| r.split_once(", "));
    known.is_some_and(|(l, n)| link(l) && !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

/// `text` without its [`private`] lines, at most `max` bytes of them: the last whole lines.
fn public(text: &str, max: usize) -> Vec<u8> {
    let mut out: String = text.lines().filter(|l| !private(l)).flat_map(|l| [l, "\n"]).collect();
    if out.len() > max {
        let cut = out.len() - max;
        // A line that starts at the cut is whole.
        let cut = out.as_bytes()[cut - 1..].iter().position(|&c| c == b'\n').map_or(out.len(), |n| cut + n);
        out.drain(..cut);
    }
    out.into_bytes()
}

/// Of `logs`, the ones that `dir` does not hold as they are.
fn changed<'a>(dir: &Path, logs: &'a [(&'a str, Vec<u8>)]) -> Vec<&'a (&'a str, Vec<u8>)> {
    logs.iter().filter(|(name, data)| fs::read(dir.join(name)).ok().as_ref() != Some(data)).collect()
}

/// Whether `name` in `dir` may share its clusters with the copy it was renamed from, which is there too with the same
/// text: vfat renames in two steps, the new name's entry first, and the power went between them. Removing either
/// would free the other's clusters; only fsck.fat puts that right.
fn shared(dir: &Path, name: &str) -> bool {
    let new = dir.join(format!(".{name}.new"));
    matches!((fs::read(new), fs::read(dir.join(name))), (Ok(a), Ok(b)) if a == b)
}

/// Each of `logs` in `dir`, each beside the one there and renamed over it, synced with the directory.
fn write(dir: &Path, logs: &[&(&str, Vec<u8>)]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    logs.iter().try_for_each(|(name, data)| psboot_core::config::replace(&dir.join(name), data))
}

/// Whether the file system on the block device `dev` (major:minor) is mounted read-write somewhere, in mountinfo.
fn writable_in(info: &str, dev: &str) -> bool {
    info.lines().filter(|l| l.split(' ').nth(2) == Some(dev)).any(|l| {
        let options = l.split_once(" - ").and_then(|(_, fs)| fs.split(' ').nth(2));
        options.is_some_and(|o| o.split(',').any(|o| o == "rw"))
    })
}

/// Something else has `dev` mounted read-write: not to be written under it, nor made read-only.
fn in_use(dev: &Path) -> bool {
    let Ok(rdev) = fs::metadata(dev).map(|m| m.rdev()) else { return false };
    let id = format!("{}:{}", libc::major(rdev), libc::minor(rdev));
    fs::read_to_string("/proc/self/mountinfo").is_ok_and(|info| writable_in(&info, &id))
}

fn remount(flags: libc::c_ulong) -> io::Result<()> {
    let r = unsafe {
        libc::mount(std::ptr::null(), AT_C.as_ptr(), std::ptr::null(), libc::MS_REMOUNT | flags, std::ptr::null())
    };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// `logs` in psboot's directory `dir` on the FAT `dev`, which is read-write only while they are written, each
/// synchronously, and is left unmounted, or read-only where it was mounted already (composefs' entries on /mnt).
/// The names of those written: none when it has them already.
fn keep<'a>(dev: &Path, dir: &Path, logs: &'a [(&'a str, Vec<u8>)]) -> Result<Vec<&'a str>, String> {
    if logs.is_empty() {
        return Ok(vec![]);
    }
    if hibernated() {
        return Err("the system hibernated".into());
    }
    if in_use(dev) {
        return Err(format!("{} is mounted read-write", dev.display()));
    }
    fs::create_dir_all(AT).map_err(|e| format!("{AT}: {e}"))?;
    mount_at(dev, AT, libc::MS_RDONLY | FLAGS).map_err(|e| format!("{}: {e}", dev.display()))?;
    let at = Path::new(AT).join(dir);
    let (cut, new): (Vec<_>, Vec<_>) = changed(&at, logs).into_iter().partition(|l| shared(&at, l.0));
    for (name, _) in cut {
        let file = dir.join(name);
        log!("{}: not written: it may share its clusters with .{name}.new; run fsck.fat", file.display());
    }
    let r = match new.is_empty() {
        true => Ok(vec![]),
        // MS_SYNCHRONOUS: each change on the disk before the next, the rename too (FAT has no journal).
        false => remount(libc::MS_SYNCHRONOUS | FLAGS)
            .and_then(|()| write(&at, &new))
            .map(|()| new.iter().map(|l| l.0).collect())
            .map_err(|e| format!("{}: {e}", dir.display())),
    };
    if !new.is_empty()
        && let Err(e) = remount(libc::MS_RDONLY | FLAGS)
    {
        log!("{AT}: read-only again: {e}");
    }
    umount(AT_C);
    r
}

pub struct BootLogs;

impl Plugin for BootLogs {
    fn name(&self) -> &'static str {
        "ps5-boot-logs"
    }

    fn options(&self) -> &'static [&'static str] {
        &["ps5.boot_logs"]
    }

    fn prepare(&self, b: &mut Boot) {
        if let Some(var) = firmware::var(&b.options) {
            firmware::forget(&var, &OLD, "the boot logs");
        }
        if psboot_core::option("ps5.boot_logs").as_deref() != Some("1") {
            return;
        }
        let Some((dev, dir)) = fat::home() else {
            return log!("no FAT with the boot files: the boot logs are not kept");
        };
        let mut logs = vec![];
        if let Ok(text) = shim_log() {
            logs.push((SHIM_KEPT, public(&String::from_utf8_lossy(&text), SHIM_LOG_SIZE)));
        }
        if let Ok(text) = dmesg() {
            logs.push((DMESG_KEPT, public(&text, DMESG_MAX)));
        }
        match keep(&dev, &dir, &logs) {
            Ok(names) if names.is_empty() => {}
            Ok(names) => log!("kept {} in {} on {}", names.join(" and "), dir.display(), dev.display()),
            Err(e) => log!("the boot logs are not kept: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
[    0.000000] Linux version 6.18.4
[    1.500000] psboot-ps5: Wi-Fi: wlan0, 2 networks known
[    1.600000] psboot-ps5: Wi-Fi networks: Home, Neighbours 5G, Other network…
[    1.700000] psboot-ps5: Passphrase for Home?
[    1.800000] psboot-ps5: Connecting to Home…
[    1.900000] psboot-ps5: Wi-Fi: connected to Home
[    2.000000] psboot-ps5: Wi-Fi: Home: Wrong passphrase (reason=15)
[    2.100000] psboot-ps5: Wi-Fi: wpa_supplicant did not take Home
[    2.200000] psboot-ps5: Wi-Fi: connected to wlan0, 2 networks known
[    2.300000] psboot-ps5: Wi-Fi: no control socket for wlan0
[    2.400000] psboot-ps5: Bluetooth: A0:5A:5E:01:02:03 paired, switch the pad on (adapter 00:11:22:33:44:55)
[    2.500000] input: Wireless Controller as /devices/pci0000:00/hci0/hci0:256/0005:054C:0CE6.0001/input/input7
[    2.600000] playstation 0005:054C:0CE6.0001: hidraw0: BLUETOOTH HID v1.00 Gamepad [Wireless Controller] on 00:11:22:33:44:55
[    2.700000] wlan: Connected to bssid 0a-1b-2c-3d-4e-5f successfully
[    2.800000] ps5-install: not joining the Wi-Fi Home: no such network
[    2.900000] psboot-ps5: Looking for Wi-Fi networks…
[    3.000000] psboot-ps5: Network name?
[    3.100000] psboot-ps5: booting Fedora Linux 44 at 12:34:56
";

    #[test]
    fn no_network_names_addresses_or_pads() {
        let kept = String::from_utf8(public(LOG, usize::MAX)).unwrap();
        let want = "\
[    0.000000] Linux version 6.18.4
[    1.500000] psboot-ps5: Wi-Fi: wlan0, 2 networks known
[    2.300000] psboot-ps5: Wi-Fi: no control socket for wlan0
[    2.900000] psboot-ps5: Looking for Wi-Fi networks…
[    3.000000] psboot-ps5: Network name?
[    3.100000] psboot-ps5: booting Fedora Linux 44 at 12:34:56
";
        assert_eq!(kept, want);
        for s in ["Home", "Neighbours", "A0:5A", "00:11:22", "0a-1b", "Wireless Controller"] {
            assert!(!kept.contains(s), "{s}");
        }
    }

    #[test]
    fn the_last_whole_lines() {
        let text = "one\ntwo\nthree\n";
        assert_eq!(public(text, 100), text.as_bytes());
        assert_eq!(public(text, 6), b"three\n");
        assert_eq!(public(text, 9), b"three\n", "not part of two");
        assert_eq!(public(text, 10), b"two\nthree\n");
        assert_eq!(public(text, 4), b"");
        assert_eq!(public("aé\nb\n", 3), b"b\n", "cut in a character");
    }

    #[test]
    fn read_write_mounts() {
        let info = "\
36 1 8:2 / /mnt ro,relatime - ext4 /dev/sda2 ro
37 1 8:1 / /mnt ro,relatime - vfat /dev/sda1 ro,fmask=0022
38 1 8:3 / /fat ro,relatime - vfat /dev/sda3 rw,fmask=0022
";
        assert!(!writable_in(info, "8:1"));
        assert!(writable_in(info, "8:3"), "read-only here, read-write elsewhere: the super block's");
        assert!(!writable_in(info, "8:4"));
    }

    #[test]
    fn written_beside_and_renamed_only_when_changed() {
        let d = std::env::temp_dir().join(format!("psboot-ps5-logs-{}", std::process::id()));
        let dir = d.join("psboot");
        let logs = [(SHIM_KEPT, b"shim\n".to_vec()), (DMESG_KEPT, b"kernel\n".to_vec())];
        let names = |n: &[&(&str, Vec<u8>)]| n.iter().map(|l| l.0.to_string()).collect::<Vec<_>>();
        assert_eq!(names(&changed(&dir, &logs)), [SHIM_KEPT, DMESG_KEPT], "none there");
        write(&dir, &changed(&dir, &logs)).unwrap();
        assert_eq!(fs::read(dir.join(SHIM_KEPT)).unwrap(), b"shim\n");
        assert!(changed(&dir, &logs).is_empty(), "a warm reboot's same logs");
        let before = fs::metadata(dir.join(SHIM_KEPT)).unwrap().ino();
        // What a power cut while writing leaves.
        fs::write(dir.join(".dmesg.txt.new"), "half").unwrap();
        assert!(!shared(&dir, DMESG_KEPT));
        let logs = [(SHIM_KEPT, b"shim\n".to_vec()), (DMESG_KEPT, b"next boot\n".to_vec())];
        assert_eq!(names(&changed(&dir, &logs)), [DMESG_KEPT]);
        write(&dir, &changed(&dir, &logs)).unwrap();
        assert_eq!(fs::read(dir.join(DMESG_KEPT)).unwrap(), b"next boot\n");
        assert_eq!(fs::metadata(dir.join(SHIM_KEPT)).unwrap().ino(), before, "not written again");
        let mut there: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        there.sort();
        assert_eq!(there, [DMESG_KEPT, SHIM_KEPT]);
        // And one cut off while renamed.
        fs::copy(dir.join(SHIM_KEPT), dir.join(".shim.log.new")).unwrap();
        assert!(shared(&dir, SHIM_KEPT) && !shared(&dir, DMESG_KEPT));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_old_ones_leave_var() {
        let var = std::env::temp_dir().join(format!("psboot-ps5-old-logs-{}", std::process::id()));
        fs::create_dir_all(var.join("lib/psboot-ps5")).unwrap();
        for f in OLD.iter().chain(&[firmware::KEPT_PAIRINGS]) {
            fs::write(var.join(f), "x").unwrap();
        }
        firmware::forget(&var, &OLD, "the boot logs");
        assert!(OLD.iter().all(|f| !var.join(f).exists()));
        assert!(var.join(firmware::KEPT_PAIRINGS).exists(), "the rest of /var/lib/psboot-ps5 stays");
        fs::remove_dir_all(&var).unwrap();
    }
}
