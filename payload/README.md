# psboot payload

A PS5 payload that installs Linux from an image list and starts it with psboot. Run it from ps5-payload-manager
(`https://ps5.psboot.dev/payloads.json` as a custom repository): it opens its page in
the PS5 browser, also at `http://<PS5>:8085/` on the LAN, where it needs the code in the address the page in
the PS5 browser shows (`?token=`, also as a QR code; Advanced → Phones and PCs on the PS5 turns it off,
`lan_token=0` in `/data/psboot.conf`). It installs the image list's images on a USB drive by the installer in
Linux (a drive without Linux erased whole, with Linux started at once from `data_dir`'s `usb-install/`), puts
the boot files (this repository's `ghcr.io/<owner>/psboot-ps5`) for the M.2 SSD into `/data/ps5-linux/`, edits
`cmdline.txt`,
and starts Linux with the built-in ps5-linux-loader. The payload finds the boot files (`psboot/uboot-shim` and
`EFI/BOOT/BOOTX64.EFI`, else `bzImage` with `initrd.img`; on a USB drive, else in `data_dir`, or as
the page's From picks), reads them with `cmdline.txt` and `vram.txt` (both optional; VRAM in hex, a multiple of 16 MiB up to 8 GiB) and sends them after
the loader on the ELF loader's connection, the loader's stdin (`loader/handoff.patch`). The Wi-Fi networks reach Linux only
in memory, as `/psboot/connection.json`, with the Bluetooth pairings.

The image list is the `ps5` list of a catalog, version 3, at the `CATALOG` repository variable's URL
(`PSBOOT_CATALOG` at build time or when it runs; https only), such as images' `catalog.json`: `method` (`bootc`, the only
one the payload installs), `runtime` (where `ps5-install` runs the method that makes every root), and `images` (each
with its `name`, `base`, `image` and `tag`) and `per_release` (each with its `name`, `base`, `image` and, when the
registry has any of its tags, `releases`, each with its `tag` and `image`, latest first, then the newest). The payload
offers the images as the list names them; a catalog of another version gets one line saying so. Other platforms'
lists sit beside it.

Settings live in `/data/psboot.conf`: `image=`, `boot=`, `dryrun=1`, `wifi_ssid=` (the passphrase stays in memory),
`filesystem=`, `backend=`, `label=`, `data_dir=` (under `/data/`).

Build (Rust nightly, [ps5-rust](https://github.com/neokuze/ps5-rust) pinned by `deps.sh`, ps5-payload-sdk): `./build.sh`
builds ps5-linux-loader at `loader/upstream`'s commit with `loader/*.patch`, and the payload with it built in. A
payload built without `PSBOOT_LOADER` downloads the loader from Pages and runs it only if its sha256 is
`PSBOOT_LOADER_SHA256` at build time.

Test on a Linux host: `./deps.sh && cargo test --features test-hooks` (needs `cpio`, `zstd`, `mke2fs`, `sfdisk`, `mkfs.vfat`, `mcopy`).
