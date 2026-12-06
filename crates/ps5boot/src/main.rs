//! PS5 stage-1: psboot with what the PS5 needs (README). `ps5boot load`
//! loads it for warm reboots.
use ps5_bootc_common::root::{M2_ROOT, USB_ROOT};
use ps5_bootc_common::{cmdline, conf};
use psboot::disk::Root;
use psboot::{Boot, Opts, Picked, Place, Plugin, fail, log, ui};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::thread::sleep;
use std::time::Duration;

mod fat;
mod firmware;
mod modeset;
mod next;
mod reboot;
mod regdump;
mod regtrace;

const INSTALLER: &str = "/usr/bin/ps5-bootc-install";
const BT_SYNC: &str = "/ps5-bt-sync.json";
/// The PS5 OS's pairings and Wi-Fi networks the loader handed to psboot; /var keeps them for warm reboots.
pub const CONNECTION: &str = "/psboot/connection.json";
pub const KEPT_CONNECTION: &str = "lib/ps5-bootc/connection.json";
/// psboot.ps5.dump_display=1: the display registers from before amdgpu loaded.
const DUMP: &str = "/tmp/display-psboot.txt";
/// psboot.ps5.trace_display=1: amdgpu's register accesses as it lights the screen.
const TRACE: &str = "/tmp/amdgpu-psboot.txt";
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

struct Ps5 {
    /// ps5boot.efi=<the FAT with the boot files>, once found.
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
    if std::env::args().nth(1).as_deref() == Some("dump-display") {
        let Some(to) = std::env::args().nth(2) else { fail("usage: ps5boot dump-display <file>") };
        return regdump::dump(Path::new(&to)).unwrap_or_else(|e| fail(format!("dump-display: {e}")));
    }
    if std::env::args().nth(1).as_deref() == Some("load") {
        return reboot::load().unwrap_or_else(|e| fail(format!("{e}; the reboot will not use kexec")));
    }
    ui::pad::add(PAD);
    // The power icon is the PS5's own.
    let mut plugins: Vec<&'static dyn Plugin> = vec![&PS5];
    plugins.extend(psboot::builtin().into_iter().filter(|p| p.name() != "power"));
    psboot::run("ps5-bootc", plugins)
}

/// Wi-Fi's drivers are the network's.
fn list(group: &str) -> String {
    let name = match group {
        "menu" => "stage1",
        "wifi" => "net",
        g => g,
    };
    format!("{name}.list")
}

fn run_installer(root: &str) -> bool {
    match Command::new(INSTALLER).args(["auto", root]).status().map(|s| s.code()) {
        Ok(Some(0)) => true,
        Ok(Some(2)) => {
            log!("rebooting in 5 s");
            sleep(Duration::from_secs(5));
            unsafe {
                libc::sync();
                libc::reboot(libc::LINUX_REBOOT_CMD_RESTART);
            }
            fail("reboot failed")
        }
        _ => false,
    }
}

/// The payload's settings for the installer, when this initramfs has both.
fn install_conf() -> Option<String> {
    let conf = fs::read_to_string(Path::new("/").join(conf::INSTALL)).ok();
    conf.filter(|_| Path::new(INSTALLER).exists())
}

/// psboot.root=, else the USB drive's root, then the SSD's; the payload's
/// installer settings may name another, or put it there first.
fn find_root(o: &Opts) -> PathBuf {
    let (mut root, mut fallback) = match &o.root {
        Some(r) => (r.clone(), None),
        None => (format!("LABEL={USB_ROOT}"), Some(format!("LABEL={M2_ROOT}"))),
    };
    let conf = install_conf();
    let mut install = conf.is_some();
    // The SSD shows up at once.
    let wait = o.wait.unwrap_or(if install { 10 } else { 30 });
    if let Some(conf) = &conf {
        let label = conf::get(conf, "label");
        // The payload's reinstall of the USB drive, whatever cmdline.txt boots.
        if conf::get(conf, "target") == Some("usb") {
            (root, fallback) = (format!("LABEL={}", label.unwrap_or(USB_ROOT)), None);
        } else if let Some(l) = label {
            (root, fallback) = (format!("LABEL={l}"), None);
        } else if let Some(f) = fallback.take() {
            root = f;
        }
        if conf::on(conf, "dryrun") {
            if !run_installer(&root) {
                log!("the dry run failed");
            }
            log!("booting on in 5 s");
            sleep(Duration::from_secs(5));
            install = false;
        }
    }
    for i in 0..wait {
        if let Some(dev) = psboot::disk::find(&root) {
            return dev;
        }
        if let Some(f) = fallback.as_ref().filter(|_| i >= 10)
            && let Some(dev) = psboot::disk::find(f)
        {
            log!("no psboot.root= and no {root}; booting {f}");
            return dev;
        }
        sleep(Duration::from_secs(1));
    }
    // The installer, when there is one, puts the root where it was asked to.
    if !install && let Some(dev) = psboot::disk::by_type() {
        log!("no {root}; booting {} by its partition type", dev.display());
        return dev;
    }
    if install {
        log!("root {root} not found after {wait}s; running the installer");
        if !run_installer(&root) {
            fail("the installer failed");
        }
        if let Some(dev) = psboot::disk::find(&root) {
            return dev;
        }
    }
    fail(format!("root {root} not found after {wait}s"))
}

impl Plugin for Ps5 {
    fn name(&self) -> &'static str {
        "ps5"
    }

    /// The installer runs instead; or this initramfs has no drivers for a menu.
    fn no_menu(&self) -> bool {
        install_conf().is_some() || !self.has_modules("menu")
    }

    /// stage1.list for the menu, bt.list for Bluetooth, net.list for the network and Wi-Fi.
    fn has_modules(&self, group: &str) -> bool {
        Path::new(ps5_bootc_common::kmod::DIR).join(list(group)).exists()
    }

    fn load_modules(&self, group: &str) -> Vec<String> {
        if group == "menu" && psboot_core::option("ps5.dump_display").as_deref() == Some("1") {
            match regdump::dump(Path::new(DUMP)) {
                Ok(()) => log!("display registers dumped"),
                Err(e) => log!("dump_display: {e}"),
            }
        }
        if group == "menu" && psboot_core::option("ps5.trace_display").as_deref() == Some("1") {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| regtrace::start().unwrap_or_else(|e| log!("trace_display: {e}")));
        }
        if self.has_modules(group) { ps5_bootc_common::kmod::load(&list(group)) } else { vec![] }
    }

    fn home(&self) -> Option<(PathBuf, PathBuf)> {
        fat::home()
    }

    /// Not the network's, which its plugin finds.
    fn find_root(&self, o: &Opts) -> Option<PathBuf> {
        (o.root.as_deref() != Some("net")).then(|| find_root(o))
    }

    /// ps5boot-entries.txt on the FAT for the payload, and the FAT for /boot/efi (prepare may name the ESP instead).
    fn arguments(&self, roots: &[Root]) -> Vec<String> {
        let efi = self.efi.get_or_init(|| fat::write_entries(roots).map(|s| format!("ps5boot.efi={s}")));
        efi.iter().cloned().collect()
    }

    /// What the loader put into the initramfs, kept in the deployment's /var (ostree's, or composefs'
    /// state/os/default/var):
    /// Linux cannot read /data. A Pro's GPU firmware goes on to amdgpu too.
    /// psboot.ps5.keep_display=<n>, from psboot's command line or else the entry's (ps5-bootc's kargs
    /// have =1): amdgpu leaves the picture on for the next kernel, and puts it in the screen_info that
    /// kexec_file_load passes on.
    fn prepare(&self, b: &mut Boot) {
        fat::esp_for(b);
        let p = "/sys/module/amdgpu/parameters/keep_display";
        let entry = || cmdline::get(&b.options.join(" "), "psboot.ps5.keep_display").map(str::to_string);
        if let Some(n) = psboot_core::option("ps5.keep_display").or_else(entry)
            && let Err(e) = fs::write(p, &n)
        {
            log!("keep_display={n}: {p}: {e}");
        }
        let var = firmware::var(&b.options);
        let var = var.as_deref();
        if psboot_core::option("ps5.trace_display").as_deref() == Some("1") {
            match regtrace::stop(Path::new(TRACE)) {
                Ok(()) => firmware::keep(
                    var,
                    "amdgpu's registers",
                    Path::new(TRACE),
                    "lib/ps5-bootc/amdgpu-psboot.txt",
                    0o644,
                ),
                Err(e) => log!("trace_display: {e}"),
            }
        }
        if psboot_core::option("ps5.trace_modes").as_deref() == Some("1") {
            let mut notes = vec![format!("/var: {}", var.map_or("not found".into(), |v| v.display().to_string()))];
            let keep = |tmp: &Path, name: &str| {
                let to = format!("lib/ps5-bootc/amdgpu-{name}.txt");
                firmware::keep(var, &format!("the {name} trace"), tmp, &to, 0o644);
            };
            if let Err(e) = modeset::trace(&mut notes, keep) {
                notes.push(e.to_string());
            }
            // Where it went, or why not; on the FAT with the boot files when there is no /var.
            let text = notes.iter().map(|n| format!("trace_modes: {n}\n")).collect::<String>();
            let tmp = Path::new("/tmp/trace-modes.log");
            if fs::write(tmp, &text).is_ok() && var.is_some() {
                firmware::keep(var, "the trace_modes log", tmp, "lib/ps5-bootc/trace-modes.log", 0o644);
            } else {
                fat::write("trace-modes.log", &text);
            }
        }
        if Path::new(DUMP).exists() {
            firmware::keep(var, "the display registers", Path::new(DUMP), "lib/ps5-bootc/display-psboot.txt", 0o644);
        }
        if Path::new(BT_SYNC).exists() {
            firmware::keep(var, "the Bluetooth pairings", Path::new(BT_SYNC), "lib/ps5-bootc/ps5-bt-sync.json", 0o600);
            let _ = fs::remove_file(BT_SYNC);
        }
        let handed = Path::new(CONNECTION);
        if handed.exists() && var.is_some_and(|v| !firmware::same(handed, &v.join(KEPT_CONNECTION))) {
            firmware::keep(var, "the PS5 OS's pairings and Wi-Fi networks", handed, KEPT_CONNECTION, 0o600);
        }
        if let Some(i) = firmware::viola(var, &b.initrd) {
            b.initrd = i;
        }
        firmware::keep_wifi(var);
    }

    fn items(&self, place: Place) -> Vec<ui::Item> {
        if place != Place::Power {
            return vec![];
        }
        let title = "Restart into the PS5 OS";
        vec![ui::Item { title: title.into(), look: ui::Look::system("restart", title, 0x6b7280), ..Default::default() }]
    }

    /// A firmware reboot: the PS5 OS starts.
    fn picked(&self, _place: Place, _n: usize) -> Picked {
        log!("rebooting into the PS5 OS");
        psboot::stop();
        unsafe {
            libc::sync();
            libc::reboot(libc::LINUX_REBOOT_CMD_RESTART);
        }
        fail("reboot failed")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pad() {
        assert!(psboot::ui::pad::add(super::PAD));
    }
}
