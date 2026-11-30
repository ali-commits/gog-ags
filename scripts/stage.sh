#!/bin/sh
# stage.sh <stage>: the source build's stage step. Copies the adapter and the assets, and
# fetches the pinned gogdl (hash-checked) into <stage>/tools.
set -eu
stage=$1
here=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$stage/bin" "$stage/assets"
install -m 755 "$here/target/release/ags-gog-adapter" "$stage/bin/ags-gog-adapter"
cp "$here/assets/icon.png" "$here/assets/logo.png" "$here/assets/badge.svg" "$stage/assets/"
"$here/scripts/fetch-tools.sh" "$here/tools.lock" "$stage/tools"
