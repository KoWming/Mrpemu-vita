//! Blocking, SDL-free embedding API (requires `embedded`).
use crate::{environment::Environment, mrp, options::{Options, RuntimeMode}, window::Window, Event};
use std::path::Path;

/// Exact byte length of the `StartMrpParam` structure shared between MopO host
/// launchers and `gwysns.mrp` via `mr_platEx(0x00200100 / 0x00200102)`.
pub const START_MRP_PARAM_LEN: usize = 1868;

/// Maximum dependency entries carried inside [`StartMrpParam`].
pub const START_MRP_MAX_DEPENDS: usize = 40;

/// ESB packet pulled by `gwysns.mrp` via `mr_platEx(0x00200000)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EsbSendPacket {
    pub mod_id: i32,
    pub seq_id: i32,
    pub data: Vec<u8>,
}

/// Dependency module descriptor inside [`StartMrpParam`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartMrpDepend {
    pub mrp_name: String,
    pub ext_id: u16,
}

/// Launch descriptor supplied to `gwysns.mrp` when starting a sub-module/game
/// via `mr_event(2000, node_type, 0)` + `mr_platEx(0x00200100 / 0x00200102)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartMrpParam {
    pub node_type: u16,
    pub url: String,
    pub ext_id: u16,
    pub entry_code: u32,
    pub arg: u32,
    pub arg1: u32,
    pub unload_flag: u8,
    pub mrp_name: String,
    pub depends: Vec<StartMrpDepend>,
}

impl StartMrpParam {
    /// Encode into the exact 1868-byte (`0x74C`) little-endian ABI structure
    /// expected by `gwysns.mrp` (`setStartMrpParam` / `setDependMrpInfo`).
    pub fn encode_1868(&self) -> [u8; START_MRP_PARAM_LEN] {
        let mut buf = [0u8; START_MRP_PARAM_LEN];
        buf[0x00..0x02].copy_from_slice(&self.node_type.to_le_bytes());
        let url_bytes = self.url.as_bytes();
        let url_len = url_bytes.len().min(127);
        buf[0x02..0x02 + url_len].copy_from_slice(&url_bytes[..url_len]);
        buf[0x82..0x84].copy_from_slice(&self.ext_id.to_le_bytes());
        buf[0x84..0x88].copy_from_slice(&self.entry_code.to_le_bytes());
        buf[0x88..0x8C].copy_from_slice(&self.arg.to_le_bytes());
        buf[0x8C..0x90].copy_from_slice(&self.arg1.to_le_bytes());
        buf[0x90] = self.unload_flag;
        let name_bytes = self.mrp_name.as_bytes();
        let name_len = name_bytes.len().min(40);
        buf[0x91..0x91 + name_len].copy_from_slice(&name_bytes[..name_len]);

        for (idx, dep) in self.depends.iter().take(START_MRP_MAX_DEPENDS).enumerate() {
            let entry_off = 0xBA + idx * 42;
            let dep_bytes = dep.mrp_name.as_bytes();
            let dep_len = dep_bytes.len().min(39);
            buf[entry_off..entry_off + dep_len].copy_from_slice(&dep_bytes[..dep_len]);
            buf[entry_off + 40..entry_off + 42].copy_from_slice(&dep.ext_id.to_le_bytes());
        }
        buf
    }
}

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
    /// Desired guest screen resolution in pixels (default: 240x320).
    fn screen_size(&self) -> (u32, u32) { (240, 320) }
    /// Whether `mr_getTime()` must always read the live monotonic clock via SVC instead of
    /// the JIT batch-synced native RAM slot. Enable for live online games whose servers
    /// enforce strict real-time timer cadence parity; ordinary offline JIT games keep the
    /// faster 2-instruction native read.
    fn strict_live_clock(&self) -> bool { false }
    /// Called when the guest opens a Mythroad text edit box (`mr_editCreate`).
    fn on_text_input_started(
        &mut self,
        _title: &str,
        _initial: &str,
        _input_type: i32,
        _max_len: usize,
    ) {}
    /// Called when the guest edit box closes (`mr_editRelease` / dialog finish).
    fn on_text_input_stopped(&mut self) {}
    /// Pull next pending ESB outbound packet for `mr_platEx(0x00200000)`.
    fn take_esb_send_packet(&mut self) -> Option<EsbSendPacket> { None }
    /// Notified when `gwysns.mrp` reports an ESB connection state change (`0x00200001`).
    fn on_esb_state_change(&mut self, _state: u8) {}
    /// Notified when `gwysns.mrp` dispatches an inbound ESB message (`0x00200002`).
    fn on_esb_receive_message(&mut self, _mod_id: i32, _data: &[u8]) {}
    /// Notified when `gwysns.mrp` reports send completion (`0x00200003`).
    fn on_esb_send_result(&mut self, _mod_id: i32, _success: bool, _seq_id: i32) {}
    /// Notified when `gwyaz.mrp`/`gwysns.mrp` main engine state changes (`0x00200004`).
    fn on_esb_main_ext_state_change(&mut self, _state: u8) {}
    /// Fetch pending sub-module launch descriptor (`0x00200100` / `0x00200102`).
    fn get_start_mrp_param(&mut self, _ext_id: i32) -> Option<StartMrpParam> { None }
    /// Notified when a launched sub-module returns to the entry UI (`0x00200101` / `0x00200103`).
    fn on_return_entry_ui(&mut self, _code: i32) {}
    /// Notified when launching a sub-module failed (`0x00200104`).
    fn on_start_mrp_error(&mut self) {}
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
        let mut options = Options::default();
        let (sw, sh) = host.screen_size();
        if sw > 0 && sh > 0 && sw <= 1024 && sh <= 1024 {
            options.screen_size = (sw, sh);
        }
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
