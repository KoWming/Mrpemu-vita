//! Self-authored Lua source/bytecode packages only; no downloaded game is executed.
#[cfg(feature = "lua")]
#[path = "hosted_lua_error_tests.rs"]
mod error_tests;
use super::*;
use crate::fs::GuestPathBuf;
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};

fn package(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut data = b"MRPG".to_vec();
    data.extend_from_slice(&232u32.to_le_bytes());
    data.resize(240, 0);
    for (name, code) in entries {
        data.extend_from_slice(&((name.len() + 1) as u32).to_le_bytes());
        data.extend_from_slice(name.as_bytes());
        data.push(0);
        data.extend_from_slice(&(code.len() as u32).to_le_bytes());
        data.extend_from_slice(code);
    }
    let len = data.len() as u32;
    data[8..12].copy_from_slice(&len.to_le_bytes());
    data
}

fn cache(entries: &[(&str, &[u8])]) -> mrp::PackageCache {
    mrp::PackageCache::new(GuestPathBuf::from("/mythroad/probe.mrp".to_owned()), package(entries)).unwrap()
}

#[test]
fn native_entries_take_priority_over_lua() {
    for native in ["cfunction.ext", "logo.ext"] {
        assert_eq!(runtime_for_package(&cache(&[(native, b""), ("start.mr", b"_exit()")])).unwrap(), RuntimeMode::Mini);
        assert_eq!(runtime_for_package(&cache(&[(native, b"")])).unwrap(), RuntimeMode::Mini);
    }
}

#[test]
fn lua_entry_requires_feature_and_missing_entry_is_explicit() {
    let selected = runtime_for_package(&cache(&[("start.mr", b"_exit()") ]));
    if cfg!(feature = "lua") {
        assert_eq!(selected.unwrap(), RuntimeMode::Full);
    } else {
        assert!(selected.unwrap_err().contains("`lua` feature"));
    }
    assert!(runtime_for_package(&cache(&[("resource.bin", b"x")])).unwrap_err().contains("no supported entry point"));
}

static NEXT: AtomicUsize = AtomicUsize::new(0);
fn fixture(source: &[u8]) -> std::path::PathBuf {
    let dir = std::path::Path::new("/tmp").join(format!("skymrp-lua-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("probe.mrp");
    std::fs::write(&path, package(&[("start.mr", source)])).unwrap();
    path
}

struct Probe { started: Arc<AtomicBool>, checks: Arc<AtomicUsize>, cancel: bool }
impl Host for Probe {
    fn on_started(&mut self) { self.started.store(true, Ordering::SeqCst); }
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
    fn should_stop(&mut self) -> bool {
        let checks = self.checks.fetch_add(1, Ordering::SeqCst);
        self.cancel && checks >= 30
    }
}
fn run(source: &[u8], cancel: bool) -> (Result<RunOutcome, String>, bool, usize) {
    let started = Arc::new(AtomicBool::new(false));
    let checks = Arc::new(AtomicUsize::new(0));
    let result = run_hosted(fixture(source), Probe { started: started.clone(), checks: checks.clone(), cancel });
    (result, started.load(Ordering::SeqCst), checks.load(Ordering::SeqCst))
}

#[cfg(not(feature = "lua"))]
#[test]
fn hosted_lua_package_without_feature_reports_actionable_error() {
    let (result, started, _) = run(b"_exit()", false);
    assert!(result.unwrap_err().contains("`lua` feature"));
    assert!(!started);
}

#[cfg(feature = "lua")]
#[test]
fn lua_infinite_startup_is_cancelled_without_started() {
    let (result, started, checks) = run(b"while true do end", true);
    assert_eq!(result, Ok(RunOutcome::Stopped));
    assert!(!started);
    assert!((31..40).contains(&checks), "stop must be latched promptly: {checks}");
}

#[cfg(feature = "lua")]
#[test]
fn lua_timer_infinite_loop_is_cancelled_after_started() {
    let (result, started, _) = run(b"function tick() while true do end end; _timerStart(nil, 1, 'tick')", true);
    assert_eq!(result, Ok(RunOutcome::Stopped));
    assert!(started);
}

#[cfg(feature = "lua")]
#[test]
fn lua_named_timer_callback_really_runs() {
    // Host cancellation is a fallback only; Exited proves the named callback
    // actually fired rather than simply idling until the host stop threshold.
    let (result, started, _) = run(b"function tick() _exit() end; _timerStart(nil, 1, 'tick')", true);
    assert_eq!(result, Ok(RunOutcome::Exited));
    assert!(started);
}

#[cfg(feature = "lua")]
#[test]
fn lua_exit_during_startup_is_exited_without_started() {
    let (result, started, _) = run(b"_exit(); while true do end", false);
    assert_eq!(result, Ok(RunOutcome::Exited));
    assert!(!started);
}

#[cfg(feature = "lua")]
#[test]
fn lua_text_width_measures_gbk_unicode_numbers_and_empty_strings() {
    let source = br#"
        local function check(text, unicode, width, height)
            local w,h = _textWidth(text, unicode)
            assert(w == width and h == height)
        end
        check('', false, 0, 0)
        check('ABC', false, 24, 16)
        check(string.char(0xd6,0xd0)..'A', false, 24, 16)
        check(string.char(0x4e,0x2d,0,0x41,0,0,0,0x42), true, 24, 16)
        check(0x4e2d, true, 16, 16)
        check(0xd6d0, false, 16, 16)
        check(65, false, 8, 16)
        assert(sys.getInfo().ScreenW == 240)
        assert(sys.getUptime() >= 0)
        assert(_num('42') == 42)
        assert(string.cstr('abc'..string.char(0)..'tail') == 'abc')
        assert(string.wlen(string.char(0,65,0,0)) == 2)
        assert(string.c2u(string.char(0xd6,0xd0)) == string.char(0x4e,0x2d,0,0))
        local f,err = _loadBuf('return 42')
        assert(f and not err and f() == 42)
        local bad,msg = _loadBuf('not valid Lua')
        assert(bad == nil and type(msg) == 'string')
        local missing,message = loadfile('missing.mr')
        assert(missing == nil and type(message) == 'string')
        _exit()
    "#;
    assert_eq!(run(source, false).0, Ok(RunOutcome::Exited));
}

#[cfg(feature = "lua")]
#[test]
fn lua_graphics_publish_real_rgb565_rect_line_and_point_pixels() {
    struct Pixels(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Host for Pixels {
        fn present_rgb565(&mut self, pixels: &[u8], w: u32, h: u32) {
            assert_eq!((w,h), (240,320));
            *self.0.lock().unwrap() = pixels.to_vec();
        }
    }
    let pixels = Arc::new(std::sync::Mutex::new(Vec::new()));
    let path = fixture(b"_clearScr(0,0,0); _drawRect(1,1,2,2,255,0,0); _drawLine(0,0,3,0,0,255,0); _drawPoint(0,1,0,0,255); _dispUp(0,0,240,320); _exit()");
    assert_eq!(run_hosted(path, Pixels(pixels.clone())), Ok(RunOutcome::Exited));
    let pixels = pixels.lock().unwrap();
    let at = |x: usize, y: usize| u16::from_ne_bytes([pixels[(y*240+x)*2], pixels[(y*240+x)*2+1]]);
    for x in 0..4 { assert_eq!(at(x,0), 0x07e0); }
    assert_eq!(at(4,0), 0);
    assert_eq!(at(0,1), 0x001f);
    for y in 1..3 { for x in 1..3 { assert_eq!(at(x,y), 0xf800); } }
    assert_eq!(at(3,2), 0);
}

// A self-authored compact Mythroad 5.0 chunk. Its raw GBK/UCS-2 constants
// must survive lunify before _loadBuf compiles the source at runtime.
#[cfg(feature = "lua")]
fn mythroad_source_chunk(source: &[u8]) -> Vec<u8> {
    fn integer(out: &mut Vec<u8>, n: u32) { out.extend_from_slice(&n.to_le_bytes()); }
    fn string(out: &mut Vec<u8>, bytes: &[u8]) {
        integer(out, bytes.len() as u32 + 1);
        out.extend_from_slice(bytes);
        out.push(0);
    }
    let mut out = b"\x1bMRP\x80\x01".to_vec();
    string(&mut out, b"@synthetic-encoding.mr");
    integer(&mut out, 0); // line defined
    out.extend_from_slice(&[0, 0, 0, 2]); // upvalues, params, vararg, stack
    for _ in 0..3 { integer(&mut out, 0); } // lines, locals, upvalue names
    integer(&mut out, 2);
    out.push(4); string(&mut out, b"_loadBuf");
    out.push(4); string(&mut out, source);
    integer(&mut out, 0); // nested prototypes
    integer(&mut out, 5);
    // Lua 5.0: opcode:6 C:9 B:9 A:8. _loadBuf(source)(); return.
    for instruction in [5, 1 | (1 << 6) | (1 << 24),
        25 | (2 << 15) | (2 << 6), 25 | (1 << 15) | (1 << 6), 27 | (1 << 15)] {
        integer(&mut out, instruction);
    }
    out
}

#[cfg(feature = "lua")]
#[test]
fn integer_mythroad_division_preserves_touch_grid_and_standard_lua_stays_fractional() {
    fn put(out:&mut Vec<u8>,n:u32){out.extend_from_slice(&n.to_le_bytes());}
    fn string(out:&mut Vec<u8>,s:&[u8]){put(out,s.len() as u32+1);out.extend_from_slice(s);out.push(0);}
    // Authored integer Mythroad bytecode: grid = 130 / 20; then load standard
    // Lua source which asserts both the grid and unchanged float '/' semantics.
    let source=b"assert(grid==6); assert(130/20==6.5); assert(__mr_idiv(-130,20)==-6); assert(__mr_idiv(130,-20)==-6); assert(__mr_idiv(-130,-20)==6); assert(not pcall(__mr_idiv,1,0)); assert(not pcall(__mr_idiv,-2147483648,-1)); _exit()";
    let mut out=b"\x1bMRP\x80\x01".to_vec();
    string(&mut out,b"@integer-touch-grid");put(&mut out,0);
    out.extend_from_slice(&[0,0,0,2]);for _ in 0..3{put(&mut out,0);}
    put(&mut out,5);
    for number in [130u32,20] {out.push(3);put(&mut out,number);}
    for text in [b"grid".as_slice(),b"_loadBuf",source] {out.push(4);string(&mut out,text);}
    put(&mut out,0);put(&mut out,7);
    for instruction in [
        15|(250<<15)|(251<<6), // DIV R0,K0,K1 (Mythroad RK starts at250)
        7|(2<<6), // SETGLOBAL R0,K2
        5|(3<<6), // GETGLOBAL R0,K3
        1|(4<<6)|(1<<24), // LOADK R1,K4
        25|(2<<15)|(2<<6),25|(1<<15)|(1<<6),27|(1<<15),
    ] {put(&mut out,instruction);}
    assert_eq!(run(&out,false).0,Ok(RunOutcome::Exited));
}

#[cfg(feature = "lua")]
fn text_pixels(source: &[u8]) -> Vec<u8> {
    struct Pixels(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Host for Pixels {
        fn present_rgb565(&mut self, pixels: &[u8], w: u32, h: u32) {
            assert_eq!((w, h), (240, 320));
            *self.0.lock().unwrap() = pixels.to_vec();
        }
    }
    let pixels = Arc::new(std::sync::Mutex::new(Vec::new()));
    let path = fixture(source);
    let system = path.parent().unwrap().join("system");
    std::fs::create_dir_all(&system).unwrap();
    std::fs::write(system.join("gb16.uc2"), include_bytes!("../fonts/gb16.uc2")).unwrap();
    assert_eq!(run_hosted(path, Pixels(pixels.clone())), Ok(RunOutcome::Exited));
    let result = pixels.lock().unwrap().clone();
    assert_eq!(result.len(), 240 * 320 * 2);
    result
}

#[cfg(feature = "lua")]
#[test]
fn lua_text_gbk_ucs2_ascii_and_mythroad_constants_match_font_pixels() {
    // Raw binary source literals exercise conversion of the actual chunk
    // constants, while string.char checks that dynamic bytes are not decoded
    // a second time. C3 96 is deliberately valid as both GBK and UTF-8.
    let mut source = b"_clearScr(0,0,0); local gbk='".to_vec();
    source.extend_from_slice(b"\xd6\xd0\xce\xc4A0\xc3\x96");
    source.extend_from_slice(b"'; local ucs='\x4e\x2d\x65\x87\x00A\x000\x00\x00\x4e\x2d';\n");
    source.extend_from_slice(br#"
        assert(gbk == string.char(0xd6,0xd0,0xce,0xc4,65,48,0xc3,0x96))
        assert(ucs == string.char(0x4e,0x2d,0x65,0x87,0,65,0,48,0,0,0x4e,0x2d))
        _drawText(gbk, 0, 0, 255,255,255, false)
        _drawText(ucs, 0, 20, 255,255,255, true)
        _drawText(string.char(0xd6,0xd0,0xce,0xc4)..'A0', 0, 40, 255,255,255)
        _drawText(string.char(0,65,0,48,0,0x42,0xff), 0, 60, 255,255,255, true)
        _drawText('A0'..string.char(0)..'B', 0, 80, 255,255,255, false)
        _dispUp(0,0,240,320); _exit()
    "#);
    let source_pixels = text_pixels(&source);
    let bytecode_pixels = text_pixels(&mythroad_source_chunk(&source));
    assert_eq!(source_pixels, bytecode_pixels, "lunify must preserve every string byte");
    // Independent oracle: bundled 16px font uses 32-byte records and a 16-bit
    // row stride even for half-width ASCII. Check the entire framebuffer,
    // including termination, advance widths, untouched background and odd UCS2.
    let font = include_bytes!("../fonts/gb16.uc2");
    let mut expected = vec![0u8; 240 * 320 * 2];
    for (y, chars) in [
        (0, vec![0x4e2d, 0x6587, 65, 48, 0x8130]), // C3 96 = GBK U+8130
        (20, vec![0x4e2d, 0x6587, 65, 48]),
        (40, vec![0x4e2d, 0x6587, 65, 48]),
        (60, vec![65, 48, 66]),
        (80, vec![65, 48]),
    ] {
        let mut x = 0;
        for ch in chars {
            let width = if ch < 128 { 8 } else { 16 };
            let glyph = &font[ch * 32..(ch + 1) * 32];
            assert!(glyph.iter().any(|&b| b != 0), "oracle must contain ink");
            for dy in 0..16 { for dx in 0..width {
                if glyph[dy * 2 + dx / 8] & (0x80 >> (dx % 8)) != 0 {
                    let offset = ((y + dy) * 240 + x + dx) * 2;
                    expected[offset..offset+2].copy_from_slice(&0xffffu16.to_ne_bytes());
                }
            }}
            x += width;
        }
    }
    let mismatches: Vec<_> = source_pixels.chunks_exact(2).zip(expected.chunks_exact(2))
        .enumerate().filter(|(_, (actual, expected))| actual != expected)
        .map(|(i, (actual, expected))| (i % 240, i / 240, actual.to_vec(), expected.to_vec()))
        .take(20).collect();
    assert!(mismatches.is_empty(), "glyph pixel mismatches (x,y,actual,expected): {mismatches:?}");
}

#[cfg(feature = "lua")]
#[test]
fn source_raw_lua51_and_mythroad_preserve_all_byte_values() {
    // Decimal escapes avoid Lua source syntax/control-byte restrictions, while
    // the raw UTF-8 literal catches accidental decoding of genuinely UTF-8 data.
    let mut source = b"local raw='".to_vec();
    for b in 0..=255 { source.extend_from_slice(format!("\\{b:03}").as_bytes()); }
    source.extend_from_slice(b"'; assert(#raw==256); for i=0,255 do assert(string.byte(raw,i+1)==i) end; local utf8='");
    source.extend_from_slice("中文".as_bytes());
    source.extend_from_slice(b"'; assert(utf8==string.char(228,184,173,230,150,135)); _exit()");
    assert_eq!(run(&source, false).0, Ok(RunOutcome::Exited));
    let lua = mlua::Lua::new();
    let dumped = lua.load(&source).into_function().unwrap().dump(false);
    assert_eq!(run(&dumped, false).0, Ok(RunOutcome::Exited));
    assert_eq!(run(&mythroad_source_chunk(&source), false).0, Ok(RunOutcome::Exited));
}

#[cfg(feature = "lua")]
fn fixture_with(entries: &[(&str, &[u8])]) -> std::path::PathBuf {
    let dir = std::path::Path::new("/tmp").join(format!(
        "skymrp-lua-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("probe.mrp");
    std::fs::write(&path, package(entries)).unwrap();
    path
}

#[cfg(feature = "lua")]
#[test]
fn lua_sound_api_loads_package_resources_and_rejects_bad_indices() {
    // A tiny non-empty resource; embedded audio has no decoder, so playback may
    // report failure but must not fabricate a loaded buffer or abort the script.
    let source = br#"
        assert(SoundSet(0, 'beep.wav', 1) == nil)
        SoundPlay(0, false)
        SoundStop(0)
        BgMusicSet('beep.wav', 0)
        BgMusicStart(false)
        BgMusicStop()
        SoundSet(0, '*')
        assert(pcall(function() SoundSet(5, 'beep.wav', 1) end) == false)
        assert(pcall(function() SoundPlay(9) end) == false)
        assert(pcall(function() SoundSet(0, 'missing.wav', 1) end) == false)
        _exit()
    "#;
    let started = Arc::new(AtomicBool::new(false));
    let checks = Arc::new(AtomicUsize::new(0));
    let result = run_hosted(
        fixture_with(&[("start.mr", source), ("beep.wav", b"RIFFprobe")]),
        Probe { started: started.clone(), checks: checks.clone(), cancel: false },
    );
    assert_eq!(result, Ok(RunOutcome::Exited));
}

#[cfg(feature = "lua")]
fn pixels_for(entries: &[(&str, &[u8])]) -> Vec<u8> {
    struct Pixels(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Host for Pixels {
        fn present_rgb565(&mut self, pixels: &[u8], w: u32, h: u32) {
            assert_eq!((w, h), (240, 320));
            *self.0.lock().unwrap() = pixels.to_vec();
        }
    }
    let pixels = Arc::new(std::sync::Mutex::new(Vec::new()));
    let result = run_hosted(fixture_with(entries), Pixels(pixels.clone()));
    assert_eq!(result, Ok(RunOutcome::Exited), "{result:?}");
    let pixels = pixels.lock().unwrap().clone();
    assert_eq!(pixels.len(), 240 * 320 * 2);
    pixels
}

#[cfg(feature = "lua")]
#[test]
fn lua_bitmap_api_loads_crops_and_draws_exact_pixels() {
    // 4x2 raw RGB565 image, one distinctive colour per pixel.
    let colors: [u16; 8] = [0xf800, 0x07e0, 0x001f, 0xffff, 0x0000, 0x8410, 0xf81f, 0x07ff];
    let image: Vec<u8> = colors.iter().flat_map(|pixel| pixel.to_le_bytes()).collect();
    let source = br#"
        local p,l,w,h = BitmapInfo(1)
        assert(p == 0 and l == 0 and w == 0 and h == 0)
        assert(BitmapLoad(1, 'image.bin', 0, 0, 4, 2, 4) == nil)
        p,l,w,h = BitmapInfo(1)
        assert(p ~= 0 and l == 16 and w == 4 and h == 2)
        assert(BitmapLoad(2, 'image.bin', 1, 1, 2, 1, 4) == nil)
        local p2,l2,w2,h2 = BitmapInfo(2)
        assert(p2 ~= 0 and l2 == 4 and w2 == 2 and h2 == 1)
        BitmapNew(3, 2, 2)
        local p3,l3,w3,h3 = BitmapInfo(3)
        assert(p3 ~= 0 and l3 == 8 and w3 == 2 and h3 == 2)
        BitmapShow(1, 0, 0)
        BitmapShow(2, 0, 4)
        BitmapLoad(1, '*')
        assert((BitmapInfo(1)) == 0)
        assert(pcall(function() BitmapLoad(31, 'image.bin', 0, 0, 1, 1, 1) end) == false)
        assert(pcall(function() BitmapShow(4, 0, 0) end) == false)
        assert(pcall(function() BitmapLoad(2, 'missing.bin', 0, 0, 1, 1, 1) end) == false)
        _dispUp(0, 0, 240, 320)
        _exit()
    "#;
    let pixels = pixels_for(&[("start.mr", source), ("image.bin", &image)]);
    let read = |x: usize, y: usize| -> u16 {
        let offset = (y * 240 + x) * 2;
        u16::from_le_bytes([pixels[offset], pixels[offset + 1]])
    };
    for (x, color) in colors[..4].iter().enumerate() {
        assert_eq!(read(x, 0), *color, "row 0 pixel {x}");
    }
    for (x, color) in colors[4..].iter().enumerate() {
        assert_eq!(read(x, 1), *color, "row 1 pixel {x}");
    }
    // Cropped copy starts at source (1,1): grey then magenta.
    assert_eq!(read(0, 4), colors[5]);
    assert_eq!(read(1, 4), colors[6]);
    assert_eq!(read(2, 4), 0);
}

#[cfg(feature = "lua")]
#[test]
fn lua_canonical_aliases_numeric_helpers_and_screen_snapshot_work() {
    let source = br#"
        assert(DrawText ~= nil and DrawRect ~= nil and DrawLine ~= nil and DrawPoint ~= nil)
        assert(ClearScreen ~= nil and DispUp ~= nil and DispUpEx ~= nil)
        assert(mod(7, 4) == 3 and _mod(-7, 4) == -3)
        assert(mod(-2147483648, -1) == 0)
        assert(not pcall(mod, 1, 0))
        assert(_not(0) == 1 and _not(5) == 0)
        assert(_and(6, 3) == 2 and _or(4, 1) == 5 and _xor(6, 3) == 5)
        local value = GetRand(10)
        assert(value >= 0 and value < 10 and _rand(1) == 0)
        ClearScreen(255, 0, 0)
        BmGetScr(0)
        local p, l, w, h = BitmapInfo(0)
        assert(p ~= 0 and l == 240 * 320 * 2 and w == 240 and h == 320)
        ClearScreen(0, 0, 0)
        BitmapShow(0, 0, 0)
        DispUp(0, 0, 240, 320)
        _exit()
    "#;
    let pixels = pixels_for(&[("start.mr", source)]);
    let read = |x: usize, y: usize| {
        let offset = (y * 240 + x) * 2;
        u16::from_le_bytes([pixels[offset], pixels[offset + 1]])
    };
    assert_eq!(read(5, 5), 0xf800);
    assert_eq!(read(239, 319), 0xf800);
}

#[cfg(feature = "lua")]
#[test]
fn lua_syntax_error_is_not_a_normal_exit() {
    let (result, started, _) = run(b"this is not valid Lua", false);
    assert!(result.is_err(), "{result:?}");
    assert!(!started);
}
