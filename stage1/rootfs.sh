#!/bin/sh
# Usage: stage1/rootfs.sh <dir> <psboot-rootfs.tar>
# What an OS image unpacks at its /, in <dir>: rootfs.tar, the PS5's: rootfs/, and from <dir> psboot.efi and uboot-shim
# in /usr/lib/psboot, ps5-install in /usr/bin, psboot-ps5 in /usr/libexec/ps5. psboot.tar, psboot's own, for an image
# that does not install psboot's package: its units from <psboot-rootfs.tar> and psbootctl in /usr/bin. Root's,
# sorted, with one time and modes from the executable bit: the same files, the same tars.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
D="$1"
R="$(mktemp -d)"
trap 'rm -rf "$R"' EXIT
mkdir "$R/ps5" "$R/psboot"
cp -R -P "$ROOT/rootfs/usr" "$R/ps5/"
install -D -m 0644 "$D/psboot.efi" "$R/ps5/usr/lib/psboot/psboot.efi"
install -m 0644 "$D/uboot-shim" "$R/ps5/usr/lib/psboot/uboot-shim"
install -D -m 0755 "$D/ps5-install" "$R/ps5/usr/bin/ps5-install"
install -D -m 0755 "$D/psboot-ps5" "$R/ps5/usr/libexec/ps5/psboot-ps5"
tar -C "$R/psboot" -xf "$2" usr
install -D -m 0755 "$D/psbootctl" "$R/psboot/usr/bin/psbootctl"
for t in ps5:rootfs psboot:psboot; do
    r="$R/${t%%:*}"
    find "$r/usr" -type d -exec chmod 0755 {} +
    find "$r/usr" -type f -perm -u+x -exec chmod 0755 {} +
    find "$r/usr" -type f ! -perm -u+x -exec chmod 0644 {} +
    tar -C "$r" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 -cf "$D/${t#*:}.tar" usr
done
