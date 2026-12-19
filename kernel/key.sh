#!/bin/sh
# Usage: kernel/key.sh <config>
# The tag of the kernel kernel/build.sh compiles with <config>: 12 hex digits of what it is compiled from.
set -eu
CONFIG="$(realpath "$1")"
cd "$(dirname "$0")"
{
    cat linux.rev ps5-linux-patches.rev ps5-linux-image.rev source.sh build.sh "$CONFIG"
    find patches -type f | LC_ALL=C sort | while read -r f; do cat "$f"; done
} | sha256sum | cut -c1-12
