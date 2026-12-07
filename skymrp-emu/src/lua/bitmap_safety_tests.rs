use super::*;

fn environment() -> Environment {
    struct Host;
    impl crate::hosted::Host for Host {
        fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
    }
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("skymrp-bitmap-safety-{}-{}", std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let mut bytes = b"MRPG".to_vec();
    bytes.extend_from_slice(&232u32.to_le_bytes());
    bytes.resize(240, 0);
    bytes[8..12].copy_from_slice(&240u32.to_le_bytes());
    let path = dir.join("probe.mrp");
    std::fs::write(&path, bytes).unwrap();
    std::fs::write(dir.join("image.bin"), [0u8; 16]).unwrap();
    let options = crate::options::Options::default();
    let window = crate::window::Window::hosted(Box::new(Host), &options);
    let mut env = Environment::with_window(path, options, window).unwrap();
    crate::mythroad::reset_resource_tables(&mut env);
    env
}

#[test]
fn invalid_geometry_and_reserved_screen_return_lua_errors() {
    let mut env = environment();
    let context = Rc::new(LuaContext::new(1));
    let lua = Lua::new();
    register(&lua, &context).unwrap();
    let _guard = ActiveEnvironmentGuard::install(&context, &mut env).unwrap();
    lua.load(r#"
        local function fails(f) assert(not pcall(f)) end
        BitmapNew(1, 2, 2)
        local p = BitmapInfo(1)
        fails(function() BitmapNew(1, 65535, 65535) end)
        assert(BitmapInfo(1) == p)
        fails(function() BitmapShow(1, 0, 0, 2, -1, 0, 1, 1) end)
        fails(function() BitmapShow(1, 0, 0, 2, 0, 1, 2, 2) end)
        fails(function() BitmapShow(1, 0, 0, 2, 0, 0, -2, 1) end)
        fails(function() _bmpShowEx(p, 0, 0, 2, 2, 3) end)
        fails(function() _bmpShowEx(25165822, 0, 0, 2, 2, 2) end)
        fails(function() _bmpShowEx(p, 0, 0, -1, 2, 2) end)
        _bmpShowEx(p, 0, 0, 2, 2, 2)
        local screen = BitmapInfo(30)
        fails(function() BitmapLoad(30, '*') end)
        fails(function() BitmapNew(30, 0, 0) end)
        fails(function() BmGetScr(30) end)
        assert(BitmapInfo(30) == screen)
    "#).exec().unwrap();
}

#[test]
fn bitmap_draw_rejects_extreme_matrices_and_preserves_identity_pixels() {
    let mut env = environment();
    let context = Rc::new(LuaContext::new(1));
    let lua = Lua::new();
    register(&lua, &context).unwrap();
    {
        let _guard = ActiveEnvironmentGuard::install(&context, &mut env).unwrap();
        lua.load("BitmapNew(1, 2, 2); BitmapNew(2, 2, 2)").exec().unwrap();
    }
    let source: MrBitmap = env.mem.read(env.mythroad.state.mr_bitmap + 1);
    let expected = [0xf800u16, 0x07e0, 0x001f, 0xffff];
    for (index, pixel) in expected.iter().enumerate() {
        env.mem.write(source.p + index as u32, *pixel);
    }
    {
        let _guard = ActiveEnvironmentGuard::install(&context, &mut env).unwrap();
        lua.load(r#"
            local function rejects(x,y,a,b,c,d)
                local ok,err = pcall(function()
                    BitmapDraw(2,x,y,1,0,0,2,2,a,b,c,d,2)
                end)
                assert(not ok and string.find(tostring(err), 'matrix arithmetic'))
            end
            rejects(0,0,-32768,-32768,32767,-32768)
            rejects(0,0,-32768,0,0,-32768)
            -- Nearly singular matrices keep the determinant small but overflow
            -- inverse mapping when the wrapped destination origin is far away.
            rejects(-1,-1,32767,32766,32766,32765)
            BitmapDraw(2,0,0,1,0,0,2,2,0,0,0,0,2)
            BitmapDraw(2,0,0,1,0,0,2,2,256,0,0,256,2)
        "#).exec().unwrap();
    }
    let destination: MrBitmap = env.mem.read(env.mythroad.state.mr_bitmap + 2);
    for (index, pixel) in expected.iter().enumerate() {
        assert_eq!(env.mem.read::<u16, true>(destination.p + index as u32), *pixel);
    }
}

#[test]
fn crop_errors_do_not_allocate_or_leave_stale_slots() {
    let mut env = environment();
    let warm = mr_malloc(&mut env, 8);
    mr_free(&mut env, warm, 8);
    let available = env.mythroad.state.heap.mem_left.get(&env.mem);
    for (x, y, w, h, stride) in [(-1, 0, 1, 1, 4), (0, -1, 1, 1, 4),
        (3, 0, 2, 1, 4), (0, 2, 1, 1, 4), (0, 0, 4, 3, 4),
        (0, 0, 65535, 65535, 65535)] {
        assert!(load(&mut env, 1, b"image.bin", x, y, w, h, stride).is_err());
        assert_eq!(env.mythroad.state.heap.mem_left.get(&env.mem), available);
        let bitmap: MrBitmap = env.mem.read(env.mythroad.state.mr_bitmap + 1);
        assert!(bitmap.p.is_null());
    }
    load(&mut env, 1, b"image.bin", 1, 1, 2, 1, 4).unwrap();
    assert!(load(&mut env, 1, b"missing.bin", 0, 0, 2, 2, 2).is_err());
    assert_eq!(env.mythroad.state.heap.mem_left.get(&env.mem), available);
    load(&mut env, 1, b"image.bin", 0, 0, 4, 2, 4).unwrap();
    load(&mut env, 1, b"*", 0, 0, 0, 0, 0).unwrap();
    assert_eq!(env.mythroad.state.heap.mem_left.get(&env.mem), available);
}

#[test]
fn sound_read_failure_clears_slot_before_reallocation() {
    let mut env = environment();
    let context = Rc::new(LuaContext::new(1));
    let lua = Lua::new();
    super::super::sound::register(&lua, &context).unwrap();
    let slot = env.mythroad.state.mr_sound;
    let p = mr_malloc(&mut env, 16);
    env.mem.write(slot, crate::mythroad::MrSound { p, buflen: 16, type_: 0 });
    {
        let _guard = ActiveEnvironmentGuard::install(&context, &mut env).unwrap();
        lua.load("assert(not pcall(function() SoundSet(0, 'missing.bin') end))").exec().unwrap();
    }
    let sound: crate::mythroad::MrSound = env.mem.read(slot);
    assert!(sound.p.is_null());
    assert_eq!(sound.buflen, 0);
    let reused = mr_malloc(&mut env, 16);
    assert_eq!(p, reused);
    env.mem.bytes_at_mut(reused.cast(), 16).fill(0xa5);
    let remaining = env.mythroad.state.heap.mem_left.get(&env.mem);
    {
        let _guard = ActiveEnvironmentGuard::install(&context, &mut env).unwrap();
        lua.load("SoundSet(0, '*'); assert(not pcall(function() BgMusicSet('missing.bin') end))").exec().unwrap();
    }
    assert_eq!(env.mythroad.state.heap.mem_left.get(&env.mem), remaining);
    assert_eq!(env.mem.bytes_at(reused.cast::<u8>(), 16), &[0xa5; 16]);
}
