#!/bin/bash
# An image as it comes with the platform kernel's bundle, in QEMU: an install of <image> boots the kernel of <kernel
# image> (the PS5's own needs a PS5) from a bundle that kernel/bundle.sh makes of it and of <boot>, stage1/build.sh's
# output, as psboot boots it: the install's initramfs, then the bundle's archive. Its warm reboot, its blessing and its
# udev rules must work there, with SELinux enforcing, no unit failed and nothing written into the image.
# Usage: sudo PSBOOT_BUILD=<psboot-build> tests/stock-test.sh <image> <kernel image> <boot>
set -euo pipefail

IMAGE="$1"
KERNEL_IMAGE="$2"
BOOT="$(realpath "$3")"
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

podman pull -q "$IMAGE" "$KERNEL_IMAGE" >/dev/null

echo "=== the bundle, of $KERNEL_IMAGE's kernel ==="
c="$(podman create "$KERNEL_IMAGE")"
mkdir -p "$W/kernel/lib" "$W/firmware/amdgpu"
podman cp "$c:/usr/lib/modules" "$W/kernel/lib/"
podman rm -f "$c" >/dev/null
echo firmware > "$W/firmware/amdgpu/cyan_skillfish2_test.bin"
bash "$HERE/kernel/bundle.sh" "$W/kernel/lib/modules" "$W/bundle" "$W/firmware" "$BOOT"
want="$(cat "$W/bundle/release")"

echo "=== $IMAGE installed as it comes, the bundle in its /var ==="
truncate -s 12G "$W/disk.img"
podman run --rm --privileged --pid=host --security-opt label=type:unconfined_t \
    -v /var/lib/containers:/var/lib/containers -v /dev:/dev -v "$W:/out" "$IMAGE" \
    bootc install to-disk --filesystem ext4 --karg console=ttyS0 --via-loopback --wipe /out/disk.img
LOOP="$(losetup -P --show -f "$W/disk.img")"
udevadm settle 2>/dev/null || sleep 1
mkdir -p "$W/m"
for p in "$LOOP"p*; do
    mount "$p" "$W/m" 2>/dev/null || continue
    # A /boot partition's entries, or the root's /boot.
    for b in "$W/m" "$W/m/boot"; do
        compgen -G "$b/loader/entries/*.conf" >/dev/null || continue
        cp "$(find "$b/loader/entries/" -name '*.conf' | sort -V | tail -1)" "$W/entry.conf"
        initrd="$(sed -n 's/^initrd[[:space:]]\+//p' "$W/entry.conf")"
        cp "$W/m/$initrd" "$W/initrd.img" 2>/dev/null || cp "$b/$initrd" "$W/initrd.img"
    done
    var="$W/m/ostree/deploy/default/var"
    if [ -d "$var" ]; then
        mkdir -p "$var/lib/psboot/kernel"
        cp "$W/bundle"/* "$var/lib/psboot/kernel/"
    fi
    umount "$W/m"
done
losetup -d "$LOOP"
LOOP=
[ -s "$W/initrd.img" ] || { echo "no boot entry on the install" >&2; exit 1; }
cat "$W/entry.conf"

# The checks, in a unit that runs once up: in one more archive, under the bundle's run/, so in /run.
run="$W/test/usr/lib/psboot-kernel/run"
mkdir -p "$run/systemd/system/multi-user.target.wants"
printf '%s\n' '[Unit]' After=multi-user.target '[Service]' Type=oneshot 'ExecStart=/bin/bash /run/psboot-test.sh' \
    > "$run/systemd/system/psboot-test.service"
ln -s ../psboot-test.service "$run/systemd/system/multi-user.target.wants/"
# Bazzite's, for the bundle's drop-in.
printf '%s\n' '[Service]' Type=oneshot "ExecStart=/bin/bash -c 'rpm-ostree kargs > /run/psboot-test.kargs'" \
    > "$run/systemd/system/bazzite-hardware-setup.service"
cat > "$run/psboot-test.sh" <<'CHECKS'
exec >/dev/ttyS0 2>&1
# The kernel's messages stay out of the lines checked.
dmesg -n 1
echo "PSBOOT-TEST uname $(uname -r)"
echo "PSBOOT-TEST selinux $(getenforce 2>/dev/null)"
echo "PSBOOT-TEST label $(stat -c %C /run/psboot-kernel/bin/psboot-ps5)"
echo "PSBOOT-TEST gpt_auto $(grep -o 'systemd.gpt_auto=[^ ]*' /proc/cmdline)"
echo "PSBOOT-TEST suspend $(busctl call org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager CanSuspend)"
echo "PSBOOT-TEST m2_ro $(cat /sys/class/block/nvme0n1/ro) $(cat /sys/class/block/nvme0n1p1/ro)"
echo "PSBOOT-TEST kexec $(systemctl show -P SuccessAction systemd-reboot.service)"
modprobe bluetooth && udevadm settle && echo "PSBOOT-TEST ertm_off $(cat /sys/module/bluetooth/parameters/disable_ertm)"
systemctl start bazzite-hardware-setup.service
echo "PSBOOT-TEST bazzite $(grep -o 'bluetooth.disable_ertm=' /run/psboot-test.kargs)"
/run/psboot-kernel/bin/ps5-install --help | grep -q '^  ps5-install switch' && echo "PSBOOT-TEST ps5-install"
systemctl start psboot-ps5-pairings.service
echo "PSBOOT-TEST pairings $(systemctl show -P LoadState psboot-ps5-pairings.service) $(systemctl show -P ConditionResult psboot-ps5-pairings.service)"
systemctl start psboot-ps5-blessed.service
echo "PSBOOT-TEST blessed $(systemctl is-active psboot-ps5-blessed.service) $(cat /var/lib/psboot-ps5/blessed)"
# As a restart stops it: no FAT with psboot on this disk, so the bundle's.
systemctl stop ps5-warm-reboot.service
echo "PSBOOT-TEST kexec_loaded $(cat /sys/kernel/kexec_loaded)"
restart() {
    systemctl start ps5-warm-reboot.service
    systemctl stop ps5-warm-reboot.service
    echo "PSBOOT-TEST $1 $(cat /sys/kernel/kexec_loaded)"
}
echo ps5 > /run/systemd/reboot-param
restart to_ps5
rm /run/systemd/reboot-param
# A live image: no bundle in /var, no root of its own, psboot on a FAT that is not mounted.
mv /var/lib/psboot/kernel /var/lib/psboot/away
sed 's/root=[^ ]*/root=live:CDLABEL=test/g' /proc/cmdline > /run/psboot-test.cmdline
mount --bind /run/psboot-test.cmdline /proc/cmdline
restart live_kexec_loaded
umount /proc/cmdline
mv /var/lib/psboot/away /var/lib/psboot/kernel
journalctl -b -o cat -u ps5-warm-reboot.service -u psboot-ps5-blessed.service
# Not bootc's own: it tries a label no policy has with chcon, to learn whether it may.
journalctl -b -o cat | grep 'avc:  denied' | grep -v 'permissive=1\|{ mac_admin }.* comm="chcon"' | sed 's/^/PSBOOT-TEST avc /'
systemctl list-units --failed --no-legend --plain | sed 's/^/PSBOOT-TEST failed /'
echo "PSBOOT-TEST done"
systemctl --no-block poweroff
CHECKS
(cd "$W/test" && find . -mindepth 1 | cpio -o -H newc -R 0:0 --quiet) > "$W/test.img"

echo "=== boot it on $want ==="
# As psboot does: each archive 4-byte aligned; the bundle's arguments where the entry names no such key.
for a in "$W/bundle/bundle.img" "$W/test.img"; do
    truncate -s %4 "$W/initrd.img"
    cat "$a" >> "$W/initrd.img"
done
read -ra options <<<"$(sed -n 's/^options[[:space:]]\+//p' "$W/entry.conf")"
# As Bazzite's hardware setup, and nobody at the console for a first user.
options+=(bluetooth.disable_ertm=1 systemd.firstboot=no)
# A live image's, as Arch's has it, which nothing in this one reads.
options+=(archisobasedir=test)
truncate -s 64M "$W/m2.img"
echo 'size=32M' | sfdisk -q -X gpt "$W/m2.img"
# psboot's boot files, as on a USB drive.
truncate -s 128M "$W/fat.img"
mkfs.vfat "$W/fat.img" >/dev/null
mount -o loop "$W/fat.img" "$W/m"
install -D "$BOOT/psboot.efi" "$W/m/EFI/BOOT/BOOTX64.EFI"
install -D "$BOOT/uboot-shim" "$W/m/psboot/uboot-shim"
umount "$W/m"
keys=" $(printf '%s\n' "${options[@]}" | sed 's/=.*//' | tr '\n' ' ') "
while read -r a; do
    [[ $keys == *" ${a%%=*} "* ]] || options+=("$a")
done < <(sed 's/#.*//' "$W/bundle/cmdline" | tr -s ' \t' '\n' | grep .)
echo "${options[*]}"
accel=tcg
[ -w /dev/kvm ] && accel=kvm
timeout 600 qemu-system-x86_64 -machine "q35,accel=$accel" -cpu max -m 4096 -smp 2 -nographic -no-reboot \
    -kernel "$W/bundle/vmlinuz" -initrd "$W/initrd.img" -append "${options[*]}" \
    -drive "file=$W/disk.img,if=virtio,format=raw" -drive "file=$W/fat.img,if=virtio,format=raw" \
    -drive "file=$W/m2.img,if=none,id=m2,format=raw" -device nvme,serial=m2,drive=m2 -serial "file:$W/serial.log" -monitor none || true

fail() {
    echo "::error::$1"
    tail -c 30000 "$W/serial.log"
    exit 1
}
check() { grep -aqE "PSBOOT-TEST $1[[:space:]]*$" "$W/serial.log" || fail "$2"; }
grep -a 'PSBOOT-TEST' "$W/serial.log" || fail "no checks ran"
check "done" "the checks did not finish"
check "uname $want" "not booted on $want"
check "selinux Enforcing" "SELinux is not enforcing"
check "label .*:bin_t:.*" "the bundle's programs are not labeled as programs"
check "gpt_auto systemd.gpt_auto=no" "the bundle's arguments are not on the command line"
check 'suspend s "(no|na)"' "suspend is offered"
check "m2_ro 1 1" "a live image can write to the M.2 SSD"
check "kexec kexec-force" "a restart does not kexec"
check "ertm_off N" "bluetooth.disable_ertm=1 stays"
check "bazzite bluetooth.disable_ertm=" "Bazzite's hardware setup does not see the kernel's arguments"
check ps5-install "no ps5-install switch"
check "pairings loaded no" "the pairings' unit is not there, or runs with none handed on"
check "blessed active .+" "the deployment is not noted as good"
check "kexec_loaded 1" "a restart loads no psboot"
check "to_ps5 0" "reboot ps5 loads psboot"
check "live_kexec_loaded 1" "a live image's restart does not load the psboot on a FAT"
! grep -aq "PSBOOT-TEST avc " "$W/serial.log" || fail "SELinux denials"
! grep -aq "PSBOOT-TEST failed " "$W/serial.log" || fail "failed units"
echo "the install of $IMAGE came up on $want with the PS5's bundle"
