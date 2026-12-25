#!/bin/bash
# Usage: stage1/build.sh <out.img> [<install.img>] [<modules dir>|none]
# Beside <out.img>: psboot-ps5, psboot-build, psbootctl, ps5-modprobe.conf, uboot-shim, LICENSES (what they hold) and,
# with modules whose vmlinuz is beside them, psboot.efi: a UKI of that kernel and stage-1 on psboot-stub. Stage-1 has the installer (ps5-install) for
# psboot's "Install from bootc"; <install.img>: stage-1 with the installer's modules (ps5-install beside it too), which
# the payload starts; PSBOOT_INSTALL_RUNTIME=<ref> is the runtime it takes when the settings name none.
# With <install.img> and psboot.efi: rootfs.tar and psboot.tar, what an OS image takes from here (stage1/rootfs.sh).
# In test/ beside them: the tests' psboot-ps5 and ps5-install, built with the test-hooks feature.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PODMAN="${PODMAN:-podman}"
# Bumped by hand: the images the builds run in, by digest, and rustup-init, with the sha256 next to it in
# static.rust-lang.org/rustup/archive/<version>/x86_64-unknown-linux-gnu/. Rust is rust-toolchain.toml's.
ALPINE=docker.io/library/alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e
UBUNTU=docker.io/library/ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
RUSTUP=1.29.3
RUSTUP_SHA256=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
abs() { mkdir -p "$(dirname "$1")" && echo "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"; }
OUT="$(abs "$1")"
ROOT="$(dirname "$HERE")"
args=(-v "$ROOT:/src:ro" -v "$(dirname "$OUT"):/out")
cmd=("/out/$(basename "$OUT")")
if [ $# -ge 3 ]; then
    INSTALL="$(abs "$2")"
    shift
    [ "$(dirname "$INSTALL")" = "$(dirname "$OUT")" ] || { echo "both images go into one directory" >&2; exit 1; }
    args+=(-e "PSBOOT_INSTALL_RUNTIME=${PSBOOT_INSTALL_RUNTIME:-}")
    cmd+=("/out/$(basename "$INSTALL")")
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

# psboot's, for the rev Cargo.lock pins, from ghcr.io/<owner>/psboot:<rev's first 12 digits>, which psboot's CI
# publishes: psboot-build, which packs stage-1 and makes the UKI U-Boot starts, psboot-stub, the UKI's stub,
# psbootctl, the https plugin's program (stage-1 has it, for "Install from bootc"), the live /init (stage-1
# has it, for "Try without installing"), the files plugin, whose program stage-1 has for "Boot from file", LICENSES
# and, for rootfs.tar, psboot-rootfs.tar with psboot's units.
# PSBOOT_BUILD=<file>, PSBOOT_STUB=<file>, PSBOOTCTL=<file>, PSBOOT_HTTPS=<file>, PSBOOT_LIVE=<file>,
# PSBOOT_FILES_PSB=<file>, PSBOOT_LICENSES=<file> and PSBOOT_ROOTFS=<file> take others
# (a local psboot's).
# psboot.digest, "<url> <rev>" then "sha256:<hex>", holds the digest $PSBOOT's manifest had when bump.yml pinned rev:
# the tag can be pushed again, and a $PSBOOT with another digest is not used.
# U-Boot behind a bzImage header, with shim/ (the PS5's part), is built by psboot's uefi/build.sh at that rev;
# UBOOT_SHIM=<file> takes one already built. STAGE1_CACHE=<dir> keeps it (by psboot rev, shim/ and what compiles it)
# and cargo's downloads and builds between runs.
SHIM="$(mktemp -d)"
trap 'rm -rf "$SHIM"' EXIT
pin="$("$HERE/psboot-rev.sh" "$ROOT/Cargo.lock" "$ROOT/shim/Cargo.lock")"
read -r url rev <<<"$pin"
owner="${url#https://github.com/}"
PSBOOT="ghcr.io/${owner%%/*}/psboot:${rev::12}"
PSBOOT="${PSBOOT,,}"
drev="" digest=""
[ ! -f "$ROOT/psboot.digest" ] || { read -r _ drev && read -r digest; } < "$ROOT/psboot.digest" || true
# Its manifest's digest as podman has it; empty without it.
stored() {
    "$PODMAN" artifact inspect "$PSBOOT" 2>/dev/null | grep -o '"Digest": *"sha256:[0-9a-f]*"' | grep -o 'sha256:.*[0-9a-f]' || true
}
pulled=""
take() { # <name in $SHIM> <file, or empty> <title in $PSBOOT>
    if [ -n "$2" ]; then
        cp "$2" "$SHIM/$1"
        return
    fi
    if [ -z "$pulled" ]; then
        if [ "$drev" != "$rev" ] || ! [[ $digest =~ ^sha256:[0-9a-f]{64}$ ]]; then
            echo "psboot.digest is not for psboot $rev: bump.yml writes it with the lock files; by hand: \"$url $rev\", then sha256:<the sha256 of skopeo inspect --raw docker://$PSBOOT>" >&2
            exit 1
        fi
        if [ "$(stored)" != "$digest" ] && ! "$PODMAN" artifact pull "$PSBOOT"; then
            echo "cannot pull $PSBOOT: psboot's CI publishes its main's commits and its pull requests' heads; PSBOOT_BUILD=, PSBOOT_STUB=, PSBOOTCTL=, PSBOOT_HTTPS=, PSBOOT_LIVE=, PSBOOT_FILES_PSB=, PSBOOT_LICENSES= and PSBOOT_ROOTFS=<file> take others" >&2
            exit 1
        fi
        if [ "$(stored)" != "$digest" ]; then
            echo "$PSBOOT is $(stored), not $digest as psboot.digest pins: the tag was pushed again since" >&2
            exit 1
        fi
    fi
    pulled=1
    "$PODMAN" artifact extract --title "$3" "$PSBOOT" "$SHIM/$1"
}
take psboot-build "${PSBOOT_BUILD:-}" psboot-build-x86_64
take psboot-stub.efi "${PSBOOT_STUB:-}" psboot-stub-x86_64.efi
take psbootctl "${PSBOOTCTL:-}" psbootctl-x86_64
take psboot-https.so "${PSBOOT_HTTPS:-}" psboot-https-x86_64.so
take psboot-live "${PSBOOT_LIVE:-}" psboot-live-x86_64
take psboot-files.psb "${PSBOOT_FILES_PSB:-}" psboot-x86_64-files.psb
take LICENSES "${PSBOOT_LICENSES:-}" LICENSES
rootfs=""
if [ -n "${INSTALL:-}" ] && [ -n "${mods:-}" ] && [ -e "$mods/vmlinuz" ]; then
    rootfs=1
    take psboot-rootfs.tar "${PSBOOT_ROOTFS:-}" psboot-rootfs.tar
fi
# An artifact's files keep no mode.
chmod 0755 "$SHIM/psboot-build" "$SHIM/psbootctl" "$SHIM/psboot-live"
C="${STAGE1_CACHE:-}"
if [ -n "$C" ]; then
    # shellcheck disable=SC2046 # one path per word
    shim="$C/shim-$rev-$({ echo "$UBUNTU $RUSTUP"; cat "$ROOT/rust-toolchain.toml" $(find "$ROOT/shim" -name target -prune -o -type f -print | sort); } | sha256sum | cut -c1-12)"
    mkdir -p "$C/cargo"
    [ -e "$shim/uboot-shim" ] && : "${UBOOT_SHIM:=$shim/uboot-shim}"
    args+=(-v "$C/cargo:/cache" -e CARGO_HOME=/cache/home -e CARGO_TARGET_DIR=/cache/target)
fi
if [ -n "${UBOOT_SHIM:-}" ]; then
    cp "$UBOOT_SHIM" "$SHIM/uboot-shim"
else
    git init -q "$SHIM/p" && git -C "$SHIM/p" fetch -q --depth 1 "$url" "$rev" && git -C "$SHIM/p" checkout -q FETCH_HEAD
    rustv="$(sed -n 's/^channel = "\(.*\)"$/\1/p' "$ROOT/rust-toolchain.toml")"
    [ -n "$rustv" ] || { echo "no channel in $ROOT/rust-toolchain.toml" >&2; exit 1; }
    rust=(-e "RUST=$rustv" -e "RUSTUP=$RUSTUP" -e "RUSTUP_SHA256=$RUSTUP_SHA256")
    "$PODMAN" run --rm --platform linux/amd64 -v "$SHIM:/out" -v "$ROOT/shim:/shim:ro" "${rust[@]}" \
        -e DEBIAN_FRONTEND=noninteractive "$UBUNTU" sh -c '
        apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates curl git gcc libc6-dev make \
            bison flex bc libssl-dev libgnutls28-dev uuid-dev python3 >/dev/null &&
        curl -sSfo /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/$RUSTUP/x86_64-unknown-linux-gnu/rustup-init" &&
        echo "$RUSTUP_SHA256  /tmp/rustup-init" | sha256sum -c && chmod +x /tmp/rustup-init &&
        /tmp/rustup-init -y -q --profile minimal --default-toolchain "$RUST" --target x86_64-unknown-none &&
        . "$HOME/.cargo/env" && SHIM=/shim sh /out/p/uefi/build.sh /out/uboot-shim'
    if [ -n "$C" ]; then
        rm -rf "$C"/shim-*
        mkdir -p "$shim"
        cp "$SHIM/uboot-shim" "$shim/"
    fi
fi
args+=(-v "$SHIM:/shim:ro")
# Which stage-1 this is, for psboot-ps5: one started from /data boots a newer one on the M.2 SSD's ESP.
# The id is <commit's UTC time, YYYYMMDDhhmm>g<commit>, as psboot's BUILD is. A shallow checkout has no commit count.
if build="$(TZ=UTC git -C "$ROOT" log -1 --date=format-local:%Y%m%d%H%M --abbrev=7 --format=%cdg%h 2>/dev/null)"; then
    git -C "$ROOT" diff --quiet HEAD -- 2>/dev/null || build="$build-dirty"
    args+=(-e "PSBOOT_PS5_BUILD=$build" -e "COMMIT=$(git -C "$ROOT" rev-parse HEAD)")
fi

"$PODMAN" run --rm --platform linux/amd64 "${args[@]}" \
    "$ALPINE" \
    sh /src/stage1/mkinitramfs.sh "${cmd[@]}"
# Beside stage-1: U-Boot for the loader, which starts psboot.efi, and psboot-build, for kernel/bundle.sh.
install -m 0644 "$SHIM/uboot-shim" "$(dirname "$OUT")/"
install -m 0755 "$SHIM/psboot-build" "$(dirname "$OUT")/"
[ -z "$rootfs" ] || sh "$HERE/rootfs.sh" "$(dirname "$OUT")" "$SHIM/psboot-rootfs.tar"
