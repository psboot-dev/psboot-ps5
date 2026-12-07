//! key=value settings: the payload's /data/ps5-bootc.conf, and the
//! installer's, which the payload puts at the front of its initramfs.

/// The installer's settings in its initramfs.
pub const INSTALL: &str = "ps5-bootc-install.conf";

/// The first `key=`, unless it is empty.
pub fn get<'a>(conf: &'a str, key: &str) -> Option<&'a str> {
    let v = conf.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))?;
    Some(v.trim_end_matches('\r')).filter(|v| !v.is_empty())
}

/// `key=` with anything but 0.
pub fn on(conf: &str, key: &str) -> bool {
    get(conf, key).is_some_and(|v| v != "0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conf() {
        let c = "# x\nimage=ghcr.io/a/b:c\r\nwifi_psk=a=b \nimage=other\ndryrun=\nlabel=0\n";
        assert_eq!(get(c, "image"), Some("ghcr.io/a/b:c"));
        assert_eq!(get(c, "wifi_psk"), Some("a=b "));
        assert_eq!(get(c, "dryrun"), None);
        assert_eq!(get(c, "wifi"), None);
        assert!(on(c, "image") && !on(c, "dryrun") && !on(c, "label"));
    }
}
