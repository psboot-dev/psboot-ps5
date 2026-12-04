//! The GPU's display registers as `<block> <dword offset> <value>` lines, read through
//! BAR5: the DCN 2.0.1 blocks of a picture and MMHUB's apertures. For the picture U-Boot is to show
//! (`ps5boot dump-display <file>` in the OS; stage-1 takes them before amdgpu loads with
//! psboot.ps5.dump_display=1). Only registers Linux names: reading others has powered the PS5 off.
//! Each block is synced to the file, so a dump that stops shows the block it stopped in.
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::{fs, ptr};

include!("regdump_regs.rs");

fn gpu() -> io::Result<PathBuf> {
    let read = |p: &PathBuf, n: &str| fs::read_to_string(p.join(n)).unwrap_or_default();
    fs::read_dir("/sys/bus/pci/devices")?
        .flatten()
        .map(|d| d.path())
        .find(|p| read(p, "vendor").trim() == "0x1002" && read(p, "class").starts_with("0x03"))
        .ok_or_else(|| io::Error::other("no AMD GPU"))
}

pub fn dump(to: &Path) -> io::Result<()> {
    let dev = gpu()?;
    let cfg = fs::read(dev.join("config"))?;
    let bar = fs::File::open(dev.join("resource5"))?;
    let len = bar.metadata()?.len() as usize;
    let m = unsafe { libc::mmap(ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, bar.as_raw_fd(), 0) };
    if m == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    let mut out = fs::File::create(to)?;
    let r = (|| {
        writeln!(out, "# {} pci command {:02x}{:02x}", dev.display(), cfg[5], cfg[4])?;
        let mut block = "";
        for &(b, first, n) in RUNS {
            if b != block {
                out.sync_data()?;
                block = b;
            }
            for a in (first..first + n).filter(|&a| (a as usize + 1) * 4 <= len) {
                let v = unsafe { ptr::read_volatile((m as *const u32).add(a as usize)) };
                writeln!(out, "{b} {a:05x} {v:08x}")?;
            }
        }
        out.sync_data()
    })();
    unsafe { libc::munmap(m, len) };
    r
}
