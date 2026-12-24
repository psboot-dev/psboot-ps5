//! cmdline.txt next to the boot files. The loader reads its first line.

/// Names the root for stage-1: LABEL=, UUID=, PARTLABEL=, PARTUUID= or a device.
pub const ROOT: &str = "psboot.root";

/// The arguments a cmdline.txt gives: its first line.
pub fn line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

/// Every word on one line.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The last `key=` of its [`line`], as stage-1 reads it.
pub fn get<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    line(text).split_whitespace().rev().find_map(|a| a.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
}

/// `text` with `key=value` in its [`line`], in place of any other `key=`; no newline at its end.
pub fn set(text: &str, key: &str, value: &str) -> String {
    let arg = format!("{key}={value}");
    let old = line(text).split_whitespace().filter(|a| a.split_once('=').is_none_or(|(k, _)| k != key));
    let new = old.chain([arg.as_str()]).collect::<Vec<_>>().join(" ");
    match text.trim_end().split_once('\n') {
        Some((_, rest)) => format!("{new}\n{rest}"),
        None => new,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_platform_kernels() {
        let platform = include_str!("../../../platform/cmdline");
        for w in crate::DEFAULT_CMDLINE.split(' ') {
            assert!(platform.lines().any(|l| l == w), "{w}");
        }
        let modprobe = include_str!("../../../stage1/ps5-modprobe.conf");
        for l in modprobe.lines().filter_map(|l| l.strip_prefix("options ")) {
            assert!(platform.lines().any(|p| p == l.replacen(' ', ".", 1)), "{l}");
        }
    }

    #[test]
    fn args() {
        let c = "quiet psboot.root=LABEL=a  psboot.rootx=1 rw\r\n";
        assert_eq!(one_line("a  b\r\nc\n"), "a b c");
        assert_eq!(get(c, ROOT), Some("LABEL=a"));
        assert_eq!(get(c, "psboot.entry"), None);
        assert_eq!(set(c, ROOT, "LABEL=b"), "quiet psboot.rootx=1 rw psboot.root=LABEL=b");
        assert_eq!(set("", ROOT, "x"), "psboot.root=x");
        // What follows the first line is a note, or arguments kept for later.
        let two = "quiet\nold: psboot.root=LABEL=c\n";
        assert_eq!((line(two), line("\nquiet"), line("")), ("quiet", "", ""));
        assert_eq!(get(two, ROOT), None);
        assert_eq!(set(two, ROOT, "x"), "quiet psboot.root=x\nold: psboot.root=LABEL=c");
        assert_eq!(set("psboot.root=a psboot.root=b", ROOT, "c"), "psboot.root=c");
    }
}
