//! Synthetic fault cases: no external game or timer-driven state overrides.
use super::*;
use std::{collections::VecDeque, sync::Mutex};

#[derive(Default, Debug)]
struct Observed {
    started: bool,
    pauses: Vec<bool>,
    checks: usize,
    dropped: bool,
}

struct FaultHost {
    observed: Arc<Mutex<Observed>>,
    events: VecDeque<Event>,
}
impl Host for FaultHost {
    fn on_started(&mut self) { self.observed.lock().unwrap().started = true; }
    fn on_paused(&mut self, paused: bool) { self.observed.lock().unwrap().pauses.push(paused); }
    fn present_rgb565(&mut self, _: &[u8], _: u32, _: u32) {}
    fn poll_event(&mut self) -> Option<Event> {
        if self.observed.lock().unwrap().started { self.events.pop_front() } else { None }
    }
    fn should_stop(&mut self) -> bool {
        let mut observed = self.observed.lock().unwrap();
        observed.checks += 1;
        // Safety fallback only. Fault tests require Err, so an idle-until-stop
        // regression cannot pass by being converted to a timeout/error here.
        observed.checks >= 100
    }
}
impl Drop for FaultHost {
    fn drop(&mut self) { self.observed.lock().unwrap().dropped = true; }
}

fn execute(source: &[u8], events: Vec<Event>) -> (Result<RunOutcome, String>, Observed) {
    let observed = Arc::new(Mutex::new(Observed::default()));
    let path = fixture(source);
    let host = FaultHost { observed: observed.clone(), events: events.into() };
    // Join the actual hosted worker; Drop proves the owned host/environment has
    // been released before the completion is made visible to the caller.
    let result = std::thread::spawn(move || run_hosted(path, host)).join().unwrap();
    let observed = Arc::try_unwrap(observed).unwrap().into_inner().unwrap();
    assert!(observed.dropped, "host must be released before worker completes");
    (result, observed)
}

fn assert_fault(source: &[u8], events: Vec<Event>, callback: &str, pauses: &[bool]) {
    let (result, observed) = execute(source, events);
    let error = result.expect_err("uncaught Lua callback error must terminate run_hosted");
    assert!(error.contains(callback), "missing callback name: {error}");
    assert!(error.contains("fault-marker"), "missing original Lua diagnostic: {error}");
    assert!(error.contains("stack traceback"), "missing Lua traceback: {error}");
    assert!(!error.contains("panic"), "ordinary faults must not unwind: {error}");
    assert!(observed.started);
    assert_eq!(observed.pauses, pauses, "failed lifecycle callbacks must not ACK");
    assert!(observed.checks < 100, "fault must return before fallback cancellation");
}

#[test]
fn startup_parse_and_runtime_errors_preserve_diagnostics_without_started() {
    for (source, marker) in [
        (b"function broken(".as_slice(), "syntax error"),
        (b"error('startup-fault-marker')".as_slice(), "startup-fault-marker"),
    ] {
        let (result, observed) = execute(source, vec![]);
        let error = result.unwrap_err();
        assert!(error.contains("start.mr") && error.contains(marker), "{error}");
        assert!(!error.contains("panic"), "{error}");
        assert!(!observed.started);
    }
}

#[test]
fn event_fault_returns_error_before_pending_pause_can_hang() {
    assert_fault(
        b"function dealevent() error('event-fault-marker') end",
        vec![Event::MouseDown((1.0, 2.0)), Event::AppWillEnterBackground],
        "dealevent", &[],
    );
}

#[test]
fn nil_global_call_preserves_name_and_traceback() {
    let (result, observed) = execute(
        b"function dealevent() MissingFaultSpriteSet() end",
        vec![Event::MouseDown((1.0, 2.0))],
    );
    let error = result.unwrap_err();
    for marker in ["dealevent", "MissingFaultSpriteSet", "nil value", "stack traceback"] {
        assert!(error.contains(marker), "{error}");
    }
    assert!(observed.started);
    assert!(observed.checks < 100);
}

#[test]
fn timer_fault_returns_error() {
    assert_fault(
        b"function tick() error('timer-fault-marker') end; _timerStart(nil, 0, 'tick')",
        vec![], "tick", &[],
    );
}

#[test]
fn suspend_fault_returns_error_without_pause_ack() {
    assert_fault(
        b"function suspend() error('suspend-fault-marker') end",
        vec![Event::AppWillEnterBackground], "suspend", &[],
    );
}

#[test]
fn resume_fault_returns_error_without_resume_ack() {
    assert_fault(
        b"function resume() error('resume-fault-marker') end",
        vec![Event::AppWillEnterBackground, Event::AppDidEnterForeground],
        "resume", &[true],
    );
}

#[test]
fn missing_or_nonfunction_optional_callbacks_remain_successful() {
    for source in [
        b"_timerStart(nil, 0, 'missing_timer')".as_slice(),
        b"dealevent = 42; suspend = false; resume = {}; tick = 'not a function'; _timerStart(nil, 0, 'tick')".as_slice(),
    ] {
        let (result, observed) = execute(source, vec![
            Event::MouseDown((1.0, 2.0)), Event::AppWillEnterBackground, Event::AppDidEnterForeground,
        ]);
        assert_eq!(result, Ok(RunOutcome::Stopped));
        assert!(observed.started);
        assert_eq!(observed.pauses, [true, false]);
    }
}

#[test]
fn protected_errors_and_guest_exit_are_not_runtime_faults() {
    let (result, observed) = execute(
        b"function dealevent() local ok = pcall(function() error('handled') end); assert(not ok); _exit() end",
        vec![Event::MouseDown((1.0, 2.0))],
    );
    assert_eq!(result, Ok(RunOutcome::Exited));
    assert!(observed.started);
    let (result, observed) = execute(b"pcall(_exit)", vec![]);
    assert_eq!(result, Ok(RunOutcome::Exited));
    assert!(!observed.started);
}

#[test]
fn cancelled_event_and_lifecycle_callbacks_are_stopped_not_errors() {
    for (source, events, pauses) in [
        (b"function dealevent() while true do end end".as_slice(), vec![Event::MouseDown((1.0, 2.0))], vec![]),
        (b"function suspend() while true do end end".as_slice(), vec![Event::AppWillEnterBackground], vec![]),
        (b"function resume() while true do end end".as_slice(), vec![Event::AppWillEnterBackground, Event::AppDidEnterForeground], vec![true]),
    ] {
        let (result, observed) = execute(source, events);
        assert_eq!(result, Ok(RunOutcome::Stopped));
        assert!(observed.started);
        assert_eq!(observed.pauses, pauses);
    }
}
