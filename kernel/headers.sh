#!/bin/bash
# Usage: headers.sh <kernel tree> <out>
# In the kernel-builder, once it has compiled <kernel tree>: <out>/linux-headers-<release>.deb, for building modules.
# As with Debian's own, DKMS builds for this kernel when it is installed.
set -euo pipefail

OUT="$2"
cd "$1"
KVER="$(cat include/config/kernel.release)"
P="$(mktemp -d)"
chmod 0755 "$P"
H="/usr/src/linux-headers-$KVER"

make -s run-command KBUILD_RUN_COMMAND="\$(srctree)/scripts/package/install-extmod-build $P$H"
# DKMS reads it, Linux's script leaves it out.
cp .config "$P$H/.config"
# The compiler of the kernel, also where another one is the default.
CC="gcc-$(gcc -dumpversion)"
sed -i "s/^\(CC[[:space:]]*= \$(CROSS_COMPILE)\)gcc$/\1$CC/" "$P$H/Makefile"
grep -q ")$CC$" "$P$H/Makefile" || { echo "$CC is not in the Makefile" >&2; exit 1; }
for f in Module.symvers .config include/config/auto.conf include/generated/autoconf.h scripts/mod/modpost; do
    [ -s "$P$H/$f" ] || { echo "no $f in the headers" >&2; exit 1; }
done
mkdir -p "$P/usr/lib/modules/$KVER" "$P/usr/share/doc/linux-headers-$KVER" "$P/DEBIAN"
ln -s "$H" "$P/usr/lib/modules/$KVER/build"
cp COPYING "$P/usr/share/doc/linux-headers-$KVER/copyright"
cat > "$P/DEBIAN/control" <<EOF
Package: linux-headers-$KVER
Version: $KVER-1
Architecture: amd64
Maintainer: psboot-ps5 <https://github.com/psboot-dev/psboot-ps5>
Section: kernel
Priority: optional
Depends: $CC, make, libc6, libelf1t64, libssl3t64
Installed-Size: $(du -sk "$P/usr" | cut -f1)
Description: Headers of the PS5 platform kernel $KVER
 To build modules for the kernel in psboot-ps5's kernel bundle.
EOF
cat > "$P/DEBIAN/postinst" <<EOF
#!/bin/sh
set -e
if [ "\$1" = configure ] && [ -d /etc/kernel/header_postinst.d ]; then
    run-parts --report --exit-on-error --arg="$KVER" /etc/kernel/header_postinst.d
fi
EOF
chmod 0755 "$P/DEBIAN/postinst"
mkdir -p "$OUT"
dpkg-deb --root-owner-group -Zxz -b "$P" "$OUT/linux-headers-$KVER.deb"
rm -rf "$P"
