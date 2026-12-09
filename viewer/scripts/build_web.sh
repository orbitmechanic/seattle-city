#!/usr/bin/env bash
# Build the Seattle viewer for the web (wasm32 + WebGL2) into viewer/web/dist.
#
#   ./scripts/build_web.sh
#
# Native keeps the photographic BC7 path (default `photo-textures` feature);
# the web build runs --no-default-features so the C++ KTX2 decoder
# (basis-universal-sys, no wasm32 target) is not compiled, and the app uses the
# generated atlas path instead. `webgl2` is required: it compiles the browser
# backend. The gate at the end checks the source, the asset paths and the
# dependency pin.
set -euo pipefail

cd "$(dirname "$0")/.."
OUT=web/dist
PROFILE=wasm-release

cargo build --profile "$PROFILE" --target wasm32-unknown-unknown \
  --no-default-features --features webgl2

WASM="target/wasm32-unknown-unknown/$PROFILE/manhattan-viewer.wasm"
wasm-bindgen --target web --out-dir "$OUT" --out-name seattle "$WASM"
wasm-opt -Oz -o "$OUT/seattle_bg.wasm" "$OUT/seattle_bg.wasm"

# The page and its styles/favicon.
cp web/index.html web/style.css web/favicon.svg "$OUT/"

# Assets the page preloads and the app requests. Native-only GLBs and source
# models stay out: the web city renders from the fetched CityPack and the tree
# dataset, and the 97 MB Manhattan GLBs are gated off on wasm.
mkdir -p "$OUT/assets"
for dir in shaders sounds textures landmarks styles terrain horizon; do
  rm -rf "$OUT/assets/$dir"
  cp -r "assets/$dir" "$OUT/assets/$dir"
done
mkdir -p "$OUT/assets/datasets" "$OUT/assets/models" "$OUT/datasets/seattle"
cp assets/datasets/seattle.citypack assets/datasets/seattle_trees.bin \
  assets/datasets/seattle_canopy.bin "$OUT/assets/datasets/"
cp assets/models/building_perimeters.json assets/models/facade_catalog.json \
  assets/models/intersections.json assets/models/signage_catalog.json \
  assets/models/street_centrelines.json assets/models/space_needle_low.glb \
  "$OUT/assets/models/"
cp datasets/seattle/s2_report.json "$OUT/datasets/seattle/"

./scripts/web_gate.sh "$OUT/seattle_bg.wasm" .

echo "web bundle: $(du -sh "$OUT" | cut -f1) in $OUT"
