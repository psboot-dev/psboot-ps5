//! `ps5-install kernel ROOT`: the platform kernel's bundle into an ostree root's /var from a stand-in registry,
//! nothing when it is current, the whole of a newer one in its place.

use standin::*;
use std::fs;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_ps5-install");
const REPO: &str = "test/psboot-ps5-platform";

fn bundle(release: &str) -> Oci {
    let files = [
        ("vmlinuz", format!("kernel {release}").into_bytes()),
        ("bundle.img", random(MIB)),
        ("native", b"CONFIG_X86_PS5\n".to_vec()),
        ("cmdline", b"idle=halt\n".to_vec()),
        ("release", format!("{release}\n").into_bytes()),
    ];
    Oci::files(REPO, "latest", &files)
}

#[test]
fn kernel() {
    let w = Work::new("ps5-install-kernel");
    let root = w.p("root");
    let var = root.join("ostree/deploy/default/var");
    fs::create_dir_all(&var).unwrap();
    let reg = Registry::start(vec![], None);
    reg.with(|s| s.oci = vec![bundle("7.3.3")]);
    let run = || {
        let o = Command::new(BIN)
            .args(["kernel", root.to_str().unwrap()])
            .envs([
                ("PSBOOT_REGISTRY", reg.url.as_str()),
                ("PSBOOT_KERNEL_BUNDLE", "ghcr.io/test/psboot-ps5-platform:latest"),
            ])
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
        eprint!("{out}");
        assert!(o.status.success());
        out
    };
    let dir = var.join("lib/psboot/kernel");

    assert!(run().contains("the kernel 7.3.3 from"));
    assert_eq!(fs::read_to_string(dir.join("vmlinuz")).unwrap(), "kernel 7.3.3");
    assert_eq!(fs::read_to_string(dir.join("cmdline")).unwrap(), "idle=halt\n");

    reg.with(|s| s.blobs_asked.clear());
    assert!(run().contains("is current"));
    assert!(reg.with(|s| s.blobs_asked.is_empty()), "nothing downloaded");

    reg.with(|s| s.oci = vec![bundle("7.3.4")]);
    assert!(run().contains("the kernel 7.3.4 from"));
    assert_eq!(fs::read_to_string(dir.join("vmlinuz")).unwrap(), "kernel 7.3.4");
    assert_eq!(fs::read_to_string(dir.join("release")).unwrap(), "7.3.4\n");
    assert_eq!(fs::read_to_string(dir.join("image")).unwrap(), "ghcr.io/test/psboot-ps5-platform:latest\n");
    let left: Vec<_> = fs::read_dir(dir.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["kernel"], "only the bundle is left");
}
