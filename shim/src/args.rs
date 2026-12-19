//! The loader's command line, and words the shim adds to the kernel's.

/// The last value of `key` (with its `=`) on `line`.
pub fn option<'a>(line: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    line.split(|&c| c == b' ').filter_map(|a| a.strip_prefix(key)).next_back()
}

/// Not psboot.ps5.shim_display=0, the last value winning as for every option.
pub fn display_on(line: &[u8]) -> bool {
    option(line, b"psboot.ps5.shim_display=") != Some(b"0")
}

/// `line[..n]` with the words whose keys it lacks, before a `--` (the rest is init's): its new length, under
/// `line`'s.
pub fn with_words(line: &mut [u8], mut n: usize, words: &[&[u8]]) -> usize {
    for w in words {
        let mut at = 0;
        let mut end = n;
        let mut have = false;
        for a in line[..n].split(|&c| c == b' ') {
            if a == b"--" {
                end = at;
                break;
            }
            have |= !a.is_empty() && key(a) == key(w);
            at += a.len() + 1;
        }
        if have || n + 1 + w.len() >= line.len() {
            continue;
        }
        if end == n {
            // "a b" + w = "a b w".
            if n != 0 {
                line[n] = b' ';
                n += 1;
            }
            line[n..][..w.len()].copy_from_slice(w);
            n += w.len();
        } else {
            // "a -- c" + w = "a w -- c".
            line.copy_within(end..n, end + w.len() + 1);
            line[end..][..w.len()].copy_from_slice(w);
            line[end + w.len()] = b' ';
            n += w.len() + 1;
        }
    }
    n
}

fn key(w: &[u8]) -> &[u8] {
    w.split(|&c| c == b'=').next().unwrap_or(w)
}

#[cfg(test)]
mod tests {
    fn add(line: &str, words: &[&str]) -> String {
        let mut b = [0u8; 64];
        b[..line.len()].copy_from_slice(line.as_bytes());
        let words: [&[u8]; 2] = [words[0].as_bytes(), words[1].as_bytes()];
        let n = super::with_words(&mut b, line.len(), &words);
        String::from_utf8(b[..n].to_vec()).unwrap()
    }

    #[test]
    fn last_option() {
        let line = b"a psboot.ps5.shim_quiet=1 psboot.ps5.shim_quiet=0 b";
        assert_eq!(super::option(line, b"psboot.ps5.shim_quiet="), Some(b"0".as_slice()));
        assert_eq!(super::option(b"a psboot.ps5.shim_quietx=0", b"psboot.ps5.shim_quiet="), None);
        assert_eq!(super::option(b"", b"psboot.ps5.shim_quiet="), None);
    }

    #[test]
    fn last_display_wins() {
        assert!(super::display_on(b"a"));
        assert!(!super::display_on(b"psboot.ps5.shim_display=1 psboot.ps5.shim_display=0"));
        assert!(super::display_on(b"psboot.ps5.shim_display=0 b psboot.ps5.shim_display=1"));
    }

    #[test]
    fn room_for_the_nul() {
        let mut b = *b"0123456789......";
        assert_eq!(super::with_words(&mut b, 10, &[b"abcde"]), 10);
        assert_eq!(super::with_words(&mut b, 10, &[b"abcd"]), 15);
        assert_eq!(&b[..15], b"0123456789 abcd");
    }

    #[test]
    fn words_before_dashes() {
        assert_eq!(add("", &["quiet", "a=1"]), "quiet a=1");
        assert_eq!(add("x y=2", &["quiet", "a=1"]), "x y=2 quiet a=1");
        assert_eq!(add("x a=0", &["quiet", "a=1"]), "x a=0 quiet");
        assert_eq!(add("x -- y", &["quiet", "a=1"]), "x quiet a=1 -- y");
        assert_eq!(add("-- quiet", &["quiet", "a=1"]), "quiet a=1 -- quiet");
        assert_eq!(add("x --", &["quiet", "a=1"]), "x quiet a=1 --");
        assert_eq!(add("x loglevel=7 -- y", &["quiet", "loglevel=3"]), "x loglevel=7 quiet -- y");
        assert_eq!(add("x", &["quiet", "a=123456789012345678901234567890123456789012345678901234567890"]), "x quiet");
    }
}
