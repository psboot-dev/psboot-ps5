//! ps5boot-entries.txt: every root's boot entries, as stage-1 found them at
//! the last start. It writes the file next to the boot files; the payload
//! offers them. One per line: root, its name, entry id, title, tab-separated.

pub const FILE: &str = "ps5boot-entries.txt";

#[derive(Debug, PartialEq)]
pub struct Entry {
    /// How psboot.root= names the root.
    pub root: String,
    pub name: String,
    /// What psboot.entry= takes.
    pub id: String,
    pub title: String,
}

pub fn format(entries: &[Entry]) -> String {
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    entries.iter().map(|e| format!("{}\t{}\t{}\t{}\n", e.root, clean(&e.name), clean(&e.id), clean(&e.title))).collect()
}

pub fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|l| match l.splitn(4, '\t').collect::<Vec<_>>()[..] {
            [root, name, id, title] => {
                Some(Entry { root: root.into(), name: name.into(), id: id.into(), title: title.into() })
            }
            _ => None,
        })
        .collect()
}

/// The entry after the default one, when one root alone has several: its previous deployment.
pub fn previous(list: &[Entry]) -> Option<&Entry> {
    let mut roots: Vec<&str> = list.iter().map(|e| e.root.as_str()).collect();
    roots.sort();
    roots.dedup();
    let mut second = roots.iter().filter_map(|r| list.iter().filter(|e| e.root == *r).nth(1));
    second.next().filter(|_| second.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_deployment() {
        let e = |root: &str, id: &str| Entry { root: root.into(), name: "n".into(), id: id.into(), title: id.into() };
        let m2 = [e("LABEL=m2", "new"), e("LABEL=m2", "old"), e("LABEL=m2", "older")];
        assert_eq!(previous(&m2).map(|e| e.id.as_str()), Some("old"));
        assert_eq!(previous(&[e("LABEL=usb", "only"), e("LABEL=m2", "new"), e("LABEL=m2", "old")]), Some(&m2[1]));
        assert_eq!(previous(&m2[..1]), None);
        assert_eq!(previous(&[]), None);
        let two = [e("a", "1"), e("a", "2"), e("b", "1"), e("b", "2")];
        assert_eq!(previous(&two), None, "which root is meant is not known");
    }

    #[test]
    fn round_trip() {
        let e = |title: &str| Entry {
            root: "PARTUUID=1-2".into(),
            name: "ps5root".into(),
            id: "c0ffee.0".into(),
            title: title.into(),
        };
        let text = format(&[e("Fedora\t43\n(ostree:0)")]);
        assert_eq!(text, "PARTUUID=1-2\tps5root\tc0ffee.0\tFedora 43 (ostree:0)\n");
        assert_eq!(parse(&format!("{text}broken line\n")), [e("Fedora 43 (ostree:0)")]);
    }
}
