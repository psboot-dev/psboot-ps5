//! The page and its JSON API.
use crate::config::{DATA_DIR, DRIVES_KEPT, MAX_BODY, STACK, WRONG_TOKEN_WAIT};
use crate::method::{self, InstallMethod};
use crate::{Job, SSID, STATE, VERSION, data_dir_boot, disk, images, local_ip, log, port, settings, toast, uptime};
use ps5_platform::cmdline;
use ps5_platform::root::M2_ROOT;
use psboot_images::settings::{self as conf, Backend, EXT4, FILESYSTEMS};
use psboot_registry::CANCEL;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use tiny_http::{Header, Method, Request, Response};

type Resp = Response<std::io::Cursor<Vec<u8>>>;

fn reply(code: u16, kind: &str, body: Vec<u8>) -> Resp {
    Response::from_data(body).with_status_code(code).with_header(Header::from_bytes("Content-Type", kind).unwrap())
}

fn json_reply(code: u16, v: Value) -> Resp {
    reply(code, "application/json", v.to_string().into_bytes())
}

/// Why a request another site's page could make is refused: a POST without JSON or from another
/// Origin (cross-site request forgery), or a Host that is a name, not an address (DNS rebinding).
fn refused(req: &Request) -> Option<&'static str> {
    let header = |n: &'static str| req.headers().iter().find(|h| h.field.equiv(n)).map(|h| h.value.as_str());
    let host = header("Host").unwrap_or("");
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.rsplit_once(':').map_or(host, |(h, _)| h),
    };
    if name != "localhost" && name.parse::<IpAddr>().is_err() {
        return Some("open psboot by the PS5's IP address, not by a name");
    }
    let json = header("Content-Type").is_some_and(|c| c.starts_with("application/json"));
    let own = header("Origin").is_none_or(|o| o.strip_prefix("http://") == Some(host));
    (*req.method() == Method::Post && !(json && own)).then_some("not a request of the psboot page")
}

/// What a request from another address needs as `Authorization: Bearer`: made at start, shown on the PS5's own page.
fn token() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| {
        const CHARS: &[u8; 32] = b"23456789abcdefghijkmnpqrstuvwxyz";
        let mut b = [0u8; 8];
        crate::ps5os::random(&mut b);
        b.iter().map(|&c| CHARS[c as usize % 32] as char).collect()
    })
}

fn from_ps5(req: &Request) -> bool {
    req.remote_addr().is_some_and(|a| a.ip().is_loopback())
}

enum Auth {
    Ok,
    NoToken,
    WrongToken,
    /// A wrong token came less than WRONG_TOKEN_WAIT ago, from the same address.
    Locked,
}

/// The token given from the address `from` against [`token`], unless a wrong one came from there too recently; a
/// wrong one locks that address alone for WRONG_TOKEN_WAIT, so that no device keeps the others out.
fn check_token(given: &str, from: Option<IpAddr>) -> Auth {
    static LOCKED_UNTIL: Mutex<BTreeMap<Option<IpAddr>, Instant>> = Mutex::new(BTreeMap::new());
    let mut locked = LOCKED_UNTIL.lock().unwrap();
    let now = Instant::now();
    locked.retain(|_, until| now < *until);
    if locked.contains_key(&from) {
        return Auth::Locked;
    }
    if given.trim().eq_ignore_ascii_case(token()) {
        return Auth::Ok;
    }
    locked.insert(from, now + WRONG_TOKEN_WAIT);
    Auth::WrongToken
}

/// A request from the PS5 itself, or one with the token; any when the settings turn the token off. PSBOOT_TOKEN_ALL
/// (tests): the token from the PS5 too, but for its status, which shows the token there.
fn auth(req: &Request, path: &str) -> Auth {
    if !settings::lan_token(&settings::conf()) {
        return Auth::Ok;
    }
    if from_ps5(req) && (crate::registry::test_hook("PSBOOT_TOKEN_ALL").is_none() || path == "/api/status") {
        return Auth::Ok;
    }
    let given = req.headers().iter().find(|h| h.field.equiv("Authorization")).map(|h| h.value.as_str());
    let from = req.remote_addr().map(|a| a.ip());
    given.and_then(|a| a.strip_prefix("Bearer ")).map_or(Auth::NoToken, |t| check_token(t, from))
}

/// `f` with the POST's JSON arguments; T's defaults when it has none.
fn with<T: DeserializeOwned + Default>(req: &mut Request, f: impl FnOnce(T) -> Resp) -> Resp {
    match body(req) {
        Ok(args) => f(args),
        Err(res) => res,
    }
}

fn body<T: DeserializeOwned + Default>(req: &mut Request) -> Result<T, Resp> {
    let mut body = Vec::new();
    let read = req.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut body);
    if read.is_err() {
        return Err(json_reply(400, json!({ "error": "could not read the request" })));
    }
    if body.len() > MAX_BODY {
        return Err(json_reply(413, json!({ "error": format!("more than {MAX_BODY} bytes") })));
    }
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(&body).map_err(|e| json_reply(400, json!({ "error": e.to_string() })))
}

/// The page, which no other site may frame.
fn page() -> Resp {
    reply(200, "text/html; charset=utf-8", include_bytes!("index.html").to_vec())
        .with_header(Header::from_bytes("X-Frame-Options", "DENY").unwrap())
        .with_header(Header::from_bytes("Content-Security-Policy", "frame-ancestors 'none'").unwrap())
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Text {
    text: String,
}

/// `key=` in a query string.
fn query_arg<'a>(query: &'a str, key: &str) -> &'a str {
    query.split('&').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('=')).unwrap_or("")
}

/// `res` to `req`; an API answer, which can hold the token, kept by no browser.
fn respond(req: Request, api: bool, res: Resp) {
    let res = if api { res.with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()) } else { res };
    let _ = req.respond(res);
}

pub fn handle(mut req: Request) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let api = path.starts_with("/api/");
    if let Some(why) = refused(&req) {
        return respond(req, api, json_reply(403, json!({ "error": why })));
    }
    let auth = if matches!(path, "/" | "/logo.bmp") { Auth::Ok } else { auth(&req, path) };
    let refusal = match auth {
        Auth::Ok => None,
        Auth::NoToken | Auth::WrongToken => Some((401, "the code on the PS5 screen is needed")),
        Auth::Locked => Some((429, "a wrong code came a moment ago: try again in a second")),
    };
    if let Some((code, why)) = refusal {
        return respond(req, api, json_reply(code, json!({ "error": why })));
    }
    let res = match (req.method().clone(), path) {
        (Method::Get, "/") => page(),
        (Method::Get, "/logo.bmp") => reply(200, "image/bmp", psboot_logo::LOGO.to_vec()),
        (Method::Get, "/api/status") => json_reply(200, status(from_ps5(&req))),
        (Method::Get, "/api/images") => json_reply(200, images::list()),
        (Method::Get, "/api/log") => log_since(query_arg(query, "from").parse().unwrap_or(0)),
        (Method::Get, "/api/file") => match file_path(query_arg(query, "name")) {
            Some(p) => json_reply(200, json!({ "text": std::fs::read_to_string(p).ok() })),
            None => json_reply(404, json!({ "error": "no such file" })),
        },
        (Method::Post, "/api/file") => with(&mut req, |t: Text| save_file(query_arg(query, "name"), &t.text)),
        (Method::Post, "/api/settings") => {
            let local = from_ps5(&req);
            with(&mut req, |s: settings::Settings| {
                if s.sets_lan_token() && !local {
                    return json_reply(403, json!({ "error": "the code is turned on or off on the PS5 only" }));
                }
                match settings::save(&s) {
                    Ok(()) => json_reply(200, json!({})),
                    Err(e) => json_reply(400, json!({ "error": e })),
                }
            })
        }
        (Method::Post, "/api/reinstall") => install::<method::Reinstall>(&mut req),
        (Method::Post, "/api/data-dir-boot") => install::<method::DataDirBoot>(&mut req),
        (Method::Post, "/api/boot-files") => install::<method::BootFiles>(&mut req),
        (Method::Post, "/api/linux") => install::<method::Linux>(&mut req),
        (Method::Post, "/api/store") => install::<method::Store>(&mut req),
        (Method::Post, "/api/cancel") => cancel(),
        (Method::Post, "/api/quit") => match quit() {
            Some(j) => json_reply(409, json!({ "error": format!("{j} is running") })),
            None => {
                log("a new psboot takes over");
                respond(req, api, json_reply(200, json!({})));
                std::process::exit(0);
            }
        },
        _ => json_reply(404, json!({ "error": "not found" })),
    };
    respond(req, api, res);
}

fn running() -> Option<Job> {
    STATE.lock().unwrap().job
}

/// The job that keeps the payload from quitting; with none, no job starts from now on.
fn quit() -> Option<Job> {
    let mut s = STATE.lock().unwrap();
    s.quitting |= s.job.is_none();
    s.job
}

fn log_since(from: usize) -> Resp {
    let s = STATE.lock().unwrap();
    json_reply(200, json!({ "next": s.log.next(), "lines": s.log.from(from), "job": s.job, "progress": s.progress }))
}

fn cancel() -> Resp {
    if let Some(j) = running() {
        CANCEL.store(true, Ordering::Relaxed);
        log(&format!("{j}: cancelling"));
    }
    json_reply(200, json!({}))
}

fn file_path(name: &str) -> Option<PathBuf> {
    match name {
        "data_dir/cmdline.txt" => Some(settings::data_dir().join(ps5_platform::CMDLINE_TXT)),
        "usb/cmdline.txt" => disk::fat_dir().map(|d| d.join(ps5_platform::CMDLINE_TXT)),
        _ => None,
    }
}

fn save_file(name: &str, text: &str) -> Resp {
    let Some(path) = file_path(name) else {
        return json_reply(404, json!({ "error": "no such file" }));
    };
    // All that was typed is arguments, of which the loader reads one line.
    let line = cmdline::one_line(text);
    let line = if line.is_empty() { ps5_platform::DEFAULT_CMDLINE } else { &line };
    let text = match name {
        // Without a USB drive the root is on the M.2 SSD.
        "data_dir/cmdline.txt" => settings::with_root(line),
        // Never no file: a warm reboot starts a FAT's psboot only with one.
        _ => format!("{line}\n"),
    };
    match ps5_platform::replace(&path, text.as_bytes()) {
        Ok(()) => {
            log(&format!("saved {}", path.display()));
            json_reply(200, json!({}))
        }
        Err(e) => json_reply(500, json!({ "error": format!("{}: {e}", path.display()) })),
    }
}

/// What the status last read of the USB drives, when, and their nodes and mounted folders then; and how many times
/// a job ended before, as a read that a job's end overtook is not kept.
static DRIVES: Mutex<(Option<(Instant, Vec<disk::Node>, Vec<bool>, Value)>, u64)> = Mutex::new((None, 0));

/// What the status says of the USB drives: their tables and the root's ext4 are read, so the answer is kept for
/// DRIVES_KEPT while the drives' nodes and the folders PS5 OS mounts stay as they are, and until a job ends
/// ([`forget_drives`]). The drives are read with the lock free.
fn drives() -> Value {
    let (nodes, mounted) = (disk::nodes(), crate::store::mounted());
    let ended = {
        let kept = DRIVES.lock().unwrap();
        let same = |(at, n, m, _): &&(Instant, Vec<disk::Node>, Vec<bool>, Value)| {
            at.elapsed() < DRIVES_KEPT && *n == nodes && *m == mounted
        };
        if let Some((_, _, _, v)) = kept.0.as_ref().filter(same) {
            return v.clone();
        }
        kept.1
    };
    let usb = disk::find_root().map(|r| {
        let image = disk::usb_image(&r);
        json!({ "dev": r.dev, "mib": r.size >> 20, "fs": r.fs, "image": image.as_ref().ok(), "image_error": image.err() })
    });
    let all = disk::drives();
    let all = all.iter().map(|d| json!({ "dev": d.dev, "bytes": d.size, "mib": d.size >> 20, "linux": d.linux }));
    let v = json!({
        "usb": usb.as_ref().ok(),
        "usb_error": usb.err(),
        "usb_drives": all.collect::<Vec<_>>(),
        "usb_folders": crate::store::folders(),
    });
    let mut kept = DRIVES.lock().unwrap();
    if kept.1 == ended {
        kept.0 = Some((Instant::now(), nodes, mounted, v.clone()));
    }
    v
}

fn forget_drives() {
    let mut kept = DRIVES.lock().unwrap();
    kept.0 = None;
    kept.1 += 1;
}

fn status(from_ps5: bool) -> Value {
    let drives = drives();
    let conf = settings::conf();
    let data_dir_str = settings::data_dir_of(&conf);
    let data_dir = crate::sys(&data_dir_str);
    let fat = disk::fat_dir();
    let data: Vec<String> = std::fs::read_dir(&data_dir)
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    let default_image = images::known();
    let on = settings::lan_token(&conf);
    let ip = local_ip();
    let shown = ip.as_deref().unwrap_or("?");
    let lan = from_ps5.then(|| {
        let code = if on { format!("?token={}", token()) } else { String::new() };
        format!("http://{shown}:{}/{code}", port())
    });
    json!({
        "version": VERSION,
        "default_image": default_image,
        "boot_repo": crate::psboot_ps5(Some("")).trim_end_matches(':').to_string(),
        "ip": shown,
        "lan_qr": lan.as_deref().filter(|_| on && ip.is_some()).and_then(crate::qr::svg),
        "lan": lan,
        "lan_token": on,
        "uptime": uptime(),
        "job": STATE.lock().unwrap().job,
        "usb": drives["usb"],
        "usb_error": drives["usb_error"],
        "usb_drives": drives["usb_drives"],
        "usb_folders": drives["usb_folders"],
        "usb_root": fat
            .as_ref()
            .and_then(|d| std::fs::read_to_string(d.join(ps5_platform::CMDLINE_TXT)).ok())
            .and_then(|c| cmdline::get(&c, cmdline::ROOT).map(str::to_string)),
        "fat": fat,
        "data_dir_files": data,
        "data_dir_boot": data_dir_boot::has_boot_files(&data_dir),
        "data_dir": data_dir_str,
        "default_data_dir": DATA_DIR,
        "default_cmdline": ps5_platform::DEFAULT_CMDLINE,
        "default_label": M2_ROOT,
        "filesystems": FILESYSTEMS.map(|f| f.name),
        "default_filesystem": EXT4.name,
        "backends": Backend::ALL.map(Backend::name),
        "default_backend": Backend::default().name(),
        "installer": data_dir_boot::has_installer(&data_dir),
        "boot_replaced": data_dir_boot::replaced(),
        "install": {
            "image": conf::get(&conf, "image"),
            "boot": conf::get(&conf, "boot"),
            "dryrun": conf::on(&conf, "dryrun"),
            "wifi_ssid": conf::get(&conf, "wifi_ssid"),
            "wifi_psk": settings::has_typed_psk(),
            "filesystem": conf::get(&conf, "filesystem"),
            "backend": conf::get(&conf, "backend"),
            "label": conf::get(&conf, "label"),
            "usb_data_gib": conf::get(&conf, "usb_data_gib"),
            "boot_follow": settings::boot_follow(&conf),
        },
        "wifi": SSID.get().cloned().flatten(),
    })
}

/// The page's request for `M`, started as its job unless refused.
fn install<M: InstallMethod>(req: &mut Request) -> Resp {
    with(req, |m: M| match m.check() {
        Ok(()) => start(M::JOB, move || m.run()),
        Err(e) => json_reply(400, json!({ "error": e })),
    })
}

pub fn start(job: Job, f: impl FnOnce() -> Result<(), String> + Send + 'static) -> Resp {
    {
        let mut s = STATE.lock().unwrap();
        if let Some(j) = s.job {
            return json_reply(409, json!({ "error": format!("{j} is running") }));
        }
        if s.quitting {
            return json_reply(409, json!({ "error": "a new psboot takes over" }));
        }
        s.job = Some(job);
        CANCEL.store(false, Ordering::Relaxed);
    }
    let name = job.to_string();
    let spawned = std::thread::Builder::new().stack_size(STACK).spawn(move || {
        log(&format!("{name}: start"));
        let r = f();
        // Before the log says it ended: a job writes the drives.
        forget_drives();
        match r {
            Ok(()) => log(&format!("{name}: done")),
            Err(e) => {
                log(&format!("{name}: FAILED: {e}"));
                toast(&format!("{name} failed: {e}"));
            }
        }
        let mut s = STATE.lock().unwrap();
        (s.job, s.progress) = (None, None);
    });
    if spawned.is_err() {
        STATE.lock().unwrap().job = None;
        return json_reply(500, json!({ "error": "cannot start a thread" }));
    }
    json_reply(200, json!({ "started": job }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Once a new payload is told it may take over, no job starts under it.
    #[test]
    fn no_job_starts_once_quitting() {
        assert!(quit().is_none());
        assert_eq!(start(Job::Store, || Ok(())).status_code().0, 409);
        assert!(running().is_none());
    }

    /// A wrong token keeps its sender out for a moment, and nobody else.
    #[test]
    fn a_wrong_token_locks_its_address_alone() {
        let from = |n: u8| Some(IpAddr::from([192, 168, 1, n]));
        assert!(matches!(check_token("wrong", from(2)), Auth::WrongToken));
        assert!(matches!(check_token(token(), from(2)), Auth::Locked));
        assert!(matches!(check_token(token(), from(3)), Auth::Ok));
        std::thread::sleep(WRONG_TOKEN_WAIT);
        assert!(matches!(check_token(token(), from(2)), Auth::Ok));
    }

    /// The pages' words for what the installer does, as ps5-install does it.
    #[test]
    fn the_pages_say_what_the_installer_does() {
        let (page, site) = (include_str!("index.html"), include_str!("../../web/index.html"));
        let m2 = include_str!("../../crates/ps5-install/src/m2.rs");
        let usb = include_str!("../../crates/ps5-install/src/usb.rs");
        let delay =
            m2.split_once("const ERASE_DELAY: Duration = Duration::from_secs(").and_then(|(_, r)| r.split_once(')'));
        let secs = delay.unwrap().0;
        assert!(
            page.contains(&format!("after a {secs} s countdown")) && site.contains(&format!("after a {secs} second"))
        );
        assert!(usb.contains(r#"pub const DATA: &str = "psbootdata";"#) && page.contains("named psbootdata"));
        assert!(m2.contains("const ESP_SECTORS: u64 = 2048 * 1024;") && page.contains("a 1 GiB one"));
    }
}
