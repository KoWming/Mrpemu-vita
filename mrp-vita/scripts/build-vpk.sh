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
export PATH="$VITASDK/bin:$PATH"

RAW_VER="${MRP_APP_VER:-$(tr -d '[:space:]' < "$ROOT/VERSION")}"
APP_VER="${RAW_VER#v}"
APP_VER="${APP_VER#V}"
export MRP_APP_VER="$APP_VER"
export MRP_VPK_OUTPUT="${MRP_VPK_OUTPUT:-$ROOT/mrp-vita/dist/Mrpemu-vita-v${APP_VER}.vpk}"

# Prerequisite: bun install --production --ignore-scripts in pocketjs.
bun "$ROOT/mrp-vita/scripts/build-ui.ts"
python3 "$ROOT/mrp-vita/scripts/check-ui-fonts.py"
bash "$ROOT/mrp-vita/scripts/vita-check.sh" build
rm -f "$MRP_VPK_OUTPUT"
bun "$ROOT/mrp-vita/scripts/package-vita.ts"
python3 "$ROOT/mrp-vita/scripts/verify-vpk.py" "$MRP_VPK_OUTPUT"
