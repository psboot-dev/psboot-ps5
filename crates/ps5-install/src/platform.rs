//! The PS5 as psboot-install's platform: its names, its targets by the settings' `target=` (m2, usb), the M.2 SSD,
//! which it installs to, the Wi-Fi the loader hands over, and the method's drives and steps.
use crate::m2::{Fat, M2};
use crate::method;
use crate::usb::Usb;
use ps5_platform::conf;
use ps5_platform::root::{CONNECTION, INSTALLER, RUNTIME};
use psboot_images::settings::{self, get};
use psboot_install::Res;
use psboot_install::platform::{Drive, Names, Platform};
use psboot_install::target::Target;
use std::fs;
use std::path::Path;

pub struct Ps5;

pub static PS5: Ps5 = Ps5;

static NAMES: Names = Names {
    list: "ps5",
    command: "ps5-install",
    installer: INSTALLER,
    runtime: RUNTIME,
    settings: conf::INSTALL,
    time: conf::TIME,
    title: "PS5 Linux install",
    restart_into: "the PS5 OS",
    store_how: "store them on a USB drive beforehand (the payload's \"Download to the USB drive for an offline \
                install\", or ps5-install store IMAGE --to DRIVE in Linux)",
    store_again: "ps5-install store, or the payload's download",
    store_users: "ps5-install and the installer in stage-1",
};

impl Platform for Ps5 {
    fn names(&self) -> &'static Names {
        &NAMES
    }

    /// The M.2 SSD, or with target=usb the USB drive, with usb_size=<bytes> the one of that size, partitioned when
    /// it is not yet. Never a default: the M.2 SSD is erased when it has no Linux yet.
    fn target(&self, conf: &str) -> Res<Box<dyn Target>> {
        match get(conf, settings::TARGET) {
            Some("m2") => Ok(Box::new(M2::new(Fat::None))),
            Some("usb") => {
                let size = settings::usb_size(conf)?;
                Ok(Box::new(Usb::new(size, settings::usb_data_gib(conf)? << 30)))
            }
            t => Err(format!(
                "the installer settings have target={}, not target=m2 or target=usb; update the payload and get the \
                 installer again",
                t.unwrap_or("")
            )),
        }
    }

    fn installs_to(&self, disk: &str) -> Option<&'static str> {
        disk.starts_with("nvme").then_some("the M.2 SSD")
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use ps5_platform::root::{M2_ROOT, USB_ROOT};

    #[test]
    fn the_target_is_named() {
        let name = |conf: &str| PS5.target(conf).map(|d| d.name());
        assert_eq!(name("image=x\ntarget=m2\n"), Ok(M2_ROOT));
        assert_eq!(name("image=x\ntarget=usb\n"), Ok(USB_ROOT));
        assert_eq!(name("image=x\ntarget=usb\nusb_size=32017047552\n"), Ok(USB_ROOT));
        assert_eq!(name("target=usb\nusb_size=32G\n"), Err("usb_size=32G: not a size in bytes".into()));
        assert_eq!(name("target=usb\nusb_size=1\nusb_data_gib=64\n"), Ok(USB_ROOT));
        assert_eq!(name("target=usb\nusb_data_gib=6.5\n"), Err("usb_data_gib=6.5: not a number".into()));
        for conf in ["image=x\n", "image=x\ntarget=\n", "image=x\ntarget=M2\n", "target=sda\n"] {
            assert!(name(conf).is_err_and(|e| e.contains("update the payload")), "{conf}");
        }
    }
}
