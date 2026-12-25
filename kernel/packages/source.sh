#!/bin/bash
# Usage: [OGC=1] kernel/packages/source.sh <out>
# The platform kernel (kernel/os.config, with OGC=1 on Bazzite's) as source packages of the distributions, which build
# it with their own compiler and without a network: <out>/ has kernel.org's tarball, ps5.patch (the difference to
# kernel/source.sh's tree, with the onboard Wi-Fi's moal and ps5/), a .dsc for each Debian and Ubuntu, a PKGBUILD and
# a .spec. The Open Build Service takes them as they are (README). TARBALL=<file>: linux-<version>.tar.xz from there.
# The kernels are named as each distribution names its own (uname -r): 7.3.3+deb13+9-ps5, 7.3.3-9-ps5 on Ubuntu and
# Arch, 7.3.3-9.ps5.fc45.x86_64. The 9 counts the commits here that changed the kernel.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
K="$HERE/.."
OUT="$(mkdir -p "$1" && cd "$1" && pwd)"
W="$(mkdir -p "${KERNEL_WORK:-$K/../work/packages${OGC:+-ogc}}" && cd "${KERNEL_WORK:-$K/../work/packages${OGC:+-ogc}}" && pwd)"
L="$W/linux"
rm -rf "${OUT:?}"/*

inputs=("$HERE" ":(exclude)$HERE/obs" "$K"/{linux,ps5-linux-patches,ps5-linux-image}.rev "$K/source.sh" "$K/patches" "$K/os.config" ${OGC:+"$K/ogc"})
[ "$(git -C "$K" rev-parse --is-shallow-repository)" = false ] || { echo "a shallow clone cannot count commits" >&2; exit 1; }
N="$(git -C "$K" rev-list --count HEAD -- "${inputs[@]}")"
DATE="$(git -C "$K" log -1 --format=%ct -- "${inputs[@]}")"

"$K/source.sh" "$W"
read -r tag _ < "$K/linux.rev"
flavour= release="$N.ps5"
if [ -n "${OGC:-}" ]; then
    "$K/ogc/merge.sh" "$L"
    read -r ogc _ < "$K/ogc/ogc.rev"
    tag="${ogc%-*}" flavour=-ogc release="${ogc##*-}.$N.ps5"
    git -C "$L" fetch -q --depth 1 "${LINUX_REPO:-https://github.com/gregkh/linux.git}" "refs/tags/$tag:refs/tags/$tag"
fi
V="${tag#v}"
name="linux-ps5$flavour"
orig="${name}_$V.orig.tar.xz"

# moal and mlan, as the kernel-builder has them, in the tree.
git -C "$W" -c init.defaultBranch=main init -q mwifiex
read -r nxp commit < "$HERE/nxp-mwifiex.rev"
git -C "$W/mwifiex" fetch -q --depth 1 https://github.com/nxp-imx/mwifiex.git "$commit"
git -C "$W/mwifiex" -c advice.detachedHead=false checkout -qf FETCH_HEAD
git -C "$W" -c init.defaultBranch=main init -q ps5-linux-mwifiex
git -C "$W/ps5-linux-mwifiex" fetch -q --depth 1 https://github.com/ps5-linux/ps5-linux-mwifiex.git "$(cat "$HERE/ps5-linux-mwifiex.rev")"
git -C "$W/ps5-linux-mwifiex" -c advice.detachedHead=false checkout -qf FETCH_HEAD
builder="$W/ps5-linux-image/docker/kernel-builder/build.sh"
grep -q "^MWIFIEX_NXP_REF=$nxp$" "$builder" || { echo "the kernel-builder has another mwifiex than $nxp" >&2; exit 1; }
sed -n 's,.* apply "$PS5_MW/\(.*\)"$,\1,p' "$builder" > "$W/mwifiex.series"
[ -s "$W/mwifiex.series" ]
while read -r p; do git -C "$W/mwifiex" apply "$W/ps5-linux-mwifiex/$p"; done < "$W/mwifiex.series"
wifi="$L/drivers/net/wireless/ps5-iw620"
mkdir -p "$wifi" "$L/ps5"
cp -r "$W/mwifiex"/{LICENSE,Makefile,mlan,mlinux} "$wifi/"
# shellcheck disable=SC2016
sed -i 's,-I$(PWD)/mlan,-I$(src)/mlan,' "$wifi/Makefile"
echo 'obj-m += ps5-iw620/' >> "$L/drivers/net/wireless/Makefile"
sed -n "/moal.conf <<'MPCONF'/,/^MPCONF/{/MPCONF/d;p}" "$builder" > "$L/ps5/moal.conf"
[ -s "$L/ps5/moal.conf" ]

cp "$HERE/build.sh" "$L/ps5/"
{ if [ -n "$flavour" ]; then grep -v '^# KCFLAGS=' "$K/os.config"; cat "$K/ogc/ogc.config"; else cat "$K/os.config"; fi; } > "$L/ps5/os.config"
(cd "$L" && scripts/kconfig/merge_config.sh -m .config ps5/os.config >/dev/null && mv .config ps5/config)
# The firmware built in, as text, since patch(1) knows no other.
grep -q '^CONFIG_EXTRA_FIRMWARE_DIR="../ps5-linux-patches/firmware"$' "$L/ps5/config"
sed -i 's,^\(CONFIG_EXTRA_FIRMWARE_DIR=\).*,\1"ps5/firmware",' "$L/ps5/config"
for f in $(sed -n 's/^CONFIG_EXTRA_FIRMWARE="\(.*\)"$/\1/p' "$L/ps5/config"); do
    mkdir -p "$(dirname "$L/ps5/firmware/$f")"
    base64 "$W/patches/firmware/$f" > "$L/ps5/firmware/$f.base64"
done
cp "$W/patches/firmware/LICENSE.amdgpu" "$L/ps5/firmware/"

git -C "$L" add -A
git -C "$L" add -f ps5 drivers/net/wireless/ps5-iw620
git -C "$L" diff --cached --no-renames "$tag" > "$OUT/ps5.patch"
! grep -m1 -E '^(GIT binary patch|Binary files|new file mode 120000)' "$OUT/ps5.patch" || { echo "patch(1) cannot apply that" >&2; exit 1; }

if [ -n "${TARBALL:-}" ]; then cp "$TARBALL" "$OUT/$orig"; else
    curl -fsSL --retry 3 -o "$OUT/$orig" "https://cdn.kernel.org/pub/linux/kernel/v${V%%.*}.x/linux-$V.tar.xz"
fi
SUM="$(sha256sum < "$OUT/$orig" | cut -d' ' -f1)"
PATCHSUM="$(sha256sum < "$OUT/ps5.patch" | cut -d' ' -f1)"

fill() { # <uname -r> <package's version> <template>
    sed -e "s/@NAME@/$name/g; s/@FLAVOUR@/$flavour/g; s/@V@/$V/g; s/@N@/$N/g; s/@RELEASE@/$release/g" \
        -e "s/@KVER@/$1/g; s/@VERSION@/$2/g; s/@ORIG@/$orig/g; s/@SUM@/$SUM/g; s/@PATCHSUM@/$PATCHSUM/g; s/@MAJOR@/${V%%.*}/g" \
        -e "s/@DATE@/$(date -uRd "@$DATE")/g" "$3"
}
fill "$V-$N-ps5$flavour" "" "$HERE/PKGBUILD" > "$OUT/PKGBUILD"
fill "" "" "$HERE/kernel-ps5.spec" > "$OUT/$name.spec"

# The Open Build Service takes <package>-<repository>.dsc for a repository.
tar -xJf "$OUT/$orig" -C "$W"
ln -f "$OUT/$orig" "$W/$orig" 2>/dev/null || cp "$OUT/$orig" "$W/$orig"
while read -r repository version kver; do
    version="$V-$N$version" kver="$V$kver$N-ps5$flavour"
    d="$W/linux-$V/debian"
    rm -rf "$d"
    mkdir -p "$d/patches" "$d/source"
    cp "$OUT/ps5.patch" "$d/patches/"
    echo ps5.patch > "$d/patches/series"
    echo '3.0 (quilt)' > "$d/source/format"
    for f in changelog control rules; do fill "$kver" "$version" "$HERE/debian/$f" > "$d/$f"; done
    { cat "$L/COPYING"; echo; echo "ps5/firmware/amdgpu, built into the kernel:"; echo; cat "$L/ps5/firmware/LICENSE.amdgpu"; } > "$d/copyright"
    for s in preinst postinst prerm postrm; do
        fill "$kver" "$version" "$HERE/debian/image.script" | sed "s/@SCRIPT@/$s/g" > "$d/linux-image-$kver.$s"
    done
    fill "$kver" "$version" "$HERE/debian/headers.postinst" > "$d/linux-headers-$kver.postinst"
    chmod +x "$d/rules"
    (cd "$W" && SOURCE_DATE_EPOCH="$DATE" dpkg-source -b "linux-$V")
    mv "$W/${name}_$version.debian.tar.xz" "$OUT/"
    mv "$W/${name}_$version.dsc" "$OUT/$name-$repository.dsc"
done < "$HERE/debian/repositories"
rm -rf "$W/linux-$V" "${W:?}/$orig"
ls -l "$OUT"
