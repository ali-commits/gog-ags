#!/bin/sh
# fetch-tools.sh <lock file> <out dir>: downloads each tool for this machine's arch from the
# lock file, checks its SHA-256 and installs it as <out dir>/<tool>. A mismatch is refused and
# nothing is installed.
set -eu
lock=$1
out=$2
arch=$(uname -m)
mkdir -p "$out"
found=0
while read -r tool tarch url sum; do
    case $tool in ''|'#'*) continue ;; esac
    [ "$tarch" = "$arch" ] || continue
    found=1
    tmp=$(mktemp "$out/.fetch.XXXXXX")
    if ! curl --fail --silent --show-error --location --proto '=https,file' --output "$tmp" "$url"; then
        rm -f "$tmp"
        echo "fetch-tools: could not download $tool" >&2
        exit 1
    fi
    got=$(sha256sum "$tmp" | cut -d' ' -f1)
    if [ "$got" != "$sum" ]; then
        rm -f "$tmp"
        echo "fetch-tools: $tool does not match its pinned SHA-256" >&2
        exit 1
    fi
    chmod 755 "$tmp"
    mv "$tmp" "$out/$tool"
done < "$lock"
if [ "$found" = 0 ]; then
    echo "fetch-tools: no tools pinned for $arch" >&2
    exit 1
fi
