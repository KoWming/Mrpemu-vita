#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
MRP_ENV_TARGET=mrp-jit-probe-vita source "$ROOT/env.sh"
export VITASDK="${VITASDK:-$HOME/vitasdk}"
export PATH="$VITASDK/bin:$PATH"
cargo +nightly-2026-05-28 build --release --manifest-path "$ROOT/mrp-vita/jit-probe/Cargo.toml" --target armv7-sony-vita-newlibeabihf -Z build-std=std,panic_abort
# Building is separate from packaging to permit independent disassembly review.
