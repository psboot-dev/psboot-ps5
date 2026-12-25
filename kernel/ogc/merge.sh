#!/bin/bash
# Usage: kernel/ogc/merge.sh <linux>
# The PS5 kernel source (kernel/source.sh's <dir>/linux) on the kernel of the Open Gaming Collective, Bazzite's, at
# ogc.rev ("<tag> <commit>"). A three-way merge: plain patch puts amdgpu display hunks in the wrong place.
# resolve.patch fixes the known conflicts.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
L="$1"
read -r TAG COMMIT < "$HERE/ogc.rev"
OGC_REPO="${OGC_REPO:-https://github.com/OpenGamingCollective/linux.git}"

g() { git -C "$L" -c user.name=psboot -c user.email=psboot@localhost "$@"; }

base="$(g rev-parse HEAD)"
g add -A
g commit -q -m "ps5-linux-patches"
ps5="$(g rev-parse HEAD)"

g fetch -q --depth 1 "$OGC_REPO" "refs/tags/$TAG"
[ "$(g rev-parse 'FETCH_HEAD^{commit}')" = "$COMMIT" ] || { echo "$OGC_REPO $TAG is not $COMMIT" >&2; exit 1; }
ogc="$(g commit-tree -p "$base" -m "$TAG" 'FETCH_HEAD^{tree}')"
g -c advice.detachedHead=false checkout -q "$ogc"

g branch -f ps5-linux-patches "$ps5"
if ! g -c merge.conflictStyle=merge merge -q --no-edit ps5-linux-patches; then
    left="$(g diff --name-only --diff-filter=U)"
    [ -n "$left" ] || exit 1
    if ! (cd "$L" && patch -p1 -F0 -s --no-backup-if-mismatch -r - < "$HERE/resolve.patch"); then
        echo "ogc: resolve.patch does not fit the conflicts in:" >&2
        echo "$left" >&2
        exit 1
    fi
    g add -A
    g commit -q --no-edit
fi
if g grep -qE '^(<<<<<<<|>>>>>>>) ' -- '*.c' '*.h'; then
    echo "ogc: conflict markers left in:" >&2
    g grep -lE '^(<<<<<<<|>>>>>>>) ' -- '*.c' '*.h' >&2
    exit 1
fi
echo "ogc: ps5-linux-patches merged into $TAG"
