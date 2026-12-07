# psboot-ps5

[psboot](https://github.com/psboot-dev/psboot) on the PlayStation 5: its plugins for the PS5, the shim that
lights the TV before U-Boot, and stage-1, the initramfs the PS5 loader starts with the PS5 kernel.
[ps5-bootc](https://github.com/eseiker/ps5-bootc) builds its boot files from here; its README has how a PS5
boots.

| Path | |
|---|---|
| `crates/ps5boot` | psboot with the PS5's plugins (`/bin/psboot` in stage-1), and `ps5boot load`, `bless`, `health` in the OS |
| `crates/ps5-platform` | what stage-1, an installer and a payload agree on: the M.2 SSD's GPT, roots, `cmdline.txt`, kernel modules |
| `shim/` | the PS5's part of psboot's uboot-shim: display, EDID and modes, the boot logo |
| `stage1/` | stage-1: `build.sh`, and the kernel modules it loads (`modules`, `modules.bt`, `modules.net`) |

## Build

```sh
sudo stage1/build.sh out/initrd.img <kernel>/lib/modules/<version>   # or none
```

Beside `initrd.img`: `ps5boot`, `uboot-shim` and `psboot-stub.efi`. A second image with more in it:
`stage1/build.sh out/initrd.img out/extra.img <modules>` with `EXTEND=<dir>`, whose `extend.sh` (or
`EXTEND_SH`) `stage1/mkinitramfs.sh` sources after stage-1 is packed; ps5-bootc adds its installer this way.

## psboot's version

`Cargo.lock` and `shim/Cargo.lock` pin one psboot commit, and `stage1/build.sh` refuses two:

```sh
cargo update -p psboot && cargo update --manifest-path shim/Cargo.toml -p uboot-shim
```

## Credits

The penguin in the boot logo (`shim/logo.svg`) is [ps5-linux](https://github.com/ps5-linux)'s, in bootc's
container from [containers/common](https://github.com/containers/common/tree/main/logos).

## License

Apache-2.0.
