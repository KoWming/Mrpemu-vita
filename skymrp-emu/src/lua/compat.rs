//! Mythroad Lua compatibility APIs backed by existing emulator implementations.
use super::*;
use crate::mythroad::graphics;

fn rgb(r: u8, g: u8, b: u8) -> u16 {
    ((u16::from(r) >> 3) << 11) | ((u16::from(g) >> 2) << 5) | (u16::from(b) >> 3)
}

pub(super) fn register(lua: &Lua, context: &SharedLuaContext) -> mlua::Result<()> {
    let globals = lua.globals();
    globals.set("_drawPoint", create_api(lua, context, |_, env, (x,y,r,g,b): (i16,i16,u8,u8,u8)| {
        graphics::draw_point(env, x,y,rgb(r,g,b));
        Ok(())
    })?)?;
    globals.set("_drawLine", create_api(lua, context, |_, env, (x1,y1,x2,y2,r,g,b): (i16,i16,i16,i16,u8,u8,u8)| {
        let (mut x1, mut y1, mut x2, mut y2) = (i32::from(x1),i32::from(y1),i32::from(x2),i32::from(y2));
        let swap = (x2-x1).abs() < (y2-y1).abs();
        if swap { std::mem::swap(&mut x1,&mut y1); std::mem::swap(&mut x2,&mut y2); }
        if x1>x2 { std::mem::swap(&mut x1,&mut x2); std::mem::swap(&mut y1,&mut y2); }
        let dx=x2-x1;
        let c1=2*(y2-y1).abs();
        let dy=if y2<y1 {-1} else {1};
        let mut error=c1-dx;
        let c2=error-dx;
        let mut y=y1;
        for x in x1..=x2 {
            graphics::draw_point(env, if swap {y} else {x} as i16, if swap {x} else {y} as i16, rgb(r,g,b));
            if error<0 { error+=c1; } else { y+=dy; error+=c2; }
        }
        Ok(())
    })?)?;
    globals.set("_drawRect", create_api(lua, context, |_, env,
        (x,y,w,h,r,g,b): (i16,i16,i16,i16,u8,u8,u8)| {
        graphics::draw_rect(env, x.into(), y.into(), w.into(), h.into(), r,g,b);
        Ok(())
    })?)?;
    globals.set("_clearScr", create_api(lua, context, |_, env, (r,g,b): (u8,u8,u8)| {
        let w = env.mythroad.state.mr_screen_w.get(&env.mem);
        let h = env.mythroad.state.mr_screen_h.get(&env.mem);
        graphics::draw_rect(env, 0, 0, w, h, r,g,b);
        Ok(())
    })?)?;
    globals.set("_drawText", create_api(lua, context, |_, env,
        (text,x,y,r,g,b,unicode,size): (mlua::LuaString,i16,i16,u8,u8,u8,Option<bool>,Option<u16>)| {
        // Normalize to bounded, terminated UCS-2, then use the same font renderer
        // as native packages. This avoids overreads on odd/missing terminators.
        // Only the chunk converter repairs lunify's Latin-1 -> UTF-8 expansion.
        // Do not guess UTF-8 here: valid GBK/string.char bytes can look like it.
        let mut bytes: Vec<u8> = text_codepoints(&text.as_bytes(), unicode.unwrap_or(false))
            .into_iter().flat_map(u16::to_be_bytes).collect();
        bytes.extend_from_slice(&[0, 0]);
        let ptr = env.mem.alloc_and_write_cstr(&bytes);
        graphics::draw_text(env, ptr.cast_const(), x.into(),y.into(),r,g,b,1,
            size.unwrap_or(font::FontSize::Medium as u16));
        env.mem.free(ptr.cast_void());
        Ok(())
    })?)?;
    globals.set("_dispUp", create_api(lua, context, |_, env, (x,y,w,h,index): (i16,i16,u16,u16,Option<u16>)| {
        // The default slot is the framebuffer. Off-screen bitmap publication
        // needs the bitmap API and must not silently draw the wrong buffer.
        if index.unwrap_or(crate::mythroad::BITMAPMAX as u16) != crate::mythroad::BITMAPMAX as u16 {
            return Err(mlua::Error::runtime("_dispUp: off-screen bitmap publication is not implemented"));
        }
        graphics::disp_up_ex(env, x,y,w,h);
        Ok(())
    })?)?;
    globals.set("_dispUpEx", create_api(lua, context, |_, env, (x,y,w,h): (i16,i16,u16,u16)| {
        graphics::disp_up_ex(env, x,y,w,h);
        Ok(())
    })?)?;
    // Reference runtime registers both the canonical and underscore spellings
    // for the same entry points; games use either.
    for (canonical, underscore) in [
        ("DrawPoint", "_drawPoint"), ("DrawLine", "_drawLine"), ("DrawRect", "_drawRect"),
        ("DrawText", "_drawText"), ("ClearScreen", "_clearScr"),
        ("DispUp", "_dispUp"), ("DispUpEx", "_dispUpEx"),
    ] {
        globals.set(canonical, globals.get::<Function>(underscore)?)?;
    }
    Ok(())
}
