//! Format-string robustness: real Mythroad games pass truncated GB2312 text and
//! unsupported conversions. None of those may abort the emulator (panic=abort).
use super::*;
use crate::abi::{CallFromGuest, DotDotDot};
use crate::hosted::Host;
use crate::mem::MutPtr;
use crate::options::Options;
use crate::window::Window;
use crate::Environment;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TestHost;
impl Host for TestHost {
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
}

fn environment() -> Environment {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "skymrp-printf-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut package = b"MRPG".to_vec();
    package.extend_from_slice(&232u32.to_le_bytes());
    package.resize(240, 0);
    package[8..12].copy_from_slice(&240u32.to_le_bytes());
    let path = dir.join("printf.mrp");
    std::fs::write(&path, package).unwrap();
    let options = Options::default();
    let window = Window::hosted(Box::new(TestHost), &options);
    Environment::with_window(path, options, window).unwrap()
}

fn write_bytes(env: &mut Environment, bytes: &[u8]) -> MutPtr<u8> {
    let ptr: MutPtr<u8> = env.mem.alloc(bytes.len() as u32).cast();
    for (offset, byte) in bytes.iter().enumerate() {
        env.mem.write(ptr + offset as u32, *byte);
    }
    ptr
}

/// Calls the real `sprintf` entry point with `args` as the guest varargs, exactly
/// as the ABI layer would: r0=dest, r1=format, r2/r3=first two args, stack after.
fn sprintf_guest(env: &mut Environment, format: &str, args: &[u32]) -> String {
    let dest: MutPtr<u8> = env.mem.alloc(256).cast();
    let format_ptr = write_bytes(env, format.as_bytes());

    env.cpu.set_reg(0, dest.to_bits());
    env.cpu.set_reg(1, format_ptr.to_bits());
    for index in 0..args.len() {
        let reg_index = 2 + index;
        if reg_index < 4 {
            env.cpu.set_reg(reg_index, args[index]);
        } else {
            let sp = env.cpu.reg(13);
            env.mem.write(MutPtr::from_bits(sp + ((reg_index - 4) as u32) * 4), args[index]);
        }
    }

    let call: fn(&mut Environment, MutPtr<u8>, ConstPtr<u8>, DotDotDot) -> i32 = sprintf;
    call.call_from_guest(env).expect("sprintf must not fail");
    let written = env.cpu.reg(0) as i32;
    assert!(written >= 0, "sprintf returned a negative length");
    let mut out = Vec::with_capacity(written as usize);
    for offset in 0..written as u32 {
        out.push(env.mem.read(dest + offset));
    }
    // The terminator is part of the contract.
    assert_eq!(env.mem.read(dest + written as u32), 0, "sprintf must NUL terminate");
    String::from_utf8(out).expect("ASCII-only fixtures")
}

fn guest_string(env: &mut Environment, text: &str) -> u32 {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    write_bytes(env, &bytes).to_bits()
}

#[test]
fn trailing_percent_is_literal_and_never_aborts() {
    let mut env = environment();
    // The crash from the v01.02 device dump: `%` immediately before the NUL.
    assert_eq!(sprintf_guest(&mut env, "100%", &[]), "100%");
    assert_eq!(sprintf_guest(&mut env, "%", &[]), "%");
    // A `%` followed only by flags then the NUL is the same defect.
    assert_eq!(sprintf_guest(&mut env, "gap%-", &[]), "gap%");
    // GB2312 lead byte truncated mid-sequence leaves a bare `%` at the end.
    assert_eq!(sprintf_guest(&mut env, "boss%", &[]), "boss%");
}

#[test]
fn unsupported_specifier_is_echoed_instead_of_panicking() {
    let mut env = environment();
    assert_eq!(sprintf_guest(&mut env, "a%qb", &[]), "a%qb");
    assert_eq!(sprintf_guest(&mut env, "100%~done", &[]), "100%~done");
    assert_eq!(sprintf_guest(&mut env, "%Y-%m", &[]), "%Y-%m");
}

#[test]
fn integer_flags_width_and_precision_follow_c() {
    let mut env = environment();
    assert_eq!(sprintf_guest(&mut env, "[%5d]", &[42]), "[   42]");
    assert_eq!(sprintf_guest(&mut env, "[%-5d]", &[42]), "[42   ]");
    assert_eq!(sprintf_guest(&mut env, "[%05d]", &[42]), "[00042]");
    assert_eq!(sprintf_guest(&mut env, "[%+d]", &[42]), "[+42]");
    assert_eq!(sprintf_guest(&mut env, "[% d]", &[42]), "[ 42]");
    assert_eq!(sprintf_guest(&mut env, "[%.3d]", &[42]), "[042]");
    assert_eq!(sprintf_guest(&mut env, "[%05.3d]", &[42]), "[  042]");
    assert_eq!(sprintf_guest(&mut env, "[%d]", &[(-7i32) as u32]), "[-7]");
    assert_eq!(sprintf_guest(&mut env, "[%+05d]", &[(-7i32) as u32]), "[-0007]");
    // Narrow length modifiers truncate the widened argument.
    assert_eq!(sprintf_guest(&mut env, "[%hhd]", &[0x1_2f]), "[47]");
    assert_eq!(sprintf_guest(&mut env, "[%hd]", &[0x1_8001]), "[-32767]");
}

#[test]
fn unsigned_octal_and_hex_cover_alt_and_precision() {
    let mut env = environment();
    assert_eq!(sprintf_guest(&mut env, "[%u]", &[(-1i32) as u32]), "[4294967295]");
    assert_eq!(sprintf_guest(&mut env, "[%X]", &[255]), "[FF]");
    assert_eq!(sprintf_guest(&mut env, "[%#x]", &[255]), "[0xff]");
    assert_eq!(sprintf_guest(&mut env, "[%#X]", &[255]), "[0XFF]");
    assert_eq!(sprintf_guest(&mut env, "[%#o]", &[8]), "[010]");
    assert_eq!(sprintf_guest(&mut env, "[%08x]", &[255]), "[000000ff]");
    assert_eq!(sprintf_guest(&mut env, "[%.0x]", &[0]), "[]");
    assert_eq!(sprintf_guest(&mut env, "[%.4x]", &[0xab]), "[00ab]");
}

#[test]
fn strings_and_chars_honour_width_and_precision() {
    let mut env = environment();
    let abc = guest_string(&mut env, "abc");
    assert_eq!(sprintf_guest(&mut env, "[%8s]", &[abc]), "[     abc]");
    assert_eq!(sprintf_guest(&mut env, "[%-6s]", &[abc]), "[abc   ]");
    assert_eq!(sprintf_guest(&mut env, "[%.2s]", &[abc]), "[ab]");
    assert_eq!(sprintf_guest(&mut env, "[%6.2s]", &[abc]), "[    ab]");
    let long = guest_string(&mut env, "a much longer sentence");
    assert_eq!(sprintf_guest(&mut env, "[%.0s]", &[long]), "[]");
    assert_eq!(sprintf_guest(&mut env, "[%c%%]", &[b'Z' as u32]), "[Z%]");
}

#[test]
fn floats_use_single_precision_unless_promoted_by_l() {
    let mut env = environment();
    // Two registers per f64 (little-endian low word first).
    let one_and_a_half = 1.5f64.to_bits();
    let low = one_and_a_half as u32;
    let high = (one_and_a_half >> 32) as u32;
    assert_eq!(sprintf_guest(&mut env, "[%f]", &[low, high]), "[1.500000]");
    assert_eq!(sprintf_guest(&mut env, "[%.2f]", &[low, high]), "[1.50]");
    assert_eq!(sprintf_guest(&mut env, "[%8.2f]", &[low, high]), "[    1.50]");

    let negative = (-2.25f64).to_bits();
    let neg_low = negative as u32;
    let neg_high = (negative >> 32) as u32;
    assert_eq!(sprintf_guest(&mut env, "[%.2f]", &[neg_low, neg_high]), "[-2.25]");
    assert_eq!(sprintf_guest(&mut env, "[%+.1f]", &[neg_low, neg_high]), "[-2.2]");
    assert_eq!(sprintf_guest(&mut env, "[%+.1f]", &[low, high]), "[+1.5]");

    let f32_bits = 1.5f32.to_bits();
    assert_eq!(sprintf_guest(&mut env, "[%g]", &[f32_bits]), "[1.5]");
}

#[test]
fn literal_percent_and_plain_text_round_trip() {
    let mut env = environment();
    assert_eq!(sprintf_guest(&mut env, "no conversions at all", &[]), "no conversions at all");
    assert_eq!(sprintf_guest(&mut env, "", &[]), "");
    assert_eq!(sprintf_guest(&mut env, "%%", &[]), "%");
    assert_eq!(sprintf_guest(&mut env, "%d%%%d", &[1, 2]), "1%2");
}

#[test]
fn star_width_precision_uppercase_floats_null_string_and_huge_width_cap() {
    let mut env = environment();
    let abc = guest_string(&mut env, "abcdef");
    assert_eq!(sprintf_guest(&mut env, "[%*d]", &[5, 42]), "[   42]");
    assert_eq!(sprintf_guest(&mut env, "[%*d]", &[(-5i32) as u32, 42]), "[42   ]");
    assert_eq!(sprintf_guest(&mut env, "[%.*s]", &[3, abc]), "[abc]");
    assert_eq!(sprintf_guest(&mut env, "[%*.*s]", &[6, 3, abc]), "[   abc]");
    assert_eq!(sprintf_guest(&mut env, "[%s]", &[0]), "[(null)]");

    let one_and_a_half = 1.5f64.to_bits();
    let low = one_and_a_half as u32;
    let high = (one_and_a_half >> 32) as u32;
    assert_eq!(sprintf_guest(&mut env, "[%G]", &[low, high]), "[1.5]");
    assert_eq!(sprintf_guest(&mut env, "[%.1F]", &[low, high]), "[1.5]");
    assert!(sprintf_guest(&mut env, "[%.1E]", &[low, high]).contains('E'));
    let big = 1.0e10f64.to_bits();
    assert!(sprintf_guest(&mut env, "[%G]", &[big as u32, (big >> 32) as u32]).contains('E'));

    // Extreme field widths must clamp cleanly instead of OOM-aborting.
    let dest: MutPtr<u8> = env.mem.alloc(8192).cast();
    let fmt = write_bytes(&mut env, b"%999999999d\0");
    env.cpu.set_reg(0, dest.to_bits());
    env.cpu.set_reg(1, fmt.to_bits());
    env.cpu.set_reg(2, 7);
    let call: fn(&mut Environment, MutPtr<u8>, ConstPtr<u8>, DotDotDot) -> i32 = sprintf;
    call.call_from_guest(&mut env).expect("clamped width must not fail");
    let written = env.cpu.reg(0) as i32;
    assert_eq!(written, 4096);
}
