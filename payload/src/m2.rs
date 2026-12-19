//! What keeps PS5 OS's volumes on the M.2 SSD mounted, read from the lists ps5os.rs gets from PS5 OS: no calls into
//! it here, so this is built and tested on any host.
use std::ffi::CString;

/// A volume on the M.2 SSD: ssd1..9 (ssd0 is the internal one).
pub fn is_m2(from: &str) -> bool {
    let d = from.strip_prefix("/dev/").unwrap_or(from).as_bytes();
    d.starts_with(b"ssd") && matches!(d.get(3), Some(b'1'..=b'9'))
}

/// Records of a kern.proc sysctl, each led by its size.
pub fn records(buf: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = buf;
    std::iter::from_fn(move || {
        let len = i32::from_ne_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let (r, next) = (rest.get(..len.max(4))?, &rest[len.max(4)..]);
        rest = next;
        (len > 0).then_some(r)
    })
}

/// `p` is `dir` or under it.
pub fn inside(p: &str, dir: &str) -> bool {
    p.strip_prefix(dir).is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

/// Of the mount table `mounts`, (from, on) each: those inside `on` or of a path in it (nullfs, such as
/// /mnt/original_m2 of /mnt/ext1), the deepest first.
pub fn inner(mounts: Vec<(String, CString)>, on: &str) -> Vec<(String, CString)> {
    let mut m: Vec<_> = mounts
        .into_iter()
        .filter(|(from, o)| {
            let o = o.to_string_lossy();
            o != on && (inside(&o, on) || inside(from, on))
        })
        .collect();
    m.sort_by_key(|(_, o)| std::cmp::Reverse(o.as_bytes().len()));
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_m2_volumes() {
        assert!(is_m2("/dev/ssd1") && is_m2("ssd9.user") && is_m2("/dev/ssd2p1"));
        assert!(!is_m2("/dev/ssd0") && !is_m2("/dev/ssd") && !is_m2("/dev/ssda") && !is_m2("/dev/da0p1"));
    }

    #[test]
    fn records_led_by_their_size() {
        let rec = |len: i32, fill: u8| [&len.to_ne_bytes()[..], &vec![fill; len as usize - 4]].concat();
        let buf = [rec(8, 1), rec(12, 2), rec(4, 0)].concat();
        let got: Vec<&[u8]> = records(&buf).collect();
        assert_eq!(got, [&rec(8, 1)[..], &rec(12, 2)[..], &rec(4, 0)[..]]);
        let cut = [rec(8, 1), 16i32.to_ne_bytes().to_vec()].concat();
        assert_eq!(records(&cut).count(), 1, "a record past the end");
        let ends = [rec(8, 1), 0i32.to_ne_bytes().to_vec(), rec(8, 3)].concat();
        assert_eq!(records(&ends).count(), 1, "a size of 0 ends the list");
    }

    #[test]
    fn mounts_in_a_volume_deepest_first() {
        assert!(inside("/mnt/ext1", "/mnt/ext1") && inside("/mnt/ext1/a", "/mnt/ext1"));
        assert!(!inside("/mnt/ext10", "/mnt/ext1") && !inside("/mnt", "/mnt/ext1"));
        let m = |from: &str, on: &str| (from.to_string(), CString::new(on).unwrap());
        let table = vec![
            m("/dev/ssd1", "/mnt/ext1"),
            m("tmpfs", "/mnt/ext1/a"),
            m("/mnt/ext1/games", "/mnt/original_m2"),
            m("tmpfs", "/mnt/ext1/a/b"),
            m("/dev/ssd0", "/mnt/ext10"),
        ];
        let ons: Vec<String> = inner(table, "/mnt/ext1").into_iter().map(|(_, o)| o.into_string().unwrap()).collect();
        assert_eq!(ons, ["/mnt/original_m2", "/mnt/ext1/a/b", "/mnt/ext1/a"]);
    }
}
