#!/bin/bash
# Usage: stage1/build.sh <out.img> [<installer.img> <modules dir>|none]
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PODMAN="${PODMAN:-podman}"
abs() { mkdir -p "$(dirname "$1")" && echo "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"; }
OUT="$(abs "$1")"
ROOT="$(dirname "$HERE")"
args=(-v "$ROOT:/src:ro" -v "$(dirname "$OUT"):/out")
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

# psboot's uefi addon from the psboot that Cargo.lock pins: U-Boot behind a
# bzImage header (its PS5 build) and the script that saves the EFI variables.
# UBOOT_SHIM=<file> takes a shim already built.
SHIM="$(mktemp -d)"
trap 'rm -rf "$SHIM"' EXIT
read -r url rev < <(sed -n 's/^source = "git+\(https:[^#]*\/psboot\)#\([0-9a-f]*\)"$/\1 \2/p' "$ROOT/Cargo.lock" | head -1)
git init -q "$SHIM/p" && git -C "$SHIM/p" fetch -q --depth 1 "$url" "$rev" && git -C "$SHIM/p" checkout -q FETCH_HEAD
cp "$SHIM/p/crates/psboot-build/src/efivars.sh" "$SHIM/efivars"
if [ -n "${UBOOT_SHIM:-}" ]; then
    cp "$UBOOT_SHIM" "$SHIM/uboot-shim"
else
    "$PODMAN" run --rm --platform linux/amd64 -v "$SHIM:/out" -e DEBIAN_FRONTEND=noninteractive docker.io/library/ubuntu:26.04 sh -c '
        apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates curl git gcc libc6-dev make \
            bison flex bc libssl-dev libgnutls28-dev uuid-dev python3 >/dev/null &&
        curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --target x86_64-unknown-none &&
        . "$HOME/.cargo/env" &&
        PS5=1 sh /out/p/uefi/build.sh /out/uboot-shim'
fi
args+=(-v "$SHIM:/shim:ro")

"$PODMAN" run --rm --platform linux/amd64 "${args[@]}" \
    docker.io/library/alpine:3.24 \
    sh /src/stage1/mkinitramfs.sh "${cmd[@]}"
