#!/bin/sh
# Usage: stage1/psboot-rev.sh <Cargo.lock>...
# Prints "<url> <rev>": the psboot repository and revision the lock files pin, one for all of them, else an error.
# A query on the URL (?rev=, ?branch=, while a psboot pull request is tried) is not part of it.
set -eu
pin=""
for f in "$@"; do
    p="$(sed -n 's|^source = "git+\(https://[^?#]*/psboot\)\(?[^#]*\)\{0,1\}#\([0-9a-f]\{40\}\)"$|\1 \3|p' "$f" | sort -u)"
    case "$p" in
        "") echo "$f pins no psboot revision" >&2; exit 1 ;;
        *"
"*) echo "$f pins more than one psboot revision: $(echo "$p" | paste -sd, -)" >&2; exit 1 ;;
    esac
    [ -z "$pin" ] || [ "$p" = "$pin" ] || { echo "$f pins psboot $p, not $pin" >&2; exit 1; }
    pin="$p"
done
[ -n "$pin" ] || { echo "usage: $0 <Cargo.lock>..." >&2; exit 1; }
echo "$pin"
