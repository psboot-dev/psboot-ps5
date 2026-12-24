//! The PS5 as psboot-install's platform: its names, its targets by the settings' `target=` (m2, usb), the M.2 SSD,
//! which it installs to, the Wi-Fi the loader hands over, and the method's drives and steps.
use crate::m2::{Fat, M2};
use crate::usb::Usb;
use crate::{hand, method};
use ps5_platform::conf;
use ps5_platform::root::{CONNECTION, INSTALLER, is_m2};
use psboot_images::installer::PART;
use psboot_images::settings::{self, get};
use psboot_install::Res;
use psboot_install::{Bundle, Drive, Names, Platform};
use psboot_install::{Target, named_drive, test_hook};
use std::fs;
use std::path::Path;

pub struct Ps5;

pub static PS5: Ps5 = Ps5;

/// The platform kernel's bundle (README) for an image without a PS5 kernel: the one this repository's CI pushes from
/// main; PSBOOT_INSTALL_KERNEL's (tests).
pub fn kernel_bundle() -> String {
    test_hook("KERNEL").unwrap_or_else(|| bundle_of(env!("CARGO_PKG_REPOSITORY")))
}

/// The workflow that signs it there: an install or an update takes no other. As the certificate names it.
fn kernel_signer() -> String {
    format!("{}/.github/workflows/boot.yml@refs/heads/main", env!("CARGO_PKG_REPOSITORY").trim_end_matches('/'))
}

/// The bundle of the platform kernel on OGC's, Bazzite's.
pub fn ogc_bundle() -> String {
    kernel_bundle() + "-ogc"
}

/// psboot-install's variable that names the bundle, in place of any other.
pub const ENV: &str = "PSBOOT_KERNEL_BUNDLE";

/// The bundle of this repository's that [`ENV`]'s value `named` names, else the platform's: the one whose signature
/// `ps5-install kernel` asks for.
pub fn ours(named: Option<&str>) -> String {
    Some(ogc_bundle()).filter(|o| named.map(str::trim) == Some(o)).unwrap_or_else(kernel_bundle)
}

/// The kernel config symbol of an image with OGC's kernel, which has it and Linux does not.
const OGC: &str = "CONFIG_DRM_AMD_COLOR_STEAMDECK";

/// The kernel config symbol of a PS5 kernel, by which an install needs no bundle (kernel/bundle.sh's NATIVE).
pub const NATIVE: &str = "CONFIG_X86_PS5";

fn bundle_of(repository: &str) -> String {
    let owner = repository.trim_end_matches('/').rsplit('/').nth(1).unwrap_or_default();
    ps5_platform::bundle(&owner.to_lowercase())
}

static NAMES: Names = Names {
    words: conf::WORDS,
    installer: INSTALLER,
    settings: conf::INSTALL,
    time: conf::TIME,
    title: "PS5 Linux install",
    restart_into: "the PS5 OS",
    store_again: "ps5-install store, or the payload's download",
    store_users: "ps5-install and the installer in stage-1",
};

impl Platform for Ps5 {
    fn names(&self) -> &'static Names {
        &NAMES
    }

    /// The M.2 SSD, or with target=usb the USB drive, with usb_size=<bytes> the one of that size, partitioned when
    /// it is not yet; with drive= and drive_size= (a menu's) that drive, the M.2 SSD or a USB drive erased and
    /// partitioned; with target=part, partitions of the M.2 SSD that a person chose. Never a default:
    /// the M.2 SSD is erased when it has no Linux yet.
    fn target(&self, conf: &str) -> Res<Box<dyn Target>> {
        let named = named_drive(conf)?;
        match get(conf, settings::TARGET) {
            Some("m2") => {
                if let Some(d) = named.filter(|d| crate::m2::disk_path().as_ref() != Ok(d)) {
                    return Err(format!("{d} is not the M.2 SSD; not changing it"));
                }
                Ok(Box::new(M2::new(Fat::None)))
            }
            Some("usb") => {
                let (size, data) = (settings::usb_size(conf)?, settings::usb_data_gib(conf)? << 30);
                match settings::drive(conf)? {
                    Some((_, bytes)) if size.is_some_and(|s| s != bytes) => {
                        Err(format!("{}= and {}= name two sizes", settings::USB_SIZE, settings::DRIVE_SIZE))
                    }
                    Some((name, bytes)) => Ok(Box::new(Usb::named(name, bytes, data))),
                    None => Ok(Box::new(Usb::new(size, data))),
                }
            }
            Some(PART) => hand::target(conf),
            t => Err(format!(
                "the installer settings have target={}, not target=m2, usb or part; update the payload and get the \
                 installer again",
                t.unwrap_or("")
            )),
        }
    }

    fn installs_to(&self, disk: &str) -> Option<&'static str> {
        is_m2(disk).then_some("the M.2 SSD")
    }

    /// The first Wi-Fi network the loader handed over in memory: the one PS5 OS uses.
    fn handed_wifi(&self) -> Option<(String, Option<String>)> {
        let j: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(Path::new("/").join(CONNECTION)).ok()?).ok()?;
        let n = j["networks"].as_array()?.first()?;
        Some((n["ssid"].as_str()?.to_string(), n["psk"].as_str().map(String::from)))
    }

    fn drive(&self, target: &str) -> Res<Drive> {
        method::drive(target)
    }

    fn step(&self, step: &[String]) -> Res {
        method::step(step)
    }

    /// bootctl checks the ESP's partition type with libblkid, which cannot read the M.2 SSD's partition table.
    fn env(&self) -> &'static [(&'static str, &'static str)] {
        &[("SYSTEMD_RELAX_ESP_CHECKS", "1")]
    }

    fn kernel_bundle(&self) -> Option<Bundle> {
        Some(Bundle { image: kernel_bundle(), native: Some(NATIVE.into()) })
    }

    fn kernel_signer(&self) -> Option<String> {
        Some(kernel_signer())
    }

    fn kernel_variants(&self) -> Vec<(String, String)> {
        vec![(OGC.into(), ogc_bundle())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ps5_platform::root::{M2_ROOT, USB_ROOT};

    #[test]
    fn the_bundle_is_the_repositorys_owners() {
        assert_eq!(
            bundle_of("https://github.com/psboot-dev/psboot-ps5"),
            "ghcr.io/psboot-dev/psboot-ps5-platform:latest"
        );
        assert_eq!(
            kernel_signer(),
            "https://github.com/psboot-dev/psboot-ps5/.github/workflows/boot.yml@refs/heads/main"
        );
        assert_eq!(ours(Some("ghcr.io/psboot-dev/psboot-ps5-platform:latest-ogc")), ogc_bundle());
        for named in [None, Some(""), Some("ghcr.io/psboot-dev/psboot-ps5-platform:pr-1-ogc")] {
            assert_eq!(ours(named), kernel_bundle());
        }
        assert_eq!(bundle_of("https://github.com/Someone/psboot-ps5/"), "ghcr.io/someone/psboot-ps5-platform:latest");
    }

    #[test]
    fn the_target_is_named() {
        psboot_install::set_platform(&PS5);
        let name = |conf: &str| PS5.target(conf).map(|d| d.name());
        assert_eq!(name("image=x\ntarget=m2\n"), Ok(M2_ROOT));
        assert_eq!(name("image=x\ntarget=usb\n"), Ok(USB_ROOT));
        assert_eq!(name("image=x\ntarget=usb\nusb_size=32017047552\n"), Ok(USB_ROOT));
        assert_eq!(name("target=usb\nusb_size=32G\n"), Err("usb_size=32G: not a size in bytes".into()));
        assert_eq!(name("target=usb\nusb_size=1\nusb_data_gib=64\n"), Ok(USB_ROOT));
        assert_eq!(name("target=usb\nusb_data_gib=6.5\n"), Err("usb_data_gib=6.5: not a number".into()));
        assert_eq!(name("target=usb\ndrive=sda\n"), Err("drive=sda without drive_size=".into()));
        assert_eq!(name("target=usb\ndrive=../x\ndrive_size=1\n"), Err("drive ../x: a disk's name, as sda".into()));
        assert!(
            name("target=usb\ndrive=psboot-none\ndrive_size=1\n").is_err_and(|e| e.starts_with("no disk psboot-none"))
        );
        for conf in ["image=x\n", "image=x\ntarget=\n", "image=x\ntarget=M2\n", "target=sda\n"] {
            assert!(name(conf).is_err_and(|e| e.contains("update the payload")), "{conf}");
        }
    }
}
