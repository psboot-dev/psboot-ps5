#!/bin/sh
# Runs inside an x86_64 Alpine container. Writes the stage-1 initramfs,
# and with a second path the installer initramfs: the same plus
# stage1/installer, what it runs (build/m2/ps5-m2-install at /m2) and
# the modules for the network, from $3/lib/modules/<kver>.
# Usage: mkinitramfs.sh <out.img> [<installer.img> <root of lib/modules/<kver>>|none]
set -eu
# shellcheck disable=SC3040 # busybox ash has it
set -o pipefail

apk add --no-cache busybox-static kexec-tools cpio zstd >/dev/null

# Copies binaries and the musl libraries they need, at their own paths.
copy_bin() { # <root> <binary>...
    r="$1"
    shift
    for b in "$@"; do
        mkdir -p "$r$(dirname "$b")"
        cp -L "$b" "$r$b"
        ldd "$b" | awk '$2 == "=>" { print $3 } $1 ~ /^\/lib\/ld-musl/ { print $1 }' |
            while read -r lib; do mkdir -p "$r$(dirname "$lib")" && cp -L "$lib" "$r$lib"; done
    done
}
# A file, decompressed. From stdin: zstd skips symlinks given by name,
# and linux-firmware links identical blobs (exit 1, quietly with -q).
# shellcheck disable=SC2094 # reads $1, writes stdout
unpack() { # <file>
    case "$1" in
        *.zst) zstd -q -d -c ;;
        *.xz) xz -d -c ;;
        *) cat ;;
    esac < "$1"
}
pack() { # <root> <out>
    (cd "$1" && find . | sort | cpio -o -H newc -R 0:0 --quiet) | zstd -q -19 -o "$2" -f
    echo "$(basename "$2"): $(du -h "$2" | cut -f1)"
}

R="$(mktemp -d)"
mkdir -p "$R/bin" "$R/lib" "$R/dev" "$R/proc" "$R/sys" "$R/mnt"
cp /bin/busybox.static "$R/bin/busybox"
copy_bin "$R" "$(command -v kexec)"
install -m 0755 /src/init "$R/init"
pack "$R" "$1"

[ -n "${2:-}" ] || exit 0

# The installer. ps5-m2-install needs bash, curl (with the CA list),
# zstd and e2fsprogs; Wi-Fi needs wpa_supplicant, the regulatory
# database and the firmware of the modules; the progress page busybox's
# httpd, which only busybox-extras has; busybox has the rest.
apk add --no-cache bash curl e2fsprogs e2fsprogs-extra lsblk findmnt ca-certificates-bundle kmod \
    wpa_supplicant wireless-regdb busybox-extras linux-firmware-mediatek linux-firmware-amdgpu >/dev/null
for b in bash curl zstd e2fsck tune2fs resize2fs lsblk findmnt wpa_supplicant busybox-extras; do
    p="$(command -v "$b")" || { echo "no $b" >&2; exit 1; }
    copy_bin "$R" "$p"
done
mkdir -p "$R/etc/ssl/certs" "$R/usr/bin" "$R/installer/modules" "$R/tmp"
cp /etc/ssl/certs/ca-certificates.crt "$R/etc/ssl/certs/"
# The wireless regulatory database, which cfg80211 loads as firmware.
mkdir -p "$R/lib/firmware"
for f in /lib/firmware/regulatory.db* /usr/lib/firmware/regulatory.db*; do
    [ -e "$f" ] && cp -L "$f" "$R/lib/firmware/"
done
[ -e "$R/lib/firmware/regulatory.db" ] || { echo "no regulatory.db" >&2; exit 1; }
ln -s /proc/mounts "$R/etc/mtab"
install -m 0755 /m2/ps5-m2-install "$R/usr/bin/ps5-m2-install"
install -m 0755 /src/installer/run /src/installer/udhcpc "$R/installer/"

# Modules, uncompressed for busybox insmod, in load order, and their
# firmware, uncompressed too. modules.list names them one per line.
# The module tree is read-only here, so depmod writes its modules.dep
# elsewhere.
: > "$R/installer/modules.list"
# "options <module> <args>" lines of the kernel package's modprobe.d, as
# "<module> <args>": insmod reads no modprobe.d.
: > "$R/installer/modprobe.conf"
if [ -d "${3:-}/modprobe.d" ]; then
    cat "$3"/modprobe.d/*.conf 2>/dev/null |
        sed -n 's/^options[[:space:]]\{1,\}//p' > "$R/installer/modprobe.conf"
fi
if [ "$3" != none ]; then
    kver="$(ls "$3/lib/modules")"
    M="$3/lib/modules/$kver"
    O="$(mktemp -d)"
    depmod -b "$3" -o "$O" "$kver"
    for mod in $(sed 's/#.*//' /src/installer/modules | awk '{ print $1 }'); do
        # "kernel/.../mts.ko.zst: dep1 dep2": depmod lists the
        # dependencies so that the last one loads first.
        line="$(grep -E "(^|/)$mod\.ko[^/:]*:" "$O/lib/modules/$kver/modules.dep")" ||
            { echo "no module $mod in $kver" >&2; exit 1; }
        echo "${line#*:}" | tr ' ' '\n' | sed '/^$/d' | sed -n '1!G;h;$p'
        echo "${line%%:*}"
    done | awk '!seen[$0]++' | while read -r ko; do
        name="$(basename "$ko" | sed 's/\.ko.*$//')"
        unpack "$M/$ko" > "$R/installer/modules/$name.ko"
        echo "$name" >> "$R/installer/modules.list"
        # The firmware it asks for, where linux-firmware has it; only
        # what matches the module's pattern in the list, if it has one.
        pat="$(sed 's/#.*//' /src/installer/modules | awk -v m="$name" '$1 == m { print $2 }')"
        for fw in $(modinfo -F firmware "$R/installer/modules/$name.ko"); do
            # shellcheck disable=SC2254 # a pattern
            case "$fw" in ${pat:-*}) ;; *) continue ;; esac
            for f in /lib/firmware/"$fw" /lib/firmware/"$fw".zst /lib/firmware/"$fw".xz \
                /usr/lib/firmware/"$fw" /usr/lib/firmware/"$fw".zst /usr/lib/firmware/"$fw".xz; do
                [ -e "$f" ] || continue
                mkdir -p "$R/lib/firmware/$(dirname "$fw")"
                unpack "$f" > "$R/lib/firmware/$fw"
                echo "firmware: $fw"
                break
            done
        done
    done
    echo "installer modules: $(tr '\n' ' ' < "$R/installer/modules.list")"
fi
pack "$R" "$2"
