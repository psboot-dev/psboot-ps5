//! PS5 stage-1: psboot with what the PS5 needs (README). `psboot-ps5 load`
//! loads it for warm reboots.
use ps5_platform::cmdline;
use psboot::disk::Root;
use psboot::{Boot, Plugin, bls, fail, log, ui};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};

mod boot_logs;
mod count;
#[cfg(feature = "display-debug")]
mod display_debug;
mod fat;
mod firmware;
mod installer;
#[cfg(feature = "display-debug")]
mod modeset;
mod next;
mod reboot;
#[cfg(feature = "display-debug")]
mod regdump;
#[cfg(feature = "display-debug")]
mod regtrace;
mod state;

const PREFIX: &str = "psboot-ps5";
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

/// The PS5 itself: its driver lists, the FAT with the boot files, the display handoff. Restart (the kernel's) starts
/// the PS5 OS.
struct Ps5 {
    /// How Linux names the FAT with the boot files, once found.
    efi: OnceLock<Option<String>>,
    /// The root psboot chose and, for psboot.ps5.rollback, its entries in boot order.
    root: OnceLock<PathBuf>,
    listed: OnceLock<Vec<Listed>>,
}

static PS5: Ps5 = Ps5 { efi: OnceLock::new(), root: OnceLock::new(), listed: OnceLock::new() };

/// An entry: psboot's id, systemd-boot's, and whether it is out of tries.
type Listed = (String, String, bool);

/// psboot.ps5.rollback=1 on the kernel's command line, which no config saves: for this boot.
fn rollback() -> bool {
    psboot_core::kernel_option("ps5.rollback").as_deref().and_then(psboot_core::boolean) == Some(true)
}

/// An environment variable the tests set to stand in for a path.
#[cfg(feature = "test-hooks")]
fn test_hook(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Release builds read no test hooks.
#[cfg(not(feature = "test-hooks"))]
fn test_hook(_: &str) -> Option<String> {
    None
}

/// The entry bootc would roll back to, of a root's in boot order: the first that has tries left and is not the
/// default one, which is the one `want` names as psboot.entry= does, else the first.
fn previous<'a>(list: &'a [Listed], want: Option<&str>) -> Option<&'a str> {
    let default = want.and_then(|w| list.iter().position(|(id, name, _)| bls::named(id, name, w))).unwrap_or(0);
    list.iter().enumerate().find(|(n, e)| *n != default && !e.2).map(|(_, e)| e.0.as_str())
}

fn main() {
    psboot::set_name(PREFIX);
    let mut line = psboot_core::kernel_cmdline();
    // Boots count also where LoaderBootCountPath cannot be set: `psbootctl bless good` marks them good by
    // psboot.counted=.
    if cmdline::get(&line, "psboot.count").is_none() {
        line.push_str(" psboot.count=always");
    }
    unsafe { std::env::set_var("PSBOOT_CMDLINE", line) };
    match std::env::args().nth(1).as_deref() {
        #[cfg(feature = "display-debug")]
        Some("dump-display") => {
            let Some(to) = std::env::args().nth(2) else { fail("usage: psboot-ps5 dump-display <file>") };
            return regdump::dump(Path::new(&to)).unwrap_or_else(|e| fail(format!("dump-display: {e}")));
        }
        Some("load") => return reboot::load().unwrap_or_else(|e| fail(format!("{e}; the reboot will not use kexec"))),
        Some("blessed") => return count::bless().unwrap_or_else(|e| fail(format!("blessed: {e}"))),
        Some("move-state") => return state::moved(Path::new("/var"), || true),
        _ => {}
    }
    ui::pad::add(PAD);
    // In this order: the display debug hooks run before the menu's drivers load and before files are kept;
    // Handed unmounts what they kept files on.
    let mut plugins: Vec<&'static dyn Plugin> = vec![];
    #[cfg(feature = "display-debug")]
    plugins.push(&display_debug::DisplayDebug);
    plugins.extend([&boot_logs::BootLogs as &dyn Plugin, &PS5, &installer::Installer, &firmware::Handed]);
    plugins.extend(psboot::builtin());
    psboot::run("psboot", plugins)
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

/// Whether a block device is the M.2 SSD or on it: the PS5's only NVMe disk.
fn m2(name: &str) -> bool {
    name.starts_with("nvme")
}

impl Plugin for Ps5 {
    fn name(&self) -> &'static str {
        "ps5"
    }

    fn options(&self) -> &'static [&'static str] {
        &["ps5.keep_display"]
    }

    /// The shim's, for this kernel: the entry's own options say how quiet its boot is (rhgb), and its programs'
    /// writes to /dev/kmsg stay rate-limited.
    fn not_passed(&self) -> &'static [&'static str] {
        &["quiet", "printk.devkmsg"]
    }

    /// No drivers for a menu in this initramfs.
    fn no_menu(&self) -> bool {
        !self.has_modules("menu")
    }

    fn has_modules(&self, group: &str) -> bool {
        Path::new(ps5_platform::kmod::DIR).join(list(group)).exists()
    }

    fn load_modules(&self, group: &str) -> Vec<String> {
        if self.has_modules(group) { ps5_platform::kmod::load(&list(group)) } else { vec![] }
    }

    fn home(&self) -> Option<(PathBuf, PathBuf)> {
        fat::home()
    }

    /// The M.2 SSD's GPT, where the PS5 kernel reads it.
    fn gpt_at(&self, disk: &Path) -> Option<u64> {
        use ps5_platform::gpt::{read_at, table_at};
        let at = m2(&disk.file_name()?.to_string_lossy()).then_some(ps5_platform::gpt::PS5_HEADER_LBA)?;
        static SAID: std::sync::Once = std::sync::Once::new();
        if let Ok(f) = std::fs::File::open(disk)
            && read_at(&f, at, 512).is_none()
            && table_at(&f, at, 512).is_some()
        {
            SAID.call_once(|| log!("{}: the GPT at LBA {at} fails its checks and is not read", disk.display()));
        }
        Some(at)
    }

    /// USB drives before the M.2 SSD, each by name.
    fn disk_rank(&self, name: &str) -> Option<u8> {
        Some(m2(name) as u8)
    }

    fn found(&self, dev: &Path) {
        let _ = self.root.set(dev.into());
    }

    fn scanning(&self, dev: &Path, root: &Path) {
        if rollback() && self.root.get().is_some_and(|d| d == dev) {
            let on = bls::Root(root);
            let failed = |e: &bls::Entry| matches!(e.tries, Some((0, _)));
            let listed = |(conf, e): &(PathBuf, bls::Entry)| (on.entry_id(conf, e), bls::loader_id(conf, e), failed(e));
            let _ = self.listed.set(on.entries().iter().map(listed).collect());
        }
    }

    /// psboot.ps5.rollback=1: the previous deployment as psboot.entry= for this boot, over a saved one; without one,
    /// the menu, which waits.
    fn scanned(&self, _: &[Root]) {
        static ASKED: Once = Once::new();
        if !rollback() {
            return;
        }
        ASKED.call_once(|| {
            let list = self.listed.get().map_or(&[][..], Vec::as_slice);
            let word = match previous(list, psboot_core::option("entry").as_deref()) {
                Some(id) => {
                    log!("psboot.ps5.rollback: the previous deployment, {id}");
                    format!("psboot.entry={id}")
                }
                None => {
                    log!("psboot.ps5.rollback: no previous deployment to boot (none, or it failed): the menu");
                    format!("psboot.menu={}", u64::MAX)
                }
            };
            psboot_core::config::once(&word);
        });
    }

    /// psboot-ps5-entries.txt on the FAT for the payload.
    fn arguments(&self, roots: &[Root]) -> Vec<String> {
        self.efi.get_or_init(|| fat::write_entries(roots));
        vec![]
    }

    /// psboot.ps5.keep_display=<n>, from psboot's command line or else the entry's, 1 when neither names it:
    /// amdgpu leaves the picture on for the next kernel, in the screen_info that kexec_file_load passes on.
    fn prepare(&self, b: &mut Boot) {
        fat::esp_mount(b, self.efi.get().cloned().flatten().as_deref());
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
}

#[cfg(test)]
mod tests {
    use psboot::Plugin;
    use std::path::Path;

    #[test]
    fn test_hooks_only_with_the_feature() {
        // PATH is set wherever tests run.
        assert_eq!(super::test_hook("PATH").is_some(), cfg!(feature = "test-hooks"));
    }

    #[test]
    fn pad() {
        assert!(psboot::ui::pad::add(super::PAD));
    }

    #[test]
    fn only_the_m2_ssd_has_the_ps5_gpt_and_comes_last() {
        let at = |disk: &str| super::PS5.gpt_at(Path::new(disk));
        assert_eq!(at("/dev/nvme0n1"), Some(ps5_platform::gpt::PS5_HEADER_LBA));
        assert_eq!(at("/dev/sda"), None);
        let mut disks = ["nvme0n1", "sdb", "mmcblk0", "sda"];
        disks.sort_by_key(|d| (super::PS5.disk_rank(d), *d));
        assert_eq!(disks, ["mmcblk0", "sda", "sdb", "nvme0n1"]);
    }

    #[test]
    fn rollback_boots_the_first_entry_that_is_not_the_default_and_has_not_failed() {
        let e = |id: &str, failed| (id.to_string(), format!("{id}.conf"), failed);
        let list = [e("new", false), e("old", false), e("older", false)];
        assert_eq!(super::previous(&list, None), Some("old"), "the default one is skipped");
        assert_eq!(super::previous(&list, Some("old")), Some("new"), "psboot.entry= names the default one");
        assert_eq!(super::previous(&list, Some("OLD.conf")), Some("new"), "by systemd-boot's id, too");
        assert_eq!(super::previous(&list, Some("gone")), Some("old"), "no such entry: psboot boots the first");
        let list = [e("new", false), e("old", true), e("older", false)];
        assert_eq!(super::previous(&list, None), Some("older"), "a failed one is skipped");
        assert_eq!(super::previous(&list[..2], None), None, "none left");
        assert_eq!(super::previous(&list[..1], None), None);
        assert_eq!(super::previous(&[], None), None);
    }
}
