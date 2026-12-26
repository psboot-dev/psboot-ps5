#!/bin/bash
# Usage: kernel/mwifiex.sh <dir>
# The onboard Wi-Fi's moal and mlan, beside kernel/source.sh's trees: <dir>/nxp-mwifiex, NXP's at nxp-mwifiex.rev
# ("<branch> <commit>"; <dir>/ps5-linux-image's kernel-builder must name the same branch), and
# <dir>/ps5-linux-mwifiex, the PS5's patches for it at ps5-linux-mwifiex.rev. Each repository has that one commit, on
# the branch the kernel-builder clones.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
W="$(cd "$1" && pwd)"

fetch() { # <url> <branch> <commit> <dir>
    rm -rf "$4"
    git init -q "$4"
    git -C "$4" fetch -q --depth 1 "$1" "$3"
    git -C "$4" checkout -q -B "$2" FETCH_HEAD
    [ "$(git -C "$4" rev-parse HEAD)" = "$3" ] || { echo "$1 has no commit $3" >&2; exit 1; }
}

read -r nxp commit < "$HERE/nxp-mwifiex.rev"
grep -qxF "MWIFIEX_NXP_REF=$nxp" "$W/ps5-linux-image/docker/kernel-builder/build.sh" ||
    { echo "the kernel-builder has another mwifiex than $nxp" >&2; exit 1; }
echo "=== mwifiex $nxp ==="
fetch https://github.com/nxp-imx/mwifiex.git "$nxp" "$commit" "$W/nxp-mwifiex"
read -r commit < "$HERE/ps5-linux-mwifiex.rev"
echo "=== ps5-linux-mwifiex $commit ==="
fetch https://github.com/ps5-linux/ps5-linux-mwifiex.git main "$commit" "$W/ps5-linux-mwifiex"
