//! Checked Lua bindings for Mythroad's vertically stacked RGB565 sprite sheets.
use super::*;
use crate::mem::guest_size_of;
use crate::mythroad::graphics::{self, MrBitmap, MrBitmapDraw, MrSprite, MrTransMatrix};
use crate::mythroad::SPRITEMAX;

const TRANSPARENT: u16 = 6;
const INDEX_MASK: u16 = 0x03ff;

fn index(value: i64, api: &str) -> mlua::Result<u32> {
    u32::try_from(value).ok().filter(|i| *i < SPRITEMAX)
        .ok_or_else(|| mlua::Error::runtime(format!("{api}:index {value} invalid!")))
}

struct Frame { p: MutPtr<u16>, w: u16, h: u16, transparent: u16 }

fn frame(env: &Environment, i: i64, frame: i64, mask: bool, api: &str) -> mlua::Result<Frame> {
    let i = index(i, api)?;
    let frame = u16::try_from(frame)
        .map_err(|_| mlua::Error::runtime(format!("{api}: invalid frame index")))?;
    // Only DrawEx masks the frame flags in the reference implementation.
    let frame = u32::from(if mask { frame & INDEX_MASK } else { frame });
    let bitmap: MrBitmap = env.mem.read(env.mythroad.state.mr_bitmap + i);
    let sprite: MrSprite = env.mem.read(env.mythroad.state.mr_sprite + i);
    if bitmap.p.is_null() {
        return Err(mlua::Error::runtime(format!("{api}:Sprite {i} is nil!")));
    }
    // draw_bitmap's row stride is signed. Reject instead of silently wrapping.
    if bitmap.w == 0 || bitmap.w > i16::MAX as u16 || bitmap.h == 0 || sprite.h == 0 {
        return Err(mlua::Error::runtime(format!("{api}: invalid sprite dimensions")));
    }
    let end_row = (frame + 1) * u32::from(sprite.h);
    let end_bytes = end_row.checked_mul(u32::from(bitmap.w)).and_then(|v| v.checked_mul(2));
    if end_row > u32::from(bitmap.h) || end_bytes.is_none_or(|end| end > bitmap.buflen)
        || bitmap
            .p
            .to_bits()
            .checked_add(end_bytes.unwrap_or(u32::MAX))
            .is_none_or(|end| end > crate::mem::LINEAR_MEMORY_SIZE)
    {
        return Err(mlua::Error::runtime(format!("{api}: frame outside bitmap buffer")));
    }
    let offset = frame * u32::from(sprite.h) * u32::from(bitmap.w);
    Ok(Frame { p: bitmap.p + offset, w: bitmap.w, h: sprite.h,
        // Transparency belongs to the whole sheet, not each individual frame.
        transparent: env.mem.read(bitmap.p) })
}

// The shared C-compatible renderer uses i32 intermediates. Validate all their
// worst-case magnitudes before dispatch rather than changing native algorithms.
fn check_matrix(f: &Frame, t: &MrTransMatrix, x: u16, y: u16, sw: u16, sh: u16) -> mlua::Result<()> {
    let [a,b,c,d] = [t.a,t.b,t.c,t.d].map(i64::from);
    let (w,h) = (i64::from(f.w), i64::from(f.h));
    let det = a*d-b*c;
    let cx = i64::from(x as i16)+w/2;
    let cy = i64::from(y as i16)+h/2;
    let dx = cx.abs().max((i64::from(sw)-cx).abs());
    let dy = cy.abs().max((i64::from(sh)-cy).abs());
    let bounds = [det.abs(), (w*det).abs(), (h*det).abs(),
        c.abs()*w+d.abs()*h,
        ((w*det)>>9).abs()+b.abs()*dy,
        ((h*det)>>9).abs()+a.abs()*dy,
        a.abs()*dy+c.abs()*dx, d.abs()*dx+b.abs()*dy];
    if bounds.into_iter().any(|v| v > i64::from(i32::MAX)) {
        return Err(mlua::Error::runtime("SpriteDrawEx: matrix arithmetic exceeds renderer range"));
    }
    Ok(())
}

pub(super) fn register(lua: &Lua, context: &SharedLuaContext) -> mlua::Result<()> {
    let globals = lua.globals();
    globals.set("SpriteSet", create_api(lua, context, |_, env, (i,h): (i64,i64)| {
        let i = index(i, "SpriteSet")?;
        let h = u16::try_from(h).ok().filter(|h| *h > 0)
            .ok_or_else(|| mlua::Error::runtime("SpriteSet: invalid sprite height"))?;
        // SpriteSet can precede BitmapLoad; validate frame geometry on use.
        env.mem.write(env.mythroad.state.mr_sprite + i, MrSprite { h });
        Ok(())
    })?)?;
    globals.set("SpriteDraw", create_api(lua, context, |_, env,
        (i,n,x,y,rop): (i64,i64,Option<i16>,Option<i16>,Option<u16>)| {
        let f = frame(env, i,n,false,"SpriteDraw")?;
        let rop = rop.unwrap_or(TRANSPARENT);
        if !(rop <= 9 || (rop > 0x0400 && matches!(rop & INDEX_MASK, 2 | 6))) {
            return Err(mlua::Error::runtime("SpriteDraw: unsupported raster operation"));
        }
        graphics::draw_bitmap(env,f.p,x.unwrap_or(0),y.unwrap_or(0),f.w,f.h,rop,
            f.transparent,0,0,f.w as i16);
        Ok(())
    })?)?;
    globals.set("SpriteCheck", create_api(lua, context, |_, env,
        (i,n,x,y,color): (i64,i64,Option<i16>,Option<i16>,Option<u32>)| {
        let f = frame(env,i,n,false,"SpriteCheck")?;
        let rgb = color.unwrap_or(0);
        let color = (((rgb >> 19) & 31) << 11 | ((rgb >> 10) & 63) << 5 | ((rgb >> 3) & 31)) as u16;
        Ok(graphics::bitmap_check(env,f.p.cast_const(),x.unwrap_or(0),y.unwrap_or(0),f.w,f.h,f.transparent,color))
    })?)?;
    globals.set("SpriteDrawEx", create_api(lua, context, |_, env,
        (i,n,x,y,a,b,c,d): (i64,i64,Option<i16>,Option<i16>,Option<i16>,Option<i16>,Option<i16>,Option<i16>)| {
        let f = frame(env,i,n,true,"SpriteDrawEx")?;
        let screen = env.mythroad.state.mr_screen_buf.get(&env.mem);
        let sw = u16::try_from(env.mythroad.state.mr_screen_w.get(&env.mem)).unwrap_or(0);
        let sh = u16::try_from(env.mythroad.state.mr_screen_h.get(&env.mem)).unwrap_or(0);
        if screen.is_null() || sw == 0 || sh == 0 {
            return Err(mlua::Error::runtime("SpriteDrawEx: invalid screen buffer"));
        }
        let trans = MrTransMatrix { a:a.unwrap_or(0), b:b.unwrap_or(0), c:c.unwrap_or(0), d:d.unwrap_or(0), rop:TRANSPARENT };
        let (x,y) = (x.unwrap_or(0) as u16,y.unwrap_or(0) as u16);
        check_matrix(&f,&trans,x,y,sw,sh)?;
        let src: MutPtr<MrBitmapDraw> = env.mem.alloc(guest_size_of::<MrBitmapDraw>()).cast();
        let dst: MutPtr<MrBitmapDraw> = env.mem.alloc(guest_size_of::<MrBitmapDraw>()).cast();
        let matrix: MutPtr<MrTransMatrix> = env.mem.alloc(guest_size_of::<MrTransMatrix>()).cast();
        let result = if src.is_null() || dst.is_null() || matrix.is_null() {
            Err(mlua::Error::runtime("SpriteDrawEx:No memory!"))
        } else {
            env.mem.write(src,MrBitmapDraw { p:f.p,w:f.w,h:f.h,x:0,y:0 });
            env.mem.write(dst,MrBitmapDraw { p:screen,w:sw,h:sh,x,y });
            env.mem.write(matrix,trans);
            graphics::draw_bitmap_ex(env,src.cast_const(),dst.cast_const(),f.w,f.h,matrix.cast_const(),f.transparent);
            Ok(())
        };
        env.mem.free(src.cast_void());
        env.mem.free(dst.cast_void());
        env.mem.free(matrix.cast_void());
        result
    })?)?;
    Ok(())
}
