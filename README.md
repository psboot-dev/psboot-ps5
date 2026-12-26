# psboot-ps5

[psboot](https://github.com/psboot-dev/psboot) on the PlayStation 5: its plugins for the PS5, the shim that
lights the TV before U-Boot, its kernel, stage-1, the initramfs the PS5 loader starts with that kernel, the
installer and the payload that starts it all. It installs any bootc image; one without a PS5 kernel boots on the
platform kernel below.

| Path | |
|---|---|
| `crates/psboot-ps5` | psboot with the PS5's plugins (`/bin/psboot` in stage-1), and `psboot-ps5 load` and `blessed` in the OS |
| `crates/ps5-platform` | what stage-1, an installer and a payload agree on: the M.2 SSD's GPT, roots, `cmdline.txt` |
| `crates/ps5-install` | the installer: psboot's psboot-install (the runtime that makes every root, stage-1's `auto`, image stores and `store`) with the PS5's targets, the M.2 SSD's partitions and a USB drive's (a blank one's by its size), and its boot files |
| `shim/` | the PS5's part of psboot's uboot-shim: display, EDID and modes; it draws psboot's boot logo and adds uboot-shim's BGRT, the word psboot |
| `kernel/` | the PS5 kernel source (`source.sh`: Linux, ps5-linux-patches and ps5-linux-image at the `*.rev` pins, as the onboard Wi-Fi's driver is, with `kernel/patches` in the order of `patches/series`), which an image's own PS5 kernel can start from too; psboot's kernel is it with `kernel/psboot.config` |
| `payload/` | the psboot payload: a web UI in the PS5 browser that installs and starts Linux with ps5-linux-loader (`loader.yml`: Pages, a ps5-payload-manager repository) |
| `stage1/` | stage-1: `build.sh`, and the kernel modules it loads (`modules`, `modules.bt`, `modules.net`, `modules.partition`, `modules.installer`) |
| `rootfs/` | the units and udev rules an OS image needs for stage-1, `psboot-ps5` and `ps5-install`, in `rootfs.tar` |
| `kernel/packages/` | the platform kernels as packages of Debian, Ubuntu, Arch, Fedora and EL (Packages, below) |
| `platform/` | what the platform kernel's bundle gives an OS: kernel arguments (`cmdline`) and files for `/run` |
| `tests/` | CI's tests of the built images: stage-1 with a stub kexec, what the installer carries, and a stock image on the platform kernel's bundle |

## Build

```sh
sudo kernel/build.sh work/kmod
sudo stage1/build.sh out/initrd.img work/kmod/lib/modules/<version>   # or none
```

CI (`boot.yml`) publishes them as `ghcr.io/<owner>/psboot-ps5` (`latest`, the commit, `pr-<n>` with its head commit;
a pull request writes neither `latest` nor the tag of a commit on `main`, nor the kernel `main` reuses):
`bzImage`, `initrd.img` (psboot's kernel and stage-1, as the upstream PS5 loader starts them), `install.img` (the
installer after stage-1), `uboot-shim`, `psboot.efi` (a UKI of both), `psboot-ps5`, `ps5-install`, `psbootctl`,
`ps5-modprobe.conf` (the module options the PS5 needs, as stage-1 loads them), `rootfs.tar`, `psboot.tar` and
`LICENSES`.
Under `test-<tag>` there: `ps5-install` built with `test-hooks` and `psboot-ps5-tests`, for install tests elsewhere.

An image unpacks `rootfs.tar`, the PS5's, at its `/`: `psboot.efi` and `uboot-shim` in `/usr/lib/psboot/`,
`psboot-ps5` in `/usr/libexec/ps5/`, `ps5-install` in `/usr/bin/` and `rootfs/`. psboot's own part, `psbootctl` and
its units, comes from psboot's package where the image's distribution has one, else from `psboot.tar`: `psbootctl` in
`/usr/bin/` and the units (`psboot-rootfs.tar` of `ghcr.io/<owner>/psboot`), at the psboot commit the lock files pin. The installer writes the boot files from there, and
psboot-update.service, which takes `/usr/lib/psboot/psboot.efi`, puts a newer one on the ESP of the OS's disk (a USB
drive's FAT) at every boot, never an older one, as systemd-boot-update.service does. A warm reboot (`psboot-ps5 load`)
starts the uboot-shim and `psboot.efi` on that FAT with its `cmdline.txt`, as a cold boot does, not the next
deployment's: a new deployment's newer psboot gets onto the FAT at the deployment's first boot and runs from the
warm reboot after it. `ps5-install` leaves a `cmdline.txt` on every FAT it writes the boot files to, with the
default arguments (`console=tty0 idle=halt preempt=full`) when there was none.
When the FAT has no psboot or no `cmdline.txt`, a warm reboot starts the next deployment's psboot (the running one's
when the next ships none) with `psboot.root=` from the kernel's `root=`; `reboot psboot-shim` still takes the FAT's.
A warm reboot names that FAT in `psboot.ps5.started_from=UUID=`.
A new deployment's boots are counted when its image, or its kernel bundle, has psboot-bless.service: `psboot-ps5 load` gives its entry
tries, `psbootctl health` runs `/usr/lib/psboot/health.d` and `/etc/psboot/health.d` before boot-complete.target,
`psbootctl bless good` takes the counter off after it, and `psboot-ps5 blessed` (psboot-ps5-blessed.service) notes the
deployment, which gets no tries again.
The tries are `psboot.ps5.boot_tries=N` (3 without it; 0 turns counting off) from the running OS's own command
line, its entry's arguments, else `/etc/kernel/tries`; `cmdline.txt` does not set them. `psboot.ps5.rollback=1` on
the kernel's command line (the payload's "Its previous deployment") boots the deployment bootc would roll back to,
for that boot only; without one, or when it failed, the menu waits. `psboot.ps5.keep_display=N` (psboot's command
line, else the entry's, 1 without either) is what stage-1's amdgpu gets as `keep_display` before the kexec: 1 leaves
the picture on for the next kernel. amdgpu loads with no menu too, while the root is looked for; not after a warm
reboot, which passes `psboot.ps5.gpu_on=1`. An option written `=1` here is on with `yes`, `true` or `on` as well.

Each disk's ESP has its own OS's psboot. Started from `/data` (`psboot.ps5.started_from=none`, which the payload
passes), psboot hands over before the menu, as soon as the root is found, to the psboot on that root's disk's ESP: its
uboot-shim and psboot with its `cmdline.txt`, and over that the `psboot.*` options this one was started with. The
psboot in `/data` goes on itself where there is none, where that one does not load, and under `psboot.ps5.chained=1`
(in `/data`'s `cmdline.txt`: the way in when the one on the ESP does not come up).

When the entry picked is on a disk whose ESP has psboot's boot files, and that ESP is not the FAT psboot was started
from (the one `psboot.ps5.started_from=` names, a warm reboot's `UUID=`, or `none`; else the first with the boot files
off the M.2 SSD, which the loader never reads), psboot kexecs that ESP's uboot-shim and psboot, with what the loader
handed over in front of its UKI and that ESP's `cmdline.txt`, to boot the same entry directly (`psboot.root=`,
`psboot.entry=`, `psboot.ps5.chained=1`): one more kexec on such a boot, and that psboot counts it. An entry edited in
the menu or given one-shot arguments boots without it, as does any when locked down or under `psboot.ps5.chained=1`.
psboot's directory (`psboot/config`, the boot logs, the remote keys) is the first FAT with the boot files, a USB
drive's before the M.2 SSD's, for both.

Beside `initrd.img`: `psboot-ps5`, `psboot-build`, `psbootctl`, `ps5-modprobe.conf`, `uboot-shim`, `LICENSES` and,
with modules, `psboot.efi`. With the installer too:
`stage1/build.sh out/initrd.img out/install.img <modules>`, and `ps5-install` and, with modules, `rootfs.tar` and `psboot.tar` beside them.
psboot-build, psboot-stub, `psbootctl`, the https plugin's program, the live /init, the files plugin, `LICENSES` and
`psboot-rootfs.tar` come from psboot's CI, `ghcr.io/<owner>/psboot:<commit>` for the commit the lock files pin
(`podman artifact pull`);
`PSBOOT_BUILD=`, `PSBOOT_STUB=`, `PSBOOTCTL=`, `PSBOOT_HTTPS=`, `PSBOOT_LIVE=`, `PSBOOT_FILES_PSB=`,
`PSBOOT_LICENSES=` and `PSBOOT_ROOTFS=<file>` take others, such as a local psboot's. `uboot-shim` is built
from psboot's source at that commit with `shim/`.

The psboot-ps5 command's `display-debug` feature, off by default, adds the display register dump and traces:
`psboot.ps5.dump_display=1`, `psboot.ps5.trace_display=1`, `psboot.ps5.trace_modes=1` and `psboot-ps5 dump-display <file>`.

With `psboot.ps5.boot_logs=1` (the kernel's command line, or `set` in psboot's), stage-1 keeps the shim's log and
psboot's kernel log (its last 256 KiB) at each boot in psboot's directory on the FAT with the boot files,
`psboot/shim.log` and `psboot/dmesg.txt` beside them, each written only when it changed; by default none are kept.
Anyone holding the USB drive can read them, and they name the Wi-Fi networks and Bluetooth pads psboot met, with
their addresses, as the kernel's log does. Without such a FAT (boot files from `/data`) none are kept. In the OS
the ESP of the root's own disk (the USB drive's FAT, the M.2 SSD's ESP) is on `/boot/efi` (`/boot` for composefs),
readable by root, mounted by the entry's own kernel arguments, which the install gives it; psboot mounts nothing
for it: `sudo cat /boot/efi/psboot/dmesg.txt`.

With `psboot.remote=1` (the kernel's command line, `psboot/config`, or `set remote=1` in psboot's), stage-1 runs
Dropbear (Alpine's) on port 22 for the public keys in `psboot/authorized_keys` on that FAT, the USB drive's or the
M.2 SSD's ESP, beside the boot files: `ssh root@<address>` into psboot's shell, no passwords. psboot's Remote shell
icon shows the address and the host key's fingerprint, new at each boot. Off by default; without that FAT there
are no keys and no server.

## Reboots

`psboot-ps5 load`, as the OS shuts down, makes a reboot a kexec into stage-1, so it stays in Linux. What systemd asks
of the next boot reaches psboot as on systemd-boot, in U-Boot's EFI variables that psboot saves at shutdown and
puts back:

```sh
sudo systemctl reboot --boot-loader-entry=ID   # that entry once (or: sudo bootctl set-oneshot ID)
sudo systemctl reboot --boot-loader-menu=30    # the menu, once
sudo systemctl reboot --firmware-setup         # a firmware reboot, back to the PS5 OS
```

The reboot parameter does the same: `sudo systemctl reboot entry=ID` (`menu=N`, `root=SPEC`), and
`sudo systemctl reboot ps5`. Bluetooth goes off before the kexec, as a chip left on may not come up after it.

## The platform kernel

An image without a PS5 kernel (fedora-bootc, Bazzite… as they come) boots on the platform kernel: psboot's kernel
bundle ([Another kernel](https://github.com/psboot-dev/psboot#another-kernel)) in the root's
`/var/lib/psboot/kernel`, for an image whose kernel does not set `CONFIG_X86_PS5`. Nothing is written into the image;
the bundle does not roll back with it, but an update keeps the one that ran before ("Previous kernel" among the
entry's versions in psboot's menu). `psboot.kernel=bundle` boots it for every entry, `entry` never.

A distribution's own installer image boots on it too: psboot's "Boot from file" (in Advanced) starts an ISO file from
any drive, on the bundle in `psboot/kernel/` on the FAT, and so does the system that puts on a USB drive until it has a
bundle in its own `/var`, which it fetches minutes after its first start. Every install puts that one there; an earlier
one gets it by `sudo ps5-install kernel --to /boot/efi/psboot` (`/boot/psboot` on composefs). It takes 45 MB. A FAT
holds no file over 4 GiB: larger images go on exFAT or ext4. An installer finds none of the M.2 SSD's partitions, which
are not where it looks, and would erase it for an empty one: the bundle makes the whole SSD read-only in a live image,
from a file or written to a drive, which it knows by the kernel's arguments: `rd.live.image`, `root=live:`,
`inst.stage2=` (Fedora, EL), `boot=casper`, `iso-scan/filename=`, `---` (Ubuntu), `boot=live`, `findiso=` (Debian),
`archisobasedir=`, `img_loop=` (Arch). **An image with none of them, or started with them edited out, can erase the
SSD**, and so can an installer started from an installed system: run `ps5-install plain` first.

`sudo ps5-install plain` makes the M.2 SSD a disk like any other, for those installers too: from the next start on
the kernel shows it without PS5 OS's areas (`kernel/patches/ps5-m2-plain.patch`), its partition table where every
program looks. Only the numbers in the table change, not what is on the SSD, and `--undo` puts them back. A kernel
without that patch finds no partitions on it then: psboot on every drive that starts the PS5, and each system on the
SSD, has to have it before. It goes by that table: on an SSD wiped later, or given whole to LUKS, LVM or a file system
without a GPT, the next start shows PS5 OS's areas again and finds nothing of what was put there. An installer has to
make a GPT.

The bundle has the rest of what psboot-dev/images' PS5 images have: warm reboots and boot counting (`psboot-ps5`,
`ps5-install` and psbootctl, in `/run/psboot-kernel/bin`, with their units), psboot for the FAT or ESP, the original
PS5's Wi-Fi firmware and the PS5's udev rules and arguments. The PS5 OS's Bluetooth pairings reach it in memory, not in
/var: `psboot-ps5 import-pairings` adds them to BlueZ's before bluetoothd starts, once each time they change, and a warm
reboot hands them to psboot's menu again. Bazzite's hardware setup sees the bundle's arguments, so it adds none of its
own that break the DualSense. An image without a setup of its own (Bazzite, fedora-bootc) asks for its first
user on the console, which takes a USB keyboard.

`sudo ps5-install switch` moves an installed ps5-* system onto the image it is made from, by that image's label
`dev.psboot.images.base` (`switch IMAGE`: onto that one): it asks, fetches the bundle, and has `bootc switch` prepare
it for the next start. /etc, /var and the users stay, and the system from before is the rollback. An image with OGC's
kernel (by its label `ostree.linux`; an install goes by the kernel's configuration) gets the bundle on OGC's;
`PSBOOT_KERNEL_BUNDLE=REF` names another. Only `latest` and `latest-ogc` have their signature checked: one you name
yourself, such as `pr-N`, is taken as it is.

CI compiles the platform kernel (the PS5 kernel source with `kernel/os.config`) as `psboot-ps5-os-kernel`, with
Fedora's Cyan Skillfish firmware, and pushes its bundle (`kernel/bundle.sh`: `platform/cmdline`, the firmware
uncompressed, `platform/run`, moal's options and `rootfs/`'s units, and `ps5-install` as the updater) beside
psboot-ps5 as the artifact `ghcr.io/<owner>/psboot-ps5-platform` (`latest` from main, `pr-N`). Main's are signed
(cosign, without a key), and an install or an update takes them only as `boot.yml` on main signed them. `ps5-install
kernel [ROOT]` puts it in the /var of ROOT (a root, mounted) or of the running system; the installer does that for an image
without a PS5 kernel. Its security module is SELinux: an image made for AppArmor (Debian, Ubuntu, openSUSE) runs
without either unless its kernel arguments have `lsm=landlock,yama,integrity,apparmor`.

The tags with `-ogc` (`latest-ogc`, `pr-N-ogc`) are the same bundle on the kernel of the
[Open Gaming Collective](https://github.com/OpenGamingCollective/linux), Bazzite's: `kernel/ogc/merge.sh` merges the
PS5 patches into the release `kernel/ogc/ogc.rev` names, which a daily run moves to the one Bazzite's image has. It has
what Bazzite's kernel adds, such as the HDMI VRR changes; both have the AMD color properties Bazzite's Game Mode does
HDR with. A bundle is updated from the reference it came from, so a system stays on the kernel it chose.

## Packages

`kernel/packages/source.sh <out>` (`OGC=1` for Bazzite's kernel) makes source packages of the platform kernel for
Debian 13, Ubuntu 26.04, Arch, Fedora and EL 10: the kernel, and headers to build modules with, by DKMS
too. Each distribution compiles its own, and the kernel is named as that distribution's are, such as
`7.3.3+deb13+9-ps5` or `7.3.3-9.ps5.fc45.x86_64`. Debian's and Ubuntu's have AppArmor on, the
others SELinux. The sources are kernel.org's tarball and one patch, and the build needs no network. CI
(`packages.yml`) pushes them to the branch `obs`, from which `home:psboot:ps5` on the Open Build
Service, made by `kernel/packages/obs/setup.sh`, builds them; with the secret `OBS_TOKEN` (`osc token --create
--operation runservice`) CI tells it of new ones. `boot.yml` makes
a bundle of each distribution's (`kernel/obs.sh`): `latest-debian-13`, `latest-ubuntu-26.04`,
`latest-arch`, `latest-fedora-45` and `latest-fedora-45-ogc` have the kernel that the headers package in that
distribution's repository is for. No system gets one by itself yet: `sudo PSBOOT_KERNEL_BUNDLE=<reference>
/run/psboot-kernel/update kernel` takes it, and its updates after that, whose signature is checked.

## The installer

Every root (ext4, btrfs or xfs, on bootc's ostree or composefs backend) comes from psboot's installer runtime, an OCI
artifact that `ps5-install` unpacks into RAM and chroots into to run its method. psboot pins it by its digest
(`crates/lib/psboot-images/src/pins`), so a psboot bump brings a new one; `runtime=` in the settings names another.

On a USB drive the root is the partition named `ps5root`, the FAT the one named `ps5boot`. With `usb_size=BYTES` in
its settings, which the payload writes for a drive without Linux, `ps5-install` takes the one USB drive of exactly
that size (none or several: it refuses, and it never takes the M.2 SSD) and, unless it has both partitions already,
erases it: `ps5boot` (FAT32) from 1 MiB to 500 MiB, `ps5root` after it to the end of the drive. With
`usb_data_gib=N` too (the payload's Advanced, empty by default) a third partition of N GiB goes at the end, exFAT,
named `psbootdata` (Microsoft basic data), for an image store or files; a drive that has `ps5boot` and `ps5root`
already is not partitioned again and gets none. A blank drive that holds an image store is not erased.

Stage-1 has `ps5-install` too: psboot's "Install from bootc" (in Advanced) chooses the image (one from an image store on
a drive, one of the images psboot names, or any reference typed), the M.2 SSD or a USB drive, the file system and the
backend, and runs `ps5-install auto` with those settings on psboot's own network. It names the drive by Linux's name and
size (`drive=sda` and `drive_size=BYTES`, refused when they do not name one disk): a USB drive named so is erased, all
of it, and gets the layout above; the M.2 SSD is installed to as with `target=m2`. psboot's "Try without installing"
boots an image stored with its live files (`store --live`) from the USB drive, in memory, by the live /init stage-1 has.

The method contract, version 4, is stated in psboot's
[`docs/contracts.md`](https://github.com/psboot-dev/psboot/blob/main/docs/contracts.md), which is the reference. With
`ps5-install` the method may rely on this:

- The method is `/usr/libexec/psboot-install/method`. `method contract`, run with `METHOD_CONTRACT=4`, prints the
  version that the method then runs by; `ps5-install` takes 4, and 3 from 0.1's runtimes, and refuses a runtime
  whose method prints another version, or fails.
- It runs chrooted into the runtime, as root, with `/dev` (the host's), `/dev/shm`, `/proc`, `/sys`,
  `/sys/fs/cgroup` (cgroup2) and `/tmp` mounted, the host's `/etc/resolv.conf`, and `PATH=/usr/sbin:/usr/bin`,
  `HOME=/root`, `TERM`, `LANG=C.UTF-8`, `METHOD_CONTRACT` and `METHOD_PLATFORM` in its environment. The host
  has `/var/lib/containers`, `/var/tmp` and `/run/udev`. Its mounts go when it is done.
- `method backends` prints the backends that the method installs on and the files an image must have for each. `ps5-install`
  refuses an image that lacks one: from an image store before it writes to the drive, else once it is installed.
- `install --image IMAGE [--source oci:DIR] --part PART [--esp ESP] [--home HOME] --filesystem ext4|btrfs|xfs --backend
  ostree|composefs --label LABEL [-- ARGS]` makes the file systems (FAT on ESP), installs IMAGE with ARGS, leaves
  the root mounted on `/target`, writable, and writes the installed tree's path to `/run/psboot-install/tree`. Its
  output is logged; `ps5-install` labels the root last and writes the boot files.
- `--source oci:DIR` (install, and `convert` through `ps5-install method`): IMAGE's OCI image layout
  is at DIR, `/run/psboot-install/source`, which `ps5-install` bind-mounts read-only from an
  image store. The method installs from it and fetches nothing for the image; the installed root follows IMAGE on
  its registry all the same. For any command, IMAGE is its `--image` when no word is `--source`; `ps5-install` knows
  nothing else of its options. `convert`'s last word, when it reads as an image reference, is taken for one release
  more.
- `ps5-install method ARGS` runs the method with ARGS at the terminal, for its other commands, with
  `METHOD_COMMAND` (`sudo ps5-install method WORD [--target T]`, for its hints). `--target m2|usb` in ARGS
  becomes the drive's devices: `--root DEV --esp DEV --label LABEL` (the label when the root has none), on the
  M.2 SSD with `--format-esp` (the ESP holds nothing to keep) and, without an ESP yet, `--shrink-for-esp
  SECTORS`: the method shrinks the root's file system to that, then runs `$METHOD_PLATFORM esp`, which makes the
  ESP after it. A method that leaves `/run/psboot-install/tree` tells `ps5-install` to put the image's psboot from
  that tree on the drive's FAT or ESP: back on the USB drive's FAT, which bootctl wrote, or on the M.2 SSD's ESP,
  with the root's label in its `cmdline.txt`.
- `$METHOD_PLATFORM env` prints the environment that the method sets for its tools: `SYSTEMD_RELAX_ESP_CHECKS=1`, as
  bootctl's check of the ESP's partition type cannot read the M.2 SSD's partition table.
- `$METHOD_PLATFORM devices DEV` writes udev's database for DEV's disk, which udev cannot read on the M.2 SSD:
  the method runs it before anything reads the database (`bootc install`, lsblk).
- Exit status 0 is done, 64 a usage error, anything else failed, with the reason in the output.

## Offline installs

An image store is `psboot/images/` at the top of a FAT, exFAT or ext4 file system, with an OCI image layout
(`oci-layout`, `index.json`, `blobs/sha256/`) for each image, runtime and kernel bundle, in directories as psboot's
[`docs/contracts.md`](https://github.com/psboot-dev/psboot/blob/main/docs/contracts.md) has them; an image's
`index.json` names it by its reference. With the image, its runtime and, for an image without a PS5 kernel, the platform
kernel's bundle in a store, `ps5-install` (stage-1's `auto`, `install`, and `method convert`) installs without the
network:

- It looks at every partition, and every whole disk without any, of the drives attached, but the M.2 SSD and what
  the install is about to write (a USB drive's `ps5root` and `ps5boot`, all of a drive it erases); a data partition
  that stays is looked at. Each FAT, exFAT or ext4 file system is mounted read-only, in the order of their names
  (`sda1`, `sda2`, `sdb1`).
- The image comes from the first layout, stores in that order and a store's layouts by name, that was stored by its
  reference or holds the digest the image names itself (`…@sha256:…`). The runtime is the one `ps5-install` pins, from
  the first layout in any store that holds it for the PS5 (amd64), else one stored with the image. Stores filled by
  0.1's payload or `ps5-install`, which name their images in a `catalog.json`, are read too.
- Every blob taken is read and checked against its digest and size before the root is written; a bad copy
  stops the install with the blob's name. The image's layout is bind-mounted read-only into the runtime for the method
  (`--source`), and the runtime is unpacked from its own layout.
- What no store has comes from its registry, which takes the network. Without one and with something missing,
  `auto` stops and says how to store it. `auto` writes nothing (a blank USB drive is not partitioned, the M.2 SSD not
  erased) before the image and the runtime are found. The log and the progress page say where the image comes from:
  from the image store on `/dev/sdb1`, or from `ghcr.io`.

A store is trusted as much as the drive it is on: the digests are checked, there are no signatures to check.

Four ways to fill one, each storing the image as its tag is then, with the runtime:

- The payload's page: under Install Linux, pick the image, then a FAT or exFAT USB drive other than the one with Linux,
  and press "Download to the USB drive for an offline install". The platform kernel's bundle goes with it. PS5 OS does
  not say whether a drive is FAT or exFAT, so the page keeps to FAT's 4 GiB a file.
- psboot's menu in stage-1: "Install from bootc", then "Download to a USB drive"; or "Try without installing", which
  downloads the image with its live files and boots it (or makes them for one stored without them). It runs
  `ps5-install store --to <partition> [--live] -- IMAGE` on the FAT or exFAT partition of a USB drive picked there,
  which writes nothing on it but under `psboot/images/`; Cancel stops it before it reads on.
- In Linux, with the network: `sudo ps5-install store IMAGE --to /dev/sdb1` (a partition, or the directory one is
  mounted on), IMAGE a reference. It checks that every file fits the file system and that there is room for what it
  downloads, before it downloads; a layout that holds the image as the registry has it is left as it is, and so is the
  stored image when the registry does not answer. Storing an image again after it changed downloads only the layers that
  changed: the rest move over from the earlier copy, which is then removed, and so is a `runtime-…` layout nothing in
  the store needs; directories of other names stay. The platform kernel's bundle goes with an image that has no PS5
  kernel. It refuses the M.2 SSD and the drive the running system is on.
- On a PC with skopeo, the drive mounted on `/mnt/usb`, into a directory NAME of the image's own:

  ```sh
  skopeo copy --override-os linux --override-arch amd64 docker://IMAGE oci:/mnt/usb/psboot/images/NAME:IMAGE
  ```

  That is the image alone: `ps5-install store` adds the runtime and the bundle, and finds the image there already.

## psboot's version

`Cargo.lock`, `shim/Cargo.lock` and `payload/Cargo.lock` pin one psboot commit, and the tests refuse two. The `bump`
workflow moves all three to psboot's `main` in a `psboot-bump` pull request, daily and when started by hand, once
psboot's CI has published that commit's `ghcr.io/<owner>/psboot`, which stage-1's build takes, and with them the image
the installer's test looks up (`tests/image`). It writes the digest that artifact's manifest has into `psboot.digest`
(`<url> <commit>`, then `sha256:<hex>`), and stage-1's build takes no other.

`psboot.efi`'s version, by which `psbootctl update` takes only a newer one, is that psboot's with this repository's
commit after it: `<psboot's version>+<time>g<hash>`.

## Credits

The boot logo and the BGRT's word psboot are [psboot](https://github.com/psboot-dev/psboot)'s (`crates/lib/psboot-logo`
there, with their credits: Tux by Larry Ewing and Garrett LeSage, CC0; Terminus Font, SIL OFL 1.1).

## License

Apache-2.0; `payload/` GPL-3.0-or-later (ps5-payload-sdk, ps5-rust and the loader built into it). `LICENSES`, in the
`psboot-ps5` artifact and each kernel bundle, names what their files hold, with its licence and source: the kernel's parts
(`kernel/licenses.sh`), Alpine's packages in stage-1 (`stage1/packages.sh`), the firmware, the crates and psboot's own.
