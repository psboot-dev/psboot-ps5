#!/bin/bash
# Usage: stage1/build.sh <out.img> [<installer.img> <modules dir>|none]
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PODMAN="${PODMAN:-podman}"
abs() { mkdir -p "$(dirname "$1")" && echo "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"; }
OUT="$(abs "$1")"
# ps5boot uses install's root module, from ../../install.
args=(-v "$HERE:/src:ro" -v "$(dirname "$HERE")/install:/install:ro" -v "$(dirname "$OUT"):/out")
# owner/name: the installer looks for its runtime under this owner (Cargo.toml's otherwise).
[ -n "${PS5_BOOTC_REPO:-}" ] && args+=(-e "PS5_BOOTC_REPO=$PS5_BOOTC_REPO")
cmd=("/out/$(basename "$OUT")")
if [ -n "${2:-}" ]; then
    INST="$(abs "$2")"
    [ "$(dirname "$INST")" = "$(dirname "$OUT")" ] || { echo "both images go into one directory" >&2; exit 1; }
    if [ "$3" = none ]; then
        cmd+=("/out/$(basename "$INST")" none)
    else
        mods="$(cd "$3" && pwd)"
        args+=(-v "$mods:/kmod/lib/modules/$(basename "$mods"):ro")
        [ -d "$mods/../../modprobe.d" ] &&
            args+=(-v "$(cd "$mods/../../modprobe.d" && pwd):/kmod/modprobe.d:ro")
        cmd+=("/out/$(basename "$INST")" /kmod)
    fi
fi

"$PODMAN" run --rm --platform linux/amd64 "${args[@]}" \
    docker.io/library/alpine:3.24 \
    sh /src/mkinitramfs.sh "${cmd[@]}"
