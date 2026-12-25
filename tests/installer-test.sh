#!/bin/bash
# Runs what the installer calls inside the installer initramfs.
# Usage: sudo tests/installer-test.sh <install.img> <test/ps5-install beside it> <image> [<kernel bundle>]
# The image (tests/image) and the runtime this ps5-install pins are looked up in their registries, and the platform
# kernel's bundle: the one given, else main's.
set -euo pipefail
PODMAN="${PODMAN:-podman}"
IMG="$(realpath "$1")"
TEST_BIN="$(realpath "$2")"
LOOKUP="$3"
BUNDLE="${4:-}"
W="$(mktemp -d)"
IMAGE="localhost/ps5-installer-test:$$"
trap 'rm -rf "$W"; "$PODMAN" rmi -f "$IMAGE" > /dev/null 2>&1' EXIT
mkdir "$W/r"
(cd "$W/r" && zstd -dc "$IMG" | cpio -id --quiet)
for f in init modules/installer.list usr/bin/ps5-install; do
    [ -e "$W/r/$f" ] || { echo "missing /$f" >&2; exit 1; }
done
# exFAT for image stores, in an installer built with modules.
if [ -s "$W/r/modules/installer.list" ] && ! grep -qx exfat "$W/r/modules/installer.list"; then
    echo "no exfat in /modules/installer.list" >&2
    exit 1
fi
# Its ps5-install, built with the environment hooks the test uses (PSBOOT_INSTALL_NET).
install -m 0755 "$TEST_BIN" "$W/r/usr/bin/ps5-install"
check='
    /bin/busybox mkdir -p /usr/bin /usr/sbin /sbin
    /bin/busybox --install -s
    export PATH=/bin:/sbin:/usr/bin:/usr/sbin
    mkfs.vfat --version | grep "^mkfs.fat"
    mkfs.exfat -V | grep "^exfatprogs"
    wpa_supplicant -v | head -1
    ps5-install --help | head -1
    export PSBOOT_INSTALL_KERNEL="$BUNDLE"
    ps5-install install "$LOOKUP" --dry-run
    # The kernel for installer images, as main signed it.
    mkdir /tmp/psboot && env -u PSBOOT_INSTALL_KERNEL ps5-install kernel --to /tmp/psboot && [ -s /tmp/psboot/kernel/vmlinuz ]
    # The installer itself, as far as a container goes: its settings,
    # ghcr.io and its log on port 8085.
    printf "image=%s\\ntarget=m2\\ndryrun=1\\n" "$LOOKUP" > /ps5-install.conf
    PSBOOT_INSTALL_NET=eth0 ps5-install auto LABEL=ps5root-m2
    for _ in 1 2 3 4 5; do wget -q -O /tmp/page "http://127.0.0.1:8085/?token=$(cat /run/psboot-install.token)" && break; sleep 1; done
    grep "dryrun: ghcr.io work" /tmp/page
'
# As a container's root file system, for its /dev, /proc and DNS.
tar -C "$W/r" -c . | "$PODMAN" import -q - "$IMAGE" > /dev/null
"$PODMAN" run --rm -e LOOKUP="$LOOKUP" -e BUNDLE="$BUNDLE" "$IMAGE" /bin/busybox sh -euc "$check"
echo "=== installer initramfs ok ==="
