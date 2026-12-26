#!/bin/bash
# The platform kernel's bundle (README), made by `psboot-build bundle` (PSBOOT_BUILD=<file>: psboot-build-x86_64 of
# ghcr.io/psboot-dev/psboot at the revision Cargo.lock pins, which stage1/build.sh pulls): the PS5's kernel arguments
# (platform/cmdline), its Cyan Skillfish firmware uncompressed (amdgpu writes into it) from <firmware>, a
# linux-firmware tree, platform/run with the modprobe.d beside <modules> (kernel/build.sh's,
# moal's options), and from <boot>, stage1/build.sh's output, psboot.efi with uboot-shim, psbootctl, ps5-install, which
# is the updater, and psboot-ps5 with the units an image takes from rootfs/. PSBOOT_BUNDLE_IMAGE=<reference> and
# PSBOOT_BUNDLE_SIGNER=<workflow> are psboot-build's: what the bundle's list is signed as, and by whom. Its LICENSES:
# this kernel's (kernel/obs.sh's beside <modules>, when it is from there) and the firmware's lines before <boot>'s.
# Usage: kernel/bundle.sh <modules, with <version>/vmlinuz> <out> <firmware> <boot>
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MODULES="$(realpath "$1")"
OUT="$2"
FW="$3"
BOOT="$4"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT

mkdir -p "$W/firmware/amdgpu"
for f in "$FW"/amdgpu/cyan_skillfish*; do
    [ -e "$f" ] || continue
    n="$(basename "$f")"
    case "$n" in
        *.xz) xz -dc "$(readlink -f "$f")" > "$W/firmware/amdgpu/${n%.xz}" ;;
        *.zst) zstd -q -dc "$(readlink -f "$f")" > "$W/firmware/amdgpu/${n%.zst}" ;;
        *) install -m 0644 "$(readlink -f "$f")" "$W/firmware/amdgpu/$n" ;;
    esac
done
compgen -G "$W/firmware/amdgpu/cyan_skillfish*" >/dev/null || { echo "no Cyan Skillfish firmware in $FW/amdgpu" >&2; exit 1; }

cp -a "$ROOT/platform/run" "$W/run"
mkdir -p "$W/run/modprobe.d"
for f in "$(dirname "$MODULES")"/modprobe.d/*; do
    [ ! -f "$f" ] || install -m 0644 "$f" "$W/run/modprobe.d/$(basename "$f" .conf).conf"
done

# An image's units, on the bundle's programs in /run. Not the pairings', which runs the image's ps5-bt-sync
# (platform/run has its own), nor the state's move, which is for installs from before the rename.
bin=/run/psboot-kernel/bin
s=systemd/system
for f in $s/ps5-warm-reboot.service $s/psboot-ps5-blessed.service $s/systemd-reboot.service.d/10-ps5-kexec.conf \
    udev/rules.d/59-ps5-m2-gpt.rules; do
    mkdir -p "$W/run/$(dirname "$f")"
    sed "s,/usr/libexec/ps5/psboot-ps5,$bin/psboot-ps5,; s,/usr/bin/ps5-install,$bin/ps5-install," \
        "$ROOT/rootfs/usr/lib/$f" > "$W/run/$f"
done
mkdir -p "$W/run/$s/multi-user.target.wants"
ln -s ../ps5-warm-reboot.service ../psboot-ps5-blessed.service "$W/run/$s/multi-user.target.wants/"
install -D -m 0755 "$BOOT/psboot-ps5" "$W/run/psboot-kernel/bin/psboot-ps5"
ln -s ../update "$W/run/psboot-kernel/bin/ps5-install"

# As kernel/build.sh names OGC's.
case "$(ls "$MODULES")" in *-ogc*) export OGC=1 ;; esac
{
    echo "The kernel, its modules and its firmware, by psboot-ps5's kernel/bundle.sh:"
    echo
    if [ -f "$(dirname "$MODULES")/LICENSES" ]; then
        cat "$(dirname "$MODULES")/LICENSES"
    else
        "$ROOT/kernel/licenses.sh" kernel/os.config
    fi
    echo "Cyan Skillfish firmware: AMD's (the text amdgpu below); https://gitlab.com/kernel-firmware/linux-firmware, amdgpu/, from Fedora's amd-gpu-firmware"
    echo
    cat "$BOOT/LICENSES"
} > "$W/LICENSES"

PSBOOT_BUNDLE_NATIVE=CONFIG_X86_PS5 PSBOOT_BUNDLE_CMDLINE="$ROOT/platform/cmdline" \
    PSBOOT_BUNDLE_FIRMWARE="$W/firmware" PSBOOT_BUNDLE_RUN="$W/run" PSBOOT_BUNDLE_UPDATER="$BOOT/ps5-install" \
    PSBOOT_BUNDLE_PSBOOTCTL="$BOOT/psbootctl" PSBOOT_BUNDLE_EFI="$BOOT/psboot.efi" \
    PSBOOT_BUNDLE_FILES="$W/LICENSES" \
    "${PSBOOT_BUILD:?psboot-build-x86_64 of the pinned psboot artifact}" bundle "$MODULES" "$OUT"
