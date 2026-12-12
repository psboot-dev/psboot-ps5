//! The image list (PSBOOT_CATALOG, an image repository's catalog, its ps5 entry): the images to pick from, the
//! prefix of their names on the registry and the runtime its installer method runs in; the tags from the registry.
use crate::config::{IMAGE_CACHE, IMAGE_RETRY, LOOKUP_THREADS, STACK};
use crate::registry;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

/// The image list: PSBOOT_CATALOG (tests, whose stand-in serves http), else over https only from PSBOOT_CATALOG at
/// build time (the repository's CATALOG variable).
fn read_catalog() -> Result<(String, Vec<u8>), String> {
    let nonempty = |u: &String| !u.is_empty();
    if let Some(url) = registry::test_hook("PSBOOT_CATALOG").filter(nonempty) {
        return registry::get_bytes(&url).map(|b| (url, b));
    }
    let url = option_env!("PSBOOT_CATALOG").map(String::from).filter(nonempty);
    let url = url.ok_or("no image list (PSBOOT_CATALOG)")?;
    let body = registry::get_https(&url).map_err(|e| format!("{e} (the image list is read over https only)"))?;
    Ok((url, body))
}

static CATALOG: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

/// The catalog's entry for this platform.
const PLATFORM: &str = "ps5";

/// The image list, read again after IMAGE_CACHE.
fn catalog() -> Result<Value, String> {
    if let Some((t, v)) = &*CATALOG.lock().unwrap()
        && t.elapsed() < IMAGE_CACHE
    {
        return Ok(v.clone());
    }
    let (url, body) = read_catalog()?;
    let all: Value = serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))?;
    let v = all.get(PLATFORM).filter(|v| v.is_object()).ok_or(format!("{url} has no {PLATFORM} images"))?.clone();
    *CATALOG.lock().unwrap() = Some((Instant::now(), v.clone()));
    Ok(v)
}

/// The list's images, `images` before `per_release`.
fn entries(list: &Value) -> impl Iterator<Item = &Value> {
    ["images", "per_release"].iter().flat_map(|k| list[k].as_array().into_iter().flatten())
}

/// An image's tag: its own, else latest.
fn tag(i: &Value) -> &str {
    i["tag"].as_str().unwrap_or("latest")
}

/// `<name>:<tag>` of the list's first image called name.
fn tagged(list: &Value, name: &str) -> Option<String> {
    entries(list).find(|i| i["name"] == name).map(|i| format!("{name}:{}", tag(i)))
}

/// For the page, without waiting for the network: the prefix and the list's first image, as last read.
pub fn known() -> (Option<String>, Option<String>) {
    let c = CATALOG.lock().unwrap();
    let Some((_, v)) = &*c else { return (None, None) };
    let prefix = v["prefix"].as_str().map(str::to_string);
    let first = entries(v).find_map(|i| Some(format!("{}:{}", i["name"].as_str()?, tag(i))));
    let default = prefix.as_ref().zip(first).map(|(p, n)| format!("{p}{n}"));
    (prefix, default)
}

/// The runtime the list's installer method runs in, for roots its disk images do not make.
pub fn runtime() -> Result<String, String> {
    let v = catalog()?;
    v["runtime"].as_str().map(str::to_string).ok_or_else(|| "the image list names no runtime".into())
}

/// image's disk image by the digest the list's `disks` names for `<name>:<tag>`, as
/// `<prefix><name>-disk:<tag>@sha256:…`; None for an image the list names no digest for.
pub fn pinned_disk(image: &str) -> Option<String> {
    pin(&catalog().ok()?, image)
}

fn pin(list: &Value, image: &str) -> Option<String> {
    let r = registry::Reference::parse(image).ok().filter(|r| r.digest.is_none())?;
    let tag = r.tag.as_deref()?;
    let repo = format!("{}/{}", r.registry, r.repository);
    let name = repo.strip_prefix(list["prefix"].as_str()?)?;
    let digest = list["disks"][format!("{name}:{tag}")].as_str()?;
    registry::Reference::parse(&format!("{repo}-disk:{tag}@{digest}")).ok().map(|r| r.to_string())
}

/// bazzite, owner/ps5-bazzite or ghcr.io/owner/ps5-bazzite, with or without a tag. A name alone is the list's,
/// ps5-bazzite too where its prefix ends in ps5-, at the tag the list gives it.
pub fn normalize(r: &str) -> String {
    let r = r.trim().trim_start_matches("docker://");
    let host = r.split_once('/').is_some_and(|(h, _)| h.contains(['.', ':']) || h == "localhost");
    if r.is_empty() || host {
        r.to_string()
    } else if r.contains('/') {
        format!("ghcr.io/{r}")
    } else if let Ok(list) = catalog() {
        named(&list, r)
    } else {
        r.to_string()
    }
}

fn named(list: &Value, r: &str) -> String {
    let Some(p) = list["prefix"].as_str() else { return r.to_string() };
    let name = if p.ends_with("ps5-") { r.strip_prefix("ps5-").unwrap_or(r) } else { r };
    format!("{p}{}", tagged(list, name).as_deref().unwrap_or(name))
}

fn names(list: &Value) -> Vec<&str> {
    let mut names: Vec<&str> = vec![];
    for n in entries(list).filter_map(|i| i["name"].as_str()) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names
}

fn order(t: &str) -> (bool, i64) {
    (t != "latest", -t.parse::<i64>().unwrap_or(0))
}

fn lookup(prefix: &str, name: &str) -> (String, Vec<String>) {
    let tags = registry::disk(&format!("{prefix}{name}")).and_then(|d| registry::tags(&d)).unwrap_or_default();
    (name.to_string(), tags)
}

/// The images to offer, `(name, tag)`, of the tags `found` on the registry: those the `images` entries name, in
/// their order; then every tag of a `per_release` name, latest first, then the newest release. A name in both is
/// at the tags its `images` entries name.
fn offered(list: &Value, found: &HashMap<String, Vec<String>>) -> Vec<(String, String)> {
    let has = |n: &str, t: &str| found.get(n).is_some_and(|f| f.iter().any(|f| f == t));
    let mut out: Vec<(String, String)> = vec![];
    for i in list["images"].as_array().into_iter().flatten() {
        let (Some(n), t) = (i["name"].as_str(), tag(i)) else { continue };
        if has(n, t) && !out.iter().any(|o| o.0 == n && o.1 == t) {
            out.push((n.to_string(), t.to_string()));
        }
    }
    for n in list["per_release"].as_array().into_iter().flatten().filter_map(|i| i["name"].as_str()) {
        if list["images"].as_array().into_iter().flatten().any(|i| i["name"] == n) || out.iter().any(|o| o.0 == n) {
            continue;
        }
        let mut tags = found.get(n).cloned().unwrap_or_default();
        tags.sort_by_key(|t| order(t));
        out.extend(tags.into_iter().map(|t| (n.to_string(), t)));
    }
    out
}

fn look_up() -> Value {
    let list = match catalog() {
        Ok(l) => l,
        Err(e) => return json!({ "error": e }),
    };
    let Some(prefix) = list["prefix"].as_str() else { return json!({ "error": "the image list has no prefix" }) };
    let names = names(&list);
    let found: HashMap<String, Vec<String>> = std::thread::scope(|s| {
        let jobs: Vec<_> = names
            .chunks(names.len().div_ceil(LOOKUP_THREADS).max(1))
            .map(|c| {
                std::thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(s, || c.iter().map(|n| lookup(prefix, n)).collect::<Vec<_>>())
            })
            .collect();
        jobs.into_iter().flat_map(|j| j.ok().and_then(|j| j.join().ok()).unwrap_or_default()).collect()
    });
    let found: Vec<Value> = offered(&list, &found)
        .into_iter()
        .map(|(name, tag)| json!({ "ref": format!("{prefix}{name}:{tag}"), "name": name, "tag": tag }))
        .collect();
    match found.is_empty() {
        true => json!({ "error": "could not reach ghcr.io" }),
        false => json!({ "images": found }),
    }
}

#[derive(Default)]
struct Cache {
    looking: bool,
    found: Option<(Instant, Value)>,
}

/// The list as last looked up, `pending` while the first lookup runs. The lookups have a thread of their own:
/// the registry can take minutes, and the page's other requests go on.
pub fn list() -> Value {
    static CACHE: Mutex<Cache> = Mutex::new(Cache { looking: false, found: None });
    let mut c = CACHE.lock().unwrap();
    let keep = |v: &Value| if v["error"].is_null() { IMAGE_CACHE } else { IMAGE_RETRY };
    if !c.looking && c.found.as_ref().is_none_or(|(t, v)| t.elapsed() >= keep(v)) {
        let look = || {
            let v = look_up();
            *CACHE.lock().unwrap() = Cache { looking: false, found: Some((Instant::now(), v)) };
        };
        c.looking = std::thread::Builder::new().stack_size(STACK).spawn(look).is_ok();
    }
    match &c.found {
        Some((_, v)) if !c.looking || v["error"].is_null() => v.clone(),
        _ if c.looking => json!({ "pending": true }),
        _ => json!({ "error": "cannot start a thread" }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_disks() {
        let d = format!("sha256:{}", "a".repeat(64));
        let list = json!({
            "prefix": "ghcr.io/o/ps5-",
            "disks": { "bazzite:latest": d, "fedora-kinoite:44": d, "bad:latest": "sha256:abc" },
        });
        let pinned = |image: &str| pin(&list, image);
        assert_eq!(pinned("ghcr.io/o/ps5-bazzite:latest"), Some(format!("ghcr.io/o/ps5-bazzite-disk:latest@{d}")));
        assert_eq!(pinned("ghcr.io/o/ps5-bazzite"), Some(format!("ghcr.io/o/ps5-bazzite-disk:latest@{d}")));
        assert_eq!(
            pinned("ghcr.io/o/ps5-fedora-kinoite:44"),
            Some(format!("ghcr.io/o/ps5-fedora-kinoite-disk:44@{d}"))
        );
        for image in [
            "ghcr.io/o/ps5-fedora-kinoite:43",
            "ghcr.io/o/ps5-aurora:latest",
            "ghcr.io/other/ps5-bazzite:latest",
            "ghcr.io/o/ps5-bazzite-disk:latest",
            &format!("ghcr.io/o/ps5-bazzite@{d}"),
            "ghcr.io/o/ps5-bad:latest",
            "not a reference",
        ] {
            assert_eq!(pinned(image), None, "{image}");
        }
        assert_eq!(pin(&json!({ "prefix": "ghcr.io/o/ps5-" }), "ghcr.io/o/ps5-bazzite:latest"), None);
    }

    #[test]
    fn a_name_alone_is_at_the_lists_tag() {
        let list = json!({
            "prefix": "ghcr.io/o/ps5-",
            "images": [{ "name": "bazzite" }, { "name": "almalinux", "tag": "10" }],
            "per_release": [{ "name": "fedora-kinoite" }],
        });
        assert_eq!(named(&list, "bazzite"), "ghcr.io/o/ps5-bazzite:latest");
        assert_eq!(named(&list, "ps5-almalinux"), "ghcr.io/o/ps5-almalinux:10");
        assert_eq!(named(&list, "almalinux:10-kitten"), "ghcr.io/o/ps5-almalinux:10-kitten");
        let d = format!("sha256:{}", "a".repeat(64));
        assert_eq!(named(&list, &format!("almalinux@{d}")), format!("ghcr.io/o/ps5-almalinux@{d}"));
        assert_eq!(named(&list, "fedora-kinoite"), "ghcr.io/o/ps5-fedora-kinoite:latest");
        assert_eq!(named(&list, "other"), "ghcr.io/o/ps5-other");
        assert_eq!(named(&json!({}), "bazzite"), "bazzite");
    }

    #[test]
    fn the_tags_the_list_names() {
        let list = json!({
            "images": [
                { "name": "bazzite", "tag": "stable" },
                { "name": "bluefin", "tag": "stable" },
                { "name": "old" },
                { "name": "bluefin", "tag": "lts" },
                { "name": "gone", "tag": "10" },
                { "name": "bazzite", "tag": "stable" },
            ],
            "per_release": [{ "name": "fedora-kinoite" }, { "name": "bluefin" }],
        });
        let found = |l: &[(&str, &[&str])]| {
            l.iter().map(|(n, t)| (n.to_string(), t.iter().map(|t| t.to_string()).collect())).collect()
        };
        let found = found(&[
            ("bazzite", &["latest", "stable"]),
            ("bluefin", &["latest", "lts", "stable", "gts"]),
            ("old", &["latest"]),
            ("gone", &["latest"]),
            ("fedora-kinoite", &["43", "latest", "44"]),
        ]);
        let offered: Vec<String> = offered(&list, &found).into_iter().map(|(n, t)| format!("{n}:{t}")).collect();
        let want = ["bazzite:stable", "bluefin:stable", "old:latest", "bluefin:lts"];
        let want = want.into_iter().chain(["fedora-kinoite:latest", "fedora-kinoite:44", "fedora-kinoite:43"]);
        assert_eq!(offered, want.collect::<Vec<_>>());
    }
}
