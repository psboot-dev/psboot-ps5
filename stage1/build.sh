#!/bin/bash
# Usage: stage1/build.sh <out.img> [<extra.img>] [<modules dir>|none]
# Beside <out.img>: ps5boot, uboot-shim and psboot-stub.efi. <extra.img>: stage-1 with more in it, from
# EXTEND=<dir>, which $EXTEND/$EXTEND_SH (extend.sh) adds: sourced in mkinitramfs.sh, its helpers at hand,
# <dir> at /ext. EXTEND_ENV names variables it gets.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PODMAN="${PODMAN:-podman}"
abs() { mkdir -p "$(dirname "$1")" && echo "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"; }
OUT="$(abs "$1")"
ROOT="$(dirname "$HERE")"
args=(-v "$ROOT:/src:ro" -v "$(dirname "$OUT"):/out")
cmd=("/out/$(basename "$OUT")")
if [ $# -ge 3 ]; then
    EXTRA="$(abs "$2")"
    shift
    [ "$(dirname "$EXTRA")" = "$(dirname "$OUT")" ] || { echo "both images go into one directory" >&2; exit 1; }
    [ -n "${EXTEND:-}" ] || { echo "<extra.img> needs EXTEND=<dir>" >&2; exit 1; }
    args+=(-v "$(cd "$EXTEND" && pwd):/ext:ro" -e "EXTEND_SH=${EXTEND_SH:-extend.sh}")
    for v in ${EXTEND_ENV:-}; do [ -z "${!v:-}" ] || args+=(-e "$v=${!v}"); done
    cmd+=("/out/$(basename "$EXTRA")")
else
    cmd+=("")
fi
if [ "${2:-none}" = none ]; then
    cmd+=(none)
else
    mods="$(cd "$2" && pwd)"
    args+=(-v "$mods:/kmod/lib/modules/$(basename "$mods"):ro")
    [ -d "$mods/../../modprobe.d" ] &&
        args+=(-v "$(cd "$mods/../../modprobe.d" && pwd):/kmod/modprobe.d:ro")
    cmd+=(/kmod)
fi

# From the psboot that Cargo.lock pins: psboot-build, which packs stage-1, U-Boot
# behind a bzImage header (with shim/, the PS5's part), and psboot-stub, from which the UKI U-Boot
# starts is made.
# UBOOT_SHIM=<file> and PSBOOT_STUB=<file> take ones already built. STAGE1_CACHE=<dir> keeps
# them (by psboot rev and shim/) and cargo's downloads and builds between runs.
SHIM="$(mktemp -d)"
trap 'rm -rf "$SHIM"' EXIT
read -r url rev < <(sed -n 's/^source = "git+\(https:[^#]*\/psboot\)#\([0-9a-f]*\)"$/\1 \2/p' "$ROOT/Cargo.lock" | head -1)
grep -q "psboot#$rev\"" "$ROOT/shim/Cargo.lock" || { echo "shim/Cargo.lock is not at psboot $rev" >&2; exit 1; }
git init -q "$SHIM/p" && git -C "$SHIM/p" fetch -q --depth 1 "$url" "$rev" && git -C "$SHIM/p" checkout -q FETCH_HEAD
C="${STAGE1_CACHE:-}"
if [ -n "$C" ]; then
    # shellcheck disable=SC2046 # one path per word
    shim="$C/shim-$rev-$(cat $(find "$ROOT/shim" -name target -prune -o -type f -print | sort) | sha256sum | cut -c1-12)"
    stub="$C/stub-$rev"
    mkdir -p "$C/cargo"
    [ -e "$shim/uboot-shim" ] && : "${UBOOT_SHIM:=$shim/uboot-shim}"
    [ -e "$stub/psboot-stub.efi" ] && : "${PSBOOT_STUB:=$stub/psboot-stub.efi}"
    args+=(-v "$C/cargo:/cache" -e CARGO_HOME=/cache/home -e CARGO_TARGET_DIR=/cache/target)
fi
[ -z "${UBOOT_SHIM:-}" ] || cp "$UBOOT_SHIM" "$SHIM/uboot-shim"
[ -z "${PSBOOT_STUB:-}" ] || cp "$PSBOOT_STUB" "$SHIM/psboot-stub.efi"
if [ ! -e "$SHIM/uboot-shim" ] || [ ! -e "$SHIM/psboot-stub.efi" ]; then
    # Bumped by hand: Rust, and rustup-init with the sha256 next to it in
    # static.rust-lang.org/rustup/archive/<version>/x86_64-unknown-linux-gnu/.
    rust=(-e RUST=1.100.1 -e RUSTUP=1.29.3
        -e RUSTUP_SHA256=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55)
    "$PODMAN" run --rm --platform linux/amd64 -v "$SHIM:/out" -v "$ROOT/shim:/shim:ro" "${rust[@]}" \
        -e DEBIAN_FRONTEND=noninteractive docker.io/library/ubuntu:26.04 sh -c '
        apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates curl git gcc libc6-dev make \
            bison flex bc libssl-dev libgnutls28-dev uuid-dev python3 >/dev/null &&
        curl -sSfo /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/$RUSTUP/x86_64-unknown-linux-gnu/rustup-init" &&
        echo "$RUSTUP_SHA256  /tmp/rustup-init" | sha256sum -c && chmod +x /tmp/rustup-init &&
        /tmp/rustup-init -y -q --profile minimal --default-toolchain "$RUST" --target x86_64-unknown-none,x86_64-unknown-uefi &&
        . "$HOME/.cargo/env" &&
        { [ -e /out/uboot-shim ] || SHIM=/shim sh /out/p/uefi/build.sh /out/uboot-shim; } &&
        { [ -e /out/psboot-stub.efi ] || { cargo build -q --release --locked --manifest-path /out/p/stub/Cargo.toml \
            --target x86_64-unknown-uefi --target-dir /tmp/stub && cp /tmp/stub/x86_64-unknown-uefi/release/psboot-stub.efi /out/; }; }'
    if [ -n "$C" ]; then
        rm -rf "$C"/shim-* "$C"/stub-*
        mkdir -p "$shim" "$stub"
        cp "$SHIM/uboot-shim" "$shim/"
        cp "$SHIM/psboot-stub.efi" "$stub/"
    fi
fi
args+=(-v "$SHIM:/shim:ro")
# Which stage-1 this is, for ps5boot: one started from /data boots a newer one on the M.2 SSD's ESP.
# nightly.<commit's UTC time>-g<commit>: a shallow checkout has no commit count.
if build="$(TZ=UTC git -C "$ROOT" log -1 --date=format-local:%Y%m%d%H%M%S --format=nightly.%cd-g%h 2>/dev/null)"; then
    git -C "$ROOT" diff --quiet HEAD -- 2>/dev/null || build="$build-dirty"
    args+=(-e "PS5BOOT_BUILD=$build")
fi

"$PODMAN" run --rm --platform linux/amd64 "${args[@]}" \
    docker.io/library/alpine:3.25 \
    sh /src/stage1/mkinitramfs.sh "${cmd[@]}"
# Beside stage-1: U-Boot for the loader, and the stub for a UKI of the kernel and stage-1, which
# U-Boot starts, so the OS gets UEFI.
install -m 0644 "$SHIM/uboot-shim" "$SHIM/psboot-stub.efi" "$(dirname "$OUT")/"
