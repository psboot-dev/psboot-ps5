//! psboot-ps5's options, `psboot.<key>=`, by key, and the one rule for the values that turn one on.
use psboot::{boolean, kernel_option, option};

pub const BOOT_LOGS: &str = "ps5.boot_logs";
pub const BOOT_TRIES: &str = "ps5.boot_tries";
pub const CHAINED: &str = "ps5.chained";
/// `=1`, by the kernel that kexecs psboot: its amdgpu has started the GPU ([`gpu_on`]).
pub const GPU_ON: &str = "ps5.gpu_on";
pub const KEEP_DISPLAY: &str = "ps5.keep_display";
/// amdgpu's own parameter for [`KEEP_DISPLAY`].
pub const KEEP_DISPLAY_PARAM: &str = "/sys/module/amdgpu/parameters/keep_display";
pub const ROLLBACK: &str = "ps5.rollback";
pub const STARTED_FROM: &str = "ps5.started_from";
#[cfg(feature = "display-debug")]
pub const DUMP_DISPLAY: &str = "ps5.dump_display";
#[cfg(feature = "display-debug")]
pub const TRACE_DISPLAY: &str = "ps5.trace_display";
#[cfg(feature = "display-debug")]
pub const TRACE_MODES: &str = "ps5.trace_modes";

/// `psboot.<key>`, as a command line has it.
pub fn arg(key: &str) -> String {
    format!("psboot.{key}")
}

/// Whether psboot's options turn `key` on: 1, yes, true, on ([`boolean`]).
pub fn on(key: &str) -> bool {
    is_on(option(key))
}

/// [`on`] by the kernel's own command line alone, which no saved config adds to.
pub fn kernel_on(key: &str) -> bool {
    is_on(kernel_option(key))
}

/// Whether the GPU was started since the PS5 OS, by this kernel's amdgpu or one before.
pub fn gpu_on() -> bool {
    std::path::Path::new(KEEP_DISPLAY_PARAM).exists() || kernel_on(GPU_ON)
}

/// `args` for the next psboot, with [`GPU_ON`] when `on`.
pub fn with_gpu_on(args: &str, on: bool) -> String {
    if on { ps5_platform::cmdline::set(args, &arg(GPU_ON), "1") } else { args.into() }
}

fn is_on(value: Option<String>) -> bool {
    value.as_deref().and_then(boolean) == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turned_on() {
        let on = |v: Option<&str>| is_on(v.map(String::from));
        assert!(["1", "yes", "true", "on", "ON"].iter().all(|v| on(Some(v))));
        assert!(!["0", "no", "off", "", "2"].iter().any(|v| on(Some(v))) && !on(None));
    }

    #[test]
    fn the_gpu_is_on() {
        assert_eq!(with_gpu_on("quiet psboot.menu=0", true), "quiet psboot.menu=0 psboot.ps5.gpu_on=1");
        assert_eq!(with_gpu_on("quiet", false), "quiet");
    }

    #[test]
    fn the_payloads_names() {
        assert_eq!(arg(ROLLBACK), ps5_platform::arg::ROLLBACK);
        assert_eq!(arg(STARTED_FROM), ps5_platform::arg::STARTED_FROM);
    }
}
