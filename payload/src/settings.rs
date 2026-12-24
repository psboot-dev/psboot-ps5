//! The settings, /data/psboot.conf: what the page saves and the installer gets.
use crate::config::{CONF, DATA_DIR};
use crate::{log, sys};
use ps5_platform::cmdline;
use ps5_platform::root::M2_ROOT;
use psboot_images::settings as conf;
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

/// data_dir= in the settings `conf`, with a slash at the end.
pub fn data_dir_of(conf: &str) -> String {
    let d = conf::get(conf, "data_dir").filter(|d| valid_data_dir(d)).unwrap_or(DATA_DIR);
    format!("{}/", d.trim_end_matches('/'))
}

pub fn data_dir_str() -> String {
    data_dir_of(&conf())
}

pub fn data_dir() -> PathBuf {
    sys(&data_dir_str())
}

/// A cmdline.txt with the M.2 SSD's root unless it names one.
pub fn with_root(text: &str) -> String {
    match cmdline::get(text, cmdline::ROOT) {
        Some(_) => format!("{}\n", text.trim_end()),
        None => format!("{}\n", cmdline::set(text, cmdline::ROOT, &root())),
    }
}

/// A cmdline.txt that boots the root the installer makes: label= when set, else as [`with_root`].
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
const NOT_FOR_INSTALLER: [&str; 5] = ["time", "wifi_ssid", "wifi_psk", "lan_token", "boot_follow"];

/// The disk the installer installs on, always named in its settings: it does not guess.
#[derive(Clone, Copy)]
pub enum InstallTarget {
    M2,
    /// The USB drive with a ps5root partition, or, given its size in bytes, the one USB drive of that size, which
    /// the installer partitions when it has no ps5root.
    Usb(Option<u64>),
}

/// The installer's settings from the payload's, without the Wi-Fi, for `target`. They name the runtime, as the
/// installer knows no image list: when that cannot be read, the one in `waiting`, the settings they replace, else it
/// is an error. A payload made without an image list names none, and the installer takes an image store's.
pub fn installer(conf: &str, target: InstallTarget, waiting: Option<&str>) -> Result<String, String> {
    let mut text = conf::without(conf, &[&NOT_FOR_INSTALLER[..], &[conf::TARGET, conf::USB_SIZE]].concat());
    text += &match target {
        InstallTarget::M2 => "target=m2\n".into(),
        InstallTarget::Usb(None) => "target=usb\n".into(),
        InstallTarget::Usb(Some(size)) => format!("target=usb\nusb_size={size}\n"),
    };
    if conf::get(&text, "runtime").is_none() && crate::images::has_catalog() {
        let runtime = match (crate::images::runtime(), waiting) {
            (Ok(r), _) => Some(r),
            (Err(e), Some(was)) => {
                log(&format!("the installer's runtime stays as it was: {e}"));
                conf::get(was, "runtime").map(str::to_string)
            }
            (Err(e), None) => return Err(format!("the installer's runtime: {e}")),
        };
        text += &runtime.map_or(String::new(), |r| format!("runtime={r}\n"));
    }
    Ok(text)
}

/// Whether a request from another device needs the code on the PS5 screen: lan_token=0 turns it off.
pub fn lan_token(conf: &str) -> bool {
    conf::get(conf, "lan_token") != Some("0")
}

/// Whether /data's boot files are replaced when they are not those `boot=` names: boot_follow=0 turns it off.
pub fn boot_follow(conf: &str) -> bool {
    conf::get(conf, "boot_follow") != Some("0")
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
    usb_data_gib: Option<String>,
    lan_token: Option<bool>,
    boot_follow: Option<bool>,
}

impl Settings {
    /// Whether it turns the code for other devices on or off.
    pub fn sets_lan_token(&self) -> bool {
        self.lan_token.is_some()
    }

    /// Each key with its value as the file has it.
    fn values(&self) -> [(&'static str, Option<String>); 11] {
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
            ("usb_data_gib", trim(&self.usb_data_gib)),
            // On unless turned off.
            ("lan_token", self.lan_token.map(|on| if on { "" } else { "0" }.to_string())),
            ("boot_follow", self.boot_follow.map(|on| if on { "" } else { "0" }.to_string())),
        ]
    }
}

fn remove(lines: &mut Vec<String>, key: &str) {
    lines.retain(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != key));
}

pub fn save(settings: &Settings) -> Result<(), String> {
    let psk = settings.wifi_psk.clone();
    if psk.as_ref().is_some_and(|p| p.contains(['\n', '\r'])) {
        return Err("wifi_psk has a line break".into());
    }
    let values = settings.values();
    // Over the read and the replace: two saves at once would each drop the other's key.
    static SAVE: Mutex<()> = Mutex::new(());
    let _one = SAVE.lock().unwrap();
    let path = conf_path();
    let mut lines: Vec<String> =
        std::fs::read_to_string(&path).unwrap_or_default().lines().map(str::to_string).collect();
    // The passphrase stays in memory; one in the file goes.
    remove(&mut lines, "wifi_psk");
    for (key, v) in values {
        let Some(v) = v else { continue };
        conf::check(key, &v)?;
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
        let conf = lines("  image=a \r\n# x\n\nwifi_ssid= my net \nlabel=my root  \nnoise\n");
        assert_eq!(conf, "image=a\nwifi_ssid= my net \nlabel=my root\n");
        assert_eq!(conf::get(&conf, "wifi_ssid"), Some(" my net "));
        assert_eq!(conf::get(&conf, "label"), Some("my root"), "only a Wi-Fi name keeps its spaces");
    }

    #[test]
    fn a_payload_without_an_image_list_names_no_runtime() {
        if crate::images::has_catalog() {
            return;
        }
        let text = installer("image=a\nwifi_psk=p\n", InstallTarget::M2, None).unwrap();
        assert_eq!(text, "image=a\ntarget=m2\n");
    }
}
