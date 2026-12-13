//! An OCI distribution client: anonymous bearer tokens, manifests and image indexes, tags, blobs.
//! Disk images are artifacts (ps5-<name>-disk, one zstd layer), boot files one layer per file.
use crate::blob::BlobReader;
use crate::reference::{Reference, is_sha256};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use ureq::http::Response;

pub(crate) fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        let mut c = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(30)));
        if let Some(pem) = crate::test_hook("PS5_REGISTRY_CA").and_then(|p| std::fs::read(p).ok()) {
            let certs = ureq::tls::parse_pem(&pem)
                .filter_map(|i| match i {
                    Ok(ureq::tls::PemItem::Certificate(c)) => Some(c),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::new_with_certs(&certs)).build();
            c = c.tls_config(tls);
        }
        c.build().into()
    })
}

pub fn get_bytes(url: &str) -> Result<Vec<u8>, String> {
    read_url(url, false)
}

/// As [`get_bytes`], refusing a URL or a redirect that is not https.
pub fn get_https(url: &str) -> Result<Vec<u8>, String> {
    if !url.starts_with("https://") {
        return Err(format!("{url}: not https"));
    }
    read_url(url, true)
}

fn read_url(url: &str, https_only: bool) -> Result<Vec<u8>, String> {
    agent()
        .get(url)
        .config()
        .https_only(https_only)
        .build()
        .call()
        .and_then(|mut r| r.body_mut().with_config().limit(64 << 20).read_to_vec())
        .map_err(|e| format!("{url}: {e}"))
}

const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const INDEX: &str = "application/vnd.oci.image.index.v1+json";
const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";

/// One repository's API: https://<registry>, or PS5_REGISTRY for every registry (the tests').
#[derive(Clone, Debug)]
pub(crate) struct Repo {
    endpoint: String,
    name: String,
}

impl Repo {
    fn of(r: &Reference) -> Repo {
        let endpoint = crate::test_hook("PS5_REGISTRY").unwrap_or_else(|| match r.registry.as_str() {
            "docker.io" => "https://registry-1.docker.io".into(),
            h => format!("https://{h}"),
        });
        Repo { endpoint: endpoint.trim_end_matches('/').to_string(), name: r.repository.clone() }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/v2/{}/{path}", self.endpoint, self.name)
    }
}

/// The challenges in WWW-Authenticate values, as `Bearer realm="…",service="…",scope="…"`:
/// scheme, then parameters with lowercase names.
pub(crate) fn challenges(h: &str) -> Vec<(String, Vec<(String, String)>)> {
    fn quoted(s: &str) -> (String, &str) {
        let mut v = String::new();
        let mut it = s.char_indices();
        while let Some((i, c)) = it.next() {
            match c {
                '"' => return (v, &s[i + 1..]),
                '\\' => v.extend(it.next().map(|n| n.1)),
                c => v.push(c),
            }
        }
        (v, "")
    }
    let stop = |c: char| c == ',' || c.is_whitespace();
    let mut out: Vec<(String, Vec<(String, String)>)> = vec![];
    let mut s = h;
    loop {
        s = s.trim_start_matches(stop);
        if s.is_empty() {
            return out;
        }
        let (word, rest) = s.split_at(s.find(|c| stop(c) || c == '=').unwrap_or(s.len()));
        if word.is_empty() {
            s = &s[1..];
            continue;
        }
        match (rest.trim_start().strip_prefix('='), out.last_mut()) {
            (Some(v), Some(c)) if !v.starts_with('=') => {
                let v = v.trim_start();
                let (value, rest) = match v.strip_prefix('"') {
                    Some(q) => quoted(q),
                    None => {
                        let (a, b) = v.split_at(v.find(stop).unwrap_or(v.len()));
                        (a.to_string(), b)
                    }
                };
                c.1.push((word.to_ascii_lowercase(), value));
                s = rest;
            }
            // token68, as in `Negotiate abc==`
            (Some(_), Some(_)) => s = rest.trim_start_matches(|c: char| c == '=' || c.is_whitespace()),
            _ => {
                out.push((word.to_string(), vec![]));
                s = rest;
            }
        }
    }
}

/// An anonymous token from the challenge's realm.
fn token(params: &[(String, String)], name: &str) -> Result<String, String> {
    let p = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let realm = p("realm").filter(|r| r.starts_with("https://") || r.starts_with("http://")).ok_or("no realm")?;
    let scope = p("scope").map_or_else(|| format!("repository:{name}:pull"), str::to_string);
    let mut req = agent().get(realm).query("scope", &scope);
    if let Some(s) = p("service") {
        req = req.query("service", s);
    }
    let body = req
        .call()
        .and_then(|mut r| r.body_mut().with_config().limit(1 << 20).read_to_string())
        .map_err(|e| format!("{realm}: {e}"))?;
    let v: Value = serde_json::from_str(&body).map_err(|e| format!("{realm}: {e}"))?;
    let t = v["token"].as_str().or(v["access_token"].as_str()).filter(|t| !t.is_empty());
    t.map(|t| format!("Bearer {t}")).ok_or_else(|| format!("{realm}: no token"))
}

/// Bearer tokens by endpoint and repository.
static TOKENS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// GETs url in repo, with a token from the registry's challenge after a 401.
pub(crate) fn get(repo: &Repo, url: &str, headers: &[(&str, &str)]) -> Result<Response<ureq::Body>, String> {
    let key = format!("{}/{}", repo.endpoint, repo.name);
    let cached = || TOKENS.lock().unwrap().get_or_insert_default().get(&key).cloned();
    let mut fresh = false;
    loop {
        let mut req = agent().get(url);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if let Some(a) = cached() {
            req = req.header("Authorization", a);
        }
        let r = req.config().http_status_as_error(false).build().call().map_err(|e| format!("{url}: {e}"))?;
        match r.status().as_u16() {
            200..=299 => return Ok(r),
            401 if !fresh => {
                let values = r.headers().get_all("www-authenticate");
                let mut all = values.iter().filter_map(|v| v.to_str().ok()).flat_map(challenges);
                let (_, params) = all
                    .find(|c| c.0.eq_ignore_ascii_case("bearer"))
                    .ok_or_else(|| format!("{url}: HTTP 401 without a Bearer challenge"))?;
                let t = token(&params, &repo.name).map_err(|e| format!("{url}: token: {e}"))?;
                TOKENS.lock().unwrap().get_or_insert_default().insert(key.clone(), t);
                fresh = true;
            }
            401 => return Err(format!("{url}: HTTP 401 with a new token")),
            s => return Err(format!("{url}: HTTP {s}")),
        }
    }
}

pub(crate) fn sha256(b: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(b))
}

/// A manifest or an index, and whether it is an index.
fn fetch_manifest(repo: &Repo, reference: &str) -> Result<(bool, Value), String> {
    let url = repo.url(&format!("manifests/{reference}"));
    let accept = [MANIFEST, INDEX, DOCKER_MANIFEST, DOCKER_LIST].join(", ");
    let mut r = get(repo, &url, &[("Accept", &accept)])?;
    let header = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
    let header = header.split(';').next().unwrap_or("").trim().to_string();
    let body = r.body_mut().with_config().limit(4 << 20).read_to_vec().map_err(|e| format!("{url}: {e}"))?;
    if is_sha256(reference) && sha256(&body) != reference {
        return Err(format!("{url}: the manifest's digest is {}", sha256(&body)));
    }
    let v: Value = serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))?;
    let kind = v["mediaType"].as_str().unwrap_or(&header);
    let index = kind == INDEX || kind == DOCKER_LIST || (v["manifests"].is_array() && v["layers"].is_null());
    Ok((index, v))
}

/// The digest of an index's linux/amd64 manifest; in an index without platforms (artifacts), the first.
pub(crate) fn select(index: &Value) -> Result<String, String> {
    let entries: Vec<&Value> = (index["manifests"].as_array().into_iter().flatten())
        .filter(|m| m["annotations"]["vnd.docker.reference.type"].is_null() && m["platform"]["os"] != "unknown")
        .collect();
    let pick = if entries.iter().all(|m| m["platform"].is_null()) {
        entries.first()
    } else {
        entries.iter().find(|m| m["platform"]["os"] == "linux" && m["platform"]["architecture"] == "amd64")
    };
    let d = pick.ok_or("the index has no linux/amd64 manifest")?["digest"].as_str().unwrap_or("");
    if !is_sha256(d) {
        return Err(format!("index entry digest {d:?} is not sha256"));
    }
    Ok(d.to_string())
}

/// The manifest r names, through an index if it names one.
fn manifest(r: &Reference) -> Result<(Repo, Value), String> {
    let repo = Repo::of(r);
    let (index, v) = fetch_manifest(&repo, r.reference())?;
    if !index {
        return Ok((repo, v));
    }
    let (index, v) = fetch_manifest(&repo, &select(&v).map_err(|e| format!("{r}: {e}"))?)?;
    if index {
        return Err(format!("{r}: an index in an index"));
    }
    Ok((repo, v))
}

pub struct Blob {
    pub(crate) repo: Repo,
    pub title: String,
    pub digest: String,
    pub size: u64,
    pub url: String,
}

fn layers(image: &str) -> Result<Vec<Blob>, String> {
    let r = Reference::parse(image)?;
    let (repo, m) = manifest(&r)?;
    let mut blobs = vec![];
    for l in m["layers"].as_array().into_iter().flatten() {
        let (Some(digest), Some(size)) = (l["digest"].as_str(), l["size"].as_u64()) else {
            return Err(format!("{r}: a layer without a digest or size"));
        };
        if !is_sha256(digest) {
            return Err(format!("{r}: layer digest {digest} is not sha256"));
        }
        blobs.push(Blob {
            title: l["annotations"]["org.opencontainers.image.title"]
                .as_str()
                .map_or_else(|| r.to_string(), str::to_string),
            url: repo.url(&format!("blobs/{digest}")),
            digest: digest.to_string(),
            repo: repo.clone(),
            size,
        });
    }
    if blobs.is_empty() {
        return Err(format!("{r} has no layers"));
    }
    Ok(blobs)
}

/// The URL of the `rel="next"` link in a Link header.
pub(crate) fn next_link(h: &str) -> Option<&str> {
    let mut s = h;
    while let Some(a) = s.find('<') {
        let b = a + s[a..].find('>')?;
        let rest = &s[b + 1..];
        let end = rest.find('<').unwrap_or(rest.len());
        let next =
            rest[..end].split(';').filter_map(|p| p.trim().trim_end_matches(',').split_once('=')).any(|(k, v)| {
                k.trim().eq_ignore_ascii_case("rel")
                    && v.trim().trim_matches('"').split_whitespace().any(|r| r.eq_ignore_ascii_case("next"))
            });
        if next {
            return Some(&s[a + 1..b]);
        }
        s = &rest[end..];
    }
    None
}

/// The tags of image's repository, every page of them.
pub fn tags(image: &str) -> Result<Vec<String>, String> {
    let r = Reference::parse(image)?;
    let repo = Repo::of(&r);
    let mut url = repo.url("tags/list");
    let mut tags = vec![];
    for _ in 0..100 {
        let mut resp = get(&repo, &url, &[])?;
        let links = resp.headers().get_all("link");
        let next = links.iter().filter_map(|v| v.to_str().ok()).find_map(next_link).map(str::to_string);
        let body = resp.body_mut().with_config().limit(16 << 20).read_to_vec().map_err(|e| format!("{url}: {e}"))?;
        let v: Value = serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))?;
        tags.extend(v["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)));
        url = match next {
            None => return Ok(tags),
            Some(n) if n.starts_with('/') => format!("{}{n}", repo.endpoint),
            Some(n) if n.starts_with(&format!("{}/", repo.endpoint)) => n,
            Some(n) => return Err(format!("{url}: next page {n} is on another host")),
        };
    }
    Err(format!("{r}: more than 100 pages of tags"))
}

/// The disk image artifact of image, as ps5-<name>-disk for ps5-<name>, with the same tag.
pub fn disk(image: &str) -> Result<String, String> {
    let r = Reference::parse(image)?;
    if r.repository.ends_with("-disk") {
        return Ok(r.to_string());
    }
    if r.digest.is_some() {
        return Err(format!("{image}: the digest is the image's, not its disk image's"));
    }
    Ok(Reference { repository: format!("{}-disk", r.repository), ..r }.to_string())
}

/// The first layer of image, as it is named: [`disk`] names a disk image.
pub fn find_layer(image: &str) -> Result<Blob, String> {
    layers(image)?.into_iter().next().ok_or_else(|| format!("{image} has no layers"))
}

/// The files of image with these names, each read whole; the others are not downloaded.
pub fn files(image: &str, names: &[&str]) -> Result<Vec<(String, Vec<u8>)>, String> {
    layers(image)?
        .into_iter()
        .filter(|b| names.contains(&b.title.as_str()))
        .map(|b| {
            let mut r = BlobReader::new(&b);
            if b.size > 256 << 20 {
                return Err(format!("{}: {} MiB is too big for a boot file", b.title, b.size >> 20));
            }
            let mut data = Vec::with_capacity(b.size as usize);
            r.read_to_end(&mut data).map_err(|e| format!("{}: {e}", b.title))?;
            r.verify().map_err(|e| format!("{}: {e}", b.title))?;
            Ok((b.title.clone(), data))
        })
        .collect()
}

/// What image names now: its layers' digests, which change with any file in it.
pub fn digests(image: &str) -> Result<String, String> {
    Ok(layers(image)?.iter().map(|b| b.digest.as_str()).collect::<Vec<_>>().join(" "))
}

/// The bytes a pull of image downloads: its layers, compressed.
pub fn size(image: &str) -> Result<u64, String> {
    Ok(layers(image)?.iter().map(|b| b.size).sum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn www_authenticate() {
        let c =
            challenges(r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:o/x:pull,push""#);
        let p = |k: &str, v: &str| (k.to_string(), v.to_string());
        assert_eq!(
            c,
            vec![(
                "Bearer".into(),
                vec![
                    p("realm", "https://ghcr.io/token"),
                    p("service", "ghcr.io"),
                    p("scope", "repository:o/x:pull,push")
                ]
            )]
        );
        let c = challenges(r#"Basic realm="a \"b\"", Bearer Realm=https://r/t , error=insufficient_scope"#);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].1, vec![p("realm", "a \"b\"")]);
        assert_eq!(c[1], ("Bearer".into(), vec![p("realm", "https://r/t"), p("error", "insufficient_scope")]));
        let c = challenges("Negotiate abc==, Bearer realm=\"x\"");
        assert_eq!(c.last().unwrap(), &("Bearer".into(), vec![p("realm", "x")]));
        assert!(challenges("").is_empty() && challenges(" , =").is_empty());
    }

    #[test]
    fn https_only() {
        for url in ["http://127.0.0.1:1/catalog.json", "HTTP://x/c", "ftp://x/c", "catalog.json"] {
            assert!(get_https(url).unwrap_err().contains("not https"), "{url}");
        }
        // ureq checks each redirect's URL the same way, before it connects.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/catalog.json", server.local_addr().unwrap());
        assert!(read_url(&url, true).unwrap_err().contains("https only"));
        server.set_nonblocking(true).unwrap();
        assert!(server.accept().is_err(), "connected over http");
    }

    #[test]
    fn link_next() {
        let h = r#"</v2/o/x/tags/list?last=b&n=2>; rel="next""#;
        assert_eq!(next_link(h), Some("/v2/o/x/tags/list?last=b&n=2"));
        let h = r#"<https://r/v2/x/tags/list?n=1&last=a>; rel="prev", <https://r/v2/x/tags/list?n=1&last=c>;rel=next"#;
        assert_eq!(next_link(h), Some("https://r/v2/x/tags/list?n=1&last=c"));
        assert_eq!(next_link(r#"</a>; rel="prev""#), None);
        assert_eq!(next_link("</a"), None);
    }

    #[test]
    fn index() {
        let d = |c: char| format!("sha256:{}", c.to_string().repeat(64));
        let platform = |os: &str, arch: &str| json!({"os": os, "architecture": arch});
        let i = json!({"manifests": [
            {"digest": d('a'), "platform": platform("linux", "arm64")},
            {"digest": d('b'), "platform": platform("unknown", "unknown")},
            {"digest": d('c'), "platform": platform("linux", "amd64")},
        ]});
        assert_eq!(select(&i).unwrap(), d('c'));
        let i = json!({"manifests": [
            {"digest": d('a'), "annotations": {"vnd.docker.reference.type": "attestation-manifest"}},
            {"digest": d('b'), "artifactType": "application/x"},
        ]});
        assert_eq!(select(&i).unwrap(), d('b'));
        assert!(select(&json!({"manifests": [{"digest": d('a'), "platform": platform("linux", "arm64")}]})).is_err());
        assert!(select(&json!({"manifests": []})).is_err());
        assert!(select(&json!({"manifests": [{"digest": "sha256:../x"}]})).is_err());
    }

    #[test]
    fn disk_names() {
        assert_eq!(disk("ghcr.io/o/ps5-bazzite").unwrap(), "ghcr.io/o/ps5-bazzite-disk:latest");
        assert_eq!(disk("ghcr.io/o/ps5-bazzite:43").unwrap(), "ghcr.io/o/ps5-bazzite-disk:43");
        assert_eq!(disk("ghcr.io/o/ps5-bazzite-disk:43").unwrap(), "ghcr.io/o/ps5-bazzite-disk:43");
        let d = format!("sha256:{}", "a".repeat(64));
        assert_eq!(disk(&format!("ghcr.io/o/x-disk@{d}")).unwrap(), format!("ghcr.io/o/x-disk@{d}"));
        let pinned = format!("ghcr.io/o/x-disk:latest@{d}");
        assert_eq!(disk(&pinned).unwrap(), pinned);
        assert_eq!(Reference::parse(&pinned).unwrap().reference(), d);
        assert!(disk(&format!("ghcr.io/o/x@{d}")).is_err());
    }
}
