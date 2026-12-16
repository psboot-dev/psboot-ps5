//! The state in an OS's /var that stage-1 writes and the OS reads, and its one move from where it was while the
//! command was called ps5boot: stage-1 moves it before it keeps files there, psboot-ps5-move-state.service before
//! the OS reads it. The first boot of a new image is still started by the stage-1 it replaces.
//! The move, here and in that unit, can go once no image from before 2026-12-13 is upgraded from any more.
use crate::firmware;
use psboot::log;
use std::io;
use std::path::Path;

/// Under /var.
const DIR: &str = "lib/psboot-ps5";
const BEFORE_RENAME: &str = "lib/ps5boot";

/// var's old state directory to [`DIR`] when there is none there yet, after `writable` (stage-1 remounts the root).
/// Both there: the new one stays, the old one too.
pub fn move_old(var: &Path, writable: impl FnOnce() -> bool) -> io::Result<bool> {
    let (old, new) = (var.join(BEFORE_RENAME), var.join(DIR));
    if old.symlink_metadata().is_err() || new.symlink_metadata().is_ok() {
        return Ok(false);
    }
    firmware::inside(var, new.parent().unwrap())?;
    if !writable() {
        return Err(io::Error::other("not writable"));
    }
    std::fs::rename(&old, &new).map(|()| true)
}

/// [`move_old`], saying what it did.
pub fn moved(var: &Path, writable: impl FnOnce() -> bool) {
    let (old, new) = (var.join(BEFORE_RENAME), var.join(DIR));
    match move_old(var, writable) {
        Ok(true) => log!("moved {} to {}", old.display(), new.display()),
        Ok(false) => {}
        Err(e) => log!("could not move {} to {}: {e}", old.display(), new.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn moved_once() {
        let t = std::env::temp_dir().join(format!("psboot-ps5-state-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        let var = t.join("var");
        let (old, new) = (var.join(BEFORE_RENAME), var.join(DIR));
        fs::create_dir_all(&var).unwrap();
        assert!(!move_old(&var, || true).unwrap(), "neither there");

        fs::create_dir_all(old.join("firmware")).unwrap();
        fs::write(old.join("blessed"), "default/ab.0\n").unwrap();
        assert!(move_old(&var, || false).is_err(), "not writable");
        assert!(old.is_dir() && !new.exists());
        assert!(move_old(&var, || true).unwrap(), "only the old one");
        assert!(!old.exists() && new.join("firmware").is_dir());
        assert_eq!(fs::read_to_string(new.join("blessed")).unwrap(), "default/ab.0\n");

        assert!(!move_old(&var, || panic!("nothing to write")).unwrap(), "only the new one");
        assert_eq!(fs::read_to_string(new.join("blessed")).unwrap(), "default/ab.0\n");

        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("blessed"), "default/cd.0\n").unwrap();
        assert!(!move_old(&var, || panic!("nothing to write")).unwrap(), "both");
        assert_eq!(fs::read_to_string(new.join("blessed")).unwrap(), "default/ab.0\n", "the new one stays");
        assert_eq!(fs::read_to_string(old.join("blessed")).unwrap(), "default/cd.0\n", "the old one too");
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn not_moved_out_of_var() {
        let t = std::env::temp_dir().join(format!("psboot-ps5-state-out-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        let (var, out) = (t.join("var"), t.join("out"));
        let name = |d: &str| out.join(Path::new(d).file_name().unwrap());
        fs::create_dir_all(name(BEFORE_RENAME)).unwrap();
        fs::create_dir_all(&var).unwrap();
        symlink(&out, var.join("lib")).unwrap();
        assert!(move_old(&var, || true).is_err());
        assert!(name(BEFORE_RENAME).is_dir() && !name(DIR).exists());
        fs::remove_dir_all(&t).unwrap();
    }
}
