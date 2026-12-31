#!/usr/bin/env bash
# Build the whole panel as one static binary with the dashboard inside.
#   build-release.sh <panel crate dir> [out file]
# The panel crate must depend on marzdash and merge marzdash::router(..) into its app.
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd)
panel=$(cd "${1:?usage: build-release.sh <panel crate dir> [out file]}" && pwd)
out=${2:-$panel/dist/marzlite}
target=x86_64-unknown-linux-gnu
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$panel/target}

# Shipped assets must be exactly the reviewed ones.
( cd "$here/assets" && sha256sum --quiet -c "$here/MANIFEST.sha256" )

name=$(sed -n '/^\[package\]/,/^\[/s/^name *= *"\(.*\)"/\1/p' "$panel/Cargo.toml")
( cd "$panel" && RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static" cargo build --release --target "$target" )
bin=$CARGO_TARGET_DIR/$target/release/$name

if readelf -l "$bin" | grep -q INTERP; then echo "not a static binary: $bin" >&2; exit 1; fi
# The index page's script name must be inside the binary.
js=$(grep -oE 'index\.[0-9a-f]{8}\.js' "$here/assets/index.html" | head -1)
grep -qaF "$js" "$bin" || { echo "dashboard is not embedded in $bin (is marzdash::router used?)" >&2; exit 1; }
mkdir -p "$(dirname "$out")"; cp "$bin" "$out"
echo "$out $(du -h "$out" | cut -f1) sha256=$(sha256sum "$out" | cut -c1-64)"
