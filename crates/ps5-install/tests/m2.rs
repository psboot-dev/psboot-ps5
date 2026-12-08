//! ps5-install on files: init's GPT against the PS5 kernel's checks, a
//! blank drive refused; install from the stand-in registry, with and without
//! a FAT. Mounts, so: sudo, `cargo test -- --include-ignored`.

use ps5_platform::DEFAULT_CMDLINE;
use ps5_platform::gpt::{self, crc32, le};
use standin::*;
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_ps5-install");
const PS5_TAIL: u64 = 34224;

fn run(w: &Work, env: &[(&str, &str)], args: &[&str]) -> bool {
    let out = Command::new(BIN).args(args).envs(env.iter().copied()).current_dir(&w.0).output().unwrap();
    eprint!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    out.status.success()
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
    let mbr = lba(65536, 1);
    assert_eq!(&mbr[510..512], b"\x55\xaa");
    assert_eq!((mbr[446 + 4], le(&mbr, 446 + 8, 4)), (0xEE, 65537));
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
    assert_eq!(gpt::read_at(&f, gpt::PS5_HEADER_LBA, 512).map(|t| t.len()), Some(2));
    (s, e)
}

fn blkid(w: &Work, tag: &str, img: &str) -> String {
    let out = Command::new("blkid").args(["-o", "value", "-s", tag, img]).current_dir(&w.0).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
#[ignore = "needs root"]
fn m2() {
    let w = Work::new("ps5-install-test");
    let p = |rel: &str| w.p(rel);

    eprintln!("=== init refuses a drive PS5 OS never formatted ===");
    sized(&p("blank.img"), 8 << 30);
    assert!(!run(&w, &[("PS5_INSTALL_DISK", "blank.img")], &["init", "--yes"]));

    eprintln!("=== init ===");
    sized(&p("ssd.img"), 8 << 30);
    let (head, tail) = (random(32 * MIB), random(PS5_TAIL as usize * 512));
    write_at(&p("ssd.img"), 0, &head);
    write_at(&p("ssd.img"), (8 << 30) - tail.len() as u64, &tail);
    assert!(run(&w, &[("PS5_INSTALL_DISK", "ssd.img")], &["init", "--yes"]));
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

    eprintln!("=== install ===");
    // Like disk/make-disk.sh: p2 "ps5boot" 1..4 MiB, p1 "ps5root" from 4 MiB with a BLS entry.
    sized(&p("disk.img"), 69 << 20);
    pipe(&w.0, "sfdisk", &["--quiet", "disk.img"], b"label: gpt\nstart=8192, size=131072, type=linux, name=ps5root\nstart=2048, size=6144, type=uefi, name=ps5boot\n");
    fs::create_dir_all(p("tree/boot/loader.0/entries")).unwrap();
    std::os::unix::fs::symlink("loader.0", p("tree/boot/loader")).unwrap();
    fs::write(
        p("tree/boot/loader.0/entries/ostree-1.conf"),
        "title Test\nversion 1\noptions root=LABEL=ps5root rw console=tty0 ostree=/ostree/boot.1/default/x/0\n",
    )
    .unwrap();
    let data = random(20 * MIB);
    fs::write(p("tree/data"), &data).unwrap();
    // The image's kernel and stage-1, for the FAT partition.
    fs::create_dir_all(p("tree/usr/lib/modules/7.0")).unwrap();
    fs::create_dir_all(p("tree/usr/lib/ps5-boot")).unwrap();
    fs::write(p("tree/usr/lib/modules/7.0/vmlinuz"), "new-kernel\n").unwrap();
    fs::write(p("tree/usr/lib/ps5-boot/stage1.img"), "new-stage1\n").unwrap();
    fs::write(p("tree/usr/lib/ps5-boot/uboot-shim"), "new-shim\n").unwrap();
    fs::write(p("tree/usr/lib/ps5-boot/psboot-stub.efi"), stub()).unwrap();
    cmd(&w.0, "mke2fs", &["-q", "-F", "-t", "ext4", "-L", "ps5root", "-d", "tree", "root.ext4", "64M"]);
    write_at(&p("disk.img"), 4 << 20, &fs::read(p("root.ext4")).unwrap());
    let reg = Registry::start(pipe(&w.0, "zstd", &["-q", "-T0", "-c"], &fs::read(p("disk.img")).unwrap()), None);

    sized(&p("part.img"), 200 << 20);
    fs::create_dir_all(p("efi")).unwrap();
    fs::create_dir_all(p("modules")).unwrap();
    // A FAT from before UEFI: the kernel and stage-1.
    fs::write(p("efi/bzImage"), "old-kernel\n").unwrap();
    fs::write(p("efi/initrd.img"), "old-stage1\n").unwrap();
    // As it was spelled before psboot.root=.
    fs::write(p("efi/cmdline.txt"), "root=LABEL=ps5root rw ps5boot.root=LABEL=other console=tty0\r\n").unwrap();
    fs::write(p("modules/vmlinuz"), "running-kernel\n").unwrap();
    let image = "ghcr.io/test/ps5-test:latest";
    let r = reg.url.as_str();
    let env = |part, efi, modules| {
        vec![
            ("PS5_REGISTRY", r),
            ("PS5_INSTALL_PART", part),
            ("PS5_INSTALL_EFI", efi),
            ("PS5_INSTALL_MODULES", modules),
        ]
    };
    let full = env("part.img", "efi", "modules");

    // The image has no kernel config: the running kernel's.
    fs::write(p("modules/config"), "CONFIG_BLK_DEV_NVME=m\n").unwrap();
    assert!(!run(&w, &full, &["install", image, "--yes"]));
    assert_eq!(fs::read_to_string(p("efi/bzImage")).unwrap(), "old-kernel\n");
    fs::write(p("modules/config"), "CONFIG_BLK_DEV_NVME=y\n").unwrap();
    assert!(run(&w, &full, &["install", image, "--yes"]));
    assert!(!reg.with(|s| s.cut), "the download was not cut");
    assert_eq!(blkid(&w, "LABEL", "part.img"), "ps5root-m2");
    assert_ne!(blkid(&w, "UUID", "part.img"), blkid(&w, "UUID", "root.ext4"));
    let sb = cmd(&w.0, "dumpe2fs", &["-h", "part.img"]);
    let field = |k: &str| -> u64 {
        sb.lines().find_map(|l| l.strip_prefix(k)).unwrap().trim_start_matches(':').trim().parse().unwrap()
    };
    assert_eq!(field("Block count") * field("Block size"), 200 << 20);
    let entry = cmd(&w.0, "debugfs", &["-R", "cat /boot/loader/entries/ostree-1.conf", "part.img"]);
    assert!(
        entry.lines().any(|l| l == "options root=LABEL=ps5root-m2 rw console=tty0 ostree=/ostree/boot.1/default/x/0"),
        "{entry}"
    );
    assert!(pipe(&w.0, "debugfs", &["-R", "cat /data", "part.img"], b"") == data);
    assert_eq!(fs::read_to_string(p("efi/psboot/uboot-shim")).unwrap(), "new-shim\n");
    assert_eq!(fs::read_to_string(p("efi/bzImage")).unwrap(), "old-kernel\n", "left as it was");
    assert_eq!(uki_parts(&w, &p("efi").join(UKI)), ("new-kernel\n".into(), "new-stage1\n".into()));
    assert_eq!(fs::read_to_string(p("efi/initrd.img")).unwrap(), "old-stage1\n", "left as it was");
    assert_eq!(
        fs::read_to_string(p("efi/cmdline.txt")).unwrap(),
        "root=LABEL=ps5root rw console=tty0 psboot.root=LABEL=ps5root-m2\n"
    );

    eprintln!("=== install for stage-1's installer: no FAT partition ===");
    sized(&p("part.img"), 200 << 20);
    let efi = |w: &Work| ["psboot/uboot-shim", UKI, "cmdline.txt"].map(|f| fs::read(w.p(&format!("efi/{f}"))).unwrap());
    let before = efi(&w);
    reg.with(|s| s.cut = true);
    assert!(run(&w, &env("part.img", "none", "/nonexistent"), &["install", image, "--yes", "--label", "ps5games"]));
    assert_eq!(blkid(&w, "LABEL", "part.img"), "ps5games");
    let entry = cmd(&w.0, "debugfs", &["-R", "cat /boot/loader/entries/ostree-1.conf", "part.img"]);
    assert!(entry.contains("options root=LABEL=ps5games rw"), "{entry}");
    assert!(efi(&w) == before);
    assert!(!run(&w, &env("part.img", "none", "/nonexistent"), &["install", image, "--yes", "--label", "a b"]));

    eprintln!("=== the image's kernel config goes before the running kernel's ===");
    fs::write(p("tree/usr/lib/modules/7.0/config"), "CONFIG_BLK_DEV_NVME=m\n").unwrap();
    cmd(&w.0, "mke2fs", &["-q", "-F", "-t", "ext4", "-L", "ps5root", "-d", "tree", "root2.ext4", "64M"]);
    fs::copy(p("disk.img"), p("disk2.img")).unwrap();
    write_at(&p("disk2.img"), 4 << 20, &fs::read(p("root2.ext4")).unwrap());
    let reg2 = Registry::start(pipe(&w.0, "zstd", &["-q", "-T0", "-c"], &fs::read(p("disk2.img")).unwrap()), None);
    let mut full2 = full.clone();
    full2[0].1 = reg2.url.as_str();
    assert!(!run(&w, &full2, &["install", image, "--yes"]));
    assert!(efi(&w) == before);

    eprintln!("=== install refuses an image that does not fit ===");
    sized(&p("small.img"), 32 << 20);
    assert!(!run(&w, &env("small.img", "efi", "modules"), &["install", image, "--yes"]));

    eprintln!("=== a download that does not match leaves no file system ===");
    let digest = reg.with(|s| std::mem::replace(&mut s.digest, format!("sha256:{}", "0".repeat(64))));
    assert!(!run(&w, &env("part.img", "none", "/nonexistent"), &["install", image, "--yes"]));
    assert_eq!(blkid(&w, "TYPE", "part.img"), "");
    reg.with(|s| s.digest = digest);

    eprintln!("=== dry run ===");
    assert!(run(&w, &[("PS5_REGISTRY", r), ("PS5_INSTALL_PART", "/nonexistent")], &["install", image, "--dry-run"]));
}

struct Loop(String);

impl Drop for Loop {
    fn drop(&mut self) {
        let _ = Command::new("losetup").args(["-d", &self.0]).status();
    }
}

#[test]
#[ignore = "needs root"]
fn usb() {
    let w = Work::new("ps5-usb-test");
    let p = |rel: &str| w.p(rel);

    eprintln!("=== a disk image with a deployment, written to a bigger USB drive ===");
    sized(&p("disk.img"), 69 << 20);
    pipe(&w.0, "sfdisk", &["--quiet", "disk.img"], b"label: gpt\nstart=8192, size=131072, type=linux, name=ps5root\nstart=2048, size=6144, type=uefi, name=ps5boot\n");
    let dep = "tree/ostree/deploy/default/deploy/x.0/usr/lib";
    fs::create_dir_all(p(&format!("{dep}/modules/7.0"))).unwrap();
    fs::create_dir_all(p(&format!("{dep}/ps5-boot"))).unwrap();
    fs::write(p(&format!("{dep}/modules/7.0/vmlinuz")), "image-kernel\n").unwrap();
    fs::write(p(&format!("{dep}/ps5-boot/stage1.img")), "image-stage1\n").unwrap();
    fs::write(p(&format!("{dep}/ps5-boot/uboot-shim")), "image-shim\n").unwrap();
    fs::write(p(&format!("{dep}/ps5-boot/psboot-stub.efi")), stub()).unwrap();
    fs::create_dir_all(p("tree/boot/loader/entries")).unwrap();
    fs::write(p("tree/boot/loader/entries/ostree-1.conf"), "title Test\noptions root=LABEL=ps5root rw\n").unwrap();
    cmd(&w.0, "mke2fs", &["-q", "-F", "-t", "ext4", "-L", "ps5root", "-d", "tree", "root.ext4", "64M"]);
    write_at(&p("disk.img"), 4 << 20, &fs::read(p("root.ext4")).unwrap());
    let reg = Registry::start(pipe(&w.0, "zstd", &["-q", "-T0", "-c"], &fs::read(p("disk.img")).unwrap()), None);

    fs::copy(p("disk.img"), p("usb.img")).unwrap();
    File::options().write(true).open(p("usb.img")).unwrap().set_len(300 << 20).unwrap();
    cmd(&w.0, "mkfs.vfat", &["-F", "32", "-n", "boot", "-C", "fat.img", "3072"]);
    write_at(&p("usb.img"), 1 << 20, &fs::read(p("fat.img")).unwrap());
    // What the payload does before handing over to Linux.
    let mut emptied = ps5_platform::root::PENDING.to_vec();
    emptied.resize(MIB, 0);
    write_at(&p("usb.img"), 4 << 20, &emptied);
    let dev = Loop(cmd(&w.0, "losetup", &["-P", "--show", "-f", "usb.img"]).trim().to_string());
    let (root, fat) = (format!("{}p1", dev.0), format!("{}p2", dev.0));
    assert!(until(10, || Path::new(&root).exists()));

    fs::write(p("install.conf"), "image=ghcr.io/test/ps5-test:latest\ntarget=usb\nlabel=ps5usb\n").unwrap();
    let env = [("PS5_REGISTRY", reg.url.as_str()), ("PS5_INSTALL_CONF", "install.conf"), ("PS5_INSTALL_NET", "lo")];
    let installed = run(&w, &env, &["auto", "LABEL=ps5usb"]);
    let _ = Command::new("pkill").args(["-f", "ps5-install serve-log"]).status();
    assert!(installed);
    assert_eq!((blkid(&w, "TYPE", &root), blkid(&w, "LABEL", &root)), ("ext4".into(), "ps5usb".into()));
    cmd(&w.0, "sfdisk", &["--verify", &dev.0]);
    let size: u64 =
        fs::read_to_string(format!("/sys/class/block/{}/size", &root[5..])).unwrap().trim().parse().unwrap();
    assert!(size * 512 > 290 << 20, "p1 is {size} sectors");
    let fat_file = |f: &str| cmd(&w.0, "mtype", &["-i", &fat, &format!("::{f}")]);
    assert_eq!(fat_file("psboot/uboot-shim"), "image-shim\n");
    cmd(&w.0, "mcopy", &["-i", &fat, &format!("::{UKI}"), "uki.efi"]);
    assert_eq!(uki_parts(&w, &p("uki.efi")), ("image-kernel\n".into(), "image-stage1\n".into()));
    // Stage-1 looks for LABEL=ps5root unless cmdline.txt says otherwise.
    assert_eq!(fat_file("cmdline.txt"), format!("{DEFAULT_CMDLINE} psboot.root=LABEL=ps5usb\n"));

    eprintln!("=== a finished install is left alone ===");
    assert!(!run(&w, &env, &["auto", "LABEL=ps5usb"]));
    assert!(!run(&w, &env, &["auto", "LABEL=ps5root"]));
}

#[test]
fn boot_files() {
    let w = Work::new("ps5-boot-files-test");
    let p = |rel: &str| w.p(rel);
    let (kernel, stage1) = (random(3000), random(5000));
    fs::create_dir_all(p("fat")).unwrap();
    fs::create_dir_all(p("lib")).unwrap();
    fs::write(p("vmlinuz"), &kernel).unwrap();
    fs::write(p("lib/stage1.img"), &stage1).unwrap();
    let args = ["boot-files", "fat", "vmlinuz", "lib/stage1.img"];
    eprintln!("=== an image from before UEFI, without U-Boot: nothing the loader could start ===");
    assert!(!run(&w, &[], &args));
    assert!(fs::read_dir(p("fat")).unwrap().next().is_none());

    eprintln!("=== U-Boot, and a UKI of the kernel and stage-1 on psboot-stub ===");
    fs::write(p("lib/uboot-shim"), "shim").unwrap();
    fs::write(p("lib/psboot-stub.efi"), stub()).unwrap();
    // From an earlier layout: the loader starts the UKI, whatever this is.
    fs::write(p("fat/initrd.img"), "stale").unwrap();
    assert!(run(&w, &[], &args));
    assert_eq!(fs::read(p("fat/psboot/uboot-shim")).unwrap(), b"shim");
    let (k, r) = psboot_core::uki::split(&p("fat/EFI/BOOT/BOOTX64.EFI"), &p("split")).unwrap();
    assert_eq!((fs::read(k).unwrap(), fs::read(r).unwrap()), (kernel, stage1));
    assert!(!p("fat/EFI/BOOT/BOOTX64.EFI.new").exists());
    assert_eq!(fs::read(p("fat/initrd.img")).unwrap(), b"stale");

    eprintln!("=== the same files again: nothing written ===");
    let mtime = |f: &str| fs::metadata(p(f)).unwrap().modified().unwrap();
    let before = (mtime("fat/psboot/uboot-shim"), mtime("fat/EFI/BOOT/BOOTX64.EFI"));
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(run(&w, &[], &args));
    assert_eq!((mtime("fat/psboot/uboot-shim"), mtime("fat/EFI/BOOT/BOOTX64.EFI")), before);

    eprintln!("=== an update, only over the files the old kernel and stage-1 made ===");
    fs::create_dir_all(p("new")).unwrap();
    fs::write(p("new/vmlinuz"), random(3100)).unwrap();
    fs::write(p("new/stage1.img"), random(5100)).unwrap();
    fs::write(p("new/uboot-shim"), "shim2").unwrap();
    fs::write(p("new/psboot-stub.efi"), stub()).unwrap();
    let update = ["boot-files", "fat", "new/vmlinuz", "new/stage1.img", "vmlinuz", "lib/stage1.img"];
    fs::write(p("fat/psboot/uboot-shim"), "by hand").unwrap();
    assert!(run(&w, &[], &update));
    assert_eq!(fs::read(p("fat/psboot/uboot-shim")).unwrap(), b"by hand");
    assert!(run(&w, &[], &args));
    assert!(run(&w, &[], &update));
    assert_eq!(fs::read(p("fat/psboot/uboot-shim")).unwrap(), b"shim2");

    eprintln!("=== an update cut short after the UKI is finished by the next ===");
    let new_uki = fs::read(p("fat/EFI/BOOT/BOOTX64.EFI")).unwrap();
    assert!(run(&w, &[], &args));
    fs::write(p("fat/EFI/BOOT/BOOTX64.EFI"), &new_uki).unwrap();
    assert!(run(&w, &[], &update));
    assert_eq!(fs::read(p("fat/psboot/uboot-shim")).unwrap(), b"shim2");

    eprintln!("=== already the new files: the old kernel and stage-1 are not needed ===");
    fs::remove_file(p("lib/stage1.img")).unwrap();
    assert!(run(&w, &[], &update));

    eprintln!("=== the old deployment from before UEFI: it made none of these, so they stay ===");
    fs::write(p("lib/stage1.img"), "old").unwrap();
    fs::remove_file(p("lib/uboot-shim")).unwrap();
    fs::write(p("fat/psboot/uboot-shim"), "by hand").unwrap();
    assert!(run(&w, &[], &update), "left alone is no failure");
    assert_eq!(fs::read(p("fat/psboot/uboot-shim")).unwrap(), b"by hand");
    assert_eq!(fs::read(p("fat/initrd.img")).unwrap(), b"stale");
}

const UKI: &str = "EFI/BOOT/BOOTX64.EFI";

/// The kernel and stage-1 a UKI holds.
fn uki_parts(w: &Work, uki: &Path) -> (String, String) {
    let (k, r) = psboot_core::uki::split(uki, &w.p("split")).unwrap();
    (fs::read_to_string(k).unwrap(), fs::read_to_string(r).unwrap())
}

/// A PE32+ EFI application with no sections and room for more.
fn stub() -> Vec<u8> {
    let mut b = vec![0u8; 0x400];
    b[..2].copy_from_slice(b"MZ");
    b[0x3c] = 0x40;
    b[0x40..0x44].copy_from_slice(b"PE\0\0");
    b[0x54] = 0xf0;
    b[0x58..0x5a].copy_from_slice(&[0x0b, 2]);
    for (o, v) in [(32, 0x1000u32), (36, 0x200), (56, 0x1000), (60, 0x400)] {
        b[0x58 + o..0x5c + o].copy_from_slice(&v.to_le_bytes());
    }
    b
}
