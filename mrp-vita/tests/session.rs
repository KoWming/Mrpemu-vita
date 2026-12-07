#![cfg(feature = "skymrp")]
use mrp_vita_host::{catalog::Catalog, control::{Command, Phase}, session::SessionManager};
use std::{fs, path::PathBuf, sync::atomic::{AtomicUsize, Ordering}, time::{Duration, Instant}};
use skymrp::{Event, MrKey};

// Copied from skymrp-emu/src/hosted_tests.rs: our own ARM loader and frame callback.
// No commercial package or ROM is used.
fn package(spin: bool, exit: bool) -> Vec<u8> {
    let mut words = vec![0u32, 0, 0xe92d4010, 0xe51f4014, 0xe28f0010,
        0xe3a01004, 0xe5943064, 0xe1a0e00f, 0xe12fff13, 0xe8bd8010,
        0xe92d4010, 0xe51f4034, 0xe3a00000, 0xe3a01000, 0xe3a02001,
        0xe3a03001, 0xe594c1d8, 0xe1a0e00f, 0xe12fff1c, 0xe3a00000, 0xe8bd8010];
    if spin { words[2] = 0xeafffffe; }
    if exit { words[16] = 0xe594c0d8; } // zero-based function-table slot 54: mr_exit()
    let code: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let name = b"cfunction.ext\0";
    let mut data = b"MRPG".to_vec();
    data.extend_from_slice(&232u32.to_le_bytes());
    data.resize(240, 0);
    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
    data.extend_from_slice(name);
    data.extend_from_slice(&(code.len() as u32).to_le_bytes());
    data.extend_from_slice(&code);
    let len = data.len() as u32;
    data[8..12].copy_from_slice(&len.to_le_bytes());
    data
}
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn directory() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mrp-session-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir_all(&dir).unwrap();
    dir
}
fn manager(spin: bool, exit: bool) -> SessionManager {
    let dir = directory();
    fs::write(dir.join("self-authored.mrp"), package(spin, exit)).unwrap();
    SessionManager::new(Catalog::scan(dir).unwrap())
}
fn start(s: &mut SessionManager) {
    let game_id = s.games()[0].id.clone();
    assert_eq!(s.command(Command::Start { game_id }).unwrap().phase, Phase::Loading);
    assert!(!s.has_worker(), "start must only queue");
}
fn wait(s: &mut SessionManager, phase: Phase) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        s.tick();
        if s.state().phase == phase { break; }
        assert!(Instant::now() < deadline, "expected {phase:?}, got {:?}", s.state());
        std::thread::yield_now();
    }
}
#[test]
fn real_start_frame_pause_resume_stop_restart() {
    let mut s = manager(false, false);
    for _ in 0..2 {
        start(&mut s);
        wait(&mut s, Phase::Running);
        let frame = s.take_frame().unwrap().unwrap();
        assert_eq!((frame.width, frame.height, frame.pixels.len()), (240, 320, 153600));
        s.send_input(Event::KeyDown(MrKey::Select)).unwrap();
        assert_eq!(s.command(Command::Pause {}).unwrap().phase, Phase::Running);
        assert!(s.send_input(Event::KeyDown(MrKey::Num2)).is_err());
        assert!(s.command(Command::Resume {}).is_err());
        wait(&mut s, Phase::Paused);
        assert_eq!(s.command(Command::Resume {}).unwrap().phase, Phase::Paused);
        wait(&mut s, Phase::Running);
        s.send_input(Event::KeyDown(MrKey::Num1)).unwrap();
        s.send_input(Event::KeyUp(MrKey::Num1)).unwrap();
        assert_eq!(s.command(Command::Stop {}).unwrap().phase, Phase::Stopping);
        assert!(s.command(Command::Start { game_id: s.games()[0].id.clone() }).is_err());
        wait(&mut s, Phase::Idle);
        assert!(!s.has_worker());
        assert!(s.take_frame().unwrap().is_none());
    }
}
#[test]
fn stop_during_loading_and_stop_before_tick() {
    let mut s = manager(true, false);
    start(&mut s);
    s.tick();
    assert!(s.has_worker());
    assert_eq!(s.state().phase, Phase::Loading);
    s.command(Command::Stop {}).unwrap();
    wait(&mut s, Phase::Idle);
    assert!(!s.has_worker());
    start(&mut s);
    s.command(Command::Stop {}).unwrap();
    s.tick();
    assert_eq!(s.state().phase, Phase::Idle);
    assert!(!s.has_worker());
}
#[test]
fn malformed_package_and_replaced_package_fail_without_sticking() {
    let dir = directory();
    let path = dir.join("bad.mrp");
    let mut data = package(false, false);
    data[240..244].copy_from_slice(&9999u32.to_le_bytes());
    fs::write(&path, data).unwrap();
    let mut s = SessionManager::new(Catalog::scan(&dir).unwrap());
    start(&mut s);
    wait(&mut s, Phase::Error);
    assert!(!s.has_worker());
    assert!(s.state().error.is_some());
    fs::write(&path, package(false, false)).unwrap();
    start(&mut s);
    wait(&mut s, Phase::Running);
    s.command(Command::Stop {}).unwrap();
    wait(&mut s, Phase::Idle);
    fs::write(&path, b"invalid").unwrap();
    start(&mut s);
    s.tick();
    assert_eq!(s.state().phase, Phase::Error);
    assert!(!s.has_worker());
}
#[test]
fn guest_natural_exit_returns_idle_and_reaps_worker() {
    let mut s = manager(false, true);
    start(&mut s);
    wait(&mut s, Phase::Idle);
    assert!(!s.has_worker());
    assert!(s.state().error.is_none());
}
#[test]
fn overflow_stops_and_joins_instead_of_losing_keyup() {
    // First three callbacks are startup; fourth (a key) spins until cancellation.
    let dir = directory();
    let mut data = package(false, false);
    let code_offset = 240 + 4 + b"cfunction.ext\0".len() + 4;
    let words: [u32; 27] = [0, 0, 0xe92d4010, 0xe51f4014, 0xe28f0010,
        0xe3a01004, 0xe5943064, 0xe1a0e00f, 0xe12fff13, 0xe8bd8010,
        0xe92d4010, 0xe51f4034, 0xe3a00000, 0xe3a01000, 0xe3a02001,
        0xe3a03001, 0xe594c1d8, 0xe1a0e00f, 0xe12fff1c,
        0xe59f0014, // ldr r0, counter at offset 104
        0xe2800001, // add r0,#1
        0xe58f000c, // str r0, counter
        0xe3500004, // cmp r0,#4
        0x0afffffe, // beq .
        0xe3a00000, 0xe8bd8010, 0];
    data.truncate(code_offset);
    data.extend(words.iter().flat_map(|word| word.to_le_bytes()));
    data[code_offset-4..code_offset].copy_from_slice(&((words.len()*4) as u32).to_le_bytes());
    let size = data.len() as u32;
    data[8..12].copy_from_slice(&size.to_le_bytes());
    fs::write(dir.join("overflow.mrp"), data).unwrap();
    let mut s = SessionManager::new(Catalog::scan(dir).unwrap());
    start(&mut s);
    wait(&mut s, Phase::Running);
    let mut overflow = false;
    for _ in 0..10000 {
        if s.send_input(Event::KeyDown(MrKey::Select)).is_err() { overflow = true; break; }
    }
    assert!(overflow);
    wait(&mut s, Phase::Error);
    assert!(!s.has_worker());
    assert!(s.state().error.as_deref().unwrap().contains("queue full"));
}
#[test]
fn catalog_is_shallow_path_free_and_rejects_symlinks() {
    let dir = directory();
    fs::write(dir.join("valid.mrp"), package(false, false)).unwrap();
    fs::write(dir.join("bad.mrp"), b"not a package").unwrap();
    fs::write(dir.join("other.txt"), package(false, false)).unwrap();
    fs::create_dir(dir.join("nested")).unwrap();
    fs::write(dir.join("nested/hidden.mrp"), package(false, false)).unwrap();
    #[cfg(unix)] std::os::unix::fs::symlink(dir.join("valid.mrp"), dir.join("link.mrp")).unwrap();
    let mut s = SessionManager::new(Catalog::scan(&dir).unwrap());
    assert_eq!(s.games().len(), 1);
    assert_eq!(s.games()[0].title, "valid");
    for id in ["../valid.mrp", "/tmp/valid.mrp", "ux0:valid.mrp", "valid.mrp"] {
        assert!(s.command(Command::Start { game_id: id.into() }).is_err());
    }
    #[cfg(unix)] {
        // Replacing a scanned item with a symlink is rejected again at launch.
        let external = directory().join("outside.mrp");
        fs::write(&external, package(false, false)).unwrap();
        let target = dir.join("valid.mrp");
        assert_eq!(target.parent(), Some(dir.as_path()));
        assert_eq!(target.file_name().unwrap(), "valid.mrp");
        fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(external, &target).unwrap();
        start(&mut s);
        s.tick();
        assert_eq!(s.state().phase, Phase::Error);
        assert!(!s.has_worker());
    }
}
