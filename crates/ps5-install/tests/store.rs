//! `ps5-install store` against the stand-in registry, into a directory standing in for a mounted partition: the
//! layouts the lookup takes, nothing fetched twice, a file FAT cannot hold refused before any download, a newer
//! catalog. Then, as root (`cargo test -- --include-ignored`), on an ext4 loop disk standing in for a USB drive: an
//! install from it with no registry to reach, a bad copy refused, a blank drive with a store not erased.

use ps5_install::store::pick;
use ps5_registry::store::{self as st, Store};
use standin::*;
use std::fs;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_ps5-install");
const IMAGE: &str = "ghcr.io/test/ps5-test:latest";

fn output(w: &Work, env: &[(&str, &str)], args: &[&str]) -> (bool, String) {
    let o = Command::new(BIN).args(args).envs(env.iter().copied()).current_dir(&w.0).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    eprint!("{out}");
    (o.status.success(), out)
}

/// The catalog's ps5 list: the test image at `image`'s digest (none: not pushed yet), the runtime at `runtime`'s.
fn catalog(image: Option<&Oci>, runtime: &Oci) -> String {
    let digest = image.map_or("null".into(), |i| format!("\"{}\"", i.digest));
    format!(
        r#"{{"version":3,"platforms":{{"ps5":{{"method":"bootc","runtime":"ghcr.io/test/ps5-install-runtime@{}",
          "images":[{{"name":"test","base":"x","image":"{IMAGE}","tag":"latest","aliases":["1"],"digest":{digest}}}]}}}}}}"#,
        runtime.digest
    )
}

fn layer(n: usize) -> Vec<u8> {
    random(n)
}

/// The image and the runtime the stand-in serves, its catalog naming them.
fn serve(reg: &Registry, image: &Oci, runtime: &Oci) {
    reg.with(|s| {
        s.oci = vec![image.clone(), runtime.clone()];
        s.images = catalog(Some(image), runtime);
        s.blobs_asked.clear();
    });
}

#[test]
fn store_into_a_directory() {
    let w = Work::new("ps5-install-store");
    let reg = Registry::start(vec![], None);
    let image = Oci::new("test/ps5-test", "latest", &[layer(3 * MIB), layer(MIB), layer(5000)]);
    let runtime = Oci::new("test/ps5-install-runtime", "1", &[layer(MIB)]);
    serve(&reg, &image, &runtime);
    fs::create_dir(w.p("usb")).unwrap();
    let url = reg.url.clone();
    let cat = format!("{url}/images.json");
    let env = |fs: &'static str| {
        [("PS5_REGISTRY", url.clone()), ("PS5_INSTALL_CATALOG", cat.clone()), ("PS5_INSTALL_STORE_FS", fs.into())]
    };
    let store = |fs: &'static str, image: &str| {
        let e = env(fs);
        let e: Vec<(&str, &str)> = e.iter().map(|(k, v)| (*k, v.as_str())).collect();
        output(&w, &e, &["store", image, "--to", "usb"])
    };

    eprintln!("=== the image and the runtime by their digests, then the catalog ===");
    let (ok, out) = store("vfat", "test");
    assert!(ok, "{out}");
    let top = w.p("usb");
    let images = top.join("psboot/images");
    assert_eq!(fs::read_to_string(images.join("catalog.json")).unwrap(), catalog(Some(&image), &runtime));
    let names: Vec<String> = st::layouts(&images).into_iter().map(|l| l.0).collect();
    assert_eq!(names, [format!("runtime-{}", &runtime.digest[7..19]), format!("test-latest-{}", &image.digest[7..19])]);
    // As skopeo copy --preserve-digests docker://<image>@<digest> oci:<dir> writes them.
    let dir = images.join(&names[1]);
    assert_eq!(fs::read_to_string(dir.join("oci-layout")).unwrap(), r#"{"imageLayoutVersion":"1.0.0"}"#);
    assert_eq!(
        fs::read_to_string(dir.join("index.json")).unwrap(),
        format!(
            r#"{{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[{{"mediaType":"application/vnd.oci.image.manifest.v1+json","digest":"{}","size":{}}}]}}"#,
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
    let s = Store::open(&top).unwrap().unwrap();
    for i in [IMAGE, "ghcr.io/test/ps5-test:1"] {
        let p = pick(&[("/dev/sdb1", &s)], i, None);
        assert_eq!(p.image.as_ref().map(|i| i.1.clone()), Some(dir.clone()), "{i}");
        assert_eq!(p.runtime, Some(format!("ghcr.io/test/ps5-install-runtime@{}", runtime.digest)));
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
        ("PS5_REGISTRY", url.as_str()),
        ("PS5_INSTALL_CATALOG", file.to_str().unwrap()),
        ("PS5_INSTALL_STORE_FS", "vfat"),
    ];
    let (ok, out) = output(&w, &e, &["store", IMAGE, "--to", "usb"]);
    assert!(ok && out.matches("already; left as it is").count() == 2, "the catalog from a file: {out}");

    eprintln!("=== a run cut short goes on: the blobs there are not fetched again ===");
    let (gone, kept) = (&image.blobs[1].0, &image.blobs[2].0);
    fs::remove_file(dir.join("index.json")).unwrap();
    fs::remove_file(dir.join(format!("blobs/sha256/{}", &gone[7..]))).unwrap();
    fs::write(dir.join(format!("blobs/sha256/{}", &kept[7..])), b"cut short").unwrap();
    let (ok, out) = store("vfat", IMAGE);
    assert!(ok, "{out}");
    let mut asked = reg.with(|s| std::mem::take(&mut s.blobs_asked));
    asked.sort();
    let mut want = vec![gone.clone(), kept.clone()];
    want.sort();
    assert_eq!(asked, want);
    st::check(&dir, &image.digest).unwrap();

    eprintln!("=== a newer catalog: the new manifest beside the old one, which is left as it is ===");
    let newer = Oci::new("test/ps5-test", "latest", &[layer(MIB)]);
    serve(&reg, &newer, &runtime);
    let (ok, out) = store("exfat", IMAGE);
    assert!(ok, "{out}");
    assert!(out.contains(&format!("psboot/images/{}: the catalog no longer names what it holds", names[1])), "{out}");
    assert_eq!(fs::read_to_string(images.join("catalog.json")).unwrap(), catalog(Some(&newer), &runtime));
    assert_eq!(st::layouts(&images).len(), 3);
    let s = Store::open(&top).unwrap().unwrap();
    assert_eq!(s.holding(&newer.digest), Some(images.join(format!("test-latest-{}", &newer.digest[7..19]))));

    eprintln!("=== a blob FAT cannot hold: refused before anything is fetched ===");
    let mut big = Oci::new("test/ps5-test", "latest", &[layer(1000)]);
    let text = String::from_utf8(big.manifest.clone()).unwrap().replace("\"size\":1000", "\"size\":5368709120");
    (big.manifest, big.digest) = (text.clone().into_bytes(), sha256(text.as_bytes()));
    serve(&reg, &big, &runtime);
    let (ok, out) = store("vfat", IMAGE);
    assert!(!ok && out.contains("5120 MiB, more than a file on Fat holds (4095 MiB)"), "{out}");
    assert!(out.contains("an exFAT or ext4 file system holds it"));
    assert_eq!(reg.with(|s| s.blobs_asked.len()), 0);
    assert_eq!(fs::read_to_string(images.join("catalog.json")).unwrap(), catalog(Some(&newer), &runtime));

    eprintln!("=== an image without a digest, or one the catalog does not name ===");
    reg.with(|s| s.images = catalog(None, &runtime));
    let (ok, out) = store("vfat", IMAGE);
    assert!(!ok && out.contains(&format!("{IMAGE}: the catalog has no digest for it yet")), "{out}");
    let (ok, out) = store("vfat", "ghcr.io/test/ps5-other:latest");
    assert!(!ok && out.contains("the catalog does not name ghcr.io/test/ps5-other:latest"), "{out}");
    let (ok, out) = store("ntfs", IMAGE);
    assert!(!ok && out.contains("PS5_INSTALL_STORE_FS=ntfs"), "{out}");
    assert_eq!(fs::read_to_string(images.join("catalog.json")).unwrap(), catalog(Some(&newer), &runtime));
}

/// An install whose method checks that its --source is a read-only layout. It makes the root in a file of its own:
/// the partition is the test's root.img, which is no device in the runtime.
fn runtime(w: &Work) -> Vec<u8> {
    let method = "#!/bin/sh\n[ \"$1\" = contract ] && { echo 2; exit 0; }\necho \"method: $*\"\n\
                  [ -f /run/ps5-install/source/index.json ] && ! touch /run/ps5-install/source/x 2>/dev/null &&\n\
                  echo 'method: the layout is there, read-only'\n\
                  mke2fs -q -F -t ext4 -d /tree /tmp/root.img 16M && mkdir -p /target /run/ps5-install &&\n\
                  mount /tmp/root.img /target && echo /target > /run/ps5-install/tree\n";
    fs::create_dir_all(w.p("tree")).unwrap();
    fs::write(w.p("tree/data"), "installed\n").unwrap();
    standin::runtime(w, "rt", method, &["mke2fs", "mkdir", "mount", "touch"], &[], Some("tree"))
}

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
    let w = Work::new("ps5-install-store-root");
    let reg = Registry::start(vec![], None);
    let image = Oci::new("test/ps5-test", "latest", &[layer(2 * MIB)]);
    let rt = Oci::new("test/ps5-install-runtime", "1", &[runtime(&w)]);
    serve(&reg, &image, &rt);
    sized(&w.p("store.img"), 256 << 20);
    cmd(&w.0, "mke2fs", &["-q", "-F", "-t", "ext4", "store.img"]);
    let usb = Loop(cmd(&w.0, "losetup", &["--show", "-f", "store.img"]).trim().to_string());
    let name = usb.0.trim_start_matches("/dev/").to_string();
    let cat = format!("{}/images.json", reg.url);

    eprintln!("=== stored on the USB drive while the registry is there ===");
    let env = [("PS5_REGISTRY", reg.url.as_str()), ("PS5_INSTALL_CATALOG", cat.as_str())];
    let (ok, out) = output(&w, &env, &["store", IMAGE, "--to", &usb.0]);
    assert!(ok, "{out}");
    assert!(!fs::read_to_string("/proc/mounts").unwrap().contains(&usb.0), "unmounted after");

    eprintln!("=== installed with no registry to reach: the image and the runtime from the store ===");
    sized(&w.p("root.img"), 64 << 20);
    let root = w.p("root.img").to_string_lossy().into_owned();
    let offline = [
        ("PS5_REGISTRY", "http://127.0.0.1:1"),
        ("PS5_INSTALL_RUNTIME", "ghcr.io/test/ps5-install-runtime:other"),
        ("PS5_INSTALL_PART", root.as_str()),
        ("PS5_INSTALL_EFI", "none"),
        ("PS5_INSTALL_USB", name.as_str()),
    ];
    let (ok, out) = output(&w, &offline, &["install", IMAGE, "--yes"]);
    assert!(ok, "{out}");
    let from = format!("from the image store on {} (psboot/images/test-latest-{})", usb.0, &image.digest[7..19]);
    assert!(out.contains(&format!("image {IMAGE} {from}")), "{out}");
    assert!(
        out.contains(&format!("installer runtime ghcr.io/test/ps5-install-runtime@{} from the image store", rt.digest))
    );
    assert!(
        out.contains(&format!("method: install --image {IMAGE} --source oci:/run/ps5-install/source --part {root}"))
    );
    assert!(out.contains("method: the layout is there, read-only"), "{out}");
    assert!(out.contains(&format!("from the image store on {}: ", usb.0)) || !out.contains("download:"));
    assert!(out.contains("ps5-install: done"), "{out}");
    assert!(!fs::read_to_string("/proc/mounts").unwrap().contains(&usb.0), "the store unmounted after");
    assert!(!Path::new("/run/ps5-install-runtime").exists());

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
    let auto = [("PS5_INSTALL_CONF", "install.conf"), ("PS5_INSTALL_NET", "lo"), ("PS5_INSTALL_USB", name.as_str())];
    let (ok, out) = output(&w, &auto, &["auto", "LABEL=ps5root"]);
    assert!(!ok && out.contains(&format!("{} holds an image store on {}", usb.0, usb.0)), "{out}");
    assert!(out.contains("erasing the drive would lose it") && !out.contains("partitioning"));
    assert_eq!(blkid(&w, "TYPE", &usb.0), "ext4");
}
