#!/bin/bash
# Usage: kernel/build.sh <out>
# psboot's PS5 kernel: ps5-linux-patches' kernel with kernel/patches and kernel/psboot.config, compiled in
# ps5-linux-image's kernel-builder (with the onboard Wi-Fi's moal). <out>/lib/modules/<kver>/: vmlinuz, config,
# modules; <out>/lib/modprobe.d. The OS's kernel is the image list's own.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="$(mkdir -p "$1" && cd "$1" && pwd)"
W="$(mkdir -p "${KERNEL_WORK:-$HERE/../work/kernel}" && cd "${KERNEL_WORK:-$HERE/../work/kernel}" && pwd)"

UPSTREAM_REPO="${UPSTREAM_REPO:-https://github.com/ps5-linux/ps5-linux-image.git}"
# A commit, bumped by hand: the kernel-builder and, from its build_image.sh, PATCHES_REF.
UPSTREAM_REF="${UPSTREAM_REF:-b2c8533273b28a340125376575710fbd3a95e120}"
PATCHES_REPO="${PATCHES_REPO:-https://github.com/ps5-linux/ps5-linux-patches.git}"
LINUX_REPO="${LINUX_REPO:-https://github.com/gregkh/linux.git}"
PODMAN="${PODMAN:-podman}"

fetch() { # <url> <ref> <dir>
    rm -rf "$3"
    git init -q "$3"
    git -C "$3" fetch -q --depth 1 "$1" "$2"
    git -C "$3" -c advice.detachedHead=false checkout -q FETCH_HEAD
}

fetch "$UPSTREAM_REPO" "$UPSTREAM_REF" "$W/ps5-linux-image"
PATCHES_REF="${PATCHES_REF:-$(sed -nE 's/^PATCHES_REF="([^"]+)".*/\1/p' "$W/ps5-linux-image/build_image.sh")}"
[ -n "$PATCHES_REF" ] || { echo "no PATCHES_REF" >&2; exit 1; }
echo "=== ps5-linux-patches $PATCHES_REF ==="
fetch "$PATCHES_REPO" "$PATCHES_REF" "$W/patches"
LINUX_TAG="v$(sed -nE 's/^# Linux\/[^ ]+ ([0-9]+\.[0-9]+(\.[0-9]+)?) .*/\1/p' "$W/patches/.config" | head -1)"
echo "=== linux $LINUX_TAG ==="
rm -rf "$W/linux"
git clone -q --depth 1 --branch "$LINUX_TAG" "$LINUX_REPO" "$W/linux"
for p in "$W"/patches/*.patch "$HERE"/patches/*.patch; do
    echo "applying $(basename "$p")"
    git -C "$W/linux" apply --exclude=Makefile "$p"
done
cp "$W/patches/.config" "$W/linux/.config"
(cd "$W/linux" && scripts/kconfig/merge_config.sh -m .config "$HERE/psboot.config")

echo "=== compile ==="
"$PODMAN" build -q -t localhost/ps5-kernel-builder \
    -f "$W/ps5-linux-image/docker/kernel-builder/Dockerfile" "$W/ps5-linux-image"
mkdir -p "$W/out" "$W/ccache"
"$PODMAN" run --rm -v "$W/linux:/src" -v "$W/out:/out" -v "$W/ccache:/ccache" -v "$W/patches:/ps5-linux-patches" \
    localhost/ps5-kernel-builder
S="$W/out/staging"
# olddefconfig drops options whose dependencies are missing.
missing="$(grep '^CONFIG_.*=' "$HERE/psboot.config" | grep -vxFf "$S/.config" || true)"
[ -z "$missing" ] || { echo "dropped by olddefconfig:" >&2; echo "$missing" >&2; exit 1; }

KVER="$(ls "$S/lib/modules")"
rm -rf "$OUT/lib/modules"
mkdir -p "$OUT/lib"
cp -a "$S/lib/modules" "$OUT/lib/"
cp "$S/boot/bzImage" "$OUT/lib/modules/$KVER/vmlinuz"
cp "$S/.config" "$OUT/lib/modules/$KVER/config"
echo "$PATCHES_REF" > "$OUT/lib/modules/$KVER/patches-ref"
# moal's options, which stage-1 takes from beside the modules.
rm -rf "$OUT/lib/modprobe.d"
[ ! -d "$S/etc/modprobe.d" ] || cp -a "$S/etc/modprobe.d" "$OUT/lib/"
ls -l "$OUT/lib/modules/$KVER/vmlinuz"
