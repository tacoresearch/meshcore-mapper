#!/usr/bin/env bash
# Builds the browser UI (Rust -> WebAssembly) into webui/dist/, ready to be served as static files.
#
#   bash webui/build.sh            (from any directory)
#
# Needs: cargo with the wasm32-unknown-unknown target. Installs wasm-bindgen-cli (into CARGO_HOME)
# when it is missing or not exactly the version pinned in Cargo.lock. Respects CARGO_TARGET_DIR.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$HERE"
CRATE=meshcore_webui
TARGET_DIR="${CARGO_TARGET_DIR:-$HERE/target}"
DIST="$HERE/dist"

die() { echo "build.sh: $*" >&2; exit 1; }
command -v cargo >/dev/null || die "cargo not found on PATH"

# The wasm-bindgen CLI must be exactly the version of the wasm-bindgen crate in Cargo.lock.
WB_VERSION="$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/"/, "", $3); print $3; exit }' Cargo.lock)"
[ -n "$WB_VERSION" ] || die "could not read the wasm-bindgen version from Cargo.lock"
have_wb() { command -v wasm-bindgen >/dev/null && [ "$(wasm-bindgen --version | awk '{print $2}')" = "$WB_VERSION" ]; }
if ! have_wb; then
  echo "build.sh: installing wasm-bindgen-cli $WB_VERSION"
  cargo install wasm-bindgen-cli --version "$WB_VERSION" --locked
  CARGO_BIN="${CARGO_HOME:-$HOME/.cargo}/bin"
  export PATH="$CARGO_BIN:$PATH"
fi
have_wb || die "wasm-bindgen CLI $(wasm-bindgen --version 2>/dev/null || echo missing) does not match the crate version $WB_VERSION"

echo "build.sh: cargo build (release, wasm32)"
cargo build --release --locked --target wasm32-unknown-unknown
WASM="$TARGET_DIR/wasm32-unknown-unknown/release/$CRATE.wasm"
[ -f "$WASM" ] || die "missing $WASM"

rm -rf "$DIST"
mkdir -p "$DIST"
wasm-bindgen --target web --no-typescript --remove-name-section --remove-producers-section --out-dir "$DIST" "$WASM"

# Optional: shrink further with wasm-opt when it is installed (not required).
if command -v wasm-opt >/dev/null; then
  wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals \
    "$DIST/${CRATE}_bg.wasm" -o "$DIST/${CRATE}_bg.wasm.opt" && mv "$DIST/${CRATE}_bg.wasm.opt" "$DIST/${CRATE}_bg.wasm" \
    || echo "build.sh: wasm-opt failed; keeping the unoptimised wasm"
fi

cp "$HERE/index.html" "$HERE/app.css" "$DIST/"
cp -r "$HERE/vendor" "$DIST/vendor"

grep -q "Mesh reach" "$DIST/index.html" || die "dist/index.html is incomplete"
for f in "${CRATE}.js" "${CRATE}_bg.wasm" app.css vendor/maplibre-gl.mjs vendor/maplibre-gl-worker.mjs vendor/pmtiles.js vendor/basemaps.js; do
  [ -s "$DIST/$f" ] || die "dist/$f missing"
done
echo "build.sh: done -> $DIST ($(du -sh "$DIST" | cut -f1), wasm $(du -h "$DIST/${CRATE}_bg.wasm" | cut -f1))"
