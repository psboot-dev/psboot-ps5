//! The image list (PSBOOT_CATALOG, an image repository's catalog, version 2, its ps5 list): the images to pick
//! from, each by its full reference with its disk image's, and the runtime its installer method runs in; which of
//! their disk images' tags are there now, from the registry.
use crate::config::{IMAGE_CACHE, IMAGE_RETRY, LOOKUP_THREADS, STACK};
use crate::registry::{self, Reference};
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

/// The catalog's version this payload reads.
const VERSION: u64 = 2;
/// The catalog's list for this platform.
const PLATFORM: &str = "ps5";
/// How the payload installs a list's images: bootc's, through the list's runtime or as its disk images.
const METHOD: &str = "bootc";

/// The image list, read again after IMAGE_CACHE.
fn catalog() -> Result<Value, String> {
    if let Some((t, v)) = &*CATALOG.lock().unwrap()
        && t.elapsed() < IMAGE_CACHE
    {
        return Ok(v.clone());
    }
    let (url, body) = read_catalog()?;
    let all: Value = serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))?;
    let v = ours(&all).map_err(|e| format!("{url}: {e}"))?;
    *CATALOG.lock().unwrap() = Some((Instant::now(), v.clone()));
    Ok(v)
}

/// The catalog's list for this platform, if the payload reads the catalog's version and installs the list's method.
fn ours(all: &Value) -> Result<Value, String> {
    if all["version"].as_u64() != Some(VERSION) {
        return Err(format!("catalog version {}, this payload reads version {VERSION}", all["version"]));
    }
    let v = all["platforms"].get(PLATFORM).filter(|v| v.is_object()).ok_or(format!("no {PLATFORM} images"))?;
    match v["method"].as_str() {
        Some(METHOD) => Ok(v.clone()),
        m => Err(format!(
            "the {PLATFORM} list's method is {}, this payload installs {METHOD} lists",
            m.unwrap_or("none")
        )),
    }
}

/// The list's entries, `images` before `per_release`.
fn entries(list: &Value) -> impl Iterator<Item = &Value> {
    ["images", "per_release"].iter().flat_map(|k| list[k].as_array().into_iter().flatten())
}

/// The list's images by tag: the `images` entries, then the `per_release` entries' releases.
fn tagged(list: &Value) -> impl Iterator<Item = &Value> {
    let releases = list["per_release"].as_array().into_iter().flatten();
    let releases = releases.flat_map(|i| i["releases"].as_array().into_iter().flatten());
    list["images"].as_array().into_iter().flatten().chain(releases)
}

/// A reference's registry and repository, without its tag and digest.
fn repository(r: &Reference) -> String {
    format!("{}/{}", r.registry, r.repository)
}

/// For the page, without waiting for the network: the list's first image, as last read.
pub fn known() -> Option<String> {
    let c = CATALOG.lock().unwrap();
    let (_, v) = c.as_ref()?;
    entries(v).find_map(|i| i["image"].as_str()).map(str::to_string)
}

/// The runtime the list's installer method runs in, for roots its disk images do not make.
pub fn runtime() -> Result<String, String> {
    let v = catalog()?;
    v["runtime"].as_str().map(str::to_string).ok_or_else(|| "the image list names no runtime".into())
}

/// image's disk image as the list names it, by digest; None for an image the list names no disk image for.
pub fn pinned_disk(image: &str) -> Option<String> {
    pin(&catalog().ok()?, image)
}

fn pin(list: &Value, image: &str) -> Option<String> {
    let r = Reference::parse(image).ok().filter(|r| r.digest.is_none())?;
    let same = |i: &&Value| i["image"].as_str().and_then(|i| Reference::parse(i).ok()).is_some_and(|i| i == r);
    let disk = tagged(list).filter(same).find_map(|i| i["disk"].as_str())?;
    Reference::parse(disk).ok().filter(|d| d.digest.is_some()).map(|d| d.to_string())
}

/// bazzite, owner/ps5-bazzite or ghcr.io/owner/ps5-bazzite, with or without a tag. A name alone is the list's
/// (its entry's name or its image's, ps5-bazzite), at the tag the list gives it.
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
    let (name, rest) = r.split_at(r.find([':', '@']).unwrap_or(r.len()));
    let image = |i: &Value| i["image"].as_str().and_then(|i| Reference::parse(i).ok());
    let called =
        |i: &&Value| i["name"] == name || image(i).is_some_and(|i| i.repository.rsplit('/').next() == Some(name));
    match entries(list).find(called) {
        Some(i) if rest.is_empty() => i["image"].as_str().unwrap_or(r).to_string(),
        Some(i) => image(i).map_or(r.to_string(), |i| format!("{}{rest}", repository(&i))),
        None => r.to_string(),
    }
}

fn order(t: &str) -> (bool, i64) {
    (t != "latest", -t.parse::<i64>().unwrap_or(0))
}

/// A disk image's repository and its tag.
fn disk_tag(i: &Value) -> Option<(String, String)> {
    let r = Reference::parse(i["disk"].as_str()?).ok()?;
    Some((repository(&r), r.tag?))
}

/// The images to offer, `(image, name, tag)`: those whose disk image's tag was `found` on the registry, by
/// repository. The `images` entries in their order; then the releases of a `per_release` name, latest first, then
/// the newest. A name in both is at the tags its `images` entries name.
fn offered(list: &Value, found: &HashMap<String, Vec<String>>) -> Vec<(String, String, String)> {
    let has = |i: &Value| disk_tag(i).is_some_and(|(r, t)| found.get(&r).is_some_and(|f| f.contains(&t)));
    let mut out: Vec<(String, String, String)> = vec![];
    let images = || list["images"].as_array().into_iter().flatten();
    for i in images() {
        let (Some(image), Some(n), Some(t)) = (i["image"].as_str(), i["name"].as_str(), i["tag"].as_str()) else {
            continue;
        };
        if has(i) && !out.iter().any(|o| o.0 == image) {
            out.push((image.to_string(), n.to_string(), t.to_string()));
        }
    }
    for p in list["per_release"].as_array().into_iter().flatten() {
        let Some(n) = p["name"].as_str() else { continue };
        if images().any(|i| i["name"] == n) || out.iter().any(|o| o.1 == n) {
            continue;
        }
        let mut releases: Vec<(String, String, String)> = p["releases"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| has(r))
            .filter_map(|r| Some((r["image"].as_str()?.to_string(), n.to_string(), r["tag"].as_str()?.to_string())))
            .collect();
        releases.sort_by_key(|r| order(&r.2));
        out.extend(releases);
    }
    out
}

fn look_up() -> Value {
    let list = match catalog() {
        Ok(l) => l,
        Err(e) => return json!({ "error": e }),
    };
    let mut repos: Vec<String> = vec![];
    for (r, _) in tagged(&list).filter_map(disk_tag) {
        if !repos.contains(&r) {
            repos.push(r);
        }
    }
    let found: HashMap<String, Vec<String>> = std::thread::scope(|s| {
        let jobs: Vec<_> = repos
            .chunks(repos.len().div_ceil(LOOKUP_THREADS).max(1))
            .map(|c| {
                std::thread::Builder::new().stack_size(STACK).spawn_scoped(s, || {
                    c.iter().map(|r| (r.clone(), registry::tags(r).unwrap_or_default())).collect::<Vec<_>>()
                })
            })
            .collect();
        jobs.into_iter().flat_map(|j| j.ok().and_then(|j| j.join().ok()).unwrap_or_default()).collect()
    });
    let found: Vec<Value> = offered(&list, &found)
        .into_iter()
        .map(|(image, name, tag)| json!({ "ref": image, "name": name, "tag": tag }))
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

    const O: &str = "ghcr.io/o/ps5-";

    fn disk(name: &str, tag: &str) -> String {
        format!("{O}{name}-disk:{tag}@sha256:{}", "a".repeat(64))
    }

    #[test]
    fn the_catalogs_version_and_method() {
        let list = json!({ "method": "bootc", "images": [] });
        assert_eq!(ours(&json!({ "version": 2, "platforms": { "ps5": list } })), Ok(list.clone()));
        let refused = |all: Value| ours(&all).unwrap_err();
        let old = json!({ "ps5": { "prefix": O, "images": [] } });
        assert_eq!(refused(old), "catalog version null, this payload reads version 2");
        assert_eq!(
            refused(json!({ "version": 3, "platforms": { "ps5": list } })),
            "catalog version 3, this payload reads version 2"
        );
        assert_eq!(
            refused(json!({ "version": "2", "platforms": { "ps5": list } })),
            r#"catalog version "2", this payload reads version 2"#
        );
        assert_eq!(refused(json!({ "version": 2, "platforms": { "asahi": list } })), "no ps5 images");
        assert_eq!(
            refused(json!({ "version": 2, "platforms": { "ps5": { "method": "rootfs" } } })),
            "the ps5 list's method is rootfs, this payload installs bootc lists"
        );
        assert_eq!(
            refused(json!({ "version": 2, "platforms": { "ps5": {} } })),
            "the ps5 list's method is none, this payload installs bootc lists"
        );
    }

    #[test]
    fn pinned_disks() {
        let list = json!({
            "images": [
                { "name": "bazzite", "image": format!("{O}bazzite:latest"), "tag": "latest", "disk": disk("bazzite", "latest") },
                { "name": "aurora", "image": format!("{O}aurora:latest"), "tag": "latest" },
                { "name": "bad", "image": format!("{O}bad:latest"), "tag": "latest", "disk": format!("{O}bad-disk:latest@sha256:abc") },
                { "name": "tagged", "image": format!("{O}tagged:latest"), "tag": "latest", "disk": format!("{O}tagged-disk:latest") },
            ],
            "per_release": [{ "name": "fedora-kinoite", "image": format!("{O}fedora-kinoite:latest"), "releases": [
                { "tag": "44", "image": format!("{O}fedora-kinoite:44"), "disk": disk("fedora-kinoite", "44") },
            ]}],
        });
        let pinned = |image: &str| pin(&list, image);
        assert_eq!(pinned(&format!("{O}bazzite:latest")), Some(disk("bazzite", "latest")));
        assert_eq!(pinned(&format!("{O}bazzite")), Some(disk("bazzite", "latest")));
        assert_eq!(pinned(&format!("{O}fedora-kinoite:44")), Some(disk("fedora-kinoite", "44")));
        for image in [
            format!("{O}fedora-kinoite:43"),
            format!("{O}aurora:latest"),
            "ghcr.io/other/ps5-bazzite:latest".into(),
            format!("{O}bazzite-disk:latest"),
            format!("{O}bazzite@sha256:{}", "a".repeat(64)),
            format!("{O}bad:latest"),
            format!("{O}tagged:latest"),
            "not a reference".into(),
        ] {
            assert_eq!(pinned(&image), None, "{image}");
        }
        assert_eq!(pin(&json!({}), &format!("{O}bazzite:latest")), None);
    }

    #[test]
    fn a_name_alone_is_at_the_lists_tag() {
        let list = json!({
            "images": [
                { "name": "bazzite", "image": format!("{O}bazzite:latest") },
                { "name": "almalinux", "image": format!("{O}almalinux:10") },
            ],
            "per_release": [{ "name": "fedora-kinoite", "image": format!("{O}fedora-kinoite:latest") }],
        });
        assert_eq!(named(&list, "bazzite"), format!("{O}bazzite:latest"));
        assert_eq!(named(&list, "ps5-almalinux"), format!("{O}almalinux:10"));
        assert_eq!(named(&list, "almalinux:10-kitten"), format!("{O}almalinux:10-kitten"));
        assert_eq!(named(&list, "ps5-almalinux:10-kitten"), format!("{O}almalinux:10-kitten"));
        let d = format!("sha256:{}", "a".repeat(64));
        assert_eq!(named(&list, &format!("almalinux@{d}")), format!("{O}almalinux@{d}"));
        assert_eq!(named(&list, "fedora-kinoite"), format!("{O}fedora-kinoite:latest"));
        assert_eq!(named(&list, "other"), "other");
        assert_eq!(named(&json!({}), "bazzite"), "bazzite");
    }

    #[test]
    fn the_tags_the_list_names() {
        let image =
            |n: &str, t: &str| json!({ "name": n, "image": format!("{O}{n}:{t}"), "tag": t, "disk": disk(n, t) });
        let release = |n: &str, t: &str| json!({ "image": format!("{O}{n}:{t}"), "tag": t, "disk": disk(n, t) });
        let list = json!({
            "images": [
                image("bazzite", "stable"),
                image("bluefin", "stable"),
                image("old", "latest"),
                { "name": "nodisk", "image": format!("{O}nodisk:latest"), "tag": "latest" },
                image("bluefin", "lts"),
                image("gone", "10"),
                image("bazzite", "stable"),
            ],
            "per_release": [
                { "name": "fedora-kinoite", "releases": (["43", "latest", "44", "42"].map(|t| release("fedora-kinoite", t))) },
                { "name": "bluefin", "releases": [release("bluefin", "latest")] },
                { "name": "fedora-base" },
            ],
        });
        let found = |l: &[(&str, &[&str])]| {
            l.iter().map(|(n, t)| (format!("{O}{n}-disk"), t.iter().map(|t| t.to_string()).collect())).collect()
        };
        let found = found(&[
            ("bazzite", &["latest", "stable"]),
            ("bluefin", &["latest", "lts", "stable", "gts"]),
            ("old", &["latest"]),
            ("nodisk", &["latest"]),
            ("gone", &["latest"]),
            ("fedora-kinoite", &["43", "latest", "44", "41"]),
            ("fedora-base", &["latest"]),
        ]);
        let offered: Vec<String> = offered(&list, &found)
            .into_iter()
            .map(|(i, n, t)| {
                assert_eq!(i, format!("{O}{n}:{t}"));
                format!("{n}:{t}")
            })
            .collect();
        let want = ["bazzite:stable", "bluefin:stable", "old:latest", "bluefin:lts"];
        let want = want.into_iter().chain(["fedora-kinoite:latest", "fedora-kinoite:44", "fedora-kinoite:43"]);
        assert_eq!(offered, want.collect::<Vec<_>>());
    }
}
