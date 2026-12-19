//! For the ps5-install and payload tests: a stand-in ghcr.io, a stand-in
//! installer runtime and helpers. The registry's first blob download stops
//! a third of the way, as ghcr.io's blob host does.

use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MIB: usize = 1 << 20;
/// The installer runtime's repository, as images publishes it.
pub const RUNTIME_REPO: &str = "test/psboot-install-runtime";
const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const INDEX: &str = "application/vnd.oci.image.index.v1+json";

pub struct State {
    pub blob: Vec<u8>,
    pub digest: String,
    pub boot: Option<PathBuf>,
    pub cut: bool,
    pub slow: bool,
    pub manifests: Vec<String>,
    /// Served as /images.json, as on the Pages site.
    pub images: String,
    /// Served as /ps5-linux-loader.elf.
    pub loader: Vec<u8>,
    /// OCI images by repository, tag and digest, before any other name's manifest; a tag names the first that has it.
    /// An index's manifests are served by their digests.
    pub oci: Vec<Oci>,
    /// Blobs asked for by digest.
    pub blobs_asked: Vec<String>,
}

/// An OCI image as podman pushes one: a config, its layers and the manifest naming them. Or an index over such
/// manifests, one for each architecture ([`Oci::runtime_index`]).
#[derive(Clone)]
pub struct Oci {
    pub repo: String,
    pub tag: String,
    pub manifest: Vec<u8>,
    pub digest: String,
    pub blobs: Vec<(String, Vec<u8>)>,
    /// The manifest's media type, its Content-Type.
    pub media_type: &'static str,
    /// An index's manifests, in its order.
    pub children: Vec<Oci>,
}

fn desc(t: &str, b: &[u8]) -> serde_json::Value {
    json!({"mediaType": t, "digest": sha256(b), "size": b.len()})
}

impl Oci {
    /// repo:tag with a config and `layers`.
    pub fn new(repo: &str, tag: &str, layers: &[Vec<u8>]) -> Oci {
        let config =
            json!({"architecture": "amd64", "os": "linux", "rootfs": {"type": "layers"}}).to_string().into_bytes();
        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST,
            "config": desc("application/vnd.oci.image.config.v1+json", &config),
            "layers": layers.iter().map(|l| desc("application/vnd.oci.image.layer.v1.tar+zstd", l)).collect::<Vec<_>>(),
        })
        .to_string()
        .into_bytes();
        let blobs = std::iter::once(&config).chain(layers).map(|b| (sha256(b), b.clone())).collect();
        Oci::of(repo, tag, manifest, blobs, MANIFEST, vec![])
    }

    fn of(
        repo: &str,
        tag: &str,
        manifest: Vec<u8>,
        blobs: Vec<(String, Vec<u8>)>,
        media_type: &'static str,
        children: Vec<Oci>,
    ) -> Oci {
        Oci { repo: repo.into(), tag: tag.into(), digest: sha256(&manifest), manifest, blobs, media_type, children }
    }

    /// One architecture's installer runtime as images publishes it: an artifact manifest of `layer`, an empty config.
    pub fn artifact(repo: &str, layer: Vec<u8>) -> Oci {
        let config = b"{}".to_vec();
        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST,
            "artifactType": "application/vnd.psboot.install-runtime.v1",
            "config": desc("application/vnd.oci.empty.v1+json", &config),
            "layers": [desc("application/vnd.oci.image.layer.v1.tar+zstd", &layer)],
        })
        .to_string()
        .into_bytes();
        let blobs = vec![(sha256(&config), config), (sha256(&layer), layer)];
        Oci::of(repo, "", manifest, blobs, MANIFEST, vec![])
    }

    /// repo:tag as `podman artifact add` makes one of `files`: a layer each, named by its title.
    pub fn files(repo: &str, tag: &str, files: &[(&str, Vec<u8>)]) -> Oci {
        let config = b"{}".to_vec();
        let layer = |(n, b): &(&str, Vec<u8>)| {
            let mut d = desc("application/octet-stream", b);
            d["annotations"] = json!({"org.opencontainers.image.title": n});
            d
        };
        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST,
            "artifactType": "application/vnd.unknown.artifact.v1",
            "config": desc("application/vnd.oci.empty.v1+json", &config),
            "layers": files.iter().map(layer).collect::<Vec<_>>(),
        })
        .to_string()
        .into_bytes();
        let blobs = std::iter::once((sha256(&config), config)).chain(files.iter().map(|(_, b)| (sha256(b), b.clone())));
        Oci::of(repo, tag, manifest, blobs.collect(), MANIFEST, vec![])
    }

    /// The installer runtime as images publishes it, [`RUNTIME_REPO`]:`tag` named by its index's digest: the index
    /// over an amd64 artifact of `layer` and an arm64 one of other bytes.
    pub fn runtime_index(tag: &str, layer: Vec<u8>) -> Oci {
        let arm64 = [b"arm64 ".as_slice(), &layer].concat();
        let children = vec![Oci::artifact(RUNTIME_REPO, layer), Oci::artifact(RUNTIME_REPO, arm64)];
        let manifests: Vec<_> = (children.iter().zip(["amd64", "arm64"]))
            .map(|(m, arch)| {
                let platform = json!({"architecture": arch, "os": "linux"});
                json!({"mediaType": MANIFEST, "digest": m.digest, "size": m.manifest.len(), "platform": platform})
            })
            .collect();
        let index = json!({"schemaVersion": 2, "mediaType": INDEX, "manifests": manifests}).to_string().into_bytes();
        Oci::of(RUNTIME_REPO, tag, index, vec![], INDEX, children)
    }
}

pub struct Registry {
    pub url: String,
    state: Arc<Mutex<State>>,
}

pub fn sha256(b: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(b))
}

impl Registry {
    /// `blob` as the one layer of any name, psboot-ps5's layers from the files in `boot`.
    pub fn start(blob: Vec<u8>, boot: Option<PathBuf>) -> Registry {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let state = State {
            digest: sha256(&blob),
            blob,
            boot,
            cut: true,
            slow: false,
            manifests: vec![],
            images: String::new(),
            loader: vec![],
            oci: vec![],
            blobs_asked: vec![],
        };
        let state = Arc::new(Mutex::new(state));
        let (s, u) = (state.clone(), url.clone());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let s = s.clone();
                let u = u.clone();
                std::thread::spawn(move || serve(c, &s, &u));
            }
        });
        Registry { url, state }
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }
}

impl State {
    /// The manifest every name but psboot-ps5 has: the blob as its one layer.
    pub fn manifest(&self) -> Vec<u8> {
        let title = json!({"org.opencontainers.image.title": "test.img.zst"});
        json!({ "layers": [{"digest": self.digest, "size": self.blob.len(), "annotations": title}] })
            .to_string()
            .into_bytes()
    }

    /// psboot-ps5's manifest, its layers the files in `boot` now.
    pub fn boot_manifest(&self) -> Vec<u8> {
        let layers: Vec<_> = boot_layers(self.boot.as_ref().unwrap())
            .into_iter()
            .map(
                |(d, n, b)| json!({"digest": d, "size": b.len(), "annotations": {"org.opencontainers.image.title": n}}),
            )
            .collect();
        json!({ "layers": layers }).to_string().into_bytes()
    }
}

fn boot_layers(dir: &Path) -> Vec<(String, String, Vec<u8>)> {
    let mut names: Vec<String> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
        .into_iter()
        .map(|n| {
            let b = fs::read(dir.join(&n)).unwrap();
            (sha256(&b), n, b)
        })
        .collect()
}

fn serve(mut c: TcpStream, state: &Mutex<State>, url: &str) -> std::io::Result<()> {
    let mut r = BufReader::new(c.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let path = line.split(' ').nth(1).unwrap_or("").to_string();
    let (mut auth, mut start) = (false, 0);
    loop {
        let mut h = String::new();
        r.read_line(&mut h)?;
        let Some((k, v)) = h.trim_end().split_once(": ") else { break };
        match k.to_ascii_lowercase().as_str() {
            "authorization" => auth = v == "Bearer t",
            "range" => start = v.trim_start_matches("bytes=").trim_end_matches('-').parse().unwrap(),
            _ => {}
        }
    }
    // A 206's Content-Range, as psboot-registry checks it on a resumed download.
    fn range(start: usize, total: usize) -> String {
        format!("Content-Range: bytes {start}-{}/{total}\r\n", total - 1)
    }
    fn head<'a>(c: &'a mut TcpStream, status: &str, len: usize, extra: &str) -> std::io::Result<&'a mut TcpStream> {
        write!(c, "HTTP/1.1 {status}\r\nContent-Length: {len}\r\nConnection: close\r\n{extra}\r\n").map(|_| c)
    }
    let mut s = state.lock().unwrap();
    // /v2/<repo>/manifests/<tag or digest>, /v2/<repo>/blobs/<digest> of an OCI image.
    let oci = path.strip_prefix("/v2/").and_then(|p| {
        let (repo, kind, r) = match (p.rsplit_once("/manifests/"), p.rsplit_once("/blobs/")) {
            (Some((repo, r)), _) => (repo, "m", r),
            (_, Some((repo, r))) => (repo, "b", r),
            _ => return None,
        };
        let mut ours = s.oci.iter().flat_map(|i| std::iter::once(i).chain(&i.children)).filter(|i| i.repo == repo);
        match kind {
            "m" => ours
                .find(|i| (!i.tag.is_empty() && i.tag == r) || i.digest == r)
                .map(|i| (Some(i.media_type), i.manifest.clone())),
            _ => Some((None, ours.flat_map(|i| &i.blobs).find(|b| b.0 == r)?.1.clone())),
        }
    });
    if let Some((media_type, body)) = oci.filter(|_| auth) {
        if media_type.is_none() {
            s.blobs_asked.push(path.rsplit('/').next().unwrap_or("").into());
        }
        drop(s);
        let mut kind = media_type.map_or(String::new(), |t| format!("Content-Type: {t}\r\n"));
        if start > 0 {
            kind += &range(start, body.len());
        }
        let status = if start > 0 { "206 Partial Content" } else { "200 OK" };
        return head(&mut c, status, body.len() - start, &kind)?.write_all(&body[start..]);
    }
    let body = if path == "/images.json" && !s.images.is_empty() {
        s.images.clone().into_bytes()
    } else if path == "/ps5-linux-loader.elf" && !s.loader.is_empty() {
        s.loader.clone()
    } else if path.starts_with("/token") && path.contains("service=standin") {
        json!({"token": "t"}).to_string().into_bytes()
    } else if !auth && !path.starts_with("/storage") {
        let name = path.strip_prefix("/v2/").and_then(|p| p.rsplit_once("/manifests/").or(p.rsplit_once("/blobs/")));
        let name = name.map(|n| n.0);
        let challenge = format!(
            "WWW-Authenticate: Bearer realm=\"{url}/token\",service=\"standin\",scope=\"repository:{}:pull\"\r\n",
            name.unwrap_or("")
        );
        return head(&mut c, "401 Unauthorized", 0, &challenge).map(drop);
    } else if path.contains("/psboot-ps5/manifests/") {
        s.manifests.push(path.clone());
        s.boot_manifest()
    } else if path.contains("/psboot-ps5/blobs/") {
        let want = path.rsplit('/').next().unwrap();
        boot_layers(s.boot.as_ref().unwrap()).into_iter().find(|l| l.0 == want).unwrap().2
    } else if path.contains("/manifests/") {
        s.manifests.push(path.clone());
        s.manifest()
    } else if path.contains("/blobs/") {
        return head(&mut c, "307 Temporary Redirect", 0, "Location: /storage/blob\r\n").map(drop);
    } else if path == "/storage/blob" {
        let body = s.blob[start..].to_vec();
        let extra = if start > 0 { range(start, s.blob.len()) } else { String::new() };
        let (cut, slow) = (s.cut, s.slow);
        s.cut = false;
        drop(s);
        let c = head(&mut c, if start > 0 { "206 Partial Content" } else { "200 OK" }, body.len(), &extra)?;
        if cut {
            return c.write_all(&body[..body.len() / 3]);
        }
        for chunk in body.chunks(if slow { MIB } else { body.len().max(1) }) {
            c.write_all(chunk)?;
            if slow {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        return Ok(());
    } else {
        return head(&mut c, "404 Not Found", 0, "").map(drop);
    };
    drop(s);
    head(&mut c, "200 OK", body.len(), "")?.write_all(&body)
}

/// An installer runtime as the registry has one, a zstd tar: /bin/sh, `progs` (found on the PATH) in /usr/bin, the
/// libraries they and `libs_of` load, `method` as its method and the directory `tree` of `w` as /tree.
pub fn runtime(w: &Work, name: &str, method: &str, progs: &[&str], libs_of: &[&str], tree: Option<&str>) -> Vec<u8> {
    let rt = w.p(name);
    let found = |p: &str| cmd(&w.0, "sh", &["-c", &format!("command -v {p}")]).trim().to_string();
    let progs: Vec<(String, String)> = progs.iter().map(|p| (found(p), format!("usr/bin/{p}"))).collect();
    let all = progs.iter().map(|(from, _)| from.as_str()).chain(["/bin/sh"]).chain(libs_of.iter().copied());
    for prog in all {
        let ldd = cmd(&w.0, "ldd", &[prog]);
        for lib in ldd.split_whitespace().filter(|p| p.starts_with('/')) {
            let to = rt.join(lib.trim_start_matches('/'));
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(lib, &to).unwrap();
        }
    }
    for (from, to) in progs.iter().map(|(f, t)| (f.as_str(), t.as_str())).chain([("/bin/sh", "bin/sh")]) {
        fs::create_dir_all(rt.join(to).parent().unwrap()).unwrap();
        fs::copy(from, rt.join(to)).unwrap();
    }
    let m = rt.join("usr/libexec/psboot-install/method");
    fs::create_dir_all(m.parent().unwrap()).unwrap();
    fs::write(&m, method).unwrap();
    fs::set_permissions(&m, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    if let Some(t) = tree {
        cmd(&w.0, "cp", &["-a", t, &rt.join("tree").to_string_lossy()]);
    }
    let tar = w.p(&format!("{name}.tar"));
    cmd(&w.0, "tar", &["-C", &rt.to_string_lossy(), "-cf", &tar.to_string_lossy(), "."]);
    pipe(&w.0, "zstd", &["-q", "-c", &tar.to_string_lossy()], b"")
}

/// A scratch directory, removed afterwards unless KEEP is set.
pub struct Work(pub PathBuf);

impl Work {
    pub fn new(name: &str) -> Work {
        let d = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Work(d)
    }
    pub fn p(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if std::env::var_os("KEEP").is_none() {
            let _ = fs::remove_dir_all(&self.0);
        } else {
            eprintln!("kept {}", self.0.display());
        }
    }
}

/// Runs `prog` in `dir` with `input` on stdin; its stdout, or a panic if it fails.
pub fn pipe(dir: &Path, prog: &str, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut c = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{prog}: {e}"));
    let mut stdin = c.stdin.take().unwrap();
    let input = input.to_vec();
    let w = std::thread::spawn(move || stdin.write_all(&input));
    let out = c.wait_with_output().unwrap();
    w.join().unwrap().unwrap();
    assert!(out.status.success(), "{prog} {args:?}: {}", out.status);
    out.stdout
}

pub fn cmd(dir: &Path, prog: &str, args: &[&str]) -> String {
    String::from_utf8(pipe(dir, prog, args, b"")).unwrap()
}

pub fn random(n: usize) -> Vec<u8> {
    let mut v = vec![0; n];
    File::open("/dev/urandom").unwrap().read_exact(&mut v).unwrap();
    v
}

pub fn write_at(path: &Path, off: u64, data: &[u8]) {
    File::options().write(true).open(path).unwrap().write_all_at(data, off).unwrap();
}

pub fn sized(path: &Path, len: u64) {
    File::create(path).unwrap().set_len(len).unwrap();
}

pub fn until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// `c` in a process group of its own, which is ended after it: what it leaves running (ps5-install's progress page)
/// goes with it. Its exit code, and its stdout and stderr, which are printed too.
pub fn output_of(mut c: Command) -> (Option<i32>, String) {
    use std::os::unix::process::CommandExt;
    let child = c.process_group(0).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let group = format!("-{}", child.id());
    let o = child.wait_with_output().unwrap();
    let _ = Command::new("kill").args(["-KILL", "--", &group]).stderr(Stdio::null()).status();
    let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    eprint!("{out}");
    (o.status.code(), out)
}

/// [`output_of`] `bin` with `args` and `env`, in `w`: whether it succeeded, and what it printed.
pub fn output(bin: &str, w: &Work, env: &[(&str, &str)], args: &[&str]) -> (bool, String) {
    let mut c = Command::new(bin);
    c.args(args).envs(env.iter().copied()).current_dir(&w.0);
    let (code, out) = output_of(c);
    (code == Some(0), out)
}

/// A tag blkid finds on `dev`, read from the device itself.
pub fn blkid(w: &Work, tag: &str, dev: &str) -> String {
    let out = Command::new("blkid").args(["-p", "-o", "value", "-s", tag, dev]).current_dir(&w.0).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A loop device of a file in a [`Work`], detached when dropped.
pub struct Loop(pub String);

impl Loop {
    pub fn new(w: &Work, file: &str) -> Loop {
        Loop(cmd(&w.0, "losetup", &["--show", "-f", file]).trim().to_string())
    }

    /// With its partitions.
    pub fn partitioned(w: &Work, file: &str) -> Loop {
        Loop(cmd(&w.0, "losetup", &["-P", "--show", "-f", file]).trim().to_string())
    }

    /// Partition n, which the kernel is told of where it cannot read the table (a kernel without EFI partitions).
    pub fn part(&self, n: u32) -> String {
        let p = format!("{}p{n}", self.0);
        if !until(3, || Path::new(&p).exists()) {
            let _ = Command::new("partx").args(["-a", &self.0]).status();
        }
        assert!(until(10, || Path::new(&p).exists()), "no {p}");
        p
    }
}

impl Drop for Loop {
    fn drop(&mut self) {
        let _ = Command::new("losetup").args(["-d", &self.0]).status();
    }
}
