//! Boot counting of the PS5's deployments: psboot's, with psboot-ps5's state files.
use psboot_bootc_layout::count::Counter;

pub const COUNTER: Counter = Counter {
    blessed: "/var/lib/psboot-ps5/blessed",
    tried: "/var/lib/psboot-ps5/tried",
    bind: "/run/psboot-ps5-entries",
    option: crate::opt::BOOT_TRIES,
};

#[cfg(test)]
mod tests {
    use super::*;
    use psboot::bls::Mounted;
    use psboot_bootc_layout::count::add_tries_in;
    use psboot_bootc_layout::next::Deployment;
    use std::fs;
    use std::path::{Path, PathBuf};

    /// The disk tests/bootc-test.sh installed with the ostree backend, mounted at $PSBOOT_PS5_INSTALLED as ostree
    /// mounts /sysroot (read-only).
    fn installed() -> Option<PathBuf> {
        std::env::var_os("PSBOOT_PS5_INSTALLED").map(PathBuf::from)
    }

    fn one<T>(mut all: Vec<T>) -> T {
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    #[test]
    fn installed_load() {
        let Some(top) = installed() else { return };
        let stateroot = one(fs::read_dir(top.join("ostree/deploy")).unwrap().flatten().collect()).path();
        let deploys = fs::read_dir(stateroot.join("deploy")).unwrap().flatten().map(|d| d.path());
        let d = Deployment::Ostree(one(deploys.filter(|p| p.is_dir()).collect()));
        let bind = Path::new(COUNTER.bind);
        let to = add_tries_in(&top, &d, &top, 3, bind).unwrap().expect("the deployment's entry");
        assert!(to.to_string_lossy().ends_with("+3.conf"), "{}", to.display());
        assert!(fs::write(to.with_file_name("probe"), "").is_err(), "still read-only");
        assert_eq!(one(Mounted(&top).entries()).1.tries, Some((3, 0)));
        assert_eq!(add_tries_in(&top, &d, &top, 3, bind).unwrap(), None, "counted already");
    }
}
