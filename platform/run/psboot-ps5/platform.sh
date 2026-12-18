#!/bin/sh
# The modules, firmware and the bundle's ps5-install labeled as the image's own (SELinux; a no-op without it), then
# the modules over the image's /usr/lib/modules, a directory of its read-only /usr.
r=/run/psboot-ps5
chcon -R --reference=/usr/lib/modules "$r/modules" 2>/dev/null || :
chcon -R --reference=/usr/lib/firmware "$r/firmware" 2>/dev/null || :
chcon --reference=/usr/bin/true "$r/ps5-install" 2>/dev/null || :
exec mount --bind "$r/modules" /usr/lib/modules
