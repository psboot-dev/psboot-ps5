// Without PSBOOT_LOADER the payload downloads the loader when it starts Linux, and runs it only if its
// sha256 is PSBOOT_LOADER_SHA256.
// For the PS5, ps5-linux-loader's offsets and dumps from PS5_LINUX_LOADER_SRC are linked in.
use std::path::Path;
use std::process::Command;
use std::{env, fs};

fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);
    println!("cargo:rerun-if-env-changed=PSBOOT_LOADER");
    let zst = env::var_os("PSBOOT_LOADER").map_or_else(Vec::new, |p| {
        println!("cargo:rerun-if-changed={}", p.to_string_lossy());
        let elf = fs::read(&p).expect("PSBOOT_LOADER");
        ruzstd::encoding::compress_to_vec(&elf[..], ruzstd::encoding::CompressionLevel::Fastest)
    });
    fs::write(out.join("ps5-linux-loader.elf.zst"), zst).unwrap();
    println!("cargo:rerun-if-env-changed=PSBOOT_LOADER_SHA256");
    if let Ok(sum) = env::var("PSBOOT_LOADER_SHA256") {
        assert!(sum.len() == 64 && sum.bytes().all(|c| c.is_ascii_hexdigit()), "PSBOOT_LOADER_SHA256: {sum}");
        println!("cargo:rustc-env=PSBOOT_LOADER_SHA256={}", sum.to_ascii_lowercase());
    }
    // The boot files the payload puts on a PS5: by a digest, or a pull request's by its tag. Never latest, which
    // changes without the payload.
    for v in ["PSBOOT_BOOT_FILES", "PSBOOT_BOOT_TAG"] {
        println!("cargo:rerun-if-env-changed={v}");
    }
    let set = |v: &str| env::var(v).ok().filter(|v| !v.is_empty());
    let ps5 = env::var("CARGO_CFG_TARGET_VENDOR").as_deref() == Ok("sie");
    match set("PSBOOT_BOOT_FILES") {
        Some(r) => {
            let digest = r.split_once("@sha256:").map_or("", |(_, d)| d);
            assert!(digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()), "PSBOOT_BOOT_FILES: {r}");
        }
        None => assert!(!ps5 || set("PSBOOT_BOOT_TAG").is_some(), "no PSBOOT_BOOT_FILES and no PSBOOT_BOOT_TAG"),
    }
    if ps5 {
        upstream(out);
    }
}

fn upstream(out: &Path) {
    println!("cargo:rerun-if-env-changed=PS5_LINUX_LOADER_SRC");
    let src = env::var("PS5_LINUX_LOADER_SRC").expect("PS5_LINUX_LOADER_SRC: a ps5-linux-loader checkout");
    let src = Path::new(&src);
    let sdk = env::var("PS5_PAYLOAD_SDK").unwrap_or_else(|_| "/opt/ps5-payload-sdk".into());
    // ps5-std-rt's stat() fills FreeBSD 12's struct stat; the SDK headers have 11's.
    let stat11 = out.join("stat11.h");
    fs::write(
        &stat11,
        "#include <sys/stat.h>\nint __ps5_stat11(const char *, struct stat *);\n#define stat(p, b) __ps5_stat11(p, b)\n",
    )
    .unwrap();
    println!("cargo:rerun-if-changed={}", src.join("include").display());
    let mut objs = vec![];
    for name in ["offsets", "utils", "firmware"] {
        let c = src.join(format!("source/{name}.c"));
        let o = out.join(format!("{name}.o"));
        println!("cargo:rerun-if-changed={}", c.display());
        let ok = Command::new(format!("{sdk}/bin/prospero-clang"))
            .args(["-std=c23", "-Wall", "-c", "-include"])
            .arg(&stat11)
            .arg("-I")
            .arg(src.join("include"))
            .arg(&c)
            .arg("-o")
            .arg(&o)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "compiling {}", c.display());
        objs.push(o);
    }
    let lib = out.join("libps5linux.a");
    let _ = fs::remove_file(&lib);
    let ok = Command::new(format!("{sdk}/bin/prospero-ar")).arg("rcs").arg(&lib).args(&objs).status();
    assert!(ok.is_ok_and(|s| s.success()), "prospero-ar");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=ps5linux");
}
