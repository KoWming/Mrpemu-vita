#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
# Reuse the preserved host-test cache; explicit environment overrides win.
MRP_ENV_TARGET=mrp-vita-check-target source "$ROOT/env.sh"
cargo test --manifest-path "$ROOT/mrp-vita/Cargo.toml" --features skymrp
cargo test --manifest-path "$ROOT/skymrp-emu/Cargo.toml" --no-default-features --features embedded --lib
cargo test --manifest-path "$ROOT/skymrp-emu/Cargo.toml" --no-default-features --features embedded,lua --lib
cargo test --manifest-path "$ROOT/skymrp-emu/Cargo.toml" --no-default-features --features embedded,lua --test lua_sprite --test lua_tile
cargo test --manifest-path "$ROOT/skymrp-emu/Cargo.toml" -p lunify --features integration
cargo test --manifest-path "$ROOT/mrp-vita/bridge/Cargo.toml"
(cd "$ROOT/mrp-vita/ui" && bun test tests)
paging_test="${CARGO_TARGET_DIR}/vita-font-paging-tests"
mkdir -p "$CARGO_TARGET_DIR"
rustc --edition=2021 --test "$ROOT/pocketjs/hosts/vita/src/font_paging.rs" -o "$paging_test"
"$paging_test"
# An executable (not Rust's unwind test runner) proves normal stop under abort.
CARGO_TARGET_DIR="${CARGO_TARGET_DIR}-abort" RUSTFLAGS="-C panic=abort" \
  cargo run --manifest-path "$ROOT/skymrp-emu/Cargo.toml" --no-default-features \
  --features embedded --example hosted_abort_probe
CARGO_TARGET_DIR="${CARGO_TARGET_DIR}-abort" RUSTFLAGS="-C panic=abort" \
  cargo run --manifest-path "$ROOT/skymrp-emu/Cargo.toml" --no-default-features \
  --features embedded,lua --example hosted_lua_abort_probe
