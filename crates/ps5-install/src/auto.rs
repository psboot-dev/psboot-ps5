//! The installer stage-1 runs (README): the M.2 SSD, or with target=usb the USB drive, with usb_size=<bytes> the
//! one of that size, partitioned when it is not yet. Exit 2: no network, stage-1 reboots.
use crate::config::{Fat, config};
use crate::m2::M2;
use crate::net::{ADDR, network, write_private};
use crate::root::Root;
use crate::target::{self, Target};
use crate::usb::Usb;
use crate::{Res, log, me};
use ps5_platform::conf::{get, on};
use ps5_platform::root::CONNECTION;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio, exit};
use std::thread::sleep;
use std::time::Duration;

pub const LOG: &str = "/tmp/ps5-install.log";
/// The progress page's.
const PORT: u16 = 8085;
/// Lines of the installer's and the kernel's log on the progress page.
const PAGE_LOG_LINES: usize = 80;
const PAGE_KERNEL_LINES: usize = 30;
const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);
/// syslog(2)'s actions.
const SYSLOG_ACTION_READ_ALL: libc::c_int = 3;
const SYSLOG_ACTION_SIZE_BUFFER: libc::c_int = 10;
/// The time in unix seconds, which the payload puts at the root of the initramfs it hands over.
const TIME: &str = "/ps5-install.time";
/// For serve-log, its own process: the token every request needs, the page's cancel request and the step the install
/// is in when that step writes to the disk.
const TOKEN: &str = "/run/ps5-install.token";
const CANCEL: &str = "/run/ps5-install.cancel";
const STEP: &str = "/run/ps5-install.step";
/// Where the image comes from, for the page.
const FROM: &str = "/run/ps5-install.from";
const TOKEN_LEN: usize = 8;
const TOKEN_CHARS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
const REQUEST_HEAD_MAX: u64 = 8192;
const FORBIDDEN: &str = "403 Forbidden";
const NO_TOKEN: &str = "<!doctype html><p>Open the address the TV shows, with its token after ?token=.";
/// After a wrong token: guessing one takes long.
const BAD_TOKEN_DELAY: Duration = Duration::from_secs(1);

pub fn offline(msg: &str) -> ! {
    log(msg);
    exit(2)
}

pub fn run(root: &str) -> Res {
    if let Ok(f) = File::create(LOG) {
        let _ = crate::LOG_FILE.set(f);
    }
    for f in [CANCEL, STEP, FROM] {
        let _ = fs::remove_file(f);
    }
    let path = &config().settings;
    let conf = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let conf = conf.as_str();
    let dry = on(conf, "dryrun");
    let mut dest = destination(conf)?;
    let label = get(conf, "label").unwrap_or(dest.name());
    let (fs, backend) = (get(conf, "filesystem").unwrap_or(""), get(conf, "backend").unwrap_or(""));
    let mut r = Root::parse(fs, label, backend, get(conf, "runtime").map(String::from))?;
    if dry {
        log("dryrun: image stores, the network and ghcr.io only; nothing is written");
    } else if root != format!("LABEL={label}") && root != format!("PARTLABEL={}", dest.name()) {
        return Err(format!("psboot.root is {root}, not LABEL={label}; not installing"));
    }
    let image = get(conf, "image").ok_or("no image= in the installer settings")?;
    load_modules();
    // Nothing is written before the image and the runtime are known to be there: the drive found now, made ready in
    // finish. A dry run looks at no drive.
    if !dry {
        dest.find(image, &r)?;
    }
    r.look_in_stores(image, &dest.parts())?;
    let _ = fs::write(FROM, r.stored.image_from(image));
    // Read at Start Linux: newer than time= from when the payload wrote the settings.
    let time = fs::read_to_string(TIME).ok().map(|t| t.trim().to_string());
    let later = |t: &&str| t.parse().is_ok_and(|t: u64| now() < t);
    if let Some(t) = time.as_deref().filter(later).or(get(conf, "time").filter(later))
        && let Ok(o) = Command::new("date").args(["-u", "-s", &format!("@{t}")]).output()
    {
        log(&format!("clock set to {}", String::from_utf8_lossy(&o.stdout).trim()));
    }
    let handed = handed_wifi();
    let (ssid, psk) = match get(conf, "wifi_ssid") {
        Some(s) => (Some(s), get(conf, "wifi_psk")),
        None => handed.as_ref().map_or((None, None), |(s, p)| (Some(s.as_str()), p.as_deref())),
    };
    let missing = r.stored.missing(image);
    let Some((up, wifi)) = network(ssid, psk) else {
        let check =
            format!("check the Wi-Fi{} or plug in the ethernet cable", ssid.map_or(String::new(), |s| format!(" {s}")));
        if missing.is_empty() {
            log(&format!(
                "no network ({check} for the progress page): none needed, the image and the runtime are in image stores"
            ));
            return finish(dest.as_mut(), image, dry, &r);
        }
        offline(&format!("no network: {check}. {} not in an image store: {STORE_HOW}", missing.join(" and ")));
    };
    let addr = fs::read_to_string(ADDR).ok();
    log(&format!("network on {up}: {}", addr.as_deref().unwrap_or("?")));
    // Its own process: the log stays there when the install fails.
    if Command::new(me())
        .arg("serve-log")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
    {
        let url = format!("http://{}:{PORT}/", addr.as_deref().unwrap_or("?"));
        log(&format!("progress: {url}"));
        // On the TV only: the log is on the page.
        match new_token() {
            Ok(t) => println!("ps5-install: progress page: {url}?token={t}"),
            Err(e) => log(&format!("{TOKEN}: {e}; no progress page")),
        }
    }
    if dry {
        if let Some((what, e)) = r.look_up_the_rest(image).first() {
            offline(&format!("dryrun: could not look {what} up: {e}"));
        }
        let via = wifi.filter(|w| *w == up).and(ssid).map_or(String::new(), |s| format!("the Wi-Fi {s} and "));
        let works = if missing.is_empty() { "image stores".to_string() } else { format!("{via}ghcr.io") };
        log(&format!("dryrun: {works} work. Remove dryrun= and get the boot files again to install"));
        return Ok(());
    }
    finish(dest.as_mut(), image, dry, &r)
}

/// How to have an image and the runtime without the network.
pub const STORE_HOW: &str = "store them on a USB drive beforehand (the payload's \"Download to the USB drive for an \
offline install\", or ps5-install store IMAGE --to DRIVE in Linux)";

/// The install, once what no store has is looked up: the drive made ready, then the root.
fn finish(dest: &mut dyn Target, image: &str, dry: bool, r: &Root) -> Res {
    if dry {
        log(
            "dryrun: the image and the runtime are in image stores. Remove dryrun= and get the boot files again to install",
        );
        return Ok(());
    }
    if let Some((what, e)) = r.look_up_the_rest(image).first() {
        return Err(format!("{what}: {e}; it is in no image store either"));
    }
    dest.prepare(image, r)?;
    target::install(dest, image, true, r).map_err(|e| format!("{e}; install failed, start the loader again to retry"))
}

/// The disk the settings name. Never a default: the M.2 SSD is erased when it has no Linux yet.
fn destination(conf: &str) -> Res<Box<dyn Target>> {
    match get(conf, "target") {
        Some("m2") => Ok(Box::new(M2::new(Fat::None))),
        Some("usb") => {
            let size =
                get(conf, "usb_size").map(|s| s.parse().map_err(|_| format!("usb_size={s}: not a size in bytes")));
            let gib = get(conf, "usb_data_gib")
                .map(|g| g.parse::<u64>().map_err(|_| format!("usb_data_gib={g}: not a number")));
            Ok(Box::new(Usb::new(size.transpose()?, gib.transpose()?.unwrap_or(0) << 30)))
        }
        t => Err(format!(
            "the installer settings have target={}, not target=m2 or target=usb; update the payload and get the \
             installer again",
            t.unwrap_or("")
        )),
    }
}

/// A new token for the progress page, readable by root only.
fn new_token() -> Res<String> {
    let mut random = File::open("/dev/urandom").map_err(|e| e.to_string())?;
    let mut bytes = std::iter::from_fn(|| {
        let mut b = [0u8];
        random.read_exact(&mut b).ok().map(|_| b[0])
    });
    let t = token_from(&mut bytes).ok_or("/dev/urandom ran out")?;
    let _ = fs::create_dir_all("/run");
    write_private(TOKEN, &t).map_err(|e| e.to_string())?;
    Ok(t)
}

/// TOKEN_LEN of TOKEN_CHARS, each as likely: bytes past the last whole multiple of their count are drawn again.
fn token_from(random: &mut impl Iterator<Item = u8>) -> Option<String> {
    let n = TOKEN_CHARS.len();
    let fair = 256 - 256 % n;
    let mut fair_bytes = random.filter(|&b| (b as usize) < fair);
    (0..TOKEN_LEN).map(|_| fair_bytes.next().map(|b| TOKEN_CHARS[b as usize % n] as char)).collect()
}

/// A safe point between steps: stops the install when the page asked to.
pub fn cancel_point() -> Res {
    match Path::new(CANCEL).exists() {
        true => Err("cancelled from the progress page".into()),
        false => Ok(()),
    }
}

/// A step that writes to the disk, which the page's cancel waits for. Ends when dropped.
pub struct Step;

impl Step {
    pub fn start(what: &str) -> Res<Step> {
        cancel_point()?;
        let _ = fs::write(STEP, what);
        Ok(Step)
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        let _ = fs::remove_file(STEP);
    }
}

/// The first Wi-Fi network the loader handed over in memory: the one PS5 OS uses.
fn handed_wifi() -> Option<(String, Option<String>)> {
    let j: serde_json::Value = serde_json::from_str(&fs::read_to_string(Path::new("/").join(CONNECTION)).ok()?).ok()?;
    let n = j["networks"].as_array()?.first()?;
    Some((n["ssid"].as_str()?.to_string(), n["psk"].as_str().map(String::from)))
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn load_modules() {
    for m in ps5_platform::kmod::load("installer.list") {
        log(&format!("could not load {m}"));
    }
}

/// The kernel's log, as dmesg shows it.
fn kernel_log() -> String {
    let size = unsafe { libc::klogctl(SYSLOG_ACTION_SIZE_BUFFER, std::ptr::null_mut(), 0) }.max(0) as usize;
    let mut b = vec![0u8; size];
    let n = unsafe { libc::klogctl(SYSLOG_ACTION_READ_ALL, b.as_mut_ptr().cast(), size as _) }.max(0) as usize;
    let log = String::from_utf8_lossy(&b[..n]);
    // Each line starts with its level, as <6>.
    let lines = log.lines().map(|l| l.strip_prefix('<').and_then(|l| l.split_once('>')).map_or(l, |(_, l)| l));
    lines.collect::<Vec<_>>().join("\n")
}

/// The last n lines, for HTML.
fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n").replace('&', "&amp;").replace('<', "&lt;")
}

/// The token, when the request's query has the right one.
fn token(query: &str) -> Option<String> {
    let t = fs::read_to_string(TOKEN).ok()?.trim().to_string();
    if t.is_empty() {
        return None;
    }
    query.split('&').any(|kv| kv.strip_prefix("token=") == Some(t.as_str())).then_some(t)
}

/// A Host that is an address or localhost: a page under another name (DNS rebinding) gets nothing.
fn host_ok(host: Option<&str>) -> bool {
    let Some(host) = host.map(str::trim) else { return false };
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split_once(']').map_or("", |(a, _)| a),
        None => host.rsplit_once(':').map_or(host, |(h, _)| h),
    };
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok()
}

fn page(path: &str, token: &str) -> (&'static str, Vec<u8>) {
    let text = |f: &str| String::from_utf8_lossy(&fs::read(f).unwrap_or_default()).replace('\r', "\n");
    match path {
        "/log.txt" => ("text/plain", text(LOG).into_bytes()),
        "/kernel.txt" => ("text/plain", kernel_log().into_bytes()),
        _ => {
            let (last, kernel) = (tail(&text(LOG), PAGE_LOG_LINES), tail(&kernel_log(), PAGE_KERNEL_LINES));
            let from =
                fs::read_to_string(FROM).map_or(String::new(), |f| format!("<p>Installing {}.</p>", tail(&f, 1)));
            let running = !installers().is_empty();
            let cancel = match (running, Path::new(CANCEL).exists()) {
                (true, false) => format!("<button formaction=\"cancel?token={token}\">Cancel the install</button> "),
                _ => String::new(),
            };
            let buttons = format!(
                "<form method=\"post\">{cancel}\
                 <button formaction=\"reboot?token={token}\">Restart into the PS5 OS</button></form>"
            );
            let cancelling = match (running && Path::new(CANCEL).exists(), fs::read_to_string(STEP)) {
                (false, _) => String::new(),
                (true, Ok(step)) => format!("<p>Cancelling: the install stops after {}.</p>", tail(&step, 1)),
                (true, Err(_)) => "<p>Cancelling: the install stops before its next step.</p>".to_string(),
            };
            let html = format!(
                "<!doctype html><meta charset=\"utf-8\"><meta http-equiv=\"refresh\" content=\"10\">\
                 <title>PS5 Linux install</title>{from}<pre>{last}</pre>{cancelling}{buttons}\
                 <h3>Kernel</h3><pre>{kernel}</pre>\
                 <p><a href=\"log.txt?token={token}\">whole log</a> · \
                 <a href=\"kernel.txt?token={token}\">kernel log</a></p>"
            );
            ("text/html", html.into_bytes())
        }
    }
}

/// What the page did: in the log, and on the screen.
fn note(msg: &str) {
    let line = format!("ps5-install: {msg}\n");
    for f in [LOG, "/dev/console"] {
        if let Ok(mut f) = fs::OpenOptions::new().append(true).open(f) {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// The running installs: this program's `auto`.
fn installers() -> Vec<i32> {
    let me = me();
    let name = me.file_name();
    let ours = |p: i32| {
        let c = fs::read(format!("/proc/{p}/cmdline")).unwrap_or_default();
        let mut a = c.split(|&b| b == 0);
        let exe = a.next().map(|e| Path::new(OsStr::from_bytes(e)).file_name());
        exe.flatten() == name && a.next() == Some(b"auto")
    };
    let pids = fs::read_dir("/proc").into_iter().flatten().flatten();
    pids.filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|&p| ours(p)).collect()
}

/// The install stops at its next safe point (see [`cancel_point`]): a step that writes to the disk finishes.
fn cancel() {
    if installers().is_empty() || File::create(CANCEL).is_err() {
        return;
    }
    match fs::read_to_string(STEP) {
        Ok(step) => note(&format!("cancelled from the progress page; stopping after {step}")),
        Err(_) => note("cancelled from the progress page; stopping before the next step"),
    }
}

/// A firmware reboot: the PS5 OS starts.
fn reboot() {
    note("restarting into the PS5 OS from the progress page");
    unsafe {
        libc::sync();
        libc::reboot(libc::LINUX_REBOOT_CMD_RESTART);
    }
}

/// The request line and the Host header; None for a request that does not end its head within the limit.
fn request_head(mut r: impl BufRead) -> Option<(String, Option<String>)> {
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut host = None;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).ok()? == 0 {
            return None;
        }
        let h = h.trim_end();
        if h.is_empty() {
            return Some((line.trim_end().to_string(), host));
        }
        if let Some((k, v)) = h.split_once(':')
            && k.eq_ignore_ascii_case("host")
        {
            host = Some(v.trim().to_string());
        }
    }
}

fn reply(s: &mut TcpStream, status: &str, kind: &str, body: &[u8]) {
    let head =
        format!("HTTP/1.0 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\n\r\n", body.len());
    let _ = s.write_all(head.as_bytes()).and_then(|_| s.write_all(body));
}

pub fn serve_log() -> Res {
    let l = TcpListener::bind(("0.0.0.0", PORT)).map_err(|e| format!("port {PORT}: {e}"))?;
    for mut s in l.incoming().flatten() {
        let _ = s.set_read_timeout(Some(CLIENT_TIMEOUT));
        let _ = s.set_write_timeout(Some(CLIENT_TIMEOUT));
        let Some((line, host)) = request_head(BufReader::new((&s).take(REQUEST_HEAD_MAX))) else {
            continue;
        };
        if !host_ok(host.as_deref()) {
            reply(&mut s, FORBIDDEN, "text/plain", b"");
            continue;
        }
        let mut w = line.split(' ');
        let (method, target) = (w.next().unwrap_or(""), w.next().unwrap_or("/"));
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let token = token(query);
        if token.is_none() && (method == "POST" || query.contains("token=")) {
            sleep(BAD_TOKEN_DELAY);
        }
        let Some(t) = token else {
            reply(&mut s, FORBIDDEN, "text/html", if method == "POST" { b"" } else { NO_TOKEN.as_bytes() });
            continue;
        };
        if method == "POST" {
            let head = format!("HTTP/1.0 303 See Other\r\nLocation: /?token={t}\r\nContent-Length: 0\r\n\r\n");
            let _ = s.write_all(head.as_bytes());
            let _ = s.flush();
            match path {
                "/cancel" => cancel(),
                "/reboot" => reboot(),
                _ => {}
            }
            continue;
        }
        let (kind, body) = page(path, &t);
        reply(&mut s, "200 OK", kind, &body);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ps5_platform::root::{M2_ROOT, USB_ROOT};

    #[test]
    fn the_target_is_named() {
        let name = |conf: &str| destination(conf).map(|d| d.name());
        assert_eq!(name("image=x\ntarget=m2\n"), Ok(M2_ROOT));
        assert_eq!(name("image=x\ntarget=usb\n"), Ok(USB_ROOT));
        assert_eq!(name("image=x\ntarget=usb\nusb_size=32017047552\n"), Ok(USB_ROOT));
        assert_eq!(name("target=usb\nusb_size=32G\n"), Err("usb_size=32G: not a size in bytes".into()));
        assert_eq!(name("target=usb\nusb_size=1\nusb_data_gib=64\n"), Ok(USB_ROOT));
        assert_eq!(name("target=usb\nusb_data_gib=6.5\n"), Err("usb_data_gib=6.5: not a number".into()));
        for conf in ["image=x\n", "image=x\ntarget=\n", "image=x\ntarget=M2\n", "target=sda\n"] {
            assert!(name(conf).is_err_and(|e| e.contains("update the payload")), "{conf}");
        }
    }

    #[test]
    fn every_token_character_is_as_likely() {
        let mut counts = [0usize; 256];
        let mut all = (0..=255u8).cycle().take(256 * TOKEN_LEN);
        while let Some(t) = token_from(&mut all) {
            t.bytes().for_each(|c| counts[c as usize] += 1);
        }
        let used: Vec<usize> = counts.into_iter().filter(|&n| n > 0).collect();
        assert_eq!(used.len(), TOKEN_CHARS.len());
        assert!(used.iter().all(|&n| n == used[0]), "{used:?}");
        // Bytes from 248 on are drawn again; none left: no token.
        let mut high = [248u8, 255, 0, 30, 31].into_iter().chain(std::iter::repeat_n(1, TOKEN_LEN - 3));
        assert_eq!(token_from(&mut high).as_deref(), Some("a9abbbbb"));
        assert_eq!(token_from(&mut [1u8; TOKEN_LEN - 1].into_iter()), None);
    }

    #[test]
    fn only_addresses_as_host() {
        for h in
            ["192.168.0.10:8085", "192.168.0.10", "127.0.0.1:8085", "[fe80::1]:8085", "localhost:8085", "LOCALHOST"]
        {
            assert!(host_ok(Some(h)), "{h}");
        }
        for h in ["evil.example:8085", "evil.example", "192.168.0.10.nip.io", "[fe80::1", "", ":8085"] {
            assert!(!host_ok(Some(h)), "{h}");
        }
        assert!(!host_ok(None));
    }

    #[test]
    fn request_head() {
        let head = |r: &[u8]| super::request_head(r);
        let (line, host) = head(b"GET /?token=x HTTP/1.1\r\nhOsT:  10.0.0.2:8085 \r\nAccept: */*\r\n\r\n").unwrap();
        assert_eq!((line.as_str(), host.as_deref()), ("GET /?token=x HTTP/1.1", Some("10.0.0.2:8085")));
        assert_eq!(head(b"GET / HTTP/1.0\r\n\r\n").unwrap().1, None);
        assert!(head(b"GET / HTTP/1.0\r\nHost: 10.0.0.2\r\n").is_none());
    }
}
