#!/bin/bash
# The platform kernel's bundle (README), made by `psboot-build bundle` (PSBOOT_BUILD=<file>: psboot-build-x86_64 of
# ghcr.io/psboot-dev/psboot at the revision Cargo.lock pins, which stage1/build.sh pulls): the PS5's kernel arguments
# (platform/cmdline), its Cyan Skillfish firmware uncompressed (amdgpu writes into it) from <firmware>, a
# linux-firmware tree, platform/run with ps5-modprobe.conf and the modprobe.d beside <modules> (kernel/build.sh's,
# moal's options), and PS5_INSTALL=<ps5-install> as the updater.
# Usage: kernel/bundle.sh <modules, with <version>/vmlinuz> <out> <firmware>
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MODULES="$(realpath "$1")"
OUT="$2"
FW="$3"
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
install -D -m 0644 "$ROOT/stage1/ps5-modprobe.conf" "$W/run/modprobe.d/ps5.conf"
for f in "$(dirname "$MODULES")"/modprobe.d/*; do
    [ ! -f "$f" ] || install -m 0644 "$f" "$W/run/modprobe.d/$(basename "$f" .conf).conf"
done

NATIVE=CONFIG_X86_PS5 CMDLINE="$ROOT/platform/cmdline" FIRMWARE="$W/firmware" RUN="$W/run" UPDATER="${PS5_INSTALL:-}" \
    "${PSBOOT_BUILD:?psboot-build-x86_64 of the pinned psboot artifact}" bundle "$MODULES" "$OUT"
