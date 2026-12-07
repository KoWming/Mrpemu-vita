# Vita-only Lua build compatibility patches

These unmodified-source snapshots are patched only at the target build/FFI boundary. Cargo applies them from the standalone Vita workspace; host tests use normal upstream crates.

- lua-src 551.0.2 (crates.io): add armv7-sony-vita-newlibeabihf as ISO-C target without Linux dlopen/readline defines. Lua source unchanged.
- mlua-sys 0.13.0 (crates.io): Lua51 lauxlib BUFSIZ=1024 for target_os=vita, matching the installed VitaSDK newlib stdio.h and an arm-vita-eabi-gcc preprocessor check. libc Rust bindings do not expose that constant for Vita.

Preserve upstream licenses and checksums/metadata. Do not edit the user's shared Cargo registry. These are target portability patches, not claims of complete Mythroad Lua API compatibility.
