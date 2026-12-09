/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use std::sync::OnceLock;

use crate::abi::GuestArg;
use crate::font;
use crate::libc;
use crate::mem::{guest_size_of, ConstPtr, Memory, MutPtr, MutVoidPtr, Ptr, SafeRead};
use crate::Environment;

use super::{MrResult, MrRunState};

static TRACE_GFX: OnceLock<bool> = OnceLock::new();

#[inline]
fn trace_gfx_enabled() -> bool {
    *TRACE_GFX.get_or_init(|| std::env::var_os("MRP_TRACE_GFX").is_some())
}

#[inline]
fn rect_byte_span(
    base: u32,
    stride: u64,
    x: u64,
    y: u64,
    w: u64,
    h: u64,
) -> Option<(u64, u64)> {
    debug_assert!(w > 0 && h > 0);
    let first_px = y.checked_mul(stride)?.checked_add(x)?;
    let last_px = y
        .checked_add(h - 1)?
        .checked_mul(stride)?
        .checked_add(x.checked_add(w)?)?;
    let start = u64::from(base).checked_add(first_px.checked_mul(2)?)?;
    let end = u64::from(base).checked_add(last_px.checked_mul(2)?)?;
    (end <= crate::mem::LINEAR_MEMORY_SIZE as u64).then_some((start, end))
}

#[inline(always)]
fn scale_rgb565_pixel(pixel: u16, perr: u32, perg: u32, perb: u32) -> u16 {
    let pixel = u32::from(pixel);
    let r = (((pixel & 0xf800) * perr) >> 8) & 0xf800;
    let g = (((pixel & 0x07e0) * perg) >> 8) & 0x07e0;
    let b = (((pixel & 0x001f) * perb) >> 8) & 0x001f;
    (r | g | b) as u16
}

#[inline(always)]
fn gray_rgb565_pixel(src_pixel: u16) -> u16 {
    let r = u32::from((src_pixel >> 11) & 0x1f);
    let g = u32::from((src_pixel >> 5) & 0x3f);
    let b = u32::from(src_pixel & 0x1f);
    // Fixed-point equivalent of 0.299*r + 0.587*g + 0.114*b (Q16, zero f64).
    let gray = (19595 * r + 38470 * g + 7471 * b) >> 16;
    make_rgb565(gray, gray, gray)
}

enum TextBuf {
    Inline { buf: [u16; 256], len: usize },
    Heap(Vec<u16>),
}

impl TextBuf {
    #[inline]
    fn new() -> Self {
        Self::Inline {
            buf: [0; 256],
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, ch: u16) {
        match self {
            Self::Inline { buf, len } => {
                if *len < buf.len() {
                    buf[*len] = ch;
                    *len += 1;
                } else {
                    let mut vec = Vec::with_capacity(512);
                    vec.extend_from_slice(buf);
                    vec.push(ch);
                    *self = Self::Heap(vec);
                }
            }
            Self::Heap(vec) => vec.push(ch),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u16] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

/// Decode a NUL-terminated GBK guest string into UTF-16 code units without
/// touching the guest heap (`mr_malloc`/`mr_free`), matching `encoding::c2u(..., false)`.
fn decode_gbk_to_u16(mem: &Memory, pc_text: ConstPtr<u8>) -> TextBuf {
    let mut out = TextBuf::new();
    if pc_text.is_null() {
        return out;
    }
    let start = pc_text.to_bits() as usize;
    let mem_len = crate::mem::LINEAR_MEMORY_SIZE as usize;
    if start >= mem_len {
        return out;
    }
    let bytes = unsafe { std::slice::from_raw_parts(mem.as_ptr().add(start), mem_len - start) };
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 == 0 {
            break;
        }
        if b0 < 0x80 {
            out.push(u16::from(b0));
            i += 1;
        } else {
            if i + 1 >= bytes.len() {
                out.push(0x3000);
                break;
            }
            let b1 = bytes[i + 1];
            if b1 == 0 {
                out.push(0x3000);
                break;
            }
            let pair = [b0, b1];
            let (text, had_errors) = encoding_rs::GBK.decode_without_bom_handling(&pair);
            let ch = if !had_errors {
                let mut chars = text.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if u32::from(c) <= u32::from(u16::MAX) => c as u16,
                    _ => 0x3000,
                }
            } else {
                0x3000
            };
            out.push(ch);
            i += 2;
        }
    }
    out
}

#[cfg(all(test, feature = "embedded"))]
#[path = "graphics_pointer_tests.rs"]
mod graphics_pointer_tests;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MrBitmap {
    pub w: u16,
    pub h: u16,
    pub buflen: u32,
    pub type_: u32,
    pub p: MutPtr<u16>,
}

unsafe impl SafeRead for MrBitmap {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MrBitmapDraw {
    pub p: MutPtr<u16>,
    pub w: u16,
    pub h: u16,
    pub x: u16,
    pub y: u16,
}

unsafe impl SafeRead for MrBitmapDraw {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MrTransMatrix {
    pub a: i16,
    pub b: i16,
    pub c: i16,
    pub d: i16,
    pub rop: u16,
}

unsafe impl SafeRead for MrTransMatrix {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MrTransBitmap {
    pub p_data: MutVoidPtr,
    pub width: i32,
    pub height: i32,
    pub max_width: i32,
    pub trans_color: u16,
    pub p_matrix: MutPtr<i16>,
    pub mark_count: i32,
    pub p_zion: MutPtr<u8>,
}

unsafe impl SafeRead for MrTransBitmap {}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MrScreenRect {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
}

impl GuestArg for MrScreenRect {
    const REG_COUNT: usize = 2;

    fn from_regs(regs: &[u32]) -> Self {
        Self {
            x: regs[0] as u16,
            y: (regs[0] >> 16) as u16,
            w: regs[1] as u16,
            h: (regs[1] >> 16) as u16,
        }
    }

    fn to_regs(self, regs: &mut [u32]) {
        regs[0] = u32::from(self.x) | (u32::from(self.y) << 16);
        regs[1] = u32::from(self.w) | (u32::from(self.h) << 16);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MrColour {
    r: u8,
    g: u8,
    b: u8,
}

impl GuestArg for MrColour {
    const REG_COUNT: usize = 1;

    fn from_regs(regs: &[u32]) -> Self {
        Self {
            r: regs[0] as u8,
            g: (regs[0] >> 8) as u8,
            b: (regs[0] >> 16) as u8,
        }
    }

    fn to_regs(self, regs: &mut [u32]) {
        regs[0] = u32::from(self.r) | (u32::from(self.g) << 8) | (u32::from(self.b) << 16);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MrJGraphicsMutableValues {
    pub clip_x: i32,
    pub clip_y: i32,
    pub clip_width: i32,
    pub clip_height: i32,
    pub clip_x_right: i32,
    pub clip_y_bottom: i32,
    pub translate_x: i32,
    pub translate_y: i32,
    pub font: i32,
    pub color_r: u8,
    pub color_g: u8,
    pub color_b: u8,
    pub color_565: u16,
}

unsafe impl SafeRead for MrJGraphicsMutableValues {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MrJGraphicsContext {
    pub mutable_values: MrJGraphicsMutableValues,
    pub screen_buffer: MutPtr<u16>,
    pub screen_width: i32,
    pub screen_height: i32,
    pub flag: i32,
    pub real_screen_buffer: MutPtr<u16>,
    pub real_screen_width: i32,
    pub real_screen_height: i32,
}

unsafe impl SafeRead for MrJGraphicsContext {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MrJImage {
    pub data: MutPtr<u16>,
    pub width: u16,
    pub height: u16,
    pub trans: u8,
    pub transcolor: u16,
}

unsafe impl SafeRead for MrJImage {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MrTile {
    pub x: i16,
    pub y: i16,
    pub w: u16,
    pub h: u16,
    pub x1: i16,
    pub y1: i16,
    pub x2: i16,
    pub y2: i16,
    pub tilew: u16,
    pub tileh: u16,
}

unsafe impl SafeRead for MrTile {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MrSprite {
    pub h: u16,
}

unsafe impl SafeRead for MrSprite {}

#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BitmapRasterOp {
    Or = 0,
    Xor = 1,
    Copy = 2,
    Not = 3,
    MergeNot = 4,
    AndNot = 5,
    Transparent = 6,
    And = 7,
    Gray = 8,
    Reverse = 9,
}

impl TryFrom<u16> for BitmapRasterOp {
    type Error = ();

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Or),
            1 => Ok(Self::Xor),
            2 => Ok(Self::Copy),
            3 => Ok(Self::Not),
            4 => Ok(Self::MergeNot),
            5 => Ok(Self::AndNot),
            6 => Ok(Self::Transparent),
            7 => Ok(Self::And),
            8 => Ok(Self::Gray),
            9 => Ok(Self::Reverse),
            _ => Err(()),
        }
    }
}

const MR_SPRITE_INDEX_MASK: u16 = 0x03ff;
const MR_SPRITE_TRANSPARENT: u16 = 0x0400;
const MR_TILE_SHIFT: u16 = 11;

fn transformed_bitmap_source_offset(
    mode: u16,
    flip: bool,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<u32> {
    let (source_x, source_y) = match (mode, flip) {
        (0, false) => (x, y),
        (0, true) => (x, h - 1 - y),
        (1, false) => (w - 1 - y, x),
        (1, true) => (w - 1 - y, h - 1 - x),
        (2, false) => (w - 1 - x, h - 1 - y),
        (2, true) => (w - 1 - x, y),
        (3, false) => (y, h - 1 - x),
        (3, true) => (y, x),
        _ => return None,
    };

    if source_x < 0 || source_x >= w || source_y < 0 || source_y >= h {
        return None;
    }

    Some(source_y as u32 * w as u32 + source_x as u32)
}

// Widen before multiplying: guest dimensions must never wrap an invalid address
// back into linear memory. Memory::read/write retain checked, unaligned access.
fn pixel_ptr(base: MutPtr<u16>, offset: u64) -> MutPtr<u16> {
    let address = offset.checked_mul(2).and_then(|n| n.checked_add(u64::from(base.to_bits())));
    match address.and_then(|n| u32::try_from(n).ok()) {
        Some(address) => MutPtr::from_bits(address),
        None => crate::mem::Memory::bounds_check_fail(base.to_bits(), 2),
    }
}

pub(super) fn mr_draw_bitmap(
    env: &mut Environment,
    bmp: MutPtr<u16>,
    x: i16,
    y: i16,
    w: u16,
    h: u16,
) {
    if bmp.is_null() || w == 0 || h == 0 {
        return;
    }

    let screen_w_i32 = env.mythroad.state.mr_screen_w.get(&env.mem);
    let screen_h_i32 = env.mythroad.state.mr_screen_h.get(&env.mem);
    if screen_w_i32 <= 0 || screen_h_i32 <= 0 {
        return;
    }

    let screen_w = screen_w_i32 as u32;
    let screen_h = screen_h_i32 as u32;
    let expected_len = (screen_w as usize) * (screen_h as usize) * 2;
    if env.mythroad.display_buf.len() != expected_len {
        env.mythroad.display_buf.resize(expected_len, 0);
    }

    let x = i32::from(x);
    let y = i32::from(y);
    let w = i32::from(w);
    let h = i32::from(h);
    if x >= screen_w_i32 || y >= screen_h_i32 || w <= 0 || h <= 0 {
        return;
    }

    let x_start = x.max(0) as usize;
    let y_start = y.max(0) as usize;
    let x_end = ((x + w).min(screen_w_i32) as usize).max(x_start);
    let y_end = ((y + h).min(screen_h_i32) as usize).max(y_start);
    let copy_w = x_end.saturating_sub(x_start);
    if copy_w == 0 || y_start >= y_end {
        return;
    }

    let screen_buf = env.mythroad.state.mr_screen_buf.get(&env.mem);
    let is_screen = bmp == screen_buf;
    let stride = if is_screen { screen_w as usize } else { w as usize };
    let line_bytes = copy_w * 2;
    let mem_ptr = env.mem.as_ptr();

    // Fast path: full-width contiguous block copy (eliminates 320 per-row copies).
    if x_start == 0 && copy_w == screen_w as usize && stride == screen_w as usize {
        let total_bytes = (y_end - y_start) * line_bytes;
        let src_first_row = if is_screen { y_start } else { 0 };
        if let (Some(src_byte), Some(dst_byte)) = (
            (bmp.to_bits() as usize).checked_add(src_first_row * line_bytes),
            Some(y_start * line_bytes),
        ) {
            if src_byte
                .checked_add(total_bytes)
                .is_some_and(|end| end <= crate::mem::LINEAR_MEMORY_SIZE as usize)
                && dst_byte
                    .checked_add(total_bytes)
                    .is_some_and(|end| end <= env.mythroad.display_buf.len())
            {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        mem_ptr.add(src_byte),
                        env.mythroad.display_buf.as_mut_ptr().add(dst_byte),
                        total_bytes,
                    );
                }
            }
        }
    } else {
        for row in y_start..y_end {
            let src_row = if is_screen { row } else { row - y_start };
            let src_col = if is_screen { x_start } else { 0 };
            let Some(src_byte) =
                (bmp.to_bits() as usize).checked_add((src_row * stride + src_col) * 2)
            else {
                continue;
            };
            let dst_byte = (row * (screen_w as usize) + x_start) * 2;

            if src_byte
                .checked_add(line_bytes)
                .is_some_and(|end| end <= crate::mem::LINEAR_MEMORY_SIZE as usize)
                && dst_byte
                    .checked_add(line_bytes)
                    .is_some_and(|end| end <= env.mythroad.display_buf.len())
            {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        mem_ptr.add(src_byte),
                        env.mythroad.display_buf.as_mut_ptr().add(dst_byte),
                        line_bytes,
                    );
                }
            }
        }
    }

    if let Some(ref mut editbox) = env.mythroad.editbox {
        // Keep the latest game frame ready for when the modal EditBox closes,
        // without clobbering the active on-screen EditBox overlay.
        editbox.update_background(&env.mythroad.display_buf);
        return;
    }
    env.window.refresh(&env.mythroad.display_buf, screen_w, screen_h);
}

pub(crate) fn mr_get_char_bitmap(
    env: &mut Environment,
    ch: u16,
    font_size: u16,
    width: MutPtr<i32>,
    height: MutPtr<i32>,
) -> ConstPtr<u8> {
    log_dbg!(
        "Mythroad: mr_getCharBitmap(ch={ch}, fontSize={font_size}, width={:#x}, height={:#x})",
        width.to_bits(),
        height.to_bits()
    );

    font::get_char_bitmap(env, ch, font_size, width, height)
}

pub(crate) fn mr_get_screen_info(env: &mut Environment, screen_info: MutPtr<u32>) -> i32 {
    log_dbg!("Mythroad: mr_getScreenInfo(s={:#x})", screen_info.to_bits());

    if screen_info.is_null()
        || screen_info
            .to_bits()
            .checked_add(12)
            .is_none_or(|end| end > crate::mem::LINEAR_MEMORY_SIZE)
    {
        return MrResult::Failed as i32;
    }

    env.mem
        .write(screen_info, env.mythroad.state.sysinfo.screen_width as u32);
    env.mem.write(
        screen_info + 1,
        env.mythroad.state.sysinfo.screen_height as u32,
    );
    env.mem.write(
        screen_info + 2,
        env.mythroad.state.sysinfo.screen_bits as u32,
    );

    MrResult::Success as i32
}

pub(crate) fn disp_up_ex(env: &mut Environment, x: i16, y: i16, w: u16, h: u16) -> i32 {
    log_dbg!("Mythroad: _DispUpEx(x={x}, y={y}, w={w}, h={h})");

    if env.mythroad.state.mr_state.get(&env.mem) == MrRunState::Run as u32 {
        let screen_buf = env.mythroad.state.mr_screen_buf.get(&env.mem);
        mr_draw_bitmap(env, screen_buf, x, y, w, h);
    }

    MrResult::Success as i32
}

#[inline]
pub(crate) fn draw_point(env: &mut Environment, x: i16, y: i16, native_color: u16) {
    log_dbg!("Mythroad: _DrawPoint(x={x}, y={y}, native_color={native_color})");

    let state = &env.mythroad.state;

    let screen_buf = state.mr_screen_buf.get(&env.mem);
    let screen_w = state.mr_screen_w.get(&env.mem);
    let screen_h = state.mr_screen_h.get(&env.mem);
    let (x, y) = (i32::from(x), i32::from(y));

    if screen_buf.is_null() || x < 0 || y < 0 || x >= screen_w || y >= screen_h {
        return;
    }

    let offset = screen_w as u64 * y as u64 + x as u64;
    let byte_offset = (screen_buf.to_bits() as u64) + offset * 2;
    if byte_offset + 2 <= crate::mem::LINEAR_MEMORY_SIZE as u64 && (byte_offset & 1) == 0 {
        unsafe {
            *(env.mem.raw_data_ptr_mut().add(byte_offset as usize) as *mut u16) = native_color;
        }
    } else {
        env.mem.write(pixel_ptr(screen_buf, offset), native_color);
    }
}

#[inline]
fn make_rgb565(r: u32, g: u32, b: u32) -> u16 {
    (((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3)) as u16
}

pub(crate) fn draw_bitmap(
    env: &mut Environment,
    p: MutPtr<u16>,
    x: i16,
    y: i16,
    w: u16,
    h: u16,
    rop: u16,
    transcolor: u16,
    sx: i16,
    sy: i16,
    mw: i16,
) {
    log_dbg!(
        "Mythroad: _DrawBitmap(p={:#x}, x={x}, y={y}, w={w}, h={h}, rop={rop}, transcolor={transcolor:#x}, sx={sx}, sy={sy}, mw={mw})",
        p.to_bits()
    );

    let screen_buf: MutPtr<u16> = env.mythroad.state.mr_screen_buf.get(&env.mem);
    let screen_w = env.mythroad.state.mr_screen_w.get(&env.mem);
    let screen_h = env.mythroad.state.mr_screen_h.get(&env.mem);

    let mut x = i32::from(x);
    let mut y = i32::from(y);
    let mut w = i32::from(w);
    let mut h = i32::from(h);
    let mut sx = i32::from(sx);
    let mut sy = i32::from(sy);
    let mw = i32::from(mw);

    if p.is_null() || screen_buf.is_null() || screen_w <= 0 || screen_h <= 0 || w == 0 || h == 0 {
        return;
    }

    if rop > MR_SPRITE_TRANSPARENT {
        let Ok(bitmap_rop) = BitmapRasterOp::try_from(rop & MR_SPRITE_INDEX_MASK) else {
            return;
        };
        if !matches!(
            bitmap_rop,
            BitmapRasterOp::Copy | BitmapRasterOp::Transparent
        ) {
            return;
        }

        let min_x = x.max(0);
        let min_y = y.max(0);
        let max_x = (x + w).min(screen_w);
        let max_y = (y + h).min(screen_h);
        if min_x >= max_x || min_y >= max_y {
            return;
        }

        let mode = (rop >> MR_TILE_SHIFT) & 0x3;
        let flip = ((rop >> MR_TILE_SHIFT) & 0x4) != 0;

        if (p.to_bits() & 1 == 0) && (screen_buf.to_bits() & 1 == 0) {
            let dest_w = (max_x - min_x) as usize;
            let dest_h = (max_y - min_y) as usize;
            let src_x = (min_x - x) as usize;
            let src_y = (min_y - y) as usize;
            let w_pitch = w as usize;
            let h_usize = h as usize;
            let screen_w_usize = screen_w as usize;

            let dst_span = rect_byte_span(
                screen_buf.to_bits(),
                screen_w as u64,
                min_x as u64,
                min_y as u64,
                dest_w as u64,
                dest_h as u64,
            );
            let src_span = match (bitmap_rop, mode, flip) {
                (BitmapRasterOp::Transparent, _, _) | (BitmapRasterOp::Copy, 0, false) => {
                    rect_byte_span(
                        p.to_bits(),
                        w as u64,
                        src_x as u64,
                        src_y as u64,
                        dest_w as u64,
                        dest_h as u64,
                    )
                }
                (BitmapRasterOp::Copy, 0, true) => rect_byte_span(
                    p.to_bits(),
                    w as u64,
                    src_x as u64,
                    (h_usize - (src_y + dest_h)) as u64,
                    dest_w as u64,
                    dest_h as u64,
                ),
                (BitmapRasterOp::Copy, 2, false) => rect_byte_span(
                    p.to_bits(),
                    w as u64,
                    (w_pitch - (src_x + dest_w)) as u64,
                    (h_usize - (src_y + dest_h)) as u64,
                    dest_w as u64,
                    dest_h as u64,
                ),
                (BitmapRasterOp::Copy, 2, true) => rect_byte_span(
                    p.to_bits(),
                    w as u64,
                    (w_pitch - (src_x + dest_w)) as u64,
                    src_y as u64,
                    dest_w as u64,
                    dest_h as u64,
                ),
                (BitmapRasterOp::Copy, 1 | 3, _) => rect_byte_span(
                    p.to_bits(),
                    w as u64,
                    0,
                    0,
                    w as u64,
                    h as u64,
                ),
                _ => None,
            };

            if let (Some((src_start, src_end)), Some((dst_start, dst_end))) = (src_span, dst_span) {
                let overlap = src_start < dst_end && dst_start < src_end;
                if !overlap {
                    let p_bits = p.to_bits() as usize;
                    let screen_bits = screen_buf.to_bits() as usize;
                    let p_idx = p_bits / 2;
                    let screen_idx = screen_bits / 2;
                    let min_x_usize = min_x as usize;
                    let min_y_usize = min_y as usize;

                    env.mem
                        .note_write(dst_start as u32, (dst_end - dst_start) as u32);

                    match (bitmap_rop, mode, flip) {
                        (BitmapRasterOp::Transparent, _, _) => {
                            let src_u16 = env.mem.as_ptr().cast::<u16>();
                            let dst_u16 = env.mem.raw_data_ptr_mut().cast::<u16>();
                            for r in 0..dest_h {
                                let src_row_idx = p_idx + (src_y + r) * w_pitch + src_x;
                                let dst_row_idx =
                                    screen_idx + (min_y_usize + r) * screen_w_usize + min_x_usize;
                                unsafe {
                                    blit_transparent_row(
                                        src_u16.add(src_row_idx),
                                        dst_u16.add(dst_row_idx),
                                        dest_w,
                                        transcolor,
                                    );
                                }
                            }
                            return;
                        }
                        (BitmapRasterOp::Copy, 0, false) => {
                            let line_bytes = dest_w * 2;
                            let src_base = env.mem.as_ptr();
                            let dst_base = env.mem.raw_data_ptr_mut();
                            for r in 0..dest_h {
                                let src_off = p_bits + ((src_y + r) * w_pitch + src_x) * 2;
                                let dst_off = screen_bits
                                    + ((min_y_usize + r) * screen_w_usize + min_x_usize) * 2;
                                unsafe {
                                    std::ptr::copy_nonoverlapping(
                                        src_base.add(src_off),
                                        dst_base.add(dst_off),
                                        line_bytes,
                                    );
                                }
                            }
                            return;
                        }
                        (BitmapRasterOp::Copy, 0, true) => {
                            let line_bytes = dest_w * 2;
                            let src_base = env.mem.as_ptr();
                            let dst_base = env.mem.raw_data_ptr_mut();
                            for r in 0..dest_h {
                                let src_row = h_usize - 1 - (src_y + r);
                                let src_off = p_bits + (src_row * w_pitch + src_x) * 2;
                                let dst_off = screen_bits
                                    + ((min_y_usize + r) * screen_w_usize + min_x_usize) * 2;
                                unsafe {
                                    std::ptr::copy_nonoverlapping(
                                        src_base.add(src_off),
                                        dst_base.add(dst_off),
                                        line_bytes,
                                    );
                                }
                            }
                            return;
                        }
                        (BitmapRasterOp::Copy, 2, flip_v) => {
                            let src_u16 = env.mem.as_ptr().cast::<u16>();
                            let dst_u16 = env.mem.raw_data_ptr_mut().cast::<u16>();
                            let rev_src_x = w_pitch - (src_x + dest_w);
                            for r in 0..dest_h {
                                let src_row = if flip_v {
                                    src_y + r
                                } else {
                                    h_usize - 1 - (src_y + r)
                                };
                                let src_row_idx = p_idx + src_row * w_pitch + rev_src_x;
                                let dst_row_idx =
                                    screen_idx + (min_y_usize + r) * screen_w_usize + min_x_usize;
                                unsafe {
                                    let src_slice =
                                        std::slice::from_raw_parts(src_u16.add(src_row_idx), dest_w);
                                    let dst_slice = std::slice::from_raw_parts_mut(
                                        dst_u16.add(dst_row_idx),
                                        dest_w,
                                    );
                                    for (dst_px, &src_px) in
                                        dst_slice.iter_mut().zip(src_slice.iter().rev())
                                    {
                                        *dst_px = src_px;
                                    }
                                }
                            }
                            return;
                        }
                        (BitmapRasterOp::Copy, 1 | 3, _) => {
                            let valid_h = dest_h.min(w_pitch.saturating_sub(src_y));
                            let valid_w = dest_w.min(h_usize.saturating_sub(src_x));
                            if valid_h == 0 || valid_w == 0 {
                                return;
                            }
                            let src_u16 = env.mem.as_ptr().cast::<u16>();
                            let dst_u16 = env.mem.raw_data_ptr_mut().cast::<u16>();
                            let y_rev = (mode == 1 && flip) || (mode == 3 && !flip);
                            for r in 0..valid_h {
                                let local_y = src_y + r;
                                let sx_col = if mode == 1 {
                                    w_pitch - 1 - local_y
                                } else {
                                    local_y
                                };
                                let dst_row_idx =
                                    screen_idx + (min_y_usize + r) * screen_w_usize + min_x_usize;
                                unsafe {
                                    let dst_slice = std::slice::from_raw_parts_mut(
                                        dst_u16.add(dst_row_idx),
                                        valid_w,
                                    );
                                    if y_rev {
                                        for (col, dst_px) in dst_slice.iter_mut().enumerate() {
                                            let sy_row = h_usize - 1 - (src_x + col);
                                            *dst_px = *src_u16.add(p_idx + sy_row * w_pitch + sx_col);
                                        }
                                    } else {
                                        for (col, dst_px) in dst_slice.iter_mut().enumerate() {
                                            let sy_row = src_x + col;
                                            *dst_px = *src_u16.add(p_idx + sy_row * w_pitch + sx_col);
                                        }
                                    }
                                }
                            }
                            return;
                        }
                        _ => {}
                    }
                }
            }
        }

        for dest_y in min_y..max_y {
            for dest_x in min_x..max_x {
                let local_x = dest_x - x;
                let local_y = dest_y - y;
                let source_offset = match bitmap_rop {
                    BitmapRasterOp::Transparent => local_y as u32 * w as u32 + local_x as u32,
                    BitmapRasterOp::Copy => {
                        let Some(offset) =
                            transformed_bitmap_source_offset(mode, flip, local_x, local_y, w, h)
                        else {
                            continue;
                        };
                        offset
                    }
                    _ => unreachable!(),
                };
                let src_pixel: u16 = env.mem.read(pixel_ptr(p, u64::from(source_offset)));
                if bitmap_rop == BitmapRasterOp::Copy || src_pixel != transcolor {
                    let dest_offset = dest_y as u64 * screen_w as u64 + dest_x as u64;
                    env.mem.write(pixel_ptr(screen_buf, dest_offset), src_pixel);
                }
            }
        }
        return;
    }

    if mw <= 0 || sx > mw - 1 || x + w <= 0 || x > screen_w - 1 || y > screen_h - 1 || y + h <= 0 {
        return;
    }

    if sx < 0 {
        sx = 0;
    }
    if sy < 0 {
        sy = 0;
    }

    if sx + w > mw - 1 {
        w = mw - sx;
    }
    if w == 0 {
        return;
    }

    if x < 0 {
        w += x;
        sx -= x;
        x = 0;
    }
    if y < 0 {
        h += y;
        sy -= y;
        y = 0;
    }
    if x + w > screen_w - 1 {
        w = screen_w - x;
    }
    if y + h > screen_h - 1 {
        h = screen_h - y;
    }
    if w <= 0 || h <= 0 {
        return;
    }

    let rop = BitmapRasterOp::try_from(rop).unwrap_or(BitmapRasterOp::Copy);

    let aligned = (p.to_bits() & 1 == 0) && (screen_buf.to_bits() & 1 == 0);
    let src_span = rect_byte_span(
        p.to_bits(),
        mw as u64,
        sx as u64,
        sy as u64,
        w as u64,
        h as u64,
    );
    let dst_span = rect_byte_span(
        screen_buf.to_bits(),
        screen_w as u64,
        x as u64,
        y as u64,
        w as u64,
        h as u64,
    );

    if aligned {
        if let (Some((src_start_byte, src_end_byte)), Some((dst_start_byte, dst_end_byte))) =
            (src_span, dst_span)
        {
            let overlap = src_start_byte < dst_end_byte && dst_start_byte < src_end_byte;
            if !overlap {
                let w_len = w as usize;
                let h_len = h as usize;
                let p_bits = p.to_bits() as usize;
                let screen_bits = screen_buf.to_bits() as usize;
                let p_idx = p_bits / 2;
                let screen_idx = screen_bits / 2;
                let mw_usize = mw as usize;
                let screen_w_usize = screen_w as usize;
                let sx_usize = sx as usize;
                let sy_usize = sy as usize;
                let x_usize = x as usize;
                let y_usize = y as usize;

                env.mem.note_write(
                    dst_start_byte as u32,
                    (dst_end_byte - dst_start_byte) as u32,
                );

                match rop {
                    BitmapRasterOp::Copy => {
                        let line_bytes = w_len * 2;
                        let src_base = env.mem.as_ptr();
                        let dst_base = env.mem.raw_data_ptr_mut();
                        if w_len == mw_usize
                            && w_len == screen_w_usize
                            && sx_usize == 0
                            && x_usize == 0
                        {
                            let src_off = p_bits + (sy_usize * mw_usize) * 2;
                            let dst_off = screen_bits + (y_usize * screen_w_usize) * 2;
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    src_base.add(src_off),
                                    dst_base.add(dst_off),
                                    line_bytes * h_len,
                                );
                            }
                        } else {
                            for row in 0..h_len {
                                let src_off =
                                    p_bits + ((sy_usize + row) * mw_usize + sx_usize) * 2;
                                let dst_off =
                                    screen_bits + ((y_usize + row) * screen_w_usize + x_usize) * 2;
                                unsafe {
                                    std::ptr::copy_nonoverlapping(
                                        src_base.add(src_off),
                                        dst_base.add(dst_off),
                                        line_bytes,
                                    );
                                }
                            }
                        }
                        return;
                    }
                    BitmapRasterOp::Transparent => {
                        let src_u16 = env.mem.as_ptr().cast::<u16>();
                        let dst_u16 = env.mem.raw_data_ptr_mut().cast::<u16>();
                        for row in 0..h_len {
                            let src_idx = p_idx + (sy_usize + row) * mw_usize + sx_usize;
                            let dst_idx = screen_idx + (y_usize + row) * screen_w_usize + x_usize;
                            unsafe {
                                blit_transparent_row(
                                    src_u16.add(src_idx),
                                    dst_u16.add(dst_idx),
                                    w_len,
                                    transcolor,
                                );
                            }
                        }
                        return;
                    }
                    BitmapRasterOp::Or
                    | BitmapRasterOp::Xor
                    | BitmapRasterOp::Not
                    | BitmapRasterOp::MergeNot
                    | BitmapRasterOp::AndNot
                    | BitmapRasterOp::And
                    | BitmapRasterOp::Gray
                    | BitmapRasterOp::Reverse => {
                        let src_u16 = env.mem.as_ptr().cast::<u16>();
                        let dst_u16 = env.mem.raw_data_ptr_mut().cast::<u16>();
                        for row in 0..h_len {
                            let src_idx = p_idx + (sy_usize + row) * mw_usize + sx_usize;
                            let dst_idx = screen_idx + (y_usize + row) * screen_w_usize + x_usize;
                            unsafe {
                                let src_row = std::slice::from_raw_parts(src_u16.add(src_idx), w_len);
                                let dst_row =
                                    std::slice::from_raw_parts_mut(dst_u16.add(dst_idx), w_len);
                                match rop {
                                    BitmapRasterOp::Or => {
                                        for (d, &s) in dst_row.iter_mut().zip(src_row) {
                                            *d |= s;
                                        }
                                    }
                                    BitmapRasterOp::Xor => {
                                        for (d, &s) in dst_row.iter_mut().zip(src_row) {
                                            *d ^= s;
                                        }
                                    }
                                    BitmapRasterOp::Not => {
                                        for (d, &s) in dst_row.iter_mut().zip(src_row) {
                                            *d = !s;
                                        }
                                    }
                                    BitmapRasterOp::MergeNot => {
                                        for (d, &s) in dst_row.iter_mut().zip(src_row) {
                                            *d |= !s;
                                        }
                                    }
                                    BitmapRasterOp::AndNot => {
                                        for (d, &s) in dst_row.iter_mut().zip(src_row) {
                                            *d &= !s;
                                        }
                                    }
                                    BitmapRasterOp::And => {
                                        for (d, &s) in dst_row.iter_mut().zip(src_row) {
                                            *d &= s;
                                        }
                                    }
                                    BitmapRasterOp::Gray => {
                                        for (d, &s) in dst_row.iter_mut().zip(src_row) {
                                            if s != transcolor {
                                                *d = gray_rgb565_pixel(s);
                                            }
                                        }
                                    }
                                    BitmapRasterOp::Reverse => {
                                        for (d, &s) in dst_row.iter_mut().zip(src_row) {
                                            if s != transcolor {
                                                *d = !s;
                                            }
                                        }
                                    }
                                    BitmapRasterOp::Copy | BitmapRasterOp::Transparent => {
                                        unreachable!()
                                    }
                                }
                            }
                        }
                        return;
                    }
                }
            }
        }
    }

    // Keep forward, pixel-by-pixel ordering even for Copy: memmove would change
    // the result when a destination pixel overlaps a later source pixel.
    for row in 0..h as u64 {
        for column in 0..w as u64 {
            let src = pixel_ptr(p, (sy as u64 + row) * mw as u64 + sx as u64 + column);
            let dest = pixel_ptr(screen_buf, (y as u64 + row) * screen_w as u64 + x as u64 + column);
            let src_pixel: u16 = env.mem.read(src);
            match rop {
                BitmapRasterOp::Transparent => {
                    if transcolor != src_pixel {
                        env.mem.write(dest, src_pixel);
                    }
                }
                BitmapRasterOp::Or => {
                    let dest_pixel: u16 = env.mem.read(dest);
                    env.mem.write(dest, dest_pixel | src_pixel);
                }
                BitmapRasterOp::Xor => {
                    let dest_pixel: u16 = env.mem.read(dest);
                    env.mem.write(dest, dest_pixel ^ src_pixel);
                }
                BitmapRasterOp::Not => {
                    env.mem.write(dest, !src_pixel);
                }
                BitmapRasterOp::MergeNot => {
                    let dest_pixel: u16 = env.mem.read(dest);
                    env.mem.write(dest, dest_pixel | !src_pixel);
                }
                BitmapRasterOp::AndNot => {
                    let dest_pixel: u16 = env.mem.read(dest);
                    env.mem.write(dest, dest_pixel & !src_pixel);
                }
                BitmapRasterOp::And => {
                    let dest_pixel: u16 = env.mem.read(dest);
                    env.mem.write(dest, dest_pixel & src_pixel);
                }
                BitmapRasterOp::Gray => {
                    if transcolor != src_pixel {
                        let r = u32::from((src_pixel >> 11) & 0x1f);
                        let g = u32::from((src_pixel >> 5) & 0x3f);
                        let b = u32::from(src_pixel & 0x1f);
                        // Fixed-point equivalent of 0.299*r + 0.587*g + 0.114*b (Q16, zero f64).
                        let gray = (19595 * r + 38470 * g + 7471 * b) >> 16;
                        env.mem.write(dest, make_rgb565(gray, gray, gray));
                    }
                }
                BitmapRasterOp::Reverse => {
                    if transcolor != src_pixel {
                        env.mem.write(dest, !src_pixel);
                    }
                }
                BitmapRasterOp::Copy => {
                    env.mem.write(dest, src_pixel);
                }
            }
        }
    }
}

pub(crate) fn draw_bitmap_ex(
    env: &mut Environment,
    srcbmp: ConstPtr<MrBitmapDraw>,
    dstbmp: ConstPtr<MrBitmapDraw>,
    w: u16,
    h: u16,
    p_trans: ConstPtr<MrTransMatrix>,
    transcolor: u16,
) {
    log_dbg!(
        "Mythroad: _DrawBitmapEx(srcbmp={:#x}, dstbmp={:#x}, w={w}, h={h}, pTrans={:#x}, transcolor={transcolor:#x})",
        srcbmp.to_bits(),
        dstbmp.to_bits(),
        p_trans.to_bits()
    );

    if srcbmp.is_null() || dstbmp.is_null() || p_trans.is_null() || w == 0 || h == 0 {
        return;
    }

    let srcbmp: MrBitmapDraw = env.mem.read(srcbmp);
    let dstbmp: MrBitmapDraw = env.mem.read(dstbmp);
    let trans: MrTransMatrix = env.mem.read(p_trans);
    if srcbmp.p.is_null() || dstbmp.p.is_null() || srcbmp.w == 0 || dstbmp.w == 0 {
        return;
    }

    let a = i32::from(trans.a);
    let b = i32::from(trans.b);
    let c = i32::from(trans.c);
    let d = i32::from(trans.d);
    let determinant = a * d - b * c;
    if determinant == 0 {
        return;
    }

    let w = i32::from(w);
    let h = i32::from(h);
    let center_x = i32::from(dstbmp.x as i16) + w / 2;
    let center_y = i32::from(dstbmp.y as i16) + h / 2;

    let mut max_y = (c.abs() * w + d.abs() * h) >> 9;
    let mut min_y = -max_y;
    max_y = max_y.min(i32::from(dstbmp.h) - center_y);
    min_y = min_y.max(-center_y);

    let det128 = i128::from(determinant);
    // Precompute all 4 inverse-matrix Jacobian steps once (Q32.32 fixed-point),
    // eliminating per-scanline 128-bit software divisions (__divti3) on 32-bit ARM.
    let step_x = (((i128::from(d)) << 40) / det128) as i64;
    let step_y = (((i128::from(-c)) << 40) / det128) as i64;
    let step_xy = (((i128::from(-b)) << 40) / det128) as i64;
    let step_yy = (((i128::from(a)) << 40) / det128) as i64;
    let half_w = w / 2;
    let half_h = h / 2;
    let half_w_det = (w * determinant) >> 9;
    let half_h_det = (h * determinant) >> 9;
    #[inline(always)]
    fn q32_trunc(v: i64) -> i32 {
        // Match C signed integer division truncating toward zero about the center.
        ((v.wrapping_add((v >> 63) & 0xFFFF_FFFF)) >> 32) as i32
    }

    let src_x = i32::from(srcbmp.x);
    let src_y = i32::from(srcbmp.y);
    let src_w = i32::from(srcbmp.w);
    let src_h = i32::from(srcbmp.h);
    let dst_w = i32::from(dstbmp.w);
    let dst_h = i32::from(dstbmp.h);

    let src_bytes_end = (srcbmp.p.to_bits() as u64) + (u64::from(src_w as u32) * u64::from(src_h as u32)) * 2;
    let dst_bytes_end = (dstbmp.p.to_bits() as u64) + (u64::from(dst_w as u32) * u64::from(dst_h as u32)) * 2;
    let raw_fast = (srcbmp.p.to_bits() & 1 == 0)
        && (dstbmp.p.to_bits() & 1 == 0)
        && src_x.saturating_add(w) <= src_w
        && src_y.saturating_add(h) <= src_h
        && src_bytes_end <= crate::mem::LINEAR_MEMORY_SIZE as u64
        && dst_bytes_end <= crate::mem::LINEAR_MEMORY_SIZE as u64;

    let rop_mode = BitmapRasterOp::try_from(trans.rop).ok();

    for dy in min_y..max_y {
        let max_x_by_d = if d == 0 {
            999
        } else {
            ((half_w_det + b * dy) / d).max((b * dy - half_w_det) / d)
        };
        let max_x_by_c = if c == 0 {
            999
        } else {
            ((a * dy + half_h_det) / c).max((a * dy - half_h_det) / c)
        };
        let min_x_by_d = if d == 0 {
            -999
        } else {
            ((b * dy - half_w_det) / d).min((half_w_det + b * dy) / d)
        };
        let min_x_by_c = if c == 0 {
            -999
        } else {
            ((a * dy - half_h_det) / c).min((a * dy + half_h_det) / c)
        };

        let max_x = max_x_by_d
            .min(max_x_by_c)
            .min(dst_w - center_x);
        let min_x = min_x_by_d.max(min_x_by_c).max(-center_x);
        if min_x >= max_x {
            continue;
        }

        let mut cur_x = (i64::from(min_x).wrapping_mul(step_x))
            .wrapping_add(i64::from(dy).wrapping_mul(step_xy));
        let mut cur_y = (i64::from(min_x).wrapping_mul(step_y))
            .wrapping_add(i64::from(dy).wrapping_mul(step_yy));

        if raw_fast {
            let count = (max_x - min_x) as usize;
            let dst_row_off = (dstbmp.p.to_bits() as usize) + (((dy + center_y) * dst_w + min_x + center_x) as usize) * 2;
            env.mem.note_write(dst_row_off as u32, (count * 2) as u32);
            let mem_ptr = env.mem.raw_data_ptr_mut();
            let src_raw = unsafe { mem_ptr.add(srcbmp.p.to_bits() as usize) as *const u16 };
            let dst_raw = unsafe { mem_ptr.add(dst_row_off) as *mut u16 };

            match rop_mode {
                Some(BitmapRasterOp::Transparent) => {
                    for col in 0..count {
                        let offset_x = q32_trunc(cur_x) + half_w;
                        let offset_y = q32_trunc(cur_y) + half_h;
                        cur_x = cur_x.wrapping_add(step_x);
                        cur_y = cur_y.wrapping_add(step_y);
                        if (offset_y as u32) < (h as u32) && (offset_x as u32) < (w as u32) {
                            let src_idx = ((offset_y + src_y) * src_w + offset_x + src_x) as usize;
                            let pixel = unsafe { *src_raw.add(src_idx) };
                            if pixel != transcolor {
                                unsafe { *dst_raw.add(col) = pixel; }
                            }
                        }
                    }
                }
                Some(BitmapRasterOp::Copy) => {
                    for col in 0..count {
                        let offset_x = q32_trunc(cur_x) + half_w;
                        let offset_y = q32_trunc(cur_y) + half_h;
                        cur_x = cur_x.wrapping_add(step_x);
                        cur_y = cur_y.wrapping_add(step_y);
                        if (offset_y as u32) < (h as u32) && (offset_x as u32) < (w as u32) {
                            let src_idx = ((offset_y + src_y) * src_w + offset_x + src_x) as usize;
                            let pixel = unsafe { *src_raw.add(src_idx) };
                            unsafe { *dst_raw.add(col) = pixel; }
                        }
                    }
                }
                Some(_) | None => {}
            }
        } else {
            let mut dstp = dstbmp.p + ((dy + center_y) * dst_w + min_x + center_x) as u32;
            match rop_mode {
                Some(BitmapRasterOp::Transparent) => {
                    for _ in min_x..max_x {
                        let offset_x = q32_trunc(cur_x) + half_w;
                        let offset_y = q32_trunc(cur_y) + half_h;
                        cur_x = cur_x.wrapping_add(step_x);
                        cur_y = cur_y.wrapping_add(step_y);
                        if (offset_y as u32) < (h as u32) && (offset_x as u32) < (w as u32) {
                            let srcp = srcbmp.p
                                + ((offset_y + src_y) * src_w
                                    + offset_x
                                    + src_x) as u32;
                            let pixel: u16 = env.mem.read(srcp);
                            if pixel != transcolor {
                                env.mem.write(dstp, pixel);
                            }
                        }
                        dstp += 1;
                    }
                }
                Some(BitmapRasterOp::Copy) => {
                    for _ in min_x..max_x {
                        let offset_x = q32_trunc(cur_x) + half_w;
                        let offset_y = q32_trunc(cur_y) + half_h;
                        cur_x = cur_x.wrapping_add(step_x);
                        cur_y = cur_y.wrapping_add(step_y);
                        if (offset_y as u32) < (h as u32) && (offset_x as u32) < (w as u32) {
                            let srcp = srcbmp.p
                                + ((offset_y + src_y) * src_w
                                    + offset_x
                                    + src_x) as u32;
                            let pixel: u16 = env.mem.read(srcp);
                            env.mem.write(dstp, pixel);
                        }
                        dstp += 1;
                    }
                }
                Some(_) | None => {}
            }
        }
    }
}

pub(crate) fn draw_rect(
    env: &mut Environment,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    r: u8,
    g: u8,
    b: u8,
) {
    log_dbg!("Mythroad: DrawRect(x={x}, y={y}, w={w}, h={h}, r={r}, g={g}, b={b})");

    let screen_buf: MutPtr<u16> = env.mythroad.state.mr_screen_buf.get(&env.mem);
    if screen_buf.is_null() {
        log_dbg!("Mythroad: DrawRect ignored because mr_screen_buf is null");
        return;
    }

    let screen_w = env.mythroad.state.mr_screen_w.get(&env.mem);
    let screen_h = env.mythroad.state.mr_screen_h.get(&env.mem);
    if screen_w <= 0 || screen_h <= 0 || w <= 0 || h <= 0 {
        return;
    }

    let screen_w = screen_w as i32;
    let screen_h = screen_h as i32;

    let x_min = x.max(0);
    let y_min = y.max(0);
    let x_max = x.saturating_add(w).min(screen_w);
    let y_max = y.saturating_add(h).min(screen_h);

    if x_max <= x_min || y_max <= y_min {
        return;
    }

    let color = make_rgb565(r as u32, g as u32, b as u32);
    let x_min = x_min as u32;
    let y_min = y_min as u32;
    let x_max = x_max as u32;
    let y_max = y_max as u32;
    let screen_w = screen_w as u32;
    let rect_w = x_max - x_min;

    let first_row = pixel_ptr(screen_buf, u64::from(y_min) * u64::from(screen_w) + u64::from(x_min));
    let end_row = pixel_ptr(screen_buf, u64::from(y_max - 1) * u64::from(screen_w) + u64::from(x_max));
    let start_addr = first_row.to_bits() as u64;
    let end_addr = end_row.to_bits() as u64;

    if (start_addr & 1) == 0 && end_addr <= crate::mem::LINEAR_MEMORY_SIZE as u64 {
        let dst_ptr = env.mem.raw_data_ptr_mut();
        let first_off = start_addr as usize;
        let rect_bytes = (rect_w as usize) * 2;
        unsafe {
            let row_slice = std::slice::from_raw_parts_mut(dst_ptr.add(first_off) as *mut u16, rect_w as usize);
            row_slice.fill(color);
            for y_d in (y_min + 1)..y_max {
                let row_off = (screen_buf.to_bits() as usize) + ((y_d * screen_w + x_min) as usize) * 2;
                std::ptr::copy_nonoverlapping(dst_ptr.add(first_off), dst_ptr.add(row_off), rect_bytes);
            }
        }
        return;
    }

    for x_d in 0..rect_w {
        env.mem.write(first_row + x_d, color);
    }

    if first_row.to_bits() & 0x3 != 0 {
        for y_d in (y_min + 1)..y_max {
            let row = pixel_ptr(screen_buf, u64::from(y_d) * u64::from(screen_w) + u64::from(x_min));
            env.mem.write(row, color);
            if rect_w > 1 {
                libc::string::memcpy(
                    env,
                    (row + 1).cast_void(),
                    (first_row + 1).cast_const().cast_void(),
                    (rect_w - 1) * guest_size_of::<u16>(),
                );
            }
        }
    } else {
        for y_d in (y_min + 1)..y_max {
            let row = pixel_ptr(screen_buf, u64::from(y_d) * u64::from(screen_w) + u64::from(x_min));
            libc::string::memcpy(
                env,
                row.cast_void(),
                first_row.cast_const().cast_void(),
                rect_w * guest_size_of::<u16>(),
            );
        }
    }
}

pub(crate) fn draw_text(
    env: &mut Environment,
    pc_text: ConstPtr<u8>,
    x: i32,
    y: i32,
    r: u8,
    g: u8,
    b: u8,
    is_unicode: u32,
    font: u16,
) -> i32 {
    let color = make_rgb565(r as u32, g as u32, b as u32);

    log_dbg!(
        "Mythroad: _DrawText(pcText={:#x}, x={x}, y={y}, r={r}, g={g}, b={b}, is_unicode={is_unicode}, font={font})",
        pc_text.to_bits()
    );

    let screen_w = env.mythroad.state.mr_screen_w.get(&env.mem);
    if pc_text.is_null() || screen_w <= 0 {
        return MrResult::Success as i32;
    }

    if is_unicode == 0 {
        let chars = decode_gbk_to_u16(&env.mem, pc_text);
        font::draw_char_span(env, x, y, chars.as_slice(), color, font, screen_w);
    } else {
        let start = pc_text.to_bits() as usize;
        let mem_len = crate::mem::LINEAR_MEMORY_SIZE as usize;
        if start < mem_len {
            let mut chars = TextBuf::new();
            let raw =
                unsafe { std::slice::from_raw_parts(env.mem.as_ptr().add(start), mem_len - start) };
            for pair in raw.chunks_exact(2) {
                let ch = u16::from_be_bytes([pair[0], pair[1]]);
                if ch == 0 {
                    break;
                }
                chars.push(ch);
            }
            font::draw_char_span(env, x, y, chars.as_slice(), color, font, screen_w);
        }
    }

    MrResult::Success as i32
}

pub(crate) fn bitmap_check(
    env: &mut Environment,
    p: ConstPtr<u16>,
    x: i16,
    y: i16,
    w: u16,
    h: u16,
    transcolor: u16,
    color_check: u16,
) -> i32 {
    log_dbg!(
        "Mythroad: _BitmapCheck(p={:#x}, x={x}, y={y}, w={w}, h={h}, transcolor={transcolor:#x}, color_check={color_check:#x})",
        p.to_bits()
    );

    let screen_buf: MutPtr<u16> = env.mythroad.state.mr_screen_buf.get(&env.mem);
    let screen_w = env.mythroad.state.mr_screen_w.get(&env.mem);
    let screen_h = env.mythroad.state.mr_screen_h.get(&env.mem);
    if p.is_null() || screen_buf.is_null() || screen_w <= 0 || screen_h <= 0 || w == 0 || h == 0 {
        return 0;
    }

    let x = i32::from(x);
    let y = i32::from(y);
    let w = i32::from(w);
    let h = i32::from(h);
    let max_y = screen_h.min(y + h);
    let max_x = screen_w.min(x + w);
    let min_y = 0.max(y);
    let min_x = 0.max(x);

    if min_y >= max_y || min_x >= max_x {
        return 0;
    }

    let mut result = 0i32;
    for dy in min_y..max_y {
        let mut dstp = screen_buf + (dy * screen_w + min_x) as u32;
        let mut srcp = p + ((dy - y) * w + (min_x - x)) as u32;
        for _ in min_x..max_x {
            let src_pixel: u16 = env.mem.read(srcp);
            if src_pixel != transcolor {
                let dst_pixel: u16 = env.mem.read(dstp);
                if dst_pixel != color_check {
                    result += 1;
                }
            }
            dstp += 1;
            srcp += 1;
        }
    }

    result
}

pub(super) fn mr_eff_set_con(
    env: &mut Environment,
    x: i16,
    y: i16,
    w: i16,
    h: i16,
    perr: i16,
    perg: i16,
    perb: i16,
) -> i32 {
    log_dbg!(
        "Mythroad: _mr_EffSetCon(x={x}, y={y}, w={w}, h={h}, perr={perr}, perg={perg}, perb={perb})"
    );

    let screen_buf: MutPtr<u16> = env.mythroad.state.mr_screen_buf.get(&env.mem);
    let screen_w = env.mythroad.state.mr_screen_w.get(&env.mem);
    let screen_h = env.mythroad.state.mr_screen_h.get(&env.mem);
    if screen_buf.is_null() || screen_w <= 0 || screen_h <= 0 || w <= 0 || h <= 0 {
        return 0;
    }

    let x = i32::from(x);
    let y = i32::from(y);
    let w = i32::from(w);
    let h = i32::from(h);
    let perr = u32::from(perr as u16);
    let perg = u32::from(perg as u16);
    let perb = u32::from(perb as u16);

    let max_y = screen_h.min(y + h);
    let max_x = screen_w.min(x + w);
    let min_y = 0.max(y);
    let min_x = 0.max(x);
    if min_y >= max_y || min_x >= max_x {
        return 0;
    }

    let rect_w = (max_x - min_x) as usize;
    let rect_h = (max_y - min_y) as usize;
    if (screen_buf.to_bits() & 1) == 0 {
        if let Some((dst_start, dst_end)) = rect_byte_span(
            screen_buf.to_bits(),
            screen_w as u64,
            min_x as u64,
            min_y as u64,
            rect_w as u64,
            rect_h as u64,
        ) {
            env.mem
                .note_write(dst_start as u32, (dst_end - dst_start) as u32);
            let screen_w_usize = screen_w as usize;
            let base_idx = (screen_buf.to_bits() as usize) / 2;
            let dst_u16 = env.mem.raw_data_ptr_mut().cast::<u16>();
            if rect_w == screen_w_usize {
                let start_idx = base_idx + (min_y as usize) * screen_w_usize;
                let pixels = unsafe {
                    std::slice::from_raw_parts_mut(dst_u16.add(start_idx), rect_w * rect_h)
                };
                for px in pixels {
                    *px = scale_rgb565_pixel(*px, perr, perg, perb);
                }
            } else {
                let min_x_usize = min_x as usize;
                let min_y_usize = min_y as usize;
                for row in 0..rect_h {
                    let row_idx = base_idx + (min_y_usize + row) * screen_w_usize + min_x_usize;
                    let pixels =
                        unsafe { std::slice::from_raw_parts_mut(dst_u16.add(row_idx), rect_w) };
                    for px in pixels {
                        *px = scale_rgb565_pixel(*px, perr, perg, perb);
                    }
                }
            }
            return 0;
        }
    }

    for dy in min_y..max_y {
        let mut p = screen_buf + (screen_w * dy + min_x) as u32;
        for _ in min_x..max_x {
            let pixel = env.mem.read::<u16, _>(p);
            env.mem.write(p, scale_rgb565_pixel(pixel, perr, perg, perb));
            p += 1;
        }
    }

    0
}

const DRAW_TEXT_EX_IS_UNICODE: i32 = 1;
const DRAW_TEXT_EX_IS_AUTO_NEWLINE: i32 = 2;

pub(super) fn draw_text_ex(
    env: &mut Environment,
    pc_text: ConstPtr<u8>,
    x: i16,
    y: i16,
    rect: MrScreenRect,
    color: MrColour,
    flag: i32,
    font: u16,
) -> i32 {
    if trace_gfx_enabled() {
        eprintln!("draw_text_ex: x={x} y={y} rect=({},{},{},{}) flag={flag:#x}", rect.x, rect.y, rect.w, rect.h);
    }
    let native_color = make_rgb565(u32::from(color.r), u32::from(color.g), u32::from(color.b));

    log_dbg!(
        "Mythroad: _DrawTextEx(pcText={:#x}, x={x}, y={y}, rect=({}, {}, {}, {}), color=({}, {}, {}), flag={flag:#x}, font={font})",
        pc_text.to_bits(),
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        color.r,
        color.g,
        color.b
    );

    if pc_text.is_null() {
        log_dbg!("Mythroad: _DrawTextEx ignored because pcText is null");
        return 0;
    }

    let screen_w = env.mythroad.state.mr_screen_w.get(&env.mem);
    let screen_h = env.mythroad.state.mr_screen_h.get(&env.mem);
    if screen_w <= 0 || screen_h <= 0 {
        return MrResult::Success as i32;
    }

    let is_unicode = flag & DRAW_TEXT_EX_IS_UNICODE != 0;
    let auto_newline = flag & DRAW_TEXT_EX_IS_AUTO_NEWLINE != 0;

    let (left, top, right, bottom) = if rect.w == 0 || rect.h == 0 {
        (0, 0, screen_w - 1, screen_h - 1)
    } else {
        (
            0.max(i32::from(rect.x)),
            0.max(i32::from(rect.y)),
            (screen_w - 1).min(i32::from(rect.x) + i32::from(rect.w) - 1),
            (screen_h - 1).min(i32::from(rect.y) + i32::from(rect.h) - 1),
        )
    };

    let mut sx = i32::from(x);
    let mut sy = i32::from(y);

    if !is_unicode {
        let chars = decode_gbk_to_u16(&env.mem, pc_text);
        for &ch in chars.as_slice() {
            let (fw, fh) = font::measure_char(env, ch, font);

            if sx + fw > left && sx <= right && sy + fh > top && sy <= bottom {
                font::draw_char_clipped(env, sx, sy, ch, native_color, left, top, right, bottom);
            }

            if auto_newline && sx + fw > right {
                sx = left;
                sy += fh;
                if sy > bottom {
                    break;
                }
            } else {
                sx += fw;
                if sx > right && !auto_newline {
                    break;
                }
            }
        }
    } else {
        let mut p = pc_text;
        while p
            .to_bits()
            .checked_add(2)
            .is_some_and(|end| end <= crate::mem::LINEAR_MEMORY_SIZE)
        {
            let high: u8 = env.mem.read(p);
            let low: u8 = env.mem.read(p + 1);
            if high == 0 && low == 0 {
                break;
            }

            let ch = (u16::from(high) << 8) | u16::from(low);
            let (fw, fh) = font::measure_char(env, ch, font);

            if sx + fw > left && sx <= right && sy + fh > top && sy <= bottom {
                font::draw_char_clipped(env, sx, sy, ch, native_color, left, top, right, bottom);
            }

            p += 2;
            if auto_newline && sx + fw > right {
                sx = left;
                sy += fh;
                if sy > bottom {
                    break;
                }
            } else {
                sx += fw;
                if sx > right && !auto_newline {
                    break;
                }
            }
        }
    }

    MrResult::Success as i32
}

pub(crate) fn mr_plat_draw_char(env: &mut Environment, ch: u16, x: i32, y: i32, color: u32) {
    log_dbg!("Mythroad: mr_platDrawChar(ch={ch}, x={x}, y={y}, color={color:#x})");
    font::draw_char(env, x, y, ch, color as u16);
}

pub(super) fn mr_transbitmap_draw(
    env: &mut Environment,
    h_trans_bmp: ConstPtr<MrTransBitmap>,
    dst_buf: MutPtr<u16>,
    dest_max_w: i32,
    dest_max_h: i32,
    mut sx: i32,
    mut sy: i32,
    mut width: i32,
    mut height: i32,
    mut dx: i32,
    mut dy: i32,
) -> i32 {
    log_dbg!(
        "Mythroad: mr_transbitmapDraw(hTransBmp={:#x}, dstBuf={:#x}, dest_max_w={dest_max_w}, dest_max_h={dest_max_h}, sx={sx}, sy={sy}, width={width}, height={height}, dx={dx}, dy={dy})",
        h_trans_bmp.to_bits(),
        dst_buf.to_bits()
    );

    if h_trans_bmp.is_null() {
        return MrResult::Failed as i32;
    }

    let trans_bmp: MrTransBitmap = env.mem.read(h_trans_bmp);
    if dst_buf.is_null()
        || trans_bmp.p_data.is_null()
        || trans_bmp.p_matrix.is_null()
        || dest_max_w <= 0
        || dest_max_h <= 0
        || trans_bmp.max_width <= 0
        || trans_bmp.mark_count <= 0
    {
        return MrResult::Failed as i32;
    }

    if dx < 0 {
        sx += -dx;
        width += dx;
        dx = 0;
    }

    if dy < 0 {
        sy += -dy;
        height += dy;
        dy = 0;
    }

    if sx < 0 {
        width += sx;
        dx += -sx;
        sx = 0;
    }

    if sy < 0 {
        height += sy;
        dy += -sy;
        sy = 0;
    }

    width = width.min(dest_max_w - dx);
    if height > dest_max_h - dy {
        height = dest_max_h - dy;
    }

    if width <= 0 || height <= 0 || dx >= dest_max_w || dy >= dest_max_h {
        return MrResult::Success as i32;
    }

    let pos1_e = sx + width;

    let aligned = (trans_bmp.p_matrix.to_bits() & 1 == 0)
        && (trans_bmp.p_data.to_bits() & 1 == 0)
        && (dst_buf.to_bits() & 1 == 0);
    if aligned {
        let matrix_span = (|| -> Option<(u64, u64)> {
            let stride = 2u64.checked_mul(trans_bmp.mark_count as u64)?;
            let first = (sy as u64).checked_mul(stride)?;
            let last = ((sy + height) as u64).checked_mul(stride)?;
            let start = u64::from(trans_bmp.p_matrix.to_bits()).checked_add(first.checked_mul(2)?)?;
            let end = u64::from(trans_bmp.p_matrix.to_bits()).checked_add(last.checked_mul(2)?)?;
            (end <= crate::mem::LINEAR_MEMORY_SIZE as u64).then_some((start, end))
        })();
        let src_span = rect_byte_span(
            trans_bmp.p_data.to_bits(),
            trans_bmp.max_width as u64,
            sx as u64,
            sy as u64,
            width as u64,
            height as u64,
        );
        let dst_span = rect_byte_span(
            dst_buf.to_bits(),
            dest_max_w as u64,
            dx as u64,
            dy as u64,
            width as u64,
            height as u64,
        );

        if let (
            Some((mat_start, mat_end)),
            Some((src_start, src_end)),
            Some((dst_start, dst_end)),
        ) = (matrix_span, src_span, dst_span)
        {
            let overlap_src = src_start < dst_end && dst_start < src_end;
            let overlap_mat = mat_start < dst_end && dst_start < mat_end;
            if !overlap_src && !overlap_mat {
                env.mem
                    .note_write(dst_start as u32, (dst_end - dst_start) as u32);

                let mark_count = trans_bmp.mark_count as usize;
                let mark_stride = mark_count * 2;
                let max_width_usize = trans_bmp.max_width as usize;
                let dest_max_w_usize = dest_max_w as usize;
                let sy_usize = sy as usize;
                let dx_usize = dx as usize;
                let dy_usize = dy as usize;
                let height_usize = height as usize;

                let mat_i16 = env.mem.as_ptr().cast::<i16>();
                let src_u16 = env.mem.as_ptr().cast::<u16>();
                let dst_u16 = env.mem.raw_data_ptr_mut().cast::<u16>();
                let mat_base_idx = (trans_bmp.p_matrix.to_bits() as usize) / 2;
                let src_base_idx = (trans_bmp.p_data.to_bits() as usize) / 2;
                let dst_base_idx = (dst_buf.to_bits() as usize) / 2;

                for row in 0..height_usize {
                    let mat_row_idx = mat_base_idx + (sy_usize + row) * mark_stride;
                    let src_row_idx = src_base_idx + (sy_usize + row) * max_width_usize;
                    let dst_row_idx = dst_base_idx + (dy_usize + row) * dest_max_w_usize + dx_usize;

                    unsafe {
                        let mat_row =
                            std::slice::from_raw_parts(mat_i16.add(mat_row_idx), mark_stride);
                        let src_row_ptr = src_u16.add(src_row_idx);
                        let dst_row_ptr = dst_u16.add(dst_row_idx);

                        let mut has_next = false;
                        let mut next_pixel = 0i32;

                        for j in 0..mark_count {
                            let mut start_pixel = i32::from(mat_row[j * 2]);
                            if start_pixel < 0 {
                                break;
                            }
                            let mut len = i32::from(mat_row[j * 2 + 1]);
                            if j == mark_count - 1 {
                                has_next = (len & 0x4000) != 0;
                                len &= 0x3fff;
                                if has_next {
                                    next_pixel = start_pixel + len;
                                }
                            }

                            let mut pos2_e = start_pixel + len;
                            if pos2_e < start_pixel || pos1_e < sx {
                                continue;
                            }

                            start_pixel = start_pixel.max(sx);
                            pos2_e = pos2_e.min(pos1_e);
                            let actual_len = pos2_e - start_pixel;
                            if actual_len > 0 {
                                std::ptr::copy_nonoverlapping(
                                    src_row_ptr.add(start_pixel as usize),
                                    dst_row_ptr.add((start_pixel - sx) as usize),
                                    actual_len as usize,
                                );
                            }
                        }

                        if has_next {
                            let start_pixel = next_pixel.max(sx);
                            if start_pixel < pos1_e {
                                blit_transparent_row(
                                    src_row_ptr.add(start_pixel as usize),
                                    dst_row_ptr.add((start_pixel - sx) as usize),
                                    (pos1_e - start_pixel) as usize,
                                    trans_bmp.trans_color,
                                );
                            }
                        }
                    }
                }

                return MrResult::Success as i32;
            }
        }
    }

    let mut matrix = trans_bmp.p_matrix + (sy * 2 * trans_bmp.mark_count) as u32;
    let mut src_line = trans_bmp.p_data.cast::<u16>() + (trans_bmp.max_width * sy) as u32;
    let mut dest_line = dst_buf + (dest_max_w * dy + dx) as u32;

    for _ in sy..(sy + height) {
        let mut has_next = false;
        let mut next_pixel = 0;

        for j in 0..trans_bmp.mark_count {
            let mark = matrix + (j * 2) as u32;
            let mut start_pixel: i32 = i32::from(env.mem.read(mark));
            if start_pixel < 0 {
                break;
            }

            let mut len: i32 = i32::from(env.mem.read(mark + 1));
            if j == trans_bmp.mark_count - 1 {
                has_next = (len & 0x4000) != 0;
                len &= 0x3fff;
                if has_next {
                    next_pixel = start_pixel + len;
                }
            }

            let mut pos2_e = start_pixel + len;
            if pos2_e < start_pixel || pos1_e < sx {
                continue;
            }

            start_pixel = start_pixel.max(sx);
            pos2_e = pos2_e.min(pos1_e);
            let actual_len = pos2_e - start_pixel;
            if actual_len > 0 {
                let src_pixel = src_line + start_pixel as u32;
                let dest_pixel = dest_line + (start_pixel - sx) as u32;
                libc::string::memcpy(
                    env,
                    dest_pixel.cast_void(),
                    src_pixel.cast_const().cast_void(),
                    actual_len as u32 * guest_size_of::<u16>(),
                );
            }
        }

        if has_next {
            let start_pixel = next_pixel.max(sx);
            let mut src_pixel = src_line + start_pixel as u32;
            let mut dest_pixel = dest_line + (start_pixel - sx) as u32;

            for _ in start_pixel..(sx + width) {
                let src: u16 = env.mem.read(src_pixel);
                if src != trans_bmp.trans_color {
                    env.mem.write(dest_pixel, src);
                }
                dest_pixel += 1;
                src_pixel += 1;
            }
        }

        src_line += trans_bmp.max_width as u32;
        dest_line += dest_max_w as u32;
        matrix += (trans_bmp.mark_count * 2) as u32;
    }

    MrResult::Success as i32
}

const TOP_GRAPHICS: i32 = 16;
const BASELINE_GRAPHICS: i32 = 64;
const BOTTOM_GRAPHICS: i32 = 32;
const VCENTER_GRAPHICS: i32 = 0x2;
const LEFT_GRAPHICS: i32 = 0x4;
const HCENTER_GRAPHICS: i32 = 0x1;
const RIGHT_GRAPHICS: i32 = 0x8;
const AP_V_MASK_GRAPHICS: i32 =
    TOP_GRAPHICS | BASELINE_GRAPHICS | BOTTOM_GRAPHICS | VCENTER_GRAPHICS;
const AP_H_MASK_GRAPHICS: i32 = LEFT_GRAPHICS | HCENTER_GRAPHICS | RIGHT_GRAPHICS;

const TRANS_NONE_SPRITE: i32 = 0;
const TRANS_MIRROR_ROT180_SPRITE: i32 = 1;
const TRANS_MIRROR_SPRITE: i32 = 2;
const TRANS_ROT180_SPRITE: i32 = 3;
const TRANS_MIRROR_ROT270_SPRITE: i32 = 4;
const TRANS_ROT90_SPRITE: i32 = 5;
const TRANS_ROT270_SPRITE: i32 = 6;
const TRANS_MIRROR_ROT90_SPRITE: i32 = 7;

fn ptr_offset<T, const MUT: bool>(ptr: Ptr<T, MUT>, offset: i32) -> Ptr<T, MUT> {
    let byte_offset = i64::from(offset) * i64::from(guest_size_of::<T>());
    Ptr::from_bits((i64::from(ptr.to_bits()) + byte_offset) as u32)
}

fn calc_anchor(
    g_context: MrJGraphicsContext,
    mut x: i32,
    mut y: i32,
    width: i32,
    height: i32,
    anchor: i32,
) -> Option<(i32, i32)> {
    x += g_context.mutable_values.translate_x;
    y += g_context.mutable_values.translate_y;

    let (anchor_h, anchor_v) = if anchor == 0 {
        (LEFT_GRAPHICS, TOP_GRAPHICS)
    } else {
        (AP_H_MASK_GRAPHICS & anchor, AP_V_MASK_GRAPHICS & anchor)
    };

    if anchor_h == LEFT_GRAPHICS && anchor_v == TOP_GRAPHICS {
        return Some((x, y));
    }

    let out_x = match anchor_h {
        RIGHT_GRAPHICS => x - width,
        LEFT_GRAPHICS => x,
        HCENTER_GRAPHICS => x - width / 2,
        _ => return None,
    };

    let out_y = match anchor_v {
        BOTTOM_GRAPHICS => y - height,
        TOP_GRAPHICS => y,
        BASELINE_GRAPHICS => y - height / 2 - 3,
        VCENTER_GRAPHICS => y - height / 2,
        _ => return None,
    };

    Some((out_x, out_y))
}

pub(super) fn mr_draw_region(
    env: &mut Environment,
    g_context: ConstPtr<MrJGraphicsContext>,
    src: ConstPtr<MrJImage>,
    sx: i32,
    sy: i32,
    w: i32,
    h: i32,
    transform: i32,
    mut x: i32,
    mut y: i32,
    anchor: i32,
) {
    log_dbg!(
        "Mythroad: mr_drawRegion(gContext={:#x}, src={:#x}, sx={sx}, sy={sy}, w={w}, h={h}, transform={transform}, x={x}, y={y}, anchor={anchor})",
        g_context.to_bits(),
        src.to_bits()
    );

    if g_context.is_null() || src.is_null() {
        return;
    }

    let g_context: MrJGraphicsContext = env.mem.read(g_context);
    let src: MrJImage = env.mem.read(src);
    if src.data.is_null() || g_context.screen_buffer.is_null() {
        return;
    }

    let transcolor = if src.trans != 0 {
        if src.trans == 1 {
            env.mem.read(src.data)
        } else {
            src.transcolor
        }
    } else {
        0
    };

    if anchor == 20 || anchor == 0 {
        x += g_context.mutable_values.translate_x;
        y += g_context.mutable_values.translate_y;
    } else {
        let dims = if (transform >> 2) == 0 {
            (w, h)
        } else {
            (h, w)
        };
        let Some((anchor_x, anchor_y)) = calc_anchor(g_context, x, y, dims.0, dims.1, anchor)
        else {
            return;
        };
        x = anchor_x;
        y = anchor_y;
    }

    let min_x = x.max(g_context.mutable_values.clip_x);
    let min_y = y.max(g_context.mutable_values.clip_y);
    let (max_x, max_y) = if (transform >> 2) == 0 {
        (
            (x + w).min(g_context.mutable_values.clip_x_right),
            (y + h).min(g_context.mutable_values.clip_y_bottom),
        )
    } else {
        (
            (x + h).min(g_context.mutable_values.clip_x_right),
            (y + w).min(g_context.mutable_values.clip_y_bottom),
        )
    };

    let mut dy = max_y - min_y;
    let dx_o = max_x - min_x;
    if dy <= 0 || dx_o <= 0 {
        return;
    }

    let src_width = i32::from(src.width);
    let screen_width = g_context.real_screen_width;
    if src_width <= 0 || g_context.screen_width <= 0 || screen_width <= 0 {
        return;
    }

    let mut value: MutPtr<u16>;
    let k: i32;
    let n: i32;

    match transform {
        TRANS_NONE_SPRITE => {
            if src.trans == 0 {
                let mut srcp = src.data + ((sy + min_y - y) * src_width + (min_x - x + sx)) as u32;
                let mut dstp =
                    g_context.screen_buffer + (min_y * g_context.screen_width + min_x) as u32;
                while dy > 0 {
                    libc::string::memcpy(
                        env,
                        dstp.cast_void(),
                        srcp.cast_const().cast_void(),
                        dx_o as u32 * guest_size_of::<u16>(),
                    );
                    dstp += screen_width as u32;
                    srcp += src_width as u32;
                    dy -= 1;
                }
                return;
            }
            value = src.data + ((sy + min_y - y) * src_width + (min_x - x + sx)) as u32;
            k = 1;
            n = src_width;
        }
        TRANS_MIRROR_ROT180_SPRITE => {
            value = src.data + ((h - 1 - (min_y - y - sy)) * src_width + (min_x - x + sx)) as u32;
            k = 1;
            n = -src_width;

            if src.trans == 0 {
                let mut srcp = value;
                let mut dstp =
                    g_context.screen_buffer + (min_y * g_context.screen_width + min_x) as u32;
                while dy > 0 {
                    libc::string::memcpy(
                        env,
                        dstp.cast_void(),
                        srcp.cast_const().cast_void(),
                        dx_o as u32 * guest_size_of::<u16>(),
                    );
                    dstp += screen_width as u32;
                    srcp = ptr_offset(srcp, n);
                    dy -= 1;
                }
                return;
            }
        }
        TRANS_ROT180_SPRITE => {
            value = src.data
                + ((h - 1 + sy) * src_width + w - (min_y - y) * src_width - 1 + sx - min_x + x)
                    as u32;
            k = -1;
            n = -src_width;
        }
        TRANS_MIRROR_SPRITE => {
            value = src.data + ((min_y - y + sy) * src_width + sx + w - 1 + x - min_x) as u32;
            k = -1;
            n = src_width;
        }
        TRANS_ROT90_SPRITE => {
            value = src.data
                + ((h + sy - 1) * src_width + (min_y - y) + sx - (min_x - x) * src_width) as u32;
            k = -src_width;
            n = 1;
        }
        TRANS_MIRROR_ROT90_SPRITE => {
            value = src.data
                + (sx + (h + sy - 1) * src_width + w - min_y + y - 1 - min_x * src_width
                    + x * src_width) as u32;
            k = -src_width;
            n = -1;
        }
        TRANS_ROT270_SPRITE => {
            value = src.data
                + (sx + sy * src_width + w - (min_y - y) - 1 + min_x * src_width - x * src_width)
                    as u32;
            k = src_width;
            n = -1;
        }
        TRANS_MIRROR_ROT270_SPRITE => {
            value = src.data
                + (sy * src_width - y + sx + min_y + min_x * src_width - x * src_width) as u32;
            k = src_width;
            n = 1;
        }
        _ => return,
    }

    let mut dstp_o = g_context.screen_buffer + (min_y * g_context.screen_width + min_x) as u32;

    if (value.to_bits() & 1 == 0) && (dstp_o.to_bits() & 1 == 0) {
        let cols = dx_o as i64;
        let rows = dy as i64;
        let k_i64 = i64::from(k);
        let n_i64 = i64::from(n);
        let c0 = 0i64;
        let c1 = (cols - 1) * k_i64;
        let c2 = (rows - 1) * n_i64;
        let c3 = c1 + c2;
        let min_src_px = c0.min(c1).min(c2).min(c3);
        let max_src_px = c0.max(c1).max(c2).max(c3);
        let val_byte = i64::from(value.to_bits());
        let src_start = val_byte + min_src_px * 2;
        let src_end = val_byte + (max_src_px + 1) * 2;
        let dst_start = i64::from(dstp_o.to_bits());
        let dst_end = dst_start + ((rows - 1) * i64::from(screen_width) + cols) * 2;
        let mem_limit = crate::mem::LINEAR_MEMORY_SIZE as i64;

        let in_bounds =
            src_start >= 0 && src_end <= mem_limit && dst_start >= 0 && dst_end <= mem_limit;
        let overlap = src_start < dst_end && dst_start < src_end;
        if in_bounds && !overlap {
            env.mem
                .note_write(dst_start as u32, (dst_end - dst_start) as u32);
            let src_u16 = env.mem.as_ptr().cast::<u16>();
            let dst_u16 = env.mem.raw_data_ptr_mut().cast::<u16>();
            let mut src_row_idx = (value.to_bits() as isize) / 2;
            let mut dst_row_idx = (dstp_o.to_bits() as usize) / 2;
            let cols_usize = dx_o as usize;
            let rows_usize = dy as usize;
            let dst_stride = screen_width as usize;
            let n_isize = n as isize;
            let k_isize = k as isize;

            for _ in 0..rows_usize {
                unsafe {
                    if k == 1 && src.trans != 0 {
                        blit_transparent_row(
                            src_u16.offset(src_row_idx),
                            dst_u16.add(dst_row_idx),
                            cols_usize,
                            transcolor,
                        );
                    } else if k == -1 {
                        let dst_slice =
                            std::slice::from_raw_parts_mut(dst_u16.add(dst_row_idx), cols_usize);
                        let src_start_ptr = src_u16.offset(src_row_idx - (cols_usize as isize - 1));
                        let src_slice = std::slice::from_raw_parts(src_start_ptr, cols_usize);
                        if src.trans == 0 {
                            for (d, &s) in dst_slice.iter_mut().zip(src_slice.iter().rev()) {
                                *d = s;
                            }
                        } else {
                            for (d, &s) in dst_slice.iter_mut().zip(src_slice.iter().rev()) {
                                if s != transcolor {
                                    *d = s;
                                }
                            }
                        }
                    } else {
                        let dst_slice =
                            std::slice::from_raw_parts_mut(dst_u16.add(dst_row_idx), cols_usize);
                        let mut sp = src_row_idx;
                        if src.trans == 0 {
                            for d in dst_slice {
                                *d = *src_u16.offset(sp);
                                sp += k_isize;
                            }
                        } else {
                            for d in dst_slice {
                                let px = *src_u16.offset(sp);
                                if px != transcolor {
                                    *d = px;
                                }
                                sp += k_isize;
                            }
                        }
                    }
                }
                dst_row_idx += dst_stride;
                src_row_idx += n_isize;
            }
            return;
        }
    }

    while dy > 0 {
        let mut srcp = value;
        let mut dstp = dstp_o;
        let mut dx = dx_o;

        while dx > 0 {
            let pixel: u16 = env.mem.read(srcp);
            if src.trans == 0 || pixel != transcolor {
                env.mem.write(dstp, pixel);
            }

            srcp = ptr_offset(srcp, k);
            dstp += 1;
            dx -= 1;
        }

        dstp_o += screen_width as u32;
        value = ptr_offset(value, n);
        dy -= 1;
    }
}

/// Blit one RGB565 scanline skipping pixels equal to `transcolor`.
/// On PS Vita (ARMv7-A + NEON), processes 8 pixels per iteration branchlessly.
#[inline(always)]
#[allow(unused_mut)]
unsafe fn blit_transparent_row(
    mut src: *const u16,
    mut dst: *mut u16,
    mut len: usize,
    transcolor: u16,
) {
    #[cfg(all(target_arch = "arm", target_feature = "neon"))]
    {
        let chunks = len >> 3;
        if chunks > 0 {
            let mut rem = chunks;
            let key = transcolor as u32;
            core::arch::asm!(
                "vdup.16 q3, {key}",
                "2:",
                "vld1.16 {{d0, d1}}, [{src}]!",
                "vld1.16 {{d2, d3}}, [{dst}]",
                "vceq.i16 q2, q0, q3",
                "vbsl q2, q1, q0",
                "vst1.16 {{d4, d5}}, [{dst}]!",
                "subs {rem}, {rem}, #1",
                "bne 2b",
                src = inout(reg) src,
                dst = inout(reg) dst,
                rem = inout(reg) rem,
                key = in(reg) key,
                out("q0") _,
                out("q1") _,
                out("q2") _,
                out("q3") _,
                options(nostack),
            );
            len &= 7;
        }
    }
    let key32 = u32::from(transcolor) | (u32::from(transcolor) << 16);
    let mut i = 0;
    while i + 2 <= len {
        let pair = (src.add(i) as *const u32).read_unaligned();
        if pair != key32 {
            let lo = pair as u16;
            let hi = (pair >> 16) as u16;
            if lo != transcolor && hi != transcolor {
                (dst.add(i) as *mut u32).write_unaligned(pair);
            } else if lo != transcolor {
                *dst.add(i) = lo;
            } else {
                *dst.add(i + 1) = hi;
            }
        }
        i += 2;
    }
    if i < len {
        let px = *src.add(i);
        if px != transcolor {
            *dst.add(i) = px;
        }
    }
}

#[cfg(test)]
mod transparent_blit_tests {
    use super::blit_transparent_row;

    #[test]
    fn transparent_row_preserves_key_and_handles_all_tail_lengths() {
        const KEY: u16 = 0xf81f;
        for len in [0usize, 1, 7, 8, 9, 15, 16, 23, 32] {
            let src: Vec<u16> = (0..len)
                .map(|i| if i % 3 == 0 { KEY } else { 0x1000u16.wrapping_add(i as u16) })
                .collect();
            let mut dst: Vec<u16> = (0..len).map(|i| 0x5500u16.wrapping_add(i as u16)).collect();
            let expected: Vec<u16> = src
                .iter()
                .zip(dst.iter())
                .map(|(&s, &d)| if s == KEY { d } else { s })
                .collect();
            unsafe {
                blit_transparent_row(src.as_ptr(), dst.as_mut_ptr(), len, KEY);
            }
            assert_eq!(dst, expected, "mismatch at len={len}");
        }
    }
}

#[cfg(all(test, feature = "embedded"))]
mod fast_path_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct NoopHost;
    impl crate::hosted::Host for NoopHost {
        fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
    }

    fn make_env(screen_w: i32, screen_h: i32) -> Environment {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../.work-data/tmp/skymrp-graphics-fast-tests");
        let dir = root.join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut package = b"MRPG".to_vec();
        package.extend_from_slice(&232u32.to_le_bytes());
        package.resize(240, 0);
        package[8..12].copy_from_slice(&240u32.to_le_bytes());
        let path = dir.join("gfx.mrp");
        std::fs::write(&path, package).unwrap();
        let options = crate::options::Options::default();
        let window = crate::window::Window::hosted(Box::new(NoopHost), &options);
        let mut env = Environment::with_window(path, options, window).unwrap();
        env.mythroad.state.mr_screen_w.set(&mut env.mem, screen_w);
        env.mythroad.state.mr_screen_h.set(&mut env.mem, screen_h);
        env
    }

    fn write_u16_slice(env: &mut Environment, base: MutPtr<u16>, data: &[u16]) {
        for (i, &px) in data.iter().enumerate() {
            env.mem.write(base + i as u32, px);
        }
    }

    fn read_u16_slice(env: &Environment, base: MutPtr<u16>, len: usize) -> Vec<u16> {
        (0..len).map(|i| env.mem.read(base + i as u32)).collect()
    }

    #[test]
    fn mr_eff_set_con_fast_path_matches_reference_and_notes_write() {
        let screen_w = 24i32;
        let screen_h = 16i32;
        let total = (screen_w * screen_h) as usize;
        let initial: Vec<u16> = (0..total)
            .map(|i| ((i as u16).wrapping_mul(257)) ^ 0x5a3c)
            .collect();

        // Test both full-width and clipped partial rects, plus varied perr/perg/perb.
        let cases = [
            (0i16, 0i16, 24i16, 16i16, 128i16, 64i16, 192i16),
            (-3, -2, 15, 11, 200, 120, 40),
            (5, 4, 30, 20, 0, 256, 300),
            (4, 3, 10, 8, -1, 127, 255),
        ];

        for &(x, y, w, h, perr, perg, perb) in &cases {
            let mut env_fast = make_env(screen_w, screen_h);
            let mut env_ref = make_env(screen_w, screen_h);

            // Aligned buffer exercises fast path; +1 byte unaligned exercises checked fallback.
            let fast_buf: MutPtr<u16> = Ptr::from_bits(0x20000);
            let ref_buf: MutPtr<u16> = Ptr::from_bits(0x20001);
            env_fast.mythroad.state.mr_screen_buf.set(&mut env_fast.mem, fast_buf);
            env_ref.mythroad.state.mr_screen_buf.set(&mut env_ref.mem, ref_buf);

            write_u16_slice(&mut env_fast, fast_buf, &initial);
            write_u16_slice(&mut env_ref, ref_buf, &initial);

            // Mark a code line inside the touched rect to verify note_write bumps code_epoch.
            env_fast.mem.mark_code_range(fast_buf.to_bits() + 4 * screen_w as u32 * 2, 32);
            let epoch_before = env_fast.mem.code_epoch();

            assert_eq!(mr_eff_set_con(&mut env_fast, x, y, w, h, perr, perg, perb), 0);
            assert_eq!(mr_eff_set_con(&mut env_ref, x, y, w, h, perr, perg, perb), 0);

            assert_eq!(
                read_u16_slice(&env_fast, fast_buf, total),
                read_u16_slice(&env_ref, ref_buf, total),
                "mr_eff_set_con mismatch for case ({x},{y},{w},{h},{perr},{perg},{perb})"
            );
            if y <= 4 && i32::from(y) + i32::from(h) > 4 {
                assert!(
                    env_fast.mem.code_epoch() > epoch_before,
                    "fast path must call note_write for touched span"
                );
            }
        }
    }

    #[test]
    fn draw_bitmap_all_rops_fast_path_matches_reference_pixel_by_pixel() {
        let screen_w = 24i32;
        let screen_h = 18i32;
        let mw = 20i16;
        let src_total = (mw as usize) * 16;
        let dst_total = (screen_w * screen_h) as usize;
        const TRANS: u16 = 0xf81f;

        let src_data: Vec<u16> = (0..src_total)
            .map(|i| if i % 5 == 0 { TRANS } else { ((i as u16).wrapping_mul(313)) ^ 0xa55a })
            .collect();
        let dst_init: Vec<u16> = (0..dst_total)
            .map(|i| ((i as u16).wrapping_mul(173)) ^ 0x1357)
            .collect();

        for rop in 0u16..=9u16 {
            for &(x, y, w, h, sx, sy) in &[
                (0i16, 0i16, 20u16, 16u16, 0i16, 0i16),
                (-3, -2, 16, 12, 2, 1),
                (10, 6, 18, 15, 3, 2),
            ] {
                let mut env_fast = make_env(screen_w, screen_h);
                let mut env_ref = make_env(screen_w, screen_h);

                let src_fast: MutPtr<u16> = Ptr::from_bits(0x20000);
                let dst_fast: MutPtr<u16> = Ptr::from_bits(0x30000);
                let src_ref: MutPtr<u16> = Ptr::from_bits(0x20001);
                let dst_ref: MutPtr<u16> = Ptr::from_bits(0x30001);

                env_fast.mythroad.state.mr_screen_buf.set(&mut env_fast.mem, dst_fast);
                env_ref.mythroad.state.mr_screen_buf.set(&mut env_ref.mem, dst_ref);
                write_u16_slice(&mut env_fast, src_fast, &src_data);
                write_u16_slice(&mut env_fast, dst_fast, &dst_init);
                write_u16_slice(&mut env_ref, src_ref, &src_data);
                write_u16_slice(&mut env_ref, dst_ref, &dst_init);

                draw_bitmap(&mut env_fast, src_fast, x, y, w, h, rop, TRANS, sx, sy, mw);
                draw_bitmap(&mut env_ref, src_ref, x, y, w, h, rop, TRANS, sx, sy, mw);

                assert_eq!(
                    read_u16_slice(&env_fast, dst_fast, dst_total),
                    read_u16_slice(&env_ref, dst_ref, dst_total),
                    "draw_bitmap ROP {rop} mismatch at ({x},{y},{w},{h},{sx},{sy})"
                );
            }
        }
    }

    #[test]
    fn draw_bitmap_transformed_modes_and_flips_match_reference_pixel_by_pixel() {
        let screen_w = 24i32;
        let screen_h = 20i32;
        let dst_total = (screen_w * screen_h) as usize;
        const TRANS: u16 = 0xf81f;

        // Test both square and non-square sources plus negative/right-edge clipping.
        for &(w, h, x, y) in &[
            (10u16, 10u16, 4i16, 3i16),
            (12, 7, -2, -1),
            (7, 11, 18, 12),
            (16, 9, 2, 5),
        ] {
            let src_data: Vec<u16> = (0..(w as usize * h as usize))
                .map(|i| if i % 4 == 0 { TRANS } else { 0x1000u16.wrapping_add((i as u16) * 37) })
                .collect();
            let dst_init: Vec<u16> = (0..dst_total)
                .map(|i| 0x4200u16.wrapping_add(i as u16))
                .collect();

            for base_rop in [BitmapRasterOp::Copy as u16, BitmapRasterOp::Transparent as u16] {
                for mode in 0u16..4u16 {
                    for flip in [false, true] {
                        let tile_bits = ((if flip { 4u16 } else { 0u16 }) | mode) << MR_TILE_SHIFT;
                        let rop = MR_SPRITE_TRANSPARENT | tile_bits | base_rop;

                        let mut env_fast = make_env(screen_w, screen_h);
                        let mut env_ref = make_env(screen_w, screen_h);

                        let src_fast: MutPtr<u16> = Ptr::from_bits(0x20000);
                        let dst_fast: MutPtr<u16> = Ptr::from_bits(0x30000);
                        let src_ref: MutPtr<u16> = Ptr::from_bits(0x20001);
                        let dst_ref: MutPtr<u16> = Ptr::from_bits(0x30001);

                        env_fast.mythroad.state.mr_screen_buf.set(&mut env_fast.mem, dst_fast);
                        env_ref.mythroad.state.mr_screen_buf.set(&mut env_ref.mem, dst_ref);
                        write_u16_slice(&mut env_fast, src_fast, &src_data);
                        write_u16_slice(&mut env_fast, dst_fast, &dst_init);
                        write_u16_slice(&mut env_ref, src_ref, &src_data);
                        write_u16_slice(&mut env_ref, dst_ref, &dst_init);

                        draw_bitmap(&mut env_fast, src_fast, x, y, w, h, rop, TRANS, 0, 0, w as i16);
                        draw_bitmap(&mut env_ref, src_ref, x, y, w, h, rop, TRANS, 0, 0, w as i16);

                        assert_eq!(
                            read_u16_slice(&env_fast, dst_fast, dst_total),
                            read_u16_slice(&env_ref, dst_ref, dst_total),
                            "transformed draw_bitmap mismatch base_rop={base_rop} mode={mode} flip={flip} rect=({x},{y},{w},{h})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn mr_transbitmap_draw_fast_path_matches_reference_pixel_by_pixel() {
        let max_w = 20i32;
        let bmp_h = 10i32;
        let mark_count = 2i32;
        let dst_w = 24i32;
        let dst_h = 16i32;
        const TRANS: u16 = 0xf81f;

        let src_data: Vec<u16> = (0..(max_w * bmp_h) as usize)
            .map(|i| if i % 3 == 0 { TRANS } else { 0x2000u16.wrapping_add(i as u16 * 19) })
            .collect();
        let dst_init: Vec<u16> = (0..(dst_w * dst_h) as usize)
            .map(|i| 0x7100u16.wrapping_add(i as u16))
            .collect();

        // Build varied mark rows: normal runs, early -1 terminator, and 0x4000 has_next tail!
        let mut matrix_data: Vec<i16> = Vec::new();
        for row in 0..bmp_h {
            match row % 4 {
                0 => matrix_data.extend_from_slice(&[1, 5, 9, 4]),
                1 => matrix_data.extend_from_slice(&[2, 4, 8, (3 | 0x4000) as i16]),
                2 => matrix_data.extend_from_slice(&[-1, 0, -1, 0]),
                _ => matrix_data.extend_from_slice(&[0, 3, 5, (2 | 0x4000) as i16]),
            }
        }

        for &(sx, sy, w, h, dx, dy) in &[
            (0, 0, 20, 10, 2, 3),
            (3, 1, 14, 8, -2, -1),
            (-2, -1, 18, 9, 12, 10),
        ] {
            let mut env_fast = make_env(dst_w, dst_h);
            let mut env_ref = make_env(dst_w, dst_h);

            let setup = |env: &mut Environment, unaligned: u32| -> (ConstPtr<MrTransBitmap>, MutPtr<u16>) {
                let src_ptr: MutPtr<u16> = Ptr::from_bits(0x20000 + unaligned);
                let mat_ptr: MutPtr<i16> = Ptr::from_bits(0x24000 + unaligned);
                let dst_ptr: MutPtr<u16> = Ptr::from_bits(0x30000 + unaligned);
                let hdr_ptr: MutPtr<MrTransBitmap> = Ptr::from_bits(0x28000);
                write_u16_slice(env, src_ptr, &src_data);
                for (i, &m) in matrix_data.iter().enumerate() {
                    env.mem.write(mat_ptr + i as u32, m);
                }
                write_u16_slice(env, dst_ptr, &dst_init);
                env.mem.write(
                    hdr_ptr,
                    MrTransBitmap {
                        p_data: src_ptr.cast_void(),
                        width: max_w,
                        height: bmp_h,
                        max_width: max_w,
                        trans_color: TRANS,
                        p_matrix: mat_ptr,
                        mark_count,
                        p_zion: Ptr::null(),
                    },
                );
                (hdr_ptr.cast_const(), dst_ptr)
            };

            let (hdr_fast, dst_fast) = setup(&mut env_fast, 0);
            let (hdr_ref, dst_ref) = setup(&mut env_ref, 1);

            let ret_fast = mr_transbitmap_draw(&mut env_fast, hdr_fast, dst_fast, dst_w, dst_h, sx, sy, w, h, dx, dy);
            let ret_ref = mr_transbitmap_draw(&mut env_ref, hdr_ref, dst_ref, dst_w, dst_h, sx, sy, w, h, dx, dy);
            assert_eq!(ret_fast, ret_ref);
            assert_eq!(
                read_u16_slice(&env_fast, dst_fast, dst_init.len()),
                read_u16_slice(&env_ref, dst_ref, dst_init.len()),
                "mr_transbitmap_draw mismatch for ({sx},{sy},{w},{h},{dx},{dy})"
            );
        }
    }

    #[test]
    fn draw_region_transformed_fast_path_matches_reference() {
        let screen_w = 24i32;
        let screen_h = 20i32;
        let dst_total = (screen_w * screen_h) as usize;
        let src_w = 10u16;
        let src_h = 8u16;
        const TRANS: u16 = 0xf81f;

        let src_data: Vec<u16> = (0..(src_w as usize * src_h as usize))
            .map(|i| if i % 5 == 0 { TRANS } else { 0x3300u16.wrapping_add(i as u16 * 29) })
            .collect();
        let dst_init: Vec<u16> = (0..dst_total).map(|i| 0x1100u16.wrapping_add(i as u16)).collect();

        for transform in [
            TRANS_NONE_SPRITE,
            TRANS_MIRROR_ROT180_SPRITE,
            TRANS_MIRROR_SPRITE,
            TRANS_ROT180_SPRITE,
            TRANS_ROT90_SPRITE,
            TRANS_MIRROR_ROT90_SPRITE,
            TRANS_ROT270_SPRITE,
            TRANS_MIRROR_ROT270_SPRITE,
        ] {
            for trans_mode in [0u8, 2u8] {
                let mut env_fast = make_env(screen_w, screen_h);
                let mut env_ref = make_env(screen_w, screen_h);

                let run = |env: &mut Environment, unaligned: u32| -> Vec<u16> {
                    let src_ptr: MutPtr<u16> = Ptr::from_bits(0x20000 + unaligned);
                    let dst_ptr: MutPtr<u16> = Ptr::from_bits(0x30000 + unaligned);
                    let ctx_ptr: MutPtr<MrJGraphicsContext> = Ptr::from_bits(0x28000);
                    let img_ptr: MutPtr<MrJImage> = Ptr::from_bits(0x28100);
                    write_u16_slice(env, src_ptr, &src_data);
                    write_u16_slice(env, dst_ptr, &dst_init);
                    env.mem.write(
                        ctx_ptr,
                        MrJGraphicsContext {
                            mutable_values: MrJGraphicsMutableValues {
                                clip_x: 1,
                                clip_y: 1,
                                clip_width: screen_w - 2,
                                clip_height: screen_h - 2,
                                clip_x_right: screen_w - 1,
                                clip_y_bottom: screen_h - 1,
                                translate_x: 0,
                                translate_y: 0,
                                font: 0,
                                color_r: 0,
                                color_g: 0,
                                color_b: 0,
                                color_565: 0,
                            },
                            screen_buffer: dst_ptr,
                            screen_width: screen_w,
                            screen_height: screen_h,
                            flag: 0,
                            real_screen_buffer: dst_ptr,
                            real_screen_width: screen_w,
                            real_screen_height: screen_h,
                        },
                    );
                    env.mem.write(
                        img_ptr,
                        MrJImage {
                            data: src_ptr,
                            width: src_w,
                            height: src_h,
                            trans: trans_mode,
                            transcolor: TRANS,
                        },
                    );
                    mr_draw_region(
                        env,
                        ctx_ptr.cast_const(),
                        img_ptr.cast_const(),
                        0,
                        0,
                        src_w as i32,
                        src_h as i32,
                        transform,
                        4,
                        3,
                        0,
                    );
                    read_u16_slice(env, dst_ptr, dst_total)
                };

                assert_eq!(
                    run(&mut env_fast, 0),
                    run(&mut env_ref, 1),
                    "draw_region mismatch for transform={transform} trans_mode={trans_mode}"
                );
            }
        }
    }

    #[test]
    fn draw_text_and_draw_text_ex_gbk_matches_unicode_without_guest_heap_alloc() {
        let screen_w = 128i32;
        let screen_h = 48i32;
        let dst_total = (screen_w * screen_h) as usize;

        // Mixed ASCII + GBK Chinese ("Hi中文!") + invalid GBK pair (0x81, 0x39 -> 0x3000) + NUL.
        let mut gbk_bytes = crate::encoding::utf8_to_gb_bytes("Hi中文!").into_owned();
        gbk_bytes.extend_from_slice(&[0x81, 0x39, b'X', 0]);

        let mut env_gbk = make_env(screen_w, screen_h);
        let mut env_uni = make_env(screen_w, screen_h);

        let setup_screen = |env: &mut Environment| -> MutPtr<u16> {
            let screen: MutPtr<u16> = env.mem.alloc((dst_total * 2) as u32).cast();
            env.mem
                .bytes_at_mut(screen.cast::<u8>(), (dst_total * 2) as u32)
                .fill(0);
            env.mythroad.state.mr_screen_buf.set(&mut env.mem, screen);
            screen
        };

        let screen_gbk = setup_screen(&mut env_gbk);
        let screen_uni = setup_screen(&mut env_uni);

        let gbk_ptr: MutPtr<u8> = env_gbk.mem.alloc(gbk_bytes.len() as u32).cast();
        env_gbk
            .mem
            .bytes_at_mut(gbk_ptr, gbk_bytes.len() as u32)
            .copy_from_slice(&gbk_bytes);

        let uni_src_ptr: MutPtr<u8> = env_uni.mem.alloc(gbk_bytes.len() as u32).cast();
        env_uni
            .mem
            .bytes_at_mut(uni_src_ptr, gbk_bytes.len() as u32)
            .copy_from_slice(&gbk_bytes);
        // Use reference c2u in env_uni to produce the expected UTF-16BE string.
        let converted = crate::encoding::c2u(&mut env_uni, uni_src_ptr.cast_const(), false);
        assert!(!converted.ptr.is_null());

        // Verify decode_gbk_to_u16 matches encoding::c2u word-for-word up to the NUL terminator.
        let decoded = decode_gbk_to_u16(&env_gbk.mem, gbk_ptr.cast_const());
        let mut expected_words = Vec::new();
        for i in 0..(converted.size / 2) {
            let p = converted.ptr.cast::<u8>() + i * 2;
            let hi: u8 = env_uni.mem.read(p);
            let lo: u8 = env_uni.mem.read(p + 1);
            let ch = (u16::from(hi) << 8) | u16::from(lo);
            if ch == 0 {
                break;
            }
            expected_words.push(ch);
        }
        assert_eq!(decoded.as_slice(), expected_words.as_slice());

        // Verify draw_text matches pixel-for-pixel AND never allocates on the Mythroad guest heap.
        env_gbk.mythroad.state.heap.create(&mut env_gbk.mem).unwrap();
        let mem_min_before = env_gbk.mythroad.state.heap.mem_min.get(&env_gbk.mem);
        let mem_left_before = env_gbk.mythroad.state.heap.mem_left.get(&env_gbk.mem);
        draw_text(&mut env_gbk, gbk_ptr.cast_const(), 2, 4, 255, 200, 100, 0, 1);
        assert_eq!(
            env_gbk.mythroad.state.heap.mem_min.get(&env_gbk.mem),
            mem_min_before,
            "draw_text must not touch the Mythroad guest heap"
        );
        assert_eq!(
            env_gbk.mythroad.state.heap.mem_left.get(&env_gbk.mem),
            mem_left_before,
            "draw_text must not allocate from the guest heap"
        );
        draw_text(
            &mut env_uni,
            converted.ptr.cast::<u8>().cast_const(),
            2,
            4,
            255,
            200,
            100,
            1,
            1,
        );
        assert_eq!(
            read_u16_slice(&env_gbk, screen_gbk, dst_total),
            read_u16_slice(&env_uni, screen_uni, dst_total),
            "draw_text GBK fast path must match UTF-16BE reference pixel-for-pixel"
        );

        // Verify draw_text_ex with auto-newline + clipping also matches pixel-for-pixel.
        let rect = MrScreenRect {
            x: 4,
            y: 20,
            w: 48,
            h: 24,
        };
        let color = MrColour {
            r: 100,
            g: 255,
            b: 180,
        };
        draw_text_ex(
            &mut env_gbk,
            gbk_ptr.cast_const(),
            4,
            20,
            rect,
            color,
            DRAW_TEXT_EX_IS_AUTO_NEWLINE,
            1,
        );
        assert_eq!(
            env_gbk.mythroad.state.heap.mem_min.get(&env_gbk.mem),
            mem_min_before,
            "draw_text_ex must not touch the Mythroad guest heap"
        );
        assert_eq!(
            env_gbk.mythroad.state.heap.mem_left.get(&env_gbk.mem),
            mem_left_before,
            "draw_text_ex must not allocate from the guest heap"
        );
        draw_text_ex(
            &mut env_uni,
            converted.ptr.cast::<u8>().cast_const(),
            4,
            20,
            rect,
            color,
            DRAW_TEXT_EX_IS_UNICODE | DRAW_TEXT_EX_IS_AUTO_NEWLINE,
            1,
        );
        assert_eq!(
            read_u16_slice(&env_gbk, screen_gbk, dst_total),
            read_u16_slice(&env_uni, screen_uni, dst_total),
            "draw_text_ex GBK fast path must match UTF-16BE reference pixel-for-pixel"
        );
    }
}
