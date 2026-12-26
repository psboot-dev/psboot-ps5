#!/bin/bash
# Usage: sudo .github/push-boot.sh <out> <image> <tag>
# What boot.yml publishes under <tag>, from <out>: the boot files as <image>:<tag>, the install tests' as
# <image>:test-<tag>, and the platform kernels' bundles, which ps5-install kernel takes (latest by default), as
# <image>-platform:<tag> and :<tag>-ogc.
set -euo pipefail

cd "$1"
image="$2" t="$3"
podman artifact add "$image:$t" bzImage initrd.img install.img uboot-shim psboot.efi \
    psboot-ps5 ps5-install psbootctl ps5-modprobe.conf rootfs.tar psboot.tar LICENSES
# In psboot-ps5's package, so as public as it is.
podman artifact add "$image:test-$t" test/ps5-install test/psboot-ps5-tests
for b in '' -ogc; do
    (cd "platform$b" && podman artifact add "$image-platform:$t$b" *)
done
for a in "$image:$t" "$image:test-$t" "$image-platform:$t" "$image-platform:$t-ogc"; do
    podman artifact push "$a"
done
