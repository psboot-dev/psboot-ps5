//! `psboot-ps5 import-pairings`: the PS5 OS's Bluetooth pairings, which the loader handed over and stage-1 passed on
//! in memory ([`HANDED_ON`]), into BlueZ's storage before bluetoothd starts; for an image without ps5-bt-sync, by the
//! platform kernel's bundle (platform/run). Only added: no pairing of the OS is read for anything else or removed.
use crate::firmware::{HANDED_ON, KEPT_PAIRINGS, copy};
use psboot::log;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

const BLUEZ: &str = "/var/lib/bluetooth";
/// A digest a line of each pairing handed over last: one made in the OS since is not replaced by the one before it.
/// An older version's is one digest, of the whole file.
const IMPORTED: &str = "/var/lib/psboot-ps5/pairings.imported";

/// A pairing as ps5-linux-loader hands it over.
struct Device {
    peer: String,
    name: String,
    class: u32,
    kind: u8,
    key: String,
}

impl Device {
    fn digest(&self) -> String {
        psboot_images::oci::digest(format!("{} {} {}", self.peer, self.kind, self.key).as_bytes())
    }
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn device(j: &serde_json::Value) -> Option<Device> {
    let text = |k: &str| j[k].as_str();
    let peer = text("peer")?.to_ascii_uppercase();
    let key = text("key")?.to_ascii_uppercase();
    let name = text("name").unwrap_or("Device").to_string();
    let bytes: Vec<&str> = peer.split(':').collect();
    let ok = bytes.len() == 6
        && bytes.iter().all(|b| hex(b, 2))
        && hex(&key, 32)
        && (1..=248).contains(&name.len())
        && !name.contains(char::is_control);
    let (class, kind) = (j["class"].as_u64().unwrap_or(0), j["type"].as_u64()?);
    let known = class <= 0xff_ffff && kind <= 8;
    (ok && known).then_some(Device { peer, name, class: class as u32, kind: kind as u8, key })
}

/// `key` of `[section]` in the INI file `lines` to `value`; one there stays when `keep`.
fn set(lines: &mut Vec<String>, section: &str, key: &str, value: &str, keep: bool) {
    let head = format!("[{section}]");
    let start = lines.iter().position(|l| l.trim() == head).unwrap_or_else(|| {
        if lines.last().is_some_and(|l| !l.is_empty()) {
            lines.push(String::new());
        }
        lines.push(head);
        lines.len() - 1
    }) + 1;
    let end = lines[start..].iter().position(|l| l.starts_with('[')).map_or(lines.len(), |n| start + n);
    let line = format!("{key}={value}");
    match lines[start..end].iter().position(|l| l.split_once('=').is_some_and(|(k, _)| k.trim() == key)) {
        Some(_) if keep => {}
        Some(n) => lines[start + n] = line,
        None => {
            let last = lines[start..end].iter().rposition(|l| !l.trim().is_empty()).map_or(start, |n| start + n + 1);
            lines.insert(last, line);
        }
    }
}

/// BlueZ's `info` file of the device: `old` with the pairing, or None when it has that already.
fn info(old: &str, d: &Device) -> Option<String> {
    let mut lines: Vec<String> = old.lines().map(String::from).collect();
    set(&mut lines, "General", "Name", &d.name, true);
    set(&mut lines, "General", "Class", &format!("0x{:06x}", d.class), true);
    set(&mut lines, "General", "SupportedTechnologies", "BR/EDR;", true);
    set(&mut lines, "General", "Trusted", "true", false);
    // A peripheral (keyboard, pad, pointer): HID and PnP, which bluetoothd takes its connection by.
    if d.class & 0x1f00 == 0x0500 {
        let hid = "00001124-0000-1000-8000-00805f9b34fb;00001200-0000-1000-8000-00805f9b34fb;";
        set(&mut lines, "General", "Services", hid, true);
    }
    set(&mut lines, "LinkKey", "Key", &d.key, false);
    set(&mut lines, "LinkKey", "Type", &d.kind.to_string(), false);
    set(&mut lines, "LinkKey", "PINLength", "0", false);
    let new = lines.join("\n") + "\n";
    (new != old).then_some(new)
}

/// The pairings of `json` that `was`, the text of [`IMPORTED`], does not have, and its next text.
fn new_ones(json: &[u8], was: Option<&str>) -> serde_json::Result<(Vec<Device>, String)> {
    let j: serde_json::Value = serde_json::from_slice(json)?;
    let mut devices: Vec<Device> = j["devices"].as_array().into_iter().flatten().filter_map(device).collect();
    let text = devices.iter().map(|d| d.digest() + "\n").collect();
    let was = was.unwrap_or_default();
    let all = was.trim() == psboot_images::oci::digest(json);
    devices.retain(|d| !all && !was.lines().any(|l| l == d.digest()));
    Ok((devices, text))
}

/// The pairings under the storage `bluez` for the adapter; how many were written.
fn import(bluez: &Path, adapter: &str, devices: &[Device]) -> io::Result<usize> {
    let mut n = 0;
    for d in devices {
        let file = bluez.join(adapter).join(&d.peer).join("info");
        let old = match fs::read_to_string(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            r => r?,
        };
        if let Some(new) = info(&old, d) {
            if !old.is_empty() {
                copy(bluez, old.as_bytes(), &file.with_file_name("info.before-ps5"), 0o600)?;
            }
            copy(bluez, new.as_bytes(), &file, 0o600)?;
            n += 1;
        }
    }
    Ok(n)
}

/// An answer to a command of the kernel's Bluetooth management interface (mgmt-api.txt).
fn mgmt(fd: &OwnedFd, op: u16, index: u16) -> io::Result<Vec<u8>> {
    let b: Vec<u8> = [op, index, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
    if unsafe { libc::send(fd.as_raw_fd(), b.as_ptr().cast(), b.len(), 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut r = [0u8; 1024];
    loop {
        let n = unsafe { libc::recv(fd.as_raw_fd(), r.as_mut_ptr().cast(), r.len(), 0) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let u = |i: usize| u16::from_le_bytes([r[i], r[i + 1]]);
        // Command complete or status, of this command.
        if n >= 9 && matches!(u(0), 1 | 2) && u(2) == index && u(6) == op {
            return match r[8] {
                0 => Ok(r[9..n as usize].to_vec()),
                s => Err(io::Error::other(format!("Bluetooth command {op:#06x}: status {s:#04x}"))),
            };
        }
    }
}

/// The addresses of the adapters that have one, as BlueZ names their directories.
fn adapters() -> io::Result<Vec<String>> {
    let fd = unsafe { libc::socket(libc::AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, 1) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let tv = libc::timeval { tv_sec: 5, tv_usec: 0 };
    let len = size_of::<libc::timeval>() as _;
    unsafe { libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&raw const tv).cast(), len) };
    // struct sockaddr_hci: no device, the control channel.
    let sa = [libc::AF_BLUETOOTH as u16, 0xffff, 3];
    if unsafe { libc::bind(fd.as_raw_fd(), sa.as_ptr().cast(), 6) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let list = mgmt(&fd, 0x0003, 0xffff)?;
    let mut out = vec![];
    for i in list.get(2..).unwrap_or_default().as_chunks::<2>().0 {
        let a = mgmt(&fd, 0x0004, u16::from_le_bytes(*i))?;
        let Some(a) = a.get(..6).filter(|a| a.iter().any(|b| *b != 0)) else { continue };
        out.push(a.iter().rev().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"));
    }
    Ok(out)
}

/// The PS5's adapter, which may still load its firmware.
fn adapter() -> Result<String, String> {
    let mut last = String::new();
    for _ in 0..20 {
        match adapters() {
            Ok(a) if a.len() == 1 => return Ok(a[0].clone()),
            Ok(a) if a.is_empty() => last = "no Bluetooth adapter".into(),
            Ok(a) => return Err(format!("{} Bluetooth adapters: not known which is the PS5's", a.len())),
            Err(e) => last = e.to_string(),
        }
        sleep(Duration::from_millis(500));
    }
    Err(last)
}

/// Imports what stage-1 handed on, each pairing once; `psboot-ps5 load` hands it to the next psboot from there. A copy stage-1 kept in
/// /var, for the ps5-* image this system was before, goes.
pub fn run() -> Result<(), String> {
    let handed = Path::new("/run").join(HANDED_ON);
    let json = fs::read(&handed).map_err(|e| format!("{}: {e}", handed.display()))?;
    let was = fs::read_to_string(IMPORTED).ok();
    let (new, imported) = new_ones(&json, was.as_deref()).map_err(|e| format!("{}: {e}", handed.display()))?;
    if was.as_ref() == Some(&imported) {
        return Ok(());
    }
    if !new.is_empty() {
        let n = import(Path::new(BLUEZ), &adapter()?, &new).map_err(|e| format!("{BLUEZ}: {e}"))?;
        log!("{n} of the PS5's Bluetooth pairings imported");
    }
    match fs::remove_file(Path::new("/var").join(KEPT_PAIRINGS)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(format!("{KEPT_PAIRINGS}: {e}")),
        _ => {}
    }
    copy(Path::new("/var"), imported.as_bytes(), Path::new(IMPORTED), 0o600).map_err(|e| format!("{IMPORTED}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const JSON: &str = r#"{"version":2,"adapter":null,"skipped":0,"devices":[
        {"peer":"a0:5a:5e:01:02:03","name":"Wireless Controller","type":4,"class":9480,"key":"00112233445566778899aabbccddeeff"},
        {"peer":"../../etc","name":"x","type":4,"class":0,"key":"00112233445566778899AABBCCDDEEFF"},
        {"peer":"A0:5A:5E:01:02:04","name":"a\n[LinkKey]","type":4,"class":0,"key":"00112233445566778899AABBCCDDEEFF"}]}"#;

    #[test]
    fn imported() {
        let t = std::env::temp_dir().join(format!("psboot-ps5-bluez-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        fs::create_dir_all(&t).unwrap();
        let a = "00:11:22:33:44:55";
        let import = |t: &Path, a: &str, json: &[u8]| import(t, a, &new_ones(json, None).unwrap().0);
        assert_eq!(import(&t, a, JSON.as_bytes()).unwrap(), 1);
        let dir = t.join(a).join("A0:5A:5E:01:02:03");
        let read = |n: &str| fs::read_to_string(dir.join(n)).unwrap();
        let want = "[General]\nName=Wireless Controller\nClass=0x002508\nSupportedTechnologies=BR/EDR;\nTrusted=true\n\
            Services=00001124-0000-1000-8000-00805f9b34fb;00001200-0000-1000-8000-00805f9b34fb;\n\n\
            [LinkKey]\nKey=00112233445566778899AABBCCDDEEFF\nType=4\nPINLength=0\n";
        assert_eq!(read("info"), want);
        assert_eq!(fs::metadata(dir.join("info")).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(t.join(a)).unwrap().count(), 1, "only the valid one");
        assert_eq!(import(&t, a, JSON.as_bytes()).unwrap(), 0, "there already");
        assert!(!dir.join("info.before-ps5").exists());

        // What BlueZ keeps beside it stays, and the file from before.
        let old =
            "[General]\nName=Pad\nAlias=Mine\nTrusted=false\n\n[DeviceID]\nVendor=1356\n\n[LinkKey]\nKey=FF\nType=5\n";
        fs::write(dir.join("info"), old).unwrap();
        assert_eq!(import(&t, a, JSON.as_bytes()).unwrap(), 1);
        let new = read("info");
        for l in ["Name=Pad", "Alias=Mine", "Trusted=true", "Vendor=1356", "Type=4", "PINLength=0"] {
            assert!(new.lines().any(|x| x == l), "{l} in {new}");
        }
        assert!(new.contains("[DeviceID]\nVendor=1356\n\n[LinkKey]\nKey=0011") && !new.contains("Key=FF"), "{new}");
        assert_eq!(read("info.before-ps5"), old);
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn only_new_or_changed_pairings() {
        let json = |pads: &[(u8, u8)]| {
            let pad = |(n, key): &(u8, u8)| {
                format!(r#"{{"peer":"A0:5A:5E:01:02:{n:02X}","type":4,"key":"{}"}}"#, format!("{key:02X}").repeat(16))
            };
            format!(r#"{{"devices":[{}]}}"#, pads.iter().map(pad).collect::<Vec<_>>().join(","))
        };
        let new = |pads: &[(u8, u8)], was: Option<&str>| {
            let (d, text) = new_ones(json(pads).as_bytes(), was).unwrap();
            (d.iter().map(|d| d.peer[15..].to_string()).collect::<Vec<_>>(), text)
        };
        let (first, one) = new(&[(1, 1)], None);
        assert_eq!(first, ["01"]);
        assert_eq!(new(&[(1, 1)], Some(&one)), (vec![], one.clone()));
        let (second, two) = new(&[(1, 1), (2, 2)], Some(&one));
        assert_eq!(second, ["02"], "the first may be paired again in Linux");
        assert_eq!(new(&[(1, 3), (2, 2)], Some(&two)).0, ["01"], "paired again in the PS5 OS");
        assert!(!two.contains(&"01".repeat(16)) && two.lines().count() == 2);

        let old = psboot_images::oci::digest(json(&[(1, 1)]).as_bytes()) + "\n";
        assert_eq!(new(&[(1, 1)], Some(&old)), (vec![], one), "an older version's marker");
        assert_eq!(new(&[(1, 1), (2, 2)], Some(&old)).0, ["01", "02"], "it does not say which");
    }
}
