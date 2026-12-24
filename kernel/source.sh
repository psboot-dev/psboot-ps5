#!/bin/bash
# Usage: kernel/source.sh <dir>
# The PS5 kernel source, which psboot's kernel (kernel/build.sh) and an image's own PS5 kernel can start from:
# <dir>/linux is Linux at linux.rev with ps5-linux-patches (ps5-linux-patches.rev) and kernel/patches (in the order
# of patches/series) applied, the patches' .config its .config; beside it <dir>/patches and <dir>/ps5-linux-image
# (the kernel-builder, at ps5-linux-image.rev, whose build_image.sh must name the same patches). A tag that no longer
# names the commit beside it fails. PATCHES_REF=<ref>: other patches for the same Linux. UPSTREAM_REF,
# UPSTREAM_REPO, PATCHES_REPO, LINUX_REPO. The kernels are for PS5 media only: ps5-efi-subarch.patch takes any AMD
# CPU of family 17h, model 46h to 48h or 4dh, for a PS5.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
W="$(mkdir -p "$1" && cd "$1" && pwd)"

UPSTREAM_REPO="${UPSTREAM_REPO:-https://github.com/ps5-linux/ps5-linux-image.git}"
[ -n "${UPSTREAM_REF:-}" ] || read -r UPSTREAM_REF < "$HERE/ps5-linux-image.rev"
PATCHES_REPO="${PATCHES_REPO:-https://github.com/ps5-linux/ps5-linux-patches.git}"
LINUX_REPO="${LINUX_REPO:-https://github.com/gregkh/linux.git}"

fetch() { # <url> <ref> <dir>
    rm -rf "$3"
    git init -q "$3"
    git -C "$3" fetch -q --depth 1 "$1" "$2"
    git -C "$3" -c advice.detachedHead=false checkout -q FETCH_HEAD
}
# clone_rev <url> <rev file> <dir>: the file's tag ("<tag> <commit>"), checked against the commit next to it.
# Fetched, not cloned with --branch, which warns that an annotated tag is not a commit. The tag stays: Linux's
# setlocalversion adds a + to the release of a tree that is not at its version's tag.
clone_rev() {
    local tag commit
    read -r tag commit < "$2"
    fetch "$1" "refs/tags/$tag:refs/tags/$tag" "$3"
    [ "$(git -C "$3" rev-parse HEAD)" = "$commit" ] || { echo "$1 $tag is not $commit" >&2; exit 1; }
}

echo "=== ps5-linux-image $UPSTREAM_REF ==="
fetch "$UPSTREAM_REPO" "$UPSTREAM_REF" "$W/ps5-linux-image"
read -r PATCHES_TAG _ < "$HERE/ps5-linux-patches.rev"
echo "=== ps5-linux-patches ${PATCHES_REF:-$PATCHES_TAG} ==="
if [ -n "${PATCHES_REF:-}" ]; then
    fetch "$PATCHES_REPO" "$PATCHES_REF" "$W/patches"
else
    upstream="$(sed -nE 's/^PATCHES_REF="([^"]+)".*/\1/p' "$W/ps5-linux-image/build_image.sh")"
    [ "$upstream" = "$PATCHES_TAG" ] ||
        { echo "ps5-linux-image $UPSTREAM_REF builds $upstream, ps5-linux-patches.rev is $PATCHES_TAG" >&2; exit 1; }
    clone_rev "$PATCHES_REPO" "$HERE/ps5-linux-patches.rev" "$W/patches"
fi
read -r LINUX_TAG _ < "$HERE/linux.rev"
want="v$(sed -nE 's/^# Linux\/[^ ]+ ([0-9]+\.[0-9]+(\.[0-9]+)?) .*/\1/p' "$W/patches/.config" | head -1)"
[ "$want" = "$LINUX_TAG" ] || { echo "the patches are for linux $want, linux.rev is $LINUX_TAG" >&2; exit 1; }

echo "=== linux $LINUX_TAG ==="
clone_rev "$LINUX_REPO" "$HERE/linux.rev" "$W/linux"
for p in "$HERE"/patches/*.patch; do
    grep -qxF "$(basename "$p")" "$HERE/patches/series" || { echo "$p is not in patches/series" >&2; exit 1; }
done
# As build_image.sh: the top Makefile, with Linux's version, stays the tag's.
apply() {
    echo "applying $(basename "$1")"
    git -C "$W/linux" apply --exclude=Makefile "$1"
}
for p in "$W"/patches/*.patch; do
    apply "$p"
done
while read -r p; do
    case $p in '' | '#'*) continue ;; esac
    apply "$HERE/patches/$p"
done < "$HERE/patches/series"
cp "$W/patches/.config" "$W/linux/.config"
