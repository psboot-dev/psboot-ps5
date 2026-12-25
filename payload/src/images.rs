//! The images the page names, psboot's (psboot_images::known), and what the payload names itself, as it was built:
//! the installer runtime, the boot files and the platform kernel's bundle.
use crate::registry::{Reference, test_hook};
use psboot_images::known::{self, Known};
use serde_json::{Value, json};

/// For the page: `{images: [{ref, name}]}`.
pub fn list() -> Value {
    let images = known::builtin().into_iter().map(|k| json!({ "ref": k.image, "name": k.name }));
    json!({ "images": images.collect::<Vec<_>>() })
}

/// The first of them.
pub fn first() -> Option<String> {
    known::builtin().into_iter().next().map(|k| k.image)
}

/// The installer runtime by its digest, which an image store gets beside an image: psboot's pin, which the installer
/// of the same psboot runs its method in. PSBOOT_RUNTIME (tests).
pub fn runtime() -> String {
    test_hook("PSBOOT_RUNTIME").unwrap_or_else(|| psboot_images::pins::runtime().into())
}

/// The boot files by their digest, those CI tested with this payload (loader.yml's PSBOOT_BOOT_FILES); a build without
/// them has PSBOOT_BOOT_TAG. PSBOOT_BOOT_FILES (tests).
pub fn boot_files() -> Option<String> {
    test_hook("PSBOOT_BOOT_FILES").or(option_env!("PSBOOT_BOOT_FILES").map(String::from)).filter(|r| !r.is_empty())
}

/// The platform kernel's bundle, which ps5-install puts beside an image without a PS5 kernel.
pub fn bundle() -> String {
    ps5_platform::bundle(&crate::repo().0)
}

/// bazzite, owner/bazzite or ghcr.io/owner/bazzite, with or without a tag. A name alone is a known image's, at the tag
/// known.
pub fn normalize(r: &str) -> String {
    let r = r.trim().trim_start_matches("docker://");
    let host = r.split_once('/').is_some_and(|(h, _)| h.contains(['.', ':']) || h == "localhost");
    match r.contains('/') {
        _ if r.is_empty() || host => r.to_string(),
        true => format!("ghcr.io/{r}"),
        false => named(&known::builtin(), r),
    }
}

fn named(known: &[Known], r: &str) -> String {
    let (name, rest) = r.split_at(r.find([':', '@']).unwrap_or(r.len()));
    let image = |k: &Known| Reference::parse(&k.image).ok().filter(|i| i.repository.rsplit('/').next() == Some(name));
    match known.iter().find_map(|k| Some((k, image(k)?))) {
        Some((k, _)) if rest.is_empty() => k.image.clone(),
        Some((_, i)) => format!("{}/{}{rest}", i.registry, i.repository),
        None => r.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_alone_is_at_the_known_tag() {
        let known = known::read("image=ghcr.io/o/bazzite:stable Bazzite\nimage=quay.io/a/b/almalinux:10 AlmaLinux\n");
        let d = format!("@sha256:{}", "a".repeat(64));
        for (r, want) in [
            ("bazzite", "ghcr.io/o/bazzite:stable"),
            ("almalinux", "quay.io/a/b/almalinux:10"),
            ("almalinux:10-kitten", "quay.io/a/b/almalinux:10-kitten"),
            (&format!("almalinux{d}"), &format!("quay.io/a/b/almalinux{d}")),
            ("other", "other"),
        ] {
            assert_eq!(named(&known, r), want);
        }
        assert_eq!(normalize(" docker://quay.io/a/b "), "quay.io/a/b");
        assert_eq!(normalize("a/b:1"), "ghcr.io/a/b:1");
        assert_eq!(normalize(""), "");
    }
}
