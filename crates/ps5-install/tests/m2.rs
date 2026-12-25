//! ps5-install on files: init's GPT against the PS5 kernel's checks, a
//! blank drive refused; install through a stand-in runtime from the
//! stand-in registry, with and without a FAT; a blank USB drive picked by its
//! size, partitioned and installed. Mounts, so: sudo,
//! `cargo test -- --include-ignored`.

mod ssd;

use ps5_install::m2;
use ps5_platform::DEFAULT_CMDLINE;
use ps5_platform::gpt::{self, Entry, PS5_HEADER_LBA, PS5_MBR_LBA, PS5_TAIL, Place, crc32, le};
use psboot_test::standin::*;
use ssd::Ssd;
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_ps5-install");

/// One install at a time: they share /run/psboot-install-runtime.
static INSTALLING: Mutex<()> = Mutex::new(());

fn run(w: &Work, env: &[(&str, &str)], args: &[&str]) -> bool {
    output(BIN, w, env, args).0
}

/// block/partitions/efi.c's checks with the PS5 patch, for nvme; partition 1's first and last LBA.
fn check_gpt(img: &Path) -> (u64, u64) {
    let f = fs::File::open(img).unwrap();
    let lba = |n: u64, count: u64| {
        let mut v = vec![0; 512 * count as usize];
        f.read_exact_at(&mut v, n * 512).unwrap();
        v
    };
    let last = f.metadata().unwrap().len() / 512 - 1 - PS5_TAIL;
    let mbr = lba(PS5_MBR_LBA, 1);
    assert_eq!(&mbr[510..512], b"\x55\xaa");
    assert_eq!((mbr[446 + 4], le(&mbr, 446 + 8, 4)), (0xEE, PS5_HEADER_LBA));
    let header = |n: u64| {
        let h = lba(n, 1);
        assert_eq!((&h[..8], le(&h, 12, 4)), (&b"EFI PART"[..], 92));
        let mut z = h[..92].to_vec();
        z[16..20].fill(0);
        assert_eq!(crc32(&z) as u64, le(&h, 16, 4), "header crc");
        let (my, alt, first, lastu) = (le(&h, 24, 8), le(&h, 32, 8), le(&h, 40, 8), le(&h, 48, 8));
        let (elba, num, esize, ecrc) = (le(&h, 72, 8), le(&h, 80, 4), le(&h, 84, 4), le(&h, 88, 4));
        assert!(my == n && esize == 128);
        assert!(first <= last && lastu <= last && first <= lastu);
        let entries = lba(elba, num * esize / 512);
        assert_eq!(crc32(&entries) as u64, ecrc, "entries crc");
        (alt, first, lastu, entries)
    };
    let (alt, first, lastu, entries) = header(65537);
    assert_eq!(alt, last);
    let (alt2, _, _, entries2) = header(last);
    assert!(alt2 == 65537 && entries2 == entries);
    let (s, e) = (le(&entries, 32, 8), le(&entries, 40, 8));
    let name: Vec<u16> =
        entries[56..128].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    // Root (x86-64): 4f68bce3-e8cd-4db1-96e7-fbcaf984b709.
    assert_eq!(
        entries[..16],
        [0xe3, 0xbc, 0x68, 0x4f, 0xcd, 0xe8, 0xb1, 0x4d, 0x96, 0xe7, 0xfb, 0xca, 0xf9, 0x84, 0xb7, 0x09]
    );
    assert_eq!(String::from_utf16(&name).unwrap(), "ps5root-m2");
    assert!(s % 2048 == 0 && (e + 1) % 2048 == 0 && first <= s && s < e && e <= lastu);
    // Then the ESP, 1 GiB, up to the end.
    let (s2, e2) = (le(&entries, 128 + 32, 8), le(&entries, 128 + 40, 8));
    assert_eq!(
        entries[128..144],
        [0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b]
    );
    assert!(s2 == e + 1 && e2 - s2 + 1 == 2048 * 1024 && (e2 + 1) % 2048 == 0 && e2 <= lastu && lastu - e2 < 2048);
    assert!(entries[256..].iter().all(|&b| b == 0));
    // What stage-1's PS5 plugin reads.
    assert_eq!(gpt::read_at(&f, PS5_HEADER_LBA, 512).map(|t| t.len()), Some(2));
    (s, e)
}

#[test]
#[ignore = "needs root"]
fn m2() {
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    let w = Work::new("ps5-install-test");
    let p = |rel: &str| w.p(rel);

    eprintln!("=== init refuses a drive PS5 OS never formatted ===");
    sized(&p("blank.img"), 8 << 30);
    assert!(!run(&w, &[("PSBOOT_INSTALL_DISK", "blank.img")], &["init", "--yes"]));

    eprintln!("=== init ===");
    sized(&p("ssd.img"), 8 << 30);
    let (head, tail) = (random(32 * MIB), random(PS5_TAIL as usize * 512));
    write_at(&p("ssd.img"), 0, &head);
    write_at(&p("ssd.img"), (8 << 30) - tail.len() as u64, &tail);
    assert!(run(&w, &[("PSBOOT_INSTALL_DISK", "ssd.img")], &["init", "--yes"]));
    let ssd = fs::File::open(p("ssd.img")).unwrap();
    let mut b = vec![0; head.len()];
    ssd.read_exact_at(&mut b, 0).unwrap();
    assert!(b == head);
    let mut b = vec![0; tail.len()];
    ssd.read_exact_at(&mut b, (8 << 30) - tail.len() as u64).unwrap();
    assert!(b == tail);
    eprintln!("partition 1: {:?}", check_gpt(&p("ssd.img")));
    // Stage-1 reads it at LBA 65537: a root partition named ps5root-m2.
    let t = ps5_platform::gpt::table(&p("ssd.img"), 512);
    assert_eq!(
        (t.len(), t[0].n, t[0].kind.as_str(), t[0].name.as_str()),
        (2, 1, ps5_platform::gpt::ROOT_X86_64, "ps5root-m2")
    );
    assert_eq!((t[1].n, t[1].kind.as_str(), t[1].name.as_str()), (2, ps5_platform::gpt::ESP, "ps5esp-m2"));

    eprintln!("=== install: ext4 on ostree too through the runtime's method ===");
    // The image: a tree with its psboot, for the FAT partition, which the stand-in method copies into the root.
    let data = random(20 * MIB);
    fs::create_dir_all(p("tree/usr/lib/psboot")).unwrap();
    fs::write(p("tree/data"), &data).unwrap();
    fs::write(p("tree/usr/lib/psboot/psboot.efi"), "new-psboot\n").unwrap();
    fs::write(p("tree/usr/lib/psboot/uboot-shim"), "new-shim\n").unwrap();
    let reg = Registry::start(runtime(&w), None);
    sized(&p("part.img"), 200 << 20);
    pipe(&w.0, "sfdisk", &["--quiet", "part.img"], b"label: gpt\ntype=linux, name=ps5root-m2\n");
    let dev = Loop::partitioned(&w, "part.img");
    let part = dev.part(1);
    fs::create_dir_all(p("efi")).unwrap();
    // A FAT from before UEFI: the kernel and stage-1.
    fs::write(p("efi/bzImage"), "old-kernel\n").unwrap();
    fs::write(p("efi/initrd.img"), "old-stage1\n").unwrap();
    fs::write(p("efi/cmdline.txt"), "root=LABEL=ps5root rw psboot.root=LABEL=other console=tty0\r\n").unwrap();
    let image = "ghcr.io/test/ps5-test:latest";
    let r = reg.url.as_str();
    let env = |efi| {
        vec![
            ("PSBOOT_REGISTRY", r),
            ("PSBOOT_INSTALL_RUNTIME", RUNTIME),
            ("PSBOOT_INSTALL_PART", part.as_str()),
            ("PSBOOT_INSTALL_EFI", efi),
        ]
    };
    let (ok, out) = output(BIN, &w, &env("efi"), &["install", image, "--yes"]);
    assert!(ok);
    let args =
        format!("method: install --image {image} --part {part} --filesystem ext4 --backend ostree --label ps5root-m2");
    assert!(out.lines().any(|l| l == args), "{args}");
    assert!(!reg.with(|s| s.cut), "the download was not cut");
    assert_eq!(blkid(&w, "LABEL", &part), "ps5root-m2");
    assert!(pipe(&w.0, "debugfs", &["-R", "cat /data", &part], b"") == data);
    assert_eq!(fs::read_to_string(p("efi/psboot/uboot-shim")).unwrap(), "new-shim\n");
    assert_eq!(fs::read_to_string(p("efi/bzImage")).unwrap(), "old-kernel\n", "left as it was");
    assert_eq!(fs::read_to_string(p("efi").join(UKI)).unwrap(), "new-psboot\n");
    assert_eq!(fs::read_to_string(p("efi/initrd.img")).unwrap(), "old-stage1\n", "left as it was");
    assert_eq!(
        fs::read_to_string(p("efi/cmdline.txt")).unwrap(),
        "root=LABEL=ps5root rw console=tty0 psboot.root=LABEL=ps5root-m2\n"
    );
    assert!(!Path::new("/run/psboot-install-runtime").exists());

    eprintln!("=== install for stage-1's installer: no FAT partition ===");
    let efi = |w: &Work| ["psboot/uboot-shim", UKI, "cmdline.txt"].map(|f| fs::read(w.p(&format!("efi/{f}"))).unwrap());
    let before = efi(&w);
    assert!(run(&w, &env("none"), &["install", image, "--yes", "--label", "ps5games"]));
    assert_eq!(blkid(&w, "LABEL", &part), "ps5games");
    assert!(efi(&w) == before);
    assert!(!run(&w, &env("none"), &["install", image, "--yes", "--label", "a b"]));

    eprintln!("=== a runtime that does not match its digest: nothing run, the root as it was ===");
    let digest = reg.with(|s| std::mem::replace(&mut s.digest, format!("sha256:{}", "0".repeat(64))));
    assert!(!run(&w, &env("none"), &["install", image, "--yes"]));
    assert_eq!(blkid(&w, "LABEL", &part), "ps5games");
    reg.with(|s| s.digest = digest);

    eprintln!("=== dry run ===");
    let dry = [("PSBOOT_REGISTRY", r), ("PSBOOT_INSTALL_RUNTIME", RUNTIME), ("PSBOOT_INSTALL_PART", "/nonexistent")];
    assert!(run(&w, &dry, &["install", image, "--dry-run"]));
    assert!(!run(&w, &dry[..1], &["install", image, "--dry-run"]), "no runtime");
}

const UKI: &str = "EFI/BOOT/BOOTX64.EFI";
const RUNTIME: &str = "ghcr.io/test/psboot-install-runtime:1";

/// A runtime whose method makes ext4 on the root of the tree in the test's tree/, mounted on /target, as the image
/// list's method installs an image.
fn runtime(w: &Work) -> Vec<u8> {
    let method = "#!/bin/sh\n[ \"$1\" = contract ] && { echo 3; exit 0; }\necho \"method: $*\"\n\
                  while [ $# -gt 0 ]; do [ \"$1\" = --part ] && part=\"$2\"; shift; done\n\
                  mke2fs -q -F -t ext4 -d /tree \"$part\" && mkdir -p /target /run/psboot-install &&\n\
                  mount \"$part\" /target && echo /target > /run/psboot-install/tree\n";
    psboot_test::standin::runtime(w, "rt", method, &["mke2fs", "mkdir", "mount"], &[], Some("tree"))
}

/// The blank USB drive the payload names by its size: partitioned, installed through the runtime's method, its
/// FAT with the image's psboot. Not one of another size, nor one of two of that size; a finished install is left
/// alone. Then the payload's mark on its root: installed again, found by the partition's name.
#[test]
#[ignore = "needs root"]
fn usb() {
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    let w = Work::new("ps5-usb-test");
    let p = |rel: &str| w.p(rel);
    let dep = "tree/ostree/deploy/default/deploy/x.0/usr/lib";
    fs::create_dir_all(p(&format!("{dep}/psboot"))).unwrap();
    fs::create_dir_all(p("tree/ostree/deploy/default/deploy/x.0/etc")).unwrap();
    fs::write(p(&format!("{dep}/psboot/psboot.efi")), "image-psboot\n").unwrap();
    fs::write(p(&format!("{dep}/psboot/uboot-shim")), "image-shim\n").unwrap();
    let reg = Registry::start(runtime(&w), None);
    let size: u64 = (6 << 30) + (7 << 20);
    sized(&p("usb.img"), size);
    sized(&p("other.img"), size);
    let (usb, other) = (Loop::partitioned(&w, "usb.img"), Loop::partitioned(&w, "other.img"));
    let name = |l: &Loop| l.0.trim_start_matches("/dev/").to_string();
    let blank = |file: &str| {
        let f = File::open(p(file)).unwrap();
        let mut b = vec![0; 2 * MIB];
        [0, 500 << 20, size - 2 * MIB as u64].iter().all(|&at| {
            f.read_exact_at(&mut b, at).unwrap();
            b.iter().all(|&c| c == 0)
        })
    };
    let conf = |size: u64| {
        let c = format!(
            "image=ghcr.io/test/ps5-test:latest\ntarget=usb\nusb_size={size}\nlabel=ps5usb\nruntime={RUNTIME}\n"
        );
        fs::write(p("install.conf"), c).unwrap();
    };
    let r = reg.url.as_str();
    let auto = |usb_disks: &str, root: &str| {
        let env = [
            ("PSBOOT_REGISTRY", r),
            ("PSBOOT_INSTALL_CONF", "install.conf"),
            ("PSBOOT_INSTALL_NET", "lo"),
            ("PSBOOT_INSTALL_USB", usb_disks),
        ];
        output(BIN, &w, &env, &["auto", root])
    };

    eprintln!("=== no USB drive of the size named, and two of it: refused, nothing written ===");
    conf(size + 512);
    let (ok, out) = auto(&name(&usb), "LABEL=ps5usb");
    assert!(!ok && out.contains(&format!("no USB drive of {} bytes", size + 512)), "{out}");
    conf(size);
    let (ok, out) = auto(&format!("{},{}", name(&usb), name(&other)), "LABEL=ps5usb");
    assert!(!ok && out.contains(&format!("2 USB drives of {size} bytes")), "{out}");
    assert!(blank("usb.img") && blank("other.img"));

    eprintln!("=== the blank USB drive: partitioned and installed ===");
    let (ok, out) = auto(&name(&usb), "LABEL=ps5usb");
    assert!(ok, "{out}");
    assert!(out.contains("method: install --image ghcr.io/test/ps5-test:latest --part "), "{out}");
    assert!(blank("other.img"));
    let (root, fat) = (usb.part(1), usb.part(2));
    cmd(&w.0, "sfdisk", &["--verify", &usb.0]);
    let dump = cmd(&w.0, "sfdisk", &["--dump", &usb.0]);
    assert!(
        dump.lines().any(|l| l.starts_with(&format!("{root} : start=     1024000,")) && l.contains("name=\"ps5root\"")),
        "{dump}"
    );
    assert!(
        dump.lines().any(|l| l.starts_with(&format!("{fat} : start=        2048, size=     1021952,"))
            && l.contains("name=\"ps5boot\"")),
        "{dump}"
    );
    assert_eq!((blkid(&w, "TYPE", &root), blkid(&w, "LABEL", &root)), ("ext4".into(), "ps5usb".into()));
    assert_eq!(blkid(&w, "TYPE", &fat), "vfat");
    let sectors: u64 =
        fs::read_to_string(format!("/sys/class/block/{}/size", &root[5..])).unwrap().trim().parse().unwrap();
    assert!(sectors * 512 > size - (502 << 20), "the root takes the rest of the drive: {sectors} sectors");
    let fat_file = |f: &str| cmd(&w.0, "mtype", &["-i", &fat, &format!("::{f}")]);
    assert_eq!(fat_file("psboot/uboot-shim"), "image-shim\n");
    assert_eq!(fat_file(UKI), "image-psboot\n");
    // Stage-1 looks for LABEL=ps5root unless cmdline.txt says otherwise.
    assert_eq!(fat_file("cmdline.txt"), format!("{DEFAULT_CMDLINE} psboot.root=LABEL=ps5usb\n"));

    eprintln!("=== a finished install is left alone ===");
    let (ok, out) = auto(&name(&usb), "LABEL=ps5usb");
    assert!(!ok && out.contains("has a ext4 file system labelled 'ps5usb'; not touching it"), "{out}");
    assert!(!auto(&name(&usb), "LABEL=ps5root").0);

    eprintln!("=== the payload's mark on the root: found by its name, installed again ===");
    let mut emptied = ps5_platform::root::PENDING.to_vec();
    emptied.resize(MIB, 0);
    write_at(Path::new(&root), 0, &emptied);
    fs::write(p("install.conf"), format!("image=ghcr.io/test/ps5-test:latest\ntarget=usb\nruntime={RUNTIME}\n"))
        .unwrap();
    let (ok, out) = auto("", "LABEL=ps5root");
    assert!(ok, "{out}");
    assert_eq!(blkid(&w, "LABEL", &root), "ps5root");
}

/// `auto` with target=m2 on an SSD PS5 OS formatted, without Linux: erased after the countdown, PS5 OS's own sectors
/// kept, installed. With Linux on it then, it is not erased again.
#[test]
#[ignore = "needs root"]
fn m2_erased_by_auto() {
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    let w = Work::new("ps5-install-m2-auto");
    let p = |rel: &str| w.p(rel);
    // A method that installs into a file of its own: the root.img the installer names is not in its chroot.
    let method = "#!/bin/sh\n[ \"$1\" = contract ] && { echo 3; exit 0; }\necho \"method: $*\"\n\
                  mke2fs -q -F -t ext4 -d /tree /root.img 16M && mkdir -p /target /run/psboot-install &&\n\
                  mount /root.img /target && echo /target > /run/psboot-install/tree\n";
    fs::create_dir_all(p("tree")).unwrap();
    fs::write(p("tree/data"), "installed\n").unwrap();
    let rt = psboot_test::standin::runtime(&w, "rt", method, &["mke2fs", "mkdir", "mount"], &[], Some("tree"));
    let reg = Registry::start(rt, None);
    sized(&p("ssd.img"), 8 << 30);
    let (head, tail) = (random(32 * MIB), random(PS5_TAIL as usize * 512));
    write_at(&p("ssd.img"), 0, &head);
    write_at(&p("ssd.img"), (8 << 30) - tail.len() as u64, &tail);
    sized(&p("root.img"), 64 << 20);
    let root = p("root.img").to_string_lossy().into_owned();
    let image = "ghcr.io/test/ps5-test:latest";
    fs::write(p("install.conf"), format!("image={image}\ntarget=m2\nruntime={RUNTIME}\n")).unwrap();
    let env = [
        ("PSBOOT_REGISTRY", reg.url.as_str()),
        ("PSBOOT_INSTALL_CONF", "install.conf"),
        ("PSBOOT_INSTALL_NET", "lo"),
        ("PSBOOT_INSTALL_DISK", "ssd.img"),
        ("PSBOOT_INSTALL_PART", root.as_str()),
        ("PSBOOT_INSTALL_EFI", "none"),
    ];
    let (ok, out) = output(BIN, &w, &env, &["auto", "LABEL=ps5root-m2"]);
    assert!(ok, "{out}");
    assert!(out.contains(&format!("It will be ERASED for {image}")), "{out}");
    for left in [30, 25, 20, 15, 10, 5] {
        assert!(out.contains(&format!("erasing in {left} s;")), "{out}");
    }
    eprintln!("partition 1: {:?}", check_gpt(&p("ssd.img")));
    let ssd = File::open(p("ssd.img")).unwrap();
    let (mut h, mut t) = (vec![0; head.len()], vec![0; tail.len()]);
    ssd.read_exact_at(&mut h, 0).unwrap();
    ssd.read_exact_at(&mut t, (8 << 30) - tail.len() as u64).unwrap();
    assert!(h == head && t == tail, "PS5 OS's sectors kept");

    eprintln!("=== Linux on it now: not erased again ===");
    let (ok, out) = output(BIN, &w, &env, &["auto", "LABEL=ps5root-m2"]);
    assert!(!ok && out.contains("has a Linux partition") && !out.contains("ERASED"), "{out}");
}

fn write_ssd_table(img: &Path, table: &[Entry]) {
    let f = File::options().read(true).write(true).open(img).unwrap();
    m2::write_table(&f, Place::whole(SSD / 512), table, &m2::guid().unwrap()).unwrap();
}

/// The size of the SSD's image.
const SSD: u64 = 8 << 30;

/// `partition --erase`: a table with only the ESP, and a FAT on that; refused on another drive and with Linux on the
/// SSD. The kernel has no partitions of an image file, so the command fails once that is done.
#[test]
#[ignore = "needs root"]
fn partition_erases() {
    let w = Work::new("ps5-install-partition");
    let ssd = w.p("ssd.img");
    let (path, esp) = (ssd.to_string_lossy().into_owned(), format!("{}2", ssd.display()));
    sized(&ssd, SSD);
    sized(Path::new(&esp), 64 << 20);
    let (head, tail) = (random(32 * MIB), random(PS5_TAIL as usize * 512));
    write_at(&ssd, 0, &head);
    write_at(&ssd, SSD - tail.len() as u64, &tail);
    let env = [("PSBOOT_INSTALL_DISK", path.as_str())];
    let erase = |drive: &str| output(BIN, &w, &env, &["partition", drive, "--erase", "--", "true"]);

    let (ok, out) = erase("sda");
    assert!(!ok && out.contains("sda is not the M.2 SSD; not changing it"), "{out}");
    assert!(gpt::table(&ssd, 512).is_empty());

    erase(&path);
    let table = gpt::table(&ssd, 512);
    let got: Vec<_> = table.iter().map(|e| (e.n, e.name.as_str(), e.first_lba, e.last_lba)).collect();
    assert_eq!(got, [(2, "ps5esp-m2", 14_645_248, 16_742_399)]);
    assert_eq!(blkid(&w, "TYPE", &esp), "vfat");
    let f = File::open(&ssd).unwrap();
    let (mut h, mut t) = (vec![0; head.len()], vec![0; tail.len()]);
    f.read_exact_at(&mut h, 0).unwrap();
    f.read_exact_at(&mut t, SSD - tail.len() as u64).unwrap();
    assert!(h == head && t == tail, "PS5 OS's sectors kept");

    let table = m2::parts(Place::whole(SSD / 512), true).unwrap();
    write_ssd_table(&ssd, &table);
    let (ok, out) = erase(&path);
    assert!(!ok && out.contains("has a Linux partition now; not erasing it"), "{out}");
    assert_eq!(gpt::table(&ssd, 512), table);
}

/// `auto` with target=part: the partition of the SSD that the settings name gets the system and its name, the others
/// stay, and the ESP gets the image's psboot with the root's label. Not on another drive.
#[test]
#[ignore = "needs root"]
fn a_chosen_partition() {
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    let w = Work::new("ps5-install-part");
    let p = |rel: &str| w.p(rel);
    fs::create_dir_all(p("tree/usr/lib/psboot")).unwrap();
    fs::write(p("tree/usr/lib/psboot/psboot.efi"), "image-psboot\n").unwrap();
    fs::write(p("tree/usr/lib/psboot/uboot-shim"), "image-shim\n").unwrap();
    let reg = Registry::start(runtime(&w), None);
    sized(&p("ssd.img"), SSD);
    sized(&p("other.img"), SSD);
    let root = |n, first_lba, name: &str| Entry {
        n,
        kind: gpt::ROOT_X86_64.into(),
        uuid: m2::guid().unwrap(),
        name: name.into(),
        first_lba,
        last_lba: first_lba + (1 << 20) - 1,
        attrs: 0,
    };
    let mut table = m2::parts(Place::whole(SSD / 512), false).unwrap();
    table.extend([root(3, 1 << 20, "first"), root(4, 4 << 20, "second")]);
    write_ssd_table(&p("ssd.img"), &table);
    let (ssd, other) = (Ssd::new(&w, "ssd.img"), Loop::new(&w, "other.img"));
    let ssd = &ssd.0;
    let lbas: Vec<_> = table.iter().map(|e| (e.n, e.first_lba, e.last_lba)).collect();
    psboot_install::kernel_parts(&ssd.0, 512, &lbas).unwrap();
    // ext4 in place of the FAT, which not every kernel that runs this mounts.
    let (esp, kept, part) = (ssd.part(2), ssd.part(3), ssd.part(4));
    cmd(&w.0, "mke2fs", &["-q", "-t", "ext4", &esp]);
    cmd(&w.0, "mke2fs", &["-q", "-t", "ext4", "-L", "kept", &kept]);
    let auto = |drive: &Loop| {
        let conf = format!(
            "image=ghcr.io/test/ps5-test:latest\ntarget=part\ndrive={}\ndrive_size={SSD}\nroot_part={}\nlabel=games\n\
             runtime={RUNTIME}\n",
            &drive.0[5..],
            table[2].uuid
        );
        fs::write(p("install.conf"), conf).unwrap();
        let env = [
            ("PSBOOT_REGISTRY", reg.url.as_str()),
            ("PSBOOT_INSTALL_CONF", "install.conf"),
            ("PSBOOT_INSTALL_NET", "lo"),
            ("PSBOOT_INSTALL_DISK", ssd.0.as_str()),
        ];
        output(BIN, &w, &env, &["auto", "LABEL=games"])
    };

    let (ok, out) = auto(&other);
    assert!(!ok && out.contains("is not the M.2 SSD; not changing it"), "{out}");
    assert_eq!(gpt::table(Path::new(&ssd.0), 512), table);

    let (ok, out) = auto(ssd);
    assert!(ok, "{out}");
    assert_eq!((blkid(&w, "LABEL", &part), blkid(&w, "LABEL", &kept)), ("games".into(), "kept".into()));
    let mut want = table.clone();
    (want[2].name, want[2].attrs) = ("psboot:games".into(), gpt::NO_AUTO);
    assert_eq!(gpt::table(Path::new(&ssd.0), 512), want);
    let on_esp = |f: &str| cmd(&w.0, "debugfs", &["-R", &format!("cat /{f}"), &esp]);
    assert_eq!((on_esp(UKI), on_esp("psboot/uboot-shim")), ("image-psboot\n".into(), "image-shim\n".into()));
    assert_eq!(on_esp("cmdline.txt"), format!("{DEFAULT_CMDLINE} psboot.root=LABEL=games\n"));
}

#[test]
fn pinned_image() {
    let w = Work::new("ps5-install-pinned");
    let reg = Registry::start(random(MIB), None);
    let env = [
        ("PSBOOT_REGISTRY", reg.url.as_str()),
        ("PSBOOT_INSTALL_RUNTIME", RUNTIME),
        ("PSBOOT_INSTALL_PART", "/nonexistent"),
    ];
    let dry = |digest: &str| run(&w, &env, &["install", &format!("ghcr.io/o/ps5-x:latest@{digest}"), "--dry-run"]);
    assert!(dry(&reg.with(|s| sha256(&s.manifest()))));
    assert!(!dry(&format!("sha256:{}", "1".repeat(64))), "a manifest that is not the digest's");
}
