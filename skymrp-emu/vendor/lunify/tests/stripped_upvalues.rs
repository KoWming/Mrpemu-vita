//! Synthetic chunks only: no game assets. Debug-name count is not runtime nups.
use lunify::{unify, Format, Settings};

fn u32le(out: &mut Vec<u8>, n: u32) { out.extend(n.to_le_bytes()); }
fn function(out: &mut Vec<u8>, child: bool, debug_names: bool, width: usize) {
    out.extend(vec![0; width]); // no source filename
    u32le(out, 0); u32le(out, 0);
    out.extend([u8::from(child), 0, 0, 2]); // nups, params, vararg, stack
    // Parent captures R0=42; child returns upvalue 0. Includes closure binding MOVE.
    let code: &[u32] = if child { &[4, 30 | (2 << 23)] } else {
        &[1, 36 | (1 << 6), 0, 30 | (1 << 6) | (2 << 23)]
    };
    u32le(out, code.len() as u32);
    for &instruction in code { u32le(out, instruction); }
    u32le(out, u32::from(!child));
    if !child { out.push(3); out.extend(42f64.to_le_bytes()); }
    u32le(out, u32::from(!child));
    if !child { function(out, true, debug_names, width); }
    u32le(out, 0); u32le(out, 0); // stripped line and local tables
    u32le(out, u32::from(child && debug_names));
    if child && debug_names {
        out.extend((2u64).to_le_bytes().into_iter().take(width));
        out.extend(b"x\0");
    }
}

#[test]
fn preserves_stripped_and_named_closure_upvalue_arity() {
    let format = Format::default();
    // Explicitly request little endian, independent of the test host.
    let format = Format { endianness: lunify::Endianness::Little, ..format };
    let width = std::mem::size_of::<usize>();
    for debug_names in [false, true] {
        let mut expected = vec![27, b'L', b'u', b'a', 0x51, 0, 1, 4, width as u8, 4, 8, 0];
        function(&mut expected, false, debug_names, width);
        let mut input = expected.clone();
        input[5] = 1; // force deserialize/serialize, not matching-format fast path
        let converted = unify(&input, &format, &Settings::default()).unwrap();
        assert_eq!(converted, expected, "debug names present: {debug_names}");
        #[cfg(feature = "integration")]
        {
            let lua = mlua::Lua::new();
            let closure: mlua::Function = lua.load(&converted).eval().unwrap();
            assert_eq!(closure.call::<i64>(()).unwrap(), 42);
        }
    }
}
