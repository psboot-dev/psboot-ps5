# psboot payload

Installs Linux on a USB drive or on the PS5's M.2 SSD, and starts it with psboot.

- Run it from ps5-payload-manager (`https://ps5.psboot.dev/payloads.json` as a custom repository). Its page opens in
  the PS5 browser. On a phone or PC it is at `http://<PS5>:8085/`, with the code the PS5's page shows in its address
  and as a QR code; Advanced → Phones and PCs on the PS5 turns the code off.
- Install Linux: one of the images psboot names, or any bootc image by its reference, on a USB drive or on the M.2 SSD.
  A USB drive without Linux is erased whole, and Linux starts at once to install on it. On a USB drive with Linux, or on
  the M.2 SSD, the next start of Linux installs; an M.2 SSD without Linux is ERASED, games too, after a countdown. To
  divide the SSD yourself: "Keep the Linux on the M.2 SSD", then Start Linux with the boot menu on the TV, and "Install
  from bootc" there.
- Start Linux: from the boot files on a USB drive, else from those in `/data/ps5-linux/`, which go on in the psboot on
  the M.2 SSD. When that one does not come up: Boot, "The boot menu of the psboot in /data/ps5-linux/"
  (`psboot.ps5.chained=1`).
- Offline installs: "Download to the USB drive for an offline install" stores an image on another USB drive, which
  the installer takes instead of the network
  ([Offline installs](https://github.com/psboot-dev/psboot-ps5#offline-installs)).
- Settings are in `/data/psboot.conf`. A Wi-Fi password typed on the page stays in memory only.

## For developers

The page and its API are on port 8085 on every address; from another address they need the code
(`Authorization: Bearer`), unless `lan_token=0` in `/data/psboot.conf`.

Settings: `image=`, `boot=`, `dryrun=1`, `wifi_ssid=` (the passphrase stays in memory), `filesystem=`, `backend=`,
`label=`, `data_dir=` (under `/data/`), `usb_data_gib=` (a data partition, exFAT, at the end of a USB drive the
installer erases whole; none by default), `boot_follow=1` or `0`, `lan_token=0`.

Starting Linux: the payload finds the boot files (`psboot/uboot-shim` and `EFI/BOOT/BOOTX64.EFI`, else `bzImage` with
`initrd.img`; on a USB drive, else in `data_dir`, or as the page's From picks), reads them with `cmdline.txt` and
`vram.txt` (both optional; VRAM in hex, a multiple of 16 MiB up to 8 GiB) and sends them after the built-in
ps5-linux-loader on the ELF loader's connection, the loader's stdin (`loader/handoff.patch`). The job lasts until the
loader ends that connection. The installer for a USB drive without Linux goes the same way, from memory. The Wi-Fi
networks reach Linux only in memory, as `/psboot/connection.json`, with the Bluetooth pairings.

The page names psboot's own list of images (`crates/lib/psboot-images/src/known` there). A name alone (`bazzite`,
`bluefin:lts`) is one of those; anything else is a reference, on ghcr.io unless it names a registry.

The boot files are those `boot=` names (a tag of `ghcr.io/<owner>/psboot-ps5`, or a reference); with none, those the
payload was built with (`PSBOOT_BOOT_FILES`, by their digest: `loader.yml` names what `latest` is at that time), checked
against that digest as they download. Those in `data_dir` stay: they only start the psboot on the M.2 SSD, which its
Linux updates. With `boot_follow=1` the payload replaces them as it starts when they are not those any more (only
without a USB drive with boot files), and the log and the page say from what to what. Files that can be too old to start
that psboot (`psboot-ps5.txt` beside them has no line `hands over`) are replaced so once, unless `boot_follow=0`.

A request to the page has at most 64 KiB of body and ten seconds to come in.

An image store on a USB drive is `psboot/images/` (the repository's README, Offline installs, also for the other ways to
fill one): the image, the installer runtime psboot pins and the platform kernel's bundle. PS5 OS does not say whether
the drive is FAT or exFAT, so a file over 4 GiB is refused before anything is downloaded.

Build (Rust nightly, [ps5-rust](https://github.com/neokuze/ps5-rust) pinned by `deps.sh`, ps5-payload-sdk):
`PSBOOT_BOOT_FILES=… ./build.sh` (or `PSBOOT_BOOT_TAG=<tag>`) builds ps5-linux-loader at `loader/upstream`'s commit with
`loader/*.patch`, and the payload with it built in. A payload built without `PSBOOT_LOADER` downloads the loader from
Pages and runs it only if its sha256 is `PSBOOT_LOADER_SHA256` at build time.

Test on a Linux host: `./deps.sh && cargo test --features test-hooks` (needs `cpio`, `zstd`, `mke2fs`, `sfdisk`).
