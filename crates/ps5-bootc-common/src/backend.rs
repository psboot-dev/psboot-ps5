//! bootc's backends.
use crate::filesystem::one_of;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backend {
    #[default]
    Ostree,
    Composefs,
}

impl Backend {
    pub const ALL: [Backend; 2] = [Backend::Ostree, Backend::Composefs];

    pub fn name(self) -> &'static str {
        match self {
            Backend::Ostree => "ostree",
            Backend::Composefs => "composefs",
        }
    }

    /// Kernels and boot entries go to an ESP, laid out for systemd-boot (which psboot stands in for),
    /// rather than the root's /boot.
    pub fn uses_esp(self) -> bool {
        self == Backend::Composefs
    }
}

impl FromStr for Backend {
    type Err = String;

    fn from_str(name: &str) -> Result<Backend, String> {
        Backend::ALL
            .into_iter()
            .find(|b| b.name() == name)
            .ok_or_else(|| format!("backend {name}: {}", one_of(Backend::ALL.map(Backend::name))))
    }
}
