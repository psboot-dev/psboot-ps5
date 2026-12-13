//! The image store (`psboot/images/`, psboot_images::store) on a mounted file system: what one holds, a layout's
//! blobs checked before use, and an image and the catalog's runtime stored by their digests for an install without
//! the network.
use crate::blob::BlobReader;
use crate::{CANCEL, Reference, log, registry, tick};
use psboot_images::catalog::{Catalog, List, Offer};
use psboot_images::oci::{self, Check, Image, Manifest};
use psboot_images::store::{self as layout, CATALOG, DIR, FileSystem, INDEX_JSON, LAYOUT_VERSION, OCI_LAYOUT, Plan};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The catalog's list the PS5's images are in.
pub const PLATFORM: &str = "ps5";
/// The most a manifest may have.
const MANIFEST_MAX: u64 = 4 << 20;
const CHUNK: usize = 1 << 20;
const REPORT: Duration = Duration::from_secs(30);

/// The PS5's list of a catalog.
pub fn ps5_list(catalog: &[u8]) -> Result<List, String> {
    Catalog::parse(catalog)?.platforms.remove(PLATFORM).ok_or_else(|| format!("no {PLATFORM} images"))
}

/// A store: the top of the file system it is on, its catalog's list and its layouts.
pub struct Store {
    pub top: PathBuf,
    pub list: List,
    /// (directory, its index.json)
    pub layouts: Vec<(String, String)>,
}

impl Store {
    /// The store at the top of a mounted file system; None without psboot/images/catalog.json.
    pub fn open(top: &Path) -> Result<Option<Store>, String> {
        let c = top.join(CATALOG);
        let bytes = match fs::read(&c) {
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(None),
            r => r.map_err(|e| format!("{}: {e}", c.display()))?,
        };
        let list = ps5_list(&bytes).map_err(|e| format!("{}: {e}", c.display()))?;
        Ok(Some(Store { top: top.to_path_buf(), list, layouts: layouts(&top.join(DIR)) }))
    }

    /// The layout that holds the manifest `digest`.
    pub fn holding(&self, digest: &str) -> Option<PathBuf> {
        let named = self.layouts.iter().map(|(d, i)| (d.as_str(), i.as_str()));
        layout::find(named, digest).map(|d| self.top.join(DIR).join(d))
    }

    /// The manifest digest of `image` by this store's catalog: by its reference or an alias, or the digest it
    /// names itself.
    pub fn digest(&self, image: &str) -> Result<String, String> {
        if let Some((_, d)) = image.split_once('@') {
            return oci::sha256(d).map(String::from);
        }
        match self.list.find(image) {
            Some(Offer { digest: Some(d), .. }) => Ok(d),
            Some(_) => Err(format!("its catalog has no digest for {image}")),
            None => Err(format!("its catalog does not name {image}")),
        }
    }
}

/// Each directory of `images` with an oci-layout of version 1 and an index.json, by name: (name, index.json).
pub fn layouts(images: &Path) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = fs::read_dir(images)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let d = e.path();
            layout::layout(&fs::read_to_string(d.join(OCI_LAYOUT)).ok()?).ok()?;
            Some((e.file_name().into_string().ok()?, fs::read_to_string(d.join(INDEX_JSON)).ok()?))
        })
        .collect();
    v.sort();
    v
}

/// The manifest `digest` in the layout `dir`, read and checked against its digest.
fn read_manifest(dir: &Path, digest: &str) -> Result<(Vec<u8>, Plan), String> {
    let path = dir.join(oci::blob_path(digest)?);
    let mut b = vec![];
    File::open(&path)
        .and_then(|f| f.take(MANIFEST_MAX).read_to_end(&mut b))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let plan = Plan::new(&b, digest, None).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((b, plan))
}

fn image_of(manifest: &[u8]) -> Image {
    match Manifest::parse(core::str::from_utf8(manifest).unwrap_or_default()) {
        Some(Manifest::Image(i)) => i,
        // Plan::new took it as an image manifest.
        _ => unreachable!(),
    }
}

/// Feeds what `r` reads to `check` and to `w`, logging how far it is every REPORT.
fn copy_checked(what: &str, r: &mut impl Read, w: &mut impl Write, mut check: Check, size: u64) -> Result<(), String> {
    let mut buf = vec![0; CHUNK];
    let (mut done, mut at) = (0u64, Instant::now());
    loop {
        if CANCEL.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let n = r.read(&mut buf).map_err(|e| format!("{what}: {e}"))?;
        if n == 0 {
            break;
        }
        check.update(&buf[..n])?;
        w.write_all(&buf[..n]).map_err(|e| format!("{what}: {e}"))?;
        done += n as u64;
        if at.elapsed() >= REPORT {
            at = Instant::now();
            tick();
            log(&format!("{what}: {} of {} MiB", done >> 20, size >> 20));
        }
    }
    check.finish()
}

/// A layout `dir` that holds the manifest `digest`, every blob it names read and checked against its digest and
/// size: the manifest. A bad copy is refused with the blob's path.
pub fn check(dir: &Path, digest: &str) -> Result<Image, String> {
    let at = |f: &str| dir.join(f);
    let text = |f: &str| fs::read_to_string(at(f)).map_err(|e| format!("{}: {e}", at(f).display()));
    layout::layout(&text(OCI_LAYOUT)?).map_err(|e| format!("{}: {e}", at(OCI_LAYOUT).display()))?;
    if !layout::holds(&text(INDEX_JSON)?, digest).map_err(|e| format!("{}: {e}", at(INDEX_JSON).display()))? {
        return Err(format!("{}: no {digest}", at(INDEX_JSON).display()));
    }
    let (manifest, plan) = read_manifest(dir, digest)?;
    let total: u64 = plan.blobs.iter().map(|b| b.size).sum();
    log(&format!("checking {} ({} MiB) against its digests", dir.display(), total >> 20));
    for b in plan.blobs.iter().filter(|b| b.digest != digest) {
        let path = dir.join(&b.path);
        let name = path.display().to_string();
        let mut f = File::open(&path).map_err(|e| format!("{name}: {e}"))?;
        let check = Check::new(&b.digest, Some(b.size))?;
        copy_checked(&name, &mut f, &mut io::sink(), check, b.size).map_err(|e| format!("{name}: {e}"))?;
    }
    Ok(image_of(&manifest))
}

/// The first layer's file of a layout [`check`] passed.
pub fn first_layer(dir: &Path, image: &Image) -> Result<PathBuf, String> {
    let l = image.layers.first().ok_or_else(|| format!("{}: no layers", dir.display()))?;
    Ok(dir.join(oci::blob_path(&l.digest)?))
}

/// The bytes a layout's image downloads as: its layers and config.
pub fn size(image: &Image) -> u64 {
    image.config.iter().chain(&image.layers).filter_map(|d| d.size).sum()
}

/// What goes into the store: an image by its digest, in a directory of its own.
struct Wanted {
    what: &'static str,
    image: String,
    digest: String,
    dir: String,
}

/// `bytes` to `path` by way of a file beside it, synced.
fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("part");
    let r = File::create(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|_| f.sync_all()))
        .and_then(|_| fs::rename(&tmp, path));
    r.map_err(|e| format!("{}: {e}", path.display()))
}

/// A blob there already passes its check: a run cut short goes on from it.
fn there(path: &Path, digest: &str, size: u64) -> bool {
    fs::metadata(path).is_ok_and(|m| m.len() == size)
        && File::open(path).is_ok_and(|mut f| {
            Check::new(digest, Some(size)).is_ok_and(|c| copy_checked("", &mut f, &mut io::sink(), c, size).is_ok())
        })
}

/// The blob of `image`'s repository to `path`, through its check, by way of a file beside it.
fn download(image: &str, digest: &str, size: u64, path: &Path) -> Result<(), String> {
    let blob = registry::blob(image, digest, size)?;
    let mut r = BlobReader::new(&blob);
    let tmp = path.with_extension("part");
    let name = tmp.display().to_string();
    let mut f = File::create(&tmp).map_err(|e| format!("{name}: {e}"))?;
    let check = Check::new(digest, Some(size))?;
    copy_checked(digest, &mut r, &mut f, check, size).map_err(|e| r.failed.clone().unwrap_or(e))?;
    r.verify()?;
    f.sync_all().and_then(|_| fs::rename(&tmp, path)).map_err(|e| format!("{name}: {e}"))
}

/// The layout `dir` of `plan`: the blobs, the manifest last of them, then oci-layout and index.json, so that one
/// cut short holds nothing.
fn write_layout(dir: &Path, image: &str, plan: &Plan, manifest: &[u8]) -> Result<(), String> {
    let blobs = dir.join("blobs/sha256");
    fs::create_dir_all(&blobs).map_err(|e| format!("{}: {e}", blobs.display()))?;
    for b in &plan.blobs {
        let path = dir.join(&b.path);
        if b.digest == plan.digest {
            write_file(&path, manifest)?;
        } else if there(&path, &b.digest, b.size) {
            log(&format!("{}: there already", b.digest));
        } else {
            log(&format!("{}: {} MiB", b.digest, b.size.div_ceil(1 << 20)));
            download(image, &b.digest, b.size, &path)?;
        }
    }
    write_file(&dir.join(OCI_LAYOUT), LAYOUT_VERSION.as_bytes())?;
    write_file(&dir.join(INDEX_JSON), plan.index_json.as_bytes())
}

/// The offer `image` names: its reference or an alias of it, or the first image of that name.
fn offer(list: &List, image: &str) -> Option<Offer> {
    list.find(image).or_else(|| list.offered().into_iter().find(|o| o.name == image))
}

/// `image` (a reference, an alias of one or a name the catalog's ps5 list has) by the digest `catalog` gives it,
/// and the runtime the list names by its digest, into the store at `top`, a file system `fs` with `free` bytes
/// free; then `catalog` as the store's catalog.json. A layout that holds one of them already is left as it is;
/// layouts the catalog no longer names stay too.
pub fn store(top: &Path, fs: FileSystem, free: Option<u64>, catalog: &[u8], image: &str) -> Result<(), String> {
    let list = ps5_list(catalog)?;
    let o = offer(&list, image).ok_or_else(|| format!("the catalog does not name {image}"))?;
    let digest = o.digest.clone().ok_or_else(|| format!("{}: the catalog has no digest for it yet", o.image))?;
    let mut wanted = vec![Wanted {
        what: "image",
        dir: format!("{}-{}", layout::layout_name(&o.name, &o.tag), &digest[7..19]),
        image: o.image.clone(),
        digest,
    }];
    match (&list.runtime, list.runtime_digest()) {
        (Some(r), Some(d)) => wanted.push(Wanted {
            what: "runtime",
            dir: format!("runtime-{}", &d[7..19]),
            image: r.clone(),
            digest: d.into(),
        }),
        _ => return Err("the catalog names no runtime for its ps5 images".into()),
    }
    let images = top.join(DIR);
    let have = layouts(&images);
    let held = |d: &str| layout::find(have.iter().map(|(n, i)| (n.as_str(), i.as_str())), d).map(String::from);
    let mut todo = vec![];
    for w in wanted {
        if let Some(dir) = held(&w.digest) {
            log(&format!("{} {}: in {DIR}/{dir} already; left as it is", w.what, w.image));
            continue;
        }
        let r = Reference::parse(&w.image)?;
        log(&format!("{} {}: {} from {}", w.what, w.image, w.digest, r.registry));
        let manifest = registry::manifest_bytes(&w.image, &w.digest)?;
        let plan = Plan::new(&manifest, &w.digest, None).map_err(|e| format!("{}: {e}", w.image))?;
        plan.fits(fs).map_err(|e| format!("{}: {e}; an exFAT or ext4 file system holds it", w.image))?;
        todo.push((w, manifest, plan));
    }
    let total: u64 = todo.iter().map(|t| t.2.total()).sum();
    log(&format!("to store in {}: {} MiB ({fs:?})", images.display(), total.div_ceil(1 << 20)));
    if let Some(free) = free.filter(|&f| f < total) {
        return Err(format!(
            "{} has {} MiB free, {} MiB are needed",
            top.display(),
            free >> 20,
            total.div_ceil(1 << 20)
        ));
    }
    for (w, manifest, plan) in &todo {
        let dir = images.join(&w.dir);
        log(&format!("{} {}: into {}", w.what, w.image, dir.display()));
        write_layout(&dir, &w.image, plan, manifest).map_err(|e| format!("{}: {e}", w.image))?;
    }
    let path = top.join(CATALOG);
    if fs::read(&path).ok().as_deref() != Some(catalog) {
        write_file(&path, catalog)?;
        log(&format!("{}: the catalog these were stored by", path.display()));
    }
    let named: Vec<String> =
        list.offered().into_iter().filter_map(|o| o.digest).chain(list.runtime_digest().map(String::from)).collect();
    for (dir, index) in layouts(&images) {
        let digests = layout::manifests(&index).unwrap_or_default();
        if !digests.iter().any(|m| named.contains(&m.digest)) {
            log(&format!(
                "{DIR}/{dir}: the catalog no longer names what it holds; left as it is (remove it for its room)"
            ));
        }
    }
    Ok(())
}
