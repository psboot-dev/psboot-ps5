//! The GPU's display registers as `<dword offset> <value>` lines, read through
//! BAR5: DCN 2.0.1, MMHUB 2.0, the clock block and the SMU's mailbox. For the
//! picture U-Boot is to show (`ps5boot dump-display` in the OS; stage-1 takes
//! them before amdgpu loads with psboot.ps5.dump_display=1).
use std::fmt::Write as _;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::{fs, io, ptr};

/// Dword ranges: cyan_skillfish_ip_offset.h bases plus the headers' first and last registers.
const RANGES: [(&str, usize, usize); 5] = [
    ("dcn seg1", 0xc0 + 0x40, 0xc0 + 0xb9),
    ("dcn seg2", 0x34c0 + 0x5b, 0x34c0 + 0x291e),
    ("mmhub", 0x1a000, 0x1a88a),
    ("clk", 0x16c00, 0x16dff),
    ("mp1", 0x16200, 0x162ff),
];

fn gpu() -> io::Result<PathBuf> {
    let read = |p: &PathBuf, n: &str| fs::read_to_string(p.join(n)).unwrap_or_default();
    fs::read_dir("/sys/bus/pci/devices")?
        .flatten()
        .map(|d| d.path())
        .find(|p| read(p, "vendor").trim() == "0x1002" && read(p, "class").starts_with("0x03"))
        .ok_or_else(|| io::Error::other("no AMD GPU"))
}

pub fn dump() -> io::Result<String> {
    let dev = gpu()?;
    let cfg = fs::read(dev.join("config"))?;
    let f = fs::File::open(dev.join("resource5"))?;
    let len = f.metadata()?.len() as usize;
    let m = unsafe { libc::mmap(ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, f.as_raw_fd(), 0) };
    if m == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    let mut out = format!("# {} pci command {:02x}{:02x}\n", dev.display(), cfg[5], cfg[4]);
    for (name, a, b) in RANGES {
        let _ = writeln!(out, "# {name}");
        for i in a..=b.min(len / 4 - 1) {
            let v = unsafe { ptr::read_volatile((m as *const u32).add(i)) };
            let _ = writeln!(out, "{i:05x} {v:08x}");
        }
    }
    unsafe { libc::munmap(m, len) };
    Ok(out)
}
