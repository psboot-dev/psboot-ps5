//! Overrides from the environment, read once: the tests point the installer at files with them (the test-hooks
//! feature); ps5-install in the runtime, for the method, gets the disk.
use ps5_platform::conf;
use ps5_platform::root::EFI_MOUNT;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Where the boot files go after an M.2 SSD install.
#[derive(Clone)]
pub enum Fat {
    /// The FAT partition, which has to be mounted here.
    Mounted(PathBuf),
    /// A directory standing in for it.
    Dir(PathBuf),
    /// No FAT partition: stage-1's installer, booted from /data.
    None,
}

pub struct Config {
    /// The settings `auto` follows.
    pub settings: PathBuf,
    /// Where the block devices are listed.
    pub sys_block: PathBuf,
    /// An interface that is up already; `auto` skips Wi-Fi and DHCP.
    pub net: Option<String>,
    /// The M.2 SSD.
    pub disk: Option<String>,
    /// The partition `install` writes, instead of the M.2 SSD's.
    pub part: Option<String>,
    /// Where the boot files go.
    pub fat: Fat,
    /// The image list's runtime, which makes the root.
    pub runtime: Option<String>,
    /// More arguments for the runtime's method, after `--`.
    pub method_args: Vec<String>,
    /// `init` without the ESP, as older versions did (the migration test).
    pub init_esp: bool,
    /// Disks that count as USB drives besides those on a USB bus (a test's loop disks).
    pub usb: Vec<String>,
}

/// The disk ps5-install works on, as it names it to its copy in the runtime (runtime::PLATFORM).
pub(crate) const METHOD_DISK: &str = "PS5_INSTALL_DISK";

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> Config {
        let v = |name: &str| ps5_registry::test_hook(&format!("PS5_INSTALL_{name}")).filter(|v| !v.is_empty());
        Config {
            settings: v("CONF").map_or_else(|| PathBuf::from("/").join(conf::INSTALL), PathBuf::from),
            sys_block: v("SYS").unwrap_or_else(|| "/sys/class/block".into()).into(),
            net: v("NET"),
            disk: v("DISK"),
            part: v("PART"),
            fat: match v("EFI") {
                None => Fat::Mounted(Path::new("/").join(EFI_MOUNT)),
                Some(n) if n == "none" => Fat::None,
                Some(d) => Fat::Dir(d.into()),
            },
            runtime: v("RUNTIME")
                .or_else(|| {
                    let named = std::fs::read_to_string(Path::new("/").join(ps5_platform::root::RUNTIME)).ok()?;
                    Some(named.trim().to_string()).filter(|r| !r.is_empty())
                })
                .or(option_env!("PS5_INSTALL_RUNTIME").filter(|r| !r.is_empty()).map(String::from)),
            method_args: v("METHOD_ARGS").map(|a| a.split_whitespace().map(String::from).collect()).unwrap_or_default(),
            init_esp: v("ESP").is_none_or(|e| e != "0"),
            usb: v("USB").map(|u| u.split(',').map(String::from).collect()).unwrap_or_default(),
        }
    }
}

static CONFIG: OnceLock<Config> = OnceLock::new();

/// Before the first [`config`].
pub fn set(c: Config) {
    let _ = CONFIG.set(c);
}

pub fn config() -> &'static Config {
    // Not set: the copy in the runtime, which ps5-install runs the method with, and the disk it works on.
    CONFIG.get_or_init(|| Config { disk: var(METHOD_DISK), ..Config::from_env() })
}
