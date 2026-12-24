//! The payload on a Linux host against the stand-in registry, with PSBOOT_FS as the PS5's file system:
//! a PS5 of its own and a free port for each scenario. GHCR_BOOT=<psboot-ps5 tag> also gets real boot files
//! from ghcr.io.

use psboot_test::standin::*;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, SystemTime};

/// A running payload, its output in `log`.
struct Payload {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Drop for Payload {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            eprintln!("{}", self.log());
        }
    }
}

/// The port in the payload's first line: `psboot <version> at http://<ip>:<port>/`.
fn port_in(log: &str) -> Option<u16> {
    let url = log.lines().find_map(|l| l.split_once(" at http://"))?.1;
    url.split('/').next()?.rsplit_once(':')?.1.parse().ok()
}

impl Payload {
    /// Once it serves its page.
    fn up(mut self) -> Payload {
        assert!(
            until(10, || port_in(&self.log()).map(|port| self.port = port).is_some()),
            "the payload did not come up"
        );
        assert!(until(10, || self.get("status").is_ok()), "no status");
        self
    }

    fn exited(&mut self) -> bool {
        self.child.try_wait().unwrap().is_some()
    }

    fn api(&self, path: &str) -> String {
        format!("http://localhost:{}/api/{path}", self.port)
    }

    fn get(&self, path: &str) -> Result<String, ureq::Error> {
        ureq::get(self.api(path)).call()?.body_mut().read_to_string()
    }

    fn post(&self, path: &str, body: &str) -> String {
        ureq::post(self.api(path))
            .header("Content-Type", "application/json")
            .send(body)
            .and_then(|mut r| r.body_mut().read_to_string())
            .unwrap_or_else(|e| panic!("POST {path}: {e}"))
    }

    /// The status code of a POST.
    fn send(&self, path: &str, body: &[u8]) -> u16 {
        match ureq::post(self.api(path)).header("Content-Type", "application/json").send(body) {
            Ok(r) => r.status().as_u16(),
            Err(ureq::Error::StatusCode(c)) => c,
            Err(e) => panic!("{e}"),
        }
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.get(path).unwrap()).unwrap()
    }

    fn host(&self) -> String {
        format!("Host: localhost:{}\r\n", self.port)
    }

    /// The status code of a request written by hand.
    fn code(&self, method: &str, path: &str, headers: &str) -> u16 {
        self.code_with(method, path, headers, if method == "POST" { "{}" } else { "" })
    }

    fn code_with(&self, method: &str, path: &str, headers: &str, body: &str) -> u16 {
        self.answer(method, &format!("/api/{path}"), headers, body)[9..12].parse().unwrap()
    }

    /// The whole answer, head and body, to a request written by hand.
    fn answer(&self, method: &str, path: &str, headers: &str, body: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(
            s,
            "{method} {path} HTTP/1.1\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut r = String::new();
        s.read_to_string(&mut r).unwrap();
        r
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn ends(&self, job: &str) -> Vec<String> {
        let (done, failed) = (format!("{job}: done"), format!("{job}: FAILED"));
        self.log().lines().filter(|l| l.starts_with(&done) || l.starts_with(&failed)).map(String::from).collect()
    }

    /// Runs a job; whether it succeeded.
    fn job(&self, name: &str, body: &str) -> bool {
        let n = self.ends(name).len();
        self.post(name, body);
        assert!(until(60, || self.ends(name).len() > n), "{name} did not end");
        self.ends(name).last().unwrap().starts_with(&format!("{name}: done"))
    }
}

/// A PS5's file system in fs/, psboot-ps5's files in in/ and as the stand-in registry has them in boot/.
struct Ps5 {
    w: Work,
    reg: Registry,
    /// The catalog's runtime, by its digest.
    runtime: String,
}

impl Ps5 {
    fn new(name: &str) -> Ps5 {
        let w = Work::new(name);
        fs::create_dir(w.p("in")).unwrap();
        fs::write(w.p("in/uboot-shim"), shim(MIB)).unwrap();
        fs::write(w.p("in/psboot.efi"), pe(9 * MIB)).unwrap();
        fs::write(w.p("in/install.img"), pipe(&w.0, "zstd", &["-q", "-c"], &random(7 * MIB))).unwrap();
        fs::write(w.p("in/cmdline.txt"), "root=LABEL=ps5root rw console=tty0\n").unwrap();
        fs::create_dir(w.p("boot")).unwrap();
        for f in ["uboot-shim", "psboot.efi", "install.img"] {
            fs::copy(w.p(&format!("in/{f}")), w.p(&format!("boot/{f}"))).unwrap();
        }
        // What an OS image takes besides the boot files: the payload leaves it on the registry.
        fs::write(w.p("boot/rootfs.tar"), b"not a boot file").unwrap();
        fs::create_dir_all(w.p("fs/dev")).unwrap();
        let reg = Registry::start(b"no disk image".to_vec(), Some(w.p("boot")));
        let runtime = runtime_ref(&reg.with(|s| sha256(&s.manifest())));
        reg.with(|s| s.images = catalog(&runtime).to_string());
        Ps5 { w, reg, runtime }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.w.p(rel)
    }

    /// The payload, against the stand-in registry.
    fn serve(&self, env: &[(&str, &str)]) -> Payload {
        self.start(Some(&self.reg.url), env)
    }

    fn start(&self, registry: Option<&str>, env: &[(&str, &str)]) -> Payload {
        self.spawn("log", registry, env).up()
    }

    /// The payload started, its output in `log`, not waited for.
    fn spawn(&self, log: &str, registry: Option<&str>, env: &[(&str, &str)]) -> Payload {
        let log = self.p(log);
        let out = File::create(&log).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_psboot"));
        c.env("PSBOOT_FS", self.p("fs")).env("PSBOOT_PORT", "0");
        c.envs(env.iter().copied()).stdout(out.try_clone().unwrap()).stderr(out);
        match registry {
            Some(r) => {
                c.env("PSBOOT_REGISTRY", r).env("PSBOOT_SITE", r).env("PSBOOT_CATALOG", format!("{r}/images.json"))
            }
            None => c.env_remove("PSBOOT_REGISTRY"),
        };
        Payload { child: c.spawn().unwrap(), port: 0, log }
    }

    fn mkfs(&self, tree: Option<&str>, out: &str, size: &str) {
        let mut a = vec!["-q", "-F", "-t", "ext4", "-L", "ps5root"];
        a.extend(tree.map(|t| ["-d", t]).into_iter().flatten());
        a.extend([out, size]);
        cmd(&self.w.0, "mke2fs", &a);
    }

    /// The USB drive: its root after a `bootc switch`, bazzite's origin the newest, the deploy directory over
    /// several blocks; the FAT partition with a kernel. The root as it was.
    fn usb(&self) -> Vec<u8> {
        let d = self.p("tree/ostree/deploy/default/deploy");
        for i in 1..=300 {
            fs::create_dir_all(d.join(format!("{i:064}.0"))).unwrap();
        }
        origin(
            &d,
            "aaaa.0.origin",
            "ostree-unverified-registry:ghcr.io/someone/ps5-aurora:latest",
            Some(1_767_225_600),
        );
        origin(
            &d,
            "bbbb.0.origin",
            "ostree-image-signed:docker://ghcr.io/someone/ps5-bazzite:latest",
            Some(1_769_904_000),
        );
        self.mkfs(Some("tree"), "root.orig", "128M");
        let orig = read(&self.p("root.orig"));
        self.put_root(&orig);
        fs::create_dir_all(self.p("fs/mnt/usb0")).unwrap();
        fs::copy(self.p("in/uboot-shim"), self.p("fs/mnt/usb0/bzImage")).unwrap();
        orig
    }

    fn root_dev(&self) -> PathBuf {
        self.p("fs/dev/da0p1")
    }

    fn put_root(&self, img: &[u8]) {
        fs::write(self.root_dev(), img).unwrap();
    }

    /// Whether the installer runtime's manifest `reference` was asked for.
    fn asked_runtime(&self, reference: &str) -> bool {
        let path = format!("/psboot-install-runtime/manifests/{reference}");
        self.reg.with(|s| s.manifests.iter().any(|m| m.ends_with(&path)))
    }

    /// Whether psboot-ps5's manifest for `tag` was asked for.
    fn manifest(&self, tag: &str) -> bool {
        self.reg.with(|s| s.manifests.iter().any(|m| m.ends_with(&format!("/psboot-ps5/manifests/{tag}"))))
    }

    /// The settings of the installer that waits in `dir`, made of boot/'s files.
    fn installer_conf(&self, dir: &str) -> String {
        self.installer_conf_of(&read(&self.p(&format!("{dir}/{UKI}"))))
    }

    /// The settings of the installer `file`, made of boot/'s files.
    fn installer_conf_of(&self, file: &[u8]) -> String {
        let [uki, inst] = ["boot/psboot.efi", "boot/install.img"].map(|f| read(&self.p(f)));
        let rest = [&uki[..], &inst, &[0; 3][..inst.len().next_multiple_of(4) - inst.len()]].concat();
        assert!(file.ends_with(&rest), "not the UKI, then the installer and zeros to a multiple of 4");
        let front = &file[..file.len() - rest.len()];
        assert!(front.starts_with(b"070701") && front.len() % 4 == 0, "no archive in front of the UKI");
        cpio_file(&self.w, front, "ps5-install.conf")
    }

    fn data_cmdline(&self) -> String {
        fs::read_to_string(self.p("fs/data/ps5-linux/cmdline.txt")).unwrap()
    }
}

fn text(s: &str) -> String {
    json!({ "text": s }).to_string()
}

fn read(p: &Path) -> Vec<u8> {
    fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn holds(b: &[u8], s: &[u8]) -> bool {
    b.windows(s.len()).any(|w| w == s)
}

fn has(conf: &str, line: &str) -> bool {
    conf.lines().any(|l| l == line)
}

const UKI: &str = "EFI/BOOT/BOOTX64.EFI";
const SHIM: &str = "psboot/uboot-shim";
const DATA: &str = "fs/data/ps5-linux";
const USB: &str = "fs/mnt/usb0";

/// A bzImage header with `n` bytes after it, as uboot-shim has one.
fn shim(n: usize) -> Vec<u8> {
    let mut b = b"xx".repeat(256);
    b.resize(0x202, 0);
    b.extend(b"HdrS");
    b.extend(random(n));
    b
}

/// An EFI binary of `n` bytes that ends with its one section, as psboot.efi does with its last.
fn pe(n: usize) -> Vec<u8> {
    let mut b = random(n);
    b[..0x200].fill(0);
    b[..2].copy_from_slice(b"MZ");
    b[0x3c] = 0x40;
    b[0x40..0x44].copy_from_slice(b"PE\0\0");
    b[0x46] = 1;
    b[0x54] = 0xf0;
    b[0x58..0x5a].copy_from_slice(&[0x0b, 2]);
    let section = 0x58 + 0xf0;
    b[section + 16..section + 20].copy_from_slice(&(n as u32 - 0x200).to_le_bytes());
    b[section + 20..section + 24].copy_from_slice(&0x200u32.to_le_bytes());
    b
}

fn cpio_file(w: &Work, archive: &[u8], name: &str) -> String {
    String::from_utf8(pipe(&w.0, "cpio", &["-i", "--quiet", "--to-stdout", name], archive)).unwrap()
}

fn origin(dir: &Path, name: &str, reference: &str, time: Option<u64>) {
    let p = dir.join(name);
    fs::write(&p, format!("[origin]\ncontainer-image-reference={reference}\n")).unwrap();
    if let Some(t) = time {
        File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(t))
            .unwrap();
    }
}

/// ghcr.io/test/ps5-<name>: the stand-in image list's.
fn ghcr(name: &str) -> String {
    format!("ghcr.io/test/ps5-{name}")
}

/// The installer runtime by its digest, as the catalog names it.
fn runtime_ref(digest: &str) -> String {
    format!("ghcr.io/{RUNTIME_REPO}@{digest}")
}

/// The stand-in image list, version 3: four images, and a release list with the releases its registry has.
fn catalog(runtime: &str) -> Value {
    let image = |n: &str, t: &str| json!({"name": n, "base": "fedora", "image": ghcr(&format!("{n}:{t}")), "tag": t});
    let release = |t: &str| json!({"tag": t, "image": ghcr(&format!("fedora-kinoite:{t}"))});
    json!({"version": 3, "platforms": {
        "ps5": {"method": "bootc", "runtime": runtime, "images": [
            image("bazzite", "latest"), image("aurora", "latest"), image("bluefin", "stable"), image("bluefin", "lts")],
            "per_release": [{"name": "fedora-kinoite", "base": "fedora", "image": ghcr("fedora-kinoite:latest"),
                "releases": (["latest", "44", "43"].map(release))}]},
        "asahi": {"method": "bootc", "images": [{"name": "fedora-asahi", "image": "ghcr.io/test/asahi-fedora-asahi:latest"}]}}})
}

const INSTALL: &str = r#"{"install":true,"erase_ok":true}"#;

/// A reinstall's arguments with the page's "the user was asked".
fn erase(args: &str) -> String {
    let mut v: Value = serde_json::from_str(args).unwrap();
    v["erase_ok"] = json!(true);
    v.to_string()
}

#[test]
fn a_post_from_another_address_needs_the_token() {
    let ps5 = Ps5::new("psboot-token");
    let p = ps5.serve(&[("PSBOOT_TOKEN_ALL", "1")]);
    let lan = p.json("status")["lan"].as_str().unwrap().to_string();
    let token = lan.split_once("/?token=").unwrap().1.to_string();
    assert!(token.len() == 8 && token.bytes().all(|c| c.is_ascii_alphanumeric()), "{lan}");
    assert!(!p.log().contains(&token));
    let host = format!("{}Content-Type: application/json\r\n", p.host());
    assert_eq!(p.code("POST", "cancel", &host), 401);
    let t = std::time::Instant::now();
    assert_eq!(p.code("POST", "cancel", &format!("{host}Authorization: Bearer nope\r\n")), 401);
    assert!(t.elapsed() < Duration::from_secs(1), "a wrong token keeps no worker busy");
    let right = format!("{host}Authorization: Bearer {token}\r\n");
    assert_eq!(p.code("POST", "cancel", &right), 429, "after a wrong token, a moment with none");
    assert!(p.json("status")["lan"].is_string(), "the PS5's own page goes on");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(p.code("POST", "cancel", &right), 200);

    eprintln!("=== what the page reads, too ===");
    for path in ["log", "images", "file?name=data_dir/cmdline.txt"] {
        assert_eq!(p.code("GET", path, &p.host()), 401, "{path}");
        assert_eq!(p.code("GET", path, &format!("{}Authorization: Bearer {token}\r\n", p.host())), 200, "{path}");
    }
    let mut logo = ureq::get(format!("http://localhost:{}/logo.bmp", p.port)).call().unwrap();
    assert_eq!(logo.headers()["content-type"], "image/bmp", "the logo, as the page, needs no code");
    assert!(logo.body_mut().read_to_vec().unwrap().starts_with(b"BM"));
    let qr = p.json("status")["lan_qr"].as_str().unwrap().to_string();
    assert!(qr.starts_with("<svg ") && qr.contains("<path d=\"M"), "{qr}");

    eprintln!("=== the code turned off, then on again ===");
    let bearer = format!("{host}Authorization: Bearer {token}\r\n");
    assert_eq!(p.code_with("POST", "settings", &bearer, r#"{"lan_token":false}"#), 200);
    let s = p.json("status");
    assert_eq!((s["lan_token"].as_bool(), s["lan_qr"].is_null()), (Some(false), true));
    assert!(!s["lan"].as_str().unwrap().contains("token"), "{s}");
    assert_eq!(p.code("POST", "cancel", &host), 200);
    assert_eq!(p.code("GET", "log", &p.host()), 200);
    assert_eq!(p.code_with("POST", "settings", &host, r#"{"lan_token":true}"#), 200);
    assert_eq!(p.code("POST", "cancel", &host), 401);
    assert!(!fs::read_to_string(ps5.p("fs/data/psboot.conf")).unwrap_or_default().contains("lan_token"));
}

/// No route off the LAN: the address of the interface that has one, and no QR code without one.
#[test]
fn the_address_without_a_gateway() {
    let ps5 = Ps5::new("psboot-no-gateway");
    // An IPv4 socket cannot reach an IPv6 address: as with no route.
    let no_route = ("PSBOOT_ROUTE_PROBE", "[::1]:53");
    let s = ps5.serve(&[no_route]).json("status");
    assert_eq!((&s["ip"], s["lan_qr"].is_string()), (&json!("192.168.0.10"), true), "{s}");
    assert!(s["lan"].as_str().unwrap().starts_with("http://192.168.0.10:"));
    let s = ps5.serve(&[no_route, ("PSBOOT_NO_LAN", "1")]).json("status");
    assert_eq!((&s["ip"], &s["lan_qr"]), (&json!("?"), &Value::Null), "{s}");
}

#[test]
fn only_the_pages_own_requests() {
    let ps5 = Ps5::new("psboot-requests");
    let p = ps5.serve(&[]);
    let (host, json_ct) = (p.host(), "Content-Type: application/json\r\n");
    assert_eq!(p.code("GET", "status", &host), 200);
    assert_eq!(p.code("GET", "status", &format!("Host: ps5.example.com:{}\r\n", p.port)), 403);
    assert_eq!(p.code("POST", "cancel", &host), 403);
    assert_eq!(p.code("POST", "cancel", &format!("{host}Content-Type: text/plain\r\n")), 403);
    assert_eq!(p.code("POST", "cancel", &format!("{host}{json_ct}Origin: http://example.com\r\n")), 403);
    let own = format!("{host}{json_ct}Origin: http://localhost:{}\r\n", p.port);
    assert_eq!(p.code("POST", "cancel", &own), 200);

    eprintln!("=== requests that make no sense ===");
    assert_eq!(p.send("settings", b"{\"image\":"), 400);
    assert_eq!(p.send("settings", &vec![b' '; 100 << 10]), 413);
    assert_eq!(p.send("settings", br#"{"imgae":"x"}"#), 400, "a key the page does not send");
    assert_eq!(p.send("reinstall", br#"{"image":1}"#), 400);
    assert_eq!(p.send("linux", br#"{"entry":"2 init=/bin/sh"}"#), 400);
    assert!(matches!(ureq::get(p.api("file?name=psboot.conf")).call(), Err(ureq::Error::StatusCode(404))));
    assert_eq!(p.send("file?name=psboot.conf", text("x").as_bytes()), 404);
    let page = ureq::get(format!("http://localhost:{}/", p.port)).call().unwrap();
    assert_eq!(page.headers()["x-frame-options"], "DENY");
    assert_eq!(page.headers()["content-security-policy"], "frame-ancestors 'none'");

    eprintln!("=== API answers: kept by no browser, every error as JSON ===");
    let no_store = |a: &str| a.lines().any(|l| l.eq_ignore_ascii_case("Cache-Control: no-store"));
    let error = |a: &str| serde_json::from_str::<Value>(a.split_once("\r\n\r\n").unwrap().1).unwrap()["error"].clone();
    for (method, path, headers, code) in [
        ("GET", "/api/status", host.clone(), 200),
        ("GET", "/api/status", format!("Host: ps5.example.com:{}\r\n", p.port), 403),
        ("POST", "/api/cancel", host.clone(), 403),
        ("GET", "/api/nothing", host.clone(), 404),
        ("DELETE", "/api/status", host.clone(), 404),
    ] {
        let a = p.answer(method, path, &headers, "");
        assert!(a.starts_with(&format!("HTTP/1.1 {code} ")) && no_store(&a), "{method} {path}: {a}");
        assert!(a.to_ascii_lowercase().contains("content-type: application/json"), "{a}");
        assert_eq!(error(&a).is_string(), code != 200, "{method} {path}: {a}");
    }
    assert!(!no_store(&p.answer("GET", "/", &host, "")), "the page");
}

/// The status reads the USB drives when their nodes are other ones, not each time it is asked.
#[test]
fn the_status_keeps_what_it_read_of_the_drives() {
    let ps5 = Ps5::new("psboot-status-kept");
    let orig = ps5.usb();
    let payload = ps5.serve(&[]);
    let dev = ps5.root_dev();
    assert_eq!(payload.json("status")["usb"]["fs"], "ext4");
    let at = fs::metadata(&dev).unwrap().modified().unwrap();
    ps5.put_root(&vec![0; orig.len()]);
    let node = File::options().write(true).open(&dev).unwrap();
    node.set_modified(at).unwrap();
    assert_eq!(payload.json("status")["usb"]["fs"], "ext4", "the node as it was: not read again");
    node.set_modified(SystemTime::now()).unwrap();
    assert!(payload.json("status")["usb"].is_null(), "another node: read again");
}

#[test]
fn reinstall_the_usb_drives_root() {
    let ps5 = Ps5::new("psboot-reinstall");
    let p = |rel: &str| ps5.p(rel);
    let orig = ps5.usb();
    let dev = ps5.root_dev();
    let payload = ps5.serve(&[]);

    eprintln!("=== the image the USB drive follows: no boot entries, the newest origin ===");
    assert_eq!(payload.json("status")["usb"]["image"], "ghcr.io/someone/ps5-bazzite:latest");

    eprintln!("=== ext4 on ostree, like every root: the installer in stage-1 makes it at the next start ===");
    assert_eq!(payload.send("reinstall", b"{}"), 400, "the page did not ask before the USB drive is erased");
    assert!(read(&dev) == orig);
    assert!(payload.job("reinstall", &erase("{}")));
    let now = read(&dev);
    assert!(now.starts_with(b"ps5-install: ") && now[64..MIB].iter().all(|&b| b == 0) && now[MIB..] == orig[MIB..]);
    assert_eq!(payload.json("status")["usb"]["fs"], "pending");
    let conf = ps5.installer_conf(USB);
    assert!(
        conf.contains("image=ghcr.io/someone/ps5-bazzite:latest\nfilesystem=ext4\nbackend=ostree\ntarget=usb\n"),
        "{conf}"
    );
    assert!(!conf.contains("usb_size="), "the drive with the root: no size to find it by");
    assert!(payload.log().contains("looking up ghcr.io/someone/ps5-bazzite:latest"));
    let last = fs::read_to_string(p("fs/mnt/usb0/ps5-reinstall.last")).unwrap();
    assert!(last.lines().any(|l| l == "ghcr.io/someone/ps5-bazzite:latest"));
    assert_eq!(payload.json("status")["usb"]["image"], "ghcr.io/someone/ps5-bazzite:latest", "from the FAT now");

    eprintln!("=== a second USB drive with boot files: which one has the root is unknown, so nothing is written ===");
    fs::create_dir_all(p("fs/mnt/usb1/PS5/Linux")).unwrap();
    fs::write(p("fs/mnt/usb1/PS5/Linux/bzImage"), "k").unwrap();
    let (uki, last, root) = (read(&p(USB).join(UKI)), read(&p(USB).join("ps5-reinstall.last")), read(&dev));
    let body = erase(r#"{"image":"ghcr.io/someone/ps5-aurora:latest"}"#);
    for (job, body) in [("reinstall", body.as_str()), ("boot-files", "{}")] {
        assert!(!payload.job(job, body), "{job}");
        let end = payload.ends(job).pop().unwrap();
        assert!(end.ends_with("more than one USB drive with boot files; unplug all USB drives but one"), "{end}");
    }
    assert!(read(&p(USB).join(UKI)) == uki && read(&p(USB).join("ps5-reinstall.last")) == last && read(&dev) == root);
    assert!(!p("fs/mnt/usb1/PS5/Linux").join(SHIM).exists());
}

/// A USB drive of `size` bytes as PS5 OS has it, `/dev/daN`.
fn drive(ps5: &Ps5, n: u32, size: u64) -> PathBuf {
    let d = ps5.p(&format!("fs/dev/da{n}"));
    sized(&d, size);
    d
}

#[test]
fn a_usb_drive_without_linux() {
    let ps5 = Ps5::new("psboot-blank-usb");
    let p = |rel: &str| ps5.p(rel);
    let (elf, _) = loaders();
    ps5.reg.with(|s| s.loader = elf.clone());
    let loader = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = loader.local_addr().unwrap().to_string();
    // da0 with something on it, but no Linux; da1 with a partition named ps5root.
    let blank = drive(&ps5, 0, 96 << 20);
    write_at(&blank, 0, &random(MIB));
    let before = read(&blank);
    let linux = drive(&ps5, 1, 64 << 20);
    pipe(&ps5.w.0, "sfdisk", &["--quiet", "fs/dev/da1"], b"label: gpt\nstart=2048, size=4096, name=ps5root\n");
    sized(&p("fs/dev/da1p1"), 2 << 20);
    let payload = ps5.serve(&[("PSBOOT_LOADER_SHA256", &sum(&elf)), ("PSBOOT_ELF_LOADER", &at)]);

    eprintln!("=== the page lists the USB drives, with their sizes and whether they have Linux ===");
    let s = payload.json("status");
    assert_eq!(
        s["usb_drives"],
        json!([
            { "dev": blank, "bytes": 96 << 20, "mib": 96, "linux": false },
            { "dev": linux, "bytes": 64 << 20, "mib": 64, "linux": true },
        ])
    );
    assert_eq!(s["usb"]["dev"], json!(p("fs/dev/da1p1")), "the root on the drive with Linux");
    let dev = blank.to_str().unwrap();
    let install =
        |drive: &str| erase(&json!({ "image": "ghcr.io/someone/ps5-bazzite:latest", "drive": drive }).to_string());

    eprintln!("=== refused: not asked, a drive with Linux, one that is not a USB drive, two of its size ===");
    assert_eq!(payload.send("reinstall", json!({ "drive": dev }).to_string().as_bytes()), 400);
    assert!(!payload.job("reinstall", &install(linux.to_str().unwrap())));
    assert!(payload.log().contains("has Linux (a ps5root partition)"));
    assert!(!payload.job("reinstall", &install("/dev/nvme0n1")));
    assert!(payload.log().contains("/dev/nvme0n1 is not a USB drive here"));
    let twin = drive(&ps5, 2, 96 << 20);
    assert!(!payload.job("reinstall", &install(dev)));
    assert!(payload.log().contains("2 USB drives of 100663296 bytes"));
    fs::remove_file(twin).unwrap();
    assert!(read(&blank) == before);

    eprintln!("=== the installer, told the drive's size, and Linux started with it ===");
    let got = std::thread::scope(|t| {
        let got = t.spawn(|| {
            let (mut c, _) = loader.accept().unwrap();
            let sent = handoff(&mut c, &elf);
            c.write_all(b"Going to rest mode in 5 seconds\r\n").unwrap();
            sent
        });
        assert!(payload.job("reinstall", &install(dev)));
        got.join().unwrap()
    });
    let installer = &got.initrd[archive(&got.initrd).len()..];
    let conf = ps5.installer_conf_of(installer);
    let want =
        "image=ghcr.io/someone/ps5-bazzite:latest\nfilesystem=ext4\nbackend=ostree\ntarget=usb\nusb_size=100663296\n";
    assert!(conf.starts_with(want), "{conf}");
    assert!(has(&conf, &format!("runtime={}", ps5.runtime)), "{conf}");
    assert!(got.kernel == read(&p("boot/uboot-shim")), "U-Boot");
    assert!(
        cpio_file(&ps5.w, archive(&got.initrd), "psboot/connection.json").contains("networks"),
        "the archive first"
    );
    assert_eq!(got.cmdline, ps5_platform::DEFAULT_CMDLINE, "no root named: stage-1 looks for the one it installs");
    assert!(read(&blank) == before, "the installer erases it, not the payload");
    assert_eq!(fs::read_dir(p(DATA)).unwrap().count(), 0, "the installer from memory: nothing on /data");
    assert!(payload.log().contains(&format!("it ERASES {dev} (96 MiB)")));
}

#[test]
fn install_at_the_next_start() {
    let ps5 = Ps5::new("psboot-next-start");
    let p = |rel: &str| ps5.p(rel);
    ps5.usb();
    let payload = ps5.serve(&[]);

    eprintln!("=== btrfs: the installer in stage-1 makes it at the next start ===");
    let mut btrfs = vec![0; 128 * MIB];
    btrfs[0x10040..0x10048].copy_from_slice(b"_BHRfS_M");
    btrfs[0x1012b..0x10132].copy_from_slice(b"ps5root");
    ps5.put_root(&btrfs);
    fs::write(p(USB).join("initrd.img"), "from an earlier layout").unwrap();
    assert_eq!(payload.json("status")["usb"]["fs"], "btrfs");
    assert!(payload.job("reinstall", &erase(r#"{"image":"ghcr.io/someone/ps5-bazzite:latest","filesystem":"btrfs"}"#)));
    let now = read(&ps5.root_dev());
    assert!(now.starts_with(b"ps5-install: ") && now[64..MIB].iter().all(|&b| b == 0) && now[MIB..] == btrfs[MIB..]);
    assert_eq!(payload.json("status")["usb"]["fs"], "pending");
    assert!(read(&p(USB).join(SHIM)) == read(&p("in/uboot-shim")), "U-Boot starts the installer too");
    assert_eq!(read(&p(USB).join("initrd.img")), b"from an earlier layout", "nothing removes it");
    let conf = ps5.installer_conf(USB);
    assert!(
        conf.contains("image=ghcr.io/someone/ps5-bazzite:latest\nfilesystem=btrfs\nbackend=ostree\ntarget=usb\n"),
        "{conf}"
    );
    assert!(!payload.job("reinstall", &erase(r#"{"filesystem":"zfs"}"#)));
    assert!(!payload.job("reinstall", &erase(r#"{"backend":"zfs"}"#)));
    fs::remove_file(p(USB).join(UKI)).unwrap();

    eprintln!("=== the installer gets this list's runtime, by its digest ===");
    assert!(ps5.asked_runtime(ps5.runtime.rsplit_once('@').unwrap().1));
    assert!(conf.contains(&format!("runtime={}\n", ps5.runtime)), "{conf}");

    eprintln!("=== composefs: ext4 too goes through the installer ===");
    ps5.put_root(&btrfs);
    assert!(
        payload.job("reinstall", &erase(r#"{"image":"ghcr.io/someone/ps5-bazzite:latest","backend":"composefs"}"#))
    );
    assert_eq!(payload.json("status")["usb"]["fs"], "pending");
    let conf = ps5.installer_conf(USB);
    assert!(conf.contains("filesystem=ext4\nbackend=composefs\ntarget=usb\n"), "{conf}");

    eprintln!("=== no label: the installer's partition named ps5root ===");
    ps5.put_root(&vec![0; 64 * MIB]);
    assert!(payload.json("status")["usb"].is_null());
    File::create(p("fs/dev/da0")).unwrap().set_len(8 << 20).unwrap();
    pipe(&ps5.w.0, "sfdisk", &["--quiet", "fs/dev/da0"], b"label: gpt\nstart=2048, size=4096, name=ps5root\n");
    assert_eq!(payload.json("status")["usb"]["fs"], "none");
}

#[test]
fn cmdline_files() {
    let ps5 = Ps5::new("psboot-cmdline");
    fs::create_dir_all(ps5.p("fs/mnt/usb0")).unwrap();
    fs::write(ps5.p("fs/mnt/usb0/bzImage"), "k").unwrap();
    fs::create_dir_all(ps5.p("fs/data/ps5-linux")).unwrap();
    let p = ps5.serve(&[]);

    eprintln!("=== the USB drive's root ===");
    fs::write(ps5.p("fs/mnt/usb0/cmdline.txt"), "root=x\n").unwrap();
    assert!(p.json("status")["usb_root"].is_null());
    p.post("file?name=usb/cmdline.txt", &text("psboot.root=LABEL=other quiet"));
    assert_eq!(p.json("status")["usb_root"], "LABEL=other");

    eprintln!("=== saving /data's cmdline.txt without a root adds the M.2's ===");
    p.post("file?name=data_dir/cmdline.txt", &text("quiet"));
    assert_eq!(ps5.data_cmdline().trim_end(), "quiet psboot.root=LABEL=ps5root-m2");
    eprintln!("=== a word on a second line joins the first: the loader reads one ===");
    p.post("file?name=data_dir/cmdline.txt", &text("quiet\npsboot.unbind\n"));
    assert_eq!(ps5.data_cmdline(), "quiet psboot.unbind psboot.root=LABEL=ps5root-m2\n");

    eprintln!("=== nothing saved: the default arguments ===");
    p.post("file?name=data_dir/cmdline.txt", &text(" \n"));
    let default = format!("{} psboot.root=LABEL=ps5root-m2\n", ps5_platform::DEFAULT_CMDLINE);
    assert_eq!(ps5.data_cmdline(), default);
    p.post("file?name=usb/cmdline.txt", &text(""));
    let usb = fs::read_to_string(ps5.p("fs/mnt/usb0/cmdline.txt")).unwrap();
    assert_eq!(usb, format!("{}\n", ps5_platform::DEFAULT_CMDLINE));
}

/// Without an image list to read, no installer is made without a runtime, and one that waits keeps its own.
#[test]
fn an_image_list_that_cannot_be_read() {
    let ps5 = Ps5::new("psboot-no-list");
    fs::create_dir_all(ps5.p("fs/data")).unwrap();
    fs::write(ps5.p("fs/data/psboot.conf"), "image=ghcr.io/x/y:t\nboot=pr-7\n").unwrap();
    let list = ps5.reg.with(|s| std::mem::replace(&mut s.images, "not a list".into()));

    eprintln!("=== none is made ===");
    let payload = ps5.serve(&[]);
    assert!(!payload.job("data-dir-boot", INSTALL));
    assert!(payload.log().contains("FAILED: the installer's runtime: "));
    assert!(!ps5.p(DATA).join(UKI).exists());
    drop(payload);

    eprintln!("=== a waiting one: the settings as they are now, the runtime as it was ===");
    ps5.reg.with(|s| s.images = list);
    let payload = ps5.serve(&[]);
    assert!(payload.job("data-dir-boot", INSTALL));
    drop(payload);
    ps5.reg.with(|s| s.images = "not a list".into());
    let payload = ps5.serve(&[]);
    let runtime = format!("runtime={}", ps5.runtime);
    payload.post("settings", r#"{"dryrun":true}"#);
    assert!(!payload.job("linux", "{}"), "no loader");
    let conf = ps5.installer_conf(DATA);
    assert!(has(&conf, "dryrun=1") && has(&conf, &runtime), "{conf}");
    payload.post("settings", r#"{"dryrun":false}"#);
    assert!(payload.job("boot-files", r#"{"ref":"pr-8"}"#));
    let conf = ps5.installer_conf(DATA);
    assert!(!has(&conf, "dryrun=1") && has(&conf, &runtime), "{conf}");

    eprintln!("=== a start from a USB drive leaves it alone ===");
    payload.post("settings", r#"{"dryrun":true}"#);
    fs::create_dir_all(ps5.p(USB)).unwrap();
    fs::write(ps5.p(USB).join("bzImage"), "k").unwrap();
    assert!(!payload.job("linux", "{}"), "no loader");
    assert!(!has(&ps5.installer_conf(DATA), "dryrun=1"));
    assert!(!payload.job("linux", r#"{"from":"data_dir"}"#), "no loader");
    assert!(has(&ps5.installer_conf(DATA), "dryrun=1"));
}

#[test]
fn data_dir_boot() {
    let ps5 = Ps5::new("psboot-data-dir-boot");
    let p = |rel: &str| ps5.p(rel);
    let payload = ps5.serve(&[]);

    eprintln!("=== boot files and the installer from psboot-ps5 ===");
    assert_eq!(
        payload.send("data-dir-boot", br#"{"install":true}"#),
        400,
        "the page did not ask before the SSD is erased"
    );
    assert!(!payload.job("data-dir-boot", INSTALL), "no image picked");

    eprintln!("=== /data/psboot.conf: what the page does not set stays ===");
    fs::create_dir_all(p("fs/data")).unwrap();
    fs::write(p("fs/data/psboot.conf"), "# mine\nimage=ghcr.io/x/old\nmine=1\nwifi_psk=saved before\ntarget=usb\n")
        .unwrap();
    assert_eq!(payload.json("status")["install"]["image"], "ghcr.io/x/old");
    assert_eq!(payload.json("status")["install"]["wifi_psk"], false, "a passphrase in the file is not read");
    payload.post("settings", r#"{"image":"ps5-aurora","wifi_ssid":"net","wifi_psk":"secret"}"#);
    assert_eq!(payload.json("status")["install"]["image"], ghcr("aurora:latest"), "a name alone gets the list's tag");
    payload.post("settings", r#"{"image":" ghcr.io/x/y:t "}"#);
    let st = payload.json("status");
    assert_eq!(st["install"]["image"], "ghcr.io/x/y:t");
    assert_eq!(st["install"]["wifi_ssid"], "net");
    assert_eq!(st["install"]["wifi_psk"], true);
    let saved = fs::read_to_string(p("fs/data/psboot.conf")).unwrap();
    assert!(!saved.contains("wifi_psk") && !saved.contains("secret"), "the passphrase stays in memory: {saved}");
    assert!(payload.job("data-dir-boot", INSTALL));
    assert_eq!(payload.json("status")["installer"], true);
    assert!(read(&p("in/uboot-shim")) == read(&p(DATA).join(SHIM)));
    assert!(!p("fs/data/ps5-linux/vram.txt").exists(), "the loader's default");
    assert!(!p(DATA).join("initrd.img").exists(), "the loader starts what is where the UKI is");
    let conf = ps5.installer_conf(DATA);
    assert!(has(&conf, "image=ghcr.io/x/y:t") && has(&conf, "mine=1"));
    assert!(has(&conf, "target=m2") && !has(&conf, "target=usb"), "the /data installer is for the M.2 SSD: {conf}");
    // The Wi-Fi goes to Linux in memory, never into a boot file.
    assert!(!conf.contains("wifi_") && !holds(&read(&p(DATA).join(UKI)), b"secret"));
    assert!(!conf.contains("x/old"));
    assert!(!conf.lines().any(|l| l.starts_with("time=")), "the time goes to Linux in memory");
    assert_eq!(ps5.data_cmdline().trim_end(), "console=tty0 idle=halt preempt=full psboot.root=LABEL=ps5root-m2");
    assert!(ps5.manifest("latest"));

    eprintln!("=== kept: cmdline.txt with a root, vram.txt ===");
    fs::write(p("fs/data/ps5-linux/cmdline.txt"), "psboot.root=LABEL=other mine\n").unwrap();
    fs::write(p("fs/data/ps5-linux/vram.txt"), "0x10\n").unwrap();
    assert!(payload.job("data-dir-boot", INSTALL));
    assert_eq!(ps5.data_cmdline().trim_end(), "psboot.root=LABEL=other mine");
    assert_eq!(fs::read_to_string(p("fs/data/ps5-linux/vram.txt")).unwrap(), "0x10\n");

    eprintln!("=== Start Linux: the settings as they are now ===");
    payload.post("settings", r#"{"dryrun":true,"boot":"pr-7"}"#);
    assert_eq!(payload.json("status")["install"]["dryrun"], true);
    assert!(!payload.job("linux", "{}"));
    assert!(payload.log().contains("installer settings from /data/psboot.conf"));
    assert!(payload.log().contains("nor its sha256"), "no loader to check a download against");
    let conf = ps5.installer_conf(DATA);
    assert!(has(&conf, "dryrun=1") && !conf.contains("wifi_"));
    let ino = || std::os::unix::fs::MetadataExt::ino(&fs::metadata(p(DATA).join(UKI)).unwrap());
    let before = ino();
    assert!(!payload.job("linux", "{}"));
    assert_eq!(ino(), before, "the same settings: the file stays as it is");
    assert_eq!(payload.send("settings", br#"{"wifi_ssid":"a\nb"}"#), 400);

    eprintln!("=== a file system and a label of its own ===");
    payload.post("settings", r#"{"filesystem":"btrfs","label":"ps5games"}"#);
    assert_eq!(payload.json("status")["install"]["label"], "ps5games");
    assert!(!payload.job("linux", "{}"));
    let conf = ps5.installer_conf(DATA);
    assert!(has(&conf, "filesystem=btrfs") && has(&conf, "label=ps5games"), "{conf}");
    assert_eq!(ps5.data_cmdline().trim_end(), "mine psboot.root=LABEL=ps5games");
    payload.post("settings", r#"{"backend":"composefs"}"#);
    assert_eq!(payload.json("status")["install"]["backend"], "composefs");
    payload.post("settings", r#"{"backend":""}"#);
    assert!(payload.json("status")["install"]["backend"].is_null());
    for bad in [
        r#"{"filesystem":"zfs"}"#,
        r#"{"backend":"zfs"}"#,
        r#"{"label":"a b"}"#,
        r#"{"label":"much-too-long-a-label"}"#,
        r#"{"data_dir":"/tmp/x"}"#,
        r#"{"data_dir":"/data/../x"}"#,
        r#"{"data_dir":"/data/a b"}"#,
    ] {
        assert_eq!(payload.send("settings", bad.as_bytes()), 400, "{bad}");
    }
    payload.post("settings", r#"{"filesystem":"","label":""}"#);

    eprintln!("=== keeping the Linux on the M.2 SSD: the UKI alone from psboot-ps5 ===");
    fs::write(p("boot/uboot-shim"), shim(2 * MIB)).unwrap();
    fs::write(p("boot/psboot.efi"), pe(3 * MIB)).unwrap();
    payload.post("settings", r#"{"boot":""}"#);
    assert!(payload.job("data-dir-boot", "{}"));
    assert!(read(&p("boot/psboot.efi")) == read(&p(DATA).join(UKI)));
    assert!(read(&p("boot/uboot-shim")) == read(&p(DATA).join(SHIM)));
    assert_eq!(payload.json("status")["installer"], false);
}

#[test]
fn boot_files_the_installer_cannot_start_from() {
    let ps5 = Ps5::new("psboot-refused");
    let p = |rel: &str| ps5.p(rel);
    fs::create_dir_all(p("fs/data")).unwrap();
    fs::write(p("fs/data/psboot.conf"), "image=ghcr.io/x/y:t\n").unwrap();
    let payload = ps5.serve(&[]);

    eprintln!("=== bytes after psboot.efi's last section: U-Boot would take them for the installer ===");
    fs::write(p("boot/psboot.efi"), [&read(&p("in/psboot.efi"))[..], b"more"].concat()).unwrap();
    assert!(!payload.job("data-dir-boot", INSTALL));
    assert!(payload.log().contains("psboot.efi does not end with its last section"));

    eprintln!("=== boot files from before UEFI: a kernel and stage-1 ===");
    fs::remove_file(p("boot/psboot.efi")).unwrap();
    fs::rename(p("boot/uboot-shim"), p("boot/bzImage")).unwrap();
    fs::write(p("boot/initrd.img"), random(MIB)).unwrap();
    assert!(!payload.job("data-dir-boot", "{}"));
    assert!(payload.log().contains("lacks uboot-shim, psboot.efi or install.img"));
    assert!(!p(DATA).exists(), "nothing written");
}

/// A loader as the ELF loader reads it: section headers at the end, none of them. Another one, not built for.
fn loaders() -> (Vec<u8>, Vec<u8>) {
    let elf = |body: Vec<u8>| {
        let mut elf = b"\x7fELF".to_vec();
        elf.resize(64, 0);
        elf.extend(body);
        let end = elf.len() as u64;
        elf[0x28..0x30].copy_from_slice(&end.to_le_bytes());
        elf
    };
    (elf(random(100)), elf(random(100)))
}

/// What the payload sent after the loader: the kernel arguments, the kernel, the initrd.
struct Sent {
    cmdline: String,
    vram: u64,
    kernel: Vec<u8>,
    initrd: Vec<u8>,
}

/// The payload's archive at the front of an initrd.
fn archive(initrd: &[u8]) -> &[u8] {
    let end = initrd.windows(11).position(|w| w == b"TRAILER!!!\0").unwrap() + 11;
    &initrd[..end.next_multiple_of(4)]
}

fn handoff(c: &mut impl Read, elf: &[u8]) -> Sent {
    let mut got = vec![0; elf.len()];
    c.read_exact(&mut got).unwrap();
    assert!(got == elf, "the loader first");
    let mut h = vec![0; 8 + 24 + 2048];
    c.read_exact(&mut h).unwrap();
    assert_eq!(&h[..8], b"PSBPS5-1");
    let n = |i: usize| u64::from_le_bytes(h[8 + 8 * i..16 + 8 * i].try_into().unwrap());
    let mut kernel = vec![0; n(0) as usize];
    c.read_exact(&mut kernel).unwrap();
    let mut initrd = vec![0; n(1) as usize];
    c.read_exact(&mut initrd).unwrap();
    let cmdline = &h[32..];
    let cmdline = String::from_utf8(cmdline[..cmdline.iter().position(|&b| b == 0).unwrap()].to_vec()).unwrap();
    Sent { cmdline, vram: n(2), kernel, initrd }
}

/// The loader's sha256 as the build that published it would have it built in.
fn sum(b: &[u8]) -> String {
    format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(b))
}

#[test]
fn start_linux() {
    let ps5 = Ps5::new("psboot-linux");
    let p = |rel: &str| ps5.p(rel);
    let (elf, old_loader) = loaders();
    ps5.reg.with(|s| s.loader = elf.clone());
    let loader = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = loader.local_addr().unwrap().to_string();
    let payload = ps5.serve(&[("PSBOOT_LOADER_SHA256", &sum(&elf)), ("PSBOOT_ELF_LOADER", &at)]);

    eprintln!("=== another folder for the boot files, and the loader looks there ===");
    payload.post("settings", r#"{"data_dir":"/data/linux2"}"#);
    assert_eq!(payload.json("status")["data_dir"], "/data/linux2/");
    assert!(payload.job("data-dir-boot", "{}"));
    assert!(read(&p("boot/uboot-shim")) == read(&p("fs/data/linux2").join(SHIM)));
    // The payload sends while the job runs: the loader reads meanwhile.
    let sent = |body: &str| {
        std::thread::scope(|t| {
            let got = t.spawn(|| {
                let (mut c, _) = loader.accept().unwrap();
                let sent = handoff(&mut c, &elf);
                c.write_all(b"Going to rest mode in 5 seconds\r\n").unwrap();
                sent
            });
            assert!(payload.job("linux", body), "{body}");
            got.join().unwrap()
        })
    };
    // The files for Linux: the archive in front of the initrd.
    let names = |a: &[u8]| String::from_utf8(pipe(&ps5.w.0, "cpio", &["-t", "--quiet"], archive(a))).unwrap();
    fs::write(p("fs/data/linux2/ps5-bt-sync.json"), r#"{"version":2,"devices":[{"peer":"AA:BB"}]}"#).unwrap();
    fs::create_dir_all(p("fs/data/linux2/lib/nxp")).unwrap();
    fs::write(p("fs/data/linux2/lib/nxp/pcieuartiw620_combo_v1.bin"), "wifi").unwrap();
    payload.post("settings", r#"{"wifi_ssid":"open","wifi_psk":"typed pass"}"#);
    let got = sent("{}");
    payload.post("settings", r#"{"wifi_ssid":"","wifi_psk":""}"#);
    assert!(got.kernel == read(&p("fs/data/linux2").join(SHIM)), "the shim, from /data");
    let uki = read(&p("fs/data/linux2").join(UKI));
    assert!(got.initrd.ends_with(&uki) && got.initrd.len() > uki.len(), "the archive, then the UKI");
    assert_eq!(got.vram, 512 << 20);
    let cmdline = fs::read_to_string(p("fs/data/linux2/cmdline.txt")).unwrap();
    assert_eq!(
        got.cmdline,
        format!("{} psboot.ps5.started_from=none", cmdline.trim_end()),
        "a start from /data says so"
    );

    assert!(until(5, || payload.log().contains("loader: Going to rest mode in 5 seconds\n")), "the loader's output");
    let a = archive(&got.initrd);
    assert_eq!(
        names(a),
        "lib\nlib/firmware\nlib/firmware/nxp\nlib/firmware/nxp/pcieuartiw620_combo_v1.bin\nps5-install.time\npsboot\npsboot/connection.json\n"
    );
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    let time: u64 = cpio_file(&ps5.w, a, "ps5-install.time").strip_suffix('\n').unwrap().parse().unwrap();
    assert!(time.abs_diff(now) < 600, "the time for the installer, in memory");
    assert_eq!(cpio_file(&ps5.w, a, "lib/firmware/nxp/pcieuartiw620_combo_v1.bin"), "wifi");
    let conn: Value = serde_json::from_str(&cpio_file(&ps5.w, a, "psboot/connection.json")).unwrap();
    let pad = json!([{
        "peer": "A0:5A:5E:01:02:03", "name": "Wireless Controller", "type": 4, "class": 0x2508,
        "key": "11111111111111111111111111111111"
    }]);
    assert_eq!(conn["devices"], pad, "the pairings from the registry, in memory");
    assert!(!p("fs/data/linux2/ps5-bt-sync.json").exists(), "a stale copy on /data is gone");
    assert_eq!(
        conn["networks"],
        json!([{ "ssid": "open", "psk": "typed pass" }, { "ssid": "home \"5G\"", "psk": "pass\\word" }]),
        "the Wi-Fi typed on the page first, each name once"
    );

    eprintln!("=== no cmdline.txt or vram.txt: the defaults ===");
    fs::rename(p("fs/data/linux2/cmdline.txt"), p("fs/data/linux2/cmdline.old")).unwrap();
    let got = sent("{}");
    let default = format!("{} psboot.ps5.started_from=none", ps5_platform::DEFAULT_CMDLINE);
    assert_eq!((got.cmdline.as_str(), got.vram), (default.as_str(), 512 << 20));
    fs::rename(p("fs/data/linux2/cmdline.old"), p("fs/data/linux2/cmdline.txt")).unwrap();

    eprintln!("=== a USB drive with a kernel and initrd.img ===");
    fs::create_dir_all(p("fs/mnt/usb0")).unwrap();
    fs::write(p("fs/mnt/usb0/bzImage"), "k").unwrap();
    fs::write(p("fs/mnt/usb0/initrd.img"), "i").unwrap();
    fs::write(p("fs/mnt/usb0/cmdline.txt"), "root=LABEL=x quiet\r\nsecond line\n").unwrap();
    fs::write(p("fs/mnt/usb0/vram.txt"), "40000000\n").unwrap();
    fs::write(p("fs/mnt/usb0/ps5-bt-sync.json"), "{}").unwrap();
    let got = sent("{}");
    assert_eq!((&got.kernel[..], got.vram), (&b"k"[..], 0x4000_0000));
    assert!(got.initrd.ends_with(b"i"));
    let names_usb = "ps5-install.time\npsboot\npsboot/connection.json\n";
    assert_eq!(names(&got.initrd), names_usb, "a USB drive: the pairings in memory, Linux reads the rest itself");
    assert!(!p("fs/mnt/usb0/ps5-bt-sync.json").exists(), "a stale copy on the USB drive is gone");
    assert_eq!(got.cmdline, "root=LABEL=x quiet");

    eprintln!("=== psboot's layout before bzImage ===");
    fs::create_dir_all(p("fs/mnt/usb0/psboot")).unwrap();
    fs::create_dir_all(p("fs/mnt/usb0/EFI/BOOT")).unwrap();
    fs::write(p("fs/mnt/usb0/psboot/uboot-shim"), "shim").unwrap();
    fs::write(p("fs/mnt/usb0/EFI/BOOT/BOOTX64.EFI"), "uki").unwrap();
    let got = sent("{}");
    assert!(got.kernel == b"shim" && got.initrd.ends_with(b"uki"));

    eprintln!("=== /data with a USB drive in: the files are /data's ===");
    let got = sent(r#"{"from":"data_dir"}"#);
    assert_eq!(got.cmdline, format!("{} psboot.ps5.started_from=none", cmdline.trim_end()));
    assert!(got.kernel == read(&p("fs/data/linux2").join(SHIM)));
    assert!(names(&got.initrd).contains("lib/firmware/nxp/pcieuartiw620_combo_v1.bin"), "Linux cannot read /data");
    assert_eq!(payload.send("linux", br#"{"from":"m2"}"#), 400);

    eprintln!("=== the previous deployment: stage-1 finds it ===");
    let once = "psboot.ps5.rollback=1";
    assert!(sent(r#"{"rollback":true}"#).cmdline.ends_with(&format!(" {once}")));

    eprintln!("=== the menu: stage-1 shows none by itself ===");
    let once = format!("psboot.menu={}", u64::MAX);
    assert!(sent(r#"{"menu":true}"#).cmdline.ends_with(&format!(" {once}")));

    eprintln!("=== kernel arguments that do not fit, and a USB drive asked for without one ===");
    fs::write(p("fs/mnt/usb0/cmdline.txt"), "x".repeat(2040)).unwrap();
    assert!(!payload.job("linux", r#"{"menu":true}"#));
    assert!(payload.log().contains("the kernel arguments do not fit the loader"));
    fs::remove_dir_all(p("fs/mnt/usb0")).unwrap();
    assert!(!payload.job("linux", r#"{"from":"usb"}"#));
    assert!(payload.log().contains("no USB drive with boot files"));

    eprintln!("=== a loader that is not the one built for ===");
    ps5.reg.with(|s| s.loader = old_loader.clone());
    assert!(!payload.job("linux", "{}"));
    assert!(payload.log().contains("not the one this payload was built for"));
}

/// A busy M.2 SSD is unmounted once more when the loader says it goes to rest mode.
#[test]
fn the_m2_ssd_busy_at_the_handoff() {
    let ps5 = Ps5::new("psboot-m2-busy");
    let (elf, _) = loaders();
    ps5.reg.with(|s| s.loader = elf.clone());
    let loader = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = loader.local_addr().unwrap().to_string();
    let payload =
        ps5.serve(&[("PSBOOT_LOADER_SHA256", &sum(&elf)), ("PSBOOT_ELF_LOADER", &at), ("PSBOOT_M2_BUSY", "1")]);
    assert!(payload.job("data-dir-boot", "{}"));
    let tries = || payload.log().matches("M.2 SSD: stays mounted").count();
    std::thread::scope(|t| {
        let got = t.spawn(|| {
            let (mut c, _) = loader.accept().unwrap();
            handoff(&mut c, &elf);
            assert_eq!(tries(), 1, "before the last byte");
            c.write_all(b"Going to rest mode in 5 seconds\r\n").unwrap();
        });
        assert!(payload.job("linux", "{}"));
        got.join().unwrap()
    });
    assert_eq!(tries(), 2, "once more at rest mode, before the job ends");
}

/// The start of Linux runs until the loader ends, and fails when it ends without going to rest mode.
#[test]
fn the_loader_ends() {
    let ps5 = Ps5::new("psboot-loader-ends");
    let (elf, _) = loaders();
    ps5.reg.with(|s| s.loader = elf.clone());
    let loader = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = loader.local_addr().unwrap().to_string();
    let payload = ps5.serve(&[("PSBOOT_LOADER_SHA256", &sum(&elf)), ("PSBOOT_ELF_LOADER", &at)]);
    assert!(payload.job("data-dir-boot", "{}"));

    eprintln!("=== the loader has the boot files and still runs: so does the job, and no other starts ===");
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|t| {
        let (loader, elf) = (&loader, &elf);
        let got = t.spawn(move || {
            let (mut c, _) = loader.accept().unwrap();
            handoff(&mut c, elf);
            c.write_all(b"[+] Linux handoff ready\r\n").unwrap();
            rx.recv().unwrap();
            c.write_all(b"Going to rest mode in 5 seconds\r\n").unwrap();
        });
        payload.post("linux", "{}");
        assert!(until(10, || payload.log().contains("loader: [+] Linux handoff ready")));
        assert_eq!(payload.json("status")["job"], "linux");
        assert_eq!(payload.send("linux", b"{}"), 409);
        assert!(payload.ends("linux").is_empty());
        tx.send(()).unwrap();
        got.join().unwrap();
    });
    assert!(until(10, || !payload.ends("linux").is_empty()));
    assert_eq!(payload.ends("linux"), ["linux: done"]);

    eprintln!("=== the loader gives up after the handoff: the job fails with its last line ===");
    let failed = std::thread::scope(|t| {
        let got = t.spawn(|| {
            let (mut c, _) = loader.accept().unwrap();
            handoff(&mut c, &elf);
            c.write_all(b"Exploit failed - Aborting\r\n\r\n").unwrap();
        });
        let ok = payload.job("linux", "{}");
        got.join().unwrap();
        !ok
    });
    assert!(failed);
    let end = payload.ends("linux").pop().unwrap();
    assert!(end.contains("ended without rest mode, its last line \"Exploit failed - Aborting\""), "{end}");
    assert!(end.ends_with("the M.2 SSD stays unmounted until the PS5 restarts"), "{end}");
}

/// A new payload takes the port over from a running one, unless a job runs there.
#[test]
fn a_new_payload_takes_over() {
    let ps5 = Ps5::new("psboot-takeover");
    let (elf, _) = loaders();
    ps5.reg.with(|s| s.loader = elf.clone());
    // An ELF loader that never takes the connection: the start of Linux waits on it.
    let loader = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = loader.local_addr().unwrap().to_string();
    let mut first = ps5.serve(&[("PSBOOT_LOADER_SHA256", &sum(&elf)), ("PSBOOT_ELF_LOADER", &at)]);
    assert!(first.job("data-dir-boot", "{}"));
    // More than the connection holds unread.
    fs::write(ps5.p(DATA).join(UKI), random(64 * MIB)).unwrap();
    first.post("linux", "{}");
    assert_eq!(first.json("status")["job"], "linux");

    eprintln!("=== a job runs: no other starts, and a new payload leaves it be ===");
    assert_eq!(first.send("reinstall", erase("{}").as_bytes()), 409);
    let port = first.port.to_string();
    let mut second = ps5.spawn("log-second", Some(&ps5.reg.url), &[("PSBOOT_PORT", &port)]);
    assert!(until(10, || second.exited()), "the new payload gives up");
    assert!(!first.exited() && first.json("status")["job"] == "linux");

    eprintln!("=== no job: the running payload quits for the new one ===");
    drop(loader);
    assert!(until(30, || first.json("status")["job"].is_null()), "the start of Linux fails");
    let second = ps5.spawn("log-second", Some(&ps5.reg.url), &[("PSBOOT_PORT", &port)]).up();
    assert!(until(10, || first.exited()));
    assert!(first.log().contains("a new psboot takes over"));
    assert_eq!(second.port, first.port);
}

#[test]
fn updating_the_boot_files() {
    let ps5 = Ps5::new("psboot-boot-files");
    let p = |rel: &str| ps5.p(rel);
    fs::create_dir_all(p("fs/data")).unwrap();
    fs::write(p("fs/data/psboot.conf"), "image=ghcr.io/x/y:t\ndryrun=1\n").unwrap();
    let payload = ps5.serve(&[]);
    assert!(payload.job("data-dir-boot", INSTALL));

    eprintln!("=== the USB drive and /data ===");
    fs::write(p("boot/uboot-shim"), shim(2 * MIB)).unwrap();
    fs::write(p("boot/psboot.efi"), pe(3 * MIB)).unwrap();
    fs::write(p("boot/install.img"), pipe(&ps5.w.0, "zstd", &["-q", "-c"], &random(5 * MIB))).unwrap();
    fs::create_dir_all(p(USB).join("EFI/BOOT")).unwrap();
    for (f, to) in [("uboot-shim", "bzImage"), ("psboot.efi", UKI), ("cmdline.txt", "cmdline.txt")] {
        fs::copy(p(&format!("in/{f}")), p(USB).join(to)).unwrap();
    }
    // An installer from before the UKI's place was the only one: the loader does not start it, so it is not read.
    fs::copy(p(DATA).join(UKI), p(USB).join("initrd.img")).unwrap();
    assert!(payload.job("boot-files", r#"{"ref":"pr-7"}"#));
    assert!(ps5.manifest("pr-7"));
    for (f, to) in [("uboot-shim", SHIM), ("psboot.efi", UKI), ("install.img", "install.img")] {
        assert!(read(&p(&format!("boot/{f}"))) == read(&p(USB).join(to)), "{f}");
    }
    assert!(read(&p(USB).join("initrd.img")).starts_with(b"070701"), "left as it was");
    assert!(read(&p("in/cmdline.txt")) == read(&p("fs/mnt/usb0/cmdline.txt")));
    assert!(read(&p("boot/uboot-shim")) == read(&p(DATA).join(SHIM)));
    assert!(has(&ps5.installer_conf(DATA), "dryrun=1"), "/data's installer waits on, on the new UKI");

    eprintln!("=== an installer waiting on the USB drive stays, with its settings ===");
    fs::copy(p(DATA).join(UKI), p(USB).join(UKI)).unwrap();
    fs::write(p("fs/data/psboot.conf"), "image=ghcr.io/x/y:t\n").unwrap();
    fs::write(p("boot/psboot.efi"), pe(2 * MIB)).unwrap();
    fs::write(p("boot/install.img"), pipe(&ps5.w.0, "zstd", &["-q", "-c"], &random(4 * MIB))).unwrap();
    assert!(payload.job("boot-files", "{}"));
    assert!(has(&ps5.installer_conf(USB), "dryrun=1"), "as they were");
    assert!(!has(&ps5.installer_conf(DATA), "dryrun=1"), "/data's: as /data/psboot.conf has them now");
    assert!(read(&p("boot/uboot-shim")) == read(&p(USB).join(SHIM)));

    eprintln!("=== /data without an installer: the UKI alone ===");
    fs::copy(p("in/psboot.efi"), p(DATA).join(UKI)).unwrap();
    assert!(payload.job("boot-files", r#"{"ref":"ghcr.io/someone/psboot-ps5:pr-8"}"#));
    assert!(ps5.manifest("pr-8"));
    assert!(read(&p("boot/psboot.efi")) == read(&p(DATA).join(UKI)));
    assert!(read(&p("boot/uboot-shim")) == read(&p(DATA).join(SHIM)));

    eprintln!("=== a new start of the payload: /data follows its tag when psboot-ps5 has other files ===");
    drop(payload);
    fs::write(p("boot/uboot-shim"), shim(MIB)).unwrap();
    let payload = ps5.serve(&[]);
    assert!(until(10, || payload.log().contains("psboot ")));
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(!payload.log().contains("boot-files: start"), "not with a USB drive: the loader starts its files");
    drop(payload);
    fs::rename(p(USB), p("usb-out")).unwrap();
    let payload = ps5.serve(&[]);
    assert!(until(30, || read(&p(DATA).join(SHIM)) == read(&p("boot/uboot-shim"))), "/data followed");
    assert!(until(30, || payload.json("status")["job"].is_null()));
    drop(payload);
    let payload = ps5.serve(&[]);
    assert!(until(10, || payload.log().contains("psboot ")));
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(!payload.log().contains("boot-files: start"), "nothing new: nothing got");
    fs::remove_dir_all(p("usb-out")).unwrap();
    fs::remove_dir_all(p("fs/data/ps5-linux")).unwrap();
    assert!(!payload.job("boot-files", "{}"), "nowhere to update");
}

#[test]
fn the_boot_files_the_image_list_pins() {
    let ps5 = Ps5::new("psboot-boot-pin");
    let p = |rel: &str| ps5.p(rel);
    fs::create_dir_all(p("fs/data")).unwrap();
    fs::write(p("fs/data/psboot.conf"), "image=ghcr.io/x/y:t\n").unwrap();
    let payload = ps5.serve(&[]);
    assert!(payload.job("data-dir-boot", INSTALL));
    assert!(payload.log().contains("the image list pins no boot files: ghcr.io/psboot-dev/psboot-ps5:latest"));
    drop(payload);
    let pin = |ps5: &Ps5| {
        let d = ps5.reg.with(|s| sha256(&s.boot_manifest()));
        let mut c: Value = serde_json::from_str(&ps5.reg.with(|s| s.images.clone())).unwrap();
        c["platforms"]["ps5"]["boot_files"] = json!(format!("ghcr.io/test/psboot-ps5@{d}"));
        ps5.reg.with(|s| s.images = c.to_string());
        d
    };
    let start = || {
        let payload = ps5.serve(&[]);
        assert!(until(30, || payload.log().contains("boot files in") || payload.log().contains("boot-files: done")));
        assert!(until(30, || payload.json("status")["job"].is_null()));
        payload
    };

    eprintln!("=== a pin: /data's boot files follow it, and the page says from what to what ===");
    let d = pin(&ps5);
    let payload = start();
    assert!(ps5.manifest(&d));
    let said = payload.json("status")["boot_replaced"].as_str().unwrap().to_string();
    assert!(
        said.ends_with(&format!(": ghcr.io/psboot-dev/psboot-ps5:latest -> ghcr.io/test/psboot-ps5@{d}")),
        "{said}"
    );
    assert!(payload.log().contains(&said));
    drop(payload);

    eprintln!("=== files that are not the pinned digest's: nothing replaced ===");
    let old = read(&p(DATA).join(SHIM));
    fs::write(p("boot/uboot-shim"), shim(2 * MIB)).unwrap();
    let payload = start();
    assert!(payload.log().contains("not checked:") && payload.log().contains("the manifest's digest is"));
    assert!(read(&p(DATA).join(SHIM)) == old);
    assert!(payload.json("status")["boot_replaced"].is_null());

    eprintln!("=== a new pin with boot_follow off: kept, and the log says so ===");
    payload.post("settings", r#"{"boot_follow":false}"#);
    assert_eq!(payload.json("status")["install"]["boot_follow"], false);
    drop(payload);
    let d2 = pin(&ps5);
    let payload = start();
    assert!(payload.log().contains(&format!(
        "kept, as boot_follow=0 says, not replaced: ghcr.io/test/psboot-ps5@{d} -> ghcr.io/test/psboot-ps5@{d2}"
    )));
    assert!(read(&p(DATA).join(SHIM)) == old);

    eprintln!("=== and on again ===");
    payload.post("settings", r#"{"boot_follow":true}"#);
    drop(payload);
    let payload = start();
    assert!(until(30, || read(&p(DATA).join(SHIM)) == read(&p("boot/uboot-shim"))));
    assert!(
        payload.json("status")["boot_replaced"]
            .as_str()
            .unwrap()
            .ends_with(&format!("@{d} -> ghcr.io/test/psboot-ps5@{d2}"))
    );
}

#[test]
fn the_images_to_pick_from() {
    let ps5 = Ps5::new("psboot-images");
    let payload = ps5.serve(&[]);
    assert!(until(30, || payload.json("images")["pending"].is_null()), "the lookup has a thread of its own");
    let images: Vec<String> = payload.json("images")["images"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["ref"].as_str().unwrap().to_string())
        .collect();
    let tags = ["bazzite:latest", "aurora:latest", "bluefin:stable", "bluefin:lts", "fedora-kinoite:latest"];
    assert_eq!(
        images,
        tags.into_iter().chain(["fedora-kinoite:44", "fedora-kinoite:43"]).map(ghcr).collect::<Vec<_>>()
    );
    assert_eq!(payload.json("status")["default_image"], ghcr("bazzite:latest"));

    eprintln!("=== a name alone is the list's, and the installer gets the image as the list names it ===");
    payload.post("settings", r#"{"image":"ps5-bluefin:lts"}"#);
    assert_eq!(payload.json("status")["install"]["image"], ghcr("bluefin:lts"));
    assert!(payload.job("data-dir-boot", INSTALL));
    let conf = ps5.installer_conf(DATA);
    assert!(has(&conf, &format!("image={}", ghcr("bluefin:lts"))), "{conf}");

    eprintln!("=== another catalog version: one line, nothing offered ===");
    ps5.reg.with(|s| s.images = json!({"ps5": {"prefix": ghcr(""), "images": [{"name": "bazzite"}]}}).to_string());
    let payload = ps5.serve(&[]);
    assert!(until(30, || payload.json("images")["pending"].is_null()));
    let e = payload.json("images")["error"].as_str().unwrap().to_string();
    assert!(e.ends_with("/images.json: catalog version none, this reads version 3"), "{e}");
}

#[test]
fn boot_files_from_ghcr() {
    // Empty where the tag is not there yet, as in the run that first makes the package.
    let Some(boot) = std::env::var("GHCR_BOOT").ok().filter(|b| !b.is_empty()) else { return };
    let ps5 = Ps5::new("psboot-ghcr");
    let payload = ps5.start(None, &[]);
    fs::create_dir_all(ps5.p("fs/data")).unwrap();
    fs::write(ps5.p("fs/data/psboot.conf"), format!("image=ghcr.io/x/y\nboot={boot}\n")).unwrap();
    assert!(payload.job("data-dir-boot", INSTALL));
    assert_eq!(&read(&ps5.p(DATA).join(SHIM))[0x202..0x206], b"HdrS");
}

#[test]
fn an_image_store_on_a_usb_drive() {
    let ps5 = Ps5::new("psboot-store");
    let image = Oci::new("test/ps5-bazzite", "latest", &[random(2 * MIB), random(5000)]);
    let runtime = Oci::new(RUNTIME_REPO, "1", &[random(MIB)]);
    let mut c = catalog(&runtime_ref(&runtime.digest));
    c["platforms"]["ps5"]["images"][0]["digest"] = json!(image.digest);
    ps5.reg.with(|s| {
        s.oci = vec![image.clone(), runtime.clone()];
        s.images = c.to_string();
    });
    for d in ["usb0", "usb1"] {
        fs::create_dir_all(ps5.p(&format!("fs/mnt/{d}"))).unwrap();
    }
    fs::copy(ps5.p("in/uboot-shim"), ps5.p("fs/mnt/usb0/bzImage")).unwrap();
    let payload = ps5.serve(&[]);
    assert_eq!(
        payload.json("status")["usb_folders"],
        json!([{"dir": "/mnt/usb0", "boot": true, "store": false}, {"dir": "/mnt/usb1", "boot": false, "store": false}])
    );

    eprintln!("=== not the USB drive with Linux, nor a folder that is not a USB drive's ===");
    for to in ["/mnt/usb0", "/mnt/usb2", "/data", "/mnt/usb1/.."] {
        assert_eq!(payload.send("store", json!({"image": "bazzite", "to": to}).to_string().as_bytes()), 400, "{to}");
    }

    eprintln!("=== the image and the runtime by their digests, the catalog beside the image ===");
    assert!(payload.job("store", r#"{"image":"bazzite","to":"/mnt/usb1"}"#));
    let top = ps5.p("fs/mnt/usb1");
    let s = psboot_registry::store::Store::open(&top, "ps5").unwrap();
    for (o, name) in [(&image, "bazzite-latest"), (&runtime, "runtime")] {
        let dir = s.holding(&o.digest).unwrap();
        assert_eq!(dir.file_name().unwrap().to_str().unwrap(), format!("{name}-{}", &o.digest[7..19]));
        psboot_registry::store::check(&dir, &o.digest).unwrap();
    }
    let (found, bad) = s.image(&ghcr("bazzite:latest"));
    let (dir, stored) = found.unwrap();
    assert_eq!(
        (stored.digest, stored.runtime, bad.len()),
        (image.digest.clone(), Some(runtime_ref(&runtime.digest)), 0)
    );
    assert_eq!(fs::read_to_string(dir.join("catalog.json")).unwrap(), c.to_string());
    assert!(!top.join("psboot/images/catalog.json").exists());
    assert!(payload.log().contains("/mnt/usb1: taken for FAT"));
    assert_eq!(payload.json("status")["usb_folders"][1]["store"], true);
    let asked = ps5.reg.with(|s| std::mem::take(&mut s.blobs_asked).len());
    assert_eq!(asked, image.blobs.len() + runtime.blobs.len());

    eprintln!("=== again: what is there is left as it is ===");
    assert!(payload.job("store", r#"{"image":"bazzite","to":"/mnt/usb1"}"#));
    assert_eq!(payload.log().matches("already; left as it is").count(), 2);
    assert_eq!(ps5.reg.with(|s| s.blobs_asked.len()), 0);

    eprintln!("=== an image the catalog has no digest for yet ===");
    assert!(!payload.job("store", r#"{"image":"bluefin:lts","to":"/mnt/usb1"}"#));
    assert!(payload.log().contains("the catalog has no digest for it yet"));
}

/// The runtime as images publishes it, named by its index's digest: "Download to the USB drive" stores the index, its
/// amd64 manifest and that one's blobs, found and checked by the index's digest.
#[test]
fn an_image_store_with_the_runtime_by_its_index() {
    let ps5 = Ps5::new("psboot-store-index");
    let image = Oci::new("test/ps5-bazzite", "latest", &[random(MIB)]);
    let runtime = Oci::runtime_index("1", random(MIB));
    let amd64 = &runtime.children[0];
    let mut c = catalog(&runtime_ref(&runtime.digest));
    c["platforms"]["ps5"]["images"][0]["digest"] = json!(image.digest);
    ps5.reg.with(|s| {
        s.oci = vec![image.clone(), runtime.clone()];
        s.images = c.to_string();
    });
    fs::create_dir_all(ps5.p("fs/mnt/usb1")).unwrap();
    let payload = ps5.serve(&[]);
    assert!(payload.job("store", r#"{"image":"bazzite","to":"/mnt/usb1"}"#));
    let s = psboot_registry::store::Store::open(&ps5.p("fs/mnt/usb1"), "ps5").unwrap();
    let dir = s.holding(&runtime.digest).unwrap();
    assert_eq!(dir.file_name().unwrap().to_str().unwrap(), format!("runtime-{}", &runtime.digest[7..19]));
    psboot_registry::store::check(&dir, &runtime.digest).unwrap();
    let blob = |d: &str| dir.join(format!("blobs/sha256/{}", &d[7..]));
    assert!(blob(&amd64.digest).exists() && !blob(&runtime.children[1].digest).exists());
    let (found, _) = s.image(&ghcr("bazzite:latest"));
    assert_eq!(found.unwrap().1.runtime, Some(runtime_ref(&runtime.digest)));
    let mut want: Vec<String> = image.blobs.iter().chain(&amd64.blobs).map(|b| b.0.clone()).collect();
    let mut asked = ps5.reg.with(|s| std::mem::take(&mut s.blobs_asked));
    want.sort();
    asked.sort();
    assert_eq!(asked, want, "the image's and the amd64 runtime's blobs only");
}

/// Saves from two devices at once each keep their key.
#[test]
fn settings_saved_at_once() {
    let ps5 = Ps5::new("psboot-saves");
    let payload = ps5.serve(&[]);
    let keys = [
        ("image", "ghcr.io/x/y:t"),
        ("boot", "pr-1"),
        ("filesystem", "xfs"),
        ("backend", "composefs"),
        ("label", "mine"),
        ("usb_data_gib", "8"),
        ("data_dir", "/data/linux2"),
        ("wifi_ssid", "home"),
    ];
    std::thread::scope(|t| {
        for (k, v) in keys {
            let payload = &payload;
            t.spawn(move || (0..20).for_each(|_| drop(payload.post("settings", &json!({ k: v }).to_string()))));
        }
    });
    let conf = fs::read_to_string(ps5.p("fs/data/psboot.conf")).unwrap();
    for (k, v) in keys {
        assert!(has(&conf, &format!("{k}={v}")), "{k}: {conf}");
    }
}

#[test]
fn the_data_partition_setting() {
    let ps5 = Ps5::new("psboot-usb-data");
    let payload = ps5.serve(&[]);
    for bad in ["6.5", "0", "-1", "lots"] {
        assert_eq!(payload.send("settings", json!({"usb_data_gib": bad}).to_string().as_bytes()), 400, "{bad}");
    }
    payload.post("settings", r#"{"image":"bazzite","usb_data_gib":" 64 "}"#);
    assert_eq!(payload.json("status")["install"]["usb_data_gib"], "64");
    assert!(payload.job("data-dir-boot", INSTALL));
    assert!(has(&ps5.installer_conf(DATA), "usb_data_gib=64"));
    payload.post("settings", r#"{"usb_data_gib":""}"#);
    assert!(payload.json("status")["install"]["usb_data_gib"].is_null());
}
