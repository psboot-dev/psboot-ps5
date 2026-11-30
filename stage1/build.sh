#!/bin/bash
# Builds the stage-1 initramfs with an x86_64 Alpine container, and with
# a second path the installer initramfs too: stage-1 plus the installer
# layer (stage1/installer), with the modules it needs from <modules dir>
# (/usr/lib/modules/<kver> of the kernel it runs on; "none" for none).
# Usage: stage1/build.sh <out.img> [<installer.img> <modules dir>]
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PODMAN="${PODMAN:-podman}"
abs() { mkdir -p "$(dirname "$1")" && echo "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"; }
OUT="$(abs "$1")"
args=(-v "$HERE:/src:ro" -v "$(dirname "$OUT"):/out")
cmd=("/out/$(basename "$OUT")")
if [ -n "${2:-}" ]; then
    INST="$(abs "$2")"
    [ "$(dirname "$INST")" = "$(dirname "$OUT")" ] || { echo "both images go into one directory" >&2; exit 1; }
    args+=(-v "$(dirname "$HERE")/build/m2:/m2:ro")
    if [ "$3" = none ]; then
        cmd+=("/out/$(basename "$INST")" none)
    else
        mods="$(cd "$3" && pwd)"
        args+=(-v "$mods:/kmod/lib/modules/$(basename "$mods"):ro")
        # The module options of the kernel package (moal's), next to it.
        [ -d "$mods/../../modprobe.d" ] &&
            args+=(-v "$(cd "$mods/../../modprobe.d" && pwd):/kmod/modprobe.d:ro")
        cmd+=("/out/$(basename "$INST")" /kmod)
    fi
fi

"$PODMAN" run --rm --platform linux/amd64 "${args[@]}" \
    docker.io/library/alpine:3.24 \
    sh /src/mkinitramfs.sh "${cmd[@]}"
