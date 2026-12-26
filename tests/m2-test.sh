#!/bin/bash
# Usage: sudo tests/m2-test.sh <ps5-install> <kernel>
# kernel/patches/ps5-m2-plain.patch in QEMU, on SSDs ps5-install makes: what the kernel shows of each form of table, and
# that nothing written, discarded or zeroed at a plain one's two ends reaches PS5 OS's areas; then that ps5-install in
# there makes a new table plain. <kernel> is made if it is not there: a small Linux with the PS5's changes to the NVMe driver and the partition tables, without the rest of a
# PS5's, which no virtual machine has.
set -euo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
PS5="$(realpath "$1")" KERNEL="$(realpath -m "$2")"
W="$(mktemp -d /var/tmp/m2-test.XXXXXX)"
trap 'rm -rf "$W"' EXIT
START=$((65536 * 512)) TAIL=$((34224 * 512)) MIB=$((1 << 20)) SIZE=$((6 << 30))

if [ ! -f "$KERNEL" ]; then
    bash "$HERE/kernel/source.sh" "$W/k" >/dev/null
    cd "$W/k/linux"
    sed -i '/+= ps5\//d' drivers/Makefile arch/x86/platform/Makefile
    sed -i 's/#ifdef CONFIG_X86_PS5/#if 1/' drivers/nvme/host/*.[ch] block/partitions/efi.c include/linux/blkdev.h
    printf 'CONFIG_%s=y\n' 64BIT SMP PRINTK TTY SERIAL_8250 SERIAL_8250_CONSOLE BINFMT_ELF BINFMT_SCRIPT BLK_DEV_INITRD \
        PROC_FS SYSFS DEVTMPFS PCI PCI_MSI ACPI BLOCK BLK_DEV_NVME PARTITION_ADVANCED EFI_PARTITION > "$W/config"
    make -s tinyconfig
    scripts/kconfig/merge_config.sh -m .config "$W/config" >/dev/null
    make -s olddefconfig
    ! grep -vxFf .config "$W/config" || { echo "not in the kernel's configuration" >&2; exit 1; }
    make -s -j"$(nproc)" bzImage 2>"$W/make.log" || { tail -40 "$W/make.log" >&2; exit 1; }
    install -D arch/x86/boot/bzImage "$KERNEL"
    cd "$HERE"
fi

# PS5 OS's areas, with something in them.
areas() { { head -c $START "$1"; tail -c $TAIL "$1"; } | sha256sum; }
truncate -s $SIZE "$W/ps5.img"
head -c $START /dev/urandom | dd of="$W/ps5.img" conv=notrunc status=none
head -c $TAIL /dev/urandom | dd of="$W/ps5.img" bs=$MIB oflag=seek_bytes seek=$((SIZE - TAIL)) conv=notrunc status=none
cp --sparse=always "$W/ps5.img" "$W/none.img"
"$PS5" --disk "$W/ps5.img" init --yes
cp --sparse=always "$W/ps5.img" "$W/plain.img"
"$PS5" --disk "$W/plain.img" plain --yes
before="$(areas "$W/none.img")"

mkdir -p "$W/i/bin"
cp "$(command -v busybox)" "$W/i/bin/"
# util-linux's, which has -z.
blkdiscard="$(command -v blkdiscard)"
for f in "$blkdiscard" $(ldd "$blkdiscard" "$PS5" | grep -o '/[^ :]*\.so[^ :]*'); do install -D "$f" "$W/i$f"; done
cp "$PS5" "$W/i/bin/ps5-install"
cat > "$W/i/init" <<I
#!/bin/busybox sh
/bin/busybox mkdir -p /proc /sys /dev /b
/bin/busybox --install -s /b
export PATH=/b
mount -t proc p /proc; mount -t sysfs s /sys; mount -t devtmpfs d /dev
exec >/dev/ttyS0 2>&1
dmesg -n 1
for c in /sys/class/nvme/nvme*; do
    d="\$(ls "\$c" | grep -x 'nvme[0-9]*n[0-9]*')" name="\$(tr -d ' ' < "\$c/serial")"
    echo "M2 \$name plain=\$(cat /sys/block/\$d/ps5_plain) sectors=\$(cat /sys/block/\$d/size)\$(
        for p in /sys/block/\$d/\${d}p*; do [ ! -e "\$p" ] || echo -n " \$(cat "\$p/start")+\$(cat "\$p/size")"; done)"
    [ "\$name" != none ] || none=/dev/\$d
    [ "\$name" != plain ] || plain=/dev/\$d size=\$((\$(cat /sys/block/\$d/size) * 512))
done
if grep -q second /proc/cmdline; then poweroff -f; fi
/bin/ps5-install --disk \$none init --yes
tr '\\0' Z < /dev/zero | head -c $MIB > /z
dd if=/z of=\$plain bs=$MIB conv=notrunc,fsync
dd if=/z of=\$plain bs=512 seek=\$(((size - $MIB) / 512)) conv=notrunc,fsync
$blkdiscard -f -o 0 -l $((MIB / 2)) \$plain && $blkdiscard -f -o \$((size - $((MIB / 2)))) -l $((MIB / 2)) \$plain &&
    $blkdiscard -f -z -o 0 -l $((MIB / 4)) \$plain && $blkdiscard -f -z -o \$((size - $((MIB / 4)))) -l $((MIB / 4)) \$plain &&
    sync && echo "M2 done"
poweroff -f
I
chmod +x "$W/i/init"
(cd "$W/i" && find . -mindepth 1 | cpio -o -H newc -R 0:0 --quiet) > "$W/initrd.img"

accel=tcg
[ -w /dev/kvm ] && accel=kvm
drives=()
for d in none ps5 plain; do
    drives+=(-drive "file=$W/$d.img,if=none,id=$d,format=raw,discard=unmap" -device "nvme,drive=$d,serial=$d")
done
start() { # <argument>
    timeout 180 qemu-system-x86_64 -machine "q35,accel=$accel" -cpu max -m 512 -nographic -no-reboot -monitor none \
        -kernel "$KERNEL" -initrd "$W/initrd.img" -append "console=ttyS0 panic=-1 $1" "${drives[@]}" -serial "file:$W/log" || true
    sed -i 's/\r$//' "$W/log"
    grep '^M2' "$W/log" || true
}
start first
fail() { echo "::error::$1"; tail -60 "$W/log"; exit 1; }
check() { grep -qxE "M2 $1" "$W/log" || fail "$2"; }
all=$((SIZE / 512)) root="$((SIZE / 512 - 65536 - 34224))"
check "none plain=0 sectors=$all" "an SSD without a table is not shown whole"
check "ps5 plain=0 sectors=$all 67584\+[0-9]+ [0-9]+\+2097152" "the PS5's form is not read as before"
check "plain plain=1 sectors=$root 2048\+[0-9]+ [0-9]+\+2097152" "a plain SSD is not shown without PS5 OS's areas"
parts() { sed -n "s/^M2 $1 [^ ]* [^ ]* [0-9]*+\([0-9]*\) .*/\1/p" "$W/log"; }
[ "$(parts ps5)" = "$(parts plain)" ] || fail "the root's size differs between the two forms"
check "done" "the writes did not all work"
for d in none ps5 plain; do
    [ "$(areas "$W/$d.img")" = "$before" ] || fail "PS5 OS's areas changed on $d"
done
# Half a MiB zeroed at the very end, half written.
half() { head -c $((MIB / 2)) "$1"; }
want="$({ half /dev/zero; half /dev/zero | tr '\0' Z; } | sha256sum)"
at() { dd if="$W/plain.img" bs=$MIB iflag=skip_bytes skip="$1" count=1 status=none; }
[ "$(at $START | sha256sum)" = "$want" ] || fail "the plain SSD's first sectors are not after PS5 OS's"
want="$({ half /dev/zero | tr '\0' Z; half /dev/zero; } | sha256sum)"
[ "$(at $((SIZE - TAIL - MIB)) | sha256sum)" = "$want" ] || fail "the plain SSD's last sectors are not before PS5 OS's"
start second
check "none plain=1 sectors=$root 2048\+[0-9]+ [0-9]+\+2097152" "a new table is not plain after a restart"
[ "$(areas "$W/none.img")" = "$before" ] || fail "PS5 OS's areas changed with a new table"
echo "the M.2 patch keeps to its areas"
