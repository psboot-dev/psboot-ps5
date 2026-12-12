mod blob;
mod image;
mod reference;
mod registry;
pub use blob::BlobReader;
pub use image::{Image, checked, partition, write_partition};
pub use reference::Reference;
pub use registry::*;

use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

pub static CANCEL: AtomicBool = AtomicBool::new(false);

/// An environment variable the tests set to stand in for a service or a path.
#[cfg(feature = "test-hooks")]
pub fn test_hook(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Release builds read no test hooks.
#[cfg(not(feature = "test-hooks"))]
pub fn test_hook(_: &str) -> Option<String> {
    None
}

pub struct Hooks {
    pub log: fn(&str),
    /// Bytes done, of total (0: unknown), MiB/s.
    pub progress: fn(u64, u64, f64),
    pub tick: fn(),
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

pub fn set_hooks(h: Hooks) {
    let _ = HOOKS.set(h);
}

pub(crate) fn log(msg: &str) {
    match HOOKS.get() {
        Some(h) => (h.log)(msg),
        None => println!("{msg}"),
    }
}

pub(crate) fn progress(done: u64, total: u64, mib_s: f64) {
    if let Some(h) = HOOKS.get() {
        (h.progress)(done, total, mib_s)
    }
}

pub(crate) fn tick() {
    if let Some(h) = HOOKS.get() {
        (h.tick)()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_hooks_only_with_the_feature() {
        // PATH is set wherever tests run.
        assert_eq!(super::test_hook("PATH").is_some(), cfg!(feature = "test-hooks"));
    }
}
