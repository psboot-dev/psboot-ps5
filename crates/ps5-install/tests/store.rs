//! Installs through the PS5's targets, against the stand-in registry and, as root (`cargo test -- --include-ignored`),
//! loop disks: from an image store on an ext4 loop disk standing in for a USB drive with no registry to reach, a bad
//! copy refused, a blank drive with a store not erased, the runtime named by its index's digest; `auto` writing
//! nothing before the image is found; and a loop disk named as psboot's "Install from bootc" names a USB drive. The
//! store itself is psboot-install's tests'.

use psboot_test::standin::*;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_ps5-install");
const IMAGE: &str = "ghcr.io/test/ps5-test:latest";
const OTHER: &str = "ghcr.io/test/ps5-other:latest";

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
    psboot_test::standin::runtime(w, "rt", method, &["mke2fs", "mkdir", "mount", "touch"], &[], Some("tree"))
}

/// One install at a time: each unpacks its runtime in /run/psboot-install-runtime.
static INSTALLING: Mutex<()> = Mutex::new(());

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
    let usb = Loop::new(&w, "store.img");
    let name = usb.0.trim_start_matches("/dev/").to_string();
    let cat = format!("{}/images.json", reg.url);

    eprintln!("=== stored on the USB drive while the registry is there ===");
    let env = [("PSBOOT_REGISTRY", reg.url.as_str()), ("PSBOOT_INSTALL_CATALOG", cat.as_str())];
    let (ok, out) = output(BIN, &w, &env, &["store", IMAGE, "--to", &usb.0]);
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
    let (ok, out) = output(BIN, &w, &offline, &["install", IMAGE, "--yes"]);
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
    let (ok, out) = output(BIN, &w, &offline, &["install", IMAGE, "--yes"]);
    assert!(
        !ok && out.contains(&format!("/blobs/sha256/{layer_hex}: sha256:{layer_hex}: the data's digest is")),
        "{out}"
    );
    assert!(out.contains(&format!("the copy in the image store on {} is bad; store it again", usb.0)));
    assert!(!out.contains("method:"));

    eprintln!("=== the runtime in no store and no registry: refused before anything is written ===");
    let (ok, out) = output(BIN, &w, &env, &["store", IMAGE, "--to", &usb.0]);
    assert!(!ok || out.contains("already"), "{out}");
    changed(&w, &usb.0, |m| {
        let images = m.join("psboot/images");
        fs::remove_dir_all(images.join(format!("test-latest-{}", &image.digest[7..19]))).unwrap();
        fs::remove_file(images.join(format!("runtime-{}/index.json", &rt.digest[7..19]))).unwrap();
    });
    let (ok, out) = output(BIN, &w, &env, &["store", IMAGE, "--to", &usb.0]);
    assert!(ok, "{out}");
    changed(&w, &usb.0, |m| {
        fs::remove_file(m.join(format!("psboot/images/runtime-{}/index.json", &rt.digest[7..19]))).unwrap();
    });
    let (ok, out) = output(BIN, &w, &offline, &["install", IMAGE, "--yes"]);
    assert!(!ok && out.contains("it is in no image store either"), "{out}");
    assert!(out.contains(&format!("image {IMAGE} {from}")), "{out}");
    assert!(!out.contains("method:"));

    eprintln!("=== a blank USB drive with a store is not erased ===");
    fs::write(w.p("install.conf"), format!("image={IMAGE}\ntarget=usb\nusb_size={}\nruntime=x\n", 256u64 << 20))
        .unwrap();
    let auto =
        [("PSBOOT_INSTALL_CONF", "install.conf"), ("PSBOOT_INSTALL_NET", "lo"), ("PSBOOT_INSTALL_USB", name.as_str())];
    let (ok, out) = output(BIN, &w, &auto, &["auto", "LABEL=ps5root"]);
    assert!(!ok && out.contains(&format!("{} holds an image store on {}", usb.0, usb.0)), "{out}");
    assert!(out.contains("erasing the drive would lose it") && !out.contains("partitioning"));
    assert_eq!(blkid(&w, "TYPE", &usb.0), "ext4");

    eprintln!("=== a stored runtime of another method contract: store the image again, it says ===");
    let image2 = Oci::new("test/ps5-test", "latest", &[layer(MIB)]);
    let old = "#!/bin/sh\n[ \"$1\" = contract ] && { echo 1; exit 0; }\nexit 1\n";
    let rt1 = Oci::new(
        "test/psboot-install-runtime",
        "old",
        &[psboot_test::standin::runtime(&w, "rt1", old, &[], &[], None)],
    );
    serve(&reg, &image2, &rt1);
    let (ok, out) = output(BIN, &w, &env, &["store", IMAGE, "--to", &usb.0]);
    assert!(ok, "{out}");
    sized(&w.p("root.img"), 64 << 20);
    let (ok, out) = output(BIN, &w, &offline, &["install", IMAGE, "--yes"]);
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
    let usb = Loop::new(&w, "store.img");
    let name = usb.0.trim_start_matches("/dev/").to_string();
    let cat = format!("{}/images.json", reg.url);
    let env = [("PSBOOT_REGISTRY", reg.url.as_str()), ("PSBOOT_INSTALL_CATALOG", cat.as_str())];
    let (ok, out) = output(BIN, &w, &env, &["store", IMAGE, "--to", &usb.0]);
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
    let (ok, out) = output(BIN, &w, &offline, &["install", IMAGE, "--yes"]);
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
    let (ok, out) = output(BIN, &w, &offline, &["install", IMAGE, "--yes"]);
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
    let usb = Loop::new(&w, "usb.img");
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
        output_of(c)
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

/// The settings psboot's "Install from bootc" writes for a USB drive, by its kernel name and size, followed with the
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
    let usb = Loop::new(&w, "usb.img");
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
        let (code, out) = output_of(c);
        cmd(&w.0, "cmp", &["usb.img", "usb.img.was"]);
        (code, out)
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
