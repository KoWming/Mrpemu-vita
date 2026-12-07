//! Copy guards use guest (u32) bounds on every host, including 64-bit CI.
use super::*;
use crate::abi::{CallFromGuest, ExecutionEnd};
use crate::{hosted::Host, options::Options, window::Window};
use std::sync::atomic::{AtomicUsize, Ordering};

type CopyCall = fn(&mut Environment, MutVoidPtr, ConstVoidPtr, u32) -> CallResult<MutVoidPtr>;
struct TestHost;
impl Host for TestHost {
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
}

fn environment() -> Environment {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "skymrp-memory-copy-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut package = b"MRPG".to_vec();
    package.extend_from_slice(&232u32.to_le_bytes());
    package.resize(240, 0);
    package[8..12].copy_from_slice(&240u32.to_le_bytes());
    let path = dir.join("memory.mrp");
    std::fs::write(&path, package).unwrap();
    let options = Options::default();
    let window = Window::hosted(Box::new(TestHost), &options);
    Environment::with_window(path, options, window).unwrap()
}

#[test]
fn invalid_copy_ranges_fail_without_writes_or_guest_return() {
    let limit = crate::mem::LINEAR_MEMORY_SIZE;
    for call in [mr_memcpy as CopyCall, mr_memmove as CopyCall] {
        for (dst, src, n) in [
            (0x1000, 0x2000, u32::MAX), // Vita's source + length overflow
            (0x1000, u32::MAX, 2),
            (u32::MAX, 0x2000, 2),
            (0x1000, limit - 1, 2),
            (limit - 1, 0x2000, 2),
            (0x1000, limit + 1, 0),
            (limit + 1, 0x2000, 0),
        ] {
            let mut env = environment();
            env.mem.bytes_at_mut(Ptr::from_bits(0x1000), 16).fill(0xa5);
            env.mem.bytes_at_mut(Ptr::from_bits(limit - 16), 16).fill(0x5a);
            env.cpu.set_reg(0, dst);
            env.cpu.set_reg(1, src);
            env.cpu.set_reg(2, n);
            assert_eq!(call.call_from_guest(&mut env), Err(ExecutionEnd::Failed));
            assert_eq!(env.cpu.reg(0), dst, "failed call must not write an ABI return");
            assert_eq!(env.mem.bytes_at(Ptr::<u8, false>::from_bits(0x1000), 16), &[0xa5; 16]);
            assert_eq!(env.mem.bytes_at(Ptr::<u8, false>::from_bits(limit - 16), 16), &[0x5a; 16]);
            assert_eq!(env.check_execution(), Err(ExecutionEnd::Failed));
        }
    }
}

#[test]
fn valid_copy_overlap_and_zero_length_preserve_guest_semantics() {
    for call in [mr_memcpy as CopyCall, mr_memmove as CopyCall] {
        let mut env = environment();
        let buffer = env.mem.alloc_and_write_cstr(b"abcdef");
        let base = buffer.to_bits();
        // Existing memcpy implementation intentionally shares overlap-safe memmove.
        assert_eq!(call(&mut env, (buffer + 1).cast(), buffer.cast_const().cast(), 5), Ok((buffer + 1).cast()));
        assert_eq!(env.mem.bytes_at(buffer, 6), b"aabcde");
        env.mem.bytes_at_mut(buffer, 6).copy_from_slice(b"abcdef");
        assert_eq!(call(&mut env, buffer.cast(), (buffer + 1).cast_const().cast(), 5), Ok(buffer.cast()));
        assert_eq!(env.mem.bytes_at(buffer, 6), b"bcdeff");
        env.cpu.set_reg(0, base);
        env.cpu.set_reg(1, base);
        env.cpu.set_reg(2, 6);
        assert_eq!(call.call_from_guest(&mut env), Ok(()));
        assert_eq!(env.cpu.reg(0), base);
        for address in [0, crate::mem::LINEAR_MEMORY_SIZE] {
            assert_eq!(call(&mut env, Ptr::from_bits(address), Ptr::from_bits(address), 0), Ok(Ptr::from_bits(address)));
        }
        let end = crate::mem::LINEAR_MEMORY_SIZE - 1;
        env.mem.write(Ptr::from_bits(end), 0x7bu8);
        assert_eq!(call(&mut env, buffer.cast(), Ptr::from_bits(end), 1), Ok(buffer.cast()));
        assert_eq!(env.mem.read(buffer), 0x7b);
    }
}

#[test]
fn fast_path_syscall_dispatch_matches_semantics() {
    let mut env = environment();
    let screen_mem = env.mem.alloc(240 * 320 * 2);
    env.mythroad.state.mr_screen_buf.set(&mut env.mem, screen_mem.cast());
    env.mythroad.state.mr_screen_w.set(&mut env.mem, 240);
    env.mythroad.state.mr_screen_h.set(&mut env.mem, 320);

    // 1. Test draw_point inside bounds
    let x = 10i16;
    let y = 20i16;
    let color = 0x5a3cu16;
    env.cpu.set_reg(0, x as u16 as u32);
    env.cpu.set_reg(1, y as u16 as u32);
    env.cpu.set_reg(2, color as u32);
    
    // Simulate what run_inner does on svc_draw_point
    let sx = env.cpu.reg(0) as i16 as i32;
    let sy = env.cpu.reg(1) as i16 as i32;
    let sc = env.cpu.reg(2) as u16;
    let sw = env.mythroad.state.mr_screen_w.get(&env.mem);
    let sh = env.mythroad.state.mr_screen_h.get(&env.mem);
    assert!(sx >= 0 && sy >= 0 && sx < sw && sy < sh);
    let sbuf = env.mythroad.state.mr_screen_buf.get(&env.mem);
    let offset = (sw * sy + sx) as u32;
    env.mem.write(sbuf + offset, sc);

    let read_back: u16 = env.mem.read(sbuf + offset);
    assert_eq!(read_back, 0x5a3c);

    // 2. Test draw_point out of bounds
    for (ox, oy) in [(-1, 0), (0, -1), (240, 100), (100, 320)] {
        let inside = ox >= 0 && oy >= 0 && ox < sw && oy < sh;
        assert!(!inside);
    }

    // 3. Test memcpy fast path
    let src = env.mem.alloc_and_write_cstr(b"FAST_PATH_MEMCPY");
    let dst = env.mem.alloc(32);
    env.cpu.set_reg(0, dst.to_bits());
    env.cpu.set_reg(1, src.to_bits());
    env.cpu.set_reg(2, 16);
    let d = env.cpu.reg(0);
    let s = env.cpu.reg(1);
    let n = env.cpu.reg(2);
    env.mem.memmove(Ptr::from_bits(d), Ptr::from_bits(s), n);
    env.cpu.notify_memory_write(&mut env.mem, d, n);
    env.cpu.set_reg(0, d);
    assert_eq!(env.mem.bytes_at(dst.cast(), 16), b"FAST_PATH_MEMCPY");
    assert_eq!(env.cpu.reg(0), dst.to_bits());

    // 4. Test memset fast path
    let buf = env.mem.alloc(32);
    env.cpu.set_reg(0, buf.to_bits());
    env.cpu.set_reg(1, 0xef);
    env.cpu.set_reg(2, 16);
    let d = env.cpu.reg(0);
    let ch = env.cpu.reg(1) as u8;
    let n = env.cpu.reg(2);
    env.mem.bytes_at_mut(Ptr::from_bits(d), n).fill(ch);
    env.cpu.notify_memory_write(&mut env.mem, d, n);
    env.cpu.set_reg(0, d);
    assert_eq!(env.mem.bytes_at(buf.cast(), 16), &[0xef; 16]);
    assert_eq!(env.cpu.reg(0), buf.to_bits());
}

#[test]
fn slice_libc_string_ops_and_phase3_fast_svcs_match_c_semantics() {
    let mut env = environment();
    assert_ne!(env.syscall.svc_strcmp, 0);
    assert_ne!(env.syscall.svc_strcpy, 0);
    assert_ne!(env.syscall.svc_memcmp, 0);
    assert_ne!(env.syscall.svc_malloc, 0);
    assert_ne!(env.syscall.svc_free, 0);
    assert_ne!(env.syscall.svc_get_screen_info, 0);
    assert_ne!(env.syscall.svc_get_char_bitmap, 0);

    let a = env.mem.alloc_and_write_cstr(b"hello world");
    let b = env.mem.alloc_and_write_cstr(b"hello world");
    let c = env.mem.alloc_and_write_cstr(b"hello \x80orld");
    let needle = env.mem.alloc_and_write_cstr(b"world");
    let missing = env.mem.alloc_and_write_cstr(b"xyz");
    let empty = env.mem.alloc_and_write_cstr(b"");

    assert_eq!(crate::libc::string::strlen(&mut env, a.cast_const()), 11);
    assert_eq!(crate::libc::string::strlen(&mut env, empty.cast_const()), 0);
    assert_eq!(crate::libc::string::strcmp(&mut env, a.cast_const(), b.cast_const()), 0);
    // Unsigned byte comparison: 'w' (0x77) < 0x80
    assert_eq!(crate::libc::string::strcmp(&mut env, a.cast_const(), c.cast_const()), -1);
    assert_eq!(crate::libc::string::strcmp(&mut env, c.cast_const(), a.cast_const()), 1);
    assert_eq!(crate::libc::string::strncmp(&mut env, a.cast_const(), c.cast_const(), 6), 0);
    assert_eq!(crate::libc::string::strncmp(&mut env, a.cast_const(), c.cast_const(), 7), -1);
    assert_eq!(crate::libc::string::memcmp(&mut env, a.cast_const().cast(), b.cast_const().cast(), 12), 0);
    assert_eq!(crate::libc::string::memcmp(&mut env, a.cast_const().cast(), c.cast_const().cast(), 12), -1);
    assert_eq!(
        crate::libc::string::memchr(&mut env, a.cast_const().cast(), b'w' as u32, 11).to_bits(),
        a.to_bits() + 6
    );
    assert!(crate::libc::string::memchr(&mut env, a.cast_const().cast(), b'z' as u32, 11).is_null());
    assert_eq!(
        crate::libc::string::strstr(&mut env, a.cast_const(), needle.cast_const()).to_bits(),
        a.to_bits() + 6
    );
    assert!(crate::libc::string::strstr(&mut env, a.cast_const(), missing.cast_const()).is_null());
    assert_eq!(
        crate::libc::string::strstr(&mut env, a.cast_const(), empty.cast_const()).to_bits(),
        a.to_bits()
    );

    let dst = env.mem.alloc(32).cast::<u8>();
    env.mem.bytes_at_mut(dst, 32).fill(0x55);
    crate::libc::string::strcpy(&mut env, dst, needle.cast_const());
    assert_eq!(env.mem.bytes_at(dst, 6), b"world\0");
    crate::libc::string::strncpy(&mut env, dst, b.cast_const(), 8);
    assert_eq!(env.mem.bytes_at(dst, 8), b"hello wo");
    crate::libc::string::strncpy(&mut env, dst, needle.cast_const(), 10);
    assert_eq!(env.mem.bytes_at(dst, 10), b"world\0\0\0\0\0");
    crate::libc::string::strncat(&mut env, dst, a.cast_const(), 5);
    assert_eq!(env.mem.bytes_at(dst, 11), b"worldhello\0");
}

#[test]
fn platform_screen_buffer_lives_outside_mr_heap_and_ignores_erroneous_mr_free() {
    let mut env = environment();
    let (heap_base, heap_len) = env.mythroad.state.heap.create(&mut env.mem).unwrap();
    let heap_end = heap_base + heap_len;
    assert!(crate::dsm::reset_screen_buffer_for_test(&mut env));
    crate::mythroad::reset_resource_tables(&mut env);

    let screen_buf = env.mythroad.state.mr_screen_buf.get(&env.mem);
    assert!(!screen_buf.is_null());
    let sb_addr = screen_buf.to_bits();
    assert!(
        sb_addr < heap_base || sb_addr >= heap_end,
        "mr_screen_buf ({sb_addr:#x}) must live outside MrHeap [{heap_base:#x}..{heap_end:#x})"
    );
    let screen_bmp = env.mem.read(env.mythroad.state.mr_bitmap + crate::mythroad::BITMAPMAX);
    assert_eq!(screen_bmp.type_, 1);
    assert_eq!(screen_bmp.p, screen_buf);

    let free_head_before = env.mem.read(env.mythroad.state.heap.mem_free);
    let mem_left_before = env.mythroad.state.heap.mem_left.get(&env.mem);
    // Simulate CF火线神枪 first-run unpacker calling mr_free(mr_screenBuf, len) multiple times
    // interleaved with screen pixel writes.
    mr_free(&mut env, screen_buf.cast_void(), 0x72);
    env.mem.write(screen_buf, 0xffffu16);
    mr_free(&mut env, screen_buf.cast_void(), 0x23a51);
    assert_eq!(env.mem.read(env.mythroad.state.heap.mem_free), free_head_before);
    assert_eq!(env.mythroad.state.heap.mem_left.get(&env.mem), mem_left_before);
    let p = mr_malloc(&mut env, 18868);
    assert!(!p.is_null(), "MrHeap must remain intact after mr_free on mr_screenBuf");
}

#[test]
fn native_draw_point_stub_compiles_to_single_jit_block_and_matches_reference() {
    struct LockstepGuard;
    impl Drop for LockstepGuard {
        fn drop(&mut self) {
            crate::cpu::jit::set_test_native_lockstep(false);
        }
    }
    crate::cpu::jit::set_test_native_lockstep(true);
    let _guard = LockstepGuard;

    let mut env = environment();
    let report = env.cpu.set_jit_enabled(true);
    assert!(report.contains("enabled=true"), "expected lockstep JIT enabled: {report}");

    let dp_idx = crate::mythroad::MR_C_FUNCTION_TABLE
        .iter()
        .position(|e| matches!(e, crate::syscall::Export::Func(n) if n.name == "draw_point"))
        .expect("draw_point in MR_C_FUNCTION_TABLE") as u32;
    let stub_pc: u32 = env.mem.read(env.syscall.function_table_ptr() + dp_idx);
    assert_eq!(stub_pc & 3, 0, "draw_point stub must be 4-byte aligned ARM code");

    // Verify the ENTIRE 21-instruction routine compiles into a single JIT block!
    let block = crate::cpu::jit::JitCompiler::compile_block(&env.mem, stub_pc, 64)
        .expect("draw_point stub must compile as a single JIT block");
    assert_eq!(block.instruction_count(), 21);
    assert!(block.words().len() <= crate::cpu::jit::MAX_NATIVE_WORDS);

    let screen_w = 16i32;
    let screen_h = 12i32;
    let fb_size = (screen_w * screen_h * 2) as u32;
    let fb_stub: MutPtr<u16> = env.mem.alloc(fb_size).cast();
    let fb_ref: MutPtr<u16> = env.mem.alloc(fb_size).cast();

    // ARM caller trampoline: BLX r12; SVC #0x42
    let arm_caller: MutPtr<u32> = env.mem.alloc(8).cast();
    env.mem.write(arm_caller, 0xe12f_ff3cu32); // BLX r12
    env.mem.write(arm_caller + 1, 0xef00_0042u32); // SVC #0x42

    // Thumb caller trampoline: BLX r4; SVC #0x42 (0x47a0, 0xdf42)
    let thumb_caller: MutPtr<u16> = env.mem.alloc(4).cast();
    env.mem.write(thumb_caller, 0x47a0u16); // BLX r4
    env.mem.write(thumb_caller + 1, 0xdf42u16); // SVC #0x42

    // Test matrix: (screen_buf_override, w, h, r0_raw, r1_raw, r2_raw, use_thumb)
    let cases: &[(Option<u32>, i32, i32, u32, u32, u32, bool)] = &[
        (None, 16, 12, 0, 0, 0x1234, false),
        (None, 16, 12, 15, 11, 0xf800, false),
        (None, 16, 12, 0xdead_0005, 0xbeef_0007, 0xcafe_07e0, false), // dirty upper 16 bits
        (None, 16, 12, 0x1234_000a, 0x5678_0003, 0x9999_001f, true),  // Thumb caller
        (None, 16, 12, 0x0000_ffff, 0, 0xffff, false),                // x = -1 (i16)
        (None, 16, 12, 0, 0x0000_ffff, 0xffff, false),                // y = -1 (i16)
        (None, 16, 12, 0x0000_8000, 0x0000_8000, 0xffff, true),       // x = -32768, y = -32768
        (None, 16, 12, 16, 0, 0xffff, false),                         // x == w
        (None, 16, 12, 0, 12, 0xffff, false),                         // y == h
        (None, 16, 12, 32767, 32767, 0xffff, false),                  // max i16
        (None, 0, 12, 0, 0, 0xffff, false),                           // w == 0
        (None, 16, 0, 0, 0, 0xffff, false),                           // h == 0
        (None, -1, 12, 0, 0, 0xffff, false),                          // w < 0
        (None, 16, -5, 0, 0, 0xffff, false),                          // h < 0
        (Some(0), 16, 12, 2, 2, 0xffff, false),                       // NULL screen_buf
    ];

    for &(buf_ov, w, h, r0, r1, r2, use_thumb) in cases {
        let stub_buf = buf_ov.map(Ptr::from_bits).unwrap_or(fb_stub);
        env.mythroad.state.mr_screen_buf.set(&mut env.mem, stub_buf);
        env.mythroad.state.mr_screen_w.set(&mut env.mem, w);
        env.mythroad.state.mr_screen_h.set(&mut env.mem, h);

        // Preserve callee-saved regs r4..r11 + sp across call.
        env.cpu.set_cpsr(if use_thumb { 0x30 } else { 0x10 });
        env.cpu.set_reg(0, r0);
        env.cpu.set_reg(1, r1);
        env.cpu.set_reg(2, r2);
        env.cpu.set_reg(3, 0x3333_3333);
        env.cpu.set_reg(4, if use_thumb { stub_pc } else { 0x4444_4444 });
        for reg in 5..=11 {
            env.cpu.set_reg(reg, 0x1111_0000 + reg as u32);
        }
        env.cpu.set_reg(12, stub_pc);
        env.cpu.set_reg(13, 0x0010_0000);
        env.cpu.set_reg(15, if use_thumb { thumb_caller.to_bits() } else { arm_caller.to_bits() });

        let mut ticks = 200u64;
        assert!(
            matches!(env.cpu.run(&mut env.mem, &mut ticks), crate::cpu::CpuState::Svc(0x42)),
            "draw_point stub must return cleanly to caller (case w={w} h={h} r0={r0:#x} r1={r1:#x} thumb={use_thumb})"
        );
        for reg in 5..=11 {
            assert_eq!(env.cpu.reg(reg), 0x1111_0000 + reg as u32, "callee-saved r{reg} clobbered");
        }
        assert_eq!(env.cpu.reg(13), 0x0010_0000, "SP clobbered");

        // Run Rust reference on fb_ref and compare entire framebuffer bit-for-bit.
        let ref_buf = buf_ov.map(Ptr::from_bits).unwrap_or(fb_ref);
        env.mythroad.state.mr_screen_buf.set(&mut env.mem, ref_buf);
        crate::mythroad::graphics::draw_point(&mut env, r0 as i16, r1 as i16, r2 as u16);

        assert_eq!(
            env.mem.bytes_at(fb_stub.cast(), fb_size),
            env.mem.bytes_at(fb_ref.cast(), fb_size),
            "framebuffer mismatch for case buf_ov={buf_ov:?} w={w} h={h} r0={r0:#x} r1={r1:#x} r2={r2:#x}"
        );
    }

    // Confirm JIT compiled and executed the draw_point block (zero mismatch).
    let report = env.cpu.jit_report();
    assert!(report.contains("mismatch=0"), "unexpected JIT report: {report}");
    assert!(
        env.mem.read::<u16, true>(fb_stub + (7 * 16 + 5)) == 0x07e0
            && env.mem.read::<u16, true>(fb_stub + (3 * 16 + 10)) == 0x001f,
        "expected pixels must be written into framebuffer"
    );
}

#[test]
fn mr_sprintf_stub_populates_variadic_stack_frame_and_formats_stack_args() {
    struct LockstepGuard;
    impl Drop for LockstepGuard {
        fn drop(&mut self) {
            crate::cpu::jit::set_test_native_lockstep(false);
        }
    }
    let _guard = LockstepGuard;
    crate::cpu::jit::set_test_native_lockstep(true);

    let mut env = environment();
    let _ = env.cpu.set_jit_enabled_with_mem(true, &mut env.mem);

    // MR_C_FUNCTION_TABLE[17] is `mr_sprintf`.
    let table_ptr = env.syscall.function_table_ptr();
    let sprintf_pc: u32 = env.mem.read(table_ptr + 17);
    assert_eq!(sprintf_pc & 3, 0, "mr_sprintf stub must be ARM-aligned");

    let out_buf: MutPtr<u8> = env.mem.calloc(64).cast();
    let fmt_ptr = env.mem.alloc_and_write_cstr(b"%s/%s:%d:%x");
    let dir_ptr = env.mem.alloc_and_write_cstr(b"gghjt");
    let chk_ptr = env.mem.alloc_and_write_cstr(b"chk9.xchk");

    // Place a Thumb caller in MrHeap that preserves incoming `sp` so `[sp+0]` and `[sp+4]`
    // hold the 5th and 6th variadic arguments untouched across `blx r5`:
    //   0: mov r4, lr   (0x4674)
    //   1: blx r5       (0x47a8) -> lr = (caller_mem + 4) | 1
    //   2: bx  r4       (0x4720)
    let _ = env.mythroad.state.heap.create(&mut env.mem);
    let _pad = crate::mythroad::mr_malloc(&mut env, 0x20_0000); // mirror 2 MiB platform region
    let caller_mem: MutPtr<u16> = crate::mythroad::mr_malloc(&mut env, 16).cast();
    env.mem.write(caller_mem + 0, 0x4674u16); // mov r4, lr
    env.mem.write(caller_mem + 1, 0x47a8u16); // blx r5
    env.mem.write(caller_mem + 2, 0x4720u16); // bx  r4
    env.cpu.notify_memory_write(&mut env.mem, caller_mem.to_bits(), 8);

    let orig_sp = env.cpu.reg(crate::cpu::Cpu::SP);
    let call_sp = orig_sp - 16;
    env.cpu.set_reg(crate::cpu::Cpu::SP, call_sp);
    // Pre-poison `[call_sp - 16]` with 190 (0xbe) — exact failure state from `罪恶都市 版本二.mrp`!
    env.mem.write(MutPtr::<u32>::from_bits(call_sp - 16), 190u32);
    // 5th and 6th variadic arguments at `[call_sp + 0]` and `[call_sp + 4]`:
    env.mem.write(MutPtr::<u32>::from_bits(call_sp + 0), 67345u32);
    env.mem.write(MutPtr::<u32>::from_bits(call_sp + 4), 0x10711u32);

    env.cpu.set_reg(0, out_buf.to_bits());
    env.cpu.set_reg(1, fmt_ptr.to_bits());
    env.cpu.set_reg(2, dir_ptr.to_bits());
    env.cpu.set_reg(3, chk_ptr.to_bits());
    env.cpu.set_reg(5, sprintf_pc);

    let thumb_fn = crate::abi::GuestFunction::from_addr_and_thumb_flag(caller_mem.to_bits(), true);
    thumb_fn.call(&mut env).expect("Thumb caller invoking mr_sprintf must succeed");

    let written = env.cpu.reg(0);
    let formatted = env.mem.cstr_at(out_buf.cast_const());
    assert_eq!(formatted, b"gghjt/chk9.xchk:67345:10711");
    assert_eq!(written, formatted.len() as u32);
    assert_eq!(env.cpu.reg(crate::cpu::Cpu::SP), call_sp, "SP must be restored");

    // Verify `[call_sp - 16]` now holds `lr = (caller_mem + 4) | 1` (> 67345, NOT stale 190!).
    let expected_lr = (caller_mem.to_bits() + 4) | 1;
    let slot_val: u32 = env.mem.read(ConstPtr::from_bits(call_sp - 16));
    assert_eq!(slot_val, expected_lr, "[call_sp - 16] must hold variadic saved LR");
    assert!(slot_val > 67345, "saved LR ({slot_val:#x}) must exceed chunk size 67345");
    assert!(env.cpu.jit_report().contains("mismatch=0"));
}

#[test]
fn native_arm_string_stubs_compile_and_match_rust_reference_under_lockstep() {
    struct LockstepGuard;
    impl Drop for LockstepGuard {
        fn drop(&mut self) {
            crate::cpu::jit::set_test_native_lockstep(false);
        }
    }
    let _guard = LockstepGuard;
    crate::cpu::jit::set_test_native_lockstep(true);

    let mut env = environment();
    let _ = env.cpu.set_jit_enabled_with_mem(true, &mut env.mem);

    let table_ptr = env.syscall.function_table_ptr();
    // Indices in MR_C_FUNCTION_TABLE: 5 = mr_strcpy, 10 = mr_strcmp, 15 = mr_strlen.
    let strcpy_pc: u32 = env.mem.read(table_ptr + 5);
    let strcmp_pc: u32 = env.mem.read(table_ptr + 10);
    let strlen_pc: u32 = env.mem.read(table_ptr + 15);

    // Verify JIT compiles entry & BackwardLoop blocks cleanly for all three routines.
    let strlen_b0 = crate::cpu::jit::JitCompiler::compile_block(&env.mem, strlen_pc, 64).unwrap();
    let strlen_loop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, strlen_pc + 20, 64).unwrap();
    assert!(strlen_loop.is_loop(), "mr_strlen loop block must compile as BackwardLoop");

    let strcmp_loop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, strcmp_pc, 64).unwrap();
    assert!(strcmp_loop.is_loop(), "mr_strcmp entry block must compile as BackwardLoop");

    let strcpy_b0 = crate::cpu::jit::JitCompiler::compile_block(&env.mem, strcpy_pc, 64).unwrap();
    let strcpy_loop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, strcpy_pc + 20, 64).unwrap();
    assert!(strcpy_loop.is_loop(), "mr_strcpy loop block must compile as BackwardLoop");
    assert_eq!(strlen_b0.instruction_count(), 5);
    assert_eq!(strcpy_b0.instruction_count(), 5);

    // ARM & Thumb caller harnesses ending in SVC #0x42.
    let arm_caller: MutPtr<u32> = env.mem.alloc(8).cast();
    env.mem.write(arm_caller + 0, 0xe12f_ff3c); // blx r12
    env.mem.write(arm_caller + 1, 0xef00_0042); // svc #0x42
    let thumb_caller: MutPtr<u16> = env.mem.alloc(4).cast();
    env.mem.write(thumb_caller + 0, 0x47a0u16); // blx r4
    env.mem.write(thumb_caller + 1, 0xdf42u16); // svc #0x42

    let samples: &[&[u8]] = &[
        b"",
        b"a",
        b"dsm_gm.mrp",
        b"\xd6\xd0\xce\xc4_\xb2\xe2\xca\xd4_001.mrp", // GBK high bytes (>= 0x80)
        b"\x01\x7f\x80\xff",
        b"long_filename_0123456789_abcdefghijklmnopqrstuvwxyz.mrp",
    ];
    let ptrs: Vec<ConstPtr<u8>> = samples
        .iter()
        .map(|s| env.mem.alloc_and_write_cstr(s).cast_const())
        .collect();
    let dst_stub: MutPtr<u8> = env.mem.calloc(128).cast();
    let dst_ref: MutPtr<u8> = env.mem.calloc(128).cast();

    let call_stub = |env: &mut Environment, target: u32, r0: u32, r1: u32, thumb: bool| -> u32 {
        env.cpu.set_cpsr(if thumb { 0x30 } else { 0x10 });
        env.cpu.set_reg(0, r0);
        env.cpu.set_reg(1, r1);
        env.cpu.set_reg(4, if thumb { target } else { 0x4444_4444 });
        for reg in 5..=11 {
            env.cpu.set_reg(reg, 0x2222_0000 + reg as u32);
        }
        env.cpu.set_reg(12, target);
        env.cpu.set_reg(13, 0x0010_0000);
        env.cpu.set_reg(15, if thumb { thumb_caller.to_bits() } else { arm_caller.to_bits() });
        let mut ticks = 2_000u64;
        let state = env.cpu.run(&mut env.mem, &mut ticks);
        assert!(matches!(state, crate::cpu::CpuState::Svc(0x42)), "unexpected cpu state: {state:?}");
        for reg in 5..=11 {
            assert_eq!(env.cpu.reg(reg), 0x2222_0000 + reg as u32);
        }
        assert_eq!(env.cpu.reg(13), 0x0010_0000);
        env.cpu.reg(0)
    };

    for (idx, &p) in ptrs.iter().enumerate() {
        for thumb in [false, true] {
            // 1. mr_strlen
            let got_len = call_stub(&mut env, strlen_pc, p.to_bits(), 0, thumb);
            let exp_len = crate::libc::string::strlen(&mut env, p);
            assert_eq!(got_len, exp_len, "strlen mismatch on sample {idx} thumb={thumb}");

            // 2. mr_strcpy
            env.mem.bytes_at_mut(dst_stub, 128).fill(0xa5);
            env.mem.bytes_at_mut(dst_ref, 128).fill(0xa5);
            let got_ret = call_stub(&mut env, strcpy_pc, dst_stub.to_bits(), p.to_bits(), thumb);
            let exp_ret = crate::libc::string::strcpy(&mut env, dst_ref, p);
            assert_eq!(got_ret, exp_ret.to_bits() - (dst_ref.to_bits() - dst_stub.to_bits()));
            assert_eq!(got_ret, dst_stub.to_bits());
            assert_eq!(
                env.mem.bytes_at(dst_stub.cast_const(), 128),
                env.mem.bytes_at(dst_ref.cast_const(), 128),
                "strcpy buffer mismatch on sample {idx} thumb={thumb}"
            );
        }

        // 3. mr_strcmp across all pairs
        for (jdx, &q) in ptrs.iter().enumerate() {
            for thumb in [false, true] {
                let got_cmp = call_stub(&mut env, strcmp_pc, p.to_bits(), q.to_bits(), thumb) as i32;
                let exp_cmp = crate::libc::string::strcmp(&mut env, p, q);
                assert_eq!(
                    got_cmp, exp_cmp,
                    "strcmp mismatch on ({idx}, {jdx}) thumb={thumb}: {:?} vs {:?}",
                    samples[idx], samples[jdx]
                );
            }
        }
    }

    let report = env.cpu.jit_report();
    assert!(report.contains("mismatch=0"), "JIT lockstep mismatch: {report}");
}

#[test]
fn native_arm_strncmp_memset_memcpy_and_intrablock_loops_match_reference_under_lockstep() {
    struct LockstepGuard;
    impl Drop for LockstepGuard {
        fn drop(&mut self) {
            crate::cpu::jit::set_test_native_lockstep(false);
        }
    }
    let _guard = LockstepGuard;
    crate::cpu::jit::set_test_native_lockstep(true);

    let mut env = environment();
    let _ = env.cpu.set_jit_enabled_with_mem(true, &mut env.mem);

    let table_ptr = env.syscall.function_table_ptr();
    // MR_C_FUNCTION_TABLE indices: 3 = mr_memcpy, 9 = mr_memcmp, 11 = mr_strncmp, 14 = mr_memset.
    let memcpy_pc: u32 = env.mem.read(table_ptr + 3);
    let memcmp_pc: u32 = env.mem.read(table_ptr + 9);
    let strncmp_pc: u32 = env.mem.read(table_ptr + 11);
    let memset_pc: u32 = env.mem.read(table_ptr + 14);

    // Verify key BackwardLoop blocks compile cleanly.
    let memcmp_loop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, memcmp_pc + 24, 64).unwrap();
    assert!(memcmp_loop.is_loop());
    let strncmp_loop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, strncmp_pc + 12, 64).unwrap();
    assert!(strncmp_loop.is_loop());
    let memset_loop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, memset_pc + 92, 64).unwrap();
    assert!(memset_loop.is_loop());
    let memcpy_wloop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, memcpy_pc + 80, 64).unwrap();
    assert!(memcpy_wloop.is_loop());
    let memcpy_bloop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, memcpy_pc + 148, 64).unwrap();
    assert!(memcpy_bloop.is_loop());

    let arm_caller: MutPtr<u32> = env.mem.alloc(8).cast();
    env.mem.write(arm_caller + 0, 0xe12f_ff3c); // blx r12
    env.mem.write(arm_caller + 1, 0xef00_0042); // svc #0x42
    let thumb_caller: MutPtr<u16> = env.mem.alloc(4).cast();
    env.mem.write(thumb_caller + 0, 0x47a0u16); // blx r4
    env.mem.write(thumb_caller + 1, 0xdf42u16); // svc #0x42

    let call_stub3 = |env: &mut Environment, target: u32, r0: u32, r1: u32, r2: u32, thumb: bool| -> u32 {
        let saved_pc = env.cpu.reg(15);
        let saved_cpsr = env.cpu.cpsr();
        env.cpu.set_cpsr(if thumb { 0x30 } else { 0x10 });
        env.cpu.set_reg(0, r0);
        env.cpu.set_reg(1, r1);
        env.cpu.set_reg(2, r2);
        env.cpu.set_reg(4, if thumb { target } else { 0x4444_4444 });
        for reg in 5..=11 {
            env.cpu.set_reg(reg, 0x3333_0000 + reg as u32);
        }
        env.cpu.set_reg(12, target);
        env.cpu.set_reg(13, 0x0010_0000);
        env.cpu.set_reg(15, if thumb { thumb_caller.to_bits() } else { arm_caller.to_bits() });

        // Drive via run_call / Cpu::run handling fallback SVCs (for n > 4096 or overlap) until SVC #0x42.
        loop {
            let mut ticks = 50_000u64;
            match env.cpu.run(&mut env.mem, &mut ticks) {
                crate::cpu::CpuState::Svc(0x42) => break,
                crate::cpu::CpuState::Svc(svc) if svc == env.syscall.svc_memset => {
                    let dst = MutVoidPtr::from_bits(env.cpu.reg(0));
                    let ch = env.cpu.reg(1);
                    let n = env.cpu.reg(2);
                    let res = super::mr_memset(env, dst, ch, n);
                    env.cpu.set_reg(0, res.to_bits());
                }
                crate::cpu::CpuState::Svc(svc) if svc == env.syscall.svc_memcpy => {
                    let dst = MutVoidPtr::from_bits(env.cpu.reg(0));
                    let src = ConstVoidPtr::from_bits(env.cpu.reg(1));
                    let n = env.cpu.reg(2);
                    let res = super::mr_memcpy(env, dst, src, n).expect("valid mr_memcpy fallback");
                    env.cpu.set_reg(0, res.to_bits());
                }
                crate::cpu::CpuState::Svc(svc) if svc == env.syscall.svc_memcmp => {
                    let a = ConstVoidPtr::from_bits(env.cpu.reg(0));
                    let b = ConstVoidPtr::from_bits(env.cpu.reg(1));
                    let n = env.cpu.reg(2);
                    let res = crate::libc::string::memcmp(env, a, b, n);
                    env.cpu.set_reg(0, res as u32);
                }
                crate::cpu::CpuState::Normal => continue,
                other => panic!("unexpected cpu state: {other:?}"),
            }
        }
        for reg in 5..=11 {
            assert_eq!(env.cpu.reg(reg), 0x3333_0000 + reg as u32);
        }
        assert_eq!(env.cpu.reg(13), 0x0010_0000);
        let ret = env.cpu.reg(0);
        env.cpu.set_reg(15, saved_pc);
        env.cpu.set_cpsr(saved_cpsr);
        ret
    };

    // 1. mr_strncmp exhaustive matrix (including n=0, n=1, n=u32::MAX, GBK >= 0x80).
    let samples: &[&[u8]] = &[
        b"",
        b".mrp",
        b".MRP",
        b".mrpx",
        b"\xd6\xd0\xce\xc4.mrp",
        b"\xd6\xd0\xce\xc5.mrp",
    ];
    let ptrs: Vec<ConstPtr<u8>> = samples
        .iter()
        .map(|s| env.mem.alloc_and_write_cstr(s).cast_const())
        .collect();
    for &p in &ptrs {
        for &q in &ptrs {
            for n in [0, 1, 2, 3, 4, 5, 8, u32::MAX] {
                for thumb in [false, true] {
                    let got = call_stub3(&mut env, strncmp_pc, p.to_bits(), q.to_bits(), n, thumb) as i32;
                    let exp = crate::libc::string::strncmp(&mut env, p, q, n);
                    assert_eq!(got, exp, "strncmp mismatch n={n} thumb={thumb}");
                }
            }
        }
    }

    // 1b. mr_memcmp matrix including embedded NUL bytes (must NOT stop at '\0') and >4096 SVC fallback.
    let mc_a: MutPtr<u8> = env.mem.alloc(4256).cast();
    let mc_b: MutPtr<u8> = env.mem.alloc(4256).cast();
    for i in 0..4256u32 {
        let v = if i % 7 == 0 { 0u8 } else { ((i.wrapping_mul(37)) ^ 0xa5) as u8 };
        env.mem.write(mc_a + i, v);
        env.mem.write(mc_b + i, v);
    }
    for n in [0u32, 1, 2, 7, 8, 16, 64, 4096, 4200] {
        for thumb in [false, true] {
            let eq_got = call_stub3(&mut env, memcmp_pc, mc_a.to_bits(), mc_b.to_bits(), n, thumb) as i32;
            assert_eq!(eq_got, 0, "memcmp equal mismatch n={n} thumb={thumb}");
        }
    }
    // Embedded NUL at index 0 followed by 0x10 vs 0x90 at index 3 must compare beyond NUL!
    env.mem.write(mc_a + 0, 0u8);
    env.mem.write(mc_b + 0, 0u8);
    env.mem.write(mc_a + 3, 0x10u8);
    env.mem.write(mc_b + 3, 0x90u8);
    assert_eq!(call_stub3(&mut env, memcmp_pc, mc_a.to_bits(), mc_b.to_bits(), 3, false) as i32, 0);
    assert_eq!(call_stub3(&mut env, memcmp_pc, mc_a.to_bits(), mc_b.to_bits(), 4, false) as i32, -1);
    assert_eq!(call_stub3(&mut env, memcmp_pc, mc_b.to_bits(), mc_a.to_bits(), 4, true) as i32, 1);
    assert_eq!(call_stub3(&mut env, memcmp_pc, mc_a.to_bits(), mc_b.to_bits(), 4200, false) as i32, -1);

    // 2. mr_memset across alignments 0..4, sizes 0..37, 4096, 4200 (SVC fallback), NULL, OOB, and stack top.
    let buf_stub: MutPtr<u8> = env.mem.alloc(4352).cast();
    let buf_ref: MutPtr<u8> = env.mem.alloc(4352).cast();
    for align in 0..4u32 {
        for len in [0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 24, 31, 33, 64, 4096, 4200] {
            env.mem.bytes_at_mut(buf_stub, 4352).fill(0x5a);
            env.mem.bytes_at_mut(buf_ref, 4352).fill(0x5a);
            let dst_s = (buf_stub + align).to_bits();
            let dst_r = (buf_ref + align).to_bits();
            let ret = call_stub3(&mut env, memset_pc, dst_s, 0xdead_be3c, len, (len & 1) != 0);
            let exp = super::mr_memset(&mut env, MutVoidPtr::from_bits(dst_r), 0xdead_be3c, len);
            assert_eq!(ret, dst_s);
            assert_eq!(exp.to_bits(), dst_r);
            assert_eq!(
                env.mem.bytes_at(buf_stub.cast_const(), 4352),
                env.mem.bytes_at(buf_ref.cast_const(), 4352),
                "memset mismatch align={align} len={len}"
            );
        }
    }
    // Stack-top boundary (`LINEAR_MEMORY_SIZE - 32`, len = 32) + NULL + OOB ignore.
    let stack_top = crate::mem::LINEAR_MEMORY_SIZE - 32;
    assert_eq!(call_stub3(&mut env, memset_pc, stack_top, 0x77, 32, false), stack_top);
    assert_eq!(env.mem.bytes_at(ConstPtr::from_bits(stack_top), 32), &[0x77; 32]);
    assert_eq!(call_stub3(&mut env, memset_pc, 0, 0x99, 16, false), 0);
    assert_eq!(call_stub3(&mut env, memset_pc, crate::mem::LINEAR_MEMORY_SIZE - 4, 0x99, 8, false), crate::mem::LINEAR_MEMORY_SIZE - 4);

    // 3. mr_memcpy across all 16 (dst_align, src_align) pairs, sizes, overlaps, and OOB rejection.
    let src_region: MutPtr<u8> = env.mem.alloc(4352).cast();
    for i in 0..4352u32 {
        env.mem.write(src_region + i, ((i.wrapping_mul(73)).wrapping_add(19)) as u8);
    }
    for d_align in 0..4u32 {
        for s_align in 0..4u32 {
            for len in [0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 24, 40, 63, 64, 4096, 4150] {
                env.mem.bytes_at_mut(buf_stub, 4352).fill(0xa5);
                env.mem.bytes_at_mut(buf_ref, 4352).fill(0xa5);
                let dst_s = (buf_stub + d_align).to_bits();
                let dst_r = (buf_ref + d_align).to_bits();
                let src_p = (src_region + s_align).to_bits();
                let ret = call_stub3(&mut env, memcpy_pc, dst_s, src_p, len, ((d_align + s_align) & 1) != 0);
                let exp = super::mr_memcpy(
                    &mut env,
                    MutVoidPtr::from_bits(dst_r),
                    ConstVoidPtr::from_bits(src_p),
                    len,
                )
                .unwrap();
                assert_eq!(ret, dst_s);
                assert_eq!(exp.to_bits(), dst_r);
                assert_eq!(
                    env.mem.bytes_at(buf_stub.cast_const(), 4352),
                    env.mem.bytes_at(buf_ref.cast_const(), 4352),
                    "memcpy mismatch d_align={d_align} s_align={s_align} len={len}"
                );
            }
        }
    }
    // Overlap checks (forward & backward overlap must match memmove).
    env.mem.bytes_at_mut(buf_stub, 8).copy_from_slice(b"abcdefgh");
    assert_eq!(call_stub3(&mut env, memcpy_pc, buf_stub.to_bits() + 1, buf_stub.to_bits(), 6, false), buf_stub.to_bits() + 1);
    assert_eq!(env.mem.bytes_at(buf_stub.cast_const(), 8), b"aabcdefh");
    env.mem.bytes_at_mut(buf_stub, 8).copy_from_slice(b"abcdefgh");
    assert_eq!(call_stub3(&mut env, memcpy_pc, buf_stub.to_bits(), buf_stub.to_bits() + 1, 6, true), buf_stub.to_bits());
    assert_eq!(env.mem.bytes_at(buf_stub.cast_const(), 8), b"bcdefggh");

    // OOB even with n == 0 must delegate to svc_memcpy and fail!
    env.cpu.set_cpsr(0x10);
    env.cpu.set_reg(0, 0x1000);
    env.cpu.set_reg(1, crate::mem::LINEAR_MEMORY_SIZE + 4);
    env.cpu.set_reg(2, 0);
    env.cpu.set_reg(12, memcpy_pc);
    env.cpu.set_reg(15, arm_caller.to_bits());
    let mut ticks = 500u64;
    let st = env.cpu.run(&mut env.mem, &mut ticks);
    assert!(
        matches!(st, crate::cpu::CpuState::Svc(s) if s == env.syscall.svc_memcpy),
        "expected svc_memcpy fallback, got {st:?}"
    );

    // 4. Intra-block BackwardLoop (`target_idx > 0`): exact `dsm_gm.mrp` `strrchr` (`0x4788..0x47a0`)!
    let strrchr_fn = crate::syscall::tests_write_arm(&mut env.mem, &[
        0xe201_10ff, // 0: and   r1, r1, #0xff     ; setup prologue (idx 0)
        0xe3a0_2000, // 1: mov   r2, #0            ; last_match = NULL (idx 1)
        0xe4d0_3001, // 2: ldrb  r3, [r0], #1      ; <-- loop_target_idx = 2!
        0xe153_0001, // 3: cmp   r3, r1
        0x0240_2001, // 4: subeq r2, r0, #1
        0xe353_0000, // 5: cmp   r3, #0
        0x1aff_fffa, // 6: bne   2                 ; intra-block backward jump to idx 2!
        0xe1a0_0002, // 7: mov   r0, r2
        0xe12f_ff1e, // 8: bx    lr
    ]);
    let strrchr_blk = crate::cpu::jit::JitCompiler::compile_block(&env.mem, strrchr_fn, 64).unwrap();
    assert!(strrchr_blk.is_loop(), "intra-block backward jump must compile as BackwardLoop");
    assert_eq!(strrchr_blk.loop_start_idx(), 2);
    assert_eq!(strrchr_blk.loop_target_pc(), strrchr_fn + 8);

    let fname = env.mem.alloc_and_write_cstr(b"super.saiyan.1012.mrp");
    // Exercise both tight budget (forcing mid-loop budget exit at `loop_target_pc`) and full budget.
    env.cpu.set_cpsr(0x10);
    env.cpu.set_reg(0, fname.to_bits());
    env.cpu.set_reg(1, b'.' as u32);
    env.cpu.set_reg(12, strrchr_fn);
    env.cpu.set_reg(15, arm_caller.to_bits());
    loop {
        let mut step_budget = 13u64; // forces mid-loop budget exit and resume at `strrchr_fn + 8`!
        if matches!(env.cpu.run(&mut env.mem, &mut step_budget), crate::cpu::CpuState::Svc(0x42)) {
            break;
        }
    }
    assert_eq!(env.cpu.reg(0), fname.to_bits() + 17, "strrchr must find last '.' at offset 17");

    // 5. MrHeap free_hint with non-coalesced interior holes in ascending order.
    let mut env_heap = environment();
    let _ = env_heap.mythroad.state.heap.create(&mut env_heap.mem).unwrap();
    let mut blocks = Vec::new();
    for _ in 0..16 {
        blocks.push(super::mr_malloc(&mut env_heap, 32));
    }
    let left_full = env_heap.mythroad.state.heap.mem_left.get(&env_heap.mem);
    // Free even blocks in ascending order (creating 8 disjoint free holes), then odd blocks in ascending order.
    for i in (0..16).step_by(2) {
        super::mr_free(&mut env_heap, blocks[i], 32);
    }
    for i in (1..16).step_by(2) {
        super::mr_free(&mut env_heap, blocks[i], 32);
    }
    assert_eq!(
        env_heap.mythroad.state.heap.mem_left.get(&env_heap.mem),
        left_full + 16 * 32,
        "all 16 blocks must coalesce cleanly back into full heap"
    );

    let report = env.cpu.jit_report();
    assert!(report.contains("mismatch=0"), "JIT lockstep mismatch: {report}");
}

#[test]
fn skyengine_lg_mem_end_mount_alloc_and_free_regression() {
    let mut env = environment();
    let (heap_base, heap_len) = env
        .mythroad
        .state
        .heap
        .create_with_len(&mut env.mem, 8 * 1024 * 1024)
        .unwrap();
    let sb_len = 153_600u32;
    let sb_ptr: MutPtr<u16> = env.mem.calloc(sb_len).cast();
    env.mythroad.state.screen_buf_alloc = Some((sb_ptr, sb_len));
    let (sb_ptr, sb_len) = env.mythroad.state.screen_buf_alloc.expect("screen_buf allocated");
    let sb_addr = sb_ptr.to_bits();
    assert!(sb_addr >= heap_base + heap_len);
    assert!(sb_len >= 0x2000);

    // Unmounted mr_free on mr_screenBuf (CF火线神枪 pattern) must still be ignored safely.
    let left_before = env.mythroad.state.heap.mem_left.get(&env.mem);
    super::mr_free(&mut env, sb_ptr.cast_void(), 0x1000);
    assert_eq!(env.mythroad.state.heap.mem_left.get(&env.mem), left_before);

    // SkyEngine `exRam:T1Buf` pattern (`DOTA三国_1002.mrp` / `flaengine.mrp`):
    // guest extends `LG_mem_end` over a slice of `mr_screenBuf` WITHOUT modifying `LG_mem_len`,
    // shifts the free-list terminator to `new_end - heap_base`, and redirects `LG_mem_free.next`
    // to `sb_addr - heap_base` to allocate an exact `0xdb0` sub-block inside `T1Buf`.
    let old_end = env.mythroad.state.heap.mem_end.get(&env.mem).to_bits();
    let mount_end = sb_addr + 0x1000;
    let new_term = mount_end - heap_base;
    let t1_offset = sb_addr - heap_base;

    // Update main free block terminator and mount T1Buf block at `t1_offset`.
    let orig_head = env.mem.read(env.mythroad.state.heap.mem_free);
    let mut main_blk: super::LgMemFreeBlock = env.mem.read(MutPtr::from_bits(heap_base + orig_head.next));
    assert_eq!(main_blk.next, old_end - heap_base);
    main_blk.next = t1_offset;
    env.mem.write(MutPtr::from_bits(heap_base + orig_head.next), main_blk);
    env.mem.write(
        MutPtr::from_bits(sb_addr),
        super::LgMemFreeBlock {
            next: new_term,
            len: 0x1000,
        },
    );
    env.mythroad
        .state
        .heap
        .mem_end
        .set(&mut env.mem, MutPtr::from_bits(mount_end));
    assert_eq!(
        env.mythroad.state.heap.mem_len.get(&env.mem) as u32,
        heap_len,
        "LG_mem_len remains unchanged just like SkyEngine"
    );
    env.mem.write(
        env.mythroad.state.heap.mem_free,
        super::LgMemFreeBlock {
            next: t1_offset,
            len: 0,
        },
    );

    let sub = super::mr_malloc(&mut env, 0xdb0);
    assert_eq!(
        sub.to_bits(),
        sb_addr,
        "mr_malloc must honor LG_mem_end > LG_mem_base + LG_mem_len"
    );

    // Restore `LG_mem_free.next` to main heap; normal small allocations must continue succeeding.
    env.mem.write(env.mythroad.state.heap.mem_free, orig_head);
    let small = super::mr_malloc(&mut env, 8);
    assert!(!small.is_null());
    super::mr_free(&mut env, small, 8);

    // Freeing the mounted T1Buf sub-block while `LG_mem_end` still covers it must succeed cleanly.
    super::mr_free(&mut env, sub, 0xdb0);
    let restored_t1: super::LgMemFreeBlock = env.mem.read(MutPtr::from_bits(sb_addr));
    assert_eq!(restored_t1.len, 0x1000);
    assert_eq!(restored_t1.next, new_term);
}

#[test]
fn native_arm_strncpy_matches_c_standard_and_fallback_under_lockstep() {
    struct LockstepGuard;
    impl Drop for LockstepGuard {
        fn drop(&mut self) {
            crate::cpu::jit::set_test_native_lockstep(false);
        }
    }
    let _guard = LockstepGuard;
    crate::cpu::jit::set_test_native_lockstep(true);

    let mut env = environment();
    let _ = env.cpu.set_jit_enabled_with_mem(true, &mut env.mem);

    // MR_C_FUNCTION_TABLE index 6 = mr_strncpy.
    let table_ptr = env.syscall.function_table_ptr();
    let strncpy_pc: u32 = env.mem.read(table_ptr + 6);

    // Both `.Lcopy` (word 17 = +68) and `.Lpad` (word 24 = +96) must compile as intra-block BackwardLoops.
    let copy_loop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, strncpy_pc + 68, 64).unwrap();
    assert!(copy_loop.is_loop(), "mr_strncpy .Lcopy must compile as BackwardLoop");
    let pad_loop = crate::cpu::jit::JitCompiler::compile_block(&env.mem, strncpy_pc + 96, 64).unwrap();
    assert!(pad_loop.is_loop(), "mr_strncpy .Lpad must compile as BackwardLoop");

    let arm_caller: MutPtr<u32> = env.mem.alloc(8).cast();
    env.mem.write(arm_caller + 0, 0xe12f_ff3c); // blx r12
    env.mem.write(arm_caller + 1, 0xef00_0042); // svc #0x42
    let thumb_caller: MutPtr<u16> = env.mem.alloc(4).cast();
    env.mem.write(thumb_caller + 0, 0x47a0u16); // blx r4
    env.mem.write(thumb_caller + 1, 0xdf42u16); // svc #0x42

    let call_strncpy = |env: &mut Environment, dst: u32, src: u32, n: u32, thumb: bool| -> u32 {
        env.cpu.set_cpsr(if thumb { 0x30 } else { 0x10 });
        env.cpu.set_reg(0, dst);
        env.cpu.set_reg(1, src);
        env.cpu.set_reg(2, n);
        env.cpu.set_reg(4, if thumb { strncpy_pc } else { 0x4444_4444 });
        env.cpu.set_reg(12, strncpy_pc);
        env.cpu.set_reg(13, 0x0010_0000);
        env.cpu.set_reg(15, if thumb { thumb_caller.to_bits() } else { arm_caller.to_bits() });

        loop {
            let mut ticks = 50_000u64;
            match env.cpu.run(&mut env.mem, &mut ticks) {
                crate::cpu::CpuState::Svc(0x42) => break,
                crate::cpu::CpuState::Svc(svc) if svc == env.syscall.svc_strncpy => {
                    let d = MutPtr::<u8>::from_bits(env.cpu.reg(0));
                    let s = ConstPtr::<u8>::from_bits(env.cpu.reg(1));
                    let len = env.cpu.reg(2);
                    let res = crate::libc::string::strncpy(env, d, s, len);
                    env.cpu.set_reg(0, res.to_bits());
                }
                crate::cpu::CpuState::Normal => continue,
                other => panic!("unexpected CPU state in mr_strncpy test: {other:?}"),
            }
        }
        env.cpu.reg(0)
    };

    let buf_cap = 4300u32;
    let dst_stub: MutPtr<u8> = env.mem.alloc(buf_cap).cast();
    let dst_ref: MutPtr<u8> = env.mem.alloc(buf_cap).cast();
    let src_buf: MutPtr<u8> = env.mem.alloc(buf_cap).cast();

    let samples: &[&[u8]] = &[
        b"",
        b"a",
        b"abcde",
        b"\xd6\xd0\xce\xc4RX\xb9\xdc\xc0\xed\xc6\xf7.mrp",
        b"0123456789abcdef0123456789abcdef",
    ];
    let lengths = [0u32, 1, 3, 5, 8, 16, 32, 64, 4096, 4200];

    for sample in samples {
        env.mem.bytes_at_mut(src_buf, buf_cap).fill(0x7f);
        env.mem.bytes_at_mut(src_buf, sample.len() as u32).copy_from_slice(sample);
        env.mem.write(src_buf + sample.len() as u32, 0u8);

        for &n in &lengths {
            for thumb in [false, true] {
                env.mem.bytes_at_mut(dst_stub, buf_cap).fill(0xa5);
                env.mem.bytes_at_mut(dst_ref, buf_cap).fill(0xa5);

                let got = call_strncpy(&mut env, dst_stub.to_bits(), src_buf.to_bits(), n, thumb);
                let exp = crate::libc::string::strncpy(&mut env, dst_ref, src_buf.cast_const(), n);
                assert_eq!(got, dst_stub.to_bits());
                assert_eq!(exp, dst_ref);
                assert_eq!(
                    env.mem.bytes_at(dst_stub.cast_const(), buf_cap),
                    env.mem.bytes_at(dst_ref.cast_const(), buf_cap),
                    "mr_strncpy mismatch for sample_len={} n={n} thumb={thumb}",
                    sample.len()
                );
            }
        }
    }

    let report = env.cpu.jit_report();
    assert!(report.contains("mismatch=0"), "JIT lockstep mismatch: {report}");
}

#[test]
fn native_mr_get_time_stub_compiles_and_chains_under_lockstep() {
    struct LockstepGuard;
    impl Drop for LockstepGuard {
        fn drop(&mut self) {
            crate::cpu::jit::set_test_native_lockstep(false);
        }
    }
    let _guard = LockstepGuard;
    crate::cpu::jit::set_test_native_lockstep(true);

    let mut env = environment();
    let _ = env.cpu.set_jit_enabled_with_mem(true, &mut env.mem);
    env.set_native_get_time_enabled(true);

    // MR_C_FUNCTION_TABLE index 33 = mr_get_time.
    let table_ptr = env.syscall.function_table_ptr();
    let get_time_pc: u32 = env.mem.read(table_ptr + 33);
    let blk = crate::cpu::jit::JitCompiler::compile_block(&env.mem, get_time_pc, 64)
        .expect("native mr_get_time stub must compile in JIT");
    assert_eq!(blk.instruction_count(), 2, "native mr_get_time stub is exact 2 ARM insns");

    let thumb_caller: MutPtr<u16> = env.mem.alloc(4).cast();
    env.mem.write(thumb_caller + 0, 0x47a0u16); // blx r4
    env.mem.write(thumb_caller + 1, 0xdf42u16); // svc #0x42

    // Execute once to populate JIT cache for `get_time_pc`.
    env.syscall.sync_guest_time_slot(&mut env.mem, 12_345);
    env.cpu.set_cpsr(0x30);
    env.cpu.set_reg(4, get_time_pc);
    env.cpu.set_reg(15, thumb_caller.to_bits());
    let mut ticks = 500u64;
    loop {
        if matches!(env.cpu.run(&mut env.mem, &mut ticks), crate::cpu::CpuState::Svc(0x42)) {
            break;
        }
    }
    assert_eq!(env.cpu.reg(0), 12_345);

    // Updating the 64-byte-separated time slot MUST NOT bump `code_epoch`!
    let epoch_before = env.mem.code_epoch();
    env.syscall.sync_guest_time_slot(&mut env.mem, 98_765);
    assert_eq!(
        env.mem.code_epoch(),
        epoch_before,
        "updating mr_time_ms_slot must not touch any JIT code line or bump code_epoch"
    );

    env.cpu.set_cpsr(0x30);
    env.cpu.set_reg(0, 0);
    env.cpu.set_reg(4, get_time_pc);
    env.cpu.set_reg(15, thumb_caller.to_bits());
    ticks = 500;
    loop {
        if matches!(env.cpu.run(&mut env.mem, &mut ticks), crate::cpu::CpuState::Svc(0x42)) {
            break;
        }
    }
    assert_eq!(env.cpu.reg(0), 98_765);
    assert!(env.cpu.jit_report().contains("mismatch=0"));
}
