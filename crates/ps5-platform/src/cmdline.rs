//! cmdline.txt next to the boot files. The loader reads its first line.
use std::borrow::Cow;

/// Names the root for stage-1: LABEL=, UUID=, PARTLABEL=, PARTUUID= or a device.
pub const ROOT: &str = "psboot.root";

const NOW: &str = "psboot.";
/// How stage-1's options were spelled before; ps5boot.efi= still is, for the OS.
const OLD: &str = "ps5boot.";

fn key(word: &str) -> &str {
    word.split_once('=').map_or(word, |(k, _)| k)
}

/// `word` as it is spelled now.
pub fn current(word: &str) -> Cow<'_, str> {
    match word.strip_prefix(OLD) {
        Some(w) if key(w) != "efi" => format!("{NOW}{w}").into(),
        _ => word.into(),
    }
}

/// `key=value` as a stage-1 from before `psboot.<key>` reads it.
pub fn old(key: &str, value: &str) -> String {
    format!("{}={value}", key.replacen(NOW, OLD, 1))
}

/// `line` as spelled now, when it has words spelled as before; and those of them
/// that are not also there as spelled now, as with [`old`].
pub fn renamed(line: &str) -> Option<(String, Vec<&str>)> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let now: Vec<_> = words.iter().map(|w| current(w)).collect();
    let alone = |(w, n): &(&&str, &Cow<str>)| n != *w && !words.contains(&n.as_ref());
    let old = words.iter().zip(&now).filter(alone).map(|(w, _)| *w).collect();
    (now != words).then(|| (now.join(" "), old))
}

/// Every word on one line.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The last `key=`, as stage-1 reads it, in either spelling.
pub fn get<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.split_whitespace().rev().find_map(|a| a.split_once('=').filter(|(k, _)| current(k) == key).map(|(_, v)| v))
}

/// One line with `key=value` in place of any other `key=`, in either spelling.
pub fn set(text: &str, key: &str, value: &str) -> String {
    let arg = format!("{key}={value}");
    let old = text.split_whitespace().filter(|a| a.split_once('=').is_none_or(|(k, _)| current(k) != key));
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
    }

    #[test]
    fn old_spelling() {
        let c = "ps5boot.root=LABEL=a quiet ps5boot.menu=0 ps5boot.efi=UUID=1\n";
        assert_eq!(get(c, ROOT), Some("LABEL=a"));
        assert_eq!(get(c, "ps5boot.efi"), Some("UUID=1"));
        assert_eq!(get("psboot.root=a ps5boot.root=b", ROOT), Some("b"));
        assert_eq!(set(c, ROOT, "LABEL=b"), "quiet ps5boot.menu=0 ps5boot.efi=UUID=1 psboot.root=LABEL=b");
        assert_eq!(set("psboot.root=a ps5boot.root=b", ROOT, "c"), "psboot.root=c");
        let now = "psboot.root=LABEL=a quiet psboot.menu=0 ps5boot.efi=UUID=1";
        assert_eq!(renamed(c), Some((now.into(), vec!["ps5boot.root=LABEL=a", "ps5boot.menu=0"])));
        assert_eq!(renamed(now), None);
        assert_eq!(old(ROOT, "x"), "ps5boot.root=x");
        let both = format!("ps5boot.shell {} psboot.root=x", old(ROOT, "x"));
        assert_eq!(renamed(&both), Some(("psboot.shell psboot.root=x psboot.root=x".into(), vec!["ps5boot.shell"])));
    }
}
