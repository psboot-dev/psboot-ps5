//! `ps5boot load`, before a reboot: the kernel it kexecs into.
use ps5_bootc_common::cmdline::{old, set};
use psboot::{cmdline, kexec, log};
use std::fs;
use std::path::PathBuf;

/// `systemctl reboot <param>`: `entry=`, `root=` and `menu=` become psboot.*
/// for that start; None for `ps5`, a firmware reboot.
fn with_param(args: &str, param: &str) -> Option<String> {
    let mut args = args.to_string();
    for w in param.split_whitespace() {
        match w.split_once('=') {
            None if w == "ps5" => return None,
            Some((k @ ("entry" | "root" | "menu"), v)) => {
                let key = format!("psboot.{k}");
                // The FAT's stage-1 may be from before psboot.<key>: both spellings.
                args = format!("{} {}", set(&args, &key, v), old(&key, v));
            }
            _ => log!("reboot parameter {w} not known"),
        }
    }
    Some(args)
}

/// Reboots kexec into stage-1, so they stay in Linux; `systemctl reboot ps5` is a
/// firmware reboot, back to the PS5 OS.
pub fn load() -> Result<(), String> {
    let param = fs::read_to_string("/run/systemd/reboot-param").unwrap_or_default();
    if with_param("", &param).is_none() {
        log!("reboot ps5: firmware reboot");
        return Ok(());
    }
    // Where ps5-boot-efi mounts the ESP: /boot on composefs.
    let b = match std::env::var("PS5BOOT_EFI") {
        Ok(b) => PathBuf::from(b),
        Err(_) => ["/boot/efi", "/boot"]
            .into_iter()
            .map(PathBuf::from)
            .find(|b| b.join("bzImage").is_file())
            .unwrap_or("/boot/efi".into()),
    };
    let (mut kernel, mut initrd) = (b.join("bzImage"), b.join("initrd.img"));
    let fat = fs::read_to_string(b.join("cmdline.txt")).ok();
    let args = match fat.filter(|_| kernel.is_file() && initrd.is_file()) {
        Some(c) => c.split_whitespace().collect::<Vec<_>>().join(" "),
        None => {
            let kver = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
            kernel = format!("/usr/lib/modules/{}/vmlinuz", kver.trim()).into();
            initrd = "/usr/lib/ps5-boot/stage1.img".into();
            let cmdline = cmdline();
            let root = cmdline.split_whitespace().filter_map(|a| a.strip_prefix("root=")).next_back();
            let Some(root) = root.filter(|_| kernel.is_file() && initrd.is_file()) else {
                log!(
                    "no {}/bzImage and no {}, {} or root=; the reboot will not use kexec",
                    b.display(),
                    kernel.display(),
                    initrd.display()
                );
                return Ok(());
            };
            log!("no {}/bzImage, using {}", b.display(), kernel.display());
            format!("psboot.root={root}")
        }
    };
    let args = with_param(&args, &param).unwrap_or(args);
    kexec::load(&kernel, &initrd, &args).map_err(|e| format!("kexec: {e}"))
}

#[cfg(test)]
mod tests {
    use super::with_param;

    #[test]
    fn param() {
        assert_eq!(with_param("a ps5boot.root=X", ""), Some("a ps5boot.root=X".into()));
        let both = "a psboot.entry=2 ps5boot.entry=2 psboot.menu=0 ps5boot.menu=0";
        assert_eq!(with_param("a psboot.entry=1", "entry=2 menu=0"), Some(both.into()));
        assert_eq!(with_param("a ps5boot.entry=1", "entry=2 menu=0"), Some(both.into()));
        assert_eq!(with_param("a", " ps5\n"), None);
    }
}
