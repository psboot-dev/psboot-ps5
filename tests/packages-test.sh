#!/bin/bash
# Usage: tests/packages-test.sh build <kernel/packages/source.sh's output> <repository> <out>
#        tests/packages-test.sh dkms <packages>
# In a distribution's container, as root. build: its packages, as the Open Build Service makes them, the compiling
# without a network. dkms: does DKMS build a module that fits the kernel once the packages are installed?
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
. /etc/os-release
case "$ID" in debian | ubuntu) f=deb ;; arch) f=arch ;; *) f=rpm ;; esac
export DEBIAN_FRONTEND=noninteractive

install() {
    case $f in
    deb) apt-get update -qq && apt-get install -y -qq --no-install-recommends "$@" >/dev/null ;;
    arch) pacman -Syu --noconfirm --needed "$@" >/dev/null ;;
    rpm)
        if [ "$ID" != fedora ]; then
            dnf -y -q install epel-release dnf-plugins-core >/dev/null && dnf config-manager --set-enabled crb
        fi
        dnf -y -q install "$@" >/dev/null
        ;;
    esac
}

case "$1" in
build)
    src="$(realpath "$2")" out="$(realpath "$4")"
    B="$out/build"
    mkdir "$B"
    cd "$B"
    case $f in
    deb)
        install build-essential dpkg-dev util-linux
        dsc="$(echo "$src"/*-"$3".dsc)"
        apt-get build-dep -y -qq "$dsc" >/dev/null
        dpkg-source -x "$dsc" linux
        (cd linux && unshare -n dpkg-buildpackage -b -uc -us)
        mv ./*.deb "$out/"
        ;;
    arch)
        install base-devel util-linux
        cp "$src"/{PKGBUILD,ps5.patch,*.orig.tar.xz} .
        # shellcheck disable=SC1091,SC2154 # its makedepends
        (. ./PKGBUILD && install "${makedepends[@]}")
        useradd builder
        chown -R builder .
        unshare -n runuser -u builder -- env PKGEXT=.pkg.tar.zst makepkg
        mv ./*.pkg.tar.zst "$out/"
        ;;
    rpm)
        install rpm-build util-linux dnf-plugins-core
        dnf -y -q builddep "$src"/*.spec >/dev/null
        unshare -n rpmbuild -bb --define "_topdir $B" --define "_sourcedir $src" "$src"/*.spec
        mv RPMS/*/*.rpm "$out/"
        ;;
    esac
    du -sh "$B"
    rm -rf "$B"
    ls -l "$out"
    ;;
dkms)
    cp -r "$HERE/dkms" /usr/src/psboot-probe-1
    case $f in
    deb)
        # What makes the initramfs and the boot entry of a real system is run the same way.
        mkdir -p /etc/kernel/postinst.d
        printf '#!/bin/sh\necho "$1" > /run/hook\n' > /etc/kernel/postinst.d/zz-test
        chmod +x /etc/kernel/postinst.d/zz-test
        install dkms "$(realpath "$2")"/*.deb
        [ -s /run/hook ] || { echo "/etc/kernel/postinst.d was not run" >&2; exit 1; }
        ;;
    arch)
        install dkms
        pacman -U --noconfirm "$2"/*.pkg.tar.zst
        ;;
    rpm) install dkms "$2"/*.rpm ;;
    esac
    KVER="$(basename "$(dirname "$(find /usr/lib/modules/ -mindepth 2 -maxdepth 2 -name build -path '*ps5*')")")"
    [ "$f" != deb ] || grep -q '^CONFIG_LSM=.*apparmor' "/boot/config-$KVER" ||
        { echo "AppArmor is off in $KVER" >&2; exit 1; }
    dkms install psboot-probe/1 -k "$KVER" || { cat /var/lib/dkms/psboot-probe/1/build/make.log; exit 1; }
    module="$(find "/usr/lib/modules/$KVER" -name 'psboot_probe.ko*')"
    [ -n "$module" ] || { echo "DKMS built nothing for $KVER" >&2; exit 1; }
    # The same compiler options, preemption and so on as the kernel's own modules.
    echo "$module: $(modinfo -F vermagic "$module")"
    [ "$(modinfo -F vermagic "$module")" = "$(modinfo -k "$KVER" -F vermagic moal)" ]
    [[ $(modinfo -F vermagic "$module") = "$KVER "* ]]
    ;;
esac
