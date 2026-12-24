#!/bin/bash
# Usage: kernel/build.sh <out>
# psboot's PS5 kernel: the PS5 kernel source (kernel/source.sh) with kernel/psboot.config, compiled in
# ps5-linux-image's kernel-builder (with the onboard Wi-Fi's moal). <out>/lib/modules/<kver>/: vmlinuz, config,
# modules; <out>/lib/modprobe.d. KERNEL_CONFIG=kernel/os.config: the platform kernel, an OS's (README). A config's
# line `# KCFLAGS=<flags>` is the compiler's too.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="$(mkdir -p "$1" && cd "$1" && pwd)"
W="$(mkdir -p "${KERNEL_WORK:-$HERE/../work/kernel}" && cd "${KERNEL_WORK:-$HERE/../work/kernel}" && pwd)"

PODMAN="${PODMAN:-podman}"

CONFIG="$(realpath "${KERNEL_CONFIG:-$HERE/psboot.config}")"

"$HERE/source.sh" "$W"
read -r PATCHES_TAG _ < "$HERE/ps5-linux-patches.rev"
(cd "$W/linux" && scripts/kconfig/merge_config.sh -m .config "$CONFIG")

echo "=== compile ==="
# ps5-linux-image's Dockerfile takes debian:trixie by tag, and Debian's packages as they are that day.
"$PODMAN" build -q -t localhost/ps5-kernel-builder \
    -f "$W/ps5-linux-image/docker/kernel-builder/Dockerfile" "$W/ps5-linux-image"
mkdir -p "$W/out" "$W/ccache"
"$PODMAN" run --rm -e KCFLAGS="$(sed -n 's/^# KCFLAGS=//p' "$CONFIG")" -v "$W/linux:/src" -v "$W/out:/out" -v "$W/ccache:/ccache" -v "$W/patches:/ps5-linux-patches" \
    localhost/ps5-kernel-builder
S="$W/out/staging"
# olddefconfig drops options whose dependencies are missing.
missing="$(grep '^CONFIG_.*=' "$CONFIG" | grep -vxFf "$S/.config" || true)"
[ -z "$missing" ] || { echo "dropped by olddefconfig:" >&2; echo "$missing" >&2; exit 1; }

KVER="$(ls "$S/lib/modules")"
rm -rf "$OUT/lib/modules"
mkdir -p "$OUT/lib"
cp -a "$S/lib/modules" "$OUT/lib/"
cp "$S/boot/bzImage" "$OUT/lib/modules/$KVER/vmlinuz"
cp "$S/.config" "$OUT/lib/modules/$KVER/config"
echo "${PATCHES_REF:-$PATCHES_TAG}" > "$OUT/lib/modules/$KVER/patches-ref"
# moal's options, which stage-1 takes from beside the modules.
rm -rf "$OUT/lib/modprobe.d"
[ ! -d "$S/etc/modprobe.d" ] || cp -a "$S/etc/modprobe.d" "$OUT/lib/"
ls -l "$OUT/lib/modules/$KVER/vmlinuz"
