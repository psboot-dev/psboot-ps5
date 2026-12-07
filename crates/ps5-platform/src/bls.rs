//! Boot Loader Specification type 1 entries (loader/entries/*.conf): the one that boots by default, in
//! psboot's order (systemd-boot's), and the deployment it boots.
use std::cmp::Ordering;

#[derive(Debug, Default, PartialEq)]
pub struct Entry {
    /// Its file's name.
    pub file: String,
    pub version: Option<String>,
    pub machine_id: Option<String>,
    pub sort_key: Option<String>,
    /// Every `options` line, joined.
    pub options: String,
}

pub fn parse(file: &str, text: &str) -> Entry {
    let mut e = Entry { file: file.into(), ..Entry::default() };
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        let Some((k, v)) = line.split_once(char::is_whitespace) else { continue };
        let v = v.trim().to_string();
        match k {
            "version" => e.version = Some(v),
            "machine-id" | "machine_id" => e.machine_id = Some(v),
            "sort-key" | "sort_key" => e.sort_key = Some(v),
            "options" if e.options.is_empty() => e.options = v,
            "options" => e.options = format!("{} {v}", e.options),
            _ => {}
        }
    }
    e
}

/// UAPI version order: digit runs numerically, the rest bytewise.
fn vercmp(a: &str, b: &str) -> Ordering {
    fn digits(s: &[u8]) -> (&[u8], &[u8]) {
        let n = s.iter().take_while(|c| c.is_ascii_digit()).count();
        let z = s[..n].iter().take_while(|&&c| c == b'0').count();
        (&s[z..n], &s[n..])
    }
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let ((da, ra), (db, rb)) = (digits(a), digits(b));
                let o = da.len().cmp(&db.len()).then(da.cmp(db));
                if o.is_ne() {
                    return o;
                }
                (a, b) = (ra, rb);
            }
            (Some(x), Some(y)) if x != y => return x.cmp(y),
            _ => (a, b) = (&a[1..], &b[1..]),
        }
    }
}

/// A file name's boot counter, `+LEFT[-DONE]` before `.conf`: the name without it, and tries left.
fn counter(file: &str) -> (String, Option<u32>) {
    let Some((stem, c)) = file.strip_suffix(".conf").and_then(|s| s.rsplit_once('+')) else {
        return (file.into(), None);
    };
    let num = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u32>().ok()).flatten();
    let left = match c.split_once('-') {
        Some((l, d)) => num(d).and(num(l)),
        None => num(c),
    };
    match left {
        Some(l) => (format!("{stem}.conf"), Some(l)),
        None => (file.into(), None),
    }
}

/// Boot order: no tries left last; with a sort-key first, by it, then by machine-id; the newest version;
/// then the file name, descending.
fn order(a: &Entry, b: &Entry) -> Ordering {
    let ver = |e: &Entry| e.version.clone().unwrap_or_else(|| "0".into());
    let ((na, la), (nb, lb)) = (counter(&a.file), counter(&b.file));
    (la == Some(0))
        .cmp(&(lb == Some(0)))
        .then_with(|| a.sort_key.is_none().cmp(&b.sort_key.is_none()))
        .then_with(|| a.sort_key.cmp(&b.sort_key))
        .then_with(|| a.machine_id.cmp(&b.machine_id))
        .then_with(|| vercmp(&ver(b), &ver(a)))
        .then_with(|| vercmp(&nb, &na))
}

/// The entry that boots unless another is picked.
pub fn default(entries: &[Entry]) -> Option<&Entry> {
    entries.iter().min_by(|a, b| order(a, b))
}

/// What an entry boots, from its options.
#[derive(Debug, PartialEq)]
pub enum Deployment {
    /// `ostree=`: a link, from the root, to ostree/deploy/<stateroot>/deploy/<checksum>.<serial>, whose
    /// origin file is beside it.
    Ostree(String),
    /// `composefs=` or `composefs.digest=v1-sha512-12:<digest>`: the image's verity digest; its state, and
    /// origin, are in state/deploy/<digest>/.
    Composefs(String),
}

impl Deployment {
    pub fn of(options: &str) -> Option<Deployment> {
        options.split_whitespace().find_map(|a| match a.split_once('=')? {
            ("ostree", p) => Some(Deployment::Ostree(p.into())),
            ("composefs" | "composefs.digest", d) => {
                Some(Deployment::Composefs(d.trim_start_matches('?').rsplit(':').next()?.into()))
            }
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_entry() {
        let e = |file: &str, text: &str| parse(file, text);
        let pick = |v: Vec<Entry>| default(&v).unwrap().file.clone();
        let ostree = || vec![e("ostree-1.conf", "version 1\n"), e("ostree-2.conf", "version 2\n")];
        assert_eq!(pick(ostree()), "ostree-2.conf");
        let mut bootc = ostree();
        bootc.push(e("bootc_fedora-44-0.conf", "version 44\nsort-key bootc-fedora-1"));
        bootc.push(e("bootc_fedora-44-1.conf", "version 44\nsort-key bootc-fedora-0"));
        assert_eq!(pick(bootc), "bootc_fedora-44-1.conf", "a sort-key first, the lowest");
        let v = vec![e("a+0-3.conf", "version 9"), e("b+2.conf", "version 3"), e("c.conf", "version 10")];
        assert_eq!(pick(v), "c.conf");
        let v = vec![e("a+0-3.conf", "version 9"), e("b+2.conf", "version 3")];
        assert_eq!(pick(v), "b+2.conf", "no tries left: last");
        assert_eq!(pick(vec![e("x-9.conf", ""), e("x-10.conf", "")]), "x-10.conf");
        assert!(default(&[]).is_none());
    }

    #[test]
    fn deployments() {
        let o = parse("x.conf", "options root=LABEL=ps5root rw\noptions ostree=/ostree/boot.1/default/ab/0 # x\n");
        assert_eq!(o.options, "root=LABEL=ps5root rw ostree=/ostree/boot.1/default/ab/0");
        assert_eq!(Deployment::of(&o.options), Some(Deployment::Ostree("/ostree/boot.1/default/ab/0".into())));
        assert_eq!(Deployment::of("rw composefs=?c0ffee"), Some(Deployment::Composefs("c0ffee".into())));
        assert_eq!(Deployment::of("composefs.digest=c0ffee"), Some(Deployment::Composefs("c0ffee".into())));
        let v1 = Deployment::of("rw composefs.digest=?v1-sha512-12:c0ffee");
        assert_eq!(v1, Some(Deployment::Composefs("c0ffee".into())));
        assert_eq!(Deployment::of("root=x rw"), None);
    }

    #[test]
    fn version_order() {
        use Ordering::{Equal, Greater, Less};
        for (a, b, o) in [
            ("1", "2", Less),
            ("9", "10", Less),
            ("007", "7", Equal),
            ("6.9.12", "6.10.0", Less),
            ("6.10", "6.10.0", Less),
            ("44.20260101.0", "44.20251231.3", Greater),
            ("1a", "1b", Less),
        ] {
            assert_eq!((vercmp(a, b), vercmp(b, a)), (o, o.reverse()), "{a} and {b}");
        }
    }
}
