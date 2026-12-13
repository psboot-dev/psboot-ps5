//! psboot-ps5-entries.txt: every root's boot entries, as stage-1 found them at
//! the last start. It writes the file next to the boot files; the payload
//! offers them. One per line: root, its name, entry id, title, tab-separated.

pub const FILE: &str = "psboot-ps5-entries.txt";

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

#[cfg(test)]
mod tests {
    use super::*;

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
