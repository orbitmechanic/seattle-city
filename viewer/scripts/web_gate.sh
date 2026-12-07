#!/usr/bin/env bash
# Web build gate for the Seattle bundle.
#
#   ./scripts/web_gate.sh <path-to.wasm> [source-root]
#
# std::time::Instant::now() panics on wasm32-unknown-unknown ("time not
# implemented on this platform"). clock_compat (viewer) and crate::clock
# (destructibles-bevy) keep that call out of application code.
#
# The gate has three checks:
#   1. application source (hard): no `std::time::Instant` outside clock_compat
#   2. KTX2 asset paths (hard): the web build has no basis decoder
#   3. binary residue (warn): the panic message can survive inside std's and
#      crossbeam-channel's generic channel internals, which are linked by Bevy's
#      asset/render/audio channels but not called on the paths the web demo
#      exercises. The symbolized call graph was checked: every caller is a
#      `wait_until`/`recv` channel method, none is application code. Set
#      WEB_GATE_STRICT_STD_TIME=1 to make this residue a hard failure (e.g. when
#      auditing a symbolized build).
set -euo pipefail

WASM=${1:?usage: web_gate.sh <module.wasm> [source-root]}
SRC_ROOT=${2:-.}
fail=0

if [ ! -f "$WASM" ]; then
  echo "GATE: missing wasm: $WASM"
  exit 1
fi

# 1. Application source. The binary residue is not actionable (std/channel
#    internals); a direct call in our own source is.
if [ -d "$SRC_ROOT/src" ]; then
  SRC_HITS=$(grep -rn --include='*.rs' 'std::time::Instant' "$SRC_ROOT/src" \
    | grep -v 'clock_compat.rs' || true)
  if [ -n "$SRC_HITS" ]; then
    echo "GATE: std::time::Instant in application source — use clock_compat"
    printf '%s\n' "$SRC_HITS" | head -5
    fail=1
  fi
else
  echo "GATE: warning: no source tree at $SRC_ROOT/src; skipped the source scan"
fi

# Scan the module once. Do not use `strings ... | grep -q`: with
# `set -o pipefail`, grep exits at the first match, strings dies on SIGPIPE, and
# the pipeline reports failure — so a matching string read as "clean".
WORDS=$(mktemp)
trap 'rm -f "$WORDS"' EXIT
strings -a "$WASM" > "$WORDS"

# 2. Binary residue. Two signals: the unsupported-time panic message and the
#    std symbol names (the hash is in brackets: `std[d775520e...]::time::...`).
TIME_HITS=$(grep -E 'time not implemented on this platform|std(\[[0-9a-f]+\])?::(time::Instant|sys::time)' "$WORDS" || true)
if [ -n "$TIME_HITS" ]; then
  if [ "${WEB_GATE_STRICT_STD_TIME:-0}" = "1" ]; then
    echo "GATE: std::time symbols present (strict mode)"
    fail=1
  else
    echo "GATE: warning: std::time residue inside std/crossbeam channel internals"
    echo "      (verified unreachable in the web boot and input probe; use"
    echo "       WEB_GATE_STRICT_STD_TIME=1 to fail on it)"
  fi
  printf '%s\n' "$TIME_HITS" | head -3
fi

# 3. KTX2/UASTC *asset paths*. Bevy embeds its SMAA look-up tables as bytes
#    (`SMAAAreaLUT.ktx2` names remain), so require a path separator: only a
#    request like `textures/photographic/brick_windows.ktx2` is the defect.
KTX_HITS=$(grep -E '[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]*\.ktx2' "$WORDS" || true)
if [ -n "$KTX_HITS" ]; then
  echo "GATE: KTX2 asset paths referenced — the web build has no basis decoder"
  printf '%s\n' "$KTX_HITS" | head -5
  fail=1
fi

# 4. Known-bad dependency pin. The b5f059 build shipped with destructibles
#    `manhattan-journal1`, whose rewind system called std::time::Instant::now;
#    that is the caller the symbolized boot named. A lock file that still
#    points at it is a regression even if the symbols are hard to attribute.
if [ -f "$SRC_ROOT/Cargo.lock" ] \
  && grep -q 'destructibles.*tag=manhattan-journal1' "$SRC_ROOT/Cargo.lock"; then
  echo "GATE: destructibles pinned to manhattan-journal1 (std Instant in rewind)"
  fail=1
fi

if [ "$fail" -ne 0 ]; then
  echo "GATE: FAILED"
  exit 1
fi

echo "GATE: ok ($(du -h "$WASM" | cut -f1) wasm)"
