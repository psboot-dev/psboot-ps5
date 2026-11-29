#!/bin/bash
# Builds the stage-1 initramfs with an x86_64 Alpine container.
# Usage: stage1/build.sh <out.img>
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PODMAN="${PODMAN:-podman}"
OUT_DIR="$(mkdir -p "$(dirname "$1")" && cd "$(dirname "$1")" && pwd)"

"$PODMAN" run --rm --platform linux/amd64 \
    -v "$HERE:/src:ro" -v "$OUT_DIR:/out" \
    docker.io/library/alpine:3.22 \
    sh /src/mkinitramfs.sh "/out/$(basename "$1")"
