#!/usr/bin/env bash
# Assemble a symbolized (name-section-preserving) Seattle web bundle and run it
# headless to capture the wasm panic backtrace. The bundle is NOT the shipped
# one: wasm-opt is skipped so the name section survives symbolization.
set -euo pipefail
cd "$(dirname "$0")/.."   # viewer/
VIEWER=$PWD
SYM_WASM="$VIEWER/target/sym/wasm32-unknown-unknown/wasm-sym/manhattan-viewer.wasm"
OUT="$VIEWER/web/sym"
LOG=${1:-/tmp/opencode/seattle-panic.log}
TIMEOUT=${2:-300}

[ -f "$SYM_WASM" ] || { echo "missing symbolized wasm: $SYM_WASM" >&2; exit 1; }

rm -rf "$OUT" "$LOG"
mkdir -p "$OUT"
echo "wasm-bindgen $(du -h "$SYM_WASM" | cut -f1) -> $OUT"
wasm-bindgen --target web --out-dir "$OUT" --out-name seattle "$SYM_WASM"
cp web/index.html web/style.css web/favicon.svg "$OUT/"
ln -s ../dist/assets "$OUT/assets"
ln -s ../dist/datasets "$OUT/datasets"

python3 -m http.server 8765 --bind 127.0.0.1 --directory "$OUT" >/tmp/opencode/seattle-sym-http.log 2>&1 &
HTTP_PID=$!
PROFILE=$(mktemp -d /tmp/opencode/chrome-sym.XXXXXX)
chromium --headless=new --no-sandbox --disable-dev-shm-usage \
  --enable-unsafe-swiftshader --use-angle=swiftshader --use-gl=angle \
  --window-size=1440,900 --remote-debugging-port=9222 \
  --user-data-dir="$PROFILE" about:blank >/tmp/opencode/seattle-chromium.log 2>&1 &
CHROME_PID=$!
cleanup() {
  kill "$CHROME_PID" "$HTTP_PID" 2>/dev/null || true
  wait "$CHROME_PID" "$HTTP_PID" 2>/dev/null || true
  rm -rf "$PROFILE"
}
trap cleanup EXIT

node scripts/cdp_capture.mjs http://127.0.0.1:8765/ "$LOG" "$TIMEOUT"
