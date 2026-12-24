#!/bin/bash
# Usage: .github/bump-pr.sh head <repository URL>
#   The commit the repository's main is at, checked to be one (40 hex digits).
# Usage: .github/bump-pr.sh pr [--hand-commits leave|fail] <branch> <title> <body> <path>... [-- <workflow>...]
#   The paths as they are in the work tree, committed as github-actions[bot] on HEAD and force-pushed to <branch>;
#   <branch>'s pull request to main opened, or the open one given the new title and body; each <workflow> (a file in
#   .github/workflows) dispatched on <branch>, since pushes and pull requests made with the workflow's token start
#   none. Nothing is done when the paths are as in HEAD. When they are as on <branch> already, its commit is made again
#   only if it is the bot's and its open pull request is behind HEAD, or it never had a pull request. A last commit on
#   <branch> that is not github-actions[bot]'s is pushed over by other paths, unless --hand-commits says to leave the
#   branch (and succeed) or to fail.
#   BUMP_DRY_RUN=1 stops after the commit, before the push and the API calls.
# psboot, psboot-ps5, psboot-asahi and images carry this file byte for byte (.github/shared.sha256): what differs
# between them goes in the arguments.
set -euo pipefail
bot="41898282+github-actions[bot]@users.noreply.github.com"

usage() {
    sed -n 's/^# Usage: //p' "$0" >&2
    exit 2
}

head_of() {
    local refs c
    # On its own line: a failed ls-remote fails, with no empty pin made of it.
    refs="$(git ls-remote "$1" refs/heads/main)"
    c="${refs%%[[:space:]]*}"
    [[ $c =~ ^[0-9a-f]{40}$ ]] || { echo "::error::$1: not a commit: $c" >&2; exit 1; }
    echo "$c"
}

pr() {
    local hand=replace branch title body refs old="" by keep prs n w
    local paths=() workflows=()
    if [ "${1:-}" = --hand-commits ]; then
        hand="${2:-}"
        shift 2 || usage
    fi
    case $hand in replace | leave | fail) ;; *) usage ;; esac
    [ $# -ge 4 ] || usage
    branch="$1" title="$2" body="$3"
    shift 3
    while [ $# -gt 0 ] && [ "$1" != -- ]; do
        paths+=("$1")
        shift
    done
    [ $# -eq 0 ] || shift
    workflows=("$@")
    [ ${#paths[@]} -gt 0 ] || usage

    git add -- "${paths[@]}"
    if git diff --cached --quiet HEAD -- "${paths[@]}"; then
        echo "${paths[*]}: no change"
        return 0
    fi
    # Empty when the branch is absent; a failed ls-remote or fetch fails here.
    refs="$(git ls-remote origin "refs/heads/$branch")"
    if [ -n "$refs" ]; then
        git fetch -q origin "refs/heads/$branch"
        old="$(git rev-parse FETCH_HEAD)"
        by="$(git log -1 --format=%ae "$old")"
        if git diff --cached --quiet "$old" -- "${paths[@]}"; then
            keep=yes
            if [ "$by" = "$bot" ] && [ -z "${BUMP_DRY_RUN:-}" ]; then
                prs="$(gh api "repos/$GITHUB_REPOSITORY/pulls?head=$GITHUB_REPOSITORY_OWNER:$branch&state=all" \
                    --jq '.[] | "\(.state) \(.head.sha)"')"
                case $'\n'"$prs" in
                    *$'\n'"open "*) git merge-base --is-ancestor HEAD "$old" || keep="" ;;
                    # Closed by somebody: it stays closed.
                    *" $old"*) ;;
                    *) keep="" ;;
                esac
            fi
            if [ -n "$keep" ]; then
                echo "$branch already has this"
                return 0
            fi
        elif [ "$hand" != replace ] && [ "$by" != "$bot" ]; then
            if [ "$hand" = leave ]; then
                echo "::notice::$branch ends in a commit not made by this job: $title is not pushed over it"
                return 0
            fi
            echo "::error::$branch ends in a commit not made by this job: $title is not pushed over it"
            return 1
        fi
    fi
    git config user.name "github-actions[bot]"
    git config user.email "$bot"
    git commit -qm "$title" -- "${paths[@]}"
    if [ -n "${BUMP_DRY_RUN:-}" ]; then
        echo "dry run: $(git log -1 --format='%h %an <%ae>: %s') not pushed to $branch; workflows: ${workflows[*]}"
        return 0
    fi
    git push --force-with-lease="refs/heads/$branch:$old" origin "HEAD:refs/heads/$branch"
    n="$(gh api "repos/$GITHUB_REPOSITORY/pulls?head=$GITHUB_REPOSITORY_OWNER:$branch&state=open" --jq '.[0].number // empty')"
    if [ -z "$n" ]; then
        gh api "repos/$GITHUB_REPOSITORY/pulls" -f title="$title" -f head="$branch" -f base=main -f body="$body" --jq .html_url
    else
        gh api -X PATCH "repos/$GITHUB_REPOSITORY/pulls/$n" -f title="$title" -f body="$body" --jq .html_url
    fi
    for w in "${workflows[@]}"; do
        gh api -X POST "repos/$GITHUB_REPOSITORY/actions/workflows/$w/dispatches" -f ref="$branch"
    done
}

case "${1:-}" in
    head)
        [ $# -eq 2 ] || usage
        head_of "$2"
        ;;
    pr)
        shift
        pr "$@"
        ;;
    *) usage ;;
esac
