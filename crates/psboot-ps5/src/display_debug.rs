//! psboot.ps5.dump_display / trace_display / trace_modes: what amdgpu does to the display, kept in /var.
use crate::{fat, firmware, modeset, regdump, regtrace};
use psboot::{Boot, Plugin, log};
use std::fs;
use std::path::Path;
use std::sync::Once;

/// The display registers from before amdgpu loaded.
const DUMP: &str = "/tmp/display-psboot.txt";
/// amdgpu's register accesses as it lights the screen.
const TRACE: &str = "/tmp/amdgpu-psboot.txt";
const MODES_LOG: &str = "/tmp/trace-modes.log";

pub struct DisplayDebug;

fn on(key: &str) -> bool {
    psboot_core::option(key).as_deref() == Some("1")
}

impl Plugin for DisplayDebug {
    fn name(&self) -> &'static str {
        "ps5-display-debug"
    }

    fn options(&self) -> &'static [&'static str] {
        &["ps5.dump_display", "ps5.trace_display", "ps5.trace_modes"]
    }

    /// Before the menu's drivers: listed ahead of the plugin that loads them.
    fn load_modules(&self, group: &str) -> Vec<String> {
        if group != "menu" {
            return vec![];
        }
        if on("ps5.dump_display") {
            match regdump::dump(Path::new(DUMP)) {
                Ok(()) => log!("display registers dumped"),
                Err(e) => log!("dump_display: {e}"),
            }
        }
        if on("ps5.trace_display") {
            static ONCE: Once = Once::new();
            ONCE.call_once(|| regtrace::start().unwrap_or_else(|e| log!("trace_display: {e}")));
        }
        vec![]
    }

    fn prepare(&self, b: &mut Boot) {
        let var = firmware::var(&b.options);
        let var = var.as_deref();
        if on("ps5.trace_display") {
            match regtrace::stop(Path::new(TRACE)) {
                Ok(()) => firmware::keep(
                    var,
                    "amdgpu's registers",
                    Path::new(TRACE),
                    "lib/psboot-ps5/amdgpu-psboot.txt",
                    0o644,
                ),
                Err(e) => log!("trace_display: {e}"),
            }
        }
        if on("ps5.trace_modes") {
            let mut notes = vec![format!("/var: {}", var.map_or("not found".into(), |v| v.display().to_string()))];
            let keep = |tmp: &Path, name: &str| {
                let to = format!("lib/psboot-ps5/amdgpu-{name}.txt");
                firmware::keep(var, &format!("the {name} trace"), tmp, &to, 0o644);
            };
            if let Err(e) = modeset::trace(&mut notes, keep) {
                notes.push(e.to_string());
            }
            // Where it went, or why not; on the FAT with the boot files when there is no /var.
            let text = notes.iter().map(|n| format!("trace_modes: {n}\n")).collect::<String>();
            if fs::write(MODES_LOG, &text).is_ok() && var.is_some() {
                firmware::keep(
                    var,
                    "the trace_modes log",
                    Path::new(MODES_LOG),
                    "lib/psboot-ps5/trace-modes.log",
                    0o644,
                );
            } else {
                fat::write("trace-modes.log", &text);
            }
        }
        if Path::new(DUMP).exists() {
            firmware::keep(var, "the display registers", Path::new(DUMP), "lib/psboot-ps5/display-psboot.txt", 0o644);
        }
    }
}
