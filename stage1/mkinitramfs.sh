#!/bin/sh
# In Alpine: mkinitramfs.sh <out.img> <install.img>|"" <modules root>|none
# In /shim (build.sh's): psboot-build, psboot-stub.efi, psbootctl, psboot-https.so, psboot-live, psboot-files.psb,
# uboot-shim and psboot's LICENSES.
set -eu
# shellcheck disable=SC3040 # busybox ash has it
set -o pipefail

apk add --no-cache busybox-static zstd >/dev/null

# What stage-1 has of Alpine's packages, for LICENSES.
TAKEN="$(mktemp)"
took() { realpath "$1" >> "$TAKEN"; }
copy_bin() { # <root> <binary>...
    r="$1"
    shift
    for b in "$@"; do
        mkdir -p "$r$(dirname "$b")"
        cp -L "$b" "$r$b"
        took "$b"
        ldd "$b" | awk '$2 == "=>" { print $3 } $1 ~ /^\/lib\/ld-musl/ { print $1 }' |
            while read -r lib; do mkdir -p "$r$(dirname "$lib")" && cp -L "$lib" "$r$lib" && took "$lib"; done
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

# clang: ring, under rustls, has C in it.
apk add --no-cache cargo clang musl-dev rust-src >/dev/null
# With --target, RUSTFLAGS leave out the build scripts. Small, as psboot's build/rust.sh builds psboot: std built
# with it for size, no unwind tables (a panic aborts). Still PIE: Alpine's gcc links no static non-PIE Rust.
target="$(rustc -vV | sed -n 's/^host: //p')"
TARGET="${CARGO_TARGET_DIR:-/tmp/target}"
T="$TARGET/$target/release"
build() { # <binary> [<Cargo.toml>] [<features>] [<target dir>]
    d="${4:-$TARGET}"
    CARGO_TARGET_DIR="$d" RUSTC_BOOTSTRAP=1 \
        RUSTFLAGS="-C target-feature=+crt-static -C force-unwind-tables=no" \
        cargo build --quiet --release --locked --target "$target" --manifest-path "${2:-/src/Cargo.toml}" -p "$1" \
        --features "${3:-}" -Z build-std=std,panic_abort -Z build-std-features=optimize_for_size
    if readelf -d "$d/$target/release/$1" | grep NEEDED; then
        echo "$1 is not static" >&2
        exit 1
    fi
}
# For the tests: with the environment hooks release builds leave out, in test/ beside the images. Built apart from
# the release ones, which are shipped.
build_test() { # <binary>
    build "$1" /src/Cargo.toml test-hooks "$TARGET/test"
    install -D -m 0755 "$TARGET/test/$target/release/$1" "$TEST/$1"
}
TEST="$(dirname "$1")/test"
build psboot-ps5
PSBOOT_PS5="$(dirname "$1")/psboot-ps5"
install -m 0755 "$T/psboot-ps5" "$PSBOOT_PS5"
build_test psboot-ps5
# psboot's, for the rev Cargo.lock pins (build.sh's): it packs the initramfs.
PSBOOT_BUILD=/shim/psboot-build

# What goes in besides busybox, psboot-ps5 (/bin/psboot) and psboot's uefi set: U-Boot behind a bzImage header,
# with which psboot gives the OS UEFI (psboot.uefi=0: not), its keymaps, its https plugin, with which
# "Install from bootc" downloads, its live /init (the live set), which "Try without installing" boots an
# image stored on a USB drive with, and its files plugin, "Boot from file": the program alone, as the modules beside
# it are for psboot's own kernel.
FILES="$(mktemp -d)"
zstd -q -d -c /shim/psboot-files.psb | (cd "$FILES" && cpio -id usr/lib/psboot/plugins/files.so 2>/dev/null)
R="$(mktemp -d)"
mkdir -p "$R/modules"
pack() { # <root> <out>
    sets="$(mktemp -d)" o="$(mktemp -d)" tree="$(mktemp -d)"
    mkdir -p "$sets/base"
    : > "$sets/base/set"
    cp -a "$1" "$sets/base/files"
    PSBOOT_SETS_DIR="$sets" PSBOOT_INITRD_ONLY=1 PSBOOT_WITH=uefi,keymap,https,live,files PSBOOT_PLUGINS=uefi \
        PSBOOT_NAME=stage1 PSBOOT_BUSYBOX=/bin/busybox.static \
        UBOOT_SHIM=/shim/uboot-shim PSBOOT_HTTPS=/shim/psboot-https.so PSBOOT_LIVE=/shim/psboot-live \
        PSBOOT_FILES="$FILES/usr/lib/psboot/plugins/files.so" \
        "$PSBOOT_BUILD" "$PSBOOT_PS5" "$tree" "$o" | sed '/^base/d; /: 0 modules/d'
    mv "$o/stage1.initrd" "$2"
    rm -rf "$sets" "$o" "$tree"
    echo "$(basename "$2"): $(du -h "$2" | cut -f1)"
}

# Uncompressed for busybox insmod, in load order, into /modules/<list>.
: > "$R/modules/modprobe.conf"
if [ "${3:-none}" != none ]; then
    apk add --no-cache kmod linux-firmware-mediatek linux-firmware-amdgpu >/dev/null
    { cat /src/stage1/ps5-modprobe.conf; [ ! -d "$3/modprobe.d" ] || cat "$3"/modprobe.d/*.conf 2>/dev/null; } |
        sed -n 's/^options[[:space:]]\{1,\}//p' > "$R/modules/modprobe.conf"
    kver="$(ls "$3/lib/modules")"
    M="$3/lib/modules/$kver"
    O="$(mktemp -d)"
    depmod -b "$3" -o "$O" "$kver"
fi
add_modules() { # <list> <name in /modules>
    : > "$R/modules/$2"
    [ "${3:-none}" != none ] || return 0
    for mod in $(sed 's/#.*//' "$1" | awk '{ print $1 }'); do
        # "x.ko: deps": the last dependency loads first.
        line="$(grep -E "(^|/)$mod\.ko[^/:]*:" "$O/lib/modules/$kver/modules.dep")" ||
            { echo "no module $mod in $kver" >&2; exit 1; }
        echo "${line#*:}" | tr ' ' '\n' | sed '/^$/d' | sed -n '1!G;h;$p'
        echo "${line%%:*}"
    done | awk '!seen[$0]++' | while read -r ko; do
        name="$(basename "$ko" | sed 's/\.ko.*$//')"
        echo "$name" >> "$R/modules/$2"
        [ -e "$R/modules/$name.ko" ] && continue
        unpack "$M/$ko" > "$R/modules/$name.ko"
        pat="$(sed 's/#.*//' "$1" | awk -v m="$name" '$1 == m { print $2 }')"
        for fw in $(modinfo -F firmware "$R/modules/$name.ko"); do
            # shellcheck disable=SC2254 # a pattern
            case "$fw" in ${pat:-*}) ;; *) continue ;; esac
            for f in /lib/firmware/"$fw" /lib/firmware/"$fw".zst /lib/firmware/"$fw".xz \
                /usr/lib/firmware/"$fw" /usr/lib/firmware/"$fw".zst /usr/lib/firmware/"$fw".xz; do
                [ -e "$f" ] || continue
                mkdir -p "$R/lib/firmware/$(dirname "$fw")"
                unpack "$f" > "$R/lib/firmware/$fw"
                took "$f"
                echo "firmware: $fw"
                break
            done
        done
    done
    echo "$2: $(tr '\n' ' ' < "$R/modules/$2")"
}
add_modules /src/stage1/modules stage1.list "${3:-none}"
sed '/^amdgpu$/q' "$R/modules/stage1.list" > "$R/modules/gpu.list"
add_modules /src/stage1/modules.bt bt.list "${3:-none}"
add_modules /src/stage1/modules.net net.list "${3:-none}"
add_modules /src/stage1/modules.partition partition.list "${3:-none}"
# psboot's Wi-Fi runs it from /usr/sbin.
apk add --no-cache wpa_supplicant wireless-regdb >/dev/null
p="$(command -v wpa_supplicant)" || { echo "no wpa_supplicant" >&2; exit 1; }
copy_bin "$R" "$p"
[ -e "$R/usr/sbin/wpa_supplicant" ] || { mkdir -p "$R/usr/sbin" && ln -s "$p" "$R/usr/sbin/wpa_supplicant"; }
# psboot-build's init runs these when psboot ends, as its own wifi set has it.
mkdir -p "$R/usr/lib/psboot/exit"
echo 'killall wpa_supplicant 2>/dev/null' > "$R/usr/lib/psboot/exit/wifi"
mkdir -p "$R/lib/firmware"
for f in /lib/firmware/regulatory.db* /usr/lib/firmware/regulatory.db*; do
    [ -e "$f" ] && cp -L "$f" "$R/lib/firmware/" && took "$f"
done
[ -e "$R/lib/firmware/regulatory.db" ] || { echo "no regulatory.db" >&2; exit 1; }
# psboot.remote=1's SSH server, where psboot runs them, and its exit hook, as its remote set has them.
apk add --no-cache dropbear >/dev/null
for p in /usr/sbin/dropbear /usr/bin/dropbearkey; do
    [ -x "$p" ] || { echo "no $p" >&2; exit 1; }
    copy_bin "$R" "$p"
done
echo 'killall dropbear 2>/dev/null' > "$R/usr/lib/psboot/exit/remote"
# The installer, which psboot's "Install from bootc" runs too: ps5-install, mkfs.vfat for the FAT of a USB drive it
# partitions, mkfs.exfat for the data partition it adds when asked.
build ps5-install
apk add --no-cache dosfstools exfatprogs >/dev/null
for m in mkfs.vfat mkfs.exfat; do
    p="$(command -v "$m")" || { echo "no $m" >&2; exit 1; }
    copy_bin "$R" "$p"
done
install -D -m 0755 "$T/ps5-install" "$R/usr/bin/ps5-install"
# Where psbootctl setup finds a platform's installer in its psboot.efi (psboot's docs/contracts.md).
ln -s ../../bin/ps5-install "$R/usr/lib/psboot/psboot-install"
pack "$R" "$1"

# psboot.efi, which U-Boot starts, so the OS gets UEFI: the kernel and stage-1 on psboot-stub, with the version
# psbootctl update orders builds by. As psboot_core::version::version makes it, the version is <the pinned psboot's,
# a - as ~>+<PSBOOT_BUILD_ID>, which sorts after that release and before the next; without a build id the release alone,
# older than any build of it. .psbmach: psbootctl puts no psboot.efi for another machine over it.
if [ -n "${M:-}" ] && [ -e "$M/vmlinuz" ]; then
    id="$(cargo pkgid --quiet --locked --manifest-path /src/Cargo.toml -p psboot-core)"
    v=".psbver:$(echo "${id##*[#@]}" | sed 's/-/~/')${PSBOOT_BUILD_ID:++$PSBOOT_BUILD_ID}"
    "$PSBOOT_BUILD" uki /shim/psboot-stub.efi "$(dirname "$1")/psboot.efi" "$v" .psbmach:ps5 \
        ".initrd:@$1" ".linux:@$M/vmlinuz"
fi

# psboot's psbootctl, which an OS's update unit runs with this psboot.efi.
install -m 0755 /shim/psbootctl "$(dirname "$1")/"
# The module options, for an OS to take too.
install -m 0644 /src/stage1/ps5-modprobe.conf "$(dirname "$1")/"

# What psboot.efi and the programs beside it hold: a line each with its licence and source, the texts psboot's own
# LICENSES does not have, and that.
took /bin/busybox.static
{
    echo "What psboot-ps5's psboot.efi, ps5-install, psboot-ps5 and psbootctl hold, the licence of each and where its source is."
    echo
    echo "psboot-ps5: Apache-2.0; https://github.com/psboot-dev/psboot-ps5/tree/${COMMIT:-main}"
    sh /src/kernel/licenses.sh psboot.config
    # Alpine says custom of the firmware, whose texts are in licenses/.
    sort -u "$TAKEN" | sh /src/stage1/packages.sh |
        sed "s/^\\(linux-firmware-\\([a-z]*\\) [^:]*\\): custom;/\\1: its maker's (the text \\2 below);/"
    echo "Rust's core, alloc and std $(rustc -V | cut -d' ' -f2): MIT OR Apache-2.0; https://github.com/rust-lang/rust"
    # psboot's crates are in its LICENSES.
    cargo tree -q --locked --manifest-path /src/Cargo.toml -p psboot-ps5 -p ps5-install -e normal,no-proc-macro \
        --target "$target" --prefix none -f '{p}: {l}' | sed '/^$/d; / (/d' | LC_ALL=C sort -u |
        while read -r name v licence; do
            v="${v#v}" && v="${v%:}"
            echo "$name $v: $licence; https://crates.io/crates/$name/$v"
        done
    for f in /src/stage1/licenses/*; do printf '\n==> %s <==\n\n' "$(basename "$f" .txt)" && cat "$f"; done
    printf "\n==> psboot's LICENSES: its release's, which has the stub, U-Boot, psbootctl and the plugins used here <==\n\n"
    cat /shim/LICENSES
} > "$(dirname "$1")/LICENSES"

[ -n "${2:-}" ] || exit 0
# The installer's stage-1: with its modules.
install -m 0755 "$T/ps5-install" "$(dirname "$2")/"
build_test ps5-install
lists="$(mktemp)"
cat /src/stage1/modules.installer /src/stage1/modules.net > "$lists"
add_modules "$lists" installer.list "$3"
pack "$R" "$2"
