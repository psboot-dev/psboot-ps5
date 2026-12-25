//! psboot: a web UI to install Linux and start it with psboot.
#[cfg(target_vendor = "sie")]
use ps5_std_rt as _;

mod api;
mod config;
mod data_dir_boot;
mod disk;
mod ext4;
mod handoff;
mod images;
mod installed;
mod loader;
// ps5os.rs's helpers that need no PS5 OS: only the tests use them off the PS5.
#[cfg_attr(not(target_vendor = "sie"), allow(dead_code))]
mod m2;
mod method;
#[cfg_attr(not(target_vendor = "sie"), path = "host.rs")]
mod ps5os;
mod qr;
mod settings;
mod store;

use config::{LOG_BYTES, PORT, RETRY_WAIT, ROUTE_PROBE, TRIES, WORKERS};
use psboot_registry as registry;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use tiny_http::Server;

const VERSION: &str = match option_env!("PSBOOT_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

/// owner/name on GitHub: PSBOOT_REPO at build time (CI sets it, so a fork uses its own), else Cargo.toml's
/// repository.
pub fn repo() -> (String, String) {
    let r =
        option_env!("PSBOOT_REPO").unwrap_or(env!("CARGO_PKG_REPOSITORY").trim_start_matches("https://github.com/"));
    let (owner, name) = r.split_once('/').unwrap_or((r, ""));
    (owner.to_lowercase(), name.to_string())
}

/// The boot files, ghcr.io/<owner>/psboot-ps5 (boot.yml): at `tag`, else PSBOOT_BOOT_TAG at build time (a pull
/// request's), else latest (a build for this machine: build.rs).
pub fn psboot_ps5(tag: Option<&str>) -> String {
    let tag = tag.unwrap_or(option_env!("PSBOOT_BOOT_TAG").filter(|t| !t.is_empty()).unwrap_or("latest"));
    format!("ghcr.io/{}/psboot-ps5:{tag}", repo().0)
}

/// A file on the Pages site: PSBOOT_SITE (tests), else PSBOOT_SITE at build time (loader.yml's, a custom domain where
/// Pages has one), else <owner>.github.io/<repo>.
pub fn site(file: &str) -> String {
    let built = option_env!("PSBOOT_SITE").filter(|s| !s.is_empty()).map(String::from);
    let base = registry::test_hook("PSBOOT_SITE").or(built).unwrap_or_else(|| {
        let (owner, name) = repo();
        format!("https://{owner}.github.io/{name}")
    });
    format!("{}/{file}", base.trim_end_matches('/'))
}

/// The log the page shows: its last LOG_BYTES, lines numbered from the first.
struct Log {
    lines: VecDeque<String>,
    dropped: usize,
    bytes: usize,
}

impl Log {
    const fn new() -> Log {
        Log { lines: VecDeque::new(), dropped: 0, bytes: 0 }
    }

    fn push(&mut self, line: String) {
        self.bytes += line.len();
        self.lines.push_back(line);
        while self.bytes > LOG_BYTES && self.lines.len() > 1 {
            self.bytes -= self.lines.pop_front().map_or(0, |l| l.len());
            self.dropped += 1;
        }
    }

    fn next(&self) -> usize {
        self.dropped + self.lines.len()
    }

    fn from(&self, n: usize) -> Vec<&String> {
        self.lines.iter().skip(n.saturating_sub(self.dropped)).collect()
    }
}

/// What the payload is busy with; one at a time.
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum Job {
    Reinstall,
    DataDirBoot,
    BootFiles,
    Linux,
    Store,
}

impl std::fmt::Display for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Job::Reinstall => "reinstall",
            Job::DataDirBoot => "data-dir-boot",
            Job::BootFiles => "boot-files",
            Job::Linux => "linux",
            Job::Store => "store",
        })
    }
}

struct State {
    log: Log,
    job: Option<Job>,
    progress: Option<Value>,
    /// A new payload takes over: no job starts any more.
    quitting: bool,
}
static STATE: Mutex<State> = Mutex::new(State { log: Log::new(), job: None, progress: None, quitting: false });
static START: OnceLock<Instant> = OnceLock::new();
static SSID: OnceLock<Option<String>> = OnceLock::new();

fn uptime() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_secs()
}

pub fn progress(done: u64, total: u64, mib_s: f64) {
    STATE.lock().unwrap().progress = Some(json!({ "done": done, "total": total, "mib_s": mib_s }));
}

pub fn log(msg: &str) {
    // stdout is the ELF loader's connection, which may be closed.
    let _ = writeln!(std::io::stdout(), "{msg}");
    STATE.lock().unwrap().log.push(format!("[{:>5}] {msg}", uptime()));
}

pub fn sys(path: &str) -> PathBuf {
    match registry::test_hook("PSBOOT_FS") {
        Some(root) => PathBuf::from(root).join(path.trim_start_matches('/')),
        None => PathBuf::from(path),
    }
}

pub use ps5os::{power_tick, toast, wifi};

/// getifaddrs(3)'s flags: the interface is up, and loopback.
const IFF_UP: u32 = 0x1;
const IFF_LOOPBACK: u32 = 0x8;

/// The PS5's address for other devices: the one the route off the LAN leaves from, else, on a network without a
/// gateway, the first of an interface that is up and not loopback. PSBOOT_ROUTE_PROBE (tests): another probe.
fn local_ip() -> Option<String> {
    let probe = registry::test_hook("PSBOOT_ROUTE_PROBE").unwrap_or_else(|| ROUTE_PROBE.to_string());
    let routed = UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect(probe).and_then(|_| s.local_addr()));
    match routed {
        Ok(a) => Some(a.ip().to_string()),
        Err(_) => first_lan(&ps5os::interfaces()).map(|a| a.to_string()),
    }
}

fn first_lan(interfaces: &[(u32, std::net::Ipv4Addr)]) -> Option<std::net::Ipv4Addr> {
    let lan = |&&(flags, a): &&(u32, std::net::Ipv4Addr)| {
        flags & IFF_UP != 0 && flags & IFF_LOOPBACK == 0 && !a.is_loopback() && !a.is_unspecified()
    };
    interfaces.iter().find(lan).map(|i| i.1)
}

fn main() {
    std::panic::set_hook(Box::new(|info| toast(&format!("panic: {info}"))));
    uptime();
    registry::set_hooks(registry::Hooks { log, progress, tick: power_tick });
    let Some(server) = listen() else {
        ps5os::open_browser();
        return;
    };
    let url = format!("http://{}:{}/", local_ip().as_deref().unwrap_or("?"), port());
    log(&format!("psboot {VERSION} at {url}"));
    toast(&url);
    std::thread::spawn(ps5os::open_browser);
    std::thread::spawn(|| {
        let ssid = wifi();
        log(&format!("Wi-Fi in the PS5 settings: {}", ssid.as_deref().unwrap_or("none")));
        let _ = SSID.set(ssid);
    });
    std::thread::spawn(ps5os::m2_report);
    std::thread::spawn(|| {
        if data_dir_boot::behind() {
            api::start(Job::BootFiles, data_dir_boot::follow);
        }
    });
    let server = std::sync::Arc::new(server);
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let server = server.clone();
            std::thread::spawn(move || server.incoming_requests().for_each(api::handle))
        })
        .collect();
    workers.into_iter().for_each(|w| drop(w.join()));
}

static PORT_IN_USE: OnceLock<u16> = OnceLock::new();

/// The page's port: PORT, or PSBOOT_PORT (tests: 0 for a free one); once it listens, the one it got.
pub fn port() -> u16 {
    let want = || registry::test_hook("PSBOOT_PORT").and_then(|p| p.parse().ok()).unwrap_or(PORT);
    PORT_IN_USE.get().copied().unwrap_or_else(want)
}

/// The server on port(). A payload already there is asked to quit; None if it has a job running.
fn listen() -> Option<Server> {
    let want = port();
    for _ in 0..TRIES {
        if let Ok(s) = Server::http(("0.0.0.0", want)) {
            let _ = PORT_IN_USE.set(s.server_addr().to_ip().map_or(want, |a| a.port()));
            return Some(s);
        }
        let quit = TcpStream::connect(("127.0.0.1", want)).and_then(|mut c| {
            c.write_all(b"POST /api/quit HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 0\r\n\r\n")?;
            let mut r = String::new();
            c.read_to_string(&mut r).map(|_| r)
        });
        if quit.is_ok_and(|r| r.contains(" 409 ")) {
            return None;
        }
        std::thread::sleep(RETRY_WAIT);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_keeps_its_end() {
        let mut log = Log::new();
        let line = "x".repeat(1000);
        for _ in 0..100 {
            log.push(line.clone());
        }
        assert_eq!(log.next(), 100);
        assert!(log.bytes <= LOG_BYTES && log.lines.len() == LOG_BYTES / 1000);
        assert_eq!(log.from(0).len(), log.lines.len(), "lines gone are skipped");
        assert_eq!(log.from(99).len(), 1);
        assert!(log.from(100).is_empty());
    }

    /// Without a route off the LAN: the first interface that is up and not loopback.
    #[test]
    fn the_address_on_a_lan_without_a_gateway() {
        let a = |n: u8| std::net::Ipv4Addr::new(10, 0, 0, n);
        let list =
            [(IFF_UP | IFF_LOOPBACK, a(1)), (0, a(2)), (IFF_UP, std::net::Ipv4Addr::UNSPECIFIED), (IFF_UP, a(4))];
        assert_eq!(first_lan(&list), Some(a(4)));
        assert_eq!(first_lan(&list[..3]), None);
    }
}
