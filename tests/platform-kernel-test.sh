#!/bin/bash
# The platform kernel in QEMU: an install of <image> as it comes boots the kernel of <kernel image> from a bundle
# (kernel/platform-bundle.sh) with its own initramfs and the bundle's archive after it, the files and arguments the
# ps5-platform-kernel plugin boots. It must come up on that kernel, load modules from the bundle, run the bundle's
# update service (a stand-in for ps5-install, which writes to /var), and keep SELinux enforcing without denials.
# Nothing is written into the install's image.
# Usage: sudo tests/platform-kernel-test.sh <image> <kernel image>
set -euo pipefail

IMAGE="$1"
KERNEL_IMAGE="$2"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d)"
LOOP=
cleanup() {
    set +e
    mountpoint -q "$W/m" && umount "$W/m"
    [ -n "$LOOP" ] && losetup -d "$LOOP"
    rm -rf "$W"
}
trap cleanup EXIT

podman pull -q "$IMAGE" >/dev/null
podman pull -q "$KERNEL_IMAGE" >/dev/null

echo "=== $IMAGE installed as it comes ==="
truncate -s 12G "$W/disk.img"
podman run --rm --privileged --pid=host --security-opt label=type:unconfined_t \
    -v /var/lib/containers:/var/lib/containers -v /dev:/dev -v "$W:/out" "$IMAGE" \
    bootc install to-disk --filesystem ext4 --karg console=ttyS0 --via-loopback --wipe /out/disk.img

echo "=== the bundle of $KERNEL_IMAGE's kernel ==="
c="$(podman create "$KERNEL_IMAGE")"
mkdir -p "$W/kernel/usr/lib"
podman cp "$c:/usr/lib/modules" "$W/kernel/usr/lib/"
podman rm -f "$c" >/dev/null
printf '#!/bin/sh\nmkdir -p /var/lib/psboot-ps5/kernel && echo "$*" > /var/lib/psboot-ps5/kernel/stand-in\n' \
    > "$W/ps5-install"
PS5_INSTALL="$W/ps5-install" bash "$HERE/kernel/platform-bundle.sh" "$W/kernel/usr/lib/modules" "$W/bundle"
want="$(cat "$W/bundle/release")"

echo "=== the install's entry ==="
LOOP="$(losetup -P --show -f "$W/disk.img")"
udevadm settle 2>/dev/null || sleep 1
mkdir -p "$W/m"
for p in "$LOOP"p*; do
    mount -o ro "$p" "$W/m" 2>/dev/null || continue
    # A /boot partition's entries, or the root's /boot.
    for b in "$W/m" "$W/m/boot"; do
        compgen -G "$b/loader/entries/*.conf" >/dev/null || continue
        cp "$(find "$b/loader/entries/" -name '*.conf' | sort -V | tail -1)" "$W/entry.conf"
        initrd="$(sed -n 's/^initrd[[:space:]]\+//p' "$W/entry.conf")"
        cp "$W/m/$initrd" "$W/initramfs.img" 2>/dev/null || cp "$b/$initrd" "$W/initramfs.img"
    done
    umount "$W/m"
done
losetup -d "$LOOP"
LOOP=
[ -s "$W/initramfs.img" ] || { echo "no boot entry on the install" >&2; exit 1; }
cat "$W/entry.conf"

# The checks, which systemd.run= runs once up: in one more archive, under the bundle's run/, so in /run (labeled
# as /run is).
mkdir -p "$W/test/usr/lib/psboot-ps5/run"
cat > "$W/test/usr/lib/psboot-ps5/run/psboot-test.sh" <<'CHECKS'
exec >/dev/ttyS0 2>&1
k="$(uname -r)"
echo "PSBOOT-TEST uname $k"
echo "PSBOOT-TEST modules $(findmnt -n -o SOURCE /usr/lib/modules)"
for m in dummy tun veth; do
    [ -n "$(find "/usr/lib/modules/$k" -name "$m.ko*")" ] || continue
    modprobe "$m" && grep -q "^$m " /proc/modules && echo "PSBOOT-TEST modprobe $m"
    break
done
echo "PSBOOT-TEST selinux $(getenforce 2>/dev/null)"
echo "PSBOOT-TEST label $(stat -c %C "/usr/lib/modules/$k/modules.dep" 2>/dev/null)"
grep -q . /run/udev/rules.d/70-ps5-bluetooth.rules && echo "PSBOOT-TEST run files"
systemctl list-timers --all --no-legend | grep -q psboot-ps5-platform-update && echo "PSBOOT-TEST timer"
# Without network-online.target: QEMU's NetworkManager starts hostnamed, whose socket Fedora's policy denies.
systemctl start --job-mode=ignore-dependencies psboot-ps5-platform-update.service
echo "PSBOOT-TEST update $(cat /var/lib/psboot-ps5/kernel/stand-in 2>/dev/null)"
journalctl -b -o cat | grep 'avc:  denied' | sed 's/^/PSBOOT-TEST avc /'
systemctl list-units --failed --no-legend --plain | sed 's/^/PSBOOT-TEST failed /'
echo "PSBOOT-TEST done"
CHECKS
(cd "$W/test" && find . -mindepth 1 | cpio -o -H newc -R 0:0 --quiet) > "$W/test.img"

echo "=== boot it on $want ==="
# As the plugin does: the bundle's archive after the initramfs, each 4-byte aligned; its arguments where the entry
# names no such key.
append() {
    head -c $(( (4 - $(stat -c %s "$W/initrd.img") % 4) % 4 )) /dev/zero >> "$W/initrd.img"
    cat "$1" >> "$W/initrd.img"
}
cp "$W/initramfs.img" "$W/initrd.img"
append "$W/bundle/platform.img"
append "$W/test.img"
read -ra options <<<"$(sed -n 's/^options[[:space:]]\+//p' "$W/entry.conf")"
keys=" $(printf '%s\n' "${options[@]}" | sed 's/=.*//' | tr '\n' ' ') "
while read -r a; do
    [[ $keys == *" ${a%%=*} "* ]] || options+=("$a")
done < <(sed 's/#.*//' "$HERE/platform/cmdline" | tr -s ' \t' '\n' | grep .)
options+=('systemd.run="/bin/bash /run/psboot-test.sh"' systemd.run_success_action=poweroff
    systemd.run_failure_action=poweroff)
echo "${options[*]}"
accel=tcg
[ -w /dev/kvm ] && accel=kvm
timeout 900 qemu-system-x86_64 -machine "q35,accel=$accel" -cpu max -m 4096 -smp 2 -nographic -no-reboot \
    -kernel "$W/bundle/vmlinuz" -initrd "$W/initrd.img" -append "${options[*]}" \
    -drive "file=$W/disk.img,if=virtio,format=raw" -serial "file:$W/serial.log" -monitor none || true

fail() {
    echo "::error::$1"
    tail -c 30000 "$W/serial.log"
    exit 1
}
grep -a 'PSBOOT-TEST' "$W/serial.log" || fail "no checks ran"
grep -aq "PSBOOT-TEST done" "$W/serial.log" || fail "the checks did not finish"
grep -aq "PSBOOT-TEST uname $want" "$W/serial.log" || fail "not booted on $want"
grep -aq "PSBOOT-TEST modules .*psboot-ps5/modules" "$W/serial.log" || fail "/usr/lib/modules is not the bundle's"
grep -aq "PSBOOT-TEST modprobe " "$W/serial.log" || fail "no module loaded from the bundle"
grep -aq "PSBOOT-TEST run files" "$W/serial.log" || fail "the bundle's run/ files are not in /run"
grep -aq "PSBOOT-TEST timer" "$W/serial.log" || fail "the update timer is not loaded"
grep -aq "PSBOOT-TEST update platform" "$W/serial.log" || fail "the update service did not run ps5-install platform"
if grep -aq "PSBOOT-TEST selinux Enforcing" "$W/serial.log"; then
    grep -aq "PSBOOT-TEST label .*modules_object_t" "$W/serial.log" || fail "the modules are not labeled as modules"
    ! grep -aq "PSBOOT-TEST avc " "$W/serial.log" || fail "SELinux denials"
fi
echo "the install of $IMAGE came up on $want from the bundle"
