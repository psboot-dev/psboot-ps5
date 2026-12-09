//! The image on the USB drive's root: its default boot entry's deployment's, else the newest origin file.
use crate::ext4::Fs;
use ps5_platform::bls::{self, Deployment, Entry};
use ps5_platform::origin;
use std::fs::File;
use std::path::Path;

/// `root`'s image. Its boot entries, or with none there (composefs) those on the ESP `esp`.
pub fn image(root: File, esp: Option<&Path>) -> Result<String, String> {
    let fs = Fs::open(root)?;
    let mut entries = on_root(&fs);
    if entries.is_empty() {
        entries = esp.map(on_esp).unwrap_or_default();
    }
    match bls::default(&entries) {
        Some(e) => of_entry(&fs, e),
        None => newest(&fs),
    }
}

fn is_conf(name: &str) -> bool {
    name.ends_with(".conf") && !name.starts_with('.')
}

fn on_root(fs: &Fs) -> Vec<Entry> {
    let Some((dir, names)) =
        ["/boot/loader/entries", "/loader/entries"].iter().find_map(|d| Some((d, fs.list(d).ok()?)))
    else {
        return vec![];
    };
    let read =
        |n: &String| fs.read(&format!("{dir}/{n}")).ok().map(|(b, _)| bls::parse(n, &String::from_utf8_lossy(&b)));
    names.iter().filter(|n| is_conf(n)).filter_map(read).collect()
}

fn on_esp(esp: &Path) -> Vec<Entry> {
    let Ok(dir) = std::fs::read_dir(esp.join("loader/entries")) else { return vec![] };
    dir.flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok().filter(|n| is_conf(n))?;
            Some(bls::parse(&name, &std::fs::read_to_string(e.path()).ok()?))
        })
        .collect()
}

fn of_entry(fs: &Fs, e: &Entry) -> Result<String, String> {
    let origin = match Deployment::of(&e.options) {
        Some(Deployment::Ostree(link)) => format!("{}.origin", fs.canonical(&link)?),
        Some(Deployment::Composefs(d)) => format!("/state/deploy/{d}/{d}.origin"),
        None => return Err(format!("the default boot entry {} has neither ostree= nor composefs=", e.file)),
    };
    let (text, _) = fs.read(&origin)?;
    origin::image_ref(&String::from_utf8_lossy(&text)).ok_or_else(|| format!("{origin}: no container image"))
}

/// Without boot entries: the origin file written last.
fn newest(fs: &Fs) -> Result<String, String> {
    let (ostree, composefs) = (fs.list("/ostree/deploy"), fs.list("/state/deploy"));
    if ostree.is_err() && composefs.is_err() {
        return Err("no /ostree/deploy or /state/deploy (not a bootc install?)".into());
    }
    let mut origins = vec![];
    for s in ostree.unwrap_or_default() {
        let dir = format!("/ostree/deploy/{s}/deploy");
        let names = fs.list(&dir).unwrap_or_default();
        origins.extend(names.iter().filter(|n| n.ends_with(".origin")).map(|n| format!("{dir}/{n}")));
    }
    origins.extend(composefs.unwrap_or_default().iter().map(|d| format!("/state/deploy/{d}/{d}.origin")));
    let mut best: Option<(u64, String)> = None;
    for path in origins {
        let Ok((text, mtime)) = fs.read(&path) else { continue };
        let Some(r) = origin::image_ref(&String::from_utf8_lossy(&text)) else { continue };
        if best.as_ref().is_none_or(|(t, _)| mtime >= *t) {
            best = Some((mtime, r));
        }
    }
    best.map(|(_, r)| r).ok_or_else(|| "no deployment with a container image".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use standin::{Work, cmd};
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    const AURORA: &str = "ghcr.io/someone/ps5-aurora:latest";
    const BAZZITE: &str = "ghcr.io/someone/ps5-bazzite:latest";

    /// An origin file for `image`, written at `time`.
    fn origin(path: PathBuf, image: &str, time: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("[origin]\ncontainer-image-reference=ostree-unverified-registry:{image}\n")).unwrap();
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(time);
        File::options().write(true).open(&path).unwrap().set_modified(t).unwrap();
    }

    fn entry(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// The image of the ext4 file system made of `tree`.
    fn image_of(w: &Work, tree: &str, esp: Option<&Path>) -> Result<String, String> {
        cmd(&w.0, "mke2fs", &["-q", "-F", "-t", "ext4", "-d", tree, "root.img", "16M"]);
        image(File::open(w.p("root.img")).unwrap(), esp)
    }

    #[test]
    fn ostree_default_entry() {
        let w = Work::new("psboot-installed-ostree");
        let (old, new) = ("a".repeat(64), "b".repeat(64));
        let deploy = w.p("t/ostree/deploy/default/deploy");
        for (c, image, time) in [(&old, AURORA, 1_767_225_600), (&new, BAZZITE, 1_769_904_000)] {
            fs::create_dir_all(deploy.join(format!("{c}.0"))).unwrap();
            origin(deploy.join(format!("{c}.0.origin")), image, time);
        }
        assert_eq!(image_of(&w, "t", None).as_deref(), Ok(BAZZITE), "no entries: the newest origin");
        // As ostree has them: boot.1 a short symlink, each deployment's a long one.
        let boot = w.p("t/ostree/boot.1.1/default/c0ffee");
        fs::create_dir_all(&boot).unwrap();
        symlink("boot.1.1", w.p("t/ostree/boot.1")).unwrap();
        symlink(format!("../../../deploy/default/deploy/{old}.0"), boot.join("0")).unwrap();
        symlink(format!("../../../deploy/default/deploy/{new}.0"), boot.join("1")).unwrap();
        fs::create_dir_all(w.p("t/boot")).unwrap();
        symlink("loader.1", w.p("t/boot/loader")).unwrap();
        let entries = w.p("t/boot/loader.1/entries");
        let opts = |n: u32| format!("options root=LABEL=ps5root rw ostree=/ostree/boot.1/default/c0ffee/{n}\n");
        entry(entries.join("ostree-1.conf"), &format!("title rolled back\nversion 1\n{}", opts(1)));
        entry(entries.join("ostree-2.conf"), &format!("title default\nversion 2\n{}", opts(0)));
        assert_eq!(image_of(&w, "t", None).as_deref(), Ok(AURORA), "the default entry's, not the newest");
        entry(entries.join("ostree-2.conf"), "version 2\noptions root=LABEL=ps5root rw\n");
        assert!(image_of(&w, "t", None).unwrap_err().contains("neither ostree= nor composefs="));
    }

    #[test]
    fn composefs_default_entry() {
        let w = Work::new("psboot-installed-composefs");
        let (old, new) = ("1".repeat(64), "2".repeat(64));
        origin(w.p(&format!("t/state/deploy/{old}/{old}.origin")), AURORA, 1_767_225_600);
        origin(w.p(&format!("t/state/deploy/{new}/{new}.origin")), BAZZITE, 1_769_904_000);
        fs::create_dir_all(w.p("t/composefs")).unwrap();
        let esp = w.p("esp");
        fs::create_dir_all(&esp).unwrap();
        assert_eq!(image_of(&w, "t", Some(&esp)).as_deref(), Ok(BAZZITE), "no entries: the newest origin");
        let conf = |key: &str, d: &str| format!("version 44\nsort-key {key}\noptions rw composefs={d}\n");
        entry(esp.join("loader/entries/bootc_fedora-44-0.conf"), &conf("bootc-fedora-1", &new));
        entry(esp.join("loader/entries/bootc_fedora-44-1.conf"), &conf("bootc-fedora-0", &old));
        assert_eq!(image_of(&w, "t", Some(&esp)).as_deref(), Ok(AURORA), "the lowest sort-key");
    }
}
