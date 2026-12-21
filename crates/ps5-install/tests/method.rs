//! `ps5-install method --target m2` against a stand-in runtime whose method is a shell script: the M.2 SSD as the
//! method's devices, the command it is run again with, and the PS5's steps the method runs. The contract and the
//! environment are psboot-install's tests'. Chroots, so: sudo, `cargo test -- --include-ignored`.

use psboot_test::standin::*;
use std::path::Path;

const BIN: &str = env!("CARGO_BIN_EXE_ps5-install");

#[test]
#[ignore = "needs root"]
fn method() {
    let w = Work::new("ps5-install-method");
    let script = "#!/bin/sh\n[ \"$1\" = contract ] && { echo 3; exit 0; }\n\
                  echo \"args: $*\"\necho \"command: $METHOD_COMMAND\"\n\
                  \"$METHOD_PLATFORM\" devices /dev/null && echo 'devices: done'\n\
                  \"$METHOD_PLATFORM\" frobnicate || echo 'frobnicate: refused'\nexit 3\n";
    // ps5-install's libraries for the platform's copy.
    let reg = Registry::start(psboot_test::standin::runtime(&w, "rt", script, &[], &[BIN], None), None);

    // init as it was before the ESP: the method gets the room the root gives up for one.
    sized(&w.p("ssd.img"), 8 << 30);
    write_at(&w.p("ssd.img"), 0, b"PS5 OS");
    let ssd = w.p("ssd.img").to_string_lossy().into_owned();
    let runtime = format!("ghcr.io/test/runtime@{}", reg.with(|s| sha256(&s.manifest())));
    let env = [
        ("PSBOOT_REGISTRY", reg.url.as_str()),
        ("PSBOOT_INSTALL_RUNTIME", runtime.as_str()),
        ("PSBOOT_INSTALL_DISK", ssd.as_str()),
    ];
    assert!(output(BIN, &w, &[env[2], ("PSBOOT_INSTALL_ESP", "0")], &["init", "--yes"]).0);

    let (ok, out) = output(BIN, &w, &env, &["method", "convert", "--target", "m2", "-y"]);
    assert!(!ok && out.contains("failed (exit status: 3)"), "the method's exit status is ps5-install's failure");
    let want = format!("args: convert --root {ssd}1 --esp {ssd}2 --label ps5root-m2 --format-esp --shrink-for-esp");
    assert!(out.lines().any(|l| l.starts_with(&want) && l.ends_with(" -y")), "{want}");
    assert!(out.contains("\ncommand: sudo ps5-install method convert --target m2\n"));
    assert!(out.contains("\ndevices: done\n") && out.contains("\nfrobnicate: refused\n"));
    assert!(out.contains("platform: unknown step: frobnicate"));
    assert!(!Path::new("/run/psboot-install-runtime").exists());
}
