#!/bin/bash
# The initramfs' init (psboot-build's) and psboot-ps5 (/bin/psboot) in an Alpine container with a stub
# kexec (no CAP_SYS_BOOT).
# Usage: sudo tests/stage1-test.sh <initrd.img from stage1/build.sh> <test/psboot-ps5 beside it>
set -euo pipefail

PODMAN="${PODMAN:-podman}"
LABEL="ps5t$$"
W="$(mktemp -d)"
LOOP=
GPT=
FATDEV=
cleanup() {
    set +e
    mountpoint -q "$W/mnt" && umount "$W/mnt"
    [ -n "$LOOP" ] && losetup -d "$LOOP"
    [ -n "$FATDEV" ] && losetup -d "$FATDEV"
    [ -n "$GPT" ] && losetup -d "$GPT"
    rm -rf "$W"
}
trap cleanup EXIT

mkdir -p "$W/initrd"
zstd -q -d -c "$1" | (cd "$W/initrd" && cpio -id --quiet init)
# Its psboot-ps5, built with the environment hooks the tests use (PSBOOT_PS5_PCI).
install -D -m 0755 "$2" "$W/initrd/bin/psboot"

# ostree layout with /boot on the root filesystem. Two deployments: the
# default one has the higher version. Paths carry the /boot prefix, as
# ostree writes them when /boot is not a separate partition.
truncate -s 64M "$W/root.img"
mkfs.ext4 -q -L "$LABEL" "$W/root.img"
LOOP="$(losetup --show -f "$W/root.img")"
mkdir -p "$W/mnt"
mount "$LOOP" "$W/mnt"
B="$W/mnt/boot"
mkdir -p "$W/mnt/ostree/deploy/default/var/lib"
mkdir -p "$B/loader.1/entries" "$B/ostree/default-new" "$B/ostree/default-old"
ln -s loader.1 "$B/loader"
# The default entry's ostree= link to its deployment, as ostree makes it.
mkdir -p "$W/mnt/ostree/boot.1/default/new" "$W/mnt/ostree/deploy/default/deploy/c0ffee.0"
ln -s ../../../deploy/default/deploy/c0ffee.0 "$W/mnt/ostree/boot.1/default/new/0"
# An ostree deployment: psboot-ps5 keeps files only in its /var.
mkdir -p "$W/mnt/ostree/deploy/default/deploy/c0ffee.0/usr/lib/psboot"
touch "$W/mnt/ostree/deploy/default/deploy/c0ffee.0/usr/lib/psboot/psboot.efi"
for d in new old; do
    echo "kernel-$d" > "$B/ostree/default-$d/vmlinuz-7.3.3"
    echo "initrd-$d" > "$B/ostree/default-$d/initramfs-7.3.3.img"
done
cat > "$B/loader/entries/ostree-2.conf" <<EOF
title Fedora Linux 44 (ostree:0)
version 2
options root=LABEL=$LABEL rw ostree=/ostree/boot.1/default/new/0 console=tty0
linux /boot/ostree/default-new/vmlinuz-7.3.3
initrd /boot/ostree/default-new/initramfs-7.3.3.img
EOF
cat > "$B/loader/entries/ostree-1.conf" <<EOF
title Fedora Linux 44 (ostree:1)
version 1
options root=LABEL=$LABEL rw ostree=/ostree/boot.1/default/old/0 console=tty0
linux /ostree/default-old/vmlinuz-7.3.3
initrd /ostree/default-old/initramfs-7.3.3.img
EOF
umount "$W/mnt"

cat > "$W/kexec" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >> /out/kexec.log
# What is in front of the deployment's initramfs, and its end.
for a; do
    case "$a" in
        --initrd=*)
            cpio -t < "${a#--initrd=}" > /out/initrd.list 2>/dev/null
            tail -c 11 "${a#--initrd=}" > /out/initrd.tail ;;
    esac
done
EOF
chmod +x "$W/kexec"

# One pass: the shell gets no input here, and its end would start psboot-ps5 again. What it prints stays on
# stdout, for init.log, instead of going to the console. With cttyhack (the container's busybox may have it)
# the shell would wait on the host's console: it runs nothing instead. No securityfs: it would show the host
# kernel's lockdown, under which psboot-ps5 does not use the stub kexec.
sed -e "s/^while :; do\$/for _ in 1; do/" -e 's|<>"$tty" >&0 2>&1$|</dev/null|' \
    -e 's|setsid cttyhack sh$|setsid cttyhack sh -c :|' -e '/^exec <\/dev\/console >\/dev\/console 2>&1$/d' \
    -e '/^mount -t securityfs /d' "$W/initrd/init" > "$W/init"
grep -q "^for _ in 1; do\$" "$W/init"
grep -q "setsid -c sh </dev/null\$" "$W/init"
grep -q "setsid cttyhack sh -c :\$" "$W/init"
if grep -q "^exec \|^mount -t securityfs \|cttyhack sh\$" "$W/init"; then exit 1; fi

run() { # <cmdline> [podman args]
    rm -f "$W/kexec.log"
    # psboot.quiet=0: psboot's lines in init.log, which the checks read, not only in the kernel's log.
    local cmdline="psboot.quiet=0 $1"
    shift
    "$PODMAN" run --rm -i --privileged --cap-drop SYS_BOOT --platform linux/amd64 --timeout 120 \
        -e PSBOOT_CMDLINE="$cmdline" -e PSBOOT_KEXEC=/bin/kexec "$@" \
        -v "$W/init:/init:ro" -v "$W/initrd/bin/psboot:/bin/psboot:ro" \
        -v "$W/kexec:/bin/kexec:ro" -v "$W:/out" \
        docker.io/library/alpine:3.25 \
        /bin/busybox sh /init < /dev/null > "$W/init.log" 2>&1 || true
    cat "$W/init.log"
    # Every command init runs is in Alpine's busybox (it has no cttyhack).
    ! grep -E "can't execute '|: line [0-9]+: .*not found" "$W/init.log" || { echo "FAIL init: a missing command"; fail=1; }
}

fail=0
# psboot.remote=1's dropbear and dropbearkey, and the hook that stops it when psboot ends; "Boot from file".
zstd -q -d -c "$1" | cpio -t --quiet > "$W/stage1.list"
for f in usr/sbin/dropbear usr/bin/dropbearkey usr/lib/psboot/exit/remote usr/lib/psboot/plugins/files.so; do
    if grep -qxE "(\./)?$f" "$W/stage1.list"; then echo "ok   $f in stage-1"; else echo "FAIL no $f in stage-1"; fail=1; fi
done
expect() { # <name> <pattern>
    if grep -q -- "$2" "$W/kexec.log" 2>/dev/null; then
        echo "ok   $1"
    else
        echo "FAIL $1: expected '$2' in kexec args, got: $(cat "$W/kexec.log" 2>/dev/null)"
        fail=1
    fi
}

run "psboot.root=LABEL=$LABEL psboot.wait=3"
expect "default entry kernel"  "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
expect "default entry initrd"  "--initrd=/mnt/boot/ostree/default-new/initramfs-7.3.3.img"
expect "default entry options" "ostree=/ostree/boot.1/default/new/0"
expect "kexec -e after -l"     "^-e"

run "psboot.root=LABEL=$LABEL psboot.wait=3 psboot.entry=ostree-1"
expect "rollback entry, path without /boot prefix" "/mnt/boot/ostree/default-old/vmlinuz-7.3.3"
expect "rollback entry options" "ostree=/ostree/boot.1/default/old/0"

# The payload's "previous deployment", and none to go back to once that one is out of tries: no menu here.
run "psboot.root=LABEL=$LABEL psboot.wait=3 psboot.ps5.rollback=1"
expect "psboot.ps5.rollback boots the previous deployment" "/mnt/boot/ostree/default-old/vmlinuz-7.3.3"
mount "$LOOP" "$W/mnt"
mv "$B/loader/entries/ostree-1.conf" "$B/loader/entries/ostree-1+0-3.conf"
umount "$W/mnt"
run "psboot.root=LABEL=$LABEL psboot.wait=3 psboot.ps5.rollback=1"
expect "psboot.ps5.rollback skips a failed deployment" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
grep -q "psboot.ps5.rollback: no previous deployment" "$W/init.log" || { echo "FAIL rollback: none left, not said"; fail=1; }
mount "$LOOP" "$W/mnt"
mv "$B/loader/entries/ostree-1+0-3.conf" "$B/loader/entries/ostree-1.conf"
umount "$W/mnt"

# A deployment not blessed yet: its boot counted, without EFI variables too (none here: the host's are
# hidden), and the file renamed named on the kernel's command line for `psbootctl bless good`.
mount "$LOOP" "$W/mnt"
mv "$B/loader/entries/ostree-2.conf" "$B/loader/entries/ostree-2+3.conf"
umount "$W/mnt"
run "psboot.root=LABEL=$LABEL psboot.wait=3" --tmpfs /sys/firmware
expect "counted entry kernel" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
expect "counted boot named" "psboot.counted=$(blkid -s UUID -o value "$LOOP"):/boot/loader.*/entries/ostree-2+2-1.conf"
mount "$LOOP" "$W/mnt"
if [ -e "$B/loader/entries/ostree-2+2-1.conf" ]; then
    echo "ok   counted entry renamed"
    mv "$B/loader/entries/ostree-2+2-1.conf" "$B/loader/entries/ostree-2.conf"
else
    echo "FAIL counted entry: $(ls "$B/loader/entries")"; fail=1
fi
umount "$W/mnt"

# quiet, loglevel= and printk.devkmsg= are the shim's, for this kernel alone.
run "psboot.root=LABEL=$LABEL psboot.wait=3 psboot.entry=ostree-1 quiet printk.devkmsg=on loglevel=3 rhgb"
expect "psboot.<key> not passed on, nor quiet, loglevel= and printk.devkmsg=" \
    "--command-line=root=LABEL=$LABEL rw ostree=/ostree/boot.1/default/old/0 console=tty0 rhgb\$"

# The loader's built-in fallback has root=/dev/sda2 (the FAT partition).
run "root=/dev/sda2 rw rootwait console=tty0 psboot.root=LABEL=$LABEL psboot.wait=3 usbcore.autosuspend=-1 init=/bin/sh -- quiet systemd.unit=multi-user.target"
expect "root= ignored for the stage-1 root" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
expect "other args appended once, root/rw/init/-- dropped, quiet after -- kept" \
    "^-l [^ ]* [^ ]* --command-line=root=LABEL=$LABEL rw ostree=/ostree/boot.1/default/new/0 console=tty0 usbcore.autosuspend=-1 quiet systemd.unit=multi-user.target\$"

# A FAT with the boot files: psboot adds no mount of it (an entry mounts its own disk's ESP), and no boot logs are
# kept: with psboot.ps5.boot_logs=1 they go to psboot's directory on the FAT.
truncate -s 40M "$W/fat.img"
mkfs.vfat -n BOOT "$W/fat.img" >/dev/null
FATDEV="$(losetup --show -f "$W/fat.img")"
mount "$FATDEV" "$W/mnt"
mkdir -p "$W/mnt/EFI/BOOT"
echo k > "$W/mnt/bzImage"
echo '#### LoaderInfo: psboot-stub 0.1.0 ####' > "$W/mnt/EFI/BOOT/BOOTX64.EFI"
umount "$W/mnt"
run "psboot.root=LABEL=$LABEL psboot.wait=3"
expect "boots with a FAT there" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
! grep -q "systemd.mount-extra=" "$W/kexec.log" || { echo "FAIL psboot mounted the FAT for the entry"; fail=1; }
! grep -q "\.efi=" "$W/kexec.log" || { echo "FAIL psboot.efi= passed too"; fail=1; }
mount -o ro "$FATDEV" "$W/mnt"
on_fat="$(find "$W/mnt" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort | tr '\n' ' ')"
if [ "$on_fat" = "EFI bzImage " ]; then
    echo "ok   nothing written to the FAT"
else
    echo "FAIL the FAT has: $on_fat"; fail=1
fi
umount "$W/mnt"
run "psboot.root=LABEL=$LABEL psboot.wait=3 psboot.ps5.boot_logs=1"
mount -o ro "$FATDEV" "$W/mnt"
on_fat="$(find "$W/mnt" -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort | tr '\n' ' ')"
if [ "$on_fat" = "EFI bzImage psboot " ]; then
    echo "ok   nothing but psboot/ written to the FAT"
else
    echo "FAIL the FAT has: $on_fat"; fail=1
fi
# No shim log here (no PS5's memory): the kernel's log, the host's.
logs="$(find "$W/mnt/psboot" -mindepth 1 -printf '%f\n' | LC_ALL=C sort | tr '\n' ' ')"
if [ "$logs" = "dmesg.txt " ] && [ -s "$W/mnt/psboot/dmesg.txt" ]; then
    echo "ok   the kernel's log in psboot/dmesg.txt on the FAT"
else
    echo "FAIL psboot/ on the FAT has: $logs"; fail=1
fi
umount "$W/mnt"
losetup -d "$FATDEV"
FATDEV=
run "psboot.root=LABEL=$LABEL psboot.wait=3 psboot.entry=ostree-1"
expect "entry by its file name" "/mnt/boot/ostree/default-old/vmlinuz-7.3.3"
run "psboot.root=LABEL=$LABEL psboot.wait=3 psboot.entry=ostree-1 psboot.entry=c0ffee.0"
expect "entry by its deployment, the last one given" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
run "psboot.root=LABEL=$LABEL psboot.wait=3 psboot.entry=gone.0"
expect "an entry that is gone: the default one" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"

# The loader put the PS5 OS's pairings and Wi-Fi networks into the initramfs:
# the pairings go to the default deployment's stateroot /var, the networks
# nowhere, and an older stage-1's copy of them is removed. Its state, in
# /var/lib/ps5boot from before the rename, moves to /var/lib/psboot-ps5 first.
echo '{"version":2,"devices":[{"peer":"A0:5A:5E:01:02:03","type":4,"key":"00112233445566778899AABBCCDDEEFF"}],"networks":[{"ssid":"Home","psk":"secret passphrase"}]}' > "$W/connection.json"
d="$W/mnt/ostree/deploy/default/var/lib/psboot-ps5"
before="$W/mnt/ostree/deploy/default/var/lib/ps5boot"
mount "$LOOP" "$W/mnt"
rm -rf "$d"
mkdir -p "$before"
cp "$W/connection.json" "$before/connection.json"
echo default/c0ffee.0 > "$before/blessed"
umount "$W/mnt"
run "psboot.root=LABEL=$LABEL psboot.wait=3" -v "$W/connection.json:/psboot/connection.json:ro"
expect "boots with pairings" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
mount -o ro "$LOOP" "$W/mnt"
f="$d/ps5-bt-sync.json"
if grep -q '"peer":"A0:5A:5E:01:02:03"' "$f" && [ "$(stat -c %a "$f")" = 600 ]; then
    echo "ok   pairings kept in /var/lib/psboot-ps5, mode 600"
else
    echo "FAIL pairings: $(ls -l "$f" 2>&1)"; fail=1
fi
if [ ! -e "$d/connection.json" ] && ! grep -rqs "secret passphrase" "$W/mnt"; then
    echo "ok   no Wi-Fi passphrase on the root"
else
    echo "FAIL Wi-Fi networks on the root: $(ls -l "$d" 2>&1)"; fail=1
fi
if [ ! -e "$before" ] && [ "$(cat "$d/blessed" 2>&1)" = default/c0ffee.0 ]; then
    echo "ok   /var/lib/ps5boot moved to /var/lib/psboot-ps5"
else
    echo "FAIL state not moved: $(ls -l "$before" "$d" 2>&1)"; fail=1
fi
umount "$W/mnt"

# PS5 Pro: the Viola GPU firmware the loader put into the initramfs goes
# in front of the deployment's initramfs, and a copy into its /var.
for id in 13da 13c0; do
    mkdir -p "$W/pci-$id/0000:00:01.0"
    echo 0x1002 > "$W/pci-$id/0000:00:01.0/vendor"
    echo "0x$id" > "$W/pci-$id/0000:00:01.0/device"
done
mkdir -p "$W/viola"
for n in ce me mec mec2 pfp rlc sdma sdma1; do echo "viola $n" > "$W/viola/viola_$n.bin"; done
viola=(-v "$W/viola:/lib/firmware/amdgpu:ro")
kept="$W/mnt/ostree/deploy/default/var/lib/psboot-ps5/firmware/amdgpu"
check_viola() { # <name>
    if [ "$(grep -c '^usr/lib/firmware/amdgpu/viola_.*\.bin$' "$W/initrd.list" 2>/dev/null)" = 8 ] &&
        [ "$(cat "$W/initrd.tail")" = initrd-new ]; then
        echo "ok   $1: firmware cpio in front of the deployment's initramfs"
    else
        echo "FAIL $1: $(cat "$W/initrd.list" 2>&1)"; fail=1
    fi
}
rm -f "$W/initrd.list"
run "psboot.root=LABEL=$LABEL psboot.wait=3" -e PSBOOT_PS5_PCI=/out/pci-13da "${viola[@]}"
expect "Pro: boots the combined initramfs" "--initrd=/initrd.img"
check_viola "Pro"
mount -o ro "$LOOP" "$W/mnt"
if diff -r "$W/viola" "$kept" >/dev/null; then
    echo "ok   Pro: firmware kept in /var"
else
    echo "FAIL Pro: firmware not kept: $(ls -l "$kept" 2>&1)"; fail=1
fi
umount "$W/mnt"
rm -f "$W/initrd.list"
run "psboot.root=LABEL=$LABEL psboot.wait=3" -e PSBOOT_PS5_PCI=/out/pci-13da
check_viola "Pro without it in the initramfs (warm reboot), from /var"
rm -f "$W/initrd.list"
run "psboot.root=LABEL=$LABEL psboot.wait=3" -e PSBOOT_PS5_PCI=/out/pci-13c0 "${viola[@]}"
expect "not a Pro: deployment's initramfs as it is" "--initrd=/mnt/boot/ostree/default-new/initramfs-7.3.3.img"

# The IW620 Wi-Fi firmware the loader put into the initramfs (from
# /data) goes to the deployment's /var.
echo iw620 > "$W/iw620.bin"
run "psboot.root=LABEL=$LABEL psboot.wait=3" \
    -v "$W/iw620.bin:/lib/firmware/nxp/pcieuartiw620_combo_v1.bin:ro"
expect "boots with the Wi-Fi firmware" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
mount -o ro "$LOOP" "$W/mnt"
if cmp -s "$W/iw620.bin" "$W/mnt/ostree/deploy/default/var/lib/psboot-ps5/firmware/nxp/pcieuartiw620_combo_v1.bin"; then
    echo "ok   Wi-Fi firmware kept in /var"
else
    echo "FAIL Wi-Fi firmware not kept"; fail=1
fi
umount "$W/mnt"

run "psboot.root=LABEL=missing$$ psboot.wait=1"
if [ -e "$W/kexec.log" ]; then
    echo "FAIL missing root: kexec ran"; fail=1
else
    echo "ok   missing root drops to a shell"
fi

# No psboot.root=: the M.2 SSD's root after 10 s.
e2label "$LOOP" ps5root-m2
run "psboot.wait=12"
expect "no psboot.root=: falls back to ps5root-m2" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
e2label "$LOOP" "$LABEL"

# A GPT disk: the same root, unlabelled, in a root-x86-64 partition, and
# an empty XBOOTLDR (/boot) partition.
PUUID=0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0
truncate -s 120M "$W/gpt.img"
printf 'label: gpt\nstart=2048, size=131072, type=4f68bce3-e8cd-4db1-96e7-fbcaf984b709, name=ps5gpt%s, uuid=%s\nsize=65536, type=bc13c2ff-59e6-4262-a352-b275fd6f7172\n' "$$" "$PUUID" |
    sfdisk --quiet "$W/gpt.img"
dd if="$W/root.img" of="$W/gpt.img" bs=1M seek=1 conv=notrunc status=none
GPT="$(losetup -P --show -f "$W/gpt.img")"
udevadm settle 2>/dev/null || sleep 1
e2label "${GPT}p1" ""
run "psboot.root=PARTLABEL=ps5gpt$$ psboot.wait=3"
expect "PARTLABEL=" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
run "psboot.root=PARTUUID=${PUUID^^} psboot.wait=3"
expect "PARTUUID=, any case" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
run "psboot.root=LABEL=ps5gpt$$ psboot.wait=3"
expect "LABEL= falls back to PARTLABEL=" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
run "psboot.wait=1"
expect "no root named, none by label: one by its partition type" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
run "psboot.root=LABEL=missing$$ psboot.wait=1"
if [ -e "$W/kexec.log" ]; then
    echo "FAIL a named root that is missing: another booted"; fail=1
else
    echo "ok   a named root that is missing has no stand-in"
fi
# /boot on its own goes first.
mkdir -p "$W/xboot/loader/entries"
echo kernel-boot > "$W/xboot/vmlinuz-boot"
echo initrd-boot > "$W/xboot/initramfs-boot.img"
printf 'title boot\nversion 9\noptions root=PARTUUID=%s rw\nlinux /vmlinuz-boot\ninitrd /initramfs-boot.img\n' "$PUUID" > "$W/xboot/loader/entries/a.conf"
mkfs.ext4 -q -d "$W/xboot" "${GPT}p2"
run "psboot.wait=1"
expect "XBOOTLDR before root partitions" "/mnt/vmlinuz-boot"
wipefs -q -a "${GPT}p2"
wipefs -q -a "${GPT}p1"
run "psboot.root=PARTLABEL=ps5gpt$$ psboot.wait=1"
if [ -e "$W/kexec.log" ]; then
    echo "FAIL PARTLABEL= with no file system: kexec ran"; fail=1
else
    echo "ok   PARTLABEL= with no file system is not a root"
fi
losetup -d "$GPT"
GPT=

# The trampoline: a root whose disk has an ESP with psboot's boot files, not the FAT psboot was started from,
# boots by that ESP's shim and psboot, which boot the same entry directly; the boot is counted by that psboot.
truncate -s 120M "$W/tramp.img"
printf 'label: gpt\nstart=2048, size=131072, type=4f68bce3-e8cd-4db1-96e7-fbcaf984b709, name=ps5tramp%s\nsize=65536, type=c12a7328-f81f-11d2-ba4b-00a0c93ec93b\n' "$$" |
    sfdisk --quiet "$W/tramp.img"
dd if="$W/root.img" of="$W/tramp.img" bs=1M seek=1 conv=notrunc status=none
GPT="$(losetup -P --show -f "$W/tramp.img")"
udevadm settle 2>/dev/null || sleep 1
e2label "${GPT}p1" ""
mkfs.vfat "${GPT}p2" >/dev/null
echo '#### LoaderInfo: psboot-stub 0.2.0 ####' > "$W/uki.efi"
mount "${GPT}p2" "$W/mnt"
mkdir -p "$W/mnt/EFI/BOOT" "$W/mnt/psboot"
echo shim > "$W/mnt/psboot/uboot-shim"
cp "$W/uki.efi" "$W/mnt/EFI/BOOT/BOOTX64.EFI"
echo "console=tty0 psboot.root=LABEL=elsewhere$$" > "$W/mnt/cmdline.txt"
umount "$W/mnt"
FATDEV="$(losetup --show -f "$W/fat.img")"
esp="$(blkid -s UUID -o value "${GPT}p2")"
from="$(blkid -s UUID -o value "$FATDEV")"
tramp="psboot.root=PARTLABEL=ps5tramp$$ psboot.wait=3"
run "$tramp psboot.ps5.started_from=UUID=$esp"
expect "started from the root's ESP: boots the entry" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
! grep -q "psboot-ps5-trampoline" "$W/kexec.log" || { echo "FAIL trampoline to the ESP it started from"; fail=1; }
mount "${GPT}p1" "$W/mnt"
mv "$B/loader/entries/ostree-2.conf" "$B/loader/entries/ostree-2+3.conf"
umount "$W/mnt"
rm -f "$W/initrd.tail"
run "$tramp psboot.ps5.started_from=UUID=$from" --tmpfs /sys/firmware
expect "trampoline: the ESP's shim, its UKI behind what the loader handed over" \
    "^-l /run/psboot-ps5-trampoline/shim --initrd=/run/psboot-ps5-trampoline/initrd.img "
expect "trampoline: the ESP's cmdline.txt, the same entry directly" \
    "--command-line=console=tty0 psboot.root=PARTUUID=$(blkid -s PARTUUID -o value "${GPT}p1") psboot.entry=[^ ]* psboot.ps5.chained=1\$"
[ "$(cat "$W/initrd.tail" 2>&1)" = "$(tail -c 11 "$W/uki.efi")" ] || { echo "FAIL trampoline: no UKI after the archive"; fail=1; }
! grep -q "vmlinuz" "$W/kexec.log" || { echo "FAIL trampoline: the entry booted here too"; fail=1; }
mount "${GPT}p1" "$W/mnt"
if [ -e "$B/loader/entries/ostree-2+3.conf" ]; then
    echo "ok   trampoline: the boot is not counted here"
else
    echo "FAIL trampoline: counted here: $(ls "$B/loader/entries")"; fail=1
fi
mv "$B/loader/entries/ostree-2+3.conf" "$B/loader/entries/ostree-2.conf" 2>/dev/null || true
umount "$W/mnt"
# From /data: that psboot takes over before the menu, with the options of this one.
rm -f "$W/initrd.tail"
run "$tramp psboot.ps5.rollback=1 psboot.ps5.started_from=none" --tmpfs /sys/firmware
expect "from /data: the ESP's shim, its UKI behind what the loader handed over" \
    "^-l /run/psboot-ps5-trampoline/shim --initrd=/run/psboot-ps5-trampoline/initrd.img "
expect "from /data: the ESP's cmdline.txt under this psboot's options" \
    "--command-line=console=tty0 psboot.quiet=0 $tramp psboot.ps5.rollback=1 psboot.count=always psboot.ps5.started_from=UUID=$esp\$"
[ "$(cat "$W/initrd.tail" 2>&1)" = "$(tail -c 11 "$W/uki.efi")" ] || { echo "FAIL from /data: no UKI after the archive"; fail=1; }
run "$tramp psboot.ps5.started_from=none psboot.ps5.chained=1"
expect "from /data, chained: boots the entry" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
run "$tramp psboot.ps5.started_from=UUID=$from psboot.ps5.chained=1"
expect "chained: boots the entry" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
run "$tramp psboot.ps5.started_from=UUID=$from psboot.entry=ostree-1 psboot.ps5.chained=1"
expect "chained: the entry named" "/mnt/boot/ostree/default-old/vmlinuz-7.3.3"
losetup -d "$FATDEV"
FATDEV=
losetup -d "$GPT"
GPT=

# The installer (ps5-install auto), here a stub that records its
# arguments, runs only when the root is missing and the payload's
# /ps5-install.conf is there.
cat > "$W/installer" <<'EOF2'
#!/bin/busybox sh
echo "$*" >> /out/installer.log
EOF2
chmod +x "$W/installer"
echo image=ghcr.io/test/ps5-test:latest > "$W/install.conf"
inst=(-v "$W/installer:/usr/bin/ps5-install:ro" -v "$W/install.conf:/ps5-install.conf:ro")
rm -f "$W/installer.log"
run "psboot.root=LABEL=$LABEL psboot.wait=3" "${inst[@]}"
expect "root there: boots, with the installer in" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
if [ -e "$W/installer.log" ]; then echo "FAIL installer ran with the root there"; fail=1; fi
run "psboot.root=LABEL=missing$$ psboot.wait=1" "${inst[@]}"
if [ "$(cat "$W/installer.log" 2>/dev/null)" = "auto LABEL=missing$$" ]; then
    echo "ok   root missing: installer runs with the root spec"
else
    echo "FAIL installer: $(cat "$W/installer.log" 2>&1)"; fail=1
fi
# dryrun=1: the installer runs first even with the root there, then it boots.
printf 'image=ghcr.io/test/ps5-test:latest\ndryrun=1\n' > "$W/dry.conf"
rm -f "$W/installer.log"
run "psboot.root=LABEL=$LABEL psboot.wait=3" -v "$W/installer:/usr/bin/ps5-install:ro" -v "$W/dry.conf:/ps5-install.conf:ro"
expect "dryrun: boots after the installer" "/mnt/boot/ostree/default-new/vmlinuz-7.3.3"
if [ "$(cat "$W/installer.log" 2>/dev/null)" = "auto LABEL=$LABEL" ]; then
    echo "ok   dryrun: installer ran once"
else
    echo "FAIL dryrun installer: $(cat "$W/installer.log" 2>&1)"; fail=1
fi
rm -f "$W/installer.log"
run "psboot.root=LABEL=missing$$ psboot.wait=1" -v "$W/installer:/usr/bin/ps5-install:ro" -v "$W/dry.conf:/ps5-install.conf:ro"
if [ "$(cat "$W/installer.log" 2>/dev/null)" = "auto LABEL=missing$$" ]; then
    echo "ok   dryrun with no root: installer only once"
else
    echo "FAIL dryrun with no root: $(cat "$W/installer.log" 2>&1)"; fail=1
fi
# target=usb: the USB drive's root, whatever psboot.root= says.
printf 'image=ghcr.io/test/ps5-test:latest\ntarget=usb\n' > "$W/usb.conf"
rm -f "$W/installer.log"
run "psboot.root=LABEL=ps5root-m2 psboot.wait=1" -v "$W/installer:/usr/bin/ps5-install:ro" -v "$W/usb.conf:/ps5-install.conf:ro"
if [ "$(cat "$W/installer.log" 2>/dev/null)" = "auto LABEL=ps5root" ]; then
    echo "ok   target=usb: installer for LABEL=ps5root"
else
    echo "FAIL target=usb: $(cat "$W/installer.log" 2>&1)"; fail=1
fi
# label=: the root it installs, on either target.
printf 'image=ghcr.io/test/ps5-test:latest\nlabel=ps5games\n' > "$W/label.conf"
rm -f "$W/installer.log"
run "psboot.root=LABEL=ps5root-m2 psboot.wait=1" -v "$W/installer:/usr/bin/ps5-install:ro" -v "$W/label.conf:/ps5-install.conf:ro"
if [ "$(cat "$W/installer.log" 2>/dev/null)" = "auto LABEL=ps5games" ]; then
    echo "ok   label=: installer for LABEL=ps5games"
else
    echo "FAIL label=: $(cat "$W/installer.log" 2>&1)"; fail=1
fi
rm -f "$W/installer.log"
run "psboot.root=LABEL=missing$$ psboot.wait=1" -v "$W/installer:/usr/bin/ps5-install:ro"
if [ -e "$W/installer.log" ]; then
    echo "FAIL installer ran without /ps5-install.conf"; fail=1
else
    echo "ok   no installer without /ps5-install.conf"
fi

# psboot-ps5 load, before a reboot: the FAT's files, cmdline.txt's first line;
# without a FAT, nothing here to load.
mkdir -p "$W/efi/EFI/BOOT"
echo k > "$W/efi/bzImage"
echo '#### LoaderInfo: psboot-stub 0.1.0 ####' > "$W/efi/EFI/BOOT/BOOTX64.EFI"
# From an earlier layout: not the loader's any more.
echo old > "$W/efi/initrd.img"
printf 'a=1  b\r\nc\n' > "$W/efi/cmdline.txt"
load() { # [podman args]
    rm -f "$W/kexec.log"
    "$PODMAN" run --rm --platform linux/amd64 -e PSBOOT_KEXEC=/bin/kexec "$@" \
        -v "$W/initrd/bin/psboot:/bin/psboot-ps5:ro" -v "$W/kexec:/bin/kexec:ro" -v "$W:/out" \
        docker.io/library/alpine:3.25 /bin/psboot-ps5 load
}
load -v "$W/efi:/boot/efi:ro"
expect "load: the FAT's U-Boot, UKI and first line of arguments" \
    "^-l /boot/efi/bzImage --initrd=/boot/efi/EFI/BOOT/BOOTX64.EFI --command-line=a=1  b\$"
if grep -q '^-e' "$W/kexec.log"; then echo "FAIL load: kexec -e ran"; fail=1; fi
mkdir -p "$W/efi/psboot" && echo s > "$W/efi/psboot/uboot-shim"
load -v "$W/efi:/boot/efi:ro"
expect "load: psboot/uboot-shim before bzImage" \
    "^-l /boot/efi/psboot/uboot-shim --initrd=/boot/efi/EFI/BOOT/BOOTX64.EFI --command-line=a=1  b\$"
echo '#### LoaderInfo: systemd-boot 262.2 ####' > "$W/efi/EFI/BOOT/BOOTX64.EFI"
load -v "$W/efi:/boot/efi:ro"
if grep -q '^-l /boot/efi/' "$W/kexec.log" 2>/dev/null; then
    echo "FAIL load: started bootc's systemd-boot as the UKI"; fail=1
else
    echo "ok   load: bootc's systemd-boot is not psboot's UKI"
fi
rm -r "$W/efi/psboot" "$W/efi/EFI/BOOT/BOOTX64.EFI"
load -v "$W/efi:/boot/efi:ro"
if [ -e "$W/kexec.log" ]; then echo "FAIL load: initrd.img without a UKI was loaded"; fail=1; else echo "ok   load: initrd.img without a UKI is not loaded"; fi
load
if [ -e "$W/kexec.log" ]; then echo "FAIL load without a FAT: kexec ran"; fail=1; else echo "ok   load without a FAT: nothing loaded"; fi

exit "$fail"
