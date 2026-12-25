//! `ps5-install method --target m2` against a stand-in runtime whose method is a shell script: the M.2 SSD as the
//! method's devices, the command it is run again with, and the PS5's steps the method runs. The contract and the
//! environment are psboot-install's tests'. Chroots, so: sudo, `cargo test -- --include-ignored`.

mod ssd;

use ps5_install::m2;
use ps5_platform::gpt::{Entry, Place};
use psboot_test::standin::*;
use ssd::Ssd;
use std::fs::{self, File};
use std::path::Path;
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_ps5-install");

/// One install at a time: they share /run/psboot-install-runtime.
static INSTALLING: Mutex<()> = Mutex::new(());

#[test]
#[ignore = "needs root"]
fn method() {
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    let w = Work::new("ps5-install-method");
    let script = "#!/bin/sh\n[ \"$1\" = contract ] && { echo $METHOD_CONTRACT; exit 0; }\n\
                  echo \"args: $*\"\necho \"command: $METHOD_COMMAND\"\n\
                  env=$(\"$METHOD_PLATFORM\" env) && echo \"env: [$env]\"\n\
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
    assert!(out.contains("\nenv: [SYSTEMD_RELAX_ESP_CHECKS=1]\n"), "{out}");
    assert!(out.contains("\ndevices: done\n") && out.contains("\nfrobnicate: refused\n"));
    assert!(out.contains("platform: unknown step: frobnicate"));
    assert!(!Path::new("/run/psboot-install-runtime").exists());
}

/// On a table a person changed with `partition`: a smaller root stays that size in the kernel too, and another
/// partition is not for the method.
#[test]
#[ignore = "needs root"]
fn method_on_a_divided_ssd() {
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    let w = Work::new("ps5-install-method-divided");
    let script = "#!/bin/sh\n[ \"$1\" = contract ] && { echo 3; exit 0; }\necho \"args: $*\"\nexit 3\n";
    let reg = Registry::start(psboot_test::standin::runtime(&w, "rt", script, &[], &[BIN], None), None);
    sized(&w.p("ssd.img"), 8 << 30);
    let ssd = &Ssd::new(&w, "ssd.img").0;
    let place = Place::whole((8 << 30) / 512);
    let f = File::options().read(true).write(true).open(&ssd.0).unwrap();
    let disk_guid = m2::guid().unwrap();
    let mut table = m2::parts(place, true).unwrap();
    let end = table[0].last_lba;
    table[0].last_lba -= 2 << 20;
    m2::write_table(&f, place, &table, &disk_guid).unwrap();
    let runtime = format!("ghcr.io/test/runtime@{}", reg.with(|s| sha256(&s.manifest())));
    let env = [
        ("PSBOOT_REGISTRY", reg.url.as_str()),
        ("PSBOOT_INSTALL_RUNTIME", runtime.as_str()),
        ("PSBOOT_INSTALL_DISK", ssd.0.as_str()),
    ];
    let convert = || output(BIN, &w, &env, &["method", "convert", "--target", "m2", "-y"]).1;

    let out = convert();
    let want = format!("args: convert --root {} --esp {} --label ps5root-m2 --format-esp", ssd.part(1), ssd.part(2));
    assert!(out.lines().any(|l| l.starts_with(&want)) && !out.contains("--shrink-for-esp"), "{want}");
    for e in &table {
        let size = fs::read_to_string(format!("/sys/class/block/{}/size", &ssd.part(e.n)[5..])).unwrap();
        assert_eq!(size.trim().parse(), Ok(e.last_lba - e.first_lba + 1), "partition {}", e.n);
    }

    let third = Entry {
        n: 3,
        name: "psboot:other".into(),
        first_lba: table[0].last_lba + 1,
        last_lba: end,
        ..table[0].clone()
    };
    table.push(Entry { uuid: m2::guid().unwrap(), ..third });
    m2::write_table(&f, place, &table, &disk_guid).unwrap();
    let out = convert();
    assert!(out.contains("partitions are not as ps5-install init makes them") && !out.contains("args: "), "{out}");
}
