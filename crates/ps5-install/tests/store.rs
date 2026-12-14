//! `ps5-install store` against the stand-in registry, into a directory standing in for a mounted partition: the
//! layouts the lookup takes, nothing fetched twice, two images by two catalogs, the same image again by a newer one
//! (what it shares moved, the earlier copy and a runtime no catalog names removed), a file FAT cannot hold refused
//! before any download. Then, as root (`cargo test -- --include-ignored`), on an ext4 loop disk standing in for a USB drive: an
//! install from it with no registry to reach, a bad copy refused, a blank drive with a store not erased; and a loop disk
//! named as psboot's "Install Linux…" names a USB drive. The runtime is named by its index's digest too, as images
//! publishes it, or by its manifest's.

use psboot_install::store::pick;
use psboot_registry::store::{self as st, Store};
use standin::*;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_ps5-install");
const IMAGE: &str = "ghcr.io/test/ps5-test:latest";
const OTHER: &str = "ghcr.io/test/ps5-other:latest";

fn output(w: &Work, env: &[(&str, &str)], args: &[&str]) -> (bool, String) {
    let o = Command::new(BIN).args(args).envs(env.iter().copied()).current_dir(&w.0).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    eprint!("{out}");
    (o.status.success(), out)
}

/// The catalog's ps5 list: the test image at `image`'s digest (none: not pushed yet), the runtime at `runtime`'s.
fn catalog(image: Option<&Oci>, runtime: &Oci) -> String {
    catalog_of(image, None, runtime)
}

/// With OTHER at `other`'s digest too.
fn catalog_of(image: Option<&Oci>, other: Option<&Oci>, runtime: &Oci) -> String {
    let digest = image.map_or("null".into(), |i| format!("\"{}\"", i.digest));
    let other = other.map_or(String::new(), |o| {
        format!(r#",{{"name":"other","base":"x","image":"{OTHER}","tag":"latest","digest":"{}"}}"#, o.digest)
    });
    format!(
        r#"{{"version":3,"platforms":{{"ps5":{{"method":"bootc","runtime":"ghcr.io/test/psboot-install-runtime@{}",
          "images":[{{"name":"test","base":"x","image":"{IMAGE}","tag":"latest","aliases":["1"],"digest":{digest}}}{other}]}}}}}}"#,
        runtime.digest
    )
}

fn layer(n: usize) -> Vec<u8> {
    random(n)
}

/// The image and the runtime the stand-in serves, its catalog naming them.
fn serve(reg: &Registry, image: &Oci, runtime: &Oci) {
    serve_all(reg, &[image, runtime], catalog(Some(image), runtime));
}

fn serve_all(reg: &Registry, oci: &[&Oci], catalog: String) {
    reg.with(|s| {
        s.oci = oci.iter().map(|&o| o.clone()).collect();
        s.images = catalog;
        s.blobs_asked.clear();
    });
}

/// The blobs asked for since the last call, sorted.
fn blobs_asked(reg: &Registry) -> Vec<String> {
    let mut v = reg.with(|s| std::mem::take(&mut s.blobs_asked));
    v.sort();
    v
}

#[test]
fn store_into_a_directory() {
    let w = Work::new("ps5-install-store");
    let reg = Registry::start(vec![], None);
    let image = Oci::new("test/ps5-test", "latest", &[layer(3 * MIB), layer(MIB), layer(5000)]);
    let runtime = Oci::new("test/psboot-install-runtime", "1", &[layer(MIB)]);
    serve(&reg, &image, &runtime);
    fs::create_dir(w.p("usb")).unwrap();
    let url = reg.url.clone();
    let cat = format!("{url}/images.json");
    let env = |fs: &'static str| {
        [
            ("PSBOOT_REGISTRY", url.clone()),
            ("PSBOOT_INSTALL_CATALOG", cat.clone()),
            ("PSBOOT_INSTALL_STORE_FS", fs.into()),
        ]
    };
    let store = |fs: &'static str, image: &str| {
        let e = env(fs);
        let e: Vec<(&str, &str)> = e.iter().map(|(k, v)| (*k, v.as_str())).collect();
        output(&w, &e, &["store", image, "--to", "usb"])
    };

    eprintln!("=== the image and the runtime by their digests, the catalog beside the image ===");
    let (ok, out) = store("vfat", "test");
    assert!(ok, "{out}");
    let top = w.p("usb");
    let images = top.join("psboot/images");
    let names: Vec<String> = st::layouts(&images).into_iter().map(|l| l.name).collect();
    assert_eq!(names, [format!("runtime-{}", &runtime.digest[7..19]), format!("test-latest-{}", &image.digest[7..19])]);
    let dir = images.join(&names[1]);
    assert_eq!(fs::read_to_string(dir.join("catalog.json")).unwrap(), catalog(Some(&image), &runtime));
    assert!(!images.join(&names[0]).join("catalog.json").exists() && !images.join("catalog.json").exists());
    // As skopeo copy --preserve-digests docker://<image>@<digest> oci:<dir> writes them.
    assert_eq!(fs::read_to_string(dir.join("oci-layout")).unwrap(), r#"{"imageLayoutVersion":"1.0.0"}"#);
    assert_eq!(
        fs::read_to_string(dir.join("index.json")).unwrap(),
        format!(
            r#"{{"schemaVersion":2,"manifests":[{{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"{}","size":{}}}]}}"#,
            image.digest,
            image.manifest.len()
        )
    );
    for (d, b) in image.blobs.iter().chain([&(image.digest.clone(), image.manifest.clone())]) {
        assert!(fs::read(dir.join(format!("blobs/sha256/{}", &d[7..]))).unwrap() == *b, "{d}");
    }
    assert_eq!(fs::read_dir(dir.join("blobs/sha256")).unwrap().count(), 5, "no file left beside them");
    let asked = reg.with(|s| std::mem::take(&mut s.blobs_asked).len());
    assert_eq!(asked, image.blobs.len() + runtime.blobs.len());
    // What the lookup takes.
    let s = Store::open(&top, "ps5").unwrap();
    for i in [IMAGE, "ghcr.io/test/ps5-test:1"] {
        let p = pick(&[("/dev/sdb1", &s)], i, None);
        assert_eq!(p.image.as_ref().map(|i| i.1.clone()), Some(dir.clone()), "{i}");
        assert_eq!(p.runtime, Some(format!("ghcr.io/test/psboot-install-runtime@{}", runtime.digest)));
        assert_eq!(p.runtime_layout.as_ref().map(|r| r.1.clone()), Some(images.join(&names[0])));
        st::check(&p.image.unwrap().1, &image.digest).unwrap();
        st::check(&p.runtime_layout.unwrap().1, &runtime.digest).unwrap();
    }

    eprintln!("=== again: what is there is left as it is ===");
    let (ok, out) = store("vfat", IMAGE);
    assert!(ok && out.matches("already; left as it is").count() == 2, "{out}");
    assert_eq!(reg.with(|s| s.blobs_asked.len()), 0);
    let file = w.p("catalog.json");
    fs::write(&file, catalog(Some(&image), &runtime)).unwrap();
    let e = [
        ("PSBOOT_REGISTRY", url.as_str()),
        ("PSBOOT_INSTALL_CATALOG", file.to_str().unwrap()),
        ("PSBOOT_INSTALL_STORE_FS", "vfat"),
    ];
    let (ok, out) = output(&w, &e, &["store", IMAGE, "--to", "usb"]);
    assert!(ok && out.matches("already; left as it is").count() == 2, "the catalog from a file: {out}");
    // No catalog to read: the one stored beside the image, as when psboot's menu makes its live files offline.
    let e = [
        ("PSBOOT_REGISTRY", url.as_str()),
        ("PSBOOT_INSTALL_CATALOG", "/nonexistent"),
        ("PSBOOT_INSTALL_STORE_FS", "vfat"),
    ];
    let (ok, out) = output(&w, &e, &["store", IMAGE, "--to", "usb"]);
    assert!(
        ok && out.contains("the catalog stored beside") && out.matches("already; left as it is").count() == 2,
        "{out}"
    );
    assert_eq!(reg.with(|s| s.blobs_asked.len()), 0);
    let (ok, out) = output(&w, &e, &["store", OTHER, "--to", "usb"]);
    assert!(!ok && out.contains("/nonexistent"), "an image not stored there has no catalog to fall back on: {out}");

    eprintln!("=== a run cut short goes on: the blobs there are not fetched again ===");
    let (gone, kept) = (&image.blobs[1].0, &image.blobs[2].0);
    fs::remove_file(dir.join("index.json")).unwrap();
    fs::remove_file(dir.join(format!("blobs/sha256/{}", &gone[7..]))).unwrap();
    fs::write(dir.join(format!("blobs/sha256/{}", &kept[7..])), b"cut short").unwrap();
    let (ok, out) = store("vfat", IMAGE);
    assert!(ok, "{out}");
    let mut want = vec![gone.clone(), kept.clone()];
    want.sort();
    assert_eq!(blobs_asked(&reg), want);
    st::check(&dir, &image.digest).unwrap();

    eprintln!("=== a layout without its catalog, as skopeo copies one: the catalog put beside it ===");
    fs::remove_file(dir.join("catalog.json")).unwrap();
    let (ok, out) = store("vfat", IMAGE);
    assert!(ok && out.contains("without a catalog; the catalog put beside it"), "{out}");
    assert_eq!(fs::read_to_string(dir.join("catalog.json")).unwrap(), catalog(Some(&image), &runtime));
    assert!(blobs_asked(&reg).is_empty());

    eprintln!("=== a second image by a later catalog: both found, each by its own ===");
    let other = Oci::new("test/ps5-other", "latest", &[layer(MIB)]);
    let later = catalog_of(Some(&image), Some(&other), &runtime);
    serve_all(&reg, &[&image, &other, &runtime], later.clone());
    let (ok, out) = store("vfat", OTHER);
    assert!(ok, "{out}");
    let other_dir = images.join(format!("other-latest-{}", &other.digest[7..19]));
    assert_eq!(fs::read_to_string(other_dir.join("catalog.json")).unwrap(), later);
    assert_eq!(fs::read_to_string(dir.join("catalog.json")).unwrap(), catalog(Some(&image), &runtime));
    let s = Store::open(&top, "ps5").unwrap();
    assert_eq!(pick(&[("/dev/sdb1", &s)], IMAGE, None).image.map(|i| i.1), Some(dir.clone()));
    assert_eq!(pick(&[("/dev/sdb1", &s)], OTHER, None).image.map(|i| i.1), Some(other_dir.clone()));

    eprintln!("=== the same image again by a newer catalog: what it shares moved, the rest downloaded ===");
    let shared = image.blobs[1].clone();
    let (newer, rt2) = (
        Oci::new("test/ps5-test", "latest", &[shared.1.clone(), layer(MIB)]),
        Oci::new("test/psboot-install-runtime", "2", &[layer(MIB)]),
    );
    let newest = catalog_of(Some(&newer), Some(&other), &rt2);
    serve_all(&reg, &[&newer, &other, &rt2], newest.clone());
    // A copy of the runtime in a directory of another name, and a directory of someone's.
    let old_rt = images.join(&names[0]);
    fs::create_dir_all(images.join("my-runtime/blobs/sha256")).unwrap();
    for f in ["oci-layout", "index.json"] {
        fs::copy(old_rt.join(f), images.join("my-runtime").join(f)).unwrap();
    }
    fs::create_dir_all(images.join("notes")).unwrap();
    let (ok, out) = store("exfat", IMAGE);
    assert!(ok, "{out}");
    let new_dir = images.join(format!("test-latest-{}", &newer.digest[7..19]));
    st::check(&new_dir, &newer.digest).unwrap();
    assert!(out.contains("2 files (3 MiB) moved from the earlier copy, not downloaded again"), "{out}");
    let mut want = vec![newer.blobs[2].0.clone(), rt2.blobs[0].0.clone(), rt2.blobs[1].0.clone()];
    want.sort();
    assert_eq!(blobs_asked(&reg), want, "the new layer and the new runtime only");
    assert!(out.contains(&format!("{}: the earlier copy of {IMAGE}, removed", dir.display())), "{out}");
    assert!(!dir.exists());
    // The runtime OTHER's catalog names stays.
    assert!(old_rt.join("index.json").exists());
    let s = Store::open(&top, "ps5").unwrap();
    assert_eq!(pick(&[("/dev/sdb1", &s)], IMAGE, None).image.map(|i| i.1), Some(new_dir.clone()));
    assert_eq!(fs::read_to_string(new_dir.join("catalog.json")).unwrap(), newest);

    eprintln!("=== OTHER again: its earlier copy gone, then the runtime no catalog names; other names stay ===");
    let other2 = Oci::new("test/ps5-other", "latest", &[layer(MIB)]);
    serve_all(&reg, &[&newer, &other2, &rt2], catalog_of(Some(&newer), Some(&other2), &rt2));
    let (ok, out) = store("exfat", OTHER);
    assert!(ok, "{out}");
    assert!(!other_dir.exists() && !old_rt.exists(), "{out}");
    assert!(out.contains(&format!("psboot/images/{}: a runtime no stored image's catalog names, removed", names[0])));
    assert!(images.join("my-runtime/index.json").exists() && images.join("notes").exists());
    let names: Vec<String> = st::layouts(&images).into_iter().map(|l| l.name).collect();
    assert_eq!(
        names,
        [
            "my-runtime".to_string(),
            format!("other-latest-{}", &other2.digest[7..19]),
            format!("runtime-{}", &rt2.digest[7..19]),
            format!("test-latest-{}", &newer.digest[7..19]),
        ]
    );

    eprintln!("=== a blob FAT cannot hold: refused before anything is fetched ===");
    let mut big = Oci::new("test/ps5-test", "latest", &[layer(1000)]);
    let text = String::from_utf8(big.manifest.clone()).unwrap().replace("\"size\":1000", "\"size\":5368709120");
    (big.manifest, big.digest) = (text.clone().into_bytes(), sha256(text.as_bytes()));
    serve(&reg, &big, &rt2);
    let (ok, out) = store("vfat", IMAGE);
    assert!(!ok && out.contains("5120 MiB, more than a file on Fat holds (4095 MiB)"), "{out}");
    assert!(out.contains("an exFAT or ext4 file system holds it"));
    assert_eq!(reg.with(|s| s.blobs_asked.len()), 0);
    assert_eq!(fs::read_to_string(new_dir.join("catalog.json")).unwrap(), newest);

    eprintln!("=== an image without a digest, or one the catalog does not name ===");
    reg.with(|s| s.images = catalog(None, &rt2));
    let (ok, out) = store("vfat", IMAGE);
    assert!(!ok && out.contains(&format!("{IMAGE}: the catalog has no digest for it yet")), "{out}");
    let (ok, out) = store("vfat", "ghcr.io/test/ps5-none:latest");
    assert!(!ok && out.contains("the catalog does not name ghcr.io/test/ps5-none:latest"), "{out}");
    let (ok, out) = store("ntfs", IMAGE);
    assert!(!ok && out.contains("PSBOOT_INSTALL_STORE_FS=ntfs"), "{out}");
    assert_eq!(fs::read_to_string(new_dir.join("catalog.json")).unwrap(), newest);
}

/// The runtime as images publishes it, named by its index's digest: the index, its amd64 manifest and that one's
/// blobs stored, nothing of arm64's; found and checked by the index's digest; a tampered index refused.
#[test]
fn a_runtime_named_by_its_index() {
    let w = Work::new("ps5-install-store-index");
    let reg = Registry::start(vec![], None);
    let image = Oci::new("test/ps5-test", "latest", &[layer(MIB)]);
    let rt = Oci::runtime_index("1", layer(MIB));
    let (amd64, arm64) = (&rt.children[0], &rt.children[1]);
    serve(&reg, &image, &rt);
    fs::create_dir(w.p("usb")).unwrap();
    let cat = format!("{}/images.json", reg.url);
    let e = [
        ("PSBOOT_REGISTRY", reg.url.as_str()),
        ("PSBOOT_INSTALL_CATALOG", cat.as_str()),
        ("PSBOOT_INSTALL_STORE_FS", "vfat"),
    ];
    let (ok, out) = output(&w, &e, &["store", IMAGE, "--to", "usb"]);
    assert!(ok, "{out}");
    assert!(out.contains(&format!("an index; its linux/amd64 manifest {}", amd64.digest)), "{out}");
    let mut want: Vec<String> = image.blobs.iter().chain(&amd64.blobs).map(|b| b.0.clone()).collect();
    want.sort();
    want.dedup();
    assert_eq!(blobs_asked(&reg), want, "the image's and the amd64 runtime's blobs only");
    let top = w.p("usb");
    let dir = top.join(format!("psboot/images/runtime-{}", &rt.digest[7..19]));
    let blob = |d: &str| dir.join(format!("blobs/sha256/{}", &d[7..]));
    for d in [&rt.digest, &amd64.digest].into_iter().chain(amd64.blobs.iter().map(|b| &b.0)) {
        assert!(blob(d).exists(), "{d}");
    }
    assert!(!blob(&arm64.digest).exists() && !blob(&arm64.blobs[1].0).exists());
    let s = Store::open(&top, "ps5").unwrap();
    let p = pick(&[("/dev/sdb1", &s)], IMAGE, None);
    assert_eq!(p.runtime, Some(format!("ghcr.io/{RUNTIME_REPO}@{}", rt.digest)));
    assert_eq!((p.runtime_layout.map(|r| r.1), p.runtime_note), (Some(dir.clone()), None));
    st::check(&dir, &rt.digest).unwrap();

    eprintln!("=== again: left as it is ===");
    let (ok, out) = output(&w, &e, &["store", IMAGE, "--to", "usb"]);
    assert!(ok && out.matches("already; left as it is").count() == 2, "{out}");
    assert!(blobs_asked(&reg).is_empty());

    eprintln!("=== a tampered index is refused ===");
    let i = fs::read_to_string(blob(&rt.digest)).unwrap();
    fs::write(blob(&rt.digest), i.replace("arm64", "amd64")).unwrap();
    assert!(st::check(&dir, &rt.digest).unwrap_err().contains("the data's digest is"));
}

/// An install whose method checks that its --source is a read-only layout. It makes the root in a file of its own:
/// the partition is the test's root.img, which is no device in the runtime. Not a file in the runtime's /tmp: the
/// loop device lets go of it a moment after /target is unmounted, and /tmp, a mount, is busy until then.
fn runtime(w: &Work) -> Vec<u8> {
    let method = "#!/bin/sh\n[ \"$1\" = contract ] && { echo 3; exit 0; }\necho \"method: $*\"\n\
                  [ -f /run/psboot-install/source/index.json ] && ! touch /run/psboot-install/source/x 2>/dev/null &&\n\
                  echo 'method: the layout is there, read-only'\n\
                  mke2fs -q -F -t ext4 -d /tree /root.img 16M && mkdir -p /target /run/psboot-install &&\n\
                  mount /root.img /target && echo /target > /run/psboot-install/tree\n";
    fs::create_dir_all(w.p("tree")).unwrap();
    fs::write(w.p("tree/data"), "installed\n").unwrap();
    standin::runtime(w, "rt", method, &["mke2fs", "mkdir", "mount", "touch"], &[], Some("tree"))
}

/// One install at a time: each unpacks its runtime in /run/psboot-install-runtime.
static INSTALLING: Mutex<()> = Mutex::new(());

fn blkid(w: &Work, tag: &str, dev: &str) -> String {
    let out = Command::new("blkid").args(["-p", "-o", "value", "-s", tag, dev]).current_dir(&w.0).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

struct Loop(String);

impl Drop for Loop {
    fn drop(&mut self) {
        let _ = Command::new("losetup").args(["-d", &self.0]).status();
    }
}

/// `f` with the loop disk's file system mounted writable.
fn changed(w: &Work, dev: &str, f: impl FnOnce(&Path)) {
    let m = w.p("m");
    fs::create_dir_all(&m).unwrap();
    cmd(&w.0, "mount", &[dev, &m.to_string_lossy()]);
    f(&m);
    cmd(&w.0, "umount", &[&m.to_string_lossy()]);
}

#[test]
#[ignore = "needs root"]
fn install_from_a_store() {
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    let w = Work::new("ps5-install-store-root");
    let reg = Registry::start(vec![], None);
    let image = Oci::new("test/ps5-test", "latest", &[layer(2 * MIB)]);
    let rt = Oci::new("test/psboot-install-runtime", "1", &[runtime(&w)]);
    serve(&reg, &image, &rt);
    sized(&w.p("store.img"), 256 << 20);
    cmd(&w.0, "mke2fs", &["-q", "-F", "-t", "ext4", "store.img"]);
    let usb = Loop(cmd(&w.0, "losetup", &["--show", "-f", "store.img"]).trim().to_string());
    let name = usb.0.trim_start_matches("/dev/").to_string();
    let cat = format!("{}/images.json", reg.url);

    eprintln!("=== stored on the USB drive while the registry is there ===");
    let env = [("PSBOOT_REGISTRY", reg.url.as_str()), ("PSBOOT_INSTALL_CATALOG", cat.as_str())];
    let (ok, out) = output(&w, &env, &["store", IMAGE, "--to", &usb.0]);
    assert!(ok, "{out}");
    assert!(!fs::read_to_string("/proc/mounts").unwrap().contains(&usb.0), "unmounted after");

    eprintln!("=== installed with no registry to reach: the image and the runtime from the store ===");
    sized(&w.p("root.img"), 64 << 20);
    let root = w.p("root.img").to_string_lossy().into_owned();
    let offline = [
        ("PSBOOT_REGISTRY", "http://127.0.0.1:1"),
        ("PSBOOT_INSTALL_RUNTIME", "ghcr.io/test/psboot-install-runtime:other"),
        ("PSBOOT_INSTALL_PART", root.as_str()),
        ("PSBOOT_INSTALL_EFI", "none"),
        ("PSBOOT_INSTALL_USB", name.as_str()),
    ];
    let (ok, out) = output(&w, &offline, &["install", IMAGE, "--yes"]);
    assert!(ok, "{out}");
    let from = format!("from the image store on {} (psboot/images/test-latest-{})", usb.0, &image.digest[7..19]);
    assert!(out.contains(&format!("image {IMAGE} {from}")), "{out}");
    assert!(out.contains(&format!(
        "installer runtime ghcr.io/test/psboot-install-runtime@{} from the image store",
        rt.digest
    )));
    assert!(
        out.contains(&format!("method: install --image {IMAGE} --source oci:/run/psboot-install/source --part {root}"))
    );
    assert!(out.contains("method: the layout is there, read-only"), "{out}");
    assert!(out.contains(&format!("from the image store on {}: ", usb.0)) || !out.contains("download:"));
    assert!(out.contains("ps5-install: done"), "{out}");
    assert!(!fs::read_to_string("/proc/mounts").unwrap().contains(&usb.0), "the store unmounted after");
    assert!(!Path::new("/run/psboot-install-runtime").exists());

    eprintln!("=== a bad copy: refused with the blob's name, nothing written ===");
    sized(&w.p("root.img"), 64 << 20);
    let layer_hex = &image.blobs[1].0[7..];
    changed(&w, &usb.0, |m| {
        let f = m.join(format!("psboot/images/test-latest-{}/blobs/sha256/{layer_hex}", &image.digest[7..19]));
        let mut b = fs::read(&f).unwrap();
        b[100] ^= 1;
        fs::write(&f, b).unwrap();
    });
    let (ok, out) = output(&w, &offline, &["install", IMAGE, "--yes"]);
    assert!(
        !ok && out.contains(&format!("/blobs/sha256/{layer_hex}: sha256:{layer_hex}: the data's digest is")),
        "{out}"
    );
    assert!(out.contains(&format!("the copy in the image store on {} is bad; store it again", usb.0)));
    assert!(!out.contains("method:"));

    eprintln!("=== the runtime in no store and no registry: refused before anything is written ===");
    let (ok, out) = output(&w, &env, &["store", IMAGE, "--to", &usb.0]);
    assert!(!ok || out.contains("already"), "{out}");
    changed(&w, &usb.0, |m| {
        let images = m.join("psboot/images");
        fs::remove_dir_all(images.join(format!("test-latest-{}", &image.digest[7..19]))).unwrap();
        fs::remove_file(images.join(format!("runtime-{}/index.json", &rt.digest[7..19]))).unwrap();
    });
    let (ok, out) = output(&w, &env, &["store", IMAGE, "--to", &usb.0]);
    assert!(ok, "{out}");
    changed(&w, &usb.0, |m| {
        fs::remove_file(m.join(format!("psboot/images/runtime-{}/index.json", &rt.digest[7..19]))).unwrap();
    });
    let (ok, out) = output(&w, &offline, &["install", IMAGE, "--yes"]);
    assert!(!ok && out.contains("it is in no image store either"), "{out}");
    assert!(out.contains(&format!("image {IMAGE} {from}")), "{out}");
    assert!(!out.contains("method:"));

    eprintln!("=== a blank USB drive with a store is not erased ===");
    fs::write(w.p("install.conf"), format!("image={IMAGE}\ntarget=usb\nusb_size={}\nruntime=x\n", 256u64 << 20))
        .unwrap();
    let auto =
        [("PSBOOT_INSTALL_CONF", "install.conf"), ("PSBOOT_INSTALL_NET", "lo"), ("PSBOOT_INSTALL_USB", name.as_str())];
    let (ok, out) = output(&w, &auto, &["auto", "LABEL=ps5root"]);
    assert!(!ok && out.contains(&format!("{} holds an image store on {}", usb.0, usb.0)), "{out}");
    assert!(out.contains("erasing the drive would lose it") && !out.contains("partitioning"));
    assert_eq!(blkid(&w, "TYPE", &usb.0), "ext4");

    eprintln!("=== a stored runtime of another method contract: store the image again, it says ===");
    let image2 = Oci::new("test/ps5-test", "latest", &[layer(MIB)]);
    let old = "#!/bin/sh\n[ \"$1\" = contract ] && { echo 1; exit 0; }\nexit 1\n";
    let rt1 = Oci::new("test/psboot-install-runtime", "old", &[standin::runtime(&w, "rt1", old, &[], &[], None)]);
    serve(&reg, &image2, &rt1);
    let (ok, out) = output(&w, &env, &["store", IMAGE, "--to", &usb.0]);
    assert!(ok, "{out}");
    sized(&w.p("root.img"), 64 << 20);
    let (ok, out) = output(&w, &offline, &["install", IMAGE, "--yes"]);
    assert!(!ok && out.contains("speaks method contract 1, this ps5-install 3"), "{out}");
    assert!(out.contains(&format!("; it is from the image store on {} (psboot/images/runtime-", usb.0)), "{out}");
    assert!(out.contains("store the image again with this ps5-install's catalog"), "{out}");
}

/// The runtime named by its index's digest, stored on a USB drive: an install with no registry to reach finds it
/// there by that digest, and refuses a tampered index before anything is written.
#[test]
#[ignore = "needs root"]
fn install_with_the_runtime_by_its_index() {
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    let w = Work::new("ps5-install-store-index-root");
    let reg = Registry::start(vec![], None);
    let image = Oci::new("test/ps5-test", "latest", &[layer(MIB)]);
    let rt = Oci::runtime_index("1", runtime(&w));
    serve(&reg, &image, &rt);
    sized(&w.p("store.img"), 128 << 20);
    cmd(&w.0, "mke2fs", &["-q", "-F", "-t", "ext4", "store.img"]);
    let usb = Loop(cmd(&w.0, "losetup", &["--show", "-f", "store.img"]).trim().to_string());
    let name = usb.0.trim_start_matches("/dev/").to_string();
    let cat = format!("{}/images.json", reg.url);
    let env = [("PSBOOT_REGISTRY", reg.url.as_str()), ("PSBOOT_INSTALL_CATALOG", cat.as_str())];
    let (ok, out) = output(&w, &env, &["store", IMAGE, "--to", &usb.0]);
    assert!(ok, "{out}");

    eprintln!("=== installed with no registry to reach: the runtime from the store, by its index's digest ===");
    sized(&w.p("root.img"), 64 << 20);
    let root = w.p("root.img").to_string_lossy().into_owned();
    let offline = [
        ("PSBOOT_REGISTRY", "http://127.0.0.1:1"),
        ("PSBOOT_INSTALL_RUNTIME", "ghcr.io/test/psboot-install-runtime:other"),
        ("PSBOOT_INSTALL_PART", root.as_str()),
        ("PSBOOT_INSTALL_EFI", "none"),
        ("PSBOOT_INSTALL_USB", name.as_str()),
    ];
    let (ok, out) = output(&w, &offline, &["install", IMAGE, "--yes"]);
    assert!(ok, "{out}");
    let rt_ref = format!("ghcr.io/{RUNTIME_REPO}@{}", rt.digest);
    assert!(out.contains(&format!("installer runtime {rt_ref} from the image store on {}", usb.0)), "{out}");
    assert!(out.contains("method: the layout is there, read-only") && out.contains("ps5-install: done"), "{out}");
    assert!(!Path::new("/run/psboot-install-runtime").exists());

    eprintln!("=== a tampered index: refused, nothing written ===");
    sized(&w.p("root.img"), 64 << 20);
    let index = format!("psboot/images/runtime-{}/blobs/sha256/{}", &rt.digest[7..19], &rt.digest[7..]);
    changed(&w, &usb.0, |m| {
        let i = fs::read_to_string(m.join(&index)).unwrap();
        fs::write(m.join(&index), i.replace("arm64", "amd64")).unwrap();
    });
    let (ok, out) = output(&w, &offline, &["install", IMAGE, "--yes"]);
    assert!(!ok && out.contains(&format!("{index}: the data's digest is")), "{out}");
    assert!(!out.contains("method:"), "{out}");
}

/// `auto` writes nothing before the image and the runtime are known to be there: a run that stops at the network
/// (none, and the image in no store) or at the registry (not reachable) leaves a blank USB drive, and an M.2 SSD
/// without Linux, byte for byte as they were.
#[test]
#[ignore = "needs root"]
fn nothing_written_before_the_image_is_found() {
    let w = Work::new("ps5-install-auto-order");
    let size: u64 = (5 << 30) + (3 << 20);
    sized(&w.p("usb.img"), size);
    sized(&w.p("m2.img"), 8 << 30);
    for (f, at) in [("usb.img", 0), ("usb.img", 500 << 20), ("usb.img", size - 4096), ("m2.img", 1 << 20)] {
        let file = fs::OpenOptions::new().write(true).open(w.p(f)).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&file, &layer(4096), at).unwrap();
    }
    for f in ["usb.img", "m2.img"] {
        cmd(&w.0, "cp", &["--sparse=always", f, &format!("{f}.was")]);
    }
    let usb = Loop(cmd(&w.0, "losetup", &["--show", "-f", "usb.img"]).trim().to_string());
    let name = usb.0.trim_start_matches("/dev/").to_string();
    let unchanged = || {
        for f in ["usb.img", "m2.img"] {
            cmd(&w.0, "cmp", &[f, &format!("{f}.was")]);
        }
    };
    let auto = |target: &str, root: &str, net: bool| {
        fs::write(
            w.p("install.conf"),
            format!("image={IMAGE}\n{target}\nruntime=ghcr.io/test/psboot-install-runtime:1\n"),
        )
        .unwrap();
        let mut c = Command::new("unshare");
        c.args(["--net", BIN, "auto", root]).current_dir(&w.0);
        c.envs([
            ("PSBOOT_REGISTRY", "http://127.0.0.1:1"),
            ("PSBOOT_INSTALL_CONF", "install.conf"),
            ("PSBOOT_INSTALL_USB", name.as_str()),
            ("PSBOOT_INSTALL_DISK", "m2.img"),
        ]);
        if net {
            c.env("PSBOOT_INSTALL_NET", "lo");
        }
        let o = c.output().unwrap();
        let _ = Command::new("pkill").args(["-f", "ps5-install serve-log"]).status();
        let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
        eprint!("{out}");
        (o.status.code(), out)
    };
    let usb_conf = format!("target=usb\nusb_size={size}");

    eprintln!("=== a blank USB drive, no network and no store: stops at the network ===");
    let (code, out) = auto(&usb_conf, "LABEL=ps5root", false);
    assert_eq!(code, Some(2), "{out}");
    assert!(out.contains("is erased and partitioned once the image and the runtime are found"), "{out}");
    assert!(out.contains("no network") && out.contains("not in an image store"), "{out}");
    assert!(!out.contains("partitioning"));
    unchanged();

    eprintln!("=== the network, the registry not reachable: stops at the lookup ===");
    let (code, out) = auto(&usb_conf, "LABEL=ps5root", true);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("it is in no image store either") && !out.contains("partitioning"), "{out}");
    unchanged();

    eprintln!("=== the M.2 SSD without Linux: not erased, no countdown ===");
    let (code, out) = auto("target=m2", "LABEL=ps5root-m2", true);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("it is erased once the image and the runtime are found"), "{out}");
    assert!(out.contains("it is in no image store either") && !out.contains("erasing in"), "{out}");
    unchanged();
}

/// The settings psboot's "Install Linux…" writes for a USB drive, by its kernel name and size, followed with the
/// network psboot has (`--settings`, `--net`): a loop disk standing in for the drive is found by its name, to be
/// erased once the image is found, and nothing is written before; another size, or a disk that is no USB drive, is
/// refused.
#[test]
#[ignore = "needs root"]
fn the_menus_settings_for_a_usb_drive() {
    let w = Work::new("ps5-install-menu");
    let size: u64 = (5 << 30) + (3 << 20);
    sized(&w.p("usb.img"), size);
    let file = fs::OpenOptions::new().write(true).open(w.p("usb.img")).unwrap();
    std::os::unix::fs::FileExt::write_all_at(&file, &layer(4096), 500 << 20).unwrap();
    cmd(&w.0, "cp", &["--sparse=always", "usb.img", "usb.img.was"]);
    let usb = Loop(cmd(&w.0, "losetup", &["--show", "-f", "usb.img"]).trim().to_string());
    let name = usb.0.trim_start_matches("/dev/").to_string();
    let auto = |bytes: u64, usb_drives: &str| {
        let conf =
            format!("image={IMAGE}\nfilesystem=ext4\nbackend=ostree\ntarget=usb\ndrive={name}\ndrive_size={bytes}\n");
        fs::write(w.p("menu.conf"), conf).unwrap();
        let mut c = Command::new("unshare");
        c.args(["--net", BIN, "auto", "LABEL=ps5root", "--settings", "menu.conf", "--net", "lo"]).current_dir(&w.0);
        c.envs([
            ("PSBOOT_REGISTRY", "http://127.0.0.1:1"),
            ("PSBOOT_INSTALL_RUNTIME", "ghcr.io/test/psboot-install-runtime:1"),
            ("PSBOOT_INSTALL_USB", usb_drives),
        ]);
        let o = c.output().unwrap();
        let _ = Command::new("pkill").args(["-f", "ps5-install serve-log"]).status();
        let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
        eprint!("{out}");
        cmd(&w.0, "cmp", &["usb.img", "usb.img.was"]);
        (o.status.code(), out)
    };

    eprintln!("=== the drive by its name and size: to be erased, nothing written before the image is found ===");
    let (code, out) = auto(size, &name);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains(&format!("the USB drive the menu named: {}", usb.0)), "{out}");
    assert!(out.contains("is erased and partitioned once the image and the runtime are found"), "{out}");
    assert!(out.contains("it is in no image store either") && !out.contains("partitioning"), "{out}");

    eprintln!("=== another size: another drive ===");
    let (code, out) = auto(size + 512, &name);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains(&format!("{name} has {size} bytes, not {}: another drive than the one chosen", size + 512)));

    eprintln!("=== not a USB drive ===");
    let (code, out) = auto(size, "");
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains(&format!("{name} is not a USB drive of {size} bytes")), "{out}");
}
