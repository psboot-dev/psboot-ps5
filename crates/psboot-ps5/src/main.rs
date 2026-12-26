//! PS5 stage-1: psboot with what the PS5 needs (README). `psboot-ps5 load`
//! loads it for warm reboots.
use ps5_platform::cmdline;
use ps5_platform::root::is_m2;
use psboot::disk::Root;
use psboot::{Boot, Opts, Plugin, bls, fail, log, ui};
use psboot_bootc_layout::next::{Listed, previous};
use std::ffi::CStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, Once, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

mod boot_logs;
mod count;
#[cfg(feature = "display-debug")]
mod display_debug;
mod fat;
mod firmware;
mod installer;
#[cfg(feature = "display-debug")]
mod modeset;
mod opt;
mod pairings;
mod reboot;
#[cfg(feature = "display-debug")]
mod regdump;
#[cfg(feature = "display-debug")]
mod regtrace;
mod state;
mod trampoline;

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
    /// The root psboot chose and, for psboot.ps5.rollback, its entries in boot order.
    root: OnceLock<PathBuf>,
    listed: OnceLock<Vec<Listed>>,
}

static PS5: Ps5 = Ps5 { root: OnceLock::new(), listed: OnceLock::new() };
/// The plugins psboot runs, for the trampoline's kexec.
static PLUGINS: OnceLock<Vec<&'static dyn Plugin>> = OnceLock::new();

fn plugins() -> &'static [&'static dyn Plugin] {
    PLUGINS.get().map_or(&[], Vec::as_slice)
}

/// amdgpu, loading while the root is looked for ([`Ps5::early`]): closed once that is done.
static GPU: Mutex<Option<Receiver<()>>> = Mutex::new(None);

/// Waits until amdgpu, if it is loading, is there: no kexec gets past a driver that hangs as it starts.
fn gpu_loaded() {
    if let Some(done) = GPU.lock().unwrap_or_else(|e| e.into_inner()).take()
        && done.recv_timeout(Duration::from_secs(10)) == Err(RecvTimeoutError::Timeout)
    {
        log!("amdgpu is still starting after 10 s; waiting for it");
        let _ = done.recv();
    }
}

/// amdgpu leaves the picture on for the next kernel, in the screen_info that kexec_file_load passes on, as
/// psboot.ps5.keep_display=<n> says: psboot's, else `entry`'s, else 1.
fn keep_picture(entry: impl FnOnce() -> Option<String>) {
    let start = Instant::now();
    gpu_loaded();
    let p = Path::new(opt::KEEP_DISPLAY_PARAM);
    if !p.exists() {
        return;
    }
    if !opt::drives_gpu() {
        return log!("amdgpu is loaded but drives no GPU: no picture to keep");
    }
    let n = psboot::option(opt::KEEP_DISPLAY).or_else(entry).unwrap_or_else(|| "1".into());
    // The picture is on amdgpu's framebuffer, no more on the firmware's, before that is handed on.
    ui::logo_log_now();
    log!("waited {} ms for the GPU", start.elapsed().as_millis());
    if let Err(e) = fs::write(p, &n) {
        log!("keep_display={n}: {}: {e}", p.display());
    }
}

/// psboot.ps5.rollback=1 on the kernel's command line, which no config saves: for this boot.
fn rollback() -> bool {
    opt::kernel_on(opt::ROLLBACK)
}

/// A mount point given as a C string, as text.
const fn text(c: &'static CStr) -> &'static str {
    match c.to_str() {
        Ok(s) => s,
        Err(_) => panic!("not UTF-8"),
    }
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

fn main() {
    psboot::set_name(PREFIX);
    let mut line = psboot::kernel_cmdline();
    // Boots count also where LoaderBootCountPath cannot be set: `psbootctl bless good` marks them good by
    // psboot.counted=.
    if cmdline::get(&line, "psboot.count").is_none() {
        line.push_str(" psboot.count=always");
    }
    psboot::set_kernel_cmdline(&line);
    match std::env::args().nth(1).as_deref() {
        #[cfg(feature = "display-debug")]
        Some("dump-display") => {
            let Some(to) = std::env::args().nth(2) else { fail("usage: psboot-ps5 dump-display <file>") };
            return regdump::dump(Path::new(&to)).unwrap_or_else(|e| fail(format!("dump-display: {e}")));
        }
        Some("load") => return reboot::load().unwrap_or_else(|e| fail(format!("{e}; the reboot will not use kexec"))),
        Some("blessed") => {
            match count::COUNTER.bless() {
                Ok(true) => {}
                Ok(false) => log!("not the default entry's deployment: the boot files stay"),
                Err(e) => fail(format!("blessed: {e}")),
            }
            return;
        }
        Some("import-pairings") => {
            return pairings::run().unwrap_or_else(|e| fail(format!("import-pairings: {e}")));
        }
        Some("move-state") => return state::moved(Path::new("/var"), || true),
        _ => {}
    }
    psboot::screen();
    ui::pad::add(PAD);
    // In this order: the display debug hooks run before the menu's drivers load and before files are kept; PS5 waits
    // for the GPU before the logs are kept; Handed unmounts what they kept files on, and is after psboot's kernel-bundle,
    // as it goes by the kernel that boots.
    let mut plugins: Vec<&'static dyn Plugin> = vec![];
    #[cfg(feature = "display-debug")]
    plugins.push(&display_debug::DisplayDebug);
    plugins.extend([&PS5 as &dyn Plugin, &boot_logs::BootLogs, &installer::Installer]);
    plugins.extend(psboot::builtin());
    plugins.push(&firmware::Handed);
    let _ = PLUGINS.set(plugins.clone());
    psboot::run("psboot", plugins)
}

/// The driver list for a group: the menu's is stage-1's, Wi-Fi's is the network's. `gpu` is the menu's up to amdgpu.
fn list(group: &str) -> String {
    let name = match group {
        "menu" => "stage1",
        "wifi" => "net",
        g => g,
    };
    format!("{name}.list")
}

impl Plugin for Ps5 {
    fn name(&self) -> &'static str {
        "ps5"
    }

    fn options(&self) -> &'static [&'static str] {
        &[opt::KEEP_DISPLAY]
    }

    /// The shim's, for this kernel: its programs' writes to /dev/kmsg stay rate-limited. psboot keeps its quiet and
    /// loglevel= itself.
    fn not_passed(&self) -> &'static [&'static str] {
        &["printk.devkmsg"]
    }

    /// No drivers for a menu in this initramfs.
    fn no_menu(&self) -> bool {
        !self.has_modules("menu")
    }

    fn has_modules(&self, group: &str) -> bool {
        Path::new(psboot_install::MODULES_DIR).join(list(group)).exists()
    }

    fn load_modules(&self, group: &str) -> Vec<String> {
        if group == "menu" {
            gpu_loaded();
        }
        if self.has_modules(group) { psboot_install::load_modules(&list(group)) } else { vec![] }
    }

    /// With no menu too: at a cold boot the picture can be lost when the OS's amdgpu is the first to start the GPU.
    fn early(&self, _: &Opts) {
        if !opt::kernel_on(opt::GPU_ON) {
            let (loading, done) = mpsc::channel();
            *GPU.lock().unwrap_or_else(|e| e.into_inner()) = Some(done);
            thread::spawn(move || {
                let _loading = loading;
                PS5.load_modules("gpu").iter().for_each(|m| log!("could not load {m}"));
            });
        }
    }

    fn home(&self) -> Option<(PathBuf, PathBuf)> {
        fat::home()
    }

    /// The M.2 SSD's GPT, where the PS5 kernel reads it.
    fn gpt_at(&self, disk: &Path) -> Option<u64> {
        use ps5_platform::gpt::{read_at, table_at};
        let at = is_m2(&disk.file_name()?.to_string_lossy()).then_some(ps5_platform::gpt::PS5_HEADER_LBA)?;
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
        Some(is_m2(name) as u8)
    }

    /// The first root found, before the menu: from /data, its disk's psboot takes over.
    fn found(&self, dev: &Path) {
        if self.root.set(dev.into()).is_ok() {
            trampoline::hand_over(dev, plugins(), || keep_picture(|| None));
        }
    }

    fn scanning(&self, dev: &Path, root: &Path) {
        if rollback() && self.root.get().is_some_and(|d| d == dev) {
            let on = bls::Mounted(root);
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
            let word = match previous(list, psboot::option("entry").as_deref()) {
                Some(id) => {
                    log!("psboot.ps5.rollback: the previous deployment, {id}");
                    format!("psboot.entry={id}")
                }
                None => {
                    log!("psboot.ps5.rollback: no previous deployment to boot (none, or it failed): the menu");
                    format!("{}={}", ps5_platform::arg::MENU, ps5_platform::arg::MENU_WAITS)
                }
            };
            psboot::config::once(&word);
        });
    }

    fn prepare(&self, b: &mut Boot) {
        keep_picture(|| cmdline::get(&b.options.join(" "), &opt::arg(opt::KEEP_DISPLAY)).map(str::to_string));
    }

    /// The root's disk has an ESP with psboot on it, not the one this psboot started from: that one boots it.
    fn boot(&self, b: &Boot) {
        trampoline::boot(b, plugins());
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
}
