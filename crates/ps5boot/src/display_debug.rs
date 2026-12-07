//! psboot.ps5.dump_display / trace_display / trace_modes: what amdgpu does to the display, kept in /var; and
//! the shim's log and psboot's kernel log, kept there on every boot so they can be read without root.
use crate::{fat, firmware, modeset, regdump, regtrace};
use psboot::{Boot, Plugin, log};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Once;

/// The display registers from before amdgpu loaded.
const DUMP: &str = "/tmp/display-psboot.txt";
/// amdgpu's register accesses as it lights the screen.
const TRACE: &str = "/tmp/amdgpu-psboot.txt";
const MODES_LOG: &str = "/tmp/trace-modes.log";
/// Where the shim leaves its log (uboot_shim::SCRATCH): "PS5SHIM1", the text's length (u32), the text from +16.
const SHIM_LOG: u64 = 0x8d_0000;
const SHIM_LOG_SIZE: usize = 0x1_0000;
const SHIM_TMP: &str = "/tmp/shim.log";
const DMESG_TMP: &str = "/tmp/psboot-dmesg.txt";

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

pub struct DisplayDebug;

fn on(key: &str) -> bool {
    psboot_core::option(key).as_deref() == Some("1")
}

impl Plugin for DisplayDebug {
    fn name(&self) -> &'static str {
        "ps5-display-debug"
    }

    fn options(&self) -> &'static [&'static str] {
        &["ps5.dump_display", "ps5.trace_display", "ps5.trace_modes"]
    }

    /// Before the menu's drivers: listed ahead of the plugin that loads them.
    fn load_modules(&self, group: &str) -> Vec<String> {
        if group != "menu" {
            return vec![];
        }
        if on("ps5.dump_display") {
            match regdump::dump(Path::new(DUMP)) {
                Ok(()) => log!("display registers dumped"),
                Err(e) => log!("dump_display: {e}"),
            }
        }
        if on("ps5.trace_display") {
            static ONCE: Once = Once::new();
            ONCE.call_once(|| regtrace::start().unwrap_or_else(|e| log!("trace_display: {e}")));
        }
        vec![]
    }

    fn prepare(&self, b: &mut Boot) {
        let var = firmware::var(&b.options);
        let var = var.as_deref();
        if on("ps5.trace_display") {
            match regtrace::stop(Path::new(TRACE)) {
                Ok(()) => firmware::keep(
                    var,
                    "amdgpu's registers",
                    Path::new(TRACE),
                    "lib/ps5-bootc/amdgpu-psboot.txt",
                    0o644,
                ),
                Err(e) => log!("trace_display: {e}"),
            }
        }
        if on("ps5.trace_modes") {
            let mut notes = vec![format!("/var: {}", var.map_or("not found".into(), |v| v.display().to_string()))];
            let keep = |tmp: &Path, name: &str| {
                let to = format!("lib/ps5-bootc/amdgpu-{name}.txt");
                firmware::keep(var, &format!("the {name} trace"), tmp, &to, 0o644);
            };
            if let Err(e) = modeset::trace(&mut notes, keep) {
                notes.push(e.to_string());
            }
            // Where it went, or why not; on the FAT with the boot files when there is no /var.
            let text = notes.iter().map(|n| format!("trace_modes: {n}\n")).collect::<String>();
            if fs::write(MODES_LOG, &text).is_ok() && var.is_some() {
                firmware::keep(
                    var,
                    "the trace_modes log",
                    Path::new(MODES_LOG),
                    "lib/ps5-bootc/trace-modes.log",
                    0o644,
                );
            } else {
                fat::write("trace-modes.log", &text);
            }
        }
        // A warm reboot finds the same log again: copied only when it changed.
        let to = "lib/ps5-bootc/shim.log";
        if let (Some(v), Ok(text)) = (var, shim_log())
            && fs::write(SHIM_TMP, text).is_ok()
            && !firmware::same(Path::new(SHIM_TMP), &v.join(to))
        {
            firmware::keep(var, "the shim's log", Path::new(SHIM_TMP), to, 0o644);
        }
        // psboot's own kernel's log, which is gone after the kexec.
        if let (Some(_), Ok(text)) = (var, dmesg())
            && fs::write(DMESG_TMP, text).is_ok()
        {
            firmware::keep(var, "psboot's kernel log", Path::new(DMESG_TMP), "lib/ps5-bootc/psboot-dmesg.txt", 0o644);
        }
        if Path::new(DUMP).exists() {
            firmware::keep(var, "the display registers", Path::new(DUMP), "lib/ps5-bootc/display-psboot.txt", 0o644);
        }
    }
}
