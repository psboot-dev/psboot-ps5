#!/bin/sh
# In Alpine: the packages that own the files on stdin, a LICENSES line each: version, licence, and Alpine's recipe,
# which names the source and has the patches.
# Usage: packages.sh < <paths>
set -eu
DB=/lib/apk/db/installed
[ -e "$DB" ] || DB=/usr/lib/apk/db/installed
cat > /tmp/packages.paths
awk '
    NR == FNR { want[$0] = 1; next }
    /^$/ { done(); next }
    { k = substr($0, 1, 1); v = substr($0, 3) }
    k == "P" { name = v } k == "V" { version = v } k == "L" { licence = v } k == "o" { origin = v } k == "c" { commit = v }
    k == "F" { dir = v }
    k == "R" { f = "/" (dir == "" ? "" : dir "/") v; if (f in want) { mine = 1; delete want[f] } }
    function done() {
        if (mine) printf "%s %s: %s; https://gitlab.alpinelinux.org/alpine/aports/-/tree/%s, %s\n", name, version, licence, commit, origin
        mine = 0
    }
    END { done(); for (f in want) { print f ": no package has it" > "/dev/stderr"; bad = 1 } exit bad }
' /tmp/packages.paths "$DB" > /tmp/packages.lines
sort /tmp/packages.lines
