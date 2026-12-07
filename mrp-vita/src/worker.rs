//! One core per worker. No renderer/QuickJS values enter the simulation thread.
//! Lifecycle flags are written only by the core's acknowledgement callbacks.
use crate::frame::FrameMailbox;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, SyncSender, Receiver, TrySendError}};
use std::thread::{self, JoinHandle};
use std::path::PathBuf;

struct WorkerHost {
    frames: FrameMailbox, events: Receiver<skymrp::Event>,
    stop: Arc<AtomicBool>, started: Arc<AtomicBool>, paused: Arc<AtomicBool>, frame_failed: Arc<AtomicBool>,
    frame_count:u64, checks:u64, heartbeat:std::time::Instant,
    runtime_profiling: bool,
    jit_enabled: bool, jit_sample: Option<std::time::Instant>,
    cpu_sample:std::time::Instant, cpu_instructions:u64, cpu_svc:u64,
    pause_started: Option<std::time::Instant>,
}
impl skymrp::Host for WorkerHost {
    fn on_started(&mut self) {
        crate::diagnostics::record("core startup acknowledged");
        self.started.store(true, Ordering::Release);
    }
    fn on_paused(&mut self, paused: bool) {
        crate::diagnostics::record(&format!("core paused={paused}"));
        let now = std::time::Instant::now();
        if paused {
            if self.pause_started.is_none() {
                self.pause_started = Some(now);
            }
        } else if let Some(started) = self.pause_started.take() {
            let pause_dur = now.saturating_duration_since(started);
            self.cpu_sample = (self.cpu_sample + pause_dur).min(now);
            if let Some(jit_sample) = &mut self.jit_sample {
                *jit_sample = (*jit_sample + pause_dur).min(now);
            }
        }
        self.paused.store(paused, Ordering::Release);
    }
    fn present_rgb565(&mut self, pixels: &[u8], width: u32, height: u32) {
        self.frame_count+=1;
        if self.frame_count==1 {
            crate::diagnostics::record(&format!("first guest frame {width}x{height} bytes={}",pixels.len()));
        }
        match self.frames.publish_pixels(width, height, pixels) {
            Ok(()) => {},
            Err(_) => {
                self.frame_failed.store(true, Ordering::Release);
                self.stop.store(true, Ordering::Release);
            }
        }
    }
    // Preserve the existing low-frequency throughput baseline for A/B runs.
    fn on_cpu_progress(&mut self, instructions:u64, svc:u64) {
        if self.runtime_profiling || self.pause_started.is_some() { return; }
        let elapsed=self.cpu_sample.elapsed();
        if elapsed>=std::time::Duration::from_secs(5) {
            crate::diagnostics::record(&format!("perf native_instructions={} svc={} interval_ms={} native_mips_wall={:.3} svc_interval={}",instructions,svc,elapsed.as_millis(),instructions.saturating_sub(self.cpu_instructions) as f64/elapsed.as_secs_f64()/1_000_000.0,svc.saturating_sub(self.cpu_svc)));
            self.cpu_sample=std::time::Instant::now();self.cpu_instructions=instructions;self.cpu_svc=svc;
        }
    }
    fn speed_multiplier(&self) -> f32 {
        crate::settings::get_speed_multiplier()
    }
    fn heap_size_kb(&self) -> Option<usize> {
        Some(crate::settings::get_current_settings().heap_size)
    }
    fn runtime_profiling_enabled(&self) -> bool { self.runtime_profiling }
    fn jit_enabled(&self) -> bool { self.jit_enabled }
    fn on_jit_report(&mut self, report: &str, final_sample: bool) {
        let now=std::time::Instant::now();
        if final_sample || self.jit_sample.is_none_or(|last| now.duration_since(last)>=std::time::Duration::from_secs(5)) {
            crate::diagnostics::record(&format!("{report} final={final_sample}"));
            self.jit_sample=Some(now);
        }
    }
    fn on_runtime_profile(&mut self, sample: skymrp::RuntimeProfile) {
        crate::diagnostics::record(&profile_line(sample));
    }
    fn on_svc_hotspots(&mut self, summary: &str, final_sample: bool) {
        if final_sample {
            crate::diagnostics::record(&format!("perf top_svc final=true {summary}"));
        } else {
            crate::diagnostics::record(&format!("perf top_svc {summary}"));
        }
    }
    fn poll_event(&mut self) -> Option<skymrp::Event> { self.events.try_recv().ok() }
    fn wait_event(&mut self, timeout: std::time::Duration) -> Option<skymrp::Event> {
        self.events.recv_timeout(timeout).ok()
    }
    fn should_stop(&mut self) -> bool {
        self.checks+=1;
        if self.checks%1024==0 && self.heartbeat.elapsed()>=std::time::Duration::from_secs(10) {
            crate::diagnostics::record(&format!("core heartbeat checks={} frames={} started={} paused={}",self.checks,self.frame_count,self.started.load(Ordering::Acquire),self.paused.load(Ordering::Acquire)));
            self.heartbeat=std::time::Instant::now();
        }
        self.stop.load(Ordering::Acquire)
    }
}

// These are wall-time buckets, not CPU utilization. Scheduler preemption and
// blocking I/O remain in their active bucket; Lua belongs to host. SVC is an
// exclusive subset of host (nested guest execution and sleeps excluded).
fn profile_line(s: skymrp::RuntimeProfile) -> String {
    let mips = |duration: std::time::Duration| {
        if duration.is_zero() { 0.0 } else { s.instructions as f64 / duration.as_secs_f64() / 1_000_000.0 }
    };
    let pct = |duration: std::time::Duration| {
        if s.wall.is_zero() { 0.0 } else { duration.as_secs_f64() / s.wall.as_secs_f64() * 100.0 }
    };
    format!("perf native_instructions={} svc={} interval_ms={} native_mips_wall={:.3} native_mips_guest_wall={:.3} instructions_interval={} svc_interval={} guest_ms={:.3} host_ms={:.3} svc_host_ms={:.3} sleep_ms={:.3} guest_pct={:.1} host_pct={:.1} sleep_pct={:.1} final={} thread_cpu=unavailable",
        s.total_instructions, s.total_svc, s.wall.as_millis(), mips(s.wall), mips(s.guest),
        s.instructions, s.svc_instructions, s.guest.as_secs_f64()*1000.0,
        s.host.as_secs_f64()*1000.0, s.svc.as_secs_f64()*1000.0, s.sleep.as_secs_f64()*1000.0,
        pct(s.guest), pct(s.host), pct(s.sleep), s.final_sample)
}

/// A saturated live queue is fatal; a closed queue only means completion is pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerSendError { Full, Disconnected }
impl WorkerSendError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "input queue full; stopping session",
            Self::Disconnected => "session ended",
        }
    }
}
impl std::fmt::Display for WorkerSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.as_str()) }
}
impl std::error::Error for WorkerSendError {}
impl From<WorkerSendError> for String {
    fn from(error: WorkerSendError) -> Self { error.to_string() }
}

fn effective_jit_request(requested: bool, profiling: bool) -> bool { requested && !profiling }

// Marker files let a title opt out of the native JIT without a rebuild. The
// built-in per-title compatibility list that used to live here is gone: its only
// entry (`2012-ghdljdb-312244`) was recorded in v00.89, before the v00.90/v00.91
// codegen fixes, and now runs 1.07e8 guest instructions on both the host lockstep
// oracle and the real ARM backend. `jit.disable` is the general replacement.
#[cfg(target_os = "vita")]
fn cached_vita_markers() -> (bool, bool, bool) {
    static MARKERS: std::sync::OnceLock<(bool, bool, bool)> = std::sync::OnceLock::new();
    *MARKERS.get_or_init(|| {
        let profiling = std::path::Path::new("ux0:data/Mrpemu/profile.enable").is_file()
            || std::path::Path::new("ux0:data/mrp-vita/profile.enable").is_file();
        let jit_on = std::path::Path::new("ux0:data/Mrpemu/jit.enable").is_file()
            || std::path::Path::new("ux0:data/mrp-vita/jit.enable").is_file();
        let jit_off = std::path::Path::new("ux0:data/Mrpemu/jit.disable").is_file()
            || std::path::Path::new("ux0:data/mrp-vita/jit.disable").is_file();
        (profiling, jit_on, jit_off)
    })
}

#[cfg(not(target_os = "vita"))]
fn jit_disabled_by_marker() -> bool {
    std::env::var_os("MRP_ARM_JIT").is_some_and(|value| value == "0")
}

/// Resolve the JIT request from the explicit markers, the remaining legacy
/// per-title rule, and the saved preference. Returns the request and the reason
/// so the diagnostics log states which input decided it.
fn jit_precedence(force_on: bool, force_off: bool, legacy_unsound: bool, preference: bool) -> (bool, &'static str) {
    if force_on {
        (true, "jit.enable marker")
    } else if force_off {
        (false, "jit.disable marker")
    } else if legacy_unsound {
        (false, "legacy per-title rule")
    } else {
        (preference, "saved setting")
    }
}

pub struct Worker {
    frames: FrameMailbox, events: SyncSender<skymrp::Event>,
    stop: Arc<AtomicBool>, started: Arc<AtomicBool>, paused: Arc<AtomicBool>, frame_failed: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<skymrp::RunOutcome,String>>>,
}
impl Worker {
    pub fn spawn(path: PathBuf) -> Result<Self, String> {
        Self::spawn_inner(None, path)
    }

    /// Spawn the emulation worker and run containment + MRP header verification
    /// on Core 1 so Core 0 never blocks on `ux0:` flash I/O when starting a game.
    pub fn spawn_checked(root: PathBuf, path: PathBuf) -> Result<Self, String> {
        Self::spawn_inner(Some(root), path)
    }

    fn spawn_inner(verify_root: Option<PathBuf>, path: PathBuf) -> Result<Self, String> {
        let frames = FrameMailbox::default();
        let (events, receiver) = mpsc::sync_channel(128);
        let stop = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let frame_failed = Arc::new(AtomicBool::new(false));
        let settings = crate::settings::get_current_settings();
        let host_frames = frames.clone();
        let host_stop = stop.clone();
        let host_started = started.clone();
        let host_paused = paused.clone();
        let host_frame_failed = frame_failed.clone();
        let summary_frames = frames.clone();
        let thread = thread::Builder::new().name("mrp-core".into()).stack_size(2 * 1024 * 1024)
            .spawn(move || {
                #[cfg(target_os = "vita")]
                unsafe {
                    extern "C" {
                        fn sceKernelGetThreadId() -> i32;
                        fn sceKernelChangeThreadCpuAffinityMask(thid: i32, mask: i32) -> i32;
                    }
                    let thid = sceKernelGetThreadId();
                    let ret = sceKernelChangeThreadCpuAffinityMask(thid, 0x0002_0000);
                    crate::diagnostics::record(&format!("worker thread affinity pinned to Core 1: thid={thid} ret={ret}"));
                }
                let (path, verified_size) = if let Some(root) = verify_root {
                    let (resolved, size) = crate::catalog::Catalog::verify_candidate(&root, &path)?;
                    (resolved, Ok(size))
                } else {
                    let size = std::fs::metadata(&path).map(|m| m.len());
                    (path, size)
                };
                // Perform ux0: marker checks once per process on the worker thread
                // so Core 0 and repeat launches never stall on negative stat I/O.
                #[cfg(target_os = "vita")]
                let (runtime_profiling, file_override, jit_disabled) = cached_vita_markers();
                #[cfg(not(target_os = "vita"))]
                let (runtime_profiling, file_override, jit_disabled) = (
                    std::env::var_os("MRP_EXEC_PROFILE").is_some_and(|value| value == "1"),
                    std::env::var_os("MRP_ARM_JIT").is_some_and(|v| v == "1"),
                    jit_disabled_by_marker(),
                );
                let file_name = path.file_name().and_then(|f| f.to_str()).unwrap_or("");
                // `gwuytq` is the last legacy per-title rule. Keep it until a device
                // report clears it, but let the markers above override either way.
                let legacy_unsound = file_name.contains("gwuytq");
                let (jit_requested, jit_reason) =
                    jit_precedence(file_override, jit_disabled, legacy_unsound, settings.jit);
                crate::diagnostics::record(&format!("jit request {jit_requested} from {jit_reason}"));
                let jit_enabled = effective_jit_request(jit_requested, runtime_profiling);
                crate::diagnostics::record(&format!("execution profiling enabled={runtime_profiling}; jit_requested={jit_requested} jit_enabled={jit_enabled}; profiling forces interpreter"));
                let host = WorkerHost { frames: host_frames, events: receiver, stop: host_stop, started: host_started, paused: host_paused, frame_failed: host_frame_failed, frame_count: 0, checks: 0, heartbeat: std::time::Instant::now(), runtime_profiling, jit_enabled, jit_sample: None, cpu_sample: std::time::Instant::now(), cpu_instructions: 0, cpu_svc: 0, pause_started: None };
                crate::diagnostics::record(&format!("worker loading {:?} size={:?}",path,verified_size));
                let started_at=std::time::Instant::now();
                let result=skymrp::run_hosted(path,host);
                crate::diagnostics::record(&format!("worker result {result:?}; elapsed_ms={} frame_summary={:?}",started_at.elapsed().as_millis(),summary_frames.stats()));
                let _=crate::diagnostics::flush();
                result
            }).map_err(|e| e.to_string())?;
        Ok(Self { frames,events,stop,started,paused,frame_failed,thread:Some(thread) })
    }
    pub fn started(&self) -> bool { self.started.load(Ordering::Acquire) }
    pub fn paused(&self) -> bool { self.paused.load(Ordering::Acquire) }
    pub fn frames(&self) -> &FrameMailbox { &self.frames }
    pub fn request_stop(&self) { self.stop.store(true, Ordering::Release); }
    /// Queue overflow must not silently drop a key-up or mouse-up: cancel the session.
    /// Continuous `MouseMove` updates safely coalesce when the guest is briefly busy.
    pub fn send(&self, event: skymrp::Event) -> Result<(), WorkerSendError> {
        match self.events.try_send(event) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(skymrp::Event::MouseMove(_))) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.request_stop();
                Err(WorkerSendError::Full)
            }
            Err(TrySendError::Disconnected(_)) => Err(WorkerSendError::Disconnected),
        }
    }
    #[cfg(test)]
    pub(crate) fn test_fixture(
        events: SyncSender<skymrp::Event>,
        thread: JoinHandle<Result<skymrp::RunOutcome, String>>,
        started: bool, paused: bool, frame_failed: bool,
    ) -> Self {
        Self {
            frames: FrameMailbox::default(), events,
            stop: Arc::new(AtomicBool::new(false)),
            started: Arc::new(AtomicBool::new(started)),
            paused: Arc::new(AtomicBool::new(paused)),
            frame_failed: Arc::new(AtomicBool::new(frame_failed)),
            thread: Some(thread),
        }
    }
    /// Nonblocking completion collection for the renderer's frame loop.
    pub fn try_finish(&mut self) -> Option<Result<skymrp::RunOutcome,String>> {
        if !self.thread.as_ref()?.is_finished() { return None; }
        let result = self.thread.take().unwrap().join().unwrap_or_else(|_| Err("worker panicked outside core boundary".into()));
        Some(if self.frame_failed.load(Ordering::Acquire) { Err("invalid frame or poisoned frame mailbox".into()) } else { result })
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        // Normal frame-loop shutdown uses try_finish; final owner destruction must
        // not detach a guest that can keep writing the mounted filesystem.
        self.request_stop();
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jit_precedence_prefers_explicit_markers_then_the_legacy_rule() {
        assert_eq!(jit_precedence(true, true, true, false), (true, "jit.enable marker"));
        assert_eq!(jit_precedence(false, true, true, true), (false, "jit.disable marker"));
        assert_eq!(jit_precedence(false, false, true, true), (false, "legacy per-title rule"));
        assert_eq!(jit_precedence(false, false, false, true), (true, "saved setting"));
        assert_eq!(jit_precedence(false, false, false, false), (false, "saved setting"));
    }

    #[test] fn jit_is_explicit_and_profiling_has_priority() {
        assert!(!effective_jit_request(false, false));
        assert!(!effective_jit_request(false, true));
        assert!(effective_jit_request(true, false));
        assert!(!effective_jit_request(true, true));
    }
    #[test] fn send_distinguishes_full_from_disconnected() {
        let (events, receiver) = mpsc::sync_channel(1);
        let worker = Worker::test_fixture(events, thread::spawn(|| Ok(skymrp::RunOutcome::Exited)), false, false, false);
        worker.send(skymrp::Event::KeyDown(skymrp::MrKey::Select)).unwrap();
        assert_eq!(worker.send(skymrp::Event::KeyUp(skymrp::MrKey::Select)), Err(WorkerSendError::Full));
        assert!(worker.stop.load(Ordering::Acquire));
        worker.stop.store(false, Ordering::Release);
        drop(receiver);
        assert_eq!(worker.send(skymrp::Event::KeyUp(skymrp::MrKey::Select)), Err(WorkerSendError::Disconnected));
        assert!(!worker.stop.load(Ordering::Acquire));
        assert_eq!(WorkerSendError::Full.to_string(), "input queue full; stopping session");
        assert_eq!(String::from(WorkerSendError::Disconnected), "session ended");
    }
    #[test] fn profile_reports_wall_buckets_and_finite_zero_rates() {
        use std::time::Duration;
        let line = profile_line(skymrp::RuntimeProfile {
            wall: Duration::from_secs(5), guest: Duration::from_secs(2),
            host: Duration::from_secs(1), svc: Duration::from_millis(500),
            sleep: Duration::from_secs(2), instructions: 4_000_000,
            svc_instructions: 25, total_instructions: 10_000_000, total_svc: 75,
            final_sample: false,
        });
        assert!(line.contains("native_mips_wall=0.800 native_mips_guest_wall=2.000"));
        assert!(line.contains("guest_ms=2000.000 host_ms=1000.000 svc_host_ms=500.000 sleep_ms=2000.000"));
        assert!(line.contains("thread_cpu=unavailable"));
        let zero = profile_line(skymrp::RuntimeProfile::default());
        assert!(!zero.contains("NaN") && !zero.contains("inf"));
    }
    #[test] fn bad_package_fails_without_start_ack() {
        let mut w = Worker::spawn(PathBuf::from("/definitely-not-present/mrp-vita.mrp")).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let result = loop {
            if let Some(r) = w.try_finish() { break r; }
            assert!(std::time::Instant::now()<deadline,"worker did not finish");
            std::thread::yield_now();
        };
        assert!(result.is_err());
        assert!(!w.started());
    }
    #[test] fn pause_excludes_paused_duration_from_cpu_sample_window() {
        use skymrp::Host;
        let (_tx, rx) = mpsc::sync_channel(1);
        let t0 = std::time::Instant::now();
        let mut host = WorkerHost {
            frames: FrameMailbox::default(),
            events: rx,
            stop: Arc::new(AtomicBool::new(false)),
            started: Arc::new(AtomicBool::new(true)),
            paused: Arc::new(AtomicBool::new(false)),
            frame_failed: Arc::new(AtomicBool::new(false)),
            frame_count: 0,
            checks: 0,
            heartbeat: t0,
            runtime_profiling: false,
            jit_enabled: true,
            jit_sample: Some(t0),
            cpu_sample: t0,
            cpu_instructions: 0,
            cpu_svc: 0,
            pause_started: None,
        };
        host.on_paused(true);
        assert!(host.pause_started.is_some());
        std::thread::sleep(std::time::Duration::from_millis(60));
        // on_cpu_progress while paused must be ignored cleanly.
        host.on_cpu_progress(1_000_000, 10);
        assert_eq!(host.cpu_instructions, 0);
        host.on_paused(false);
        assert!(host.pause_started.is_none());
        // Advancing cpu_sample by the ~60ms pause leaves elapsed well below 40ms.
        assert!(host.cpu_sample.elapsed() < std::time::Duration::from_millis(40));
        assert!(host.jit_sample.unwrap().elapsed() < std::time::Duration::from_millis(40));
    }
}
