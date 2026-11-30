#!/bin/sh
# In an Alpine container: stage-1, and optionally the installer (stage-1
# + stage1/installer + ps5-m2-install + network modules from $3), and
# ps5-m2-install itself next to it.
# Usage: mkinitramfs.sh <out.img> [<installer.img> <modules root>|none]
set -eu
# shellcheck disable=SC3040 # busybox ash has it
set -o pipefail

apk add --no-cache busybox-static cpio zstd >/dev/null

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
# From stdin: zstd quietly fails on a symlink given by name.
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

# ps5boot, static: musl and util-linux's libblkid.
apk add --no-cache cargo clang clang-libclang musl-dev util-linux-dev util-linux-static \
    libeconf-static pkgconf >/dev/null
# With --target, RUSTFLAGS leave out the build scripts: bindgen loads libclang.
# Alpine's libblkid reads its config with libeconf.
target="$(rustc -vV | sed -n 's/^host: //p')"
build() { # <manifest> <binary>
    CARGO_TARGET_DIR=/tmp/target RUSTFLAGS="-C target-feature=+crt-static -C link-arg=-Wl,-Bstatic -C link-arg=-leconf" \
        cargo build --quiet --release --locked --target "$target" --manifest-path "$1"
    if readelf -d "/tmp/target/$target/release/$2" | grep NEEDED; then
        echo "$2 is not static" >&2
        exit 1
    fi
}
build /src/ps5boot/Cargo.toml ps5boot
PS5BOOT="/tmp/target/$target/release/ps5boot"

R="$(mktemp -d)"
mkdir -p "$R/bin" "$R/lib" "$R/dev" "$R/proc" "$R/sys" "$R/mnt"
cp /bin/busybox.static "$R/bin/busybox"
install -m 0755 "$PS5BOOT" "$R/bin/ps5boot"
install -m 0755 /src/init "$R/init"
pack "$R" "$1"

[ -n "${2:-}" ] || exit 0

# Installer. busybox-extras: httpd for the progress page.
build /m2/Cargo.toml ps5-m2-install
apk add --no-cache e2fsprogs e2fsprogs-extra kmod \
    wpa_supplicant wireless-regdb busybox-extras linux-firmware-mediatek linux-firmware-amdgpu >/dev/null
for b in e2fsck tune2fs resize2fs wpa_supplicant busybox-extras; do
    p="$(command -v "$b")" || { echo "no $b" >&2; exit 1; }
    copy_bin "$R" "$p"
done
mkdir -p "$R/etc" "$R/usr/bin" "$R/installer/modules" "$R/tmp"
mkdir -p "$R/lib/firmware"
for f in /lib/firmware/regulatory.db* /usr/lib/firmware/regulatory.db*; do
    [ -e "$f" ] && cp -L "$f" "$R/lib/firmware/"
done
[ -e "$R/lib/firmware/regulatory.db" ] || { echo "no regulatory.db" >&2; exit 1; }
ln -s /proc/mounts "$R/etc/mtab"
for d in "$R/usr/bin" "$(dirname "$2")"; do
    install -m 0755 "/tmp/target/$target/release/ps5-m2-install" "$d/"
done
install -m 0755 /src/installer/run /src/installer/udhcpc "$R/installer/"

# Modules and firmware, uncompressed for busybox insmod, in load order.
: > "$R/installer/modules.list"
# insmod reads no modprobe.d.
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
        # "x.ko: deps": the last dependency loads first.
        line="$(grep -E "(^|/)$mod\.ko[^/:]*:" "$O/lib/modules/$kver/modules.dep")" ||
            { echo "no module $mod in $kver" >&2; exit 1; }
        echo "${line#*:}" | tr ' ' '\n' | sed '/^$/d' | sed -n '1!G;h;$p'
        echo "${line%%:*}"
    done | awk '!seen[$0]++' | while read -r ko; do
        name="$(basename "$ko" | sed 's/\.ko.*$//')"
        unpack "$M/$ko" > "$R/installer/modules/$name.ko"
        echo "$name" >> "$R/installer/modules.list"
        # Only firmware matching the module's pattern in the list.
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
