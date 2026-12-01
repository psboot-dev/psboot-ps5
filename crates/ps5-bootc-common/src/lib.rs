//! What stage-1, the installer and the payload agree on.
pub mod cmdline;
pub mod conf;
pub mod entries;
pub mod gpt;
pub mod kmod;
pub use psboot_blk::probe;
pub mod root;
pub mod udev;

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

/// Writes `path` through `<path>.new`: a reader finds the old file or the new one.
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".new");
    let r = File::create(&tmp)
        .and_then(|mut f| f.write_all(data).and_then(|_| f.sync_all()))
        .and_then(|_| fs::rename(&tmp, path));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}
