#!/bin/bash
# The platform kernel's bundle (README), made by psboot's build/kernel-bundle.sh at the revision Cargo.lock pins
# (PSBOOT_SRC=<dir>: a psboot checkout): the PS5's kernel arguments (platform/cmdline), its Cyan Skillfish firmware
# uncompressed (amdgpu writes into it) from <firmware>, a linux-firmware tree, platform/run with ps5-modprobe.conf and
# the modprobe.d beside <modules> (kernel/build.sh's, moal's options), and PS5_INSTALL=<ps5-install> as the updater.
# Usage: kernel/bundle.sh <modules, with <version>/vmlinuz> <out> <firmware>
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MODULES="$(realpath "$1")"
OUT="$2"
FW="$3"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT

src="${PSBOOT_SRC:-}"
if [ -z "$src" ]; then
    read -r url rev < <(sed -n 's/^source = "git+\(https:[^#]*\/psboot\)#\([0-9a-f]*\)"$/\1 \2/p' "$ROOT/Cargo.lock" | head -1)
    src="$W/psboot"
    git init -q "$src" && git -C "$src" fetch -q --depth 1 "$url" "$rev" && git -C "$src" checkout -q FETCH_HEAD
fi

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
install -D -m 0644 "$ROOT/stage1/ps5-modprobe.conf" "$W/run/modprobe.d/ps5.conf"
for f in "$(dirname "$MODULES")"/modprobe.d/*; do
    [ ! -f "$f" ] || install -m 0644 "$f" "$W/run/modprobe.d/$(basename "$f" .conf).conf"
done

NATIVE=CONFIG_X86_PS5 CMDLINE="$ROOT/platform/cmdline" FIRMWARE="$W/firmware" RUN="$W/run" UPDATER="${PS5_INSTALL:-}" \
    bash "$src/build/kernel-bundle.sh" "$MODULES" "$OUT"
