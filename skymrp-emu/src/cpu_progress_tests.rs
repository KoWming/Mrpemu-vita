//! Counter boundaries using real interpreter steps, not cancellation checks.
use super::*;
use crate::{abi::GuestFunction, cpu::{Cpu, CpuBackend, CpuState}, hosted::Host, mem::MutPtr};
use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};

#[derive(Default)]
struct Progress { samples: Vec<(u64, u64)>, profiles: Vec<crate::RuntimeProfile>, stop_after_sample: bool, jit_reports: Vec<(String,bool)> }
struct Probe(Arc<Mutex<Progress>>);
impl Host for Probe {
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
    fn on_cpu_progress(&mut self, instructions: u64, svc: u64) {
        self.0.lock().unwrap().samples.push((instructions, svc));
    }
    fn runtime_profiling_enabled(&self) -> bool { true }
    fn on_jit_report(&mut self, report: &str, final_sample: bool) {
        self.0.lock().unwrap().jit_reports.push((report.to_owned(), final_sample));
    }
    fn on_runtime_profile(&mut self, sample: crate::RuntimeProfile) {
        self.0.lock().unwrap().profiles.push(sample);
    }
    fn should_stop(&mut self) -> bool {
        let state = self.0.lock().unwrap();
        state.stop_after_sample && !state.samples.is_empty()
    }
}

fn environment() -> (Environment, Arc<Mutex<Progress>>) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("skymrp-counter-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    // A minimal valid empty archive: these tests install their own guest code.
    let mut package = b"MRPG".to_vec();
    package.extend_from_slice(&232u32.to_le_bytes());
    package.resize(240, 0);
    package[8..12].copy_from_slice(&240u32.to_le_bytes());
    let path = dir.join("counter.mrp");
    std::fs::write(&path, package).unwrap();
    let progress = Arc::new(Mutex::new(Progress::default()));
    let options = options::Options::default();
    let window = window::Window::hosted(Box::new(Probe(progress.clone())), &options);
    (Environment::with_window(path, options, window).unwrap(), progress)
}

fn code(env: &mut Environment, words: &[u32]) -> GuestFunction {
    let ptr: MutPtr<u32> = env.mem.alloc(words.len() as u32 * 4).cast();
    for (i, word) in words.iter().enumerate() { env.mem.write(ptr + i as u32, *word); }
    GuestFunction::from_addr_with_thumb_bit(ptr.to_bits())
}

#[test]
fn arm_and_thumb_svc_on_final_tick_counts_one_step() {
    for thumb in [false, true] {
        let mut mem = mem::Memory::new();
        let mut cpu = Cpu::new(CpuBackend::Interpreter);
        cpu.set_cpsr(Cpu::CPSR_USER_MODE | if thumb { Cpu::CPSR_THUMB } else { 0 });
        cpu.set_reg(Cpu::PC, 0x1000);
        if thumb { mem.write(MutPtr::from_bits(0x1000), 0xdf42u16); }
        else { mem.write(MutPtr::from_bits(0x1000), 0xef000042u32); }
        let mut ticks = 1;
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Svc(0x42)));
        assert_eq!(ticks, 0);
        let pc = cpu.reg(Cpu::PC);
        // In particular, the SVC must not be delivered again on a zero budget.
        assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
        assert_eq!((ticks, cpu.reg(Cpu::PC)), (0, pc));
    }
}

#[test]
fn hosted_jit_default_is_off_and_startup_report_is_delivered() {
    let (env, progress) = environment();
    assert!(!env.window.jit_enabled());
    let state = progress.lock().unwrap();
    assert_eq!(state.jit_reports.len(), 1);
    assert!(!state.jit_reports[0].1);
    assert!(state.jit_reports[0].0.contains("enabled=false"));
    assert!(state.jit_reports[0].0.contains("instructions=0"));
}

#[test]
fn zero_tick_budget_executes_nothing() {
    let mut mem = mem::Memory::new();
    let mut cpu = Cpu::new(CpuBackend::Interpreter);
    cpu.set_cpsr(Cpu::CPSR_USER_MODE);
    cpu.set_reg(Cpu::PC, 0x1000);
    mem.write(MutPtr::from_bits(0x1000), 0xef000042u32);
    let mut ticks = 0;
    assert!(matches!(cpu.run(&mut mem, &mut ticks), CpuState::Normal));
    assert_eq!((ticks, cpu.reg(Cpu::PC)), (0, 0x1000));
}

#[test]
fn return_svc_at_batch_boundary_is_counted_before_return() {
    let (mut env, progress) = environment();
    // 998 NOPs + BX LR + the return-to-host SVC = exactly one 1000-step batch.
    let mut words = vec![0xe1a00000; 998];
    words.push(0xe12fff1e);
    let entry = code(&mut env, &words);
    entry.call(&mut env).unwrap();
    assert_eq!((env.total_instructions, env.total_svc), (1000, 1));
    assert!(progress.lock().unwrap().samples.is_empty());
}

#[test]
fn nested_guest_call_counts_each_step_once_and_not_host_handlers() {
    let (mut env, progress) = environment();
    // mr_stop_ex calls mr_event_function reentrantly. Return success so no
    // package callback follows. The nested code is MOV + BX + return SVC.
    let nested = code(&mut env, &[0xe3a00000, 0xe12fff1e]);
    env.mythroad.state.mr_event_function = nested;
    env.mythroad.state.mr_state.set(&mut env.mem, mythroad::MrRunState::Run as u32);
    let stop_stub: u32 = env.mem.read(env.syscall.function_table_ptr() + 22);
    // Save LR, invoke mr_stop_ex(0), restore LR, and return to host.
    let outer = code(&mut env, &[0xe92d4010, 0xe3a00000, 0xe1a0e00f, 0xe12fff13, 0xe8bd8010]);
    env.cpu.set_reg(3, stop_stub);
    outer.call(&mut env).unwrap();
    // Outer 5 + stop stub SVC/BX 2 + outer return SVC 1 + nested 3.
    assert_eq!((env.total_instructions, env.total_svc), (11, 3));
    assert!(progress.lock().unwrap().samples.is_empty());
    nested.call(&mut env).unwrap();
    assert_eq!((env.total_instructions, env.total_svc), (14, 4));
    env.report_profile(true);
    let state = progress.lock().unwrap();
    let sample = state.profiles.last().unwrap();
    assert_eq!((sample.instructions, sample.svc_instructions), (14, 4));
    assert_eq!(sample.guest + sample.host + sample.sleep, sample.wall);
    assert!(sample.svc <= sample.host);
    assert!(sample.guest > Duration::ZERO);
    assert_eq!(sample.sleep, Duration::ZERO);
}

#[test]
fn disabled_profiler_keeps_native_counters_without_profile_callbacks() {
    let (mut env, progress) = environment();
    env.profiler = None;
    let entry = code(&mut env, &[0xe3a00000, 0xe12fff1e]);
    entry.call(&mut env).unwrap();
    env.report_profile(true);
    assert_eq!((env.total_instructions, env.total_svc), (3, 1));
    assert!(progress.lock().unwrap().profiles.is_empty());
}

#[test]
fn idle_and_explicit_sleep_report_without_instruction_progress() {
    let (mut env, progress) = environment();
    // Backdate the profiler only, not runtime/timer state. No five-second wait.
    env.profiler = Some(crate::runtime_profile::Profiler::new(Instant::now() - Duration::from_secs(5)));
    env.event_loop_tick().unwrap();
    assert_eq!(progress.lock().unwrap().profiles.len(), 1);
    env.sleep(Duration::from_millis(2)).unwrap();
    env.report_profile(true);
    let state = progress.lock().unwrap();
    assert!(state.samples.is_empty());
    let sample = state.profiles.last().unwrap();
    assert_eq!(sample.instructions, 0);
    assert!(sample.sleep >= Duration::from_millis(2));
    assert_eq!(sample.guest + sample.host + sample.sleep, sample.wall);
}

#[test]
fn cancellation_restores_host_mode_and_stops_guest_sleep() {
    let (mut env, progress) = environment();
    progress.lock().unwrap().stop_after_sample = true;
    let spin = code(&mut env, &[0xeafffffe]);
    assert_eq!(spin.call(&mut env), Err(ExecutionEnd::Stopped));
    assert_eq!(env.sleep(Duration::from_secs(60)), Err(ExecutionEnd::Stopped));
    env.report_profile(true);
    let state = progress.lock().unwrap();
    let sample = state.profiles.last().unwrap();
    assert!(sample.final_sample);
    assert_eq!(sample.instructions, 1_000_000);
    assert_eq!(sample.sleep, Duration::ZERO);
    assert_eq!(sample.guest + sample.host + sample.sleep, sample.wall);
}

#[test]
fn million_step_notification_and_cancellation_are_per_run() {
    for _ in 0..2 {
        let (mut env, progress) = environment();
        progress.lock().unwrap().stop_after_sample = true;
        let spin = code(&mut env, &[0xeafffffe]); // B .
        assert_eq!(spin.call(&mut env), Err(ExecutionEnd::Stopped));
        assert_eq!((env.total_instructions, env.total_svc), (1_000_000, 0));
        assert_eq!(progress.lock().unwrap().samples, vec![(1_000_000, 0)]);
    }
}

fn blocked_callback_environment(thumb: bool, fail: bool) -> (Environment, [u32; 16], u32, MutPtr<u32>) {
    let (mut env, _) = environment();
    let marker: MutPtr<u32> = env.mem.alloc(4).cast();
    // A valid AAPCS callback may freely replace r0-r3, r12 and condition flags.
    // It also writes memory: preserving the interrupted CPU must not undo that.
    let callback = code(&mut env, &[
        0xe59f3018, // LDR r3, [pc, #24] -> marker literal
        0xe328f000, // MSR cpsr_f, #0 (clear NZCVQ, not just the Thumb bit)
        0xe3a0c0cc, // MOV r12, #0xcc
        0xe3a02022, // MOV r2, #0x22
        0xe3a01011, // MOV r1, #0x11
        0xe3b00000, // MOVS r0, #0 (change NZ flags, return Success)
        0xe583c000, // STR r12, [r3]
        if fail { 0xef00ffff } else { 0xe12fff1e }, // unsupported SVC or BX LR
        marker.to_bits(),
    ]);
    env.mythroad.state.mr_event_function = callback;
    env.mythroad.state.mr_state.set(&mut env.mem, mythroad::MrRunState::Run as u32);
    for register in 0..13 {
        env.cpu.set_reg(register, 0x1234_0000 + register as u32);
    }
    env.cpu.set_reg(Cpu::LR, 0x1001);
    env.cpu.set_reg(Cpu::PC, 0x8000);
    let cpsr = 0xf800_0010 | if thumb { Cpu::CPSR_THUMB } else { 0 };
    env.cpu.set_cpsr(cpsr);
    let registers = std::array::from_fn(|register| env.cpu.reg(register));
    // Deterministically exercise the 120 ms pump without timing-dependent sleeps.
    let before = Instant::now() - Duration::from_secs(1);
    env.call_started = Some(before);
    env.last_blocked_event_pump = before;
    env.run_depth = 1;
    env.window.push_event(Event::KeyDown(crate::MrKey::Num5));
    (env, registers, cpsr, marker)
}

#[test]
fn blocked_event_pump_preserves_interrupted_arm_and_thumb_context() {
    for thumb in [false, true] {
        let (mut env, registers, cpsr, marker) = blocked_callback_environment(thumb, false);
        env.pump_events_while_blocked().unwrap();
        let after: [u32; 16] = std::array::from_fn(|register| env.cpu.reg(register));
        assert_eq!(after, registers, "asynchronous callback corrupted live registers (thumb={thumb})");
        assert_eq!(env.cpu.cpsr(), cpsr, "asynchronous callback corrupted NZCVQ/T flags");
        assert_eq!(env.mem.read(marker), 0xcc);
        assert!(env.total_instructions > 0, "callback must actually execute");
        assert!(!env.window.has_pending_events());
        assert!(!env.dispatching_events);
        assert_eq!(env.run_depth, 1);
    }
}

#[test]
fn blocked_event_pump_restores_context_and_propagates_callback_failure() {
    let (mut env, registers, cpsr, marker) = blocked_callback_environment(true, true);
    assert_eq!(env.pump_events_while_blocked(), Err(ExecutionEnd::Failed));
    let after: [u32; 16] = std::array::from_fn(|register| env.cpu.reg(register));
    assert_eq!(after, registers, "the error path must restore the interrupted CPU too");
    assert_eq!(env.cpu.cpsr(), cpsr);
    assert_eq!(env.mem.read(marker), 0xcc, "guest side effects must not roll back");
    assert!(!env.dispatching_events);
    assert_eq!(env.run_depth, 1);
}

#[test]
fn blocked_event_pump_keeps_live_crc_accumulator_correct() {
    const CRC32_123456789: u32 = 0xcbf4_3926;
    for mode in ["no event", "blocked pump", "unprotected ABI control"] {
        let (mut env, _, _, marker) = blocked_callback_environment(false, false);
        let input: MutPtr<u8> = env.mem.alloc(9).cast();
        for (offset, byte) in b"123456789".iter().enumerate() {
            env.mem.write(input + offset as u32, *byte);
        }
        // Self-authored IEEE CRC32: r2 is the live accumulator; r4/r5 hold the
        // byte cursor/count and r6 the polynomial. No game or plugin is needed.
        let crc = code(&mut env, &[
            0xe4d40001, // next: LDRB r0, [r4], #1
            0xe0222000, // EOR r2, r2, r0
            0xe3a01008, // MOV r1, #8
            0xe1b020a2, // bit: MOVS r2, r2, LSR #1
            0x20222006, // EORCS r2, r2, r6
            0xe2511001, // SUBS r1, r1, #1
            0x1afffffb, // BNE bit
            0xe2555001, // SUBS r5, r5, #1
            0x1afffff6, // BNE next
            0xe1e00002, // MVN r0, r2
            0xe12fff1e, // BX LR
        ]);
        env.cpu.set_reg(2, u32::MAX);
        env.cpu.set_reg(4, input.to_bits());
        env.cpu.set_reg(5, 9);
        env.cpu.set_reg(6, 0xedb8_8320);
        match mode {
            "no event" => { env.window.pop_event().unwrap(); }
            // This control recreates the old pump's unprotected ABI call and
            // proves that a callback alone can change CRC without changing input.
            "unprotected ABI control" => { env.dispatch_pending_events().unwrap(); }
            _ => {}
        }
        crc.call(&mut env).unwrap();
        if mode == "unprotected ABI control" {
            assert_ne!(env.cpu.reg(0), CRC32_123456789);
        } else {
            assert_eq!(env.cpu.reg(0), CRC32_123456789, "{mode}");
        }
        if mode != "no event" {
            assert_eq!(env.mem.read(marker), 0xcc, "callback must actually execute");
        }
    }
}

#[test]
fn ordinary_guest_calls_still_return_abi_values() {
    use crate::abi::CallFromHost;
    let (mut env, _) = environment();
    let callback = code(&mut env, &[0xe3a00011, 0xe3a01022, 0xe12fff1e]);
    let result: u64 = callback.call_from_host(&mut env, ()).unwrap();
    assert_eq!(result, 0x0000_0022_0000_0011);
}
