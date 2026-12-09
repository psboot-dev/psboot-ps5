//! What Linux needs and cannot read itself, as a cpio archive the loader puts in front of the initrd.
use serde_json::{Value, json};
use std::path::Path;
use zeroize::Zeroize;

const WIFI_FW: (&str, &str) = ("lib/nxp/pcieuartiw620_combo_v1.bin", "lib/firmware/nxp/pcieuartiw620_combo_v1.bin");
/// The pairings as ps5-linux-loader's export names them, at the archive's root.
pub const BT_SYNC: &str = "ps5-bt-sync.json";
const VIOLA: [&str; 8] = ["ce", "me", "mec", "mec2", "pfp", "rlc", "sdma", "sdma1"];

/// A newc archive of `files` (name, mode, data), with the directories above them.
pub fn cpio(files: &[(&str, u32, &[u8])]) -> Vec<u8> {
    let mut entries: Vec<(&str, u32, &[u8])> = vec![];
    for &(name, mode, data) in files {
        for (i, _) in name.match_indices('/') {
            if !entries.iter().any(|e| e.0 == &name[..i]) {
                entries.push((&name[..i], 0o40755, &[]));
            }
        }
        entries.push((name, mode, data));
    }
    let mut out = Vec::new();
    let trailer = (0, ("TRAILER!!!", 0, &[][..]));
    for (ino, (name, mode, data)) in entries.into_iter().enumerate().map(|(i, e)| (i + 1, e)).chain([trailer]) {
        let nlink = if mode & 0o40000 != 0 { 2 } else { 1 };
        // ino, mode, uid, gid, nlink, mtime, filesize, 4 x dev, namesize, check
        out.extend(b"070701");
        for v in [ino, mode as usize, 0, 0, nlink, 0, data.len(), 0, 0, 0, 0, name.len() + 1, 0] {
            out.extend(format!("{v:08X}").bytes());
        }
        out.extend(name.bytes().chain([0]));
        out.resize(out.len().next_multiple_of(4), 0);
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

fn read(dir: &Path, name: &str, max: usize) -> Option<Vec<u8>> {
    std::fs::read(dir.join(name)).ok().filter(|b| !b.is_empty() && b.len() <= max)
}

pub const BT_SLOT_SIZE: usize = 1000;

/// One registry slot as ps5-bt-sync has a pairing, as ps5-linux-loader's bluetooth.c reads it: the address
/// at 0 (6 bytes, reversed), the device class at 8 (3), the link key at 16 (16), flags at 32, the name at 128.
/// Err: a pairing that makes no sense; None: no pairing.
fn pairing(slot: &[u8]) -> Result<Option<Value>, ()> {
    let Some(s) = slot.get(..256) else { return Err(()) };
    if s[32] & 0x40 == 0 {
        return Ok(None);
    }
    let sane = |b: &[u8]| b.iter().any(|&c| c != 0) && b.iter().any(|&c| c != 0xff);
    let name = &s[128..256];
    let name = &name[..name.iter().position(|&c| c == 0).ok_or(())?];
    let class = u32::from_le_bytes([s[8], s[9], s[10], 0]);
    if !sane(&s[..6]) || s[6..8] != [0, 0] || !sane(&s[16..32]) || class == 0 || name.is_empty() {
        return Err(());
    }
    if name.iter().any(|&c| c < 0x20 || c == 0x7f) {
        return Err(());
    }
    let hex = |b: &[u8], sep: &str| b.iter().map(|c| format!("{c:02X}")).collect::<Vec<_>>().join(sep);
    let peer: Vec<u8> = s[..6].iter().rev().copied().collect();
    Ok(Some(json!({
        "peer": hex(&peer, ":"),
        "name": String::from_utf8_lossy(name),
        "type": 4,
        "class": class,
        "key": hex(&s[16..32], ""),
    })))
}

/// The PS5 OS's Bluetooth pairings and how many make no sense; None: the registry has none to read.
fn pairings() -> Option<(Vec<Value>, usize)> {
    let mut slots = crate::ps5os::bluetooth_slots();
    if slots.is_empty() {
        return None;
    }
    let (mut devices, mut skipped) = (vec![], 0);
    for slot in &mut slots {
        match pairing(slot) {
            Ok(d) => devices.extend(d),
            Err(()) => skipped += 1,
        }
        slot.zeroize();
    }
    Some((devices, skipped))
}

/// Wi-Fi networks for Linux, the one typed on the page first, then the PS5 OS's, each name once.
fn networks() -> Vec<Value> {
    let mut out: Vec<(String, Option<String>)> = crate::settings::typed_wifi().into_iter().collect();
    for n in crate::ps5os::networks() {
        if !out.iter().any(|o| o.0 == n.0) {
            out.push(n);
        }
    }
    out.into_iter()
        .map(|(ssid, psk)| match psk {
            Some(psk) => json!({ "ssid": ssid, "psk": psk }),
            None => json!({ "ssid": ssid }),
        })
        .collect()
}

/// psboot/connection.json: the pairings and the Wi-Fi networks.
fn connection(devices: &[Value]) -> Vec<u8> {
    let mut out = serde_json::to_vec(&json!({ "version": 2, "devices": devices, "networks": networks() })).unwrap();
    out.push(b'\n');
    out
}

/// ps5-bt-sync.json as ps5-linux-loader writes it, for the OS's ps5-bt-sync.
fn bt_sync(devices: &[Value], skipped: usize) -> Vec<u8> {
    let v = json!({ "version": 2, "adapter": null, "devices": devices, "skipped": skipped });
    let mut out = serde_json::to_vec(&v).unwrap();
    out.push(b'\n');
    out
}

/// The archive for boot files in `dir`, after the firmware dump there, with the pairings for stage-1.
/// `from_data_dir`: they are on /data, which Linux cannot read, so the Wi-Fi firmware goes in too.
pub fn archive(dir: &Path, from_data_dir: bool) -> Vec<u8> {
    let pairings = pairings();
    let devices = pairings.as_ref().map_or(&[][..], |(d, _)| d);
    let mut files: Vec<(String, u32, Vec<u8>)> = vec![];
    if let Some((devices, skipped)) = &pairings {
        files.push((BT_SYNC.into(), 0o100600, bt_sync(devices, *skipped)));
    }
    if from_data_dir && let Some(b) = read(dir, WIFI_FW.0, 4 << 20) {
        files.push((WIFI_FW.1.into(), 0o100644, b));
    }
    let viola: Vec<_> = VIOLA.iter().map(|n| format!("lib/firmware/amdgpu/viola_{n}.bin")).collect();
    let viola: Option<Vec<_>> = viola.into_iter().map(|n| read(dir, &n, 1 << 20).map(|b| (n, 0o100644, b))).collect();
    files.extend(viola.unwrap_or_default());
    // Linux on the PS5 has no clock before the network, and the installer's TLS needs one.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    files.push(("ps5-install.time".into(), 0o100644, format!("{now}\n").into_bytes()));
    files.push(("psboot/connection.json".into(), 0o100600, connection(devices)));
    let refs: Vec<_> = files.iter().map(|(n, m, b)| (n.as_str(), *m, b.as_slice())).collect();
    let out = cpio(&refs);
    files.iter_mut().for_each(|f| f.2.zeroize());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_as_the_loader_reads_it() {
        let slots = crate::ps5os::bluetooth_slots();
        let pad = json!({
            "peer": "A0:5A:5E:01:02:03",
            "name": "Wireless Controller",
            "type": 4,
            "class": 0x2508,
            "key": "11111111111111111111111111111111",
        });
        assert_eq!(pairing(&slots[0]), Ok(Some(pad)));
        assert_eq!(pairing(&slots[1]), Ok(None), "removed");
        assert_eq!(pairing(&slots[2]), Ok(None), "empty");
        let mut bad = slots[0].clone();
        bad[16..32].fill(0xff);
        assert_eq!(pairing(&bad), Err(()), "no key");
        bad = slots[0].clone();
        bad[130] = b'\n';
        assert_eq!(pairing(&bad), Err(()), "a control character in the name");
        bad = slots[0].clone();
        bad[128..256].fill(b'a');
        assert_eq!(pairing(&bad), Err(()), "a name without its end");
    }
}
