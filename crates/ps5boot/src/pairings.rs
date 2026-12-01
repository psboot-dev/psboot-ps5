//! ps5-bt-sync.json, the loader's copy of the PS5 OS's pairings.
use psboot::bt::Key;

/// The string value of "name" in a flat JSON object.
fn field<'a>(obj: &'a str, name: &str) -> Option<&'a str> {
    let rest = &obj[obj.find(&format!("\"{name}\""))? + name.len() + 2..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    Some(&rest[..rest.find('"')?])
}

pub fn keys_json(text: &str) -> Vec<Key> {
    let Some(at) = text.find("\"devices\"") else {
        return vec![];
    };
    text[at..]
        .split('{')
        .skip(1)
        .filter_map(|o| {
            let o = &o[..o.find('}')?];
            Key::parse(field(o, "peer")?, field(o, "key")?, 4)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json() {
        let j = r#"{"version":2,"adapter":null,"devices":[{"peer":"A0:5A:5E:01:02:03","name":"Wireless Controller","class":9480,"type":4,"key":"00112233445566778899AABBCCDDEEFF"},{"peer": "bad","key":"00"}],"skipped":0}"#;
        let k = keys_json(j);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].peer, [3, 2, 1, 0x5e, 0x5a, 0xa0]);
        assert_eq!(k[0].val[0], 0x00);
        assert_eq!(k[0].val[15], 0xff);
        assert!(keys_json("{}").is_empty());
    }
}
