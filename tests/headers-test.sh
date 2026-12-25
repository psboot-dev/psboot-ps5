#!/bin/bash
# Usage: tests/headers-test.sh <lib/modules/<release> of the kernel> <linux-headers deb>
# In Debian, as root: does DKMS build a module that fits this kernel when its headers are installed?
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
KVER="$(basename "$1")"
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends dkms kmod xz-utils zstd >/dev/null
cp -r "$HERE/dkms" /usr/src/psboot-probe-1
dkms add psboot-probe/1
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$(realpath "$2")" ||
    { cat /var/lib/dkms/psboot-probe/1/build/make.log; exit 1; }

module="$(find "/usr/lib/modules/$KVER/updates/dkms" -name 'psboot_probe.ko*')"
[ -n "$module" ] || { echo "DKMS built nothing for $KVER" >&2; exit 1; }
# The same compiler options, preemption and so on as the kernel's own modules.
own="$(find "$1/kernel" -name '*.ko*' -print -quit)"
echo "$module: $(modinfo -F vermagic "$module")"
[ "$(modinfo -F vermagic "$module")" = "$(modinfo -F vermagic "$own")" ] ||
    { echo "$own: $(modinfo -F vermagic "$own")" >&2; exit 1; }
