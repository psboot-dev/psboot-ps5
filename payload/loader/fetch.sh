#!/bin/bash
# ps5-linux-loader in $1 at LOADER_REF (loader/upstream), with loader/*.patch committed on top, so that its
# `git archive HEAD` is the source that is built. Whatever else is in $1 goes.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
. "$here/upstream"
dir="$1"
if ! git -C "$dir" cat-file -e "$LOADER_REF^{commit}" 2>/dev/null; then
    rm -rf "$dir"
    git clone -q "https://github.com/$UPSTREAM" "$dir"
fi
git -C "$dir" -c advice.detachedHead=false checkout -q -f "$LOADER_REF"
git -C "$dir" clean -q -fdx
for p in "$here"/*.patch; do
    git -C "$dir" apply --index "$p"
    git -C "$dir" -c user.name=psboot -c user.email=psboot@users.noreply.github.com \
        commit -q -m "psboot: $(basename "$p" .patch)"
done
