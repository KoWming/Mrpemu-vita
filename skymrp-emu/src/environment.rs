use crate::abi::{CallResult, ExecutionEnd};
/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use crate::window::Event;
use crate::{
    audio, cpu, dsm, editbox, fs, haptics, libc, mem, mrp, mythroad, options, stack, syscall,
    window,
};
use std::time::{Duration, Instant};

use std::path::PathBuf;

#[cfg(target_os = "emscripten")]
extern "C" {
    fn emscripten_set_main_loop_arg(
        func: extern "C" fn(*mut std::ffi::c_void),
        arg: *mut std::ffi::c_void,
        fps: std::ffi::c_int,
        simulate_infinite_loop: bool,
    );
}

/// The struct containing the entire emulator state.
pub struct Environment {
    pub options: options::Options,
    pub window: window::Window,
    pub mem: mem::Memory,
    pub fs: fs::Fs,
    pub initial_pack_filename: String,
    pub package_cache: Option<mrp::PackageCache>,
    pub(crate) transition_trace: crate::transition_trace::TransitionTrace,
    pub syscall: syscall::Syscall,
    pub cpu: cpu::Cpu,
    pub libc_state: libc::State,
    pub mythroad: mythroad::Mythroad,
    pub startup_time: Instant,
    last_speed_check: std::cell::Cell<Instant>,
    virtual_time_nanos: std::cell::Cell<u128>,
    vm_clock_paused: std::cell::Cell<bool>,
    // Shared by all nested run_call invocations, reset with each Environment.
    total_instructions: u64,
    total_svc: u64,
    next_cpu_progress: u64,
    #[cfg(feature = "embedded")]
    svc_counts: [u64; 256],
    #[cfg(feature = "embedded")]
    svc_reported_counts: [u64; 256],
    #[cfg(feature = "embedded")]
    last_svc_report: Instant,
    /// Nesting depth of host->guest entries driven through `run_call`.
    run_depth: u32,
    /// Start of the outermost host->guest entry, while one is in flight.
    call_started: Option<Instant>,
    /// Whether the live stall watchdog has already dumped register state for the active call.
    stall_logged: bool,
    /// Last time events were dispatched from inside a blocked guest call.
    last_blocked_event_pump: Instant,
    /// Serializes guest event and timer callbacks; polling can still enqueue input.
    pub(crate) dispatching_events: bool,
    /// Single event deferred to the next tick (e.g. same-key KeyUp after KeyDown
    /// in the same dispatch pass so a guest timer observes the key press first).
    deferred_event: Option<Event>,
    #[cfg(feature = "embedded")]
    profiler: Option<crate::runtime_profile::Profiler>,
    #[cfg(feature = "embedded")]
    profile_checks: u16,
    // Preserve the first runtime diagnostic separately from guest ABI values.
    #[cfg(feature = "embedded")]
    runtime_error: Option<String>,
}

const CPU_PROGRESS_INTERVAL: u64 = 1_000_000;

#[cfg(all(test, feature = "embedded"))]
#[path = "cpu_progress_tests.rs"]
mod cpu_progress_tests;

#[cfg(all(test, feature = "embedded"))]
#[path = "input_latency_tests.rs"]
mod input_latency_tests;

pub const CPU_BATCH_TICKS: u64 = 64_000;
// Guest instruction counts do not include filesystem, drawing or other host
// work. Revisit input after this many completed SVCs even within one CPU batch.
const HOST_SVC_POLL_INTERVAL: u32 = 16;

impl Environment {
    /// Loads the binary and sets up the emulator.
    #[cfg(not(feature = "embedded"))]
    pub fn new(mrp_path: PathBuf, options: options::Options) -> Result<Environment, String> {
        let window = window::Window::new("SkyMRP", &options);
        audio::init(window.sdl_context()).map_err(|e| e.to_string())?;
        haptics::init(window.sdl_context()).map_err(|e| e.to_string())?;
        Self::with_window(mrp_path, options, window)
    }

    pub(crate) fn with_window(mrp_path: PathBuf, options: options::Options, mut window: window::Window) -> Result<Environment, String> {
        let mut mem = mem::Memory::new();
        mem.reserve(0, mem::Memory::NULL_PAGE_SIZE);

        let (fs, guest_path) = fs::Fs::new(mrp_path.as_path());
        let initial_pack_filename = guest_path
            .as_str()
            .strip_prefix(fs::MYTHROAD.as_str())
            .and_then(|path| path.strip_prefix('/'))
            .ok_or_else(|| "MRP path is outside the Mythroad directory".to_owned())?
            .to_owned();
        let initial_mrp_data = fs
            .read(&guest_path)
            .map_err(|_| "Could not load MRP file".to_owned())?;
        let mut transition_trace = crate::transition_trace::TransitionTrace::new(&initial_pack_filename);
        if transition_trace.take_package_snapshot(&initial_pack_filename) {
            log!("GYMLS package bytes: path={:?} len={} crc32={:08x}", guest_path.as_str(), initial_mrp_data.len(), crc32fast::hash(&initial_mrp_data));
        }
        let package_cache = mrp::PackageCache::new(guest_path, initial_mrp_data)
            .map_err(|e| format!("Could not load MRP file: {}", e))?;
        fs.cache_readonly_file(package_cache.path(), package_cache.arc_data());

        let mut cpu = cpu::Cpu::new(options.cpu_backend);
        #[cfg(feature = "embedded")]
        {
            // Run the one-time native JIT selfcheck in the pristine guest memory
            // before Mythroad populates it, avoiding a second 24 MiB allocation on Vita.
            let report = cpu.set_jit_enabled_with_mem(window.jit_enabled(), &mut mem);
            window.on_jit_report(&report, false);
        }

        let mut syscall = syscall::Syscall::new();

        let mythroad = mythroad::Mythroad::new(&mut mem, options.screen_size);
        syscall.setup_stubs(&mut mem, &mythroad);
        #[cfg(feature = "embedded")]
        let strict_live_clock = window.strict_live_clock();
        #[cfg(not(feature = "embedded"))]
        let strict_live_clock = false;
        // Ordinary offline JIT sessions use the 2-instruction native RAM-slot stub for
        // zero-SVC `mr_getTime()` reads (synced before every CPU batch and after every SVC).
        // Live online sessions (`strict_live_clock == true`, e.g. MopO) route `mr_getTime`
        // through the inline `svc_get_time` fast path matching official `libmrpoid.so` live
        // `gettimeofday()` semantics so intra-batch timer cadence stays exact against servers.
        syscall.set_native_get_time(&mut mem, cpu.jit_enabled() && !strict_live_clock);
        stack::prep_stack_for_start(&mut mem, &mut cpu);
        let libc_state = Default::default();

        log_dbg!("CPU emulation begins now.");

        cpu.set_cpsr(cpu::Cpu::CPSR_USER_MODE);

        #[cfg(feature = "embedded")]
        let profiler = window.runtime_profiling_enabled()
            .then(|| crate::runtime_profile::Profiler::new(Instant::now()));
        #[cfg(feature = "embedded")]
        if profiler.is_some() {
            cpu.enable_pc_sampling(true);
            cpu.enable_class_sampling(true);
        }
        let now = Instant::now();
        Ok(Environment {
            options,
            window,
            mem,
            fs,
            transition_trace,
            initial_pack_filename,
            package_cache: Some(package_cache),
            syscall,
            cpu,
            libc_state,
            mythroad,
            startup_time: now,
            last_speed_check: std::cell::Cell::new(now),
            virtual_time_nanos: std::cell::Cell::new(0),
            vm_clock_paused: std::cell::Cell::new(false),
            total_instructions: 0,
            total_svc: 0,
            next_cpu_progress: CPU_PROGRESS_INTERVAL,
            #[cfg(feature = "embedded")]
            svc_counts: [0; 256],
            #[cfg(feature = "embedded")]
            svc_reported_counts: [0; 256],
            #[cfg(feature = "embedded")]
            last_svc_report: now,
            run_depth: 0,
            call_started: None,
            stall_logged: false,
            last_blocked_event_pump: now,
            dispatching_events: false,
            deferred_event: None,
            #[cfg(feature = "embedded")]
            profiler,
            #[cfg(feature = "embedded")]
            profile_checks: 0,
            #[cfg(feature = "embedded")]
            runtime_error: None,
        })
    }

    #[cfg(feature = "embedded")]
    pub(crate) fn run_hosted_loop(mut self) -> Result<crate::hosted::RunOutcome, String> {
        use crate::hosted::RunOutcome;
        let entry = format!("%{}", self.initial_pack_filename);
        let start_file = match self.options.runtime_mode {
            options::RuntimeMode::Full => mrp::MR_START_FILE_NAME,
            options::RuntimeMode::Mini => mrp::START_FILE_NAME,
        };
        let result = (|| -> CallResult<bool> {
            self.check_execution()?;
            let startup=dsm::mr_start_dsm(&mut self, start_file, Some(&entry))?;
            // A Lua VM can return normally after its instruction hook observes
            // cancellation/exit; translate the latched terminal state before ACK.
            self.window.check_stop()?;
            if startup != mythroad::MrResult::Success as i32 {
                return Ok(false);
            }
            self.check_execution()?;
            self.window.on_started();
            self.run_event_loop()?;
            Ok(true)
        })();
        // Shut down outside active Lua/Environment guards before returning to the
        // worker. This also closes Lua file handles on faults and cancellation.
        #[cfg(feature = "lua")]
        crate::lua::shutdown(&mut self);
        self.report_profile(true);
        // Release the process-wide VM lease before the final report, so cleanup
        // failures are visible in the normal diagnostic log (not only stderr).
        let final_jit = self.cpu.set_jit_enabled(false);
        self.window.on_jit_report(&final_jit, true);
        self.emit_svc_hotspots(true);
        #[cfg(feature = "embedded")]
        {
            let hotspots = self.cpu.pc_hotspots(8);
            if !hotspots.is_empty() {
                log!("{}", hotspots);
            }
            let svc = self.cpu.svc_report(10);
            if !svc.is_empty() {
                log!("{}", svc);
            }
            let classes = self.cpu.class_report(10);
            if !classes.is_empty() {
                log!("{}", classes);
            }
        }
        match result {
            Err(ExecutionEnd::Stopped) => Ok(RunOutcome::Stopped),
            Err(ExecutionEnd::Exited) | Ok(true) => Ok(RunOutcome::Exited),
            Err(ExecutionEnd::Failed) => Err(self.runtime_error.take()
                .unwrap_or_else(|| "Mythroad: DSM runtime entered Error state".to_owned())),
            Ok(false) => Err("Mythroad: DSM startup failed".to_owned()),
        }
    }

    #[cfg(feature = "embedded")]
    pub(crate) fn record_runtime_error(&mut self, error: String) {
        if self.runtime_error.is_none() {
            self.runtime_error = Some(error);
        }
    }

    #[cfg(feature = "embedded")]
    fn emit_svc_hotspots(&mut self, final_sample: bool) {
        if !final_sample && self.last_svc_report.elapsed() < Duration::from_secs(5) {
            return;
        }
        self.last_svc_report = Instant::now();
        let mut top: [(u32, u64); 5] = [(0, 0); 5];
        for svc in 0..self.svc_counts.len() {
            let count = if final_sample {
                self.svc_counts[svc]
            } else {
                let c = self.svc_counts[svc];
                let d = c.saturating_sub(self.svc_reported_counts[svc]);
                self.svc_reported_counts[svc] = c;
                d
            };
            if count == 0 {
                continue;
            }
            if count > top[4].1 {
                top[4] = (svc as u32, count);
                let mut i = 4;
                while i > 0 && top[i].1 > top[i - 1].1 {
                    top.swap(i, i - 1);
                    i -= 1;
                }
            }
        }
        if top[0].1 == 0 {
            return;
        }
        let mut out = String::with_capacity(96);
        for (idx, &(svc, count)) in top.iter().enumerate() {
            if count == 0 {
                break;
            }
            if idx > 0 {
                out.push(',');
            }
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!("{}:{}", self.syscall.svc_name(svc), count),
            );
        }
        self.window.on_svc_hotspots(&out, final_sample);
    }

    #[cfg(feature = "embedded")]
    fn report_profile(&mut self, final_sample: bool) {
        let Some(profiler) = self.profiler.as_mut() else { return; };
        if let Some(sample) = profiler.sample(Instant::now(), self.total_instructions,
                                               self.total_svc, final_sample) {
            self.window.on_runtime_profile(sample);
        }
    }

    // Clock reads occur at execution-region boundaries, never inside the interpreter.
    #[cfg(feature = "embedded")]
    fn profile_mode(&mut self, mode: crate::runtime_profile::Mode) {
        if let Some(profiler) = self.profiler.as_mut() {
            profiler.switch(mode, Instant::now());
        }
    }

    #[cfg(feature = "embedded")]
    fn profile_svc(&mut self, entering: bool) {
        if let Some(profiler) = self.profiler.as_mut() {
            let now = Instant::now();
            if entering { profiler.enter_svc(now); } else { profiler.leave_svc(now); }
        }
    }

    fn thread_sleep(&mut self, duration: Duration) {
        #[cfg(feature = "embedded")]
        self.profile_mode(crate::runtime_profile::Mode::Sleep);
        std::thread::sleep(duration);
        #[cfg(feature = "embedded")]
        {
            self.profile_mode(crate::runtime_profile::Mode::Host);
            self.report_profile(false);
        }
    }

    /// Embedded terminal state is checked before ABI return values are consumed.
    /// Desktop keeps its historical guest-exit behavior.
    pub(crate) fn check_execution(&mut self) -> CallResult<()> {
        #[cfg(feature = "embedded")]
        {
            // Lua hooks and native batches can reach here very frequently. Idle
            // polling and sleeps also report directly, so sparse activity does
            // not need to accumulate this many checks before a time-based report.
            if self.profiler.is_some() {
                self.profile_checks = self.profile_checks.wrapping_add(1);
                if self.profile_checks % 1024 == 0 { self.report_profile(false); }
            }
            self.window.check_stop()?;
            let state = self.mythroad.state.mr_state.get(&self.mem);
            if state == mythroad::MrRunState::Stop as u32 {
                return Err(ExecutionEnd::Exited);
            }
            if self.runtime_error.is_some() || state == mythroad::MrRunState::Error as u32 {
                return Err(ExecutionEnd::Failed);
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "embedded"))]
    fn stack_trace(&self) {
        eprintln!(
            "-1. {:#x} (PC)",
            self.cpu.pc_with_thumb_bit().addr_with_thumb_bit()
        );
        let mut lr = self.cpu.reg(cpu::Cpu::LR);
        eprintln!(" 0. {:#x} (LR)", lr);
        let mut i = 0;
        let mut frame_pointer: mem::ConstPtr<u8> = mem::Ptr::from_bits(self.cpu.reg(7));
        loop {
            let fp = frame_pointer.to_bits();
            if fp < mem::Memory::STACK_LOW_END || fp > mem::Memory::STACK_HIGH_END - 8 {
                eprintln!("Next FP ({frame_pointer:?}) is outside the stack.");
                break;
            }
            lr = self.mem.read((frame_pointer + 4).cast());
            frame_pointer = self.mem.read(frame_pointer.cast());
            eprintln!("{:2}. {:#x}", i, lr);
            i += 1;
        }
    }

    /// Run the emulator.
    #[cfg(not(feature = "embedded"))]
    pub fn run(mut self) {
        let entry = format!("%{}", self.initial_pack_filename);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let start_file = match self.options.runtime_mode {
                options::RuntimeMode::Full => mrp::MR_START_FILE_NAME,
                options::RuntimeMode::Mini => mrp::START_FILE_NAME,
            };

            let result = dsm::mr_start_dsm(&mut self, start_file, Some(&entry));
            result == Ok(mythroad::MrResult::Success as i32)
        }));

        match res {
            Ok(true) => {
                let _ = self.run_event_loop();
            }
            Ok(false) => {
                log!("Mythroad: DSM startup failed");
            }
            Err(e) => {
                eprintln!("Register state immediately after panic:");
                self.cpu.dump_regs();
                eprintln!("Attempting to produce stack trace:");
                self.stack_trace();
                std::panic::resume_unwind(e);
            }
        }
    }

    pub fn run_call(&mut self) -> CallResult<()> {
        // Diagnostic watchdog: a guest that never returns to the host (for example a
        // launcher that blocks inside a timer callback waiting for a key that the
        // single-threaded host loop can no longer poll) shows up as one host->guest
        // entry that outlives every other. Recording it makes that case obvious in a
        // hardware log instead of looking like a mysterious 6 MIPS spin.
        let started = std::time::Instant::now();
        self.run_depth += 1;
        if self.run_depth == 1 {
            self.call_started = Some(started);
            self.stall_logged = false;
        }
        let result = self.run_inner(false);
        self.run_depth -= 1;
        if self.run_depth == 0 {
            self.call_started = None;
            self.stall_logged = false;
        }
        let elapsed = started.elapsed();
        if elapsed >= std::time::Duration::from_millis(1000) {
            log!(
                "Warning: a single host->guest call ran for {} ms without returning to the host",
                elapsed.as_millis(),
            );
        }
        result
    }

    #[cfg(not(target_os = "emscripten"))]
    fn run_event_loop(&mut self) -> CallResult<()> {
        loop {
            self.event_loop_tick()?;

            let mr_state = self.mythroad.state.mr_state.get(&self.mem);
            if mr_state == mythroad::MrRunState::Stop as u32 {
                return Ok(());
            }

            let sleep_duration = self.event_loop_sleep_duration();
            if !sleep_duration.is_zero() {
                #[cfg(feature = "embedded")]
                {
                    if let Some(event) = self.window.wait_event(sleep_duration) {
                        self.window.push_event(event);
                    }
                }
                #[cfg(not(feature = "embedded"))]
                self.thread_sleep(sleep_duration);
            }
        }
    }

    #[cfg(target_os = "emscripten")]
    fn run_event_loop(self) {
        let env = Box::into_raw(Box::new(self));
        unsafe {
            emscripten_set_main_loop_arg(Self::web_loop, env.cast(), 0, true);
            drop(Box::from_raw(env));
        }
    }

    #[cfg(target_os = "emscripten")]
    extern "C" fn web_loop(arg: *mut std::ffi::c_void) {
        let env = unsafe { &mut *arg.cast::<Environment>() };
        let _ = env.event_loop_tick();
    }

    fn event_loop_tick(&mut self) -> CallResult<()> {
        #[cfg(feature = "embedded")]
        self.report_profile(false);
        self.window.poll_for_events(self.mythroad.editbox.is_some());

        self.check_execution()?;
        self.dispatch_pending_events()?;
        mythroad::network::poll_dns_callbacks(self)?;

        if self.mythroad.editbox.is_some() {
            self.refresh_editbox_if_needed();
        }

        dsm::mr_timer(self)?;
        Ok(())
    }

    /// Timers and input share mutable guest state and must not interrupt each
    /// other. Keep collecting host events, but deliver them after this callback
    /// returns. Restore the previous guard on errors and nested host entries too.
    pub(crate) fn call_with_deferred_events<T>(
        &mut self,
        call: impl FnOnce(&mut Self) -> CallResult<T>,
    ) -> CallResult<T> {
        let previous = self.dispatching_events;
        self.dispatching_events = true;
        let result = call(self);
        self.dispatching_events = previous;
        result
    }

    /// Deliver queued input in FIFO order without reentering an active guest
    /// event/timer callback. Other blocked host entries retain bounded pumping.
    fn dispatch_pending_events(&mut self) -> CallResult<()> {
        if self.dispatching_events {
            return Ok(());
        }
        self.dispatching_events = true;
        let result = self.dispatch_pending_events_inner();
        self.dispatching_events = false;
        result
    }

    fn dispatch_key_event(&mut self, code: i32, key: crate::window_types::MrKey) -> CallResult<()> {
        let trace = self.transition_trace.take_key_event().map(|seq| (seq, Instant::now()));
        if let Some((seq, _)) = trace {
            log!("GYMLS input begin: seq={seq} code={code} key={} wall_ms={} timer_state={} interval={}",
                key as i32, self.startup_time.elapsed().as_millis(),
                self.mythroad.state.mr_timer_state.get(&self.mem), self.mythroad.state.mr_timer_interval);
        }
        let result = dsm::mr_event(self, code, key as i32, 0);
        if let Some((seq, started)) = trace {
            log!("GYMLS input end: seq={seq} code={code} key={} result={result:?} wall_us={}", key as i32, started.elapsed().as_micros());
        }
        result.map(|_| ())
    }

    fn next_pending_event(&mut self) -> Option<Event> {
        self.deferred_event
            .take()
            .or_else(|| self.window.pop_event())
    }

    fn has_pending_events(&self) -> bool {
        self.deferred_event.is_some() || self.window.has_pending_events()
    }

    fn dispatch_pending_events_inner(&mut self) -> CallResult<()> {
        let mut pressed_keys_this_tick: u32 = 0;
        while let Some(event) = self.next_pending_event() {
            self.check_execution()?;
            match event {
                Event::Quit => panic!("User requested quit, exiting..."),
                Event::AppWillEnterBackground => {
                    let previous = self.mythroad.state.mr_state.get(&self.mem);
                    dsm::mr_pause_app(self)?;
                    let now_paused = self.mythroad.state.mr_state.get(&self.mem) == mythroad::MrRunState::Pause as u32;
                    let timer_runs_while_paused =
                        self.mythroad.state.mr_timer_run_without_pause.get(&self.mem) != 0;
                    if now_paused && !timer_runs_while_paused {
                        let _ = self.current_time_nanos();
                        self.vm_clock_paused.set(true);
                    }
                    #[cfg(feature = "embedded")]
                    if previous != mythroad::MrRunState::Pause as u32 && now_paused {
                        self.window.on_paused(true);
                    }
                    continue;
                }
                Event::AppDidEnterForeground => {
                    if self.vm_clock_paused.replace(false) {
                        self.last_speed_check.set(Instant::now());
                    }
                    let previous = self.mythroad.state.mr_state.get(&self.mem);
                    dsm::mr_resume_app(self)?;
                    #[cfg(feature = "embedded")]
                    if previous == mythroad::MrRunState::Pause as u32
                        && self.mythroad.state.mr_state.get(&self.mem) == mythroad::MrRunState::Run as u32 {
                        self.window.on_paused(false);
                    }
                    continue;
                }
                Event::Custom { code, param0, param1 } => {
                    dsm::mr_event(self, code, param0, param1)?;
                    continue;
                }
                _ => {}
            }

            if self.mythroad.editbox.is_some() {
                let result = self.handle_editbox_event(&event);
                match result {
                    editbox::EditResult::Ok => {
                        self.window.stop_text_input();
                        #[cfg(feature = "embedded")]
                        self.window.notify_text_input_stopped();
                        dsm::mr_event(self, dsm::MR_DIALOG_EVENT, dsm::MR_DIALOG_KEY_OK, 0)?;
                    }
                    editbox::EditResult::Cancel => {
                        self.window.stop_text_input();
                        #[cfg(feature = "embedded")]
                        self.window.notify_text_input_stopped();
                        dsm::mr_event(self, dsm::MR_DIALOG_EVENT, dsm::MR_DIALOG_KEY_CANCEL, 0)?;
                    }
                    editbox::EditResult::None => {}
                }
                continue;
            }

            match event {
                Event::Quit
                | Event::AppWillEnterBackground
                | Event::AppDidEnterForeground
                | Event::Custom { .. } => {
                    unreachable!()
                }
                Event::KeyDown(key) => {
                    if let Some(bit) = 1u32.checked_shl(key as u32) {
                        pressed_keys_this_tick |= bit;
                    }
                    self.dispatch_key_event(dsm::MR_KEY_PRESS, key)?;
                }
                Event::KeyUp(key) => {
                    let pressed_this_tick = 1u32
                        .checked_shl(key as u32)
                        .is_some_and(|bit| (pressed_keys_this_tick & bit) != 0);
                    if pressed_this_tick {
                        // Keep KeyUp for the next tick so an immediately following
                        // mr_timer frame observes KeyDown as held instead of 0ms collapse.
                        self.deferred_event = Some(Event::KeyUp(key));
                        break;
                    }
                    self.dispatch_key_event(dsm::MR_KEY_RELEASE, key)?;
                }
                Event::MouseDown((x, y)) => {
                    dsm::mr_event(self, dsm::MR_MOUSE_DOWN, x as i32, y as i32)?;
                }
                Event::MouseUp((x, y)) => {
                    dsm::mr_event(self, dsm::MR_MOUSE_UP, x as i32, y as i32)?;
                }
                Event::MouseMove((x, y)) => {
                    dsm::mr_event(self, dsm::MR_MOUSE_MOVE, x as i32, y as i32)?;
                }
                Event::TextKeyDown { .. } | Event::TextInput(_) | Event::TextEditing { .. } => {}
            }
        }

        Ok(())
    }

    /// While a host->guest entry has been in flight for a while, the top-level
    /// loop cannot dispatch input. Pump it from here at a bounded rate.
    fn pump_events_while_blocked(&mut self) -> CallResult<()> {
        const PUMP_AFTER: std::time::Duration = std::time::Duration::from_millis(120);
        const PUMP_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);
        if self.dispatching_events {
            return Ok(());
        }
        let Some(started) = self.call_started else { return Ok(()) };
        if !self.has_pending_events()
            || started.elapsed() < PUMP_AFTER
            || self.last_blocked_event_pump.elapsed() < PUMP_INTERVAL
        {
            return Ok(());
        }
        self.last_blocked_event_pump = Instant::now();
        // This is an asynchronous interruption, not a guest-initiated ABI call:
        // every register and flag may be live between two instructions. Ordinary
        // guest callbacks intentionally clobber r0-r3/r12 and NZCV, so preserve
        // the complete interrupted User context here, not in GuestFunction::call
        // (where doing so would erase legitimate r0/r1 return values).
        let registers: [u32; 16] = std::array::from_fn(|register| self.cpu.reg(register));
        let cpsr = self.cpu.cpsr();
        let result = self.dispatch_pending_events();
        // Restore on terminal errors too, without rolling back guest memory,
        // consumed events, counters or JIT invalidations, and propagate the error.
        for (register, value) in registers.into_iter().enumerate() {
            self.cpu.set_reg(register, value);
        }
        self.cpu.set_cpsr(cpsr);
        result
    }

    fn handle_editbox_event(&mut self, event: &Event) -> editbox::EditResult {
        let mut editbox = self.mythroad.editbox.take().unwrap();
        let result = editbox.handle_event(event, &self.window);
        mythroad::write_edit_text(self, editbox.text());
        if editbox.tick_needs_render().0 {
            self.render_editbox(&mut editbox);
        }
        self.mythroad.editbox = Some(editbox);
        result
    }

    fn refresh_editbox_if_needed(&mut self) {
        let mut editbox = self.mythroad.editbox.take().unwrap();
        let (needs_render, text_changed) = editbox.tick_needs_render();
        if text_changed {
            mythroad::write_edit_text(self, editbox.text());
        }
        if needs_render {
            self.render_editbox(&mut editbox);
        }
        self.mythroad.editbox = Some(editbox);
    }

    fn render_editbox(&mut self, editbox: &mut editbox::EditBox) {
        editbox.render(&mut self.mythroad.font, &self.fs);
        let (width, height) = editbox.size();
        self.window.refresh(editbox.frame(), width, height);
        let (x, y, cursor_width, cursor_height) = editbox.cursor_rect();
        self.window
            .set_text_input_rect(x, y, cursor_width, cursor_height);
    }

    pub fn speed_multiplier(&self) -> f32 {
        #[cfg(feature = "embedded")]
        {
            let s = self.window.host_speed_multiplier();
            if s > 0.05 { s } else { 1.0 }
        }
        #[cfg(not(feature = "embedded"))]
        1.0
    }

    pub(crate) fn current_time_nanos(&self) -> u128 {
        let now = Instant::now();
        let last = self.last_speed_check.get();
        let elapsed = now.saturating_duration_since(last);
        if !elapsed.is_zero() {
            self.last_speed_check.set(now);
            if !self.vm_clock_paused.get() {
                let raw_nanos = elapsed.as_nanos();
                let speed = self.speed_multiplier();
                let added_nanos = if (speed - 1.0).abs() <= 1e-6 {
                    raw_nanos
                } else {
                    (raw_nanos as f64 * (speed as f64)) as u128
                };
                self.virtual_time_nanos
                    .set(self.virtual_time_nanos.get().saturating_add(added_nanos));
            }
        }
        self.virtual_time_nanos.get()
    }

    pub fn current_time_millis(&self) -> u32 {
        (self.current_time_nanos() / 1_000_000) as u32
    }

    #[inline]
    pub(crate) fn sync_guest_time_nanos(&mut self) -> (u128, u32) {
        let nanos = self.current_time_nanos();
        let time_ms = (nanos / 1_000_000) as u32;
        self.syscall.sync_guest_time_slot(&mut self.mem, time_ms);
        (nanos, time_ms)
    }

    #[inline]
    pub(crate) fn sync_guest_time_millis(&mut self) -> u32 {
        self.sync_guest_time_nanos().1
    }

    #[cfg(test)]
    pub(crate) fn set_native_get_time_enabled(&mut self, enabled: bool) {
        self.sync_guest_time_millis();
        self.syscall.set_native_get_time(&mut self.mem, enabled);
    }

    pub fn configured_heap_len(&self) -> mem::GuestUSize {
        #[cfg(feature = "embedded")]
        if let Some(kb) = self.window.host_heap_size_kb() {
            return (kb as mem::GuestUSize).saturating_mul(1024).clamp(1024 * 1024, 16 * 1024 * 1024);
        }
        mythroad::MrHeap::MR_HEAP_LEN
    }

    #[cfg(not(target_os = "emscripten"))]
    fn event_loop_sleep_duration(&self) -> Duration {
        #[cfg(feature = "embedded")]
        const BASE_MAX_SLEEP: Duration = Duration::from_millis(50);
        #[cfg(not(feature = "embedded"))]
        const BASE_MAX_SLEEP: Duration = Duration::from_millis(1000 / 60);

        let mut max_sleep = if self
            .mythroad
            .editbox
            .as_ref()
            .is_some_and(editbox::EditBox::is_delete_repeating)
        {
            BASE_MAX_SLEEP.min(Duration::from_millis(16))
        } else {
            BASE_MAX_SLEEP
        };
        if self.mythroad.state.network.has_in_flight_network() {
            max_sleep = max_sleep.min(Duration::from_millis(8));
        }

        if self.has_pending_events() || self.mythroad.state.network.has_pending_network_events() {
            return Duration::ZERO;
        }

        if self.mythroad.state.mr_timer_state.get(&self.mem)
            != mythroad::MrTimerState::Running as u32
        {
            return max_sleep;
        }

        let speed = self.speed_multiplier().clamp(0.1, 10.0);
        if let Some(remaining_virtual_ns) = self.mythroad.state.timer_remaining_nanos(self) {
            if remaining_virtual_ns == 0 {
                return Duration::ZERO;
            }
            let remaining_real_ns = if (speed - 1.0).abs() <= 1e-6 {
                remaining_virtual_ns
            } else {
                ((remaining_virtual_ns as f64) / (speed as f64)).ceil() as u128
            };
            let remaining = Duration::from_nanos(remaining_real_ns.min(u64::MAX as u128) as u64);
            return remaining.min(max_sleep);
        }

        let elapsed = dsm::mr_get_time(self).wrapping_sub(self.mythroad.state.mr_timer_start_time);
        if elapsed >= self.mythroad.state.mr_timer_interval {
            return Duration::ZERO;
        }

        let remaining_virtual_ms = self.mythroad.state.mr_timer_interval - elapsed;
        let remaining_real_ms = ((remaining_virtual_ms as f32) / speed).ceil() as u64;
        let remaining = Duration::from_millis(remaining_real_ms);
        remaining.min(max_sleep)
    }

    pub fn sleep(&mut self, duration: Duration) -> CallResult<()> {
        #[cfg(not(feature = "embedded"))]
        std::thread::sleep(duration);
        #[cfg(feature = "embedded")]
        {
            let start = Instant::now();
            loop {
                self.check_execution()?;
                let remaining = duration.saturating_sub(start.elapsed());
                if remaining.is_zero() { break; }
                self.thread_sleep(remaining.min(Duration::from_millis(16)));
            }
        }
        self.sync_guest_time_millis();
        Ok(())
    }

    fn run_inner(&mut self, root: bool) -> CallResult<()> {
        loop {
            self.window.poll_for_events(self.mythroad.editbox.is_some());
            self.pump_events_while_blocked()?;
            self.sync_guest_time_millis();
            let remaining_to_progress = self.next_cpu_progress.saturating_sub(self.total_instructions);
            let mut ticks = CPU_BATCH_TICKS.min(remaining_to_progress.max(1));
            // Native JIT bursts stop chaining when `ticks_remaining < 64` (`MAX_BLOCK_INSTRUCTIONS`).
            // On batches not approaching a `CPU_PROGRESS_INTERVAL` boundary, yield back to refill
            // a full 64,000-tick batch as soon as `ticks <= 63` instead of draining the 1..=63 tail
            // one instruction at a time through `fallback_budget` interpretation.
            let min_tail = if remaining_to_progress > CPU_BATCH_TICKS { 63 } else { 0 };
            let mut host_calls_since_poll = 0;

            while ticks > min_tail {
                self.check_execution()?;
                if host_calls_since_poll >= HOST_SVC_POLL_INTERVAL {
                    // Includes the fast SVC paths below. Poll the Host first:
                    // the Window can be empty while its channel has input.
                    self.window.poll_for_events(self.mythroad.editbox.is_some());
                    self.pump_events_while_blocked()?;
                    host_calls_since_poll = 0;
                }
                let ticks_before = ticks;
                #[cfg(feature = "embedded")]
                self.profile_mode(crate::runtime_profile::Mode::Guest);
                let state = self.cpu.run_batch(&mut self.mem, &mut ticks, min_tail);
                #[cfg(feature = "embedded")]
                self.profile_mode(crate::runtime_profile::Mode::Host);
                // Account before syscall dispatch: handlers can re-enter run_call,
                // and their guest work must not be included in this delta again.
                self.total_instructions += ticks_before - ticks;
                self.total_svc += u64::from(matches!(state, cpu::CpuState::Svc(_)));
                #[cfg(feature = "embedded")]
                if let Some(profiler) = self.profiler.as_mut() {
                    if let Some(sample) = profiler.sample_at_boundary(self.total_instructions, self.total_svc) {
                        self.window.on_runtime_profile(sample);
                    }
                }
                if self.total_instructions >= self.next_cpu_progress {
                    self.next_cpu_progress = self.total_instructions + CPU_PROGRESS_INTERVAL;
                    if !self.stall_logged
                        && self.call_started.is_some_and(|s| s.elapsed() >= Duration::from_secs(5))
                    {
                        self.stall_logged = true;
                        let pc = self.cpu.reg(cpu::Cpu::PC);
                        let cpsr = self.cpu.cpsr();
                        let thumb = (cpsr & cpu::Cpu::CPSR_THUMB) != 0;
                        let inst = if thumb && pc <= mem::LINEAR_MEMORY_SIZE - 2 {
                            u32::from(self.mem.read::<u16, false>(mem::ConstPtr::from_bits(pc & !1)))
                        } else if !thumb && pc <= mem::LINEAR_MEMORY_SIZE - 4 {
                            self.mem.read::<u32, false>(mem::ConstPtr::from_bits(pc & !3))
                        } else {
                            0
                        };
                        log!(
                            "Stall watchdog: single host->guest call >5s pc={:#x} thumb={} inst={:#010x} lr={:#x} sp={:#x} cpsr={:#x} r0={:#x} r1={:#x} r2={:#x} r3={:#x}",
                            pc,
                            thumb,
                            inst,
                            self.cpu.reg(cpu::Cpu::LR),
                            self.cpu.reg(cpu::Cpu::SP),
                            cpsr,
                            self.cpu.reg(0),
                            self.cpu.reg(1),
                            self.cpu.reg(2),
                            self.cpu.reg(3),
                        );
                    }
                    #[cfg(feature = "embedded")]
                    self.window.on_cpu_progress(self.total_instructions, self.total_svc);
                    #[cfg(feature = "embedded")]
                    if self.window.jit_enabled() {
                        self.window.on_jit_report(&self.cpu.jit_report(), false);
                    }
                    #[cfg(feature = "embedded")]
                    self.emit_svc_hotspots(false);
                }
                match state {
                    cpu::CpuState::Normal => break,
                    cpu::CpuState::Svc(svc) => {
                        #[cfg(feature = "embedded")]
                        {
                            self.cpu.record_svc(svc);
                            if let Some(slot) = self.svc_counts.get_mut(svc as usize) {
                                *slot += 1;
                            }
                        }
                        // the program counter is pointing at the
                        // instruction after the SVC, but we want the
                        // address of the SVC itself
                        let instruction_size = if self.cpu.cpsr() & cpu::Cpu::CPSR_THUMB != 0 {
                            2
                        } else {
                            4
                        };
                        let svc_pc = self.cpu.reg(cpu::Cpu::PC).wrapping_sub(instruction_size);
                        if svc == syscall::Syscall::SVC_RETURN_TO_HOST {
                            let expected = self
                                .syscall
                                .return_to_host_routine()
                                .addr_without_thumb_bit();
                            if root || svc_pc != expected {
                                log!(
                                    "Unexpected SVC_RETURN_TO_HOST at {svc_pc:#x} (expected {expected:#x}, root={root})"
                                );
                                return Err(ExecutionEnd::Failed);
                            }
                            return Ok(());
                        }
                        host_calls_since_poll += 1;

                        // Helper for fast-path SVCs: execute the trailing stub `BX LR` directly
                        // in Rust instead of re-entering `cpu.run()` in ARM mode for 1 instruction.
                        let fast_svc_ret = |env: &mut Environment, svc_pc: u32, ticks: &mut u64| {
                            if !env.cpu.is_sampling()
                                && svc_pc.checked_add(4).is_some_and(|a| a <= crate::mem::LINEAR_MEMORY_SIZE - 4)
                                && env.mem.read::<u32, false>(mem::ConstPtr::from_bits(svc_pc + 4)) == 0xe12f_ff1e
                            {
                                let lr = env.cpu.reg(cpu::Cpu::LR);
                                env.cpu.branch(crate::abi::GuestFunction::from_addr_with_thumb_bit(lr));
                                *ticks = ticks.saturating_sub(1);
                            }
                        };

                        if svc == self.syscall.svc_get_time {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let time = self.sync_guest_time_millis();
                            self.cpu.set_reg(0, time);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_draw_point {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let x = self.cpu.reg(0) as i16;
                            let y = self.cpu.reg(1) as i16;
                            let native_color = self.cpu.reg(2) as u16;
                            mythroad::graphics::draw_point(self, x, y, native_color);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_memcpy || svc == self.syscall.svc_memmove {
                            let dst = self.cpu.reg(0);
                            let src = self.cpu.reg(1);
                            let n = self.cpu.reg(2);
                            let valid_range = |base: u32| {
                                base.checked_add(n)
                                    .is_some_and(|end| end <= crate::mem::LINEAR_MEMORY_SIZE)
                            };
                            if valid_range(dst) && valid_range(src) {
                                #[cfg(feature = "embedded")]
                                self.profile_svc(true);
                                self.mem.memmove(
                                    mem::MutPtr::from_bits(dst),
                                    mem::ConstPtr::from_bits(src),
                                    n,
                                );
                                self.cpu.notify_memory_write(&mut self.mem, dst, n);
                                self.cpu.set_reg(0, dst);
                                #[cfg(feature = "embedded")]
                                self.profile_svc(false);
                                fast_svc_ret(self, svc_pc, &mut ticks);
                                continue;
                            }
                        }

                        if svc == self.syscall.svc_memset {
                            let dst = self.cpu.reg(0);
                            let ch = self.cpu.reg(1) as u8;
                            let n = self.cpu.reg(2);
                            if dst
                                .checked_add(n)
                                .is_some_and(|end| end <= crate::mem::LINEAR_MEMORY_SIZE)
                            {
                                #[cfg(feature = "embedded")]
                                self.profile_svc(true);
                                self.mem
                                    .bytes_at_mut(mem::MutPtr::from_bits(dst), n)
                                    .fill(ch);
                                self.cpu.notify_memory_write(&mut self.mem, dst, n);
                                self.cpu.set_reg(0, dst);
                                #[cfg(feature = "embedded")]
                                self.profile_svc(false);
                                fast_svc_ret(self, svc_pc, &mut ticks);
                                continue;
                            }
                        }

                        if svc == self.syscall.svc_div {
                            let a = self.cpu.reg(0) as i32;
                            let b = self.cpu.reg(1) as i32;
                            if b != 0 && !(a == i32::MIN && b == -1) {
                                #[cfg(feature = "embedded")]
                                self.profile_svc(true);
                                self.cpu.set_reg(0, (a / b) as u32);
                                #[cfg(feature = "embedded")]
                                self.profile_svc(false);
                                fast_svc_ret(self, svc_pc, &mut ticks);
                                continue;
                            }
                        }

                        if svc == self.syscall.svc_mod {
                            let a = self.cpu.reg(0) as i32;
                            let b = self.cpu.reg(1) as i32;
                            if b != 0 && !(a == i32::MIN && b == -1) {
                                #[cfg(feature = "embedded")]
                                self.profile_svc(true);
                                self.cpu.set_reg(0, (a % b) as u32);
                                #[cfg(feature = "embedded")]
                                self.profile_svc(false);
                                fast_svc_ret(self, svc_pc, &mut ticks);
                                continue;
                            }
                        }

                        if svc == self.syscall.svc_rand {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let val = crate::libc::stdlib::rand(self) as u32;
                            self.cpu.set_reg(0, val);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_strlen {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let s = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                            let len = crate::libc::string::strlen(self, s);
                            self.cpu.set_reg(0, len);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_strcmp {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let s1 = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                            let s2 = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(1));
                            let res = crate::libc::string::strcmp(self, s1, s2);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_strncmp {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let s1 = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                            let s2 = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(1));
                            let n = self.cpu.reg(2);
                            let res = crate::libc::string::strncmp(self, s1, s2, n);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_strcpy {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let dst = mem::MutPtr::<u8>::from_bits(self.cpu.reg(0));
                            let src = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(1));
                            let res = crate::libc::string::strcpy(self, dst, src);
                            self.cpu.set_reg(0, res.to_bits());
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_strncpy {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let dst = mem::MutPtr::<u8>::from_bits(self.cpu.reg(0));
                            let src = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(1));
                            let n = self.cpu.reg(2);
                            let res = crate::libc::string::strncpy(self, dst, src, n);
                            if n > 0 && dst.to_bits() < crate::mem::LINEAR_MEMORY_SIZE {
                                let notify_len = n.min(crate::mem::LINEAR_MEMORY_SIZE - dst.to_bits());
                                self.cpu.notify_memory_write(&mut self.mem, dst.to_bits(), notify_len);
                            }
                            self.cpu.set_reg(0, res.to_bits());
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_memcmp {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let s1 = mem::ConstVoidPtr::from_bits(self.cpu.reg(0));
                            let s2 = mem::ConstVoidPtr::from_bits(self.cpu.reg(1));
                            let n = self.cpu.reg(2);
                            let res = crate::libc::string::memcmp(self, s1, s2, n);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_malloc {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let len = self.cpu.reg(0);
                            let ptr = mythroad::mr_malloc(self, len);
                            self.cpu.set_reg(0, ptr.to_bits());
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_free {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let p = mem::MutVoidPtr::from_bits(self.cpu.reg(0));
                            let len = self.cpu.reg(1);
                            mythroad::mr_free(self, p, len);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_get_screen_info {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let info = mem::MutPtr::<u32>::from_bits(self.cpu.reg(0));
                            let res = mythroad::graphics::mr_get_screen_info(self, info);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_draw_bitmap {
                            let sp = self.cpu.reg(cpu::Cpu::SP);
                            if sp
                                .checked_add(24)
                                .is_some_and(|end| end <= crate::mem::LINEAR_MEMORY_SIZE)
                            {
                                #[cfg(feature = "embedded")]
                                self.profile_svc(true);
                                let p = mem::MutPtr::<u16>::from_bits(self.cpu.reg(0));
                                let x = self.cpu.reg(1) as i16;
                                let y = self.cpu.reg(2) as i16;
                                let w = self.cpu.reg(3) as u16;
                                let stack_bytes =
                                    self.mem.bytes_at(mem::ConstPtr::from_bits(sp), 24);
                                let h = u16::from_le_bytes([stack_bytes[0], stack_bytes[1]]);
                                let rop = u16::from_le_bytes([stack_bytes[4], stack_bytes[5]]);
                                let transcolor =
                                    u16::from_le_bytes([stack_bytes[8], stack_bytes[9]]);
                                let sx = i16::from_le_bytes([stack_bytes[12], stack_bytes[13]]);
                                let sy = i16::from_le_bytes([stack_bytes[16], stack_bytes[17]]);
                                let mw = i16::from_le_bytes([stack_bytes[20], stack_bytes[21]]);
                                mythroad::graphics::draw_bitmap(
                                    self, p, x, y, w, h, rop, transcolor, sx, sy, mw,
                                );
                                #[cfg(feature = "embedded")]
                                self.profile_svc(false);
                                fast_svc_ret(self, svc_pc, &mut ticks);
                                continue;
                            }
                        }

                        if svc == self.syscall.svc_plat_draw_char {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let ch = self.cpu.reg(0) as u16;
                            let x = self.cpu.reg(1) as i32;
                            let y = self.cpu.reg(2) as i32;
                            let color = self.cpu.reg(3);
                            mythroad::graphics::mr_plat_draw_char(self, ch, x, y, color);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_draw_rect {
                            let sp = self.cpu.reg(cpu::Cpu::SP);
                            if sp
                                .checked_add(12)
                                .is_some_and(|end| end <= crate::mem::LINEAR_MEMORY_SIZE)
                            {
                                #[cfg(feature = "embedded")]
                                self.profile_svc(true);
                                let x = self.cpu.reg(0) as i32;
                                let y = self.cpu.reg(1) as i32;
                                let w = self.cpu.reg(2) as i32;
                                let h = self.cpu.reg(3) as i32;
                                let sb = self.mem.bytes_at(mem::ConstPtr::from_bits(sp), 12);
                                mythroad::graphics::draw_rect(
                                    self, x, y, w, h, sb[0], sb[4], sb[8],
                                );
                                #[cfg(feature = "embedded")]
                                self.profile_svc(false);
                                fast_svc_ret(self, svc_pc, &mut ticks);
                                continue;
                            }
                        }

                        if svc == self.syscall.svc_get_char_bitmap {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let ch = self.cpu.reg(0) as u16;
                            let font_size = self.cpu.reg(1) as u16;
                            let width = mem::MutPtr::<i32>::from_bits(self.cpu.reg(2));
                            let height = mem::MutPtr::<i32>::from_bits(self.cpu.reg(3));
                            let ptr = mythroad::graphics::mr_get_char_bitmap(
                                self, ch, font_size, width, height,
                            );
                            self.cpu.set_reg(0, ptr.to_bits());
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_open {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let filename = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                            let mode = self.cpu.reg(1);
                            let res = dsm::mr_open(self, filename, mode);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_close {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let handle = self.cpu.reg(0);
                            let res = dsm::mr_close(self, handle);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_read {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let handle = self.cpu.reg(0);
                            let buffer = mem::MutVoidPtr::from_bits(self.cpu.reg(1));
                            let len = self.cpu.reg(2);
                            let res = dsm::mr_read(self, handle, buffer, len);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_seek {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let handle = self.cpu.reg(0);
                            let pos = self.cpu.reg(1) as i32;
                            let method = self.cpu.reg(2) as i32;
                            let res = dsm::mr_seek(self, handle, pos, method);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_info {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let filename = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                            let res = dsm::mr_info(self, filename);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_get_len {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let filename = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                            let res = dsm::mr_get_len(self, filename);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_find_start {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let name = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                            let buffer = mem::MutPtr::<u8>::from_bits(self.cpu.reg(1));
                            let len = self.cpu.reg(2);
                            let res = dsm::mr_find_start(self, name, buffer, len);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_find_get_next {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let search_handle = self.cpu.reg(0) as i32;
                            let buffer = mem::MutPtr::<u8>::from_bits(self.cpu.reg(1));
                            let len = self.cpu.reg(2);
                            let res = dsm::mr_find_get_next(self, search_handle, buffer, len);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_find_stop {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let search_handle = self.cpu.reg(0) as i32;
                            let res = dsm::mr_find_stop(self, search_handle);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_atoi {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let s = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                            let res = crate::libc::stdlib::atoi(self, s);
                            self.cpu.set_reg(0, res as u32);
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_c2u {
                            #[cfg(feature = "embedded")]
                            self.profile_svc(true);
                            let cp = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                            let err = mem::MutPtr::<i32>::from_bits(self.cpu.reg(1));
                            let size = mem::MutPtr::<i32>::from_bits(self.cpu.reg(2));
                            let res = crate::encoding::mr_c2u(self, cp, err, size);
                            self.cpu.set_reg(0, res.to_bits());
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            fast_svc_ret(self, svc_pc, &mut ticks);
                            continue;
                        }

                        if svc == self.syscall.svc_draw_text {
                            let sp = self.cpu.reg(cpu::Cpu::SP);
                            if sp
                                .checked_add(16)
                                .is_some_and(|end| end <= crate::mem::LINEAR_MEMORY_SIZE)
                            {
                                #[cfg(feature = "embedded")]
                                self.profile_svc(true);
                                let pc_text = mem::ConstPtr::<u8>::from_bits(self.cpu.reg(0));
                                let x = self.cpu.reg(1) as i32;
                                let y = self.cpu.reg(2) as i32;
                                let r = self.cpu.reg(3) as u8;
                                let sb = self.mem.bytes_at(mem::ConstPtr::from_bits(sp), 16);
                                let g = sb[0];
                                let b = sb[4];
                                let is_unicode =
                                    u32::from_le_bytes([sb[8], sb[9], sb[10], sb[11]]);
                                let font = u16::from_le_bytes([sb[12], sb[13]]);
                                let res = mythroad::graphics::draw_text(
                                    self, pc_text, x, y, r, g, b, is_unicode, font,
                                );
                                self.cpu.set_reg(0, res as u32);
                                #[cfg(feature = "embedded")]
                                self.profile_svc(false);
                                fast_svc_ret(self, svc_pc, &mut ticks);
                                continue;
                            }
                        }

                        #[cfg(feature = "embedded")]
                        self.profile_svc(true);
                        let Some(f) = self.syscall.get_svc_handler(&mut self.mem, svc_pc, svc) else {
                            let lr = self.cpu.reg(cpu::Cpu::LR);
                            let sp = self.cpu.reg(cpu::Cpu::SP);
                            let cpsr = self.cpu.cpsr();
                            let r0 = self.cpu.reg(0);
                            let r1 = self.cpu.reg(1);
                            let r2 = self.cpu.reg(2);
                            let r3 = self.cpu.reg(3);
                            log!(
                                "skymrp: Warning: Unhandled SVC #{} ({:#x}) at {:#x} (lr={:#x} sp={:#x} cpsr={:#x} r0={:#x} r1={:#x} r2={:#x} r3={:#x})",
                                svc, svc, svc_pc, lr, sp, cpsr, r0, r1, r2, r3
                            );
                            #[cfg(feature = "embedded")]
                            self.profile_svc(false);
                            return Err(ExecutionEnd::Failed);
                        };
                        let result = f.call_from_guest(self);
                        #[cfg(feature = "embedded")]
                        self.profile_svc(false);
                        result?;
                        self.sync_guest_time_millis();
                        // Universal fast return for all Mythroad C-table SVCs:
                        // skip the ARM stub's trailing `BX LR` directly in Rust
                        // whenever the handler left PC at `svc_pc + 4` in ARM mode,
                        // eliminating 1-insn ARM fallback_short + interpreter step.
                        if self.cpu.reg(cpu::Cpu::PC) == svc_pc.wrapping_add(4)
                            && (self.cpu.cpsr() & cpu::Cpu::CPSR_THUMB) == 0
                        {
                            fast_svc_ret(self, svc_pc, &mut ticks);
                        }
                    }
                    cpu::CpuState::UndefinedInstruction(pc) => {
                        let state = self.mythroad.state.mr_state.get(&self.mem);
                        if state == mythroad::MrRunState::Stop as u32 || pc <= 0x10 {
                            return Err(ExecutionEnd::Exited);
                        } else {
                            return Err(ExecutionEnd::Failed);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(all(test, feature = "embedded"))]
mod event_pacing_tests {
    use super::*;
    use crate::{abi::GuestFunction, hosted::Host, mem::MutPtr, MrKey};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct NoopHost;
    impl Host for NoopHost {
        fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
        fn poll_event(&mut self) -> Option<Event> {
            None
        }
    }

    fn make_env() -> Environment {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../.work-data/tmp/skymrp-event-pacing-tests");
        let dir = root.join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut package = b"MRPG".to_vec();
        package.extend_from_slice(&232u32.to_le_bytes());
        package.resize(240, 0);
        package[8..12].copy_from_slice(&240u32.to_le_bytes());
        let path = dir.join("pacing.mrp");
        std::fs::write(&path, package).unwrap();
        let options = options::Options::default();
        let window = window::Window::hosted(Box::new(NoopHost), &options);
        let mut env = Environment::with_window(path, options, window).unwrap();
        env.mythroad
            .state
            .mr_state
            .set(&mut env.mem, mythroad::MrRunState::Run as u32);
        env
    }

    fn install_code(env: &mut Environment, words: &[u32]) -> GuestFunction {
        let ptr: MutPtr<u32> = env.mem.alloc((words.len() * 4) as u32).cast();
        for (i, w) in words.iter().enumerate() {
            env.mem.write(ptr + i as u32, *w);
        }
        GuestFunction::from_addr_with_thumb_bit(ptr.to_bits())
    }

    #[test]
    fn queued_keydown_and_keyup_of_same_key_gives_timer_one_tick_before_keyup() {
        let mut env = make_env();
        let held_slot: MutPtr<u32> = env.mem.alloc(4).cast();
        let press_count: MutPtr<u32> = env.mem.alloc(4).cast();
        let release_count: MutPtr<u32> = env.mem.alloc(4).cast();
        let timer_saw_held: MutPtr<u32> = env.mem.alloc(4).cast();
        let timer_count: MutPtr<u32> = env.mem.alloc(4).cast();
        for slot in [held_slot, press_count, release_count, timer_saw_held, timer_count] {
            env.mem.write(slot, 0);
        }

        env.mythroad.state.mr_event_function = install_code(
            &mut env,
            &[
                0xe3500000, // CMP r0, #0 (MR_KEY_PRESS)
                0x1a000007, // BNE word 10
                0xe59f3044, // LDR r3, [pc, #68] -> held_slot
                0xe3a02001, // MOV r2, #1
                0xe5832000, // STR r2, [r3]
                0xe59f303c, // LDR r3, [pc, #60] -> press_count
                0xe5932000, // LDR r2, [r3]
                0xe2822001, // ADD r2, r2, #1
                0xe5832000, // STR r2, [r3]
                0xea000008, // B word 19 (done)
                0xe3500001, // CMP r0, #1 (MR_KEY_RELEASE)
                0x1a000006, // BNE word 19 (done)
                0xe59f301c, // LDR r3, [pc, #28] -> held_slot
                0xe3a02000, // MOV r2, #0
                0xe5832000, // STR r2, [r3]
                0xe59f3018, // LDR r3, [pc, #24] -> release_count
                0xe5932000, // LDR r2, [r3]
                0xe2822001, // ADD r2, r2, #1
                0xe5832000, // STR r2, [r3]
                0xe3a00000, // MOV r0, #0
                0xe12fff1e, // BX lr
                held_slot.to_bits(),
                press_count.to_bits(),
                release_count.to_bits(),
            ],
        );
        env.mythroad.state.mr_timer_function = install_code(
            &mut env,
            &[
                0xe59f3020, // LDR r3, [pc, #32] -> held_slot
                0xe5932000, // LDR r2, [r3]
                0xe59f301c, // LDR r3, [pc, #28] -> timer_saw_held
                0xe5832000, // STR r2, [r3]
                0xe59f3018, // LDR r3, [pc, #24] -> timer_count
                0xe5932000, // LDR r2, [r3]
                0xe2822001, // ADD r2, r2, #1
                0xe5832000, // STR r2, [r3]
                0xe3a00000, // MOV r0, #0
                0xe12fff1e, // BX lr
                held_slot.to_bits(),
                timer_saw_held.to_bits(),
                timer_count.to_bits(),
            ],
        );

        // Arm an overdue timer and queue a collapsed tap [KeyDown(Select), KeyUp(Select)].
        env.mythroad.state.mr_timer_start_time = env.current_time_millis().wrapping_sub(100);
        env.mythroad.state.mr_timer_interval = 33;
        env.mythroad
            .state
            .mr_timer_state
            .set(&mut env.mem, mythroad::MrTimerState::Running as u32);
        env.window.push_event(Event::KeyDown(MrKey::Select));
        env.window.push_event(Event::KeyUp(MrKey::Select));

        // Tick 1: KeyDown dispatched, KeyUp deferred, mr_timer observes KeyDown as held!
        env.event_loop_tick().unwrap();
        assert_eq!(env.mem.read(press_count), 1);
        assert_eq!(env.mem.read(release_count), 0);
        assert_eq!(env.mem.read(timer_count), 1);
        assert_eq!(env.mem.read(timer_saw_held), 1);
        assert_eq!(env.mem.read(held_slot), 1);
        assert_eq!(env.event_loop_sleep_duration(), Duration::ZERO);

        // Tick 2: deferred KeyUp dispatched immediately without stranding.
        env.event_loop_tick().unwrap();
        assert_eq!(env.mem.read(press_count), 1);
        assert_eq!(env.mem.read(release_count), 1);
        assert_eq!(env.mem.read(held_slot), 0);
        assert!(!env.has_pending_events());

        // Different keys pressed together are NOT delayed.
        env.window.push_event(Event::KeyDown(MrKey::Up));
        env.window.push_event(Event::KeyDown(MrKey::Select));
        env.event_loop_tick().unwrap();
        assert_eq!(env.mem.read(press_count), 3);
        assert!(!env.has_pending_events());
    }

    #[test]
    fn v19_fast_svc_atoi_c2u_and_draw_text_execute_end_to_end() {
        use crate::abi::CallFromHost;

        let mut env = make_env();
        let _ = env.mythroad.state.heap.create(&mut env.mem).unwrap();

        let table = env.syscall.function_table_ptr();
        // MR_C_FUNCTION_TABLE indices: 18 = mr_atoi, 123 = draw_text, 132 = mr_c2u
        let atoi_fn = GuestFunction::from_addr_with_thumb_bit(env.mem.read(table + 18));
        let draw_text_fn = GuestFunction::from_addr_with_thumb_bit(env.mem.read(table + 123));
        let c2u_fn = GuestFunction::from_addr_with_thumb_bit(env.mem.read(table + 132));

        // 1. `svc_atoi` fast path: whitespace, +/- signs, i32::MIN, saturation, non-digits.
        for (input, expected) in [
            (&b"  \t\x0b-2147483648px\0"[..], i32::MIN),
            (&b" +4205xyz\0"[..], 4205),
            (&b"99999999999\0"[..], i32::MAX),
            (&b"-99999999999\0"[..], i32::MIN),
            (&b"abc123\0"[..], 0),
        ] {
            let s = env.mem.alloc_and_write_cstr(&input[..input.len() - 1]);
            let got: i32 = atoi_fn.call_from_host(&mut env, (s.cast_const(),)).unwrap();
            assert_eq!(got, expected, "mr_atoi mismatch for {input:?}");
        }

        // 2. `svc_c2u` fast path: <= 256-char stack fast path, > 260-char heap fallback, and `err` reporting.
        let gbk_short = crate::encoding::utf8_to_gb_bytes("DOTA塔防123").into_owned();
        let short_ptr = env.mem.alloc_and_write_cstr(&gbk_short).cast_const();
        let err_slot: MutPtr<i32> = env.mem.alloc_and_write(99i32);
        let size_slot: MutPtr<i32> = env.mem.alloc_and_write(0i32);
        let uni_ptr: MutPtr<u16> = c2u_fn
            .call_from_host(&mut env, (short_ptr, err_slot, size_slot))
            .unwrap();
        assert!(!uni_ptr.is_null());
        assert_eq!(env.mem.read(err_slot), -1);
        let expected_u16: Vec<u16> = "DOTA塔防123".encode_utf16().collect();
        assert_eq!(env.mem.read(size_slot), ((expected_u16.len() + 1) * 2) as i32);
        for (idx, &ch) in expected_u16.iter().enumerate() {
            let raw: u16 = env.mem.read(uni_ptr + idx as u32);
            assert_eq!(u16::from_be(raw), ch);
        }
        mythroad::mr_free(&mut env, uni_ptr.cast_void(), ((expected_u16.len() + 1) * 2) as u32);

        // > 260 characters exercises the seamless stack -> Vec spillover path.
        let long_text = "仙剑".repeat(140); // 280 CJK chars > 256 stack slots
        let gbk_long = crate::encoding::utf8_to_gb_bytes(&long_text).into_owned();
        let long_ptr = env.mem.alloc_and_write_cstr(&gbk_long).cast_const();
        let uni_long: MutPtr<u16> = c2u_fn
            .call_from_host(&mut env, (long_ptr, MutPtr::<i32>::null(), size_slot))
            .unwrap();
        assert!(!uni_long.is_null());
        assert_eq!(env.mem.read(size_slot), (280 * 2 + 2) as i32);
        mythroad::mr_free(&mut env, uni_long.cast_void(), (280 * 2 + 2) as u32);

        // Invalid GBK with non-null `err` returns NULL + exact byte offset without leaking guest heap!
        let mem_left_before = env.mythroad.state.heap.mem_left.get(&env.mem);
        let bad_ptr = env.mem.alloc_and_write_cstr(&[b'A', b'B', 0x81, 0x39]).cast_const();
        let bad_res: MutPtr<u16> = c2u_fn
            .call_from_host(&mut env, (bad_ptr, err_slot, size_slot))
            .unwrap();
        assert!(bad_res.is_null());
        assert_eq!(env.mem.read(err_slot), 2);
        assert_eq!(env.mythroad.state.heap.mem_left.get(&env.mem), mem_left_before);

        // 3. `svc_draw_text` fast path (4 reg args + 4 stack args): invoke via ARM caller frame!
        env.mythroad.state.mr_screen_w.set(&mut env.mem, 64);
        env.mythroad.state.mr_screen_h.set(&mut env.mem, 32);
        let fb: MutPtr<u16> = env.mem.calloc(64 * 32 * 2).cast();
        env.mythroad.state.mr_screen_buf.set(&mut env.mem, fb);
        let caller = install_code(
            &mut env,
            &[
                0xe92d_4000, // PUSH {lr}
                0xe24d_d010, // SUB  sp, sp, #16
                0xe3a0_c0c8, // MOV  r12, #200 (g)
                0xe58d_c000, // STR  r12, [sp, #0]
                0xe3a0_c064, // MOV  r12, #100 (b)
                0xe58d_c004, // STR  r12, [sp, #4]
                0xe3a0_c000, // MOV  r12, #0   (is_unicode = 0)
                0xe58d_c008, // STR  r12, [sp, #8]
                0xe3a0_c001, // MOV  r12, #1   (font = 1)
                0xe58d_c00c, // STR  r12, [sp, #12]
                0xe3a0_1002, // MOV  r1, #2    (x)
                0xe3a0_2004, // MOV  r2, #4    (y)
                0xe3a0_30ff, // MOV  r3, #255  (r)
                0xe59f_c008, // LDR  r12, [pc, #8] -> draw_text stub
                0xe12f_ff3c, // BLX  r12
                0xe28d_d010, // ADD  sp, sp, #16
                0xe8bd_8000, // POP  {pc}
                draw_text_fn.addr_with_thumb_bit(),
            ],
        );
        let rc: i32 = caller.call_from_host(&mut env, (short_ptr,)).unwrap();
        assert_eq!(rc, mythroad::MrResult::Success as i32);
    }
}
