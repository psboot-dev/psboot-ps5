//! psboot.ps5.trace_display=1: every register amdgpu reads and writes from its load in stage-1, where
//! it lights the screen after the loader. The steps U-Boot is to repeat, as
//! `<seconds> <r|w> <dword offset> <value>` lines.
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::{fs, ptr};

const T: &str = "/sys/kernel/tracing";

fn set(f: &str, s: &str) -> io::Result<()> {
    fs::write(Path::new(T).join(f), s)
}

/// Before amdgpu loads: its events once it does, kept from the first (16 MiB a CPU).
pub fn start() -> io::Result<()> {
    if !Path::new(T).join("set_event").exists() {
        let at = std::ffi::CString::new(T)?;
        if unsafe { libc::mount(c"tracefs".as_ptr(), at.as_ptr(), c"tracefs".as_ptr(), 0, ptr::null()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    set("buffer_size_kb", "16384")?;
    set("options/overwrite", "0")?;
    set("set_event", "amdgpu:amdgpu_device_wreg:mod:amdgpu amdgpu:amdgpu_device_rreg:mod:amdgpu")?;
    set("tracing_on", "1")
}

/// The header says whether the buffer filled up (entries-in-buffer/entries-written).
pub fn stop(to: &Path) -> io::Result<()> {
    set("tracing_on", "0")?;
    let mut out = BufWriter::new(fs::File::create(to)?);
    for l in BufReader::new(fs::File::open(Path::new(T).join("trace"))?).lines() {
        let l = l?;
        let Some((head, ev)) = l.split_once(": amdgpu_device_") else {
            if l.contains("entries") {
                writeln!(out, "{l}")?;
            }
            continue;
        };
        let ts = head.rsplit(' ').next().unwrap_or("");
        let mut f = ev.split([':', ',']).map(|s| s.trim().trim_start_matches("0x"));
        let (Some(op), _, Some(reg), Some(v)) = (f.next(), f.next(), f.next(), f.next()) else { continue };
        let reg = u32::from_str_radix(reg, 16).unwrap_or(0);
        writeln!(out, "{ts} {} {reg:05x} {v}", &op[..1])?;
    }
    out.into_inner()?.sync_all()?;
    set("set_event", "")
}
