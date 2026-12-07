# lunify provenance and local changes

Vendored from `https://github.com/open-mythroad/lunify`, tag `mythroad-2`, commit
`740d88624d169319dd1338d96d4bc4948c0835b6` (MIT; see LICENSE.md).
Upstream source, test fixtures, test sources and license are retained; Git metadata
and CI configuration are not required for the build.

Local changes:

1. `src/function/mod.rs` preserves the serialized prototype's runtime
   `upvalue_count` separately from its optional debug upvalue names. The previous
   reader discarded the byte and the writer substituted `upvalues.len()`. A
   stripped closure may have zero names but nonzero runtime captures, so the
   substitution generates invalid Lua 5.1 (`GETUPVAL B >= nups`). This is a
   metadata-only fix: no instruction rewriting, count guessing or validator bypass.
2. `tests/stripped_upvalues.rs` builds asset-free nested closures with stripped and
   named debug data. It forces a real conversion (not the matching-format fast
   path) and checks exact output bytes; with `integration`, it loads and executes
   the converted closure and checks the captured value 42.
3. The optional integration-test `mlua` dependency is aligned from 0.8 to the
   host's 0.12. This prevents Cargo's `links = "lua"` conflict now that the local
   path package is a workspace member. Lua features remain `lua51`, `vendored`.
   The upstream integration assertion in `src/lib.rs` uses the corresponding
   mlua 0.12 `Table::get::<LuaNumber>` signature.
4. Integer Mythroad Lua 5.0 input with 32-bit numbers, when converted to a
   floating-number output VM, lowers `DIV` to the host's `__mr_idiv(a, b)` helper.
   The input-format gate is retained across nested prototypes; standard floating
   Lua bytecode keeps its original `DIV`. The helper must implement signed
   division truncated toward zero, not floor division. Three scratch registers
   beyond the original stack preserve aliased RK operands and live locals;
   exceeding the output stack limit or the serialized u8 limit returns an error.
   Expanded instructions use the existing jump relocation; `LOADBOOL`'s implicit
   skip becomes an explicit relocated jump. `tests/integer_division.rs` generates
   old binary chunks covering signed RK combinations, stripped closures, forward
   and backward branches, implicit skips, open multiret consumers, stack limits,
   and unchanged floating division. This is a division compatibility fix, not a
   claim of complete integer-VM emulation (e.g. ADD/MUL overflow is unchanged).
   Reference: vmrp-miyooflip `mythroad/src/h/mr_user_number.h` selects `USE_INT`,
   `include/mr.h` typedefs `mrp_Number` from that selection, and
   `mythroad/src/mr_vm.c` implements `OP_DIV` as C integer division.

Validation command (using the repository toolchain):

```sh
cargo test --offline --manifest-path skymrp-emu/Cargo.toml -p lunify --features integration
```

Real-sample diagnosis: the isolated `txz.mrp` entry `start.mr` contains 67
prototypes. Six have runtime nups `1, 1, 4, 4, 4, 4` and zero debug names. Old
lunify writes all six as zero. Lua 5.1 first rejects the function defined at line
2009, instruction pc=1 (`GETUPVAL A=1 B=0`), at `b < pt->nups`. Both un-restored
and string-restored converted chunks fail identically. Their instructions and
non-string metadata are identical. Restoring only those six nups bytes from the
original prototypes makes both stock Lua 5.1 and mlua accept the chunk.

This fix is independent of `src/lua/chunk_strings.rs`: that repair is still needed
for original GBK/binary string bytes and is not changed here. Successful bytecode
validation alone does not imply the game's full API compatibility or playability.
