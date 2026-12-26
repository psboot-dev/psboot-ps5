//! The fixed numbers, addresses and paths the payload works with.
use std::time::Duration;

/// The page and its API, on every address.
pub const PORT: u16 = 8085;
/// What is read of a request, and for how long: its request line with the headers, and its body.
pub const MAX_HEAD: usize = 16 << 10;
pub const MAX_BODY: usize = 64 << 10;
pub const READ_WAIT: Duration = Duration::from_secs(10);
/// What is still taken of a refused request, for its sender to read the answer.
pub const MAX_REFUSED: u64 = 1 << 20;
/// The PS5 browser can leave a response unread for a minute.
pub const WRITE_WAIT: Duration = Duration::from_secs(120);
/// Connections of other devices at a time.
pub const MAX_CONNECTIONS: usize = 32;
/// After a wrong token, how long every request with one from its address is refused: guessing it takes long.
pub const WRONG_TOKEN_WAIT: Duration = Duration::from_secs(1);
/// How long the status keeps what it read of the USB drives; the page asks every 3 s.
pub const DRIVES_KEPT: Duration = Duration::from_secs(10);
/// What the page's log keeps.
pub const LOG_BYTES: usize = 64 << 10;

/// Taking the port over from a running payload, and reaching the ELF loader: tries and the wait between.
pub const TRIES: u32 = 20;
pub const RETRY_WAIT: Duration = Duration::from_millis(250);

/// The ELF loader that runs ps5-linux-loader.
pub const ELF_LOADER: &str = "127.0.0.1:9021";
/// Any address off the LAN: the route to it gives the PS5's own address. Nothing is sent.
pub const ROUTE_PROBE: &str = "1.1.1.1:53";

/// Stack size of a job's thread.
pub const STACK: usize = 8 << 20;

/// The settings, on the PS5's internal storage.
pub const CONF: &str = "/data/psboot.conf";
/// The boot files without a USB drive, unless data_dir= names another folder.
pub const DATA_DIR: &str = "/data/ps5-linux/";
/// Where the boot files are looked for on USB drives, in ps5-linux-loader's order.
pub const USB_DIRS: [&str; 8] = [
    "/mnt/usb0/",
    "/mnt/usb1/",
    "/mnt/usb2/",
    "/mnt/usb3/",
    "/mnt/usb0/PS5/Linux/",
    "/mnt/usb1/PS5/Linux/",
    "/mnt/usb2/PS5/Linux/",
    "/mnt/usb3/PS5/Linux/",
];
/// The tops of the USB drives PS5 OS mounts, where an image store goes.
pub const USB_STORES: [&str; 4] = ["/mnt/usb0", "/mnt/usb1", "/mnt/usb2", "/mnt/usb3"];
/// The files of this repository's psboot-ps5 artifact: U-Boot, the UKI and the installer's initramfs.
pub const ART_SHIM: &str = "uboot-shim";
pub const ART_UKI: &str = "psboot.efi";
pub const ART_INSTALL: &str = "install.img";
/// USB disks as PS5 OS has them, /dev/da0../dev/da15, and the partitions looked at on each.
pub const USB_DISKS: u32 = 16;
pub const USB_PARTITIONS: u32 = 8;
