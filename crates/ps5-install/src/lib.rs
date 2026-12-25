//! Installs a Linux image on the PS5's M.2 SSD, or, run by stage-1, on a USB drive: psboot-install with the PS5
//! ([`platform::PS5`]), its targets and its boot files.
mod hand;
pub mod m2;
pub mod method;
pub mod plain;
pub mod platform;
pub mod switch;
pub mod usb;

pub use hand::command as partition;
use ps5_platform::{CMDLINE_TXT, DEFAULT_CMDLINE, UBOOT_SHIM, cmdline, write_boot_files};
use psboot_install::replace;
use psboot_install::{Res, log, run, warn};
use std::fs::{self, File};
use std::path::Path;

/// How long a disk or partition takes to show up.
const DEVICE_WAIT: u32 = 10;

/// An image's psboot, [`psboot_install::PSBOOT_EFI`] and uboot-shim beside it, into dir as the boot files.
pub fn shipped_boot_files(dir: &Path, efi: &Path) -> Res {
    let read = |p: &Path| fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
    let (shim, uki) = (read(&efi.with_file_name(UBOOT_SHIM))?, read(efi)?);
    if write_boot_files(dir, &shim, &uki).map_err(|e| format!("{}: {e}", dir.display()))? {
        File::open(dir).and_then(|d| d.sync_all()).map_err(|e| format!("{}: {e}", dir.display()))?;
        log(&format!("{}: boot files from {}", dir.display(), efi.display()));
    }
    Ok(())
}

/// The platform kernel's bundle in psboot's directory on the FAT dir: what psboot boots a distribution's installer image
/// on, and what that installs until it has its own. Not what this install needs: it goes on without.
pub fn own_kernel(dir: &Path) {
    let to = dir.join("psboot");
    let put = || {
        fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        run(&me.to_string_lossy(), &["kernel", "--to", &to.to_string_lossy()], 0)
    };
    if let Err(e) = put() {
        warn(&format!("no kernel for other systems' installer images: {e}"));
    }
}

/// A cmdline.txt with [`DEFAULT_CMDLINE`] in the FAT dir when it has none: a warm reboot then starts the FAT's psboot,
/// as a cold boot does.
pub fn keep_cmdline(dir: &Path) -> Res {
    let file = dir.join(CMDLINE_TXT);
    if file.symlink_metadata().is_ok() {
        return Ok(());
    }
    replace(&file, format!("{DEFAULT_CMDLINE}\n").as_bytes()).map_err(|e| format!("{}: {e}", file.display()))?;
    log(&format!("{}: {DEFAULT_CMDLINE}", file.display()));
    Ok(())
}

/// Sets the root in the FAT dir's cmdline.txt (the default one when there is none) to the one labelled label;
/// returns the new line.
pub fn set_root_arg(dir: &Path, label: &str) -> Res<String> {
    let file = dir.join(CMDLINE_TXT);
    let old = match fs::read_to_string(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DEFAULT_CMDLINE.into(),
        r => r.map_err(|e| format!("{}: {e}", file.display()))?,
    };
    let new = cmdline::set(&old, cmdline::ROOT, &format!("LABEL={label}"));
    fs::create_dir_all(dir)
        .and_then(|()| replace(&file, format!("{new}\n").as_bytes()))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(cmdline::line(&new).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_arg() {
        let d = std::env::temp_dir().join(format!("ps5-install-root-arg-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        assert_eq!(set_root_arg(&d, "a").unwrap(), format!("{DEFAULT_CMDLINE} psboot.root=LABEL=a"));
        fs::write(d.join("cmdline.txt"), "quiet psboot.root=LABEL=a psboot.menu=0\r\n").unwrap();
        assert_eq!(set_root_arg(&d, "b").unwrap(), "quiet psboot.menu=0 psboot.root=LABEL=b");
        assert_eq!(fs::read_to_string(d.join("cmdline.txt")).unwrap(), "quiet psboot.menu=0 psboot.root=LABEL=b\n");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn default_cmdline_kept() {
        let d = std::env::temp_dir().join(format!("ps5-install-keep-cmdline-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        keep_cmdline(&d).unwrap();
        assert_eq!(fs::read_to_string(d.join("cmdline.txt")).unwrap(), format!("{DEFAULT_CMDLINE}\n"));
        fs::write(d.join("cmdline.txt"), "quiet\n").unwrap();
        keep_cmdline(&d).unwrap();
        assert_eq!(fs::read_to_string(d.join("cmdline.txt")).unwrap(), "quiet\n", "the user's stays");
        fs::remove_dir_all(&d).unwrap();
    }
}
