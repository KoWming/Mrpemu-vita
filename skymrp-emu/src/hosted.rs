//! Blocking, SDL-free embedding API (requires `embedded`).
use crate::{environment::Environment, mrp, options::{Options, RuntimeMode}, window::Window, Event};
use std::path::Path;

#[cfg(test)]
#[path = "hosted_lua_tests.rs"]
mod tests;

fn runtime_for_package(package: &mrp::PackageCache) -> Result<RuntimeMode, String> {
    // Native packages (including hybrid packages) keep the historical Mini path.
    if package.contains(mrp::START_FILE_NAME) || package.contains(mrp::LOGO_EXT_FILE_NAME) {
        return Ok(RuntimeMode::Mini);
    }
    if package.contains(mrp::MR_START_FILE_NAME) {
        if cfg!(feature = "lua") {
            return Ok(RuntimeMode::Full);
        }
        return Err("MRP contains start.mr and requires the Full Lua runtime; rebuild with the `lua` feature".to_owned());
    }
    Err("MRP has no supported entry point (cfunction.ext, logo.ext or start.mr)".to_owned())
}

/// Callbacks run synchronously on the thread calling [`run_hosted`].
/// Keep callbacks short; use shared atomics/channels for external input and stop.
pub trait Host {
    /// Called exactly once after successful DSM startup, before the event loop.
    fn on_started(&mut self) {}
    /// Notifies a completed DSM pause/resume at a top-level event boundary.
    /// No notification is emitted for a cancelled callback or duplicate state.
    fn on_paused(&mut self, _paused: bool) {}
    /// Cumulative native ARM/Thumb steps and SVC instructions for this run.
    /// Called about every 1,000,000 actual guest instructions, before dispatching
    /// any pending syscall. SVC (including return-to-host) consumes one step;
    /// host handlers and Lua VM instructions are excluded. Nested guest calls
    /// contribute once. No final notification is guaranteed for a partial interval.
    fn on_cpu_progress(&mut self, _total_instructions: u64, _total_svc: u64) {}
    /// Speed multiplier for the guest virtual clock (default: 1.0).
    /// Polled dynamically during execution; values <= 0 are clamped to 0.1.
    fn speed_multiplier(&self) -> f32 { 1.0 }
    /// Configured heap size in KB for mr_malloc (default: None -> 4096 KB = 4 MiB).
    fn heap_size_kb(&self) -> Option<usize> { None }
    /// Opt in once at Environment creation; disabled hosts incur no clock reads.
    /// Profiling reads the monotonic clock at CPU batch/SVC/sleep boundaries,
    /// never per instruction. SVC-heavy workloads may still see measurable cost.
    fn runtime_profiling_enabled(&self) -> bool { false }
    /// Explicit opt-in for the experimental Vita-only ARM ALU hybrid backend.
    /// Unsupported platforms/initialization failures retain interpretation.
    fn jit_enabled(&self) -> bool { false }
    /// Cumulative backend status at startup, CPU progress boundaries and exit.
    fn on_jit_report(&mut self, _report: &str, _final_sample: bool) {}
    /// Periodic and final Top-N SVC hotspot breakdown (zero hot-path overhead).
    fn on_svc_hotspots(&mut self, _summary: &str, _final_sample: bool) {}
    /// Roughly five-second wall-time intervals, independent of instruction count.
    /// Delivered at safe execution/poll/sleep boundaries (including Lua hooks),
    /// so a blocking host handler can delay delivery. A final partial interval
    /// follows regular termination, but is not guaranteed on panic. Profiling
    /// begins after Environment construction; loading before that is excluded.
    /// See [`crate::RuntimeProfile`] for exclusive buckets and CPU-time limits.
    fn on_runtime_profile(&mut self, _sample: crate::RuntimeProfile) {}
    /// A complete tightly packed RGB565 frame, native-endian u16 pixels.
    /// The slice is valid only during this call; pitch is `width * 2` bytes.
    fn present_rgb565(&mut self, pixels: &[u8], width: u32, height: u32);
    /// Return one queued event, or None when no input is available.
    /// Pointer coordinates are guest pixels, not normalized host coordinates.
    fn poll_event(&mut self) -> Option<Event> { None }
    /// Wait for an event with a timeout, waking immediately when input arrives.
    fn wait_event(&mut self, _timeout: std::time::Duration) -> Option<Event> { None }
    /// Called between CPU batches (at most 1000 guest instructions), between
    /// syscalls, during event polling and guest sleeps, and at most every 1000
    /// Full Lua VM instructions. True cancels the run.
    fn should_stop(&mut self) -> bool { false }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOutcome { Exited, Stopped }


/// Run an MRP synchronously with a 240x320 screen. Packages with cfunction.ext
/// or logo.ext use Mini; otherwise start.mr uses Full (requires `lua`).
/// Native guest code defaults to the interpreter; hosts may opt into the restricted
/// Vita ARM ALU hybrid backend. Audio and vibration are unsupported
/// and report failure to the guest.
/// The nearest ancestor named `mythroad` is mounted writable; otherwise the
/// MRP's parent directory is used. Use a dedicated test directory.
/// This is not a security sandbox; run only trusted packages.
///
/// Normal cancellation/exit propagates explicitly and works with `panic=abort`.
/// Guest/host panics are caught only with `panic=unwind`. Undefined instructions,
/// invalid memory and other faults may still panic: abort builds cannot recover
/// those faults. Allocation aborts and native faults cannot be recovered either.
/// Do not call through an FFI boundary without containing this Rust entry point.
/// Errors include package/startup failures and caught panic messages.
pub fn run_hosted(mrp_path: impl AsRef<Path>, host: impl Host + 'static) -> Result<RunOutcome, String> {
    let path = mrp_path.as_ref().to_path_buf();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let options = Options::default();
        let mut window = Window::hosted(Box::new(host), &options);
        if window.check_stop().is_err() { return Ok(RunOutcome::Stopped); }
        let path = path.canonicalize().map_err(|e| format!("Could not resolve MRP path: {e}"))?;
        let mut env = Environment::with_window(path, options, window)?;
        env.options.runtime_mode = runtime_for_package(
            env.package_cache.as_ref().ok_or("Initial MRP package cache is unavailable")?,
        )?;
        env.run_hosted_loop()
    }));
    match result {
        Ok(result) => result,
        Err(payload) => {
            let message = payload.downcast_ref::<String>().map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("non-string panic");
            Err(format!("Emulator/host panic: {message}"))
        }
    }
}
