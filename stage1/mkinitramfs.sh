#!/bin/sh
# Runs inside an x86_64 Alpine container. Writes the stage-1 initramfs.
# Usage: mkinitramfs.sh <out.img>
set -eu

apk add --no-cache busybox-static kexec-tools cpio zstd >/dev/null

R="$(mktemp -d)"
mkdir -p "$R/bin" "$R/lib" "$R/dev" "$R/proc" "$R/sys" "$R/mnt"
cp /bin/busybox.static "$R/bin/busybox"
cp "$(command -v kexec)" "$R/bin/kexec"
# kexec is linked against musl and a few compression libraries.
ldd "$(command -v kexec)" | awk '$2 == "=>" { print $3 } $1 ~ /^\/lib\/ld-musl/ { print $1 }' |
    while read -r lib; do cp -L "$lib" "$R/lib/"; done
install -m 0755 /src/init "$R/init"

(cd "$R" && find . | sort | cpio -o -H newc -R 0:0 --quiet) | zstd -q -19 -o "$1" -f
echo "stage-1: $1 ($(du -h "$1" | cut -f1))"
