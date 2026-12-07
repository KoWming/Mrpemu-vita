//! Checked Mythroad tile maps. The atlas is bitmap[i]; the destination is the
//! live screen (also exposed as bitmap[30]). No independent Lua-side map state.
use super::*;
use crate::mem::{Memory, LINEAR_MEMORY_SIZE};
use crate::mythroad::graphics::{self, MrBitmap, MrTile};
use crate::mythroad::{mr_free, BITMAPMAX, TILEMAX};

const INDEX_MASK: u16 = 0x03ff;
const TRANSPARENT: u16 = 0x0400;

fn error(api: &str, detail: &str) -> mlua::Error {
    mlua::Error::runtime(format!("{api}: {detail}"))
}

fn index(value: Option<i64>, api: &str) -> mlua::Result<u32> {
    u32::try_from(value.unwrap_or(0)).ok().filter(|i| *i < TILEMAX)
        .ok_or_else(|| error(api, "tile index out of range"))
}

fn size(tile: MrTile, api: &str) -> mlua::Result<u32> {
    if tile.w == 0 || tile.h == 0 || tile.tileh == 0 {
        return Err(error(api, "invalid tile geometry"));
    }
    u32::from(tile.w).checked_mul(u32::from(tile.h))
        .and_then(|n| n.checked_mul(2)).filter(|n| *n < LINEAR_MEMORY_SIZE)
        .ok_or_else(|| error(api, "map size overflow or exceeds guest memory"))
}

fn pointer<T>(p: MutPtr<T>, len: u32, api: &str) -> mlua::Result<()> {
    if p.to_bits() < Memory::NULL_PAGE_SIZE || p.to_bits() % 2 != 0
        || p.to_bits().checked_add(len).filter(|end| *end <= LINEAR_MEMORY_SIZE).is_none()
    {
        return Err(error(api, "invalid buffer range"));
    }
    Ok(())
}

fn map(env: &Environment, i: u32, api: &str) -> mlua::Result<(MrTile, MutPtr<i16>, u32)> {
    let tile: MrTile = env.mem.read(env.mythroad.state.mr_tile + i);
    let p: MutPtr<i16> = env.mem.read(env.mythroad.state.mr_map + i);
    if p.is_null() { return Err(error(api, "tile is nil")); }
    let len = size(tile, api)?;
    pointer(p, len, api)?;
    Ok((tile, p, len))
}

fn cell(tile: MrTile, x: i64, y: i64, api: &str) -> mlua::Result<u32> {
    if x < 0 || y < 0 || x >= i64::from(tile.w) || y >= i64::from(tile.h) {
        return Err(error(api, "map coordinates out of bounds"));
    }
    Ok(y as u32 * u32::from(tile.w) + x as u32)
}

fn set(env: &mut Environment, i: u32, x: i16, y: i16, w: u16, h: u16, tileh: u16) -> mlua::Result<()> {
    let slot = env.mythroad.state.mr_tile + i;
    let map_slot = env.mythroad.state.mr_map + i;
    let mut tile: MrTile = env.mem.read(slot);
    let old: MutPtr<i16> = env.mem.read(map_slot);
    let old_len = if old.is_null() { 0 } else { map(env, i, "TileSet")?.2 };
    if w == 0 {
        // The C release path leaves old geometry behind. Clear it, but preserve
        // the independent selection rectangle and never leave a freed pointer.
        tile.x = x; tile.y = y; tile.w = 0; tile.h = 0; tile.tileh = 0;
        env.mem.write(map_slot, MutPtr::<i16>::null());
        env.mem.write(slot, tile);
        if !old.is_null() { mr_free(env, old.cast_void(), old_len); }
        return Ok(());
    }
    tile.x = x; tile.y = y; tile.w = w; tile.h = h; tile.tileh = tileh;
    let len = size(tile, "TileSet")?;
    if old_len == len {
        // Native preserves values when reshaping to the same cell count.
        env.mem.write(slot, tile);
        return Ok(());
    }
    let p = mr_malloc(env, len);
    if p.is_null() { return Err(error("TileSet", "No memory!")); }
    env.mem.bytes_at_mut(p.cast(), len).fill(0);
    env.mem.write(map_slot, p.cast::<i16>());
    env.mem.write(slot, tile);
    if !old.is_null() { mr_free(env, old.cast_void(), old_len); }
    Ok(())
}

fn draw(env: &mut Environment, i: u32) -> mlua::Result<()> {
    let (tile, map, _) = map(env, i, "TileDraw")?;
    let bitmap: MrBitmap = env.mem.read(env.mythroad.state.mr_bitmap + i);
    // _DrawBitmap takes a signed stride. Check the whole atlas before offsets.
    if bitmap.w == 0 || bitmap.w > i16::MAX as u16 || bitmap.h == 0 {
        return Err(error("TileDraw", "invalid atlas geometry or stride"));
    }
    let atlas_len = u32::from(bitmap.w).checked_mul(u32::from(bitmap.h))
        .and_then(|n| n.checked_mul(2)).ok_or_else(|| error("TileDraw", "atlas size overflow"))?;
    if atlas_len > bitmap.buflen { return Err(error("TileDraw", "atlas buffer too short")); }
    pointer(bitmap.p, bitmap.buflen, "TileDraw")?;
    let sw = env.mythroad.state.mr_screen_w.get(&env.mem);
    let sh = env.mythroad.state.mr_screen_h.get(&env.mem);
    let screen = env.mythroad.state.mr_screen_buf.get(&env.mem);
    let screen_bitmap: MrBitmap = env.mem.read(env.mythroad.state.mr_bitmap + BITMAPMAX);
    if sw <= 0 || sh <= 0 || sw > i32::from(i16::MAX) || sh > i32::from(i16::MAX)
        || screen_bitmap.p != screen || i32::from(screen_bitmap.w) != sw || i32::from(screen_bitmap.h) != sh
        || (sw as u32).checked_mul(sh as u32).and_then(|n| n.checked_mul(2))
            .is_none_or(|len| len > screen_bitmap.buflen)
    {
        return Err(error("TileDraw", "invalid shared screen buffer"));
    }
    pointer(screen, screen_bitmap.buflen, "TileDraw")?;
    let (tw, th) = (i32::from(bitmap.w), i32::from(tile.tileh));
    let (x, y) = (i32::from(tile.x), i32::from(tile.y));
    let x_start = ((-x).max(0) / tw).min(i32::from(tile.w));
    let y_start = ((-y).max(0) / th).min(i32::from(tile.h));
    let x_end = ((sw - x + tw - 1) / tw).clamp(0, i32::from(tile.w));
    let y_end = ((sh - y + th - 1) / th).clamp(0, i32::from(tile.h));
    let frame_pixels = u32::from(bitmap.w) * u32::from(tile.tileh);
    let transparent: u16 = env.mem.read(bitmap.p);
    // Two bounded passes avoid partial screen changes on an invalid visible
    // frame, without allocating a potentially huge host-side draw-command list.
    for execute in [false, true] {
        for dy in y_start..y_end {
            for dx in x_start..x_end {
                let value = env.mem.read(map + (dy as u32 * u32::from(tile.w) + dx as u32)) as u16;
                let frame = u32::from(value & INDEX_MASK);
                if frame == u32::from(INDEX_MASK) { continue; }
                let (draw_x, draw_y) = (dx * tw + x, dy * th + y);
                // This is whole-tile selection, NOT a pixel clipping rectangle.
                if draw_x + tw < i32::from(tile.x1) || draw_x >= i32::from(tile.x2)
                    || draw_y + th < i32::from(tile.y1) || draw_y >= i32::from(tile.y2) { continue; }
                let rows = (frame + 1) * u32::from(tile.tileh);
                if rows > u32::from(bitmap.h)
                    || rows.checked_mul(u32::from(bitmap.w)).and_then(|n| n.checked_mul(2))
                        .is_none_or(|end| end > bitmap.buflen)
                { return Err(error("TileDraw", "frame outside atlas buffer")); }
                // C's transparent path ignores transform bits. Opaque 90/270
                // on non-square frames reads outside the frame in C; reject
                // rather than silently skipping those pixels in the helper.
                if value & TRANSPARENT == 0 && ((value >> 11) & 1) != 0 && tw != th {
                    return Err(error("TileDraw", "quarter-turn requires square opaque tiles"));
                }
                let draw_x = i16::try_from(draw_x).map_err(|_| error("TileDraw", "x overflow"))?;
                let draw_y = i16::try_from(draw_y).map_err(|_| error("TileDraw", "y overflow"))?;
                if execute {
                    let rop = (value & 0xfc00) | if value & TRANSPARENT != 0 { 6 } else { 2 };
                    graphics::draw_bitmap(env, bitmap.p + frame * frame_pixels, draw_x, draw_y,
                        bitmap.w, tile.tileh, rop, transparent, 0, 0, bitmap.w as i16);
                }
            }
        }
    }
    Ok(())
}

// Unlike the general resource reader, a map knows its exact byte length.
// Check filesystem metadata BEFORE allocating/reading an untrusted file.
fn load_resource(env: &mut Environment, filename: &[u8], len: u32) -> mlua::Result<MutPtr<i16>> {
    if filename.is_empty() || filename.len() > dsm::DSM_MAX_FILE_LEN - 3 || filename.contains(&0) {
        return Err(error("TileLoad", "invalid resource filename"));
    }
    let name_len = filename.len() as u32 + 1;
    let name = mr_malloc(env, name_len).cast::<u8>();
    if name.is_null() { return Err(error("TileLoad", "No memory for filename!")); }
    let out = env.mem.bytes_at_mut(name, name_len);
    out[..filename.len()].copy_from_slice(filename);
    out[filename.len()] = 0;
    let is_file = dsm::mr_info(env, name.cast_const()) == 1;
    let file_len = if is_file { dsm::mr_get_len(env, name.cast_const()) } else { -1 };
    if is_file && i64::from(file_len) != i64::from(len) {
        mr_free(env, name.cast_void(), name_len);
        return Err(error("TileLoad", "map resource length mismatch"));
    }
    let handle = if is_file { dsm::mr_open(env, name.cast_const(), 1) } else { 0 };
    mr_free(env, name.cast_void(), name_len);
    if is_file {
        if handle == 0 { return Err(error("TileLoad", "cannot open map resource")); }
        let p = mr_malloc(env, len).cast::<u8>();
        if p.is_null() {
            dsm::mr_close(env, handle as u32);
            return Err(error("TileLoad", "No memory!"));
        }
        let mut copied = 0;
        while copied < len {
            let count = dsm::mr_read(env, handle as u32, (p + copied).cast_void(), len - copied);
            if count <= 0 || count as u32 > len - copied { break; }
            copied += count as u32;
        }
        let closed = dsm::mr_close(env, handle as u32);
        if copied != len || closed != MrResult::Success as i32 {
            mr_free(env, p.cast_void(), len);
            return Err(error("TileLoad", "short read or close failure"));
        }
        return Ok(p.cast());
    }
    let name = crate::encoding::gb_to_utf8_string(filename);
    let bytes = dsm::read_current_package_file(env, &name).map_err(|err| error("TileLoad", &err))?;
    if bytes.len() != len as usize { return Err(error("TileLoad", "map resource length mismatch")); }
    let p = mr_malloc(env, len);
    if p.is_null() { return Err(error("TileLoad", "No memory!")); }
    env.mem.bytes_at_mut(p.cast(), len).copy_from_slice(&bytes);
    Ok(p.cast())
}

pub(super) fn register(lua: &Lua, context: &SharedLuaContext) -> mlua::Result<()> {
    let globals = lua.globals();
    globals.set("TileSet", create_api(lua, context, |_, env,
        (i,x,y,w,h,tileh): (Option<i64>,Option<i16>,Option<i16>,Option<u16>,Option<u16>,Option<u16>)| {
        set(env, index(i,"TileSet")?, x.unwrap_or(0), y.unwrap_or(0),
            w.unwrap_or(0), h.unwrap_or(0), tileh.unwrap_or(0))
    })?)?;
    globals.set("TileSetRect", create_api(lua, context, |_, env,
        (i,x1,y1,x2,y2): (Option<i64>,Option<i16>,Option<i16>,Option<i16>,Option<i16>)| {
        let i = index(i,"TileSetRect")?;
        let (x1,y1,x2,y2) = (x1.unwrap_or(0),y1.unwrap_or(0),x2.unwrap_or(0),y2.unwrap_or(0));
        if x1 > x2 || y1 > y2 { return Err(error("TileSetRect", "inverted rectangle")); }
        let slot = env.mythroad.state.mr_tile + i;
        let mut tile: MrTile = env.mem.read(slot);
        tile.x1=x1; tile.y1=y1; tile.x2=x2; tile.y2=y2;
        env.mem.write(slot,tile);
        Ok(())
    })?)?;
    globals.set("TileDraw", create_api(lua, context, |_, env, i: Option<i64>| {
        draw(env,index(i,"TileDraw")?)
    })?)?;
    globals.set("GetTile", create_api(lua, context, |_, env,
        (i,x,y): (Option<i64>,Option<i64>,Option<i64>)| {
        let (tile,p,_) = map(env,index(i,"GetTile")?,"GetTile")?;
        Ok(env.mem.read(p + cell(tile,x.unwrap_or(0),y.unwrap_or(0),"GetTile")?))
    })?)?;
    globals.set("SetTile", create_api(lua, context, |_, env,
        (i,x,y,value): (Option<i64>,Option<i64>,Option<i64>,Option<i64>)| {
        let (tile,p,_) = map(env,index(i,"SetTile")?,"SetTile")?;
        let offset = cell(tile,x.unwrap_or(0),y.unwrap_or(0),"SetTile")?;
        let value = value.unwrap_or(0);
        if !(-32768..=65535).contains(&value) { return Err(error("SetTile", "value outside 16-bit range")); }
        env.mem.write(p + offset,value as i16);
        Ok(())
    })?)?;
    globals.set("TileShift", create_api(lua, context, |_, env,
        (i,mode): (Option<i64>,Option<i64>)| {
        let (tile,p,len) = map(env,index(i,"TileShift")?,"TileShift")?;
        let mode = mode.unwrap_or(0);
        if !(0..=3).contains(&mode) { return Err(error("TileShift", "invalid mode")); }
        let bytes = env.mem.bytes_at_mut(p.cast(),len);
        let row = usize::from(tile.w)*2;
        match mode {
            0 => bytes.copy_within(row..,0),
            1 => bytes.copy_within(..len as usize-row,row),
            // Native has a w * -1 typo here. Use w - 1 cells, retaining
            // the vacated edge unchanged, just like vertical memmove.
            2 => for line in bytes.chunks_exact_mut(row) { line.copy_within(2..,0); },
            3 => for line in bytes.chunks_exact_mut(row) { line.copy_within(..row-2,2); },
            _ => return Err(error("TileShift", "invalid mode")),
        }
        Ok(())
    })?)?;
    globals.set("TileLoad", create_api(lua, context, |_, env,
        (i,filename): (Option<i64>,mlua::LuaString)| {
        let i = index(i,"TileLoad")?;
        let tile: MrTile = env.mem.read(env.mythroad.state.mr_tile+i);
        let len = size(tile,"TileLoad")?;
        let old: MutPtr<i16> = env.mem.read(env.mythroad.state.mr_map+i);
        if !old.is_null() { map(env,i,"TileLoad")?; }
        let p = load_resource(env,&filename.as_bytes(),len)?;
        // Guest words are little-endian, as are map files. Publish only after
        // the complete resource has been checked and copied successfully.
        env.mem.write(env.mythroad.state.mr_map+i,p);
        if !old.is_null() { mr_free(env,old.cast_void(),len); }
        Ok(())
    })?)?;
    Ok(())
}
