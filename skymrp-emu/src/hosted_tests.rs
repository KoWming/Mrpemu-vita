//! Self-authored ARM fixture: real package parsing, loader ABI, SVC and frames.
use crate::{run_hosted, Event, Host, MrKey, RunOutcome};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

fn package(spin: bool) -> Vec<u8> {
    // Two header words are patched by the loader. The load routine registers
    // a callback via function-table slot 25; callback publishes via slot 118.
    let mut words = vec![
        0u32, 0,
        0xe92d4010, // push {r4,lr}
        0xe51f4014, // ldr r4,[pc,#-20] (function table at offset 0)
        0xe28f0010, // adr r0, callback (offset 40)
        0xe3a01004, // mov r1,#4
        0xe5943064, // ldr r3,[r4,#100] (mr_c_function_new)
        0xe1a0e00f, // mov lr,pc
        0xe12fff13, // bx r3
        0xe8bd8010, // pop {r4,pc}
        0xe92d4010, // callback: push {r4,lr}
        0xe51f4034, // ldr r4,[pc,#-52] (function table)
        0xe3a00000, 0xe3a01000, // x=0,y=0
        0xe3a02001, 0xe3a03001, // w=1,h=1 (refresh publishes full screen)
        0xe594c1d8, // ldr r12,[r4,#472] (_DispUpEx, slot 118)
        0xe1a0e00f, 0xe12fff1c, // call r12
        0xe3a00000, // success
        0xe8bd8010, // pop {r4,pc}
    ];
    if spin { words[2] = 0xeafffffe; } // b . during loader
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

#[path = "../examples/support/fixture.rs"]
mod stage2_fixture;

#[derive(Default)]
struct Lifecycle { frames: usize, started: bool, notifications: Vec<(bool, usize)> }
struct LifecycleHost { state: Arc<Mutex<Lifecycle>>, nested_stop: bool, pause: bool, cancel_pause: bool, sent: bool }
impl Host for LifecycleHost {
    fn on_started(&mut self) { self.state.lock().unwrap().started = true; }
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) { self.state.lock().unwrap().frames += 1; }
    fn on_paused(&mut self, paused: bool) {
        let mut s = self.state.lock().unwrap();
        let frames = s.frames;
        s.notifications.push((paused, frames));
    }
    fn poll_event(&mut self) -> Option<Event> {
        let s = self.state.lock().unwrap();
        // Queue pause during startup: it must not execute reentrantly.
        if self.pause && !self.sent { self.sent = true; return Some(Event::AppWillEnterBackground); }
        if s.notifications.len() == 1 { return Some(Event::AppDidEnterForeground); }
        None
    }
    fn should_stop(&mut self) -> bool {
        let s = self.state.lock().unwrap();
        (self.nested_stop && s.frames >= 3) || (self.cancel_pause && s.frames >= 4) || s.notifications.len() == 2
    }
}
fn lifecycle_run(mode: stage2_fixture::Mode, pause: bool, cancel_pause: bool) -> (Result<RunOutcome, String>, Arc<Mutex<Lifecycle>>) {
    let path = fixture(false);
    std::fs::write(&path, stage2_fixture::package(mode)).unwrap();
    let state = Arc::new(Mutex::new(Lifecycle::default()));
    let result = run_hosted(path, LifecycleHost { state: state.clone(), nested_stop: matches!(mode, stage2_fixture::Mode::NestedStop), pause, cancel_pause, sent: false });
    (result, state)
}
#[test]
fn normal_exit_never_executes_guest_trap_after_exit() {
    let (result, state) = lifecycle_run(stage2_fixture::Mode::Exit, false, false);
    assert_eq!(result, Ok(RunOutcome::Exited));
    assert!(!state.lock().unwrap().started);
}
#[test]
fn stop_propagates_through_reentrant_stop_callback_without_return_value() {
    let (result, state) = lifecycle_run(stage2_fixture::Mode::NestedStop, false, false);
    assert_eq!(result, Ok(RunOutcome::Stopped));
    let state = state.lock().unwrap();
    assert_eq!(state.frames, 3);
    assert!(!state.started);
}
#[test]
fn paused_notification_follows_guest_callbacks_at_safe_event_boundary() {
    let (result, state) = lifecycle_run(stage2_fixture::Mode::Frames, true, false);
    assert_eq!(result, Ok(RunOutcome::Stopped));
    let state = state.lock().unwrap();
    assert!(state.started);
    assert_eq!(state.notifications, vec![(true, 4), (false, 5)]);
}
#[test]
fn cancelled_pause_does_not_notify_completion() {
    let (result, state) = lifecycle_run(stage2_fixture::Mode::Frames, true, true);
    assert_eq!(result, Ok(RunOutcome::Stopped));
    assert!(state.lock().unwrap().notifications.is_empty());
}

static NEXT: AtomicUsize = AtomicUsize::new(0);
fn fixture(spin: bool) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("skymrp-hosted-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("probe.mrp");
    std::fs::write(&path, package(spin)).unwrap();
    path
}

#[derive(Default)]
struct State { frames: usize, started: bool, inputs: usize }
struct Probe { state: Arc<Mutex<State>>, polls: usize, checks: usize, spin: bool }
impl Host for Probe {
    fn on_started(&mut self) { self.state.lock().unwrap().started = true; }
    fn present_rgb565(&mut self, pixels: &[u8], width: u32, height: u32) {
        assert_eq!((width, height, pixels.len()), (240, 320, 153600));
        self.state.lock().unwrap().frames += 1;
    }
    fn poll_event(&mut self) -> Option<Event> {
        let mut state = self.state.lock().unwrap();
        if !state.started { return None; }
        self.polls += 1;
        // One input is processed before a later poll requests cancellation.
        if self.polls == 1 { state.inputs += 1; Some(Event::KeyDown(MrKey::Select)) }
        else if self.polls > 3 { Some(Event::Quit) } else { None }
    }
    fn should_stop(&mut self) -> bool {
        self.checks += 1;
        self.spin && self.checks > 12
    }
}

#[test]
fn real_mrp_loader_publishes_frames_and_delivers_input() {
    let state = Arc::new(Mutex::new(State::default()));
    let result = run_hosted(fixture(false), Probe { state: state.clone(), polls: 0, checks: 0, spin: false });
    assert_eq!(result, Ok(RunOutcome::Stopped));
    let state = state.lock().unwrap();
    assert!(state.started);
    assert_eq!(state.inputs, 1);
    // Startup invokes callback three times; key press invokes it a fourth.
    assert_eq!(state.frames, 4);
}

#[test]
fn stop_interrupts_guest_infinite_loop_during_startup() {
    let state = Arc::new(Mutex::new(State::default()));
    let result = run_hosted(fixture(true), Probe { state: state.clone(), polls: 0, checks: 0, spin: true });
    assert_eq!(result, Ok(RunOutcome::Stopped));
    assert!(!state.lock().unwrap().started);
}

#[test]
fn invalid_package_returns_error_without_started() {
    let path = fixture(false);
    std::fs::write(&path, b"invalid").unwrap();
    let state = Arc::new(Mutex::new(State::default()));
    assert!(run_hosted(path, Probe { state: state.clone(), polls: 0, checks: 0, spin: false }).is_err());
    assert!(!state.lock().unwrap().started);
}

#[test]
fn start_mrp_param_encodes_exact_1868_byte_abi_layout() {
    use crate::{StartMrpDepend, StartMrpParam, START_MRP_PARAM_LEN};
    let param = StartMrpParam {
        node_type: 1,
        url: String::new(),
        ext_id: 59392,
        entry_code: 124928,
        arg: 2,
        arg1: 0,
        unload_flag: 16,
        mrp_name: "tlbb.mrp".to_owned(),
        depends: vec![
            StartMrpDepend { mrp_name: "font.mrp".to_owned(), ext_id: 8704 },
            StartMrpDepend { mrp_name: "directpay.mrp".to_owned(), ext_id: 15872 },
        ],
    };
    let buf = param.encode_1868();
    assert_eq!(buf.len(), START_MRP_PARAM_LEN);
    assert_eq!(u16::from_le_bytes([buf[0x00], buf[0x01]]), 1);
    assert_eq!(u16::from_le_bytes([buf[0x82], buf[0x83]]), 59392);
    assert_eq!(u32::from_le_bytes([buf[0x84], buf[0x85], buf[0x86], buf[0x87]]), 124928);
    assert_eq!(u32::from_le_bytes([buf[0x88], buf[0x89], buf[0x8a], buf[0x8b]]), 2);
    assert_eq!(u32::from_le_bytes([buf[0x8c], buf[0x8d], buf[0x8e], buf[0x8f]]), 0);
    assert_eq!(buf[0x90], 16);
    assert_eq!(&buf[0x91..0x91 + 9], b"tlbb.mrp\0");
    assert_eq!(&buf[0xba..0xba + 9], b"font.mrp\0");
    assert_eq!(u16::from_le_bytes([buf[0xba + 40], buf[0xba + 41]]), 8704);
    assert_eq!(&buf[0xba + 42..0xba + 42 + 14], b"directpay.mrp\0");
    assert_eq!(u16::from_le_bytes([buf[0xba + 82], buf[0xba + 83]]), 15872);
}

#[test]
fn hosted_respects_custom_320x480_screen_size() {
    struct SizeProbe { seen: Arc<Mutex<Option<(u32, u32, usize)>>>, polls: usize }
    impl Host for SizeProbe {
        fn screen_size(&self) -> (u32, u32) { (320, 480) }
        fn present_rgb565(&mut self, pixels: &[u8], width: u32, height: u32) {
            *self.seen.lock().unwrap() = Some((width, height, pixels.len()));
        }
        fn poll_event(&mut self) -> Option<Event> {
            self.polls += 1;
            if self.polls > 2 { Some(Event::Quit) } else { None }
        }
    }
    let seen = Arc::new(Mutex::new(None));
    let res = run_hosted(fixture(false), SizeProbe { seen: seen.clone(), polls: 0 });
    assert_eq!(res, Ok(RunOutcome::Stopped));
    assert_eq!(*seen.lock().unwrap(), Some((320, 480, 320 * 480 * 2)));
}
