#!/bin/bash
# What the distributions' packages share, run in the kernel's tree:
#   ps5/build.sh compile <release>
#   ps5/build.sh image <root>             <root>/usr/lib/modules/<release>: vmlinuz, config, System.map and modules
#     DEPMOD=depmod: with modules.dep and so on, where installing the package does not make them
#   ps5/build.sh headers <root> <dir>     what modules are built with, in <root><dir>
set -euo pipefail
# Not the packaging's: they are for programs.
unset CFLAGS CXXFLAGS CPPFLAGS LDFLAGS MAKEFLAGS
# No + for a tree without its git tag.
export LOCALVERSION=

case "$1" in
compile)
    # Debian's and Ubuntu's security module, which ps5-linux-patches' .config has too.
    # shellcheck disable=SC1091
    case "$(. /etc/os-release && echo "$ID")" in
    debian | ubuntu) sed -i '/^CONFIG_LSM=/s/selinux/apparmor/' ps5/config ps5/os.config ;;
    esac
    cp ps5/config .config
    scripts/config --set-str LOCALVERSION "${2#"$(make -s kernelversion)"}"
    find ps5/firmware -name '*.base64' | while read -r f; do base64 -d "$f" > "${f%.base64}"; done
    make olddefconfig
    # olddefconfig drops options whose dependencies are missing.
    missing="$({ grep '^CONFIG_.*=' ps5/os.config; echo CONFIG_DEBUG_INFO_BTF=y; } | grep -vxFf .config || true)"
    [ -z "$missing" ] || { echo "dropped by olddefconfig:" >&2; echo "$missing" >&2; exit 1; }
    make -j"$(nproc)" KCFLAGS="$(sed -n 's/^# KCFLAGS=//p' ps5/os.config)" bzImage modules
    [ "$(cat include/config/kernel.release)" = "$2" ] || { echo "this is $(cat include/config/kernel.release)" >&2; exit 1; }
    ;;
image)
    release="$(cat include/config/kernel.release)"
    modules="$2/usr/lib/modules/$release"
    make -j"$(nproc)" INSTALL_MOD_PATH="$2/usr" INSTALL_MOD_STRIP=1 DEPMOD="${DEPMOD:-true}" modules_install
    rm -f "$modules/build"
    install -m 0644 "$(make -s image_name)" "$modules/vmlinuz"
    install -m 0644 .config "$modules/config"
    install -m 0644 System.map "$modules/System.map"
    # Kernels are installed beside each other, so each has its own name for it.
    install -D -m 0644 ps5/moal.conf "$2/usr/lib/modprobe.d/moal-$release.conf"
    ;;
headers)
    release="$(cat include/config/kernel.release)"
    make run-command KBUILD_RUN_COMMAND="\$(srctree)/scripts/package/install-extmod-build $2$3"
    # DKMS reads it, Linux's script leaves it out.
    install -m 0644 .config "$2$3/.config"
    mkdir -p "$2/usr/lib/modules/$release"
    [ -e "$2/usr/lib/modules/$release/build" ] || ln -s "$3" "$2/usr/lib/modules/$release/build"
    ;;
esac
