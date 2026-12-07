#!/usr/bin/env bash
# Optional independent Cortex-A9 execution; no production dependency on Unicorn.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
source "$ROOT/env.sh"
: "${JIT_A9_LIBRARY:?Set to a Unicorn 2 shared library}"
WORK="$ROOT/.work-data/tmp/jit-a9"
mkdir -p "$WORK"
python3 - "$ROOT/skymrp-emu/src/cpu/jit_native.rs" "$WORK/dispatcher.s" <<'PY'
import pathlib, re, sys
source = pathlib.Path(sys.argv[1]).read_text()
asm = re.search(r'core::arch::global_asm!\(r#"(.*?)"#', source, re.S)
assert asm, 'native dispatcher assembly not found'
pathlib.Path(sys.argv[2]).write_text(asm.group(1))
PY
SDK="${VITASDK:-$HOME/vitasdk}"
"$SDK/bin/arm-vita-eabi-as" -mcpu=cortex-a9 "$WORK/dispatcher.s" -o "$WORK/dispatcher.o"
"$SDK/bin/arm-vita-eabi-objcopy" -O binary --only-section=.text "$WORK/dispatcher.o" "$WORK/dispatcher.bin"
export JIT_A9_DISPATCHER="$WORK/dispatcher.bin"
export LOCKSTEP_ALL=1
cargo test --release --manifest-path "$ROOT/skymrp-emu/Cargo.toml" --no-default-features --features embedded,lua --lib "${1:-lockstep_repro_2012_mrp}" -- --ignored --nocapture --test-threads=1
