//! The ways the payload installs or starts Linux: each a request of the page, run as a job.
use crate::loader::{self, Source};
use crate::{Job, data_dir_boot, disk, images, store};
use ps5_platform::arg;
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// A request's arguments, checked before its job starts.
pub trait InstallMethod: DeserializeOwned + Default + Send + 'static {
    const JOB: Job;

    /// Why the request is refused, before anything runs.
    fn check(&self) -> Result<(), String> {
        Ok(())
    }

    fn run(self) -> Result<(), String>;
}

/// An image from the registry on a USB drive, by the installer in Linux ([`disk::reinstall`]): on the root of the USB
/// drive that has one, at the next start; or, with `drive`, on that USB drive, which has none, erased and
/// partitioned, Linux started now.
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Reinstall {
    image: String,
    filesystem: String,
    backend: String,
    /// A USB drive without a root, as the status lists it: erased whole.
    drive: String,
    /// The user was told that the Linux on the USB drive, or with `drive` the whole drive, is erased.
    erase_ok: bool,
}

impl InstallMethod for Reinstall {
    const JOB: Job = Job::Reinstall;

    fn check(&self) -> Result<(), String> {
        match self.erase_ok {
            true => Ok(()),
            false if !self.drive.is_empty() => Err(format!("this erases all of {}: erase_ok is needed", self.drive)),
            false => Err("this erases the Linux on the USB drive: erase_ok is needed".into()),
        }
    }

    fn run(self) -> Result<(), String> {
        disk::reinstall(&images::normalize(&self.image), &self.filesystem, &self.backend, &self.drive)
    }
}

/// Boot files in /data: the M.2 SSD's installer, or U-Boot and the UKI that keep the Linux on it.
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct DataDirBoot {
    install: bool,
    /// The user was told that the installer erases the M.2 SSD, games and apps too.
    erase_ok: bool,
}

impl InstallMethod for DataDirBoot {
    const JOB: Job = Job::DataDirBoot;

    fn check(&self) -> Result<(), String> {
        match self.install && !self.erase_ok {
            true => Err("the installer erases the M.2 SSD: erase_ok is needed".into()),
            false => Ok(()),
        }
    }

    fn run(self) -> Result<(), String> {
        data_dir_boot::run(if self.install { data_dir_boot::M2::Install } else { data_dir_boot::M2::Keep })
    }
}

/// New boot files from psboot-ps5 wherever there are some: the USB drive and /data.
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct BootFiles {
    #[serde(rename = "ref")]
    reference: String,
}

impl InstallMethod for BootFiles {
    const JOB: Job = Job::BootFiles;

    fn run(self) -> Result<(), String> {
        data_dir_boot::update(&self.reference)
    }
}

/// `=1`: a psboot started from /data goes on itself, not in the one on the ESP of the root's disk.
const CHAINED: &str = "psboot.ps5.chained";

/// Start Linux, with the page's choice for this start: with `rollback` the deployment stage-1 finds before the
/// default one, or with `menu` stage-1's menu, which has none by itself, or with `data_dir_menu` that of the psboot in
/// /data, for when the one on the M.2 SSD's ESP does not come up. `from` picks the boot files.
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Linux {
    rollback: bool,
    menu: bool,
    data_dir_menu: bool,
    from: Source,
}

impl Linux {
    /// The stage-1 option for this start: [`arg::ROLLBACK`], for which stage-1 shows the menu when there is no
    /// previous deployment; or the menu; or none.
    fn args(&self) -> String {
        if self.rollback {
            format!("{}=1", arg::ROLLBACK)
        } else if self.data_dir_menu {
            format!("{CHAINED}=1 {}={}", arg::MENU, arg::MENU_WAITS)
        } else if self.menu {
            format!("{}={}", arg::MENU, arg::MENU_WAITS)
        } else {
            String::new()
        }
    }
}

impl InstallMethod for Linux {
    const JOB: Job = Job::Linux;

    fn check(&self) -> Result<(), String> {
        match self.data_dir_menu && self.from != Source::DataDir {
            true => Err("the menu of the psboot in /data needs a start from there".into()),
            false => Ok(()),
        }
    }

    fn run(self) -> Result<(), String> {
        loader::start(&self.args(), self.from)
    }
}

/// The picked image, with the runtime and the kernel bundle it takes, into the image store on a USB drive PS5 OS has mounted at `to`
/// (/mnt/usbN): the installer finds them there and installs without the network.
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Store {
    image: String,
    to: String,
}

impl InstallMethod for Store {
    const JOB: Job = Job::Store;

    fn check(&self) -> Result<(), String> {
        store::folder(&self.to).map(drop)
    }

    fn run(self) -> Result<(), String> {
        store::run(&images::normalize(&self.image), &self.to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chained_as_psboot_ps5_reads_it() {
        let opt = include_str!("../../crates/psboot-ps5/src/opt.rs");
        assert!(opt.contains(&format!("CHAINED: &str = \"{}\"", CHAINED.strip_prefix("psboot.").unwrap())));
    }
}
