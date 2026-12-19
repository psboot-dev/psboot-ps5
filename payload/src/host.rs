//! ps5os.rs off the PS5, for the tests.
pub fn toast(msg: &str) {
    eprintln!("toast: {msg}");
}
pub fn power_tick() {}
pub fn random(buf: &mut [u8]) {
    use std::io::Read;
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(buf)).expect("/dev/urandom");
}
pub fn open_browser() {}
pub fn wifi() -> Option<String> {
    None
}
pub fn networks() -> Vec<(String, Option<String>)> {
    vec![("home \"5G\"".into(), Some("pass\\word".into())), ("open".into(), None)]
}
/// A paired DualSense, a removed pairing and an empty slot.
pub fn bluetooth_slots() -> Vec<Vec<u8>> {
    let mut pad = vec![0u8; crate::handoff::BT_SLOT_SIZE];
    pad[..6].copy_from_slice(&[0x03, 0x02, 0x01, 0x5e, 0x5a, 0xa0]);
    pad[8..11].copy_from_slice(&[0x08, 0x25, 0x00]);
    pad[16..32].copy_from_slice(&[0x11; 16]);
    pad[32] = 0x40;
    pad[128..147].copy_from_slice(b"Wireless Controller");
    let mut removed = pad.clone();
    removed[32] = 0;
    vec![pad, removed, vec![0; crate::handoff::BT_SLOT_SIZE]]
}
pub fn dump(_dir: &std::path::Path) {}
/// PSBOOT_M2_BUSY (tests): the M.2 SSD stays mounted, and each try says so in the log.
pub fn unmount_m2() -> bool {
    let busy = crate::registry::test_hook("PSBOOT_M2_BUSY").is_some();
    if busy {
        crate::log("M.2 SSD: stays mounted");
    }
    !busy
}
pub fn m2_report() {}
/// Loopback and a LAN address; PSBOOT_NO_LAN (tests): loopback alone.
pub fn interfaces() -> Vec<(u32, std::net::Ipv4Addr)> {
    let lan = (crate::registry::test_hook("PSBOOT_NO_LAN").is_none()).then_some((0x1, [192, 168, 0, 10].into()));
    [(0x9, std::net::Ipv4Addr::LOCALHOST)].into_iter().chain(lan).collect()
}
