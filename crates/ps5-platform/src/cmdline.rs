//! cmdline.txt next to the boot files. The loader reads its first line.

/// Names the root for stage-1: LABEL=, UUID=, PARTLABEL=, PARTUUID= or a device.
pub const ROOT: &str = "psboot.root";

/// Every word on one line.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The last `key=`, as stage-1 reads it.
pub fn get<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.split_whitespace().rev().find_map(|a| a.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
}

/// One line with `key=value` in place of any other `key=`.
pub fn set(text: &str, key: &str, value: &str) -> String {
    let arg = format!("{key}={value}");
    let old = text.split_whitespace().filter(|a| a.split_once('=').is_none_or(|(k, _)| k != key));
    old.chain([arg.as_str()]).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        let c = "quiet psboot.root=LABEL=a\r\npsboot.rootx=1  rw\n";
        assert_eq!(one_line(c), "quiet psboot.root=LABEL=a psboot.rootx=1 rw");
        assert_eq!(get(c, ROOT), Some("LABEL=a"));
        assert_eq!(get(c, "psboot.entry"), None);
        assert_eq!(set(c, ROOT, "LABEL=b"), "quiet psboot.rootx=1 rw psboot.root=LABEL=b");
        assert_eq!(set("", ROOT, "x"), "psboot.root=x");
        assert_eq!(set("psboot.root=a psboot.root=b", ROOT, "c"), "psboot.root=c");
    }
}
