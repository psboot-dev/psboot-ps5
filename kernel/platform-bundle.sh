#!/bin/bash
# The platform kernel's bundle, which psboot boots for an image without a PS5 kernel (README): <out>/vmlinuz,
# <out>/cmdline (platform/cmdline) and <out>/platform.img, an archive the kernel unpacks after the image's
# initramfs: the kernel's modules, the PS5's amdgpu firmware uncompressed (Cyan Skillfish, from <firmware>, a
# linux-firmware tree), platform/initrd's unit and platform/run, with ps5-modprobe.conf as run/modprobe.d/ps5.conf
# and the modprobe.d beside <modules> (kernel/build.sh's, moal's options) in run/modprobe.d.
# PS5_INSTALL=<ps5-install>: in run/psboot-ps5, for platform/run's timer, which keeps the bundle current.
# Usage: kernel/platform-bundle.sh <modules, with <version>/vmlinuz> <out> [<firmware>]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MODULES="$(realpath "$1")"
OUT="$(mkdir -p "$2" && realpath "$2")"
FW="${3:-}"

mapfile -t kernels < <(find "$MODULES" -mindepth 2 -maxdepth 2 -name vmlinuz -printf '%h\n')
[ "${#kernels[@]}" -eq 1 ] || { echo "expected one kernel in $MODULES" >&2; exit 1; }
KDIR="${kernels[0]}"
KVER="$(basename "$KDIR")"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
A="$W/archive"

mkdir -p "$A/usr/lib/modules" "$A/usr/lib/psboot-ps5/firmware" "$A/etc/systemd/system/sysinit.target.wants"
# The modules only: the kernel is the bundle's vmlinuz, and the tree's initramfs is not this one.
cp -a "$KDIR" "$A/usr/lib/modules/"
rm -rf "$A/usr/lib/modules/$KVER"/{vmlinuz,initramfs.img,System.map,build,source}
if [ ! -s "$A/usr/lib/modules/$KVER/modules.dep" ]; then
    # depmod -b reads <base>/lib/modules.
    mkdir -p "$W/depmod/lib"
    ln -s "$A/usr/lib/modules" "$W/depmod/lib/modules"
    depmod -b "$W/depmod" "$KVER"
fi
[ -s "$A/usr/lib/modules/$KVER/modules.dep" ] || { echo "no modules.dep for $KVER" >&2; exit 1; }

if [ -n "$FW" ]; then
    to="$A/usr/lib/psboot-ps5/firmware/amdgpu"
    mkdir -p "$to"
    for f in "$FW"/amdgpu/cyan_skillfish*; do
        [ -e "$f" ] || continue
        n="$(basename "$f")"
        case "$n" in
            *.xz) xz -dc "$(readlink -f "$f")" > "$to/${n%.xz}" ;;
            *.zst) zstd -q -dc "$(readlink -f "$f")" > "$to/${n%.zst}" ;;
            *) install -m 0644 "$(readlink -f "$f")" "$to/$n" ;;
        esac
    done
    compgen -G "$to/cyan_skillfish*" >/dev/null || { echo "no Cyan Skillfish firmware in $FW/amdgpu" >&2; exit 1; }
fi

cp -a "$ROOT/platform/run" "$A/usr/lib/psboot-ps5/run"
install -D -m 0644 "$ROOT/stage1/ps5-modprobe.conf" "$A/usr/lib/psboot-ps5/run/modprobe.d/ps5.conf"
for f in "$(dirname "$MODULES")"/modprobe.d/*; do
    [ ! -f "$f" ] || install -m 0644 "$f" "$A/usr/lib/psboot-ps5/run/modprobe.d/$(basename "$f" .conf).conf"
done
[ -z "${PS5_INSTALL:-}" ] || install -m 0755 "$PS5_INSTALL" "$A/usr/lib/psboot-ps5/run/psboot-ps5/ps5-install"
install -m 0755 "$ROOT/platform/initrd/initrd.sh" "$A/usr/lib/psboot-ps5/initrd.sh"
install -m 0644 "$ROOT/platform/initrd/psboot-ps5-platform.service" "$A/etc/systemd/system/"
ln -s ../psboot-ps5-platform.service "$A/etc/systemd/system/sysinit.target.wants/psboot-ps5-platform.service"

# Every file root's, as a package's are.
(cd "$A" && find . -mindepth 1 | LC_ALL=C sort | cpio -o -H newc -R 0:0 --quiet) | zstd -q -12 -T0 > "$W/platform.img"
install -m 0644 "$KDIR/vmlinuz" "$OUT/vmlinuz"
install -m 0644 "$ROOT/platform/cmdline" "$OUT/cmdline"
install -m 0644 "$W/platform.img" "$OUT/platform.img"
echo "$KVER" > "$OUT/release"
echo "platform kernel $KVER: $(du -h "$OUT/platform.img" | cut -f1) archive in $OUT"
