//! The file systems a root can have.
use crate::backend::Backend;

pub struct Filesystem {
    pub name: &'static str,
    pub label_max: usize,
    /// mkfs.<name>'s options: overwrite whatever is there, and for ext4 fs-verity, which composefs wants.
    pub mkfs: &'static [&'static str],
    pub mount_options: &'static str,
    /// Kernel arguments that mount the root with mount_options.
    pub kargs: &'static [&'static str],
    /// The kernel option stage-1 needs built in to mount it; ext4 it always has.
    pub kconfig: Option<&'static str>,
}

pub static EXT4: Filesystem = Filesystem {
    name: "ext4",
    label_max: 16,
    mkfs: &["-F", "-O", "verity"],
    mount_options: "defaults",
    kargs: &[],
    kconfig: None,
};

pub static BTRFS: Filesystem = Filesystem {
    name: "btrfs",
    label_max: 255,
    mkfs: &["-f"],
    mount_options: "compress=zstd:1",
    kargs: &["rootflags=compress=zstd:1"],
    kconfig: Some("BTRFS_FS"),
};

pub static XFS: Filesystem = Filesystem {
    name: "xfs",
    label_max: 12,
    mkfs: &["-f"],
    mount_options: "defaults",
    kargs: &[],
    kconfig: Some("XFS_FS"),
};

pub static FILESYSTEMS: [&Filesystem; 3] = [&EXT4, &BTRFS, &XFS];

/// "a, b or c".
pub(crate) fn one_of<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.into_iter().collect();
    match names.split_last() {
        Some((last, [])) => last.to_string(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

impl Filesystem {
    pub fn named(name: &str) -> Result<&'static Filesystem, String> {
        FILESYSTEMS
            .into_iter()
            .find(|f| f.name == name)
            .ok_or_else(|| format!("filesystem {name}: {}", one_of(FILESYSTEMS.map(|f| f.name))))
    }

    /// A label it holds and stage-1's LABEL= can name.
    pub fn check_label(&self, label: &str) -> Result<(), String> {
        let chars = label.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
        match (1..=self.label_max).contains(&label.len()) && chars {
            true => Ok(()),
            false => Err(format!("label {label}: 1 to {} letters, digits, -, _ or . on {}", self.label_max, self.name)),
        }
    }
}

/// What the published disk images hold. Other roots are made with bootc install.
pub fn is_disk_image(fs: &Filesystem, backend: Backend) -> bool {
    fs.name == EXT4.name && backend == Backend::Ostree
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert!(EXT4.check_label("ps5root-m2").is_ok());
        assert!(XFS.check_label("ps5root-m2").is_ok());
        assert!(XFS.check_label("ps5root-games").is_err());
        assert!(BTRFS.check_label("ps5root-games").is_ok());
        assert!(EXT4.check_label("").is_err());
        assert!(EXT4.check_label("a b").is_err());
    }

    #[test]
    fn names() {
        assert_eq!(Filesystem::named("btrfs").map(|f| f.name), Ok("btrfs"));
        assert_eq!(Filesystem::named("zfs").err().as_deref(), Some("filesystem zfs: ext4, btrfs or xfs"));
    }
}
