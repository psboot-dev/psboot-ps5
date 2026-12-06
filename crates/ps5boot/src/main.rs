//! PS5 stage-1: psboot with what the PS5 needs (README). `ps5boot load`
//! loads it for warm reboots.
use ps5_bootc_common::cmdline;
use psboot::disk::Root;
use psboot::{Boot, Picked, Place, Plugin, fail, log, ui};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

mod display_debug;
mod fat;
mod firmware;
mod installer;
mod modeset;
mod next;
mod reboot;
mod regdump;
mod regtrace;

const PREFIX: &str = "ps5boot";
/// The DualSense's buttons for the menu: this initramfs has no profiles of psboot's pad plugin.
const PAD: &str = "\
id 054c:*
south cross
east circle
north triangle
west square
l1 L1
r1 R1
l2 L2
r2 R2
select Create
start Options
";

/// The PS5 itself: its driver lists, the FAT with the boot files, the display handoff, the power menu.
struct Ps5 {
    /// psboot.efi=<the FAT with the boot files>, once found.
    efi: OnceLock<Option<String>>,
}

static PS5: Ps5 = Ps5 { efi: OnceLock::new() };

fn main() {
    psboot::set_name(PREFIX);
    // A command line from before the options were psboot.<key>. Nothing else runs yet.
    if let Some((now, old)) = cmdline::renamed(&psboot_core::kernel_cmdline()) {
        if !old.is_empty() {
            log!("{} read as psboot.<key>", old.join(" "));
        }
        unsafe { std::env::set_var("PSBOOT_CMDLINE", now) };
    }
    ps5_bootc_common::gpt::also_at(ps5_bootc_common::gpt::PS5_HEADER_LBA);
    match std::env::args().nth(1).as_deref() {
        Some("dump-display") => {
            let Some(to) = std::env::args().nth(2) else { fail("usage: ps5boot dump-display <file>") };
            return regdump::dump(Path::new(&to)).unwrap_or_else(|e| fail(format!("dump-display: {e}")));
        }
        Some("load") => return reboot::load().unwrap_or_else(|e| fail(format!("{e}; the reboot will not use kexec"))),
        _ => {}
    }
    ui::pad::add(PAD);
    // In this order: the display debug hooks run before the menu's drivers load and before files are kept;
    // Handed unmounts what they kept files on.
    let mut plugins: Vec<&'static dyn Plugin> =
        vec![&display_debug::DisplayDebug, &PS5, &installer::Installer, &firmware::Handed];
    // The power items are the PS5's own.
    plugins.extend(psboot::builtin().into_iter().filter(|p| p.name() != "power"));
    psboot::run("ps5-bootc", plugins)
}

/// The driver list for a group: the menu's is stage-1's, Wi-Fi's is the network's.
fn list(group: &str) -> String {
    let name = match group {
        "menu" => "stage1",
        "wifi" => "net",
        g => g,
    };
    format!("{name}.list")
}

/// A firmware reboot: the PS5 OS starts.
fn firmware_reboot() -> ! {
    psboot::stop();
    unsafe {
        libc::sync();
        libc::reboot(libc::LINUX_REBOOT_CMD_RESTART);
    }
    fail("reboot failed")
}

impl Plugin for Ps5 {
    fn name(&self) -> &'static str {
        "ps5"
    }

    fn options(&self) -> &'static [&'static str] {
        &["ps5.keep_display"]
    }

    /// No drivers for a menu in this initramfs.
    fn no_menu(&self) -> bool {
        !self.has_modules("menu")
    }

    fn has_modules(&self, group: &str) -> bool {
        Path::new(ps5_bootc_common::kmod::DIR).join(list(group)).exists()
    }

    fn load_modules(&self, group: &str) -> Vec<String> {
        if self.has_modules(group) { ps5_bootc_common::kmod::load(&list(group)) } else { vec![] }
    }

    fn home(&self) -> Option<(PathBuf, PathBuf)> {
        fat::home()
    }

    /// ps5boot-entries.txt on the FAT for the payload, and the FAT for /boot/efi (prepare may name the ESP instead).
    fn arguments(&self, roots: &[Root]) -> Vec<String> {
        self.efi.get_or_init(|| fat::write_entries(roots)).iter().flat_map(|s| fat::efi_args(s)).collect()
    }

    /// psboot.ps5.keep_display=<n>, from psboot's command line or else the entry's, 1 when neither names it:
    /// amdgpu leaves the picture on for the next kernel, in the screen_info that kexec_file_load passes on.
    fn prepare(&self, b: &mut Boot) {
        fat::esp_for(b);
        let p = Path::new("/sys/module/amdgpu/parameters/keep_display");
        let entry = || cmdline::get(&b.options.join(" "), "psboot.ps5.keep_display").map(str::to_string);
        let n = psboot_core::option("ps5.keep_display").or_else(entry).unwrap_or_else(|| "1".into());
        // No amdgpu: no picture to keep.
        if p.exists()
            && let Err(e) = fs::write(p, &n)
        {
            log!("keep_display={n}: {}: {e}", p.display());
        }
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place != Place::Power {
            return vec![];
        }
        let title = "Restart into the PS5 OS";
        vec![ui::Item { title: title.into(), look: ui::Look::system("restart", title, 0x6b7280), ..Default::default() }]
    }

    fn picked(&self, _place: Place, _n: usize) -> Picked {
        log!("rebooting into the PS5 OS");
        firmware_reboot()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pad() {
        assert!(psboot::ui::pad::add(super::PAD));
    }
}
