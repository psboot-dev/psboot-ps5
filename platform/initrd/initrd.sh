#!/bin/sh
# The bundle's files from the initramfs to /run, which the OS keeps: its modules (the initramfs uses them where
# they are), firmware (firmware_class.path=) and the files under run/.
set -e
r=/run/psboot-ps5
mkdir -p "$r/modules"
cp -a "/usr/lib/modules/$(uname -r)" "$r/modules/"
cp -a /usr/lib/psboot-ps5/firmware "$r/firmware"
cp -a /usr/lib/psboot-ps5/run/. /run/
