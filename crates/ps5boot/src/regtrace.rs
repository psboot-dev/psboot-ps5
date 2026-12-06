//! psboot.ps5.trace_display=1: every register amdgpu reads and writes from its load in stage-1, where
//! it lights the screen after the loader, and the ICC messages it sends the HDMI bridge on the way.
//! What stage1/shim/display-replay.txt is made from, as `<seconds> <r|w> <dword offset> <value>` and
//! `<seconds> i <bytes>` lines.
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::{fs, ptr};

const T: &str = "/sys/kernel/tracing";

fn set(f: &str, s: &str) -> io::Result<()> {
    fs::write(Path::new(T).join(f), s)
}

fn mount() -> io::Result<()> {
    if !Path::new(T).join("set_event").exists() {
        let at = std::ffi::CString::new(T)?;
        if unsafe { libc::mount(c"tracefs".as_ptr(), at.as_ptr(), c"tracefs".as_ptr(), 0, ptr::null()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Before amdgpu loads: its events once it does, kept from the first (16 MiB a CPU).
pub fn start() -> io::Result<()> {
    mount()?;
    set("buffer_size_kb", "16384")?;
    set("options/overwrite", "0")?;
    // An earlier trace's events out.
    set("trace", "")?;
    // The whole message, up to ICC_MSG_MAX_SIZE, and its length (struct icc_msg).
    let words: String = (0..4).map(|i| format!(" b{i}=+{}(%di):x64[64]", i * 512)).collect();
    let events = "amdgpu:amdgpu_device_wreg:mod:amdgpu amdgpu:amdgpu_device_rreg:mod:amdgpu";
    // The registers without the messages when the kernel cannot probe icc_query.
    let icc = set("kprobe_events", &format!("p:ps5/icc icc_query len=+8(%di):x16{words}"));
    if let Err(e) = &icc {
        psboot::log!("regtrace: no ICC messages: {e}");
    }
    set("set_event", &if icc.is_ok() { format!("{events} ps5:icc") } else { events.into() })?;
    set("tracing_on", "1")
}

/// The header says whether the buffer filled up (entries-in-buffer/entries-written).
pub fn stop(to: &Path) -> io::Result<()> {
    set("tracing_on", "0")?;
    let mut out = BufWriter::new(fs::File::create(to)?);
    for l in BufReader::new(fs::File::open(Path::new(T).join("trace"))?).lines() {
        let l = l?;
        if let Some((head, ev)) = l.split_once(": icc: ") {
            writeln!(out, "{} i {}", head.rsplit(' ').next().unwrap_or(""), icc(ev))?;
            continue;
        }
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
    set("set_event", "")?;
    set("kprobe_events", "")
}

/// `(icc_query+0x0/..) len=0x40 b0={0x..,..} b1=..` as the message's bytes in hex.
fn icc(ev: &str) -> String {
    let len = ev.split_once("len=0x").and_then(|(_, r)| usize::from_str_radix(r.split(' ').next()?, 16).ok());
    let bytes: Vec<u8> = ev
        .split(['{', '}', ','])
        .filter_map(|w| u64::from_str_radix(w.trim().strip_prefix("0x")?, 16).ok())
        .flat_map(u64::to_le_bytes)
        .collect();
    bytes[..len.unwrap_or(0).min(bytes.len())].iter().map(|b| format!("{b:02x}")).collect()
}
