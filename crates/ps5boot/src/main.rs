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
mod reboot;

const INSTALLER: &str = "/usr/bin/ps5-bootc-install";
const BT_SYNC: &str = "/ps5-bt-sync.json";
const PREFIX: &str = "ps5boot";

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
    if std::env::args().nth(1).as_deref() == Some("load") {
        return reboot::load().unwrap_or_else(|e| fail(format!("{e}; the reboot will not use kexec")));
    }
    // The power icon is the PS5's own.
    let mut plugins: Vec<&'static dyn Plugin> = vec![&PS5];
    plugins.extend(psboot::builtin().into_iter().filter(|p| p.name() != "power"));
    psboot::run("ps5-bootc", plugins)
}

fn list(group: &str) -> String {
    format!("{}.list", if group == "menu" { "stage1" } else { group })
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

    /// stage1.list for the menu, bt.list for Bluetooth; none for the network.
    fn has_modules(&self, group: &str) -> bool {
        Path::new(ps5_bootc_common::kmod::DIR).join(list(group)).exists()
    }

    fn load_modules(&self, group: &str) -> Vec<String> {
        if self.has_modules(group) { ps5_bootc_common::kmod::load(&list(group)) } else { vec![] }
    }

    fn home(&self) -> Option<(PathBuf, PathBuf)> {
        fat::home()
    }

    /// Not the network's, which its plugin finds.
    fn find_root(&self, o: &Opts) -> Option<PathBuf> {
        (o.root.as_deref() != Some("net")).then(|| find_root(o))
    }

    /// ps5boot-entries.txt on the FAT for the payload, and the FAT for /boot/efi.
    fn arguments(&self, roots: &[Root]) -> Vec<String> {
        let efi = self.efi.get_or_init(|| fat::write_entries(roots).map(|s| format!("ps5boot.efi={s}")));
        efi.iter().cloned().collect()
    }

    /// What the loader put into the initramfs, kept in the deployment's /var:
    /// Linux cannot read /data. A Pro's GPU firmware goes on to amdgpu too.
    fn prepare(&self, b: &mut Boot) {
        let var = b
            .options
            .iter()
            .find_map(|a| a.strip_prefix("ostree=/ostree/boot."))
            .and_then(|r| r.split('/').nth(1))
            .map(|s| Path::new(psboot::MNT).join("ostree/deploy").join(s).join("var"))
            .filter(|v| v.is_dir());
        let var = var.as_deref();
        if Path::new(BT_SYNC).exists() {
            firmware::keep(var, "the Bluetooth pairings", Path::new(BT_SYNC), "lib/ps5-bootc/ps5-bt-sync.json", 0o600);
            let _ = fs::remove_file(BT_SYNC);
        }
        if let Some(i) = firmware::viola(var, &b.initrd) {
            b.initrd = i;
        }
        firmware::keep_wifi(var);
    }

    /// After amdgpu ran here, the next kernel's console gets no picture; after a
    /// stage-1 without it (as on reboots), it does. So through the deployment's.
    /// psboot.hop=0 goes straight to the entry, to see why that has no picture.
    fn boot(&self, b: &Boot) {
        let stage1 = psboot::bls::deployment(&b.options).join("usr/lib/ps5-boot/stage1.img");
        let hop = psboot_core::option("hop").as_deref() != Some("0");
        if !hop || !Path::new("/sys/module/amdgpu").exists() || !stage1.is_file() {
            return;
        }
        let skip = ["psboot.root=", "psboot.entry=", "psboot.menu="];
        let mut args: Vec<String> = psboot::cmdline()
            .split_whitespace()
            .filter(|a| !skip.iter().any(|p| a.starts_with(p)))
            .map(String::from)
            .collect();
        // That stage-1 may be from before psboot.<key>: both spellings.
        for (k, v) in [(cmdline::ROOT, &b.spec), ("psboot.entry", &b.id)] {
            args.extend([cmdline::old(k, v), format!("{k}={v}")]);
        }
        if !args.iter().any(|a| a.starts_with("ps5boot.efi=")) {
            args.extend(self.efi.get().cloned().flatten());
        }
        log!("booting {} through its stage-1", b.title);
        let err = psboot::kexec::exec(&b.kernel, &stage1, &args.join(" "), &psboot::stop).unwrap_err();
        log!("kexec into {} failed: {err}", stage1.display());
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
