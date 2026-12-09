//! The ways the payload installs or starts Linux: each a request of the page, run as a job.
use crate::loader::{self, Source};
use crate::{Job, compat, data_dir_boot, disk, images};
use ps5_platform::{arg, cmdline};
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

/// The USB drive's root from ghcr.io: the disk image now, or the installer at the next start ([`disk::reinstall`]).
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Reinstall {
    image: String,
    filesystem: String,
    backend: String,
    /// The user was told that the Linux on the USB drive is erased.
    erase_ok: bool,
}

impl InstallMethod for Reinstall {
    const JOB: Job = Job::Reinstall;

    fn check(&self) -> Result<(), String> {
        match self.erase_ok {
            true => Ok(()),
            false => Err("this erases the Linux on the USB drive: erase_ok is needed".into()),
        }
    }

    fn run(self) -> Result<(), String> {
        disk::reinstall(&images::normalize(&self.image), &self.filesystem, &self.backend)
    }
}

/// Boot files in /data: the M.2 SSD's installer, or the kernel and stage-1 that keep the Linux on it.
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

/// New boot files from ps5boot wherever there are some: the USB drive and /data.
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

/// Start Linux, with the page's choice for this start: a root and an entry, with `rollback` the deployment
/// stage-1 finds before the default one, or with `menu` stage-1's menu, which has none by itself. `from` picks
/// the boot files.
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Linux {
    root: String,
    entry: String,
    rollback: bool,
    menu: bool,
    from: Source,
}

/// [`arg::MENU`] for a menu that waits for a pick.
const MENU_WAITS: u64 = u64::MAX;

impl Linux {
    /// The stage-1 options for this start, [`arg::FROM`] last.
    fn args(&self) -> Result<String, String> {
        let args = self.start_args()?;
        Ok(match self.from.arg() {
            Some(from) if !args.is_empty() => format!("{args} {from}"),
            Some(from) => from,
            None => args,
        })
    }

    /// The root and the entry; or [`arg::ROLLBACK`], with the menu a stage-1 from before that option shows instead
    /// of booting the default one.
    fn start_args(&self) -> Result<String, String> {
        let waits = compat::stage1_args(arg::MENU, &MENU_WAITS.to_string()).join(" ");
        if self.rollback {
            return Ok(format!("{waits} {}=1", arg::ROLLBACK));
        }
        if self.menu {
            return Ok(waits);
        }
        let (root, entry) = (self.root.as_str(), self.entry.as_str());
        let ok = |v: &str| v.len() <= 200 && v.bytes().all(|c| c.is_ascii_alphanumeric() || b"=-_.:/+~@".contains(&c));
        let mut out = vec![];
        for (k, arg, v) in [("root", cmdline::ROOT, root), ("entry", arg::ENTRY, entry)] {
            match v.trim() {
                "" => {}
                v if ok(v) => out.extend(compat::stage1_args(arg, v)),
                v => return Err(format!("{k} {v}: letters, digits or =-_.:/+~@")),
            }
        }
        Ok(out.join(" "))
    }
}

impl InstallMethod for Linux {
    const JOB: Job = Job::Linux;

    fn check(&self) -> Result<(), String> {
        self.args().map(drop)
    }

    fn run(self) -> Result<(), String> {
        loader::start(&self.args()?, self.from)
    }
}
