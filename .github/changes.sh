#!/bin/bash
# Usage: .github/changes.sh <globs> [<skipped globs>]
# Whether a run has anything to test: run=false only for a pull request ($PR, of $GITHUB_REPOSITORY) none of whose
# files matches one of <globs>, files matching <skipped globs> (default *.md) not counted; run=true for every other
# event. Globs are separated by |. Written to $GITHUB_OUTPUT, else to stdout.
# psboot, psboot-ps5, psboot-asahi and images carry this file byte for byte (.github/shared.sha256): what differs
# between them goes in the arguments.
set -euo pipefail
globs="${1:?usage: $0 <globs> [<skipped globs>]}"
skipped="${2:-*.md}"
run=true
if [ "${GITHUB_EVENT_NAME:-}" = pull_request ]; then
    # On its own line: a failed listing fails the job, and no test is skipped for it.
    files="$(gh api "repos/$GITHUB_REPOSITORY/pulls/$PR/files" --paginate --jq '.[].filename')"
    run=false
    IFS='|' read -ra want <<<"$globs"
    IFS='|' read -ra skip <<<"$skipped"
    while read -r f; do
        for s in "${skip[@]}"; do
            # shellcheck disable=SC2053 # a glob
            if [[ $f == $s ]]; then continue 2; fi
        done
        for g in "${want[@]}"; do
            # shellcheck disable=SC2053 # a glob
            if [[ $f == $g ]]; then run=true; fi
        done
    done <<<"$files"
fi
echo "run=$run" >> "${GITHUB_OUTPUT:-/dev/stdout}"
