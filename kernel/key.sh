#!/bin/sh
# Usage: [OGC=1] kernel/key.sh <config>
# The tag of the kernel kernel/build.sh compiles with <config> (and OGC): 12 hex digits of what it is compiled from.
set -eu
CONFIG="$(realpath "$1")"
cd "$(dirname "$0")"
{
    cat linux.rev ps5-linux-patches.rev ps5-linux-image.rev nxp-mwifiex.rev ps5-linux-mwifiex.rev source.sh mwifiex.sh build.sh "$CONFIG"
    # shellcheck disable=SC2086 # none or one
    find patches ${OGC:+ogc} -type f | LC_ALL=C sort | while read -r f; do cat "$f"; done
} | sha256sum | cut -c1-12
