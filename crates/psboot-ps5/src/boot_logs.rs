//! The shim's log and psboot's kernel log, kept in /var on every boot: the OS can read them after the kexec.
use crate::firmware;
use psboot::{Boot, Plugin};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::Path;

/// Where the shim leaves its log (uboot_shim::SCRATCH): "PS5SHIM1", the text's length (u32), the text from +16.
const SHIM_LOG: u64 = 0x8d_0000;
const SHIM_LOG_SIZE: usize = 0x1_0000;
const SHIM_TMP: &str = "/tmp/shim.log";
const SHIM_KEPT: &str = "lib/psboot-ps5/shim.log";
const DMESG_TMP: &str = "/tmp/psboot-dmesg.txt";
const DMESG_KEPT: &str = "lib/psboot-ps5/psboot-dmesg.txt";
/// psboot's log names the PS5 OS's Wi-Fi networks.
const MODE: u32 = 0o600;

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

/// Whether `kept` holds what `tmp` does, as a file only root reads.
fn up_to_date(tmp: &Path, kept: &Path) -> bool {
    let private = fs::symlink_metadata(kept).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o777 == MODE);
    private && firmware::same(tmp, kept)
}

pub struct BootLogs;

impl Plugin for BootLogs {
    fn name(&self) -> &'static str {
        "ps5-boot-logs"
    }

    fn prepare(&self, b: &mut Boot) {
        let Some(var) = firmware::var(&b.options) else { return };
        // A warm reboot finds the same shim log again.
        if let Ok(text) = shim_log()
            && fs::write(SHIM_TMP, text).is_ok()
            && !up_to_date(Path::new(SHIM_TMP), &var.join(SHIM_KEPT))
        {
            firmware::keep(Some(&var), "the shim's log", Path::new(SHIM_TMP), SHIM_KEPT, MODE);
        }
        if let Ok(text) = dmesg()
            && fs::write(DMESG_TMP, text).is_ok()
        {
            firmware::keep(Some(&var), "psboot's kernel log", Path::new(DMESG_TMP), DMESG_KEPT, MODE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_log_readable_by_all_is_kept_again() {
        let d = std::env::temp_dir().join(format!("psboot-ps5-logs-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let (tmp, kept) = (d.join("tmp"), d.join("kept"));
        fs::write(&tmp, "log").unwrap();
        assert!(!up_to_date(&tmp, &kept), "none kept");
        fs::write(&kept, "log").unwrap();
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!up_to_date(&tmp, &kept), "readable by all");
        fs::set_permissions(&kept, fs::Permissions::from_mode(MODE)).unwrap();
        assert!(up_to_date(&tmp, &kept));
        fs::write(&kept, "older").unwrap();
        assert!(!up_to_date(&tmp, &kept), "another log");
        fs::remove_dir_all(&d).unwrap();
    }
}
