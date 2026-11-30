#!/bin/sh
# test-package.sh <out>: a package tree for tests, with the fake gogdl in place of the pinned
# one. Tests also put tests/fixtures/bin (a fake curl over recorded GOG replies) first on PATH.
set -eu
out=$1
here=$(cd "$(dirname "$0")/.." && pwd)
cargo build --quiet --offline --manifest-path "$here/Cargo.toml"
mkdir -p "$out/bin" "$out/assets" "$out/tools"
install -m 755 "$here/target/debug/ags-gog-adapter" "$out/bin/ags-gog-adapter"
cp "$here/assets/icon.png" "$here/assets/logo.png" "$here/assets/badge.svg" "$out/assets/"
cp "$here/ags-extension.toml" "$out/"
install -m 755 "$here/tests/fixtures/tools/gogdl" "$out/tools/gogdl"
