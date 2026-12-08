//! A stage-1 the loader started from /data, where Linux cannot update it, boots the newer one that the OS keeps on
//! the M.2 SSD's ESP instead: by kexec, once, with what the loader handed over. That UKI's [`SECTION`] says which
//! stage-1 is in it, its bzImage header which kernel; psboot.ps5.chain=0 keeps the one from /data (a test build).
use ps5_platform::UKI;
use ps5_platform::probe::probe;
use ps5_platform::root::{Disks, Sysfs};
use psboot::disk::{mount_at, umount};
use psboot::log;
use psboot_core::cpio::{self, DIR, Entry, FILE};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// The UKI's section with its stage-1's [`Version`].
pub const SECTION: &str = ".ps5boot";
const ESP: &str = "/run/ps5boot-esp";
const WORK: &str = "/run/ps5boot-chain";
/// On the command line of the stage-1 booted so: it boots no other.
const CHAINED: &str = "psboot.ps5.chained=1";
/// What the loader hands over in front of initrd.img (ps5-bootc's payload, handoff.rs), as stage-1's root has it.
const HANDED: [&str; 4] = [
    "ps5-bt-sync.json",
    "ps5-bootc-install.time",
    "psboot/connection.json",
    "lib/firmware/nxp/pcieuartiw620_combo_v1.bin",
];
const VIOLA: &str = "lib/firmware/amdgpu";

/// A stage-1's version, `<crate version>+nightly.<build>-g<commit>`: the build is the commit's UTC time
/// (YYYYMMDDhhmmss), which stage1/build.sh compiles in with the commit.
#[derive(Debug, PartialEq)]
pub struct Version {
    text: String,
    build: u64,
}

impl Version {
    /// This build's; none for one from outside a git checkout.
    fn own() -> Option<Version> {
        let build = option_env!("PS5BOOT_BUILD").filter(|b| !b.is_empty())?;
        Version::parse(&format!("{}+{build}", env!("CARGO_PKG_VERSION")))
    }

    fn parse(text: &str) -> Option<Version> {
        let text = text.trim();
        let build = text.split_once("+nightly.")?.1.split_once("-g")?.0.parse().ok()?;
        Some(Version { text: text.into(), build })
    }
}

/// What a bzImage says of its kernel: `<release> (<user>@<host>) <version>`.
fn kernel_version(linux: &[u8]) -> Option<String> {
    if linux.get(0x202..0x206)? != b"HdrS" {
        return None;
    }
    let at = u16::from_le_bytes(linux.get(0x20e..0x210)?.try_into().ok()?) as usize + 0x200;
    let s = std::ffi::CStr::from_bytes_until_nul(linux.get(at..at + 512.min(linux.len() - at))?).ok()?;
    Some(s.to_string_lossy().into_owned())
}

/// Whether a bzImage's [`kernel_version`] is the running kernel's, which `release` and `version` (uname -r, -v) are.
fn same_kernel(theirs: &str, release: &str, version: &str) -> bool {
    theirs.strip_prefix(release).is_some_and(|r| r.starts_with(" (")) && theirs.ends_with(version)
}

/// In the OS: the section that says which stage-1 a UKI of this deployment's has. None for a build that does not
/// know its commit.
pub fn section() -> Option<Vec<u8>> {
    Version::own().map(|v| v.text.into_bytes())
}

/// In stage-1 from /data, which Linux cannot update: boots the M.2 SSD ESP's UKI when its stage-1 is from a later
/// build, or the same with another kernel. The payload says where the loader took the boot files from when the
/// page picked it (psboot.ps5.from=usb or data_dir); else the loader looks on USB drives first, so it started /data's
/// when none has boot files. Returns when it does not.
pub fn boot_newer() {
    let off = psboot_core::option("ps5.chain").as_deref().and_then(psboot_core::boolean) == Some(false);
    let chained = psboot_core::kernel_cmdline().split_whitespace().any(|a| a == CHAINED);
    let m2 = |d: &Path| d.file_name().is_some_and(|n| crate::m2(&n.to_string_lossy()));
    let usb = match psboot_core::kernel_option("ps5.from").as_deref() {
        Some("data_dir") => false,
        Some(_) => true,
        None => crate::fat::home().is_some_and(|(dev, _)| !m2(&dev)),
    };
    if off || chained || usb || psboot_core::kexec::locked_down() {
        return;
    }
    let Some(me) = Version::own() else { return };
    let esps = Sysfs.devices().into_iter().filter(|d| d.file_name().is_some_and(|n| crate::m2(&n.to_string_lossy())));
    for dev in esps.filter(|d| probe(d).is_some_and(|f| f.kind == "vfat")) {
        fs::create_dir_all(ESP).ok();
        if mount_at(&dev, ESP, libc::MS_RDONLY).is_err() {
            continue;
        }
        let esp = Path::new(ESP);
        let uki = esp.join(UKI);
        let v = psboot_core::open_file(&uki, 0).and_then(|mut f| psboot_core::uki::section(&mut f, 0, SECTION, 4096));
        let v = v.ok().flatten().and_then(|b| Version::parse(&String::from_utf8_lossy(&b)));
        // The same stage-1 with another kernel (the deployment's) boots over this one too.
        let kernel = || {
            let linux = psboot_core::open_file(&uki, 0)
                .and_then(|mut f| psboot_core::uki::section(&mut f, 0, ".linux", 256 << 20));
            let theirs = linux.ok().flatten().and_then(|l| kernel_version(&l))?;
            let k = |f: &str| fs::read_to_string(Path::new("/proc/sys/kernel").join(f)).unwrap_or_default();
            (!same_kernel(&theirs, k("osrelease").trim(), k("version").trim())).then_some(theirs)
        };
        let why = v.and_then(|v| match v.build.cmp(&me.build) {
            std::cmp::Ordering::Greater => Some(format!("stage-1 {}, newer than this one ({})", v.text, me.text)),
            std::cmp::Ordering::Equal => kernel().map(|k| format!("kernel {k}, not this one's")),
            std::cmp::Ordering::Less => None,
        });
        let split = why.map(|why| {
            log!("{}: {why}: booting it over this one from /data", dev.display());
            psboot_core::uki::split(&uki, Path::new(WORK))
        });
        umount(c"/run/ps5boot-esp");
        let Some(split) = split else { continue };
        let started = split.and_then(|(kernel, initrd)| {
            let joined = Path::new(WORK).join("initrd.img");
            with_handed(Path::new("/"), &initrd, &joined)?;
            let cmdline = fs::read_to_string("/proc/cmdline")?;
            let cmdline = format!("{} {CHAINED}", cmdline.trim());
            psboot_core::kexec::exec(&kernel, &joined, &cmdline, None, &|| Ok(()), &psboot::stop)
        });
        if let Err(e) = started {
            log!("{}: not booted ({e}); this stage-1 goes on", dev.display());
        }
        let _ = fs::remove_dir_all(WORK);
        return;
    }
}

/// `initrd` with what the loader handed over (under `root`) in front, as the loader puts it, at `out`.
fn with_handed(root: &Path, initrd: &Path, out: &Path) -> io::Result<()> {
    let viola = fs::read_dir(root.join(VIOLA)).map(|d| {
        d.flatten()
            .map(|e| format!("{VIOLA}/{}", e.file_name().to_string_lossy()))
            .filter(|n| n.contains("/viola_") && n.ends_with(".bin"))
            .collect::<Vec<_>>()
    });
    let mut names: Vec<String> = HANDED.iter().map(|n| n.to_string()).chain(viola.unwrap_or_default()).collect();
    names.retain(|n| root.join(n).is_file());
    names.sort();
    let files: Vec<(String, Vec<u8>)> =
        names.into_iter().map(|n| fs::read(root.join(&n)).map(|b| (n, b))).collect::<io::Result<_>>()?;
    // The archive is unpacked before the image's own folders: each file's go in front of it.
    let mut dirs: Vec<String> = files
        .iter()
        .flat_map(|(n, _)| {
            Path::new(n).ancestors().skip(1).map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()
        })
        .filter(|d| !d.is_empty())
        .collect();
    dirs.sort();
    dirs.dedup();
    let entries = dirs
        .iter()
        .map(|d| Entry::new(d, DIR | 0o755, &[]))
        .chain(files.iter().map(|(n, b)| Entry::new(n, FILE | if n.ends_with(".json") { 0o600 } else { 0o644 }, b)));
    let archive = cpio::write(entries)?;
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).open(out)?;
    f.write_all(&archive)?;
    io::copy(&mut fs::File::open(initrd)?, &mut f)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions() {
        assert_eq!(v("0.1.0+nightly.20261207203455-g784045c\n").build, 20261207203455);
        assert_eq!(v("0.1.0+nightly.20261207203455-g784045c-dirty").build, 20261207203455);
        assert_eq!(Version::parse("0.1.0"), None);
        assert_eq!(Version::parse("0.1.0+nightly.x-g1"), None);
    }

    #[test]
    fn in_the_uki() {
        let mut stub = vec![0u8; 0x400];
        stub[..2].copy_from_slice(b"MZ");
        stub[0x3c] = 0x40;
        stub[0x40..0x44].copy_from_slice(b"PE\0\0");
        stub[0x54] = 240;
        let opt = 0x58;
        stub[opt..opt + 2].copy_from_slice(&[0x0b, 2]);
        for (at, n) in [(32, 0x1000u32), (36, 0x200), (60, 0x400)] {
            stub[opt + at..opt + at + 4].copy_from_slice(&n.to_le_bytes());
        }
        let text = b"0.1.0+nightly.20261207203455-g784045c";
        let uki = psboot_core::uki::build(&stub, &[(SECTION, text), (".initrd", b"I"), (".linux", b"L")]).unwrap();
        let got = psboot_core::uki::section(&mut std::io::Cursor::new(uki), 0, SECTION, 4096).unwrap().unwrap();
        assert_eq!(got, text);
    }

    #[test]
    fn kernels() {
        let mut bz = vec![0u8; 0x1000];
        bz[0x202..0x206].copy_from_slice(b"HdrS");
        bz[0x20e..0x210].copy_from_slice(&0x300u16.to_le_bytes());
        let k = b"7.3.6-ogc4.ps5 (root@build) #1 SMP PREEMPT_DYNAMIC Mon Dec  7 01:02:03 UTC 2026\0";
        bz[0x500..0x500 + k.len()].copy_from_slice(k);
        let theirs = kernel_version(&bz).unwrap();
        let version = "#1 SMP PREEMPT_DYNAMIC Mon Dec  7 01:02:03 UTC 2026";
        assert!(same_kernel(&theirs, "7.3.6-ogc4.ps5", version));
        assert!(!same_kernel(&theirs, "7.3.6-ogc4.ps5", "#1 SMP PREEMPT_DYNAMIC Sun Dec  6 01:02:03 UTC 2026"));
        assert!(!same_kernel(&theirs, "7.3.6", version), "a release that only starts it");
        assert_eq!(kernel_version(b"MZ no header"), None);
    }

    #[test]
    fn handed_in_front() {
        let d = std::env::temp_dir().join(format!("ps5boot-chain-{}", std::process::id()));
        let root = d.join("root");
        fs::create_dir_all(root.join("psboot")).unwrap();
        fs::create_dir_all(root.join(VIOLA)).unwrap();
        fs::write(root.join("psboot/connection.json"), b"{}").unwrap();
        fs::write(root.join(VIOLA).join("viola_me.bin"), b"me").unwrap();
        fs::write(root.join(VIOLA).join("cyan_skillfish_me.bin"), b"no").unwrap();
        let (initrd, out) = (d.join("initrd"), d.join("out"));
        fs::write(&initrd, b"IMAGE").unwrap();
        with_handed(&root, &initrd, &out).unwrap();
        let got = fs::read(&out).unwrap();
        let (archive, rest) = got.split_at(got.len() - 5);
        assert!(rest == b"IMAGE" && archive.len() % 4 == 0);
        let names: Vec<_> = cpio::read(archive).unwrap().into_iter().map(|e| e.name).collect();
        let want = ["lib", "lib/firmware", "lib/firmware/amdgpu", "psboot", "lib/firmware/amdgpu/viola_me.bin"];
        assert!(want.iter().all(|w| names.iter().any(|n| n == w)), "{names:?}");
        assert!(names.contains(&"psboot/connection.json"));
        assert!(!names.iter().any(|n| n.contains("cyan")), "{names:?}");
        fs::remove_dir_all(&d).unwrap();
    }
}
