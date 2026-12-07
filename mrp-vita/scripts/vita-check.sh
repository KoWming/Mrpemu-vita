#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
MRP_ENV_TARGET=mrp-vita-native-target source "$ROOT/env.sh"
if [[ -z "${VITASDK:-}" ]]; then
  for cand in "/usr/local/vitasdk" "$HOME/vitasdk" "/vol1/@appdata/deepseek.harness/home/vitasdk"; do
    if [[ -x "$cand/bin/arm-vita-eabi-gcc" ]]; then
      export VITASDK="$cand"
      break
    fi
  done
fi
export VITASDK="${VITASDK:-$HOME/vitasdk}"
[[ -x "$VITASDK/bin/arm-vita-eabi-gcc" ]] || { echo 'VitaSDK compiler missing or not executable' >&2; exit 1; }
export PATH="$VITASDK/bin:$PATH"
# cc-rs does not reliably infer this custom target: never compile bundled C
# (QuickJS) with the x86 host compiler. Target-qualified variables spare build.rs.
export CC_armv7_sony_vita_newlibeabihf="$VITASDK/bin/arm-vita-eabi-gcc"
export CXX_armv7_sony_vita_newlibeabihf="$VITASDK/bin/arm-vita-eabi-g++"
export AR_armv7_sony_vita_newlibeabihf="$VITASDK/bin/arm-vita-eabi-ar"
export POCKETJS_TARGET=vita POCKETJS_HOST_ABI=2 POCKETJS_RASTER_DENSITY=2
export POCKETJS_LOGICAL_WIDTH=480 POCKETJS_LOGICAL_HEIGHT=272
export POCKETJS_PHYSICAL_WIDTH=960 POCKETJS_PHYSICAL_HEIGHT=544
export POCKETJS_EMBED_APP=0
ACTION="${1:-check}"
case "$ACTION" in check|build) ;; *) echo 'Usage: vita-check.sh [check|build]' >&2; exit 2;; esac
PROFILE="${MRP_BUILD_PROFILE:-release}"
case "$PROFILE" in release|dev) ;; *) echo 'MRP_BUILD_PROFILE must be release or dev' >&2; exit 2;; esac
THUMB_DECODER="${MRP_THUMB_DECODER:-lookup}"
ARM_DECODER="${MRP_ARM_DECODER:-lookup}"
FEATURES=()
case "$THUMB_DECODER" in
  lookup) ;;
  scan) FEATURES+=(thumb-decode-reference) ;;
  *) echo 'MRP_THUMB_DECODER must be lookup or scan' >&2; exit 2;;
esac
case "$ARM_DECODER" in
  lookup) ;;
  scan) FEATURES+=(arm-decode-reference) ;;
  *) echo 'MRP_ARM_DECODER must be lookup or scan' >&2; exit 2;;
esac
FEATURE_ARGS=()
if ((${#FEATURES[@]})); then
  FEATURE_ARGS=(--features "$(IFS=,; echo "${FEATURES[*]}")")
fi
# Tune LLVM codegen explicitly for PS Vita's ARM Cortex-A9 (ARMv7-A + NEON + VFPv3-D32).
case " ${CARGO_TARGET_ARMV7_SONY_VITA_NEWLIBEABIHF_RUSTFLAGS:-} " in
  *"target-cpu="*) ;;
  *)
    export CARGO_TARGET_ARMV7_SONY_VITA_NEWLIBEABIHF_RUSTFLAGS="${CARGO_TARGET_ARMV7_SONY_VITA_NEWLIBEABIHF_RUSTFLAGS:+${CARGO_TARGET_ARMV7_SONY_VITA_NEWLIBEABIHF_RUSTFLAGS} }-C target-cpu=cortex-a9"
    ;;
esac
NIGHTLY_TC="${MRP_VITA_NIGHTLY:-nightly-2026-05-28}"
if ! rustup toolchain list 2>/dev/null | grep -q "^${NIGHTLY_TC}"; then
  NIGHTLY_TC="nightly"
fi
cargo +"$NIGHTLY_TC" "$ACTION" --locked --profile "$PROFILE" --manifest-path "$ROOT/mrp-vita/vita/Cargo.toml" \
  --target armv7-sony-vita-newlibeabihf -Z build-std=std,panic_abort "${FEATURE_ARGS[@]}"
