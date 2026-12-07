#![cfg(all(feature = "embedded", feature = "lua"))]
use skymrp::{run_hosted, Host, RunOutcome};
use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn package(entries: &[(&str,&[u8])]) -> Vec<u8> {
    let mut data = b"MRPG".to_vec();
    data.extend_from_slice(&232u32.to_le_bytes()); data.resize(240,0);
    for (name,code) in entries {
        data.extend_from_slice(&((name.len()+1) as u32).to_le_bytes());
        data.extend_from_slice(name.as_bytes()); data.push(0);
        data.extend_from_slice(&(code.len() as u32).to_le_bytes()); data.extend_from_slice(code);
    }
    let len = data.len() as u32; data[8..12].copy_from_slice(&len.to_le_bytes()); data
}
struct Pixels(Arc<Mutex<Vec<u8>>>);
impl Host for Pixels {
    fn present_rgb565(&mut self, data: &[u8], w:u32,h:u32) {
        assert_eq!((w,h),(240,320)); *self.0.lock().unwrap() = data.to_vec();
    }
}
fn run(source: &str) -> Vec<u16> {
    let dir = std::env::temp_dir().join(format!("skymrp-sprite-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    // Two 2x2 frames. Frame 1 deliberately starts with a non-key pixel.
    let sheet: Vec<u8> = [0xf81fu16,0xf800,0x07e0,0x001f,0xffff,0xf81f,0x07e0,0xf800]
        .into_iter().flat_map(u16::to_le_bytes).collect();
    let path = dir.join("sprite.mrp");
    std::fs::write(&path,package(&[("start.mr",source.as_bytes()),("sheet.bin",&sheet)])).unwrap();
    let pixels = Arc::new(Mutex::new(Vec::new()));
    assert_eq!(run_hosted(path,Pixels(pixels.clone())),Ok(RunOutcome::Exited));
    let result = pixels.lock().unwrap().chunks_exact(2).map(|b|u16::from_ne_bytes([b[0],b[1]])).collect();
    result
}
#[test]
fn sprite_frames_transparency_clipping_and_collision_rgb565() {
    let pixels = run(r#"
        _clearScr(0,0,0)
        SpriteSet(0,2)
        BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        SpriteDraw(0,0,1,1)
        SpriteDraw(0,1,4,1)
        SpriteDraw(0,0,-1,4)
        SpriteDraw(0,1,239,319)
        SpriteDraw(0,0,8,1,2)
        assert(SpriteCheck(0,0,1,1,0) == 3)
        assert(SpriteCheck(0,0,1,1,0xff0000) == 2)
        assert(SpriteCheck(0,0,-1,4,0) == 2)
        assert(SpriteCheck(0,1,239,319,0xffffff) == 0)
        assert(SpriteCheck(0,0,-300,-300) == 0)
        _dispUp(0,0,240,320); _exit()
    "#);
    let mut expected = vec![0;240*320];
    for (x,y,p) in [(2,1,0xf800),(1,2,0x07e0),(2,2,0x001f),
        (4,1,0xffff),(4,2,0x07e0),(5,2,0xf800),(0,4,0xf800),(0,5,0x001f),
        (239,319,0xffff),(8,1,0xf81f),(9,1,0xf800),(8,2,0x07e0),(9,2,0x001f)] {
        expected[y*240+x] = p;
    }
    assert_eq!(pixels.len(), expected.len());
    for (i,(actual,want)) in pixels.iter().zip(&expected).enumerate() {
        assert_eq!(actual,want,"pixel ({},{})",i%240,i/240);
    }
}
#[test]
fn sprite_draw_ex_mask_identity_and_double_scale_rgb565() {
    let pixels = run(r#"
        _clearScr(0,0,0)
        BitmapLoad(0,'sheet.bin',0,0,2,4,2); SpriteSet(0,2)
        SpriteDrawEx(0,0x401,2,2,256,0,0,256)
        SpriteDrawEx(0,0,10,10,512,0,0,512)
        SpriteDrawEx(0,0,20,20) -- singular default matrix draws nothing
        SpriteDrawEx(0,0,-1,30,256,0,0,256)
        SpriteDrawEx(0,0,30,-1,256,0,0,256)
        _dispUp(0,0,240,320); _exit()
    "#);
    let mut expected=vec![0;240*320];
    expected[2*240+2]=0xffff; expected[3*240+2]=0x07e0; expected[3*240+3]=0xf800;
    expected[30*240]=0xf800; expected[31*240]=0x001f;
    expected[30]=0x07e0; expected[31]=0x001f;
    // Reference integer inverse mapping truncates toward zero about the center.
    for y in 9..13 { for x in 9..13 {
        let sx = (x as i32-11)/2+1;
        let sy = (y as i32-11)/2+1;
        let p = [0xf81f,0xf800,0x07e0,0x001f][(sy*2+sx) as usize];
        if p!=0xf81f { expected[y*240+x]=p; }
    }}
    assert_eq!(pixels.len(), expected.len());
    for (i,(actual,want)) in pixels.iter().zip(&expected).enumerate() {
        assert_eq!(actual,want,"pixel ({},{})",i%240,i/240);
    }
}
#[test]
fn sprite_rejects_bad_indices_empty_buffers_frames_and_dimensions() {
    run(r#"
        local function bad(f) local ok = pcall(f); assert(not ok) end
        for _,i in ipairs({-1,10,30,65536}) do
            bad(function() SpriteSet(i,2) end)
            bad(function() SpriteDraw(i,0) end)
            bad(function() SpriteDrawEx(i,0) end)
            bad(function() SpriteCheck(i,0) end)
        end
        for _,h in ipairs({-1,0,65536}) do bad(function() SpriteSet(0,h) end) end
        SpriteSet(0,2)
        bad(function() SpriteDraw(0,0) end)
        bad(function() SpriteDrawEx(0,0) end)
        bad(function() SpriteCheck(0,0) end)
        BitmapLoad(0,'sheet.bin',0,0,2,4,2)
        for _,n in ipairs({-1,2,65536}) do
            bad(function() SpriteDraw(0,n) end)
            bad(function() SpriteDrawEx(0,n) end)
            bad(function() SpriteCheck(0,n) end)
        end
        bad(function() SpriteDraw(0,0,0,0,999) end)
        bad(function() SpriteDrawEx(0,0,0,0,32767,-32768,32767,32767) end)
        SpriteSet(0,5); bad(function() SpriteDraw(0,0) end)
        BitmapNew(0,0,0); bad(function() SpriteDraw(0,0) end)
        BitmapNew(0,32768,1); SpriteSet(0,1); bad(function() SpriteDraw(0,0) end)
        _exit()
    "#);
}
