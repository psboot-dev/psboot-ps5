//! The image list (PSBOOT_CATALOG, an image repository's catalog, its ps5 entry): the images to pick from, the
//! prefix of their names on the registry and the runtime its installer method runs in; the tags from the registry.
use crate::config::{IMAGE_CACHE, IMAGE_RETRY, LOOKUP_THREADS, STACK};
use crate::registry;
use serde_json::{Value, json};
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

/// What the list's image names go after, e.g. ghcr.io/owner/ps5-.
pub fn prefix() -> Option<String> {
    catalog().ok()?["prefix"].as_str().map(str::to_string)
}

/// For the page, without waiting for the network: the prefix and the list's first image at latest, as last read.
pub fn known() -> (Option<String>, Option<String>) {
    let c = CATALOG.lock().unwrap();
    let Some((_, v)) = &*c else { return (None, None) };
    let prefix = v["prefix"].as_str().map(str::to_string);
    let first = ["images", "per_release"].iter().find_map(|k| v[k][0]["name"].as_str());
    let default = prefix.as_ref().zip(first).map(|(p, n)| format!("{p}{n}:latest"));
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
/// ps5-bazzite too where its prefix ends in ps5-.
pub fn normalize(r: &str) -> String {
    let r = r.trim().trim_start_matches("docker://");
    let host = r.split_once('/').is_some_and(|(h, _)| h.contains(['.', ':']) || h == "localhost");
    if r.is_empty() || host {
        r.to_string()
    } else if r.contains('/') {
        format!("ghcr.io/{r}")
    } else if let Some(p) = prefix() {
        let name = if p.ends_with("ps5-") { r.strip_prefix("ps5-").unwrap_or(r) } else { r };
        format!("{p}{name}")
    } else {
        r.to_string()
    }
}

fn names() -> Result<Vec<String>, String> {
    let v = catalog()?;
    Ok(["images", "per_release"]
        .iter()
        .flat_map(|k| v[k].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["name"].as_str().map(str::to_string))
        .collect())
}

fn order(t: &str) -> (bool, i64) {
    (t != "latest", -t.parse::<i64>().unwrap_or(0))
}

fn lookup(prefix: &str, name: &str) -> Vec<Value> {
    let image = format!("{prefix}{name}");
    let mut tags = registry::disk(&image).and_then(|d| registry::tags(&d)).unwrap_or_default();
    tags.sort_by_key(|t| order(t));
    tags.into_iter().map(|tag| json!({ "ref": format!("{image}:{tag}"), "name": name, "tag": tag })).collect()
}

fn look_up() -> Value {
    let (names, prefix) = match names().and_then(|n| Ok((n, prefix().ok_or("the image list has no prefix")?))) {
        Ok(n) => n,
        Err(e) => return json!({ "error": e }),
    };
    let found: Vec<Value> = std::thread::scope(|s| {
        let jobs: Vec<_> = names
            .chunks(names.len().div_ceil(LOOKUP_THREADS).max(1))
            .map(|c| {
                std::thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(s, || c.iter().flat_map(|n| lookup(&prefix, n)).collect::<Vec<_>>())
            })
            .collect();
        jobs.into_iter().flat_map(|j| j.ok().and_then(|j| j.join().ok()).unwrap_or_default()).collect()
    });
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
}
