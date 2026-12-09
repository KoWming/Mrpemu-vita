//! Regression tests for input safe points during host-costly guest calls.
//! No game assets or native JIT are needed.
use super::*;
use crate::{abi::GuestFunction, hosted::Host, mem::MutPtr, MrKey};
use std::{collections::VecDeque, sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}};

#[derive(Default)]
struct State {
    queue: VecDeque<Event>,
    poll_calls: usize,
    checks_after_first_poll: usize,
    inject_after_first_poll: bool,
    injected: bool,
}
struct Probe(Arc<Mutex<State>>);
impl Host for Probe {
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
    fn poll_event(&mut self) -> Option<Event> {
        let mut s = self.0.lock().unwrap();
        s.poll_calls += 1;
        s.queue.pop_front()
    }
    fn should_stop(&mut self) -> bool {
        let mut s = self.0.lock().unwrap();
        if s.poll_calls > 0 {
            s.checks_after_first_poll += 1;
            if s.inject_after_first_poll && !s.injected && s.checks_after_first_poll >= 5 {
                s.queue.push_back(Event::KeyDown(MrKey::Num5));
                s.injected = true;
            }
        }
        false
    }
}
fn environment() -> (Environment, Arc<Mutex<State>>) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../.work-data/tmp/skymrp-input-latency-tests");
    let dir = root.join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let mut package = b"MRPG".to_vec();
    package.extend_from_slice(&232u32.to_le_bytes());
    package.resize(240, 0);
    package[8..12].copy_from_slice(&240u32.to_le_bytes());
    let path = dir.join("latency.mrp");
    std::fs::write(&path, package).unwrap();
    let state = Arc::new(Mutex::new(State::default()));
    let options = options::Options::default();
    let window = window::Window::hosted(Box::new(Probe(state.clone())), &options);
    let mut env = Environment::with_window(path, options, window).unwrap();
    env.mythroad.state.mr_state.set(&mut env.mem, mythroad::MrRunState::Run as u32);
    (env, state)
}
fn code(env: &mut Environment, words: &[u32]) -> GuestFunction {
    let ptr: MutPtr<u32> = env.mem.alloc(words.len() as u32 * 4).cast();
    for (i, word) in words.iter().enumerate() { env.mem.write(ptr + i as u32, *word); }
    GuestFunction::from_addr_with_thumb_bit(ptr.to_bits())
}
fn callback(env: &mut Environment) -> MutPtr<u32> {
    let marker: MutPtr<u32> = env.mem.alloc(4).cast();
    env.mem.write(marker, 0);
    let entry = code(env, &[
        0xe59f300c, // LDR r3, [pc, #12] -> literal at word 5
        0xe3a02001, // MOV r2, #1
        0xe5832000, // STR r2, [r3]
        0xe3a00000, // MOV r0, #0 (Success)
        0xe12fff1e, // BX LR
        marker.to_bits(),
    ]);
    env.mythroad.state.mr_event_function = entry;
    marker
}
fn age_blocked_call(env: &mut Environment) {
    let old = Instant::now() - Duration::from_secs(1);
    env.run_depth = 1; // synthetic already-active outer call; nested entry won't overwrite the fake age
    env.call_started = Some(old);
    env.last_blocked_event_pump = old;
}
fn time_svc_loop(env: &mut Environment, iterations: u32) -> GuestFunction {
    let get_time: u32 = env.mem.read(env.syscall.function_table_ptr() + 33);
    code(env, &[
        0xe92d4030, // PUSH {r4,r5,lr}
        0xe59f501c, // LDR r5, [pc,#28] -> word 10, get_time stub
        0xe59f401c, // LDR r4, [pc,#28] -> word 11, iterations
        0xe1a0e00f, // loop: MOV lr,pc (return to word 5)
        0xe12fff15, // BX r5
        0xe2544001, // SUBS r4,r4,#1
        0x1afffffb, // BNE loop
        0xe3a00000, // MOV r0,#0
        0xe8bd8030, // POP {r4,r5,pc}
        0xe1a00000, // unreachable padding
        get_time,
        iterations,
    ])
}

#[test]
fn observed_both_120ms_gates_block_input_and_aged_gate_delivers() {
    let (mut env, _) = environment();
    let marker = callback(&mut env);
    let old = Instant::now() - Duration::from_secs(1);
    let future = Instant::now() + Duration::from_secs(3600);
    env.run_depth = 1;
    env.call_started = Some(future); // deterministic NOT old enough: no real-time sleep
    env.last_blocked_event_pump = old;
    env.window.push_event(Event::KeyDown(MrKey::Num5));
    env.pump_events_while_blocked().unwrap();
    assert_eq!(env.mem.read(marker), 0);
    assert!(env.window.has_pending_events());
    env.call_started = Some(old);
    env.last_blocked_event_pump = future; // second gate independently rejects
    env.pump_events_while_blocked().unwrap();
    assert_eq!(env.mem.read(marker), 0);
    env.last_blocked_event_pump = old;
    env.pump_events_while_blocked().unwrap();
    assert_eq!(env.mem.read(marker), 1);
    assert!(!env.window.has_pending_events());
}

fn sleep_svc_loop(env: &mut Environment, iterations: u32) -> GuestFunction {
    let sleep: u32 = env.mem.read(env.syscall.function_table_ptr() + 36);
    code(env, &[
        0xe92d4070, // PUSH {r4,r5,r6,lr}: keep the guest stack 8-byte aligned
        0xe59f5020, // LDR r5, [pc,#32] -> word 11, sleep stub
        0xe59f4020, // LDR r4, [pc,#32] -> word 12, iterations
        0xe3a00028, // loop: MOV r0,#40 (milliseconds of real host work)
        0xe1a0e00f, // MOV lr,pc -> word 6
        0xe12fff15, // BX r5
        0xe2544001, // SUBS r4,r4,#1
        0x1afffffa, // BNE loop
        0xe3a00000, // MOV r0,#0
        0xe8bd8070, // POP {r4,r5,r6,pc}
        0xe1a00000,
        sleep,
        iterations,
    ])
}

#[test]
fn host_costly_svc_loop_delivers_input_before_the_64k_instruction_boundary() {
    let (mut env, state) = environment();
    let marker = callback(&mut env);
    state.lock().unwrap().inject_after_first_poll = true;
    age_blocked_call(&mut env);
    let entry = sleep_svc_loop(&mut env, 20);
    entry.call(&mut env).unwrap();
    let s = state.lock().unwrap();
    assert!(s.injected);
    assert!(env.total_instructions < CPU_BATCH_TICKS,
        "this must exercise host-costly calls inside a single instruction batch");
    assert_eq!(env.mem.read(marker), 1,
        "host work must not postpone pending input until the next 64k guest instructions");
    assert!(s.queue.is_empty());
}

#[test]
fn observed_fast_svc_return_does_not_poll_an_event_arriving_after_batch_entry() {
    let (mut env, state) = environment();
    let marker = callback(&mut env);
    state.lock().unwrap().inject_after_first_poll = true;
    age_blocked_call(&mut env); // eliminate the 120 ms gate as a confounder
    let entry = time_svc_loop(&mut env, 4);
    entry.call(&mut env).unwrap();
    let s = state.lock().unwrap();
    assert!(s.injected);
    assert_eq!(s.poll_calls, 1, "a short, cheap SVC segment must not require extra Host polling");
    assert_eq!(s.queue.len(), 1, "event never left Host although many getTime SVCs ran");
    assert_eq!(env.mem.read(marker), 0);
    drop(s);
    // Positive control: same event/callback works once the omitted safe point is performed.
    env.window.poll_for_events(false);
    env.pump_events_while_blocked().unwrap();
    assert_eq!(env.mem.read(marker), 1);
}

#[test]
fn negative_control_crossing_64k_batch_boundary_polls_the_same_event() {
    let (mut env, state) = environment();
    let marker = callback(&mut env);
    state.lock().unwrap().inject_after_first_poll = true;
    age_blocked_call(&mut env);
    let entry = time_svc_loop(&mut env, 20_000); // >64k genuine interpreter steps
    entry.call(&mut env).unwrap();
    let s = state.lock().unwrap();
    assert!(s.injected);
    assert!(s.poll_calls > 1);
    assert!(s.queue.is_empty());
    assert_eq!(env.mem.read(marker), 1);
    assert!(env.total_svc > 20_000);
}

// Snapshot a guest global, make enough SVCs to hit the blocked input pump,
// then write the snapshot back. Reentrant input would update that same global
// and have its accepted change silently undone when this timer resumes.
fn stale_write_timer(env: &mut Environment, marker: MutPtr<u32>) -> GuestFunction {
    let get_time: u32 = env.mem.read(env.syscall.function_table_ptr() + 33);
    code(env, &[
        0xe92d41f0, // PUSH {r4-r8,lr}: 24 bytes, 8-byte aligned
        0xe59f4024, // LDR r4,[pc,#36] -> marker (word 12)
        0xe5946000, // LDR r6,[r4]: snapshot the old script state
        0xe59f5020, // LDR r5,[pc,#32] -> get_time (word 13)
        0xe3a07020, // MOV r7,#32
        0xe1a0e00f, // loop: MOV lr,pc
        0xe12fff15, // BX r5
        0xe2577001, // SUBS r7,r7,#1
        0x1afffffb, // BNE loop
        0xe5846000, // STR r6,[r4]: resume with the old script state
        0xe3a00000, // MOV r0,#0
        0xe8bd81f0, // POP {r4-r8,pc}
        marker.to_bits(),
        get_time,
    ])
}

#[test]
fn timer_callback_must_not_undo_an_accepted_reentrant_key() {
    let (mut env, state) = environment();
    let marker = callback(&mut env);
    env.mythroad.state.mr_timer_function = stale_write_timer(&mut env, marker);
    env.mythroad.state.mr_timer_start_time = env.current_time_millis().wrapping_sub(1000);
    env.mythroad.state.mr_timer_interval = 33;
    env.mythroad.state.mr_timer_state.set(&mut env.mem, mythroad::MrTimerState::Running as u32);
    state.lock().unwrap().inject_after_first_poll = true;
    // Force the real blocked-pump gates without sleeping or changing CPU speed.
    age_blocked_call(&mut env);
    assert_eq!(dsm::mr_timer(&mut env), Ok(0));
    assert!(state.lock().unwrap().injected, "the same key must arrive during the timer");
    let queued_until_return = env.window.has_pending_events();
    env.dispatch_pending_events().unwrap();
    assert_eq!(env.mem.read(marker), 1,
        "accepted input was consumed inside the timer then overwritten by its stale script state");
    assert!(queued_until_return, "input must stay queued until the guest timer returns");
    assert!(!env.window.has_pending_events());
    assert!(state.lock().unwrap().poll_calls > 1, "host polling must continue during the timer");
}

#[test]
fn deferred_callback_restores_guard_on_success_error_and_nested_entries() {
    let (mut env, _) = environment();
    for previous in [false, true] {
        env.dispatching_events = previous;
        let result: CallResult<()> = env.call_with_deferred_events(|env| {
            assert!(env.dispatching_events);
            env.call_with_deferred_events(|nested| {
                assert!(nested.dispatching_events);
                Err(ExecutionEnd::Stopped)
            })
        });
        assert_eq!(result, Err(ExecutionEnd::Stopped));
        assert_eq!(env.dispatching_events, previous);
        let result = env.call_with_deferred_events(|env| {
            assert!(env.dispatching_events);
            Ok(7)
        });
        assert_eq!(result, Ok(7));
        assert_eq!(env.dispatching_events, previous);
    }
}

#[test]
fn negative_control_ready_timer_has_zero_sleep_and_late_timer_waits_only_remaining() {
    let (mut env, _) = environment();
    // Freeze virtual clock deterministically: saturating_duration_since(future)==ZERO.
    env.last_speed_check.set(Instant::now() + Duration::from_secs(3600));
    env.virtual_time_nanos.set(40_000_000);
    env.mythroad.state.mr_timer_state.set(&mut env.mem, mythroad::MrTimerState::Running as u32);
    env.mythroad.state.mr_timer_start_time = 0;
    env.mythroad.state.mr_timer_interval = 33;
    assert_eq!(env.event_loop_sleep_duration(), Duration::ZERO);
    env.mythroad.state.mr_timer_start_time = 30;
    assert_eq!(env.event_loop_sleep_duration(), Duration::from_millis(23));
    env.mythroad.state.mr_timer_interval = 500;
    assert_eq!(env.event_loop_sleep_duration(), Duration::from_millis(50));
}
