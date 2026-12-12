//! The installer stage-1 runs (README): the M.2 SSD, or with target=usb
//! the USB drive. Exit 2: no network, stage-1 reboots.
use crate::config::{Fat, config};
use crate::m2::M2;
use crate::net::{ADDR, network, write_private};
use crate::root::{Root, find_runtime};
use crate::target::{self, Target};
use crate::usb::Usb;
use crate::{Res, log, me};
use ps5_platform::conf::{get, on};
use ps5_platform::root::CONNECTION;
use ps5_registry::{disk, find_layer};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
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
/// For serve-log, its own process: the token a POST needs, the page's cancel request and the step the install
/// is in when that step writes to the disk.
const TOKEN: &str = "/run/ps5-install.token";
const CANCEL: &str = "/run/ps5-install.cancel";
const STEP: &str = "/run/ps5-install.step";
const TOKEN_LEN: usize = 8;
const TOKEN_CHARS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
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
    for f in [CANCEL, STEP] {
        let _ = fs::remove_file(f);
    }
    let path = &config().settings;
    let conf = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let conf = conf.as_str();
    let dry = on(conf, "dryrun");
    let mut dest = destination(conf)?;
    let label = get(conf, "label").unwrap_or(dest.name());
    let (fs, backend) = (get(conf, "filesystem").unwrap_or(""), get(conf, "backend").unwrap_or(""));
    let r = Root::parse(fs, label, backend, get(conf, "runtime").map(String::from))?;
    if dry {
        log("dryrun: the network and ghcr.io only; nothing is written");
    } else if root != format!("LABEL={label}") && root != format!("PARTLABEL={}", dest.name()) {
        return Err(format!("psboot.root is {root}, not LABEL={label}; not installing"));
    }
    let image = get(conf, "image").ok_or("no image= in the installer settings")?;
    load_modules();
    if !dry {
        dest.prepare(image, &r)?;
    }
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
    let (up, wifi) = network(ssid, psk);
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
            Ok(t) => println!("ps5-install: progress page, to cancel or restart: {url}?token={t}"),
            Err(e) => log(&format!("{TOKEN}: {e}; the page cannot cancel or restart")),
        }
    }
    if dry {
        let found = disk(image)
            .and_then(|d| find_layer(&d))
            .and_then(|_| if r.via_runtime() { find_runtime(&r) } else { Ok(()) });
        if let Err(e) = found {
            offline(&format!("dryrun: could not look {image} up on ghcr.io: {e}"));
        }
        let via = wifi.filter(|w| *w == up).and(ssid).map_or(String::new(), |s| format!("the Wi-Fi {s} and "));
        log(&format!("dryrun: {via}ghcr.io work. Remove dryrun= and get the boot files again to install"));
        return Ok(());
    }
    target::install(dest.as_mut(), image, true, &r)
        .map_err(|e| format!("{e}; install failed, start the loader again to retry"))
}

/// The disk the settings name. Never a default: the M.2 SSD is erased when it has no Linux yet.
fn destination(conf: &str) -> Res<Box<dyn Target>> {
    match get(conf, "target") {
        Some("m2") => Ok(Box::new(M2::new(Fat::None))),
        Some("usb") => Ok(Box::new(Usb::default())),
        t => Err(format!(
            "the installer settings have target={}, not target=m2 or target=usb; update the payload and get the \
             installer again",
            t.unwrap_or("")
        )),
    }
}

/// A new token for the page's buttons, readable by root only.
fn new_token() -> Res<String> {
    let mut b = [0u8; TOKEN_LEN];
    File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| e.to_string())?;
    let t: String = b.iter().map(|&c| TOKEN_CHARS[c as usize % TOKEN_CHARS.len()] as char).collect();
    let _ = fs::create_dir_all("/run");
    write_private(TOKEN, &t).map_err(|e| e.to_string())?;
    Ok(t)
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

fn page(path: &str, token: Option<&str>) -> (&'static str, Vec<u8>) {
    let text = |f: &str| String::from_utf8_lossy(&fs::read(f).unwrap_or_default()).replace('\r', "\n");
    match path {
        "/log.txt" => ("text/plain", text(LOG).into_bytes()),
        "/kernel.txt" => ("text/plain", kernel_log().into_bytes()),
        _ => {
            let (last, kernel) = (tail(&text(LOG), PAGE_LOG_LINES), tail(&kernel_log(), PAGE_KERNEL_LINES));
            let running = !installers().is_empty();
            let buttons = match token {
                None => "<p>To cancel or restart, open the address the TV shows, with its token.</p>".to_string(),
                Some(t) => {
                    let cancel = match (running, Path::new(CANCEL).exists()) {
                        (true, false) => {
                            format!("<button formaction=\"cancel?token={t}\">Cancel the install</button> ")
                        }
                        _ => String::new(),
                    };
                    format!(
                        "<form method=\"post\">{cancel}\
                         <button formaction=\"reboot?token={t}\">Restart into the PS5 OS</button></form>"
                    )
                }
            };
            let cancelling = match (running && Path::new(CANCEL).exists(), fs::read_to_string(STEP)) {
                (false, _) => String::new(),
                (true, Ok(step)) => format!("<p>Cancelling: the install stops after {}.</p>", tail(&step, 1)),
                (true, Err(_)) => "<p>Cancelling: the install stops before its next step.</p>".to_string(),
            };
            let html = format!(
                "<!doctype html><meta charset=\"utf-8\"><meta http-equiv=\"refresh\" content=\"10\">\
                 <title>PS5 Linux install</title><pre>{last}</pre>{cancelling}{buttons}\
                 <h3>Kernel</h3><pre>{kernel}</pre>\
                 <p><a href=\"log.txt\">whole log</a> · <a href=\"kernel.txt\">kernel log</a></p>"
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

pub fn serve_log() -> Res {
    let l = TcpListener::bind(("0.0.0.0", PORT)).map_err(|e| format!("port {PORT}: {e}"))?;
    for mut s in l.incoming().flatten() {
        let _ = s.set_read_timeout(Some(CLIENT_TIMEOUT));
        let _ = s.set_write_timeout(Some(CLIENT_TIMEOUT));
        let mut line = String::new();
        if BufReader::new(&s).read_line(&mut line).is_err() {
            continue;
        }
        let mut w = line.split(' ');
        let (method, target) = (w.next().unwrap_or(""), w.next().unwrap_or("/"));
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let token = token(query);
        if token.is_none() && (method == "POST" || query.contains("token=")) {
            sleep(BAD_TOKEN_DELAY);
        }
        if method == "POST" {
            let Some(t) = token else {
                let _ = s.write_all(b"HTTP/1.0 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
                continue;
            };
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
        let (kind, body) = page(path, token.as_deref());
        let head =
            format!("HTTP/1.0 200 OK\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\n\r\n", body.len());
        let _ = s.write_all(head.as_bytes()).and_then(|_| s.write_all(&body));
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
        for conf in ["image=x\n", "image=x\ntarget=\n", "image=x\ntarget=M2\n", "target=sda\n"] {
            assert!(name(conf).is_err_and(|e| e.contains("update the payload")), "{conf}");
        }
    }
}
