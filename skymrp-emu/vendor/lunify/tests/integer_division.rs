//! Asset-free Lua 5.0 binaries, including the compact integer Mythroad header.
use lunify::{unify, lua50, Format, Settings, LunifyError};
fn word(out: &mut Vec<u8>, n: u32) { out.extend(n.to_le_bytes()); }
fn abc(op: u32, a: u32, b: u32, c: u32) -> u32 { op | a << 24 | b << 15 | c << 6 }
fn abx(op: u32, a: u32, bx: u32) -> u32 { op | a << 24 | bx << 6 }
fn jump(offset: i32) -> u32 { abx(20, 0, (offset + 131071) as u32) }
#[derive(Default)]
struct Proto { code: Vec<u32>, constants: Vec<i32>, children: Vec<Proto>, stack: u8, nups: u8, params: u8 }
fn proto(out: &mut Vec<u8>, p: &Proto, integral: bool) {
    word(out, 0); word(out, 0); // source, line defined
    out.extend([p.nups, p.params, 0, p.stack]);
    word(out, 0); word(out, 0); word(out, 0); // stripped lines, locals, upvalue names
    word(out, p.constants.len() as u32);
    for &n in &p.constants { out.push(3); if integral { out.extend(n.to_le_bytes()); } else { out.extend((n as f64).to_le_bytes()); } }
    word(out, p.children.len() as u32);
    for child in &p.children { proto(out, child, integral); }
    word(out, p.code.len() as u32);
    for &op in &p.code { word(out, op); }
}
fn convert(p: &Proto, integral: bool, mythroad: bool) -> Result<Vec<u8>, LunifyError> {
    let mut bytes = b"\x1bLua".to_vec();
    if integral { bytes.extend([0x80, 1]); }
    else {
        bytes.extend([0x50, 1, 4, 4, 4, 6, 8, 9, 9, 8]);
        bytes.extend(31415926.535897933f64.to_le_bytes());
    }
    proto(&mut bytes, p, integral);
    let settings = Settings { lua50: lua50::Settings {
        dialect: if mythroad { lua50::Dialect::Mythroad } else { lua50::Dialect::Standard },
        ..Default::default()
    }, ..Default::default() };
    unify(&bytes, &Format::default(), &settings)
}
fn quotient(left: i32, right: i32, rk: (bool, bool), stack: u8) -> Proto {
    Proto { constants: vec![left, right], stack, params: 2,
        code: vec![abx(1,0,0), abx(1,1,1), abc(15,0,if rk.0 {250} else {0},if rk.1 {251} else {1}), abc(27,0,2,0)], ..Default::default() }
}
#[test]
fn checked_scratch_stack_boundary() {
    assert!(convert(&quotient(7,2,(true,true),247), true, true).is_ok());
    assert_eq!(convert(&quotient(7,2,(true,true),248), true, true), Err(LunifyError::StackTooLarge(251)));
    assert_eq!(convert(&quotient(7,2,(true,true),255), true, true), Err(LunifyError::StackTooLarge(258)));
}
#[cfg(feature = "integration")]
fn lua() -> mlua::Lua {
    let lua = mlua::Lua::new();
    lua.globals().set("__mr_idiv", lua.create_function(|_, (a,b): (i32,i32)| {
        a.checked_div(b).ok_or_else(||mlua::Error::runtime("invalid integer division"))
    }).unwrap()).unwrap();
    lua
}
#[cfg(feature = "integration")]
#[test]
fn all_rk_forms_signed_truncation_and_aliased_destination() {
    let lua = lua();
    for rk in [(false,false),(false,true),(true,false),(true,true)] {
        for (a,b) in [(7,2),(-7,2),(7,-2),(-7,-2),(130,20)] {
            let chunk = convert(&quotient(a,b,rk,3),true,true).unwrap();
            assert_eq!(lua.load(&chunk).eval::<i32>().unwrap(), a/b, "{a}/{b} RK={rk:?}");
        }
    }
}
#[cfg(feature = "integration")]
#[test]
fn floating_input_remains_floating_even_with_mythroad_dialect_selected() {
    for mythroad in [false,true] {
        let chunk = convert(&quotient(7,2,(false,true),3),false,mythroad).unwrap();
        assert!(!chunk.windows(9).any(|w| w == b"__mr_idiv"));
        assert_eq!(mlua::Lua::new().load(&chunk).eval::<f64>().unwrap(),3.5);
    }
}
#[cfg(feature = "integration")]
#[test]
fn nested_stripped_closure_retains_capture_and_integer_mode() {
    let child = Proto { nups:1, stack:2, constants:vec![2], code:vec![abc(4,0,0,0),abc(15,0,0,250),abc(27,0,2,0)], ..Default::default() };
    let parent = Proto { stack:2, constants:vec![-7], children:vec![child], code:vec![abx(1,0,0),abx(34,1,0),abc(0,0,0,0),abc(27,1,2,0)], ..Default::default() };
    let lua = lua();
    let closure: mlua::Function = lua.load(convert(&parent,true,true).unwrap()).eval().unwrap();
    assert_eq!(closure.call::<i32>(()).unwrap(),-3);
}
#[cfg(feature = "integration")]
#[test]
fn jumps_comparisons_and_loadbool_skip_whole_expansion() {
    let lua = lua();
    // LOADBOOL must skip a DIV that would fail (division by zero).
    let skip = Proto { stack:2, constants:vec![7,0], code:vec![abc(2,0,1,1),abc(15,0,250,251),abc(27,0,2,0)], ..Default::default() };
    assert!(lua.load(convert(&skip,true,true).unwrap()).eval::<bool>().unwrap());
    // Explicit forward jump over DIV and backward loop edge across DIV.
    let forward = Proto { stack:2, constants:vec![7,0], code:vec![abx(1,0,0),jump(1),abc(15,0,250,251),abc(27,0,2,0)], ..Default::default() };
    assert_eq!(lua.load(convert(&forward,true,true).unwrap()).eval::<i32>().unwrap(),7);
    let backwards = Proto { stack:2, constants:vec![20,2], code:vec![abx(1,0,0),abc(15,0,0,251),abc(22,0,0,251),jump(-3),abc(27,0,2,0)], ..Default::default() };
    assert_eq!(lua.load(convert(&backwards,true,true).unwrap()).eval::<i32>().unwrap(),1);
    // Compare + JMP follows the VM's implicit skip contract, also over expansion.
    let compare = Proto { stack:2, constants:vec![7,0], code:vec![abx(1,0,0),abc(21,1,250,250),jump(1),abc(15,0,250,251),abc(27,0,2,0)], ..Default::default() };
    assert_eq!(lua.load(convert(&compare,true,true).unwrap()).eval::<i32>().unwrap(),7);
}
#[cfg(feature = "integration")]
#[test]
fn div_before_open_multiret_call_keeps_arguments_and_results() {
    // Parent computes its first result, then calls a child returning 2 values;
    // RETURN B=0 consumes both without scratch registers leaking into results.
    let child = Proto {stack:2,constants:vec![11,13],code:vec![abx(1,0,0),abx(1,1,1),abc(27,0,3,0)],..Default::default()};
    let p = Proto {stack:3,constants:vec![7,2],children:vec![child],code:vec![abc(15,0,250,251),abx(34,1,0),abc(25,1,1,0),abc(27,0,0,0)],..Default::default()};
    let results: (i32,i32,i32) = lua().load(convert(&p,true,true).unwrap()).eval().unwrap();
    assert_eq!(results,(3,11,13));
}
