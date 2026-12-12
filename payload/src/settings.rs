//! The settings, /data/psboot.conf: what the page saves and the installer gets.
use crate::config::{CONF, DATA_DIR};
use crate::{log, sys};
use ps5_platform::backend::Backend;
use ps5_platform::filesystem::{EXT4, Filesystem, is_disk_image};
use ps5_platform::root::M2_ROOT;
use ps5_platform::{cmdline, conf};
use std::path::PathBuf;
use std::sync::Mutex;

/// The M.2 SSD's root: label= in the settings, else ps5root-m2.
fn root() -> String {
    format!("LABEL={}", conf::get(&conf(), "label").unwrap_or(M2_ROOT))
}

fn conf_path() -> PathBuf {
    sys(CONF)
}

/// A folder for the boot files: under /data/, plain characters.
pub fn valid_data_dir(d: &str) -> bool {
    d.starts_with("/data/")
        && !d.split('/').any(|c| c == ".." || c == ".")
        && d.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_./".contains(&c))
}

/// data_dir= in the settings, with a slash at the end.
pub fn data_dir_str() -> String {
    let conf = conf();
    let d = conf::get(&conf, "data_dir").filter(|d| valid_data_dir(d)).unwrap_or(DATA_DIR);
    format!("{}/", d.trim_end_matches('/'))
}

pub fn data_dir() -> PathBuf {
    sys(&data_dir_str())
}

/// One line, with the M.2 SSD's root unless it names one.
pub fn with_root(text: &str) -> String {
    match cmdline::get(text, cmdline::ROOT) {
        Some(_) => format!("{}\n", cmdline::one_line(text)),
        None => format!("{}\n", cmdline::set(text, cmdline::ROOT, &root())),
    }
}

/// One line that boots the root the installer makes: label= when set, else as [`with_root`].
pub fn with_label(text: &str) -> String {
    match conf::get(&conf(), "label") {
        Some(_) => format!("{}\n", cmdline::set(text, cmdline::ROOT, &root())),
        None => with_root(text),
    }
}

/// The settings' key=value lines.
pub fn conf() -> String {
    let text = std::fs::read_to_string(conf_path()).unwrap_or_default();
    lines(&text)
}

/// A Wi-Fi name keeps the spaces at its end.
fn lines(text: &str) -> String {
    text.lines()
        .map(|l| l.trim_start().trim_end_matches('\r'))
        .map(|l| if l.starts_with("wifi_") { l } else { l.trim_end() })
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#') && l.contains('='))
        .map(|l| format!("{l}\n"))
        .collect()
}

pub fn install_conf() -> Result<(String, String), String> {
    let conf = conf();
    let image = conf::get(&conf, "image").map(str::to_string);
    image.map(|i| (conf, i)).ok_or_else(|| "no image picked for the M.2 SSD (image= in /data/psboot.conf)".into())
}

/// Settings that stay in /data/psboot.conf: Linux gets the Wi-Fi and the time in memory ([`typed_wifi`],
/// [`crate::handoff`]).
const NOT_FOR_INSTALLER: [&str; 4] = ["time", "wifi_ssid", "wifi_psk", "lan_token"];

/// The disk the installer installs on, always named in its settings: it does not guess.
#[derive(Clone, Copy)]
pub enum InstallTarget {
    M2,
    Usb,
}

/// The installer's settings from the payload's, without the Wi-Fi, for `target`.
pub fn installer(conf: &str, target: InstallTarget) -> String {
    let ours = |k: &str| NOT_FOR_INSTALLER.contains(&k) || k == "target";
    let keep = |l: &&str| l.split_once('=').is_none_or(|(k, _)| !ours(k.trim()));
    let mut text: String = conf.lines().filter(keep).map(|l| format!("{l}\n")).collect();
    text += match target {
        InstallTarget::M2 => "target=m2\n",
        InstallTarget::Usb => "target=usb\n",
    };
    // The installer knows no image list: the runtime the list's method is in, when the list names one.
    if conf::get(&text, "runtime").is_none()
        && let Ok(r) = crate::images::runtime()
    {
        text += &format!("runtime={r}\n");
    }
    match conf::get(&text, "image").filter(|_| from_disk_image(&text)).and_then(crate::images::pinned_disk) {
        Some(pinned) => with_image(&text, &pinned),
        None => text,
    }
}

/// Whether the installer makes the root from the disk image, as it reads filesystem= and backend=.
fn from_disk_image(conf: &str) -> bool {
    let fs = conf::get(conf, "filesystem").map_or(Ok(&EXT4), Filesystem::named);
    let backend = conf::get(conf, "backend").map_or(Ok(Backend::default()), str::parse);
    fs.ok().zip(backend.ok()).is_some_and(|(fs, backend)| is_disk_image(fs, backend))
}

fn with_image(conf: &str, image: &str) -> String {
    let line = |l: &str| if l.starts_with("image=") { format!("image={image}\n") } else { format!("{l}\n") };
    conf.lines().map(line).collect()
}

/// Whether a request from another device needs the code on the PS5 screen: lan_token=0 turns it off.
pub fn lan_token() -> bool {
    conf::get(&conf(), "lan_token") != Some("0")
}

/// The passphrase typed on the page: in memory only, never in the settings file.
static TYPED_PSK: Mutex<Option<String>> = Mutex::new(None);

/// Whether a passphrase was typed since the payload started.
pub fn has_typed_psk() -> bool {
    TYPED_PSK.lock().unwrap().is_some()
}

/// The Wi-Fi typed on the page: (name, passphrase).
pub fn typed_wifi() -> Option<(String, Option<String>)> {
    let ssid = conf::get(&conf(), "wifi_ssid")?.to_string();
    Some((ssid, TYPED_PSK.lock().unwrap().clone()))
}

/// The Wi-Fi Linux tries first: the one typed on the page, else the one PS5 OS uses.
pub fn first_wifi() -> Option<String> {
    typed_wifi().map(|(ssid, _)| ssid).or_else(crate::wifi)
}

/// What the page saves; a key it leaves out stays as it is, and an empty one goes.
#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    image: Option<String>,
    boot: Option<String>,
    dryrun: Option<bool>,
    wifi_ssid: Option<String>,
    wifi_psk: Option<String>,
    filesystem: Option<String>,
    backend: Option<String>,
    label: Option<String>,
    data_dir: Option<String>,
    lan_token: Option<bool>,
}

impl Settings {
    /// Whether it turns the code for other devices on or off.
    pub fn sets_lan_token(&self) -> bool {
        self.lan_token.is_some()
    }

    /// Each key with its value as the file has it.
    fn values(&self) -> [(&'static str, Option<String>); 9] {
        let trim = |v: &Option<String>| v.as_deref().map(|v| v.trim().to_string());
        [
            ("image", self.image.as_deref().map(crate::images::normalize)),
            ("boot", trim(&self.boot)),
            ("dryrun", self.dryrun.map(|on| if on { "1" } else { "" }.to_string())),
            ("wifi_ssid", self.wifi_ssid.clone()),
            ("filesystem", trim(&self.filesystem)),
            ("backend", trim(&self.backend)),
            ("label", trim(&self.label)),
            ("data_dir", trim(&self.data_dir)),
            // On unless turned off.
            ("lan_token", self.lan_token.map(|on| if on { "" } else { "0" }.to_string())),
        ]
    }
}

fn remove(lines: &mut Vec<String>, key: &str) {
    lines.retain(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != key));
}

pub fn save(settings: &Settings) -> Result<(), String> {
    let path = conf_path();
    let mut lines: Vec<String> =
        std::fs::read_to_string(&path).unwrap_or_default().lines().map(str::to_string).collect();
    let psk = settings.wifi_psk.clone();
    if psk.as_ref().is_some_and(|p| p.contains(['\n', '\r'])) {
        return Err("wifi_psk has a line break".into());
    }
    // The passphrase stays in memory; one in the file goes.
    remove(&mut lines, "wifi_psk");
    for (key, v) in settings.values() {
        let Some(v) = v else { continue };
        if v.contains(['\n', '\r']) {
            return Err(format!("{key} has a line break"));
        }
        if key == "filesystem" && !v.is_empty() {
            Filesystem::named(&v)?;
        }
        if key == "backend" && !v.is_empty() {
            v.parse::<Backend>()?;
        }
        if key == "label" && (v.len() > 12 || !v.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))) {
            return Err(format!("label {v}: up to 12 letters, digits, -, _ or ."));
        }
        if key == "data_dir" && !v.is_empty() && !valid_data_dir(&v) {
            return Err(format!("folder {v}: under /data/, letters, digits, -, _, . or /"));
        }
        remove(&mut lines, key);
        if !v.is_empty() {
            lines.push(format!("{key}={v}"));
        }
    }
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    ps5_platform::replace(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    log(&format!("saved {}", path.display()));
    if let Some(psk) = psk {
        *TYPED_PSK.lock().unwrap() = Some(psk).filter(|p| !p.is_empty());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_keep_their_spaces() {
        let conf = lines("  image=a \r\n# x\n\nwifi_ssid= my net \nwifi_psk=pass word  \nnoise\n");
        assert_eq!(conf, "image=a\nwifi_ssid= my net \nwifi_psk=pass word  \n");
        assert_eq!(conf::get(&conf, "wifi_ssid"), Some(" my net "));
        assert_eq!(conf::get(&conf, "wifi_psk"), Some("pass word  "));
    }

    #[test]
    fn pinned_only_for_a_disk_image_root() {
        assert!(from_disk_image("image=a\n"));
        assert!(from_disk_image("image=a\nfilesystem=ext4\nbackend=ostree\n"));
        assert!(!from_disk_image("image=a\nfilesystem=btrfs\n"));
        assert!(!from_disk_image("image=a\nbackend=composefs\n"));
        assert!(!from_disk_image("image=a\nfilesystem=nonsense\n"));
        let pinned = with_image("label=x\nimage=ghcr.io/o/ps5-a:latest\ntarget=m2\n", "ghcr.io/o/ps5-a-disk:latest@d");
        assert_eq!(pinned, "label=x\nimage=ghcr.io/o/ps5-a-disk:latest@d\ntarget=m2\n");
    }
}
