#!/bin/bash
# Usage: kernel/obs.sh <repository> <package> <out>
# In the container of a distribution, as root: the kernel of the Open Build Service's home:psboot:ps5, as that
# distribution's package manager takes it from <repository> (Debian_13, ...), its signature by kernel/obs.asc checked.
# <package>: linux-ps5 or linux-ps5-ogc. <out>/lib/modules/<release>/ and <out>/lib/modprobe.d are as kernel/build.sh's;
# <out>/lib/LICENSES is the kernel's lines of the bundle's.
set -euo pipefail

KEY="$(cd "$(dirname "$0")" && pwd)/obs.asc"
URL="${OBS_URL:-https://download.opensuse.org/repositories/home:/psboot:/ps5}/$1"
FLAVOUR="${2#linux-ps5}"
OUT="$(mkdir -p "$3" && cd "$3" && pwd)"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
mkdir "$W/packages" "$W/root"
# apt and pacman download as a user of their own.
chmod 0755 "$W"
chmod 0777 "$W/packages"
. /etc/os-release

case "$ID" in
debian | ubuntu)
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends ca-certificates >/dev/null
    install -m 0644 "$KEY" /etc/apt/keyrings/psboot-ps5.asc
    echo "deb [signed-by=/etc/apt/keyrings/psboot-ps5.asc] $URL/ ./" > /etc/apt/sources.list.d/psboot-ps5.list
    apt-get update -qq --error-on=any
    image="$(apt-cache depends "linux-image-ps5$FLAVOUR" | sed -n 's/^ *Depends: //p')"
    (cd "$W/packages" && apt-get download -qq "$image")
    dpkg-deb -x "$W"/packages/*.deb "$W/root"
    release="${image#linux-image-}"
    for f in vmlinuz config; do mv "$W/root/boot/$f-$release" "$W/root/usr/lib/modules/$release/$f"; done
    ;;
arch)
    pacman-key --init >/dev/null
    pacman-key --add "$KEY"
    pacman-key --lsign-key "$(gpg --show-keys --with-colons "$KEY" | sed -n '/^fpr/{s/^fpr:*//;s/:*$//;p;q}')"
    printf '[home_psboot_ps5_%s]\nSigLevel = Required\nServer = %s/$arch\n' "$1" "$URL" >> /etc/pacman.conf
    pacman -Sywdd --noconfirm --cachedir "$W/packages" "$2"
    bsdtar -xf "$W"/packages/*.pkg.tar.zst -C "$W/root"
    ;;
*)
    dnf -y -q install cpio dnf-plugins-core >/dev/null
    # The key signs the list, which has the packages' digests.
    printf '[psboot-ps5]\nname=psboot-ps5\nbaseurl=%s\ngpgkey=file://%s\ngpgcheck=1\nrepo_gpgcheck=1\n' "$URL" "$KEY" \
        > /etc/yum.repos.d/psboot-ps5.repo
    dnf -y -q download --destdir "$W/packages" --arch x86_64 "kernel-ps5$FLAVOUR"
    (cd "$W/root" && rpm2cpio "$W"/packages/*.rpm | cpio -idm --quiet)
    ;;
esac

release="$(ls "$W/root/usr/lib/modules")"
rm -rf "$OUT/lib"
mkdir -p "$OUT/lib/modprobe.d"
cp -a "$W/root/usr/lib/modules" "$OUT/lib/"
cp "$W/root/usr/lib/modprobe.d/moal-$release.conf" "$OUT/lib/modprobe.d/moal.conf"
cat > "$OUT/lib/LICENSES" <<E2
Linux $release, with ps5-linux-patches, mwifiex and AMD's VCN firmware (the text amdgpu below): GPL-2.0-only but for the firmware; compiled and its source kept at https://build.opensuse.org/package/show/home:psboot:ps5/$2
E2
grep -qx CONFIG_X86_PS5=y "$OUT/lib/modules/$release/config"
[ -s "$OUT/lib/modules/$release/vmlinuz" ]
echo "$release"
