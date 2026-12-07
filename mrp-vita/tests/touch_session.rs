#![cfg(feature = "skymrp")]
//! Self-authored Lua guest: each dealevent writes an append-only RGB565 journal.
//! This verifies the real worker/Lua path, not merely host-side edge objects.
use mrp_vita_host::{
    catalog::Catalog,
    control::{Command, Phase},
    frame::Frame,
    interaction::{InteractionLayout, InteractionRouter, Output, TouchContact, SELECT},
    session::SessionManager,
};
use std::{sync::atomic::{AtomicUsize, Ordering}, time::{Duration, Instant}};

const GUEST: (u32, u32) = (240, 320);
const RED: u16 = 0xf800;
const GREEN: u16 = 0x07e0;
const BLUE: u16 = 0x001f;
const WHITE: u16 = 0xffff;
const YELLOW: u16 = 0xffe0;
static NEXT: AtomicUsize = AtomicUsize::new(0);

fn package() -> Vec<u8> {
    let source = br#"
        _clearScr(0,0,0)
        n=0; held=0; pointer=false
        function dealevent(e,a,b)
            n=n+1
            if e==0 then held=held+1 end
            if e==1 then held=held-1 end
            if e==2 then pointer=true end
            if e==3 then pointer=false end
            local r,g,bl=255,0,255
            if e==0 then r,g,bl=255,0,0 end
            if e==1 then r,g,bl=0,255,0 end
            if e==2 then r,g,bl=0,0,255 end
            if e==3 then r,g,bl=255,255,255 end
            if e==12 then r,g,bl=255,255,0 end
            _drawRect(0,n,1,1,r,g,bl)
            -- Exact integer arguments survive RGB565 packing in two bytes.
            _drawRect(1,n,1,1,math.floor(a/32)*8,(a%32)*8,0)
            _drawRect(2,n,1,1,math.floor(b/32)*8,(b%32)*8,0)
            _dispUpEx(0,0,240,320)
        end
        function lifecycle(x)
            -- Green proves every held guest key and pointer was released
            -- BEFORE suspend()/resume(), rather than only in the router.
            if held==0 and not pointer then _drawRect(x,0,1,1,0,255,0)
            else _drawRect(x,0,1,1,255,0,0) end
            _dispUpEx(0,0,240,320)
        end
        function suspend() lifecycle(4) end
        function resume() lifecycle(5) end
        _dispUpEx(0,0,240,320)
    "#;
    let name = b"start.mr\0";
    let mut bytes = b"MRPG".to_vec();
    bytes.extend_from_slice(&232u32.to_le_bytes());
    bytes.resize(240, 0);
    bytes.extend_from_slice(&(name.len() as u32).to_le_bytes());
    bytes.extend_from_slice(name);
    bytes.extend_from_slice(&(source.len() as u32).to_le_bytes());
    bytes.extend_from_slice(source);
    let len = bytes.len() as u32;
    bytes[8..12].copy_from_slice(&len.to_le_bytes());
    bytes
}
fn wait_phase(s: &mut SessionManager, phase: Phase) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        s.tick();
        if s.state().phase == phase { return; }
        assert!(Instant::now() < deadline, "wanted {phase:?}: {:?}", s.state());
        std::thread::yield_now();
    }
}
fn start() -> (SessionManager, InteractionRouter) {
    let dir = std::env::temp_dir().join(format!("mrp-touch-session-{}-{}",
        std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("self-authored-touch.mrp"), package()).unwrap();
    let mut s = SessionManager::new(Catalog::scan(dir).unwrap());
    s.command(Command::Start { game_id: s.games()[0].id.clone() }).unwrap();
    wait_phase(&mut s, Phase::Running);
    let mut router = InteractionRouter::default();
    router.update(true, 0, &[], GUEST);
    (s, router)
}
fn pixel(f: &Frame, x: usize, y: usize) -> u16 {
    let offset = (y * f.width as usize + x) * 2;
    u16::from_le_bytes([f.pixels[offset], f.pixels[offset + 1]])
}
fn argument(f: &Frame, x: usize, row: usize) -> u32 {
    let p = pixel(f, x, row);
    ((p >> 11) as u32) * 32 + (((p >> 5) & 63) as u32) / 2
}
fn wait_frame(s: &mut SessionManager, predicate: impl Fn(&Frame) -> bool) -> Frame {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        s.tick();
        if let Some(f) = s.take_frame().unwrap() {
            assert_eq!((f.width, f.height), GUEST);
            if predicate(&f) { return f; }
        }
        assert_ne!(s.state().phase, Phase::Error, "guest failed: {:?}", s.state());
        assert!(Instant::now() < deadline, "no matching guest frame: {:?}", s.state());
        std::thread::yield_now();
    }
}
fn row(s: &mut SessionManager, n: usize, color: u16, a: u32, b: u32) {
    let f = wait_frame(s, |f| pixel(f, 0, n) != 0);
    assert_eq!((pixel(&f, 0, n), argument(&f, 1, n), argument(&f, 2, n)),
        (color, a, b), "unexpected dealevent row {n}");
    assert_eq!(pixel(&f, 0, n + 1), 0, "unexpected extra guest event");
}
fn dispatch(s: &mut SessionManager, out: Output) {
    s.send_key_edges(&out.keys).unwrap();
    for edge in out.pointer { s.send_pointer_edge(edge).unwrap(); }
    if out.request_menu { s.command(Command::Pause {}).unwrap(); }
}
fn contact(id: u32, x: f32, y: f32) -> TouchContact { TouchContact { id, x, y } }
fn virtual_key(id: u32, key: u8) -> TouchContact {
    let layout = InteractionLayout::shared();
    let c = layout.controls.iter().find(|c| c.key == key).unwrap();
    contact(id, (c.rect.x + c.rect.width / 2.) * 2., (c.rect.y + c.rect.height / 2.) * 2.)
}
fn stop(s: &mut SessionManager) {
    s.command(Command::Stop {}).unwrap();
    wait_phase(s, Phase::Idle);
    assert!(!s.has_worker());
}

#[test]
fn physical_pointer_and_virtual_keys_reach_real_lua_with_guest_coordinates() {
    let (mut s, mut r) = start();
    let center = contact(4, 480., 272.); // physical -> guest(120,160)
    dispatch(&mut s, r.update(true, 0, &[center], GUEST));
    row(&mut s, 1, BLUE, 120, 160);
    let corner = contact(4, 276., 0.);
    dispatch(&mut s, r.update(true, 0, &[corner], GUEST));
    row(&mut s, 2, YELLOW, 0, 0);
    dispatch(&mut s, r.update(true, 0, &[], GUEST));
    row(&mut s, 3, WHITE, 0, 0);
    dispatch(&mut s, r.update(true, 0, &[virtual_key(2, 9)], GUEST));
    row(&mut s, 4, RED, 9, 0);
    dispatch(&mut s, r.update(true, 0, &[], GUEST));
    row(&mut s, 5, GREEN, 9, 0);
    // Guest edge coordinates must clamp rather than produce x=240/y=320.
    dispatch(&mut s, r.update(true, 0, &[contact(5, 683.999, 543.999)], GUEST));
    row(&mut s, 6, BLUE, 239, 319);
    dispatch(&mut s, r.update(true, 0, &[contact(5, 684., 544.)], GUEST));
    row(&mut s, 7, WHITE, 239, 319);
    stop(&mut s);
}

#[test]
fn router_menu_releases_before_suspend_and_resume_waits_for_neutral() {
    let (mut s, mut r) = start();
    let held = [virtual_key(1, 2), contact(2, 480., 272.)];
    dispatch(&mut s, r.update(true, 0, &held, GUEST));
    // Atomic frame sends key down first, then pointer down.
    let f = wait_frame(&mut s, |f| pixel(f, 0, 2) != 0);
    assert_eq!((pixel(&f, 0, 1), argument(&f, 1, 1)), (RED, 2));
    assert_eq!((pixel(&f, 0, 2), argument(&f, 1, 2), argument(&f, 2, 2)), (BLUE, 120, 160));
    let out = r.update(true, SELECT, &held, GUEST);
    assert!(out.request_menu);
    dispatch(&mut s, out);
    wait_phase(&mut s, Phase::Paused);
    // _dispUpEx does not publish while paused. Inspect final release now;
    // the suspend marker remains in guest memory and is published on resume.
    let f = wait_frame(&mut s, |f| pixel(f, 0, 4) != 0);
    assert_eq!((pixel(&f, 0, 3), argument(&f, 1, 3)), (GREEN, 2));
    assert_eq!((pixel(&f, 0, 4), argument(&f, 1, 4), argument(&f, 2, 4)), (WHITE, 120, 160));
    assert_eq!(pixel(&f, 0, 5), 0, "Session must not duplicate router releases");
    assert_eq!(r.update(false, SELECT, &held, GUEST), Output::default());
    s.command(Command::Resume {}).unwrap();
    wait_phase(&mut s, Phase::Running);
    let f = wait_frame(&mut s, |f| pixel(f, 5, 0) != 0);
    assert_eq!(pixel(&f, 4, 0), GREEN, "guest had stuck input in suspend callback");
    assert_eq!(pixel(&f, 5, 0), GREEN, "guest had stuck input in resume callback");
    let dragged = [virtual_key(1, 3), contact(2, 276., 0.)];
    assert_eq!(r.update(true, 0x4000, &dragged, GUEST), Output::default());
    assert_eq!(r.update(true, 0, &dragged, GUEST), Output::default());
    assert_eq!(r.update(true, 0, &[], GUEST), Output::default());
    dispatch(&mut s, r.update(true, 0, &[virtual_key(1, 3)], GUEST));
    row(&mut s, 5, RED, 3, 0);
    dispatch(&mut s, r.update(true, 0, &[], GUEST));
    row(&mut s, 6, GREEN, 3, 0);
    stop(&mut s);
}

#[test]
fn direct_session_pause_automatically_releases_latest_pointer_and_key() {
    let (mut s, mut r) = start();
    let held = [virtual_key(1, 1), contact(2, 480., 272.)];
    dispatch(&mut s, r.update(true, 0, &held, GUEST));
    wait_frame(&mut s, |f| pixel(f, 0, 2) != 0);
    let moved = [virtual_key(1, 1), contact(2, 276., 0.)];
    dispatch(&mut s, r.update(true, 0, &moved, GUEST));
    row(&mut s, 3, YELLOW, 0, 0);
    // Deliberately bypass router's request_menu to exercise Session's safety net.
    s.command(Command::Pause {}).unwrap();
    wait_phase(&mut s, Phase::Paused);
    let f = wait_frame(&mut s, |f| pixel(f, 0, 5) != 0);
    assert_eq!((pixel(&f, 0, 4), argument(&f, 1, 4)), (GREEN, 1));
    assert_eq!((pixel(&f, 0, 5), argument(&f, 1, 5), argument(&f, 2, 5)), (WHITE, 0, 0));
    assert_eq!(pixel(&f, 0, 6), 0);
    let blocked = r.update(false, 0, &moved, GUEST);
    assert_eq!(blocked.keys.len(), 1);
    assert_eq!(blocked.pointer.len(), 1);
    assert_eq!(r.held_key_mask(), 0);
    // Session has already released these; inactive replay is rejected.
    assert!(s.send_key_edges(&blocked.keys).is_err());
    assert!(s.send_pointer_edge(blocked.pointer[0]).is_err());
    s.command(Command::Resume {}).unwrap();
    wait_phase(&mut s, Phase::Running);
    let f = wait_frame(&mut s, |f| pixel(f, 5, 0) != 0);
    assert_eq!(pixel(&f, 4, 0), GREEN, "guest had stuck input in suspend callback");
    assert_eq!(pixel(&f, 5, 0), GREEN, "guest had stuck input in resume callback");
    assert_eq!(r.update(true, 0, &moved, GUEST), Output::default());
    r.update(true, 0, &[], GUEST);
    dispatch(&mut s, r.update(true, 0, &[contact(2, 480., 272.)], GUEST));
    row(&mut s, 6, BLUE, 120, 160);
    dispatch(&mut s, r.update(true, 0, &[], GUEST));
    row(&mut s, 7, WHITE, 120, 160);
    stop(&mut s);
}
