//! The image list (PSBOOT_CATALOG, an image repository's catalog, version 3, its ps5 list, read by
//! psboot_images::catalog): the images to pick from, each by its full reference, as the list names them with the
//! tags its registry has; and the runtime its installer method runs in.
use crate::config::{IMAGE_CACHE, IMAGE_RETRY, STACK};
use crate::log;
use crate::registry::{self, Reference};
use psboot_images::catalog::List;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The catalog's list of the PS5's images.
pub const PLATFORM: &str = "ps5";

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

/// The catalog as read, and its ps5 list.
pub struct Read {
    pub bytes: Vec<u8>,
    pub list: List,
}

/// The catalog as last read, and until when it is not read again.
static CATALOG: Mutex<Option<(Instant, Arc<Read>)>> = Mutex::new(None);

/// How the payload installs a list's images: bootc's, through the list's runtime.
const METHOD: &str = "bootc";

/// The image list, read again after IMAGE_CACHE; as last read when that fails, and tried again after IMAGE_RETRY.
pub fn catalog() -> Result<Arc<Read>, String> {
    let last = CATALOG.lock().unwrap().clone();
    if let Some((until, v)) = &last
        && Instant::now() < *until
    {
        return Ok(v.clone());
    }
    let read = read_catalog().and_then(|(url, bytes)| {
        let list = ours(&bytes).map_err(|e| format!("{url}: {e}"))?;
        Ok(Read { bytes, list })
    });
    let (v, keep) = read_or_last(read, last.map(|(_, v)| v))?;
    *CATALOG.lock().unwrap() = Some((Instant::now() + keep, v.clone()));
    Ok(v)
}

/// What was read now, else the `last` one, and how long it is kept.
fn read_or_last(read: Result<Read, String>, last: Option<Arc<Read>>) -> Result<(Arc<Read>, Duration), String> {
    match (read, last) {
        (Ok(v), _) => Ok((Arc::new(v), IMAGE_CACHE)),
        (Err(e), Some(v)) => {
            log(&format!("the image list as last read: {e}"));
            Ok((v, IMAGE_RETRY))
        }
        (Err(e), None) => Err(e),
    }
}

/// The catalog's ps5 list, if the payload reads the catalog's version and installs the list's method.
fn ours(bytes: &[u8]) -> Result<List, String> {
    let list = psboot_images::catalog::list(bytes, PLATFORM)?;
    match list.method.as_deref() {
        Some(METHOD) => Ok(list),
        m => Err(format!("the ps5 list's method is {}, this payload installs {METHOD} lists", m.unwrap_or("none"))),
    }
}

/// The list's entries, `images` before `per_release`: (name, image).
fn entries(list: &List) -> impl Iterator<Item = (&str, &str)> {
    let images = list.images.iter().map(|i| (i.name.as_str(), i.image.as_str()));
    images.chain(list.per_release.iter().map(|p| (p.name.as_str(), p.image.as_str())))
}

/// A reference's registry and repository, without its tag and digest.
fn repository(r: &Reference) -> String {
    format!("{}/{}", r.registry, r.repository)
}

/// For the page, without waiting for the network: the list's first image, as last read.
pub fn known() -> Option<String> {
    let c = CATALOG.lock().unwrap();
    let (_, v) = c.as_ref()?;
    entries(&v.list).map(|(_, i)| i).find(|i| !i.is_empty()).map(str::to_string)
}

/// The runtime the list's installer method runs in.
pub fn runtime() -> Result<String, String> {
    catalog()?.list.runtime.clone().ok_or_else(|| "the image list names no runtime".into())
}

/// Whether the payload has an image list to read: PSBOOT_CATALOG when it runs (tests) or at build time.
pub fn has_catalog() -> bool {
    let at_build = option_env!("PSBOOT_CATALOG").map(String::from);
    registry::test_hook("PSBOOT_CATALOG").or(at_build).is_some_and(|u| !u.is_empty())
}

/// The boot files the list pins: its `boot_files`, `<repository>@sha256:<hex>`; None when it names none.
pub fn boot_files() -> Result<Option<String>, String> {
    pinned_boot_files(&catalog()?.bytes)
}

fn pinned_boot_files(bytes: &[u8]) -> Result<Option<String>, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let b = &v["platforms"][PLATFORM]["boot_files"];
    if b.is_null() {
        return Ok(None);
    }
    let r = b.as_str().unwrap_or_default();
    let digest = r.split_once('@').map(|(_, d)| d).unwrap_or_default();
    match psboot_images::oci::sha256(digest) {
        Ok(_) if Reference::parse(r).is_ok() => Ok(Some(r.to_string())),
        _ => Err(format!("the ps5 list's boot files {b} are not named by a sha256 digest")),
    }
}

/// bazzite, owner/ps5-bazzite or ghcr.io/owner/ps5-bazzite, with or without a tag. A name alone is the list's
/// (its entry's name or its image's, ps5-bazzite), at the tag the list gives it: the list as last read, however old,
/// so that a request waits for the network only before the first read.
pub fn normalize(r: &str) -> String {
    let r = r.trim().trim_start_matches("docker://");
    let host = r.split_once('/').is_some_and(|(h, _)| h.contains(['.', ':']) || h == "localhost");
    let kept = || CATALOG.lock().unwrap().as_ref().map(|(_, v)| v.clone());
    if r.is_empty() || host {
        r.to_string()
    } else if r.contains('/') {
        format!("ghcr.io/{r}")
    } else if let Some(c) = kept().or_else(|| catalog().ok()) {
        named(&c.list, r)
    } else {
        r.to_string()
    }
}

fn named(list: &List, r: &str) -> String {
    let (name, rest) = r.split_at(r.find([':', '@']).unwrap_or(r.len()));
    let image = |i: &str| Reference::parse(i).ok();
    let called =
        |(n, i): &(&str, &str)| *n == name || image(i).is_some_and(|i| i.repository.rsplit('/').next() == Some(name));
    match entries(list).find(called) {
        Some((_, i)) if rest.is_empty() => i.to_string(),
        Some((_, i)) => image(i).map_or(r.to_string(), |i| format!("{}{rest}", repository(&i))),
        None => r.to_string(),
    }
}

fn look_up() -> Value {
    let c = match catalog() {
        Ok(c) => c,
        Err(e) => return json!({ "error": e }),
    };
    let found: Vec<Value> =
        c.list.offered().into_iter().map(|o| json!({ "ref": o.image, "name": o.name, "tag": o.tag })).collect();
    match found.is_empty() {
        true => json!({ "error": "the image list offers no images" }),
        false => json!({ "images": found }),
    }
}

#[derive(Default)]
struct Cache {
    looking: bool,
    found: Option<(Instant, Value)>,
}

/// The list as last looked up, `pending` while the first lookup runs. The lookup has a thread of its own: reading
/// the image list can take minutes, and the page's other requests go on.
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

    fn list(ps5: Value) -> List {
        ours(json!({ "version": 3, "platforms": { "ps5": ps5 } }).to_string().as_bytes()).unwrap()
    }

    #[test]
    fn the_catalogs_version_and_method() {
        assert_eq!(list(json!({ "method": "bootc", "images": [] })).method.as_deref(), Some("bootc"));
        let refused = |all: Value| ours(all.to_string().as_bytes()).unwrap_err();
        let bootc = json!({ "method": "bootc", "images": [] });
        let old = json!({ "ps5": { "prefix": O, "images": [] } });
        assert_eq!(refused(old), "catalog version none, this reads version 3");
        assert_eq!(
            refused(json!({ "version": 2, "platforms": { "ps5": bootc } })),
            "catalog version 2, this reads version 3"
        );
        assert_eq!(
            refused(json!({ "version": "3", "platforms": { "ps5": bootc } })),
            r#"catalog version "3", this reads version 3"#
        );
        assert_eq!(refused(json!({ "version": 3, "platforms": { "asahi": bootc } })), "no ps5 images");
        assert_eq!(
            refused(json!({ "version": 3, "platforms": { "ps5": { "method": "rootfs" } } })),
            "the ps5 list's method is rootfs, this payload installs bootc lists"
        );
        assert_eq!(
            refused(json!({ "version": 3, "platforms": { "ps5": {} } })),
            "the ps5 list's method is none, this payload installs bootc lists"
        );
        let bad = json!({ "method": "bootc", "images": [{ "name": "a", "image": "r:t", "tag": "t", "digest": "x" }] });
        assert_eq!(refused(json!({ "version": 3, "platforms": { "ps5": bad } })), "ps5: r:t: x: not a sha256 digest");
    }

    #[test]
    fn a_list_that_cannot_be_read_again_stays() {
        let read = |b: &[u8]| Read { bytes: b.to_vec(), list: List::default() };
        let failed = || Err("no answer".to_string());
        assert_eq!(read_or_last(failed(), None).err().as_deref(), Some("no answer"));
        let (first, keep) = read_or_last(Ok(read(b"1")), None).unwrap();
        assert_eq!((&first.bytes[..], keep), (&b"1"[..], IMAGE_CACHE));
        let (still, keep) = read_or_last(failed(), Some(first)).unwrap();
        assert_eq!((&still.bytes[..], keep), (&b"1"[..], IMAGE_RETRY));
        let (new, _) = read_or_last(Ok(read(b"2")), Some(still)).unwrap();
        assert_eq!(new.bytes, b"2");
    }

    #[test]
    fn the_boot_files_the_list_pins() {
        let pinned = |b: Value| pinned_boot_files(json!({ "platforms": { "ps5": b } }).to_string().as_bytes());
        let d = format!("sha256:{}", "a".repeat(64));
        assert_eq!(pinned(json!({})), Ok(None));
        assert_eq!(pinned(json!({ "boot_files": null })), Ok(None));
        let r = format!("ghcr.io/o/psboot-ps5@{d}");
        assert_eq!(pinned(json!({ "boot_files": r })), Ok(Some(r)));
        for bad in [json!("ghcr.io/o/psboot-ps5:latest"), json!("ghcr.io/o/psboot-ps5@sha256:aa"), json!(d), json!(1)] {
            let e = pinned(json!({ "boot_files": bad })).unwrap_err();
            assert!(e.ends_with("are not named by a sha256 digest"), "{e}");
        }
    }

    #[test]
    fn a_name_alone_is_at_the_lists_tag() {
        let list = list(json!({
            "method": "bootc",
            "images": [
                { "name": "bazzite", "image": format!("{O}bazzite:latest"), "tag": "latest" },
                { "name": "almalinux", "image": format!("{O}almalinux:10"), "tag": "10" },
            ],
            "per_release": [{ "name": "fedora-kinoite", "image": format!("{O}fedora-kinoite:latest") }],
        }));
        assert_eq!(named(&list, "bazzite"), format!("{O}bazzite:latest"));
        assert_eq!(named(&list, "ps5-almalinux"), format!("{O}almalinux:10"));
        assert_eq!(named(&list, "almalinux:10-kitten"), format!("{O}almalinux:10-kitten"));
        assert_eq!(named(&list, "ps5-almalinux:10-kitten"), format!("{O}almalinux:10-kitten"));
        let d = format!("sha256:{}", "a".repeat(64));
        assert_eq!(named(&list, &format!("almalinux@{d}")), format!("{O}almalinux@{d}"));
        assert_eq!(named(&list, "fedora-kinoite"), format!("{O}fedora-kinoite:latest"));
        assert_eq!(named(&list, "other"), "other");
        assert_eq!(named(&List::default(), "bazzite"), "bazzite");
    }

    #[test]
    fn the_images_the_list_names() {
        let image = |n: &str, t: &str| json!({ "name": n, "base": "fedora", "image": format!("{O}{n}:{t}"), "tag": t });
        let release = |n: &str, t: &str| json!({ "image": format!("{O}{n}:{t}"), "tag": t });
        let list = list(json!({
            "method": "bootc",
            "images": [
                image("bazzite", "stable"),
                image("bluefin", "stable"),
                image("bluefin", "lts"),
                { "name": "untagged", "image": format!("{O}untagged:latest") },
                image("bazzite", "stable"),
            ],
            "per_release": [
                { "name": "fedora-kinoite", "base": "fedora", "image": format!("{O}fedora-kinoite:latest"),
                  "releases": (["43", "latest", "44"].map(|t| release("fedora-kinoite", t))) },
                { "name": "bluefin", "releases": [release("bluefin", "latest")] },
                { "name": "fedora-base", "image": format!("{O}fedora-base:latest") },
            ],
        }));
        let offered: Vec<String> = list
            .offered()
            .into_iter()
            .map(|o| {
                assert_eq!(o.image, format!("{O}{}:{}", o.name, o.tag));
                format!("{}:{}", o.name, o.tag)
            })
            .collect();
        let want = ["bazzite:stable", "bluefin:stable", "bluefin:lts"];
        let want = want.into_iter().chain(["fedora-kinoite:latest", "fedora-kinoite:44", "fedora-kinoite:43"]);
        assert_eq!(offered, want.collect::<Vec<_>>());
    }
}
