use super::*;
use crate::mem::LINEAR_MEMORY_SIZE;
use std::panic::{catch_unwind, AssertUnwindSafe};

fn environment(buffer: u32, width: i32, height: i32) -> Environment {
    struct Host;
    impl crate::hosted::Host for Host {
        fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
    }
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("skymrp-graphics-pointer-{}-{}", std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let mut package = b"MRPG".to_vec();
    package.extend_from_slice(&232u32.to_le_bytes());
    package.resize(240, 0);
    package[8..12].copy_from_slice(&240u32.to_le_bytes());
    let path = dir.join("probe.mrp");
    std::fs::write(&path, package).unwrap();
    let options = crate::options::Options::default();
    let window = crate::window::Window::hosted(Box::new(Host), &options);
    let mut env = Environment::with_window(path, options, window).unwrap();
    env.mythroad.state.mr_screen_buf.set(&mut env.mem, Ptr::from_bits(buffer));
    env.mythroad.state.mr_screen_w.set(&mut env.mem, width);
    env.mythroad.state.mr_screen_h.set(&mut env.mem, height);
    env
}

#[test]
fn unaligned_copy_and_transparent_preserve_sequential_overlap() {
    for rop in [2, 6, 0x402, 0x406] {
        for (source, destination) in [(0x10001, 0x10003), (0x10003, 0x10001), (0x10001, 0x10001), (0x10001, 0x10002), (0x10001, 0x10009)] {
            let mut env = environment(destination, 4, 2);
            let start = 0x10000;
            let initial: Vec<u8> = (0..32).map(|x| x as u8).collect();
            env.mem.bytes_at_mut(Ptr::from_bits(start), 32).copy_from_slice(&initial);
            let mut expected = initial;
            for row in 0..2 {
                for col in 0..3 {
                    let s = (source - start) as usize + (row * 4 + col) * 2;
                    // Transformed mode zero uses packed width rather than mw.
                    let s = if rop > 0x400 { (source - start) as usize + (row * 3 + col) * 2 } else { s };
                    let d = (destination - start) as usize + (row * 4 + col) * 2;
                    let pixel = [expected[s], expected[s + 1]];
                    if rop & 0x3ff == 2 || u16::from_ne_bytes(pixel) != 0x0201 {
                        expected[d..d + 2].copy_from_slice(&pixel);
                    }
                }
            }
            draw_bitmap(&mut env, Ptr::from_bits(source), 0, 0, 3, 2, rop, 0x0201, 0, 0, 4);
            assert_eq!(env.mem.bytes_at(Ptr::<u8, false>::from_bits(start), 32), expected, "rop={rop}, src={source:x}, dst={destination:x}");
        }
    }
}

#[test]
fn transformed_copy_rotation_and_flip_keep_forward_overlap() {
    let mut env = environment(0x10003, 2, 2);
    let source: MutPtr<u16> = Ptr::from_bits(0x10001);
    for (index, pixel) in [1u16, 2, 3, 4, 5].into_iter().enumerate() {
        env.mem.write(source + index as u32, pixel);
    }
    // Mode 2 plus flip maps each row right-to-left. Overlapping stores must
    // affect later reads exactly as in the sequential implementation.
    draw_bitmap(&mut env, source, 0, 0, 2, 2, (6 << MR_TILE_SHIFT) | 2, 0, 0, 0, 2);
    let actual: Vec<u16> = (0..5).map(|i| env.mem.read(source + i)).collect();
    assert_eq!(actual, [1, 2, 1, 4, 1]);
}

#[test]
fn last_pixel_rows_do_not_advance_host_pointers_past_memory() {
    for rop in [2, 6, 0x402, 0x406] {
        let mut env = environment(LINEAR_MEMORY_SIZE - 2, 100, 1);
        let source = Ptr::from_bits(LINEAR_MEMORY_SIZE - 4);
        env.mem.write(source, 0x1234u16);
        draw_bitmap(&mut env, source, 0, 0, 1, 1, rop, 0, 0, 0, 100);
        assert_eq!(env.mem.read::<u16, true>(Ptr::from_bits(LINEAR_MEMORY_SIZE - 2)), 0x1234);
        draw_rect(&mut env, 0, 0, 1, 1, 255, 0, 0);
        assert_eq!(env.mem.read::<u16, true>(Ptr::from_bits(LINEAR_MEMORY_SIZE - 2)), 0xf800);
    }
}

#[test]
fn unaligned_rect_clipping_and_extreme_dimensions() {
    let mut env = environment(0x10001, 4, 3);
    draw_rect(&mut env, -1, -1, 3, 3, 255, 0, 0);
    for y in 0..3 {
        for x in 0..4 {
            let actual: u16 = env.mem.read(Ptr::<u16, true>::from_bits(0x10001 + (y * 4 + x) * 2));
            assert_eq!(actual, if x < 2 && y < 2 { 0xf800 } else { 0 });
        }
    }
    draw_rect(&mut env, 1, 1, i32::MAX, i32::MAX, 0, 255, 0);
    assert_eq!(env.mem.read::<u16, true>(Ptr::from_bits(0x10001 + 22)), 0x07e0);
}

#[test]
fn invalid_addresses_and_geometry_fault_instead_of_wrapping() {
    for address in [LINEAR_MEMORY_SIZE - 1, LINEAR_MEMORY_SIZE, u32::MAX - 1, u32::MAX] {
        for rop in [2, 6, 0x402, 0x406] {
            let mut env = environment(0x10001, 1, 1);
            assert!(catch_unwind(AssertUnwindSafe(|| draw_bitmap(&mut env, Ptr::from_bits(address), 0, 0, 1, 1, rop, 0, 0, 0, 1))).is_err());
            let mut env = environment(address, 1, 1);
            env.mem.write(Ptr::from_bits(0x10001), 1u16);
            assert!(catch_unwind(AssertUnwindSafe(|| draw_bitmap(&mut env, Ptr::from_bits(0x10001), 0, 0, 1, 1, rop, 0, 0, 0, 1))).is_err());
        }
        let mut env = environment(address, 1, 1);
        assert!(catch_unwind(AssertUnwindSafe(|| draw_rect(&mut env, 0, 0, 1, 1, 1, 2, 3))).is_err());
        assert!(catch_unwind(AssertUnwindSafe(|| draw_point(&mut env, 0, 0, 1))).is_err());
    }
    let mut env = environment(0x10001, i32::MAX, i32::MAX);
    assert!(catch_unwind(AssertUnwindSafe(|| draw_point(&mut env, 1, 3, 1))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| draw_rect(&mut env, 1, 3, 1, 1, 1, 2, 3))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| draw_bitmap(&mut env, Ptr::from_bits(0x10001), 1, 3, 1, 1, 2, 0, 0, 0, 1))).is_err());
    assert_eq!(transformed_bitmap_source_offset(0, false, 65534, 65534, 65535, 65535), Some(65535u32 * 65535 - 1));
}

#[test]
fn null_guest_buffers_are_noops() {
    let mut env = environment(0, 4, 4);
    draw_point(&mut env, 1, 1, 0xffff);
    draw_rect(&mut env, 0, 0, 4, 4, 255, 255, 255);
    for rop in [2, 6, 0x402, 0x406] {
        draw_bitmap(&mut env, Ptr::from_bits(u32::MAX), 0, 0, 1, 1, rop, 0, 0, 0, 1);
    }
    assert_eq!(env.mem.bytes_at(Ptr::<u8, false>::null(), 32), &[0; 32]);
    env.mythroad.state.mr_screen_buf.set(&mut env.mem, Ptr::from_bits(u32::MAX));
    draw_bitmap(&mut env, Ptr::null(), 0, 0, 1, 1, 2, 0, 0, 0, 1);
}

#[test]
fn draw_point_real_svc_uses_checked_unaligned_reference() {
    for buffer in [0, 0x10001, LINEAR_MEMORY_SIZE - 2, LINEAR_MEMORY_SIZE - 1, u32::MAX] {
        let mut env = environment(buffer, 1, 1);
        let code: MutPtr<u32> = env.mem.alloc(8).cast();
        env.mem.write(code, 0xef000000u32 | env.syscall.svc_draw_point);
        env.mem.write(code + 1, 0xe12fff1eu32); // BX LR
        env.cpu.set_reg(0, 0);
        env.cpu.set_reg(1, 0);
        env.cpu.set_reg(2, 0x1234);
        let entry = crate::abi::GuestFunction::from_addr_with_thumb_bit(code.to_bits());
        let result = catch_unwind(AssertUnwindSafe(|| entry.call(&mut env)));
        if buffer > LINEAR_MEMORY_SIZE - 2 {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap(), Ok(()));
            assert_eq!(env.mem.read::<u16, true>(Ptr::from_bits(buffer)), if buffer == 0 { 0 } else { 0x1234 });
        }
    }
}
