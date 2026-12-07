//! Synthetic deadline regressions entered through the real mr_timer function.
//! The early-arm case is a negative control against the 00.93 overdue reset.
//! No JIT/audio/game CRC is involved. Fixture data remains project-local.
use super::*;
use crate::{abi::GuestFunction, hosted::Host, mem::MutPtr, options, window};
use std::{sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::{Duration, Instant}};

struct Probe { frames: Arc<AtomicUsize>, deadline: Instant }
impl Host for Probe {
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) { self.frames.fetch_add(1, Ordering::Relaxed); }
    fn should_stop(&mut self) -> bool { Instant::now() >= self.deadline }
    fn heap_size_kb(&self) -> Option<usize> { Some(8192) }
}
fn fixture_dir(label: &str) -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../.work-data/tmp/skymrp-timer-tests");
    let dir = root.join(format!("{label}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
fn with_path(path: std::path::PathBuf) -> (Environment, Arc<AtomicUsize>) {
    let frames = Arc::new(AtomicUsize::new(0));
    let options = options::Options::default();
    let host = Probe { frames: frames.clone(), deadline: Instant::now() + Duration::from_secs(30) };
    let window = window::Window::hosted(Box::new(host), &options);
    (Environment::with_window(path, options, window).unwrap(), frames)
}
fn environment() -> Environment {
    let dir = fixture_dir("synthetic");
    let mut package = b"MRPG".to_vec();
    package.extend_from_slice(&232u32.to_le_bytes());
    package.resize(240, 0);
    package[8..12].copy_from_slice(&240u32.to_le_bytes());
    let path = dir.join("timer.mrp");
    std::fs::write(&path, package).unwrap();
    let (mut env, _) = with_path(path);
    env.mythroad.state.mr_state.set(&mut env.mem, MrRunState::Run as u32);
    env
}
fn code(env: &mut Environment, words: &[u32]) -> GuestFunction {
    let ptr: MutPtr<u32> = env.mem.alloc(words.len() as u32 * 4).cast();
    for (i, word) in words.iter().enumerate() { env.mem.write(ptr + i as u32, *word); }
    GuestFunction::from_addr_with_thumb_bit(ptr.to_bits())
}
fn emit_call(words: &mut Vec<u32>, relocations: &mut Vec<(usize, u32)>, address: u32, argument: Option<u32>) {
    if let Some(argument) = argument { assert!(argument <= 255); words.push(0xe3a00000 | argument); }
    relocations.push((words.len(), address));
    words.push(0xe59f5000); // LDR r5,[pc,#literal], patched below
    words.extend([0xe1a0e00f, 0xe12fff15]); // MOV lr,pc; BX r5
}
fn timer_callback(env: &mut Environment, early_arm: bool, rearm: bool) -> MutPtr<u32> {
    let recorded: MutPtr<u32> = env.mem.alloc(4).cast();
    env.mem.write(recorded, 0);
    let table = env.syscall.function_table_ptr();
    let get_time: u32 = env.mem.read(table + 33);
    let timer_start: u32 = env.mem.read(table + 31);
    let sleep: u32 = env.mem.read(table + 36);
    let mut words = vec![0xe92d4030, 0xe59f4000]; // PUSH {r4,r5,lr}; LDR r4,[pc,#literal]
    let mut relocations = vec![(1, recorded.to_bits())];
    if !early_arm { emit_call(&mut words, &mut relocations, sleep, Some(40)); }
    if rearm { emit_call(&mut words, &mut relocations, timer_start, Some(33)); }
    emit_call(&mut words, &mut relocations, get_time, None);
    words.push(0xe5840000); // STR r0,[r4]: record time AFTER explicit rearm
    if early_arm { emit_call(&mut words, &mut relocations, sleep, Some(40)); }
    words.extend([0xe3a00000, 0xe8bd8030]); // return Success; POP {r4,r5,pc}
    for (instruction, value) in relocations {
        let offset = (words.len() - instruction - 2) * 4;
        assert!(offset < 4096);
        words[instruction] |= offset as u32;
        words.push(value);
    }
    env.mythroad.state.mr_timer_function = code(env, &words);
    recorded
}
fn fire_once(env: &mut Environment) {
    env.mythroad.state.mr_timer_start_time = mr_get_time(env).wrapping_sub(1000);
    env.mythroad.state.mr_timer_interval = 33;
    env.mythroad.state.mr_timer_state.set(&mut env.mem, MrTimerState::Running as u32);
    assert_eq!(mr_timer(env), Ok(MrResult::Success as i32));
}
#[test]
fn early_explicit_rearm_overrun_must_keep_original_deadline() {
    let mut env = environment();
    let recorded = timer_callback(&mut env, true, true);
    fire_once(&mut env);
    let after_arm_time = env.mem.read(recorded);
    let arm = env.mythroad.state.mr_timer_start_time;
    assert!((after_arm_time.wrapping_sub(arm) as i32) >= 0,
        "explicit timer deadline moved past the guest's post-arm timestamp: post_arm={after_arm_time} arm_after_callback={arm}");
    assert!(mr_get_time(&env).wrapping_sub(arm) >= 33, "the new timer is already due; do not wait a second full period");
}
#[test]
fn late_explicit_rearm_after_work_keeps_original_deadline() {
    let mut env = environment();
    let recorded = timer_callback(&mut env, false, true);
    fire_once(&mut env);
    let after_arm_time = env.mem.read(recorded);
    let arm = env.mythroad.state.mr_timer_start_time;
    assert!((after_arm_time.wrapping_sub(arm) as i32) >= 0);
    assert_eq!(env.mythroad.state.mr_timer_interval, 33);
    assert_eq!(env.mythroad.state.mr_timer_state.get(&env.mem), MrTimerState::Running as u32);
}
#[test]
fn callback_without_rearm_remains_idle() {
    let mut env = environment();
    timer_callback(&mut env, true, false);
    fire_once(&mut env);
    assert_eq!(env.mythroad.state.mr_timer_state.get(&env.mem), MrTimerState::Idle as u32);
}

#[test]
fn zero_interval_adds_no_sleep_and_positive_overdue_yield_is_cancellable() {
    struct CancelledHost;
    impl Host for CancelledHost {
        fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
        fn should_stop(&mut self) -> bool { true }
    }
    let mut env = environment();
    env.window = window::Window::hosted(Box::new(CancelledHost), &env.options);
    env.mythroad.state.mr_timer_state.set(&mut env.mem, MrTimerState::Running as u32);
    let arm = mr_get_time(&env).wrapping_sub(100);
    env.mythroad.state.mr_timer_start_time = arm;
    env.mythroad.state.mr_timer_interval = 0;
    // sleep() checks cancellation before sleeping: a zero timer must not enter it.
    assert_eq!(yield_for_overdue_timer(&mut env), Ok(()));
    env.mythroad.state.mr_timer_interval = 33;
    assert_eq!(yield_for_overdue_timer(&mut env), Err(crate::abi::ExecutionEnd::Stopped));
    assert_eq!(env.mythroad.state.mr_timer_start_time, arm);
}

#[test]
#[ignore = "requires GYMLS_MRP_PATH; copies package/runtime to a new project-local fixture before execution"]
fn ignored_real_gymls_timer_path() {
    let source = std::path::PathBuf::from(std::env::var_os("GYMLS_MRP_PATH").expect("set GYMLS_MRP_PATH to a trusted gymls.mrp"));
    assert!(source.is_file(), "GYMLS_MRP_PATH is not a file");
    let source_root = source.parent().unwrap();
    let target_root = fixture_dir("real-gymls").join("mythroad");
    std::fs::create_dir_all(&target_root).unwrap();
    // Copy selected runtime/font files, never mount or save into the original seed.
    for relative in ["system/gb12.uc2", "system/gb16.uc2", "cfunction.ext", "logo.ext", "system/cfunction.ext", "system/logo.ext"] {
        let from = source_root.join(relative);
        if from.is_file() {
            let to = target_root.join(relative);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(from, to).unwrap();
        }
    }
    let target = target_root.join(source.file_name().expect("package filename"));
    std::fs::copy(&source, &target).unwrap();
    let (mut env, frames) = with_path(target);
    let package = env.package_cache.as_ref().unwrap();
    env.options.runtime_mode = if package.contains(crate::mrp::START_FILE_NAME) || package.contains(crate::mrp::LOGO_EXT_FILE_NAME) {
        options::RuntimeMode::Mini
    } else { options::RuntimeMode::Full };
    let start_file = match env.options.runtime_mode {
        options::RuntimeMode::Mini => crate::mrp::START_FILE_NAME,
        options::RuntimeMode::Full => crate::mrp::MR_START_FILE_NAME,
    };
    let entry = format!("%{}", env.initial_pack_filename);
    assert_eq!(mr_start_dsm(&mut env, start_file, Some(&entry)), Ok(MrResult::Success as i32));
    for tick in 0..20 {
        let timer_fn = env.mythroad.state.mr_timer_function.addr_without_thumb_bit();
        let mini_c = env.mythroad.state.mr_c_function.addr_without_thumb_bit();
        let state = env.mythroad.state.mr_timer_state.get(&env.mem);
        let arm = env.mythroad.state.mr_timer_start_time;
        let interval = env.mythroad.state.mr_timer_interval;
        let elapsed = mr_get_time(&env).wrapping_sub(arm);
        eprintln!("GYMLS_TIMER tick={tick} mode={:?} timer_fn={timer_fn:#x} mini_c={mini_c:#x} timer_state={state} arm={arm} interval={interval} elapsed={elapsed} frames={} writable_copy={}", env.options.runtime_mode, frames.load(Ordering::Relaxed), target_root.display());
        // A zero function pointer conclusively excludes the custom timer branch
        // for this startup state; pointer!=0 proves reachability, NOT overdue on Vita.
        if state == MrTimerState::Running as u32 && elapsed < interval {
            std::thread::sleep(Duration::from_millis(u64::from(interval - elapsed).min(50)));
        }
        env.window.poll_for_events(false);
        let before = Instant::now();
        let result = mr_timer(&mut env);
        eprintln!("GYMLS_TIMER_RESULT tick={tick} result={result:?} callback_wall_us={} after_arm={} after_interval={} after_timer_fn={:#x} frames={}", before.elapsed().as_micros(), env.mythroad.state.mr_timer_start_time, env.mythroad.state.mr_timer_interval, env.mythroad.state.mr_timer_function.addr_without_thumb_bit(), frames.load(Ordering::Relaxed));
        if result.is_err() { break; }
    }
}
