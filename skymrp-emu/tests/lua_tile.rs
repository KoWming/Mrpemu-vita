#![cfg(all(feature = "embedded", feature = "lua"))]
//! Public hosted fixtures. Expectations come from mythroad.c, not the binding.
use skymrp::{run_hosted, Host, RunOutcome};
use std::sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex};

static NEXT: AtomicUsize = AtomicUsize::new(0);
const KEY: u16 = 0xf81f;
const FRAME0: [u16; 4] = [KEY, 0xf800, 0x07e0, 0x001f];
const FRAME1: [u16; 4] = [0xffff, KEY, 0x07ff, 0xffe0];
fn package(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut data = b"MRPG".to_vec();
    data.extend_from_slice(&232u32.to_le_bytes());
    data.resize(240, 0);
    for (name, bytes) in entries {
        data.extend_from_slice(&((name.len() + 1) as u32).to_le_bytes());
        data.extend_from_slice(name.as_bytes()); data.push(0);
        data.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        data.extend_from_slice(bytes);
    }
    let len = data.len() as u32;
    data[8..12].copy_from_slice(&len.to_le_bytes());
    data
}
struct Pixels(Arc<Mutex<Vec<u8>>>);
impl Host for Pixels {
    fn present_rgb565(&mut self, data: &[u8], w: u32, h: u32) {
        assert_eq!((w, h), (240, 320));
        *self.0.lock().unwrap() = data.to_vec();
    }
}
fn run(source: &str) -> Vec<u16> {
    run_with_files(source, |_| {})
}
fn run_with_files(source: &str, setup: impl FnOnce(&std::path::Path)) -> Vec<u16> {
    let dir = std::env::temp_dir().join(format!("skymrp-tile-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let sheet: Vec<u8> = FRAME0.into_iter().chain(FRAME1).flat_map(u16::to_le_bytes).collect();
    let map: Vec<u8> = [0u16, 0x401, 0x3ff, 1].into_iter().flat_map(u16::to_le_bytes).collect();
    let path = dir.join("tile.mrp");
    std::fs::write(&path, package(&[("start.mr", source.as_bytes()), ("sheet.bin", &sheet),
        ("map.bin", &map), ("short.bin", &[0, 0]), ("odd.bin", &[0, 0, 0]),
        ("long.bin", &[0; 10]), ("override.bin", &map), ("mismatch.bin", &map)])).unwrap();
    setup(&dir);
    let pixels = Arc::new(Mutex::new(Vec::new()));
    assert_eq!(run_hosted(path, Pixels(pixels.clone())), Ok(RunOutcome::Exited));
    let result = pixels.lock().unwrap().chunks_exact(2).map(|b| u16::from_ne_bytes([b[0], b[1]])).collect();
    result
}
fn stamp(out: &mut [u16], x: i32, y: i32, frame: [u16; 4], transparent: bool) {
    for sy in 0..2 { for sx in 0..2 {
        let (dx, dy) = (x + sx, y + sy);
        let pixel = frame[(sy * 2 + sx) as usize];
        if (0..240).contains(&dx) && (0..320).contains(&dy) && (!transparent || pixel != KEY) {
            out[(dy * 240 + dx) as usize] = pixel;
        }
    }}
}
fn equal_screen(actual: Vec<u16>, expected: Vec<u16>) {
    assert_eq!(actual.len(), 240 * 320);
    for (i, (actual, want)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(*actual, want, "pixel ({},{})", i % 240, i / 240);
    }
}

#[test]
fn tile_load_transparency_sentinel_and_signed_get_rgb565() {
    let pixels = run(r#"
        _clearScr(0,0,0)
        BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        TileSet(0,3,4,2,2,2); TileLoad(0,'map.bin')
        assert(GetTile(0,0,0)==0 and GetTile(0,1,0)==0x401)
        assert(GetTile(0,0,1)==0x3ff and GetTile(0,1,1)==1)
        TileDraw(0)
        SetTile(0,0,0,0xffff); assert(GetTile(0,0,0)==-1)
        SetTile(0,0,0,GetTile(0,0,0)); assert(GetTile(0,0,0)==-1) -- signed round-trip
        SetTile(0,1,0,0x83ff); assert(GetTile(0,1,0)==-31745)
        SetTile(0,0,1,0x7fff); SetTile(0,1,1,0x3ff)
        TileSet(0,20,4,2,2,2); TileDraw(0) -- every flag combination with index 1023 skips
        _dispUp(0,0,240,320); _exit()
    "#);
    let mut expected = vec![0; 240 * 320];
    stamp(&mut expected, 3, 4, FRAME0, false);
    stamp(&mut expected, 5, 4, FRAME1, true); // key is sheet[0], not frame[0]
    stamp(&mut expected, 5, 6, FRAME1, false);
    equal_screen(pixels, expected);
}

#[test]
fn tile_index_rotation_flip_and_transparent_flags_rgb565() {
    let pixels = run(r#"
        _clearScr(0,0,0); BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        TileSet(0,10,10,8,1,2)
        for n=0,7 do SetTile(0,n,0,n*0x800+1) end
        TileDraw(0)
        TileSet(0,10,20,8,1,2)
        for n=0,7 do SetTile(0,n,0,n*0x800+0x401) end
        TileDraw(0) -- C transparent branch ignores rotation/flip
        _dispUp(0,0,240,320); _exit()
    "#);
    let [a,b,c,d] = FRAME1;
    // Literal C coordinate mappings (90 is counterclockwise in screen coordinates).
    let rotations = [[a,b,c,d], [b,d,a,c], [d,c,b,a], [c,a,d,b],
        [c,d,a,b], [d,b,c,a], [b,a,d,c], [a,c,b,d]];
    let mut expected = vec![0; 240 * 320];
    for (n, frame) in rotations.into_iter().enumerate() {
        stamp(&mut expected, 10 + n as i32 * 2, 10, frame, false);
        stamp(&mut expected, 10 + n as i32 * 2, 20, FRAME1, true);
    }
    equal_screen(pixels, expected);
}

#[test]
fn tile_rect_is_whole_tile_filter_scroll_and_screen_clip_rgb565() {
    let pixels = run(r#"
        _clearScr(0,0,0); BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        TileSet(0,10,10,3,2,2)
        for y=0,1 do for x=0,2 do SetTile(0,x,y,1) end end
        TileSetRect(0,12,12,13,13); TileDraw(0)
        -- drawX+width == left and drawY+height == top still pass.
        -- Tile starting at 14 fails; pixels outside rect in accepted tiles remain.
        TileSetRect(0,0,0,240,320)
        TileSet(0,-3,-1,3,2,2); TileDraw(0)
        TileSet(0,239,319,3,2,2); TileDraw(0)
        TileSet(0,300,400,3,2,2); TileDraw(0)
        _dispUp(0,0,240,320); _exit()
    "#);
    let mut expected = vec![0; 240 * 320];
    for y in [10,12] { for x in [10,12] { stamp(&mut expected,x,y,FRAME1,false); }}
    for y in [-1,1] { for x in [-1,1] { stamp(&mut expected,x,y,FRAME1,false); }}
    stamp(&mut expected,239,319,FRAME1,false);
    equal_screen(pixels,expected);
}

#[test]
fn tile_same_area_reshape_and_directional_shifts_keep_exposed_edges_rgb565() {
    let pixels = run(r#"
        _clearScr(0,0,0); BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        TileSet(0,0,0,3,2,2)
        local original={0,1,2,3,4,5}
        local expected={{3,4,5,3,4,5},{0,1,2,0,1,2},{1,2,2,4,5,5},{0,0,1,3,3,4}}
        for mode=0,3 do
            for n=0,5 do SetTile(0,n%3,math.floor(n/3),original[n+1]) end
            TileShift(0,mode)
            for n=0,5 do assert(GetTile(0,n%3,math.floor(n/3))==expected[mode+1][n+1]) end
        end
        for n=0,5 do SetTile(0,n%3,math.floor(n/3),n%2) end
        TileSet(0,30,30,2,3,2) -- equal area reinterprets, does not reset map
        for y=0,2 do assert(GetTile(0,0,y)==0 and GetTile(0,1,y)==1) end
        TileShift(0,2)
        TileDraw(0)
        TileSet(1,0,0,1,1,2); SetTile(1,0,0,123)
        for mode=0,3 do TileShift(1,mode); assert(GetTile(1,0,0)==123) end
        _dispUp(0,0,240,320); _exit()
    "#);
    let mut expected=vec![0;240*320];
    for y in [30,32,34] { for x in [30,32] { stamp(&mut expected,x,y,FRAME1,false); }}
    equal_screen(pixels,expected);
}

#[test]
fn tile_failed_load_and_invalid_dimensions_preserve_live_state_rgb565() {
    // Transactional failures intentionally strengthen the C implementation's
    // free-before-load / invalid-dimension UB rather than reproducing it.
    let pixels=run(r#"
        local function bad(f) assert(not pcall(f)) end
        _clearScr(0,0,0); BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        TileSet(0,40,50,2,2,2); TileLoad(0,'map.bin')
        local function unchanged()
            assert(GetTile(0,0,0)==0 and GetTile(0,1,0)==0x401)
            assert(GetTile(0,0,1)==0x3ff and GetTile(0,1,1)==1)
        end
        for _,name in ipairs({'missing.bin','short.bin','odd.bin','long.bin'}) do
            bad(function() TileLoad(0,name) end); unchanged()
        end
        for _,args in ipairs({{-1,2,2},{2,-1,2},{2,0,2},{2,2,0},{2,2,-1},{65536,2,2},{2,65536,2},{2,2,65536},{65535,65535,2}}) do
            bad(function() TileSet(0,99,99,args[1],args[2],args[3]) end); unchanged()
        end
        TileDraw(0); _dispUp(0,0,240,320); _exit()
    "#);
    let mut expected=vec![0;240*320];
    stamp(&mut expected,40,50,FRAME0,false);
    stamp(&mut expected,42,50,FRAME1,true);
    stamp(&mut expected,42,52,FRAME1,false);
    equal_screen(pixels,expected);
}

#[test]
fn tile_late_invalid_visible_frame_does_not_partially_draw() {
    let pixels = run(r#"
        _clearScr(0,0,255); BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        TileSet(0,0,0,2,1,2); SetTile(0,0,0,0); SetTile(0,1,0,2)
        assert(not pcall(function() TileDraw(0) end))
        _dispUp(0,0,240,320); _exit()
    "#);
    equal_screen(pixels, vec![0x001f;240*320]);
}

#[test]
fn tile_invisible_invalid_frames_do_not_block_visible_tiles() {
    let pixels = run(r#"
        _clearScr(0,0,0); BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        TileSet(0,-2,0,2,1,2); SetTile(0,0,0,2); SetTile(0,1,0,1)
        TileDraw(0) -- first invalid tile is outside screen candidate range
        TileSet(0,20,20,2,1,2); SetTile(0,0,0,1); SetTile(0,1,0,2)
        TileSetRect(0,20,20,22,22); TileDraw(0) -- second invalid tile fails rect
        _dispUp(0,0,240,320); _exit()
    "#);
    let mut expected=vec![0;240*320];
    stamp(&mut expected,0,0,FRAME1,false);
    stamp(&mut expected,20,20,FRAME1,false);
    equal_screen(pixels,expected);
}

#[test]
fn tile_filesystem_override_exact_length_and_package_fallback() {
    let pixels=run_with_files(r#"
        _clearScr(0,0,0); BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        TileSet(0,60,60,2,2,2); TileLoad(0,'override.bin')
        for y=0,1 do for x=0,1 do assert(GetTile(0,x,y)==1) end end
        assert(not pcall(function() TileLoad(0,'mismatch.bin') end))
        assert(not pcall(function() TileLoad(0,'sparse.bin') end))
        for y=0,1 do for x=0,1 do assert(GetTile(0,x,y)==1) end end
        TileDraw(0)
        TileLoad(0,'map.bin') -- absent external resource falls back to package
        assert(GetTile(0,0,0)==0 and GetTile(0,1,0)==0x401)
        _dispUp(0,0,240,320); _exit()
    "#, |dir| {
        std::fs::write(dir.join("override.bin"),[1u16;4].into_iter().flat_map(u16::to_le_bytes).collect::<Vec<_>>()).unwrap();
        std::fs::write(dir.join("mismatch.bin"),[1u8,0]).unwrap();
        // Metadata length must reject this before attempting a giant allocation.
        std::fs::File::create(dir.join("sparse.bin")).unwrap().set_len(512*1024*1024).unwrap();
    });
    let mut expected=vec![0;240*320];
    for y in [60,62] { for x in [60,62] { stamp(&mut expected,x,y,FRAME1,false); }}
    equal_screen(pixels,expected);
}

#[test]
fn tile_rejects_invalid_slots_coordinates_empty_buffers_and_frames() {
    run(r#"
        local function bad(f) assert(not pcall(f)) end
        for _,i in ipairs({-1,3,10,65536}) do
            bad(function() TileSet(i,0,0,1,1,2) end)
            bad(function() TileSetRect(i,0,0,240,320) end)
            bad(function() TileDraw(i) end)
            bad(function() TileLoad(i,'map.bin') end)
            bad(function() GetTile(i,0,0) end)
            bad(function() SetTile(i,0,0,0) end)
            bad(function() TileShift(i,0) end)
        end
        bad(function() GetTile(0,0,0) end)
        bad(function() SetTile(0,0,0,0) end)
        bad(function() TileDraw(0) end)
        bad(function() TileShift(0,0) end)
        TileSet(0,0,0,2,2,2); TileLoad(0,'map.bin')
        bad(function() TileDraw(0) end)
        for _,xy in ipairs({{-1,0},{0,-1},{2,0},{0,2},{65536,0}}) do
            bad(function() GetTile(0,xy[1],xy[2]) end)
            bad(function() SetTile(0,xy[1],xy[2],0) end)
        end
        BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        SetTile(0,0,0,2); bad(function() TileDraw(0) end)
        SetTile(0,0,0,0); TileSet(0,0,0,2,2,5)
        bad(function() TileDraw(0) end)
        TileSet(0,0,0,2,2,2); BitmapNew(0,0,0)
        bad(function() TileDraw(0) end)
        TileSet(0,0,0,1,1,1); BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        SetTile(0,0,0,0x800); bad(function() TileDraw(0) end)
        SetTile(0,0,0,0x1800); bad(function() TileDraw(0) end)
        SetTile(0,0,0,0xc00); TileDraw(0) -- transparent ignores unsafe rotation
        TileSet(0,0,0,0,0,0) -- explicit release is not an allocation failure
        bad(function() GetTile(0,0,0) end)
        TileSet(0,0,0,1,1,1); assert(GetTile(0,0,0)==0)
        _exit()
    "#);
}
