#!/bin/sh
# Usage: stage1/rootfs.sh <dir> <psboot-rootfs.tar>
# <dir>/rootfs.tar, what an OS image unpacks at its /: psboot's units from <psboot-rootfs.tar>, rootfs/, and from
# <dir> psboot.efi and uboot-shim in /usr/lib/ps5boot, ps5-install and psbootctl in /usr/bin, psboot-ps5 in
# /usr/libexec/ps5. Root's, sorted, with one time and modes from the executable bit: the same files, the same tar.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
D="$1"
R="$(mktemp -d)"
trap 'rm -rf "$R"' EXIT
tar -C "$R" -xf "$2" usr
cp -R -P "$ROOT/rootfs/usr" "$R/"
install -D -m 0644 "$D/psboot.efi" "$R/usr/lib/ps5boot/psboot.efi"
install -m 0644 "$D/uboot-shim" "$R/usr/lib/ps5boot/uboot-shim"
install -D -m 0755 "$D/ps5-install" "$R/usr/bin/ps5-install"
install -m 0755 "$D/psbootctl" "$R/usr/bin/psbootctl"
install -D -m 0755 "$D/psboot-ps5" "$R/usr/libexec/ps5/psboot-ps5"
find "$R/usr" -type d -exec chmod 0755 {} +
find "$R/usr" -type f -perm -u+x -exec chmod 0755 {} +
find "$R/usr" -type f ! -perm -u+x -exec chmod 0644 {} +
tar -C "$R" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 -cf "$D/rootfs.tar" usr
