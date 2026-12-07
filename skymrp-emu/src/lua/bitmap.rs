//! Mythroad Lua bitmap APIs.
//!
//! Bitmaps are raw packed RGB565 buffers in guest memory, matching
//! `_BitmapLoad`/`_BitmapShow`. Loading accepts package or filesystem resources;
//! malformed geometry, missing resources and invalid indices raise Lua errors
//! rather than leaving a partially valid slot.
use super::*;
use crate::mem::{guest_size_of, GuestUSize};
use crate::mythroad::graphics::{self, MrBitmap, MrBitmapDraw, MrTransMatrix};
use crate::mythroad::{mr_free, mr_malloc, BITMAPMAX};

/// `BM_COPY`: opaque overwrite. Other modes are handled by the shared drawing
/// routine and are not rejected here.
const BM_COPY: u16 = 2;

#[cfg(all(test, feature = "embedded"))]
#[path = "bitmap_safety_tests.rs"]
mod safety_tests;

fn slot(env: &Environment, index: i64, api: &str) -> mlua::Result<(MutPtr<MrBitmap>, usize)> {
    let index = usize::try_from(index)
        .ok()
        .filter(|index| *index <= BITMAPMAX as usize)
        .ok_or_else(|| mlua::Error::runtime(format!("{api}:index {index} invalid!")))?;
    Ok((env.mythroad.state.mr_bitmap + index as GuestUSize, index))
}

fn owned_slot(env: &Environment, index: i64, api: &str) -> mlua::Result<(MutPtr<MrBitmap>, usize)> {
    let result = slot(env, index, api)?;
    // Slot BITMAPMAX borrows the live screen buffer; only drawing/info may use it.
    if result.1 == BITMAPMAX as usize {
        return Err(mlua::Error::runtime(format!("{api}: screen slot is reserved")));
    }
    Ok(result)
}

fn release(env: &mut Environment, slot: MutPtr<MrBitmap>) {
    let current: MrBitmap = env.mem.read(slot);
    env.mem.write(slot, MrBitmap::default());
    if !current.p.is_null() && current.p != env.mythroad.state.mr_screen_buf.get(&env.mem) {
        mr_free(env, current.p.cast_void(), current.buflen);
    }
}

fn geometry_error(api: &str) -> mlua::Error {
    mlua::Error::runtime(format!("{api}: invalid bitmap geometry or source bounds"))
}

fn byte_size(w: u16, h: u16, api: &str) -> mlua::Result<u32> {
    u32::from(w).checked_mul(u32::from(h))
        .and_then(|pixels| pixels.checked_mul(2))
        .ok_or_else(|| geometry_error(api))
}

fn source_end(sx: i16, sy: i16, w: u16, h: u16, stride: u16, api: &str) -> mlua::Result<u32> {
    if sx < 0 || sy < 0 || stride == 0 || u32::from(sx as u16) + u32::from(w) > u32::from(stride) {
        return Err(geometry_error(api));
    }
    if w == 0 || h == 0 {
        return Ok(0);
    }
    (sy as u32).checked_add(u32::from(h) - 1)
        .and_then(|row| row.checked_mul(u32::from(stride)))
        .and_then(|start| start.checked_add(sx as u32))
        .and_then(|start| start.checked_add(u32::from(w)))
        .and_then(|pixels| pixels.checked_mul(2))
        .ok_or_else(|| geometry_error(api))
}

fn check_pointer(p: MutPtr<u16>, len: u32, api: &str) -> mlua::Result<()> {
    if p.to_bits() < crate::mem::Memory::NULL_PAGE_SIZE || p.to_bits() % 2 != 0
        || p.to_bits().checked_add(len.max(2))
            .filter(|end| *end <= crate::mem::LINEAR_MEMORY_SIZE).is_none()
    {
        return Err(geometry_error(api));
    }
    Ok(())
}

fn check_bitmap(bitmap: MrBitmap, api: &str) -> mlua::Result<()> {
    if bitmap.w == 0 || bitmap.h == 0 || byte_size(bitmap.w, bitmap.h, api)? > bitmap.buflen {
        return Err(geometry_error(api));
    }
    check_pointer(bitmap.p, bitmap.buflen, api)
}

fn check_source(bitmap: MrBitmap, sx: i16, sy: i16, w: u16, h: u16, api: &str) -> mlua::Result<()> {
    check_bitmap(bitmap, api)?;
    if bitmap.w > i16::MAX as u16 || sy < 0
        || sy as u32 + u32::from(h) > u32::from(bitmap.h)
        || source_end(sx, sy, w, h, bitmap.w, api)? > bitmap.buflen
    {
        return Err(geometry_error(api));
    }
    Ok(())
}

// The native-compatible renderer deliberately retains i32 arithmetic. Bound
// every product/sum in i64 before dispatch, including the pre-shift products
// and the inverse-mapping numerators. Excluding i32::MIN also prevents / -1.
fn check_matrix(w: u16, h: u16, dst: &MrBitmapDraw, t: &MrTransMatrix) -> mlua::Result<()> {
    let [a, b, c, d] = [t.a, t.b, t.c, t.d].map(i64::from);
    let (w, h) = (i64::from(w), i64::from(h));
    let determinant = a * d - b * c;
    let center_x = i64::from(dst.x) + w / 2;
    let center_y = i64::from(dst.y) + h / 2;
    // All visited destination pixels are clipped to this bitmap. Off-screen
    // origins can still make the coordinates relative to the center very large.
    let dx = center_x.max((i64::from(dst.w) - center_x).abs());
    let dy = center_y.max((i64::from(dst.h) - center_y).abs());
    let bounds = [determinant.abs(), (w * determinant).abs(), (h * determinant).abs(),
        c.abs() * w + d.abs() * h,
        ((w * determinant) >> 9).abs() + b.abs() * dy,
        ((h * determinant) >> 9).abs() + a.abs() * dy,
        a.abs() * dy + c.abs() * dx,
        d.abs() * dx + b.abs() * dy];
    if bounds.into_iter().any(|bound| bound > i64::from(i32::MAX)) {
        return Err(mlua::Error::runtime("BitmapDraw: matrix arithmetic exceeds renderer range"));
    }
    Ok(())
}

fn transcolor(env: &Environment, p: MutPtr<u16>) -> u16 {
    if p.is_null() { 0 } else { env.mem.read(p) }
}

fn load(
    env: &mut Environment,
    index: usize,
    filename: &[u8],
    x: i16,
    y: i16,
    w: u16,
    h: u16,
    max_w: u16,
) -> mlua::Result<()> {
    let slot = env.mythroad.state.mr_bitmap + index as GuestUSize;
    release(env, slot);
    if filename.first() == Some(&b'*') {
        return Ok(());
    }
    let name = crate::encoding::gb_to_utf8_string(filename).into_owned();
    let bytes = file::read_resource(env, filename)
        .map_err(|error| mlua::Error::runtime(format!("BitmapLoad {index}:{error}")))?;
    if bytes.is_empty() || bytes.len() > u32::MAX as usize {
        return Err(mlua::Error::runtime(format!("BitmapLoad {index}\"{name}\":len err!")));
    }

    // Validate the complete rectangle before allocating, including the packed
    // fast path. Every subsequent copy is infallible and stays inside the file.
    let needed = byte_size(w, h, "BitmapLoad")?;
    let end = source_end(x, y, w, h, max_w, "BitmapLoad")?;
    if needed == 0 || end as usize > bytes.len() {
        return Err(geometry_error("BitmapLoad"));
    }
    let mut bitmap = MrBitmap { w, h, ..MrBitmap::default() };

    if x == 0 && y == 0 && w == max_w {
        // The file is already the exact packed bitmap.
        let pointer = mr_malloc(env, bytes.len() as u32);
        if pointer.is_null() {
            return Err(mlua::Error::runtime(format!("BitmapLoad {index}\"{name}\":No memory!")));
        }
        env.mem.bytes_at_mut(pointer.cast(), bytes.len() as u32).copy_from_slice(&bytes);
        bitmap.p = pointer.cast();
        bitmap.buflen = bytes.len() as u32;
        env.mem.write(slot, bitmap);
        return Ok(());
    }

    // Cropped form: `max_w` is the source row stride in pixels.
    if needed as usize >= bytes.len() {
        return Err(mlua::Error::runtime(format!("BitmapLoad {index}\"{name}\":len err!")));
    }
    let pointer = mr_malloc(env, needed);
    if pointer.is_null() {
        return Err(mlua::Error::runtime(format!("BitmapLoad {index}\"{name}\":No memory!")));
    }
    let destination = env.mem.bytes_at_mut(pointer.cast(), needed);
    let row_bytes = usize::from(w) * 2;
    for row in 0..usize::from(h) {
        let row_start = ((y as usize + row) * usize::from(max_w) + x as usize) * 2;
        let out = row * row_bytes;
        destination[out..out + row_bytes].copy_from_slice(&bytes[row_start..row_start + row_bytes]);
    }
    bitmap.p = pointer.cast();
    bitmap.buflen = needed;
    env.mem.write(slot, bitmap);
    Ok(())
}

pub(super) fn register(lua: &Lua, context: &SharedLuaContext) -> mlua::Result<()> {
    let globals = lua.globals();
    let load_fn = create_api(lua, context, |_, env,
        (index, filename, x, y, w, h, max_w): (
            i64, mlua::LuaString, Option<i16>, Option<i16>, Option<u16>, Option<u16>, Option<u16>)| {
        let (_, index) = owned_slot(env, index, "BitmapLoad")?;
        load(env, index, &filename.as_bytes(), x.unwrap_or(0), y.unwrap_or(0),
            w.unwrap_or(0), h.unwrap_or(0), max_w.unwrap_or(0))
    })?;
    globals.set("BitmapLoad", load_fn.clone())?;
    globals.set("_bmpLoad", load_fn)?;

    let show = create_api(lua, context, |_, env,
        (index, x, y, rop, sx, sy, w, h): (
            i64, i16, i16, Option<u16>, Option<i16>, Option<i16>, Option<i16>, Option<i16>)| {
        let (slot, _) = slot(env, index, "BitmapShow")?;
        let bitmap: MrBitmap = env.mem.read(slot);
        if bitmap.p.is_null() {
            return Err(mlua::Error::runtime(format!("BitmapShow {index}:bitmap is nil!")));
        }
        let dimension = |value: Option<i16>, default| match value.unwrap_or(-1) {
            -1 => Ok(default),
            value => u16::try_from(value).map_err(|_| geometry_error("BitmapShow")),
        };
        let w = dimension(w, bitmap.w)?;
        let h = dimension(h, bitmap.h)?;
        let (sx, sy) = (sx.unwrap_or(0), sy.unwrap_or(0));
        check_source(bitmap, sx, sy, w, h, "BitmapShow")?;
        graphics::draw_bitmap(env, bitmap.p, x, y, w, h, rop.unwrap_or(BM_COPY),
            transcolor(env, bitmap.p), sx, sy, bitmap.w as i16);
        Ok(())
    })?;
    globals.set("BitmapShow", show.clone())?;
    globals.set("_bmpShow", show)?;

    let show_ex = create_api(lua, context, |_, env,
        (pointer, x, y, mw, w, h, rop, sx, sy): (
            i64, i16, i16, i16, u16, u16, Option<u16>, Option<i16>, Option<i16>)| {
        let p = MutPtr::<u16>::from_bits(u32::try_from(pointer)
            .map_err(|_| mlua::Error::runtime("BitmapShowEx: invalid bitmap pointer"))?);
        let (sx, sy) = (sx.unwrap_or(0), sy.unwrap_or(0));
        let stride = u16::try_from(mw).map_err(|_| geometry_error("BitmapShowEx"))?;
        let end = source_end(sx, sy, w, h, stride, "BitmapShowEx")?;
        check_pointer(p, end.max(byte_size(w, h, "BitmapShowEx")?), "BitmapShowEx")?;
        // Raw native pointers remain supported. For pointers into the bitmap
        // table, also enforce the actual buffer boundary, not just guest RAM.
        for index in 0..=BITMAPMAX {
            let bitmap: MrBitmap = env.mem.read(env.mythroad.state.mr_bitmap + index);
            if !bitmap.p.is_null() && p.to_bits() >= bitmap.p.to_bits()
                && u64::from(p.to_bits()) < u64::from(bitmap.p.to_bits()) + u64::from(bitmap.buflen)
            {
                check_bitmap(bitmap, "BitmapShowEx")?;
                let offset = p.to_bits() - bitmap.p.to_bits();
                if end.max(2) > bitmap.buflen - offset {
                    return Err(geometry_error("BitmapShowEx"));
                }
            }
        }
        graphics::draw_bitmap(env, p, x, y, w, h, rop.unwrap_or(BM_COPY),
            transcolor(env, p), sx, sy, mw);
        Ok(())
    })?;
    globals.set("BitmapShowEx", show_ex.clone())?;
    globals.set("_bmpShowEx", show_ex)?;

    let new = create_api(lua, context, |_, env, (index, w, h): (i64, u16, u16)| {
        let (slot, index) = owned_slot(env, index, "BitmapNew")?;
        if w == 0 || h == 0 {
            release(env, slot);
            return Ok(());
        }
        let size = byte_size(w, h, "BitmapNew")?;
        let mut bitmap: MrBitmap = env.mem.read(slot);
        if bitmap.p.is_null() || bitmap.buflen != size {
            release(env, slot);
            let pointer = mr_malloc(env, size);
            if pointer.is_null() {
                return Err(mlua::Error::runtime(format!("BitmapNew {index} :No memory!")));
            }
            env.mem.bytes_at_mut(pointer.cast(), size).fill(0);
            bitmap = env.mem.read(slot);
            bitmap.p = pointer.cast();
        }
        bitmap.buflen = size;
        bitmap.w = w;
        bitmap.h = h;
        env.mem.write(slot, bitmap);
        Ok(())
    })?;
    globals.set("BitmapNew", new.clone())?;
    globals.set("_bmpNew", new)?;

    let draw = create_api(lua, context, |_, env,
        (dst, dx, dy, src, sx, sy, w, h, a, b, c, d, rop): (
            i64, i16, i16, i64, i16, i16, u16, u16,
            Option<i16>, Option<i16>, Option<i16>, Option<i16>, Option<u16>)| {
        let (dst_slot, _) = slot(env, dst, "BitmapDraw")?;
        let (src_slot, _) = slot(env, src, "BitmapDraw")?;
        let destination: MrBitmap = env.mem.read(dst_slot);
        let source: MrBitmap = env.mem.read(src_slot);
        if destination.p.is_null() || source.p.is_null() {
            return Err(mlua::Error::runtime(format!("BitmapDraw:index {dst} or {src} invalid!")));
        }
        check_source(source, sx, sy, w, h, "BitmapDraw")?;
        check_bitmap(destination, "BitmapDraw")?;
        let src_draw = MrBitmapDraw {
            p: source.p, w: source.w, h: source.h, x: sx as u16, y: sy as u16 };
        let dst_draw = MrBitmapDraw {
            p: destination.p, w: destination.w, h: destination.h, x: dx as u16, y: dy as u16 };
        let trans = MrTransMatrix {
            a: a.unwrap_or(0), b: b.unwrap_or(0), c: c.unwrap_or(0), d: d.unwrap_or(0),
            rop: rop.unwrap_or(BM_COPY) };
        check_matrix(w, h, &dst_draw, &trans)?;
        let src_ptr: MutPtr<MrBitmapDraw> = env.mem.alloc(guest_size_of::<MrBitmapDraw>()).cast();
        let dst_ptr: MutPtr<MrBitmapDraw> = env.mem.alloc(guest_size_of::<MrBitmapDraw>()).cast();
        let trans_ptr: MutPtr<MrTransMatrix> = env.mem.alloc(guest_size_of::<MrTransMatrix>()).cast();
        if src_ptr.is_null() || dst_ptr.is_null() || trans_ptr.is_null() {
            env.mem.free(src_ptr.cast_void());
            env.mem.free(dst_ptr.cast_void());
            env.mem.free(trans_ptr.cast_void());
            return Err(mlua::Error::runtime("BitmapDraw:No memory!"));
        }
        env.mem.write(src_ptr, src_draw);
        env.mem.write(dst_ptr, dst_draw);
        env.mem.write(trans_ptr, trans);
        graphics::draw_bitmap_ex(env, src_ptr.cast_const(), dst_ptr.cast_const(), w, h,
            trans_ptr.cast_const(), transcolor(env, source.p));
        env.mem.free(src_ptr.cast_void());
        env.mem.free(dst_ptr.cast_void());
        env.mem.free(trans_ptr.cast_void());
        Ok(())
    })?;
    globals.set("BitmapDraw", draw.clone())?;
    globals.set("_bmpDraw", draw)?;

    let info = create_api(lua, context, |_, env, index: i64| {
        let (slot, _) = slot(env, index, "BitmapInfo")?;
        let bitmap: MrBitmap = env.mem.read(slot);
        Ok(mlua::MultiValue::from_vec(vec![
            Value::Number(bitmap.p.to_bits() as f64),
            Value::Number(bitmap.buflen as f64),
            Value::Number(bitmap.w as f64),
            Value::Number(bitmap.h as f64),
            Value::Number(bitmap.type_ as f64),
        ]))
    })?;
    globals.set("BitmapInfo", info.clone())?;
    globals.set("_bmpInfo", info)?;

    // Copy the visible screen into a bitmap slot (snapshot for later drawing).
    let get_screen = create_api(lua, context, |_, env, index: i64| {
        let (slot, index) = owned_slot(env, index, "BmGetScr")?;
        release(env, slot);
        let width = env.mythroad.state.mr_screen_w.get(&env.mem);
        let height = env.mythroad.state.mr_screen_h.get(&env.mem);
        let width = u16::try_from(width).map_err(|_| geometry_error("BmGetScr"))?;
        let height = u16::try_from(height).map_err(|_| geometry_error("BmGetScr"))?;
        let size = byte_size(width, height, "BmGetScr")?;
        let screen = env.mythroad.state.mr_screen_buf.get(&env.mem);
        if size == 0 {
            return Err(geometry_error("BmGetScr"));
        }
        check_pointer(screen, size, "BmGetScr")?;
        let source = env.mem.bytes_at(screen.cast::<u8>().cast_const(), size).to_vec();
        let pointer = mr_malloc(env, size);
        if pointer.is_null() {
            return Err(mlua::Error::runtime(format!("BmGetScr {index} :No memory!")));
        }
        env.mem.bytes_at_mut(pointer.cast(), size).copy_from_slice(&source);
        let mut bitmap: MrBitmap = env.mem.read(slot);
        bitmap.p = pointer.cast();
        bitmap.buflen = size;
        bitmap.w = width as u16;
        bitmap.h = height as u16;
        env.mem.write(slot, bitmap);
        Ok(())
    })?;
    globals.set("BmGetScr", get_screen.clone())?;
    globals.set("_bmpGetScr", get_screen)?;
    Ok(())
}
