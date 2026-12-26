#!/bin/bash
# Usage: kernel/packages/obs/setup.sh [project]
# With osc, signed in: the project on the Open Build Service that builds kernel/packages from the branch obs.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PROJECT="${1:-home:psboot:ps5}"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT

osc api /distributions | tr -d '\n' | awk '{ gsub("</distribution>", "&\n") } 1' > "$W/distributions"
field() { sed -n "s,.*<$1>\([^<]*\)</$1>.*,\1,p"; }
repositories=
for r in Debian_13 xUbuntu_26.04 Arch Fedora_45; do
    d="$(grep -m1 "<reponame>$r</reponame>" "$W/distributions" || true)"
    [ -n "$d" ] || { echo "the service has no $r; it has: $(field reponame < "$W/distributions" | sort | xargs)" >&2; continue; }
    # rebuild: only for new sources, not for each new compiler.
    repositories+="<repository name=\"$r\" rebuild=\"local\"><path project=\"$(field project <<<"$d")\" repository=\"$(field repository <<<"$d")\"/><arch>x86_64</arch></repository>"
done

# Not in that list.
repositories+='<repository name="AlmaLinux_10" rebuild="local"><path project="AlmaLinux:10" repository="standard"/><arch>x86_64</arch></repository>'

user="$(osc whois | cut -d: -f1)"
osc meta prj "$PROJECT" -F - <<E2
<project name="$PROJECT">
  <title>psboot: Linux for the PS5</title>
  <description>https://github.com/psboot-dev/psboot-ps5, kernel/packages</description>
  <person userid="$user" role="maintainer"/>
  $repositories
</project>
E2
for package in linux-ps5 linux-ps5-ogc; do
    osc meta pkg "$PROJECT" "$package" -F - <<E2
<package name="$package" project="$PROJECT"><title>$package</title><description/></package>
E2
    sed "s/@PACKAGE@/$package/" "$HERE/_service" > "$W/_service"
    osc api -X PUT -T "$HERE/_constraints" "/source/$PROJECT/$package/_constraints"
    osc api -X PUT -T "$W/_service" "/source/$PROJECT/$package/_service"
done
echo "https://build.opensuse.org/project/show/$PROJECT"
