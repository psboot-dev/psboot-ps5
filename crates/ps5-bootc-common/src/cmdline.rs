//! cmdline.txt next to the boot files. The loader reads its first line.

/// Names the root for stage-1: LABEL=, UUID=, PARTLABEL=, PARTUUID= or a device.
pub const ROOT: &str = "ps5boot.root";

/// Every word on one line.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn get<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.split_whitespace().find_map(|a| a.strip_prefix(key)?.strip_prefix('='))
}

/// One line with `key=value` in place of any other `key=`.
pub fn set(text: &str, key: &str, value: &str) -> String {
    let arg = format!("{key}={value}");
    let old = text.split_whitespace().filter(|a| a.strip_prefix(key).is_none_or(|r| !r.starts_with('=')));
    old.chain([arg.as_str()]).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        let c = "quiet ps5boot.root=LABEL=a\r\nps5boot.rootx=1  rw\n";
        assert_eq!(one_line(c), "quiet ps5boot.root=LABEL=a ps5boot.rootx=1 rw");
        assert_eq!(get(c, ROOT), Some("LABEL=a"));
        assert_eq!(get(c, "ps5boot.entry"), None);
        assert_eq!(set(c, ROOT, "LABEL=b"), "quiet ps5boot.rootx=1 rw ps5boot.root=LABEL=b");
        assert_eq!(set("", ROOT, "x"), "ps5boot.root=x");
    }
}
