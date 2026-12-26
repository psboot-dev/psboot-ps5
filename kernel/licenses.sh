#!/bin/sh
# Usage: [OGC=1] kernel/licenses.sh <config>
# LICENSES' lines for the kernel kernel/build.sh compiles with <config> (and OGC): each part's licence and source.
# COMMIT=<commit>: this repository's, where git does not say.
set -eu
CONFIG="$(basename "$1")"
cd "$(dirname "$0")"
self="https://github.com/psboot-dev/psboot-ps5/tree/${COMMIT:-$(git rev-parse HEAD 2>/dev/null || echo main)}/kernel"
rev() { awk -v n="$2" '{ print $n; exit }' "$1"; }
if [ -n "${OGC:-}" ]; then
    tree="$(rev ogc/ogc.rev 1): GPL-2.0-only; https://github.com/OpenGamingCollective/linux/tree/$(rev ogc/ogc.rev 2)"
    CONFIG="$CONFIG and ogc/ogc.config"
else
    tree="$(rev linux.rev 1): GPL-2.0-only; https://github.com/gregkh/linux/tree/$(rev linux.rev 2)"
fi
image="ps5-linux-image/blob/$(rev ps5-linux-image.rev 1)"
echo "Linux $tree"
echo "ps5-linux-patches $(rev ps5-linux-patches.rev 1): GPL-2.0-only, as Linux; https://github.com/ps5-linux/ps5-linux-patches/tree/$(rev ps5-linux-patches.rev 2), then the patches of $self, configured by its $CONFIG"
echo "mwifiex (moal and mlan): GPL-2.0-only; https://github.com/nxp-imx/mwifiex/tree/$(rev nxp-mwifiex.rev 2) with the patches of https://github.com/ps5-linux/ps5-linux-mwifiex/tree/$(rev ps5-linux-mwifiex.rev 1), as https://github.com/ps5-linux/$image/docker/kernel-builder/build.sh has them"
