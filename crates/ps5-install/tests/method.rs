//! `ps5-install method` against a stand-in runtime whose method is a shell script: the method contract's
//! version check on both sides, `--target m2` as devices, the environment, and the PS5's steps the method runs.
//! Chroots, so: sudo, `cargo test -- --include-ignored`.

use standin::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_ps5-install");

/// A runtime with /bin/sh, the libraries it and ps5-install (the platform's copy) load, and method.
fn runtime(w: &Work, name: &str, method: &str) -> Vec<u8> {
    let rt = w.p(name);
    for prog in ["/bin/sh", BIN] {
        let ldd = cmd(&w.0, "ldd", &[prog]);
        let libs = ldd.split_whitespace().filter(|p| p.starts_with('/')).map(String::from);
        for f in libs.chain(["/bin/sh".to_string()]).filter(|f| f != BIN) {
            let to = rt.join(f.trim_start_matches('/'));
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(&f, &to).unwrap();
        }
    }
    let m = rt.join("usr/libexec/ps5-install/method");
    fs::create_dir_all(m.parent().unwrap()).unwrap();
    fs::write(&m, method).unwrap();
    fs::set_permissions(&m, fs::Permissions::from_mode(0o755)).unwrap();
    let tar =
        cmd(&w.0, "tar", &["-C", &rt.to_string_lossy(), "-cf", &w.p(&format!("{name}.tar")).to_string_lossy(), "."]);
    assert!(tar.is_empty());
    pipe(&w.0, "zstd", &["-q", "-c", &format!("{name}.tar")], b"")
}

fn run(w: &Work, env: &[(&str, &str)], args: &[&str]) -> (bool, String) {
    let o = Command::new(BIN).args(args).envs(env.iter().copied()).current_dir(&w.0).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    eprint!("{out}{}", String::from_utf8_lossy(&o.stderr));
    (o.status.success(), out + &String::from_utf8_lossy(&o.stderr))
}

#[test]
#[ignore = "needs root"]
fn method() {
    let w = Work::new("ps5-install-method");
    let script = |contract: &str| {
        format!(
            "#!/bin/sh\n[ \"$1\" = contract ] && {{ echo {contract}; exit 0; }}\n\
             echo \"args: $*\"\necho \"contract: $METHOD_CONTRACT\"\necho \"command: $METHOD_COMMAND\"\n\
             \"$METHOD_PLATFORM\" devices /dev/null && echo 'devices: done'\n\
             \"$METHOD_PLATFORM\" frobnicate || echo 'frobnicate: refused'\nexit 3\n"
        )
    };
    let reg = Registry::start(runtime(&w, "rt", &script("1")), None);

    // init as it was before the ESP: the method gets the room the root gives up for one.
    sized(&w.p("ssd.img"), 8 << 30);
    write_at(&w.p("ssd.img"), 0, b"PS5 OS");
    let ssd = w.p("ssd.img").to_string_lossy().into_owned();
    let env = [
        ("PS5_REGISTRY", reg.url.as_str()),
        ("PS5_INSTALL_RUNTIME", "ghcr.io/test/runtime:1"),
        ("PS5_INSTALL_DISK", ssd.as_str()),
    ];
    assert!(run(&w, &[env[2], ("PS5_INSTALL_ESP", "0")], &["init", "--yes"]).0);

    let (ok, out) = run(&w, &env, &["method", "convert", "--target", "m2", "-y"]);
    assert!(!ok && out.contains("failed (exit status: 3)"), "the method's exit status is ps5-install's failure");
    let want = format!("args: convert --root {ssd}1 --esp {ssd}2 --label ps5root-m2 --format-esp --shrink-for-esp");
    assert!(out.lines().any(|l| l.starts_with(&want) && l.ends_with(" -y")), "{want}");
    assert!(out.contains("\ncontract: 1\n"));
    assert!(out.contains("\ncommand: sudo ps5-install method convert --target m2\n"));
    assert!(out.contains("\ndevices: done\n") && out.contains("\nfrobnicate: refused\n"));
    assert!(out.contains("platform: unknown step: frobnicate"));
    assert!(!Path::new("/run/ps5-install-runtime").exists());

    eprintln!("=== a runtime whose method speaks another contract ===");
    let other = runtime(&w, "rt0", &script("0"));
    reg.with(|s| {
        s.digest = sha256(&other);
        s.blob = other;
    });
    let (ok, out) = run(&w, &env, &["method", "convert", "--target", "m2", "-y"]);
    assert!(!ok && out.contains("method speaks method contract 0, this ps5-install 1"));
    assert!(!out.contains("args:"), "the method is not run");
}
