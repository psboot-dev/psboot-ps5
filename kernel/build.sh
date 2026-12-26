#!/bin/bash
# Usage: kernel/build.sh <out>
# psboot's PS5 kernel: the PS5 kernel source (kernel/source.sh) with kernel/psboot.config, compiled in
# ps5-linux-image's kernel-builder (with the onboard Wi-Fi's moal). <out>/lib/modules/<kver>/: vmlinuz, config,
# modules; <out>/lib/modprobe.d. KERNEL_CONFIG=kernel/os.config: the platform kernel, an OS's (README); with OGC=1 too, on
# Bazzite's kernel (kernel/ogc). A config's line `# KCFLAGS=<flags>` is the compiler's too.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
OUT="$(mkdir -p "$1" && cd "$1" && pwd)"
W="$(mkdir -p "${KERNEL_WORK:-$HERE/../work/kernel}" && cd "${KERNEL_WORK:-$HERE/../work/kernel}" && pwd)"

PODMAN="${PODMAN:-podman}"

CONFIG="$(realpath "${KERNEL_CONFIG:-$HERE/psboot.config}")"

"$HERE/source.sh" "$W"
"$HERE/mwifiex.sh" "$W"
read -r PATCHES_TAG _ < "$HERE/ps5-linux-patches.rev"
if [ -n "${OGC:-}" ]; then
    "$HERE/ogc/merge.sh" "$W/linux"
    read -r OGC_TAG _ < "$HERE/ogc/ogc.rev"
    # OGC has an option in place of the flag.
    { grep -v "^# KCFLAGS=" "$CONFIG"; cat "$HERE/ogc/ogc.config"; } > "$W/ogc.config"
    # 7.3.9-ogc1.ps5
    echo "CONFIG_LOCALVERSION=\"-${OGC_TAG##*-}.ps5\"" >> "$W/ogc.config"
    CONFIG="$W/ogc.config"
fi
(cd "$W/linux" && scripts/kconfig/merge_config.sh -m .config "$CONFIG")

echo "=== compile ==="
# ps5-linux-image's Dockerfile takes debian:trixie by tag, and Debian's packages as they are that day.
"$PODMAN" build -q -t localhost/ps5-kernel-builder \
    -f "$W/ps5-linux-image/docker/kernel-builder/Dockerfile" "$W/ps5-linux-image"
mkdir -p "$W/out" "$W/ccache"
# It clones the Wi-Fi's two repositories, NXP's from a URL of its own: no network, so mwifiex.sh's commits or none.
"$PODMAN" run --rm --network none -e KCFLAGS="$(sed -n 's/^# KCFLAGS=//p' "$CONFIG")" -v "$W/linux:/src" -v "$W/out:/out" -v "$W/ccache:/ccache" -v "$W/patches:/ps5-linux-patches" \
    -v "$W/nxp-mwifiex:/nxp-mwifiex:ro" -v "$W/ps5-linux-mwifiex:/ps5-linux-mwifiex:ro" \
    -e MWIFIEX_REPO=file:///ps5-linux-mwifiex -e MWIFIEX_REF="$(cat "$HERE/ps5-linux-mwifiex.rev")" \
    -e GIT_CONFIG_COUNT=1 -e GIT_CONFIG_KEY_0=url.file:///nxp-mwifiex.insteadOf \
    -e GIT_CONFIG_VALUE_0=https://github.com/nxp-imx/mwifiex.git \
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
