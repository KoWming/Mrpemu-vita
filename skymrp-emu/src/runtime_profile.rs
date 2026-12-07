//! Embedded wall-time accounting, never an instruction-level instrumentation hook.
//!
//! Only one mode is charged at a time. SVC depth is independent of mode so a
//! handler that reenters the interpreter (or sleeps) never charges that time to
//! host/SVC as well. Lua execution belongs to host, not native guest time.
use std::time::{Duration, Instant};

/// One disjoint runtime interval, delivered approximately every five seconds.
/// Times are elapsed wall time, NOT thread CPU consumption: preemption/blocking
/// is charged to the active category. `guest + host + sleep == wall`;
/// `svc` is a subset of `host`, not another additive category.
#[derive(Clone, Copy, Debug, Default)]
pub struct RuntimeProfile {
    pub wall: Duration,
    /// Time inside native ARM/Thumb interpreter batches (including SVC decode).
    pub guest: Duration,
    /// Everything else: dispatch, callbacks, Lua, I/O, polling and profiling.
    pub host: Duration,
    /// Exclusive host time while one or more guest SVC handlers are active.
    pub svc: Duration,
    /// Actual elapsed time in explicit guest/event-loop thread sleeps.
    pub sleep: Duration,
    pub instructions: u64,
    /// Includes return-to-host SVC instructions, which have no host handler.
    pub svc_instructions: u64,
    pub total_instructions: u64,
    pub total_svc: u64,
    /// Final partial interval on regular exit/stop/error; not guaranteed on panic.
    pub final_sample: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode { Host, Guest, Sleep }

pub(crate) struct Profiler {
    last: Instant,
    interval_start: Instant,
    mode: Mode,
    svc_depth: usize,
    sample: RuntimeProfile,
    previous_instructions: u64,
    previous_svc: u64,
}

impl Profiler {
    pub(crate) fn new(now: Instant) -> Self {
        Self { last: now, interval_start: now, mode: Mode::Host, svc_depth: 0,
            sample: RuntimeProfile::default(), previous_instructions: 0, previous_svc: 0 }
    }

    fn charge(&mut self, now: Instant) {
        let elapsed = now.duration_since(self.last);
        match self.mode {
            Mode::Guest => self.sample.guest += elapsed,
            Mode::Sleep => self.sample.sleep += elapsed,
            Mode::Host => {
                self.sample.host += elapsed;
                if self.svc_depth != 0 { self.sample.svc += elapsed; }
            }
        }
        self.last = now;
    }

    pub(crate) fn switch(&mut self, mode: Mode, now: Instant) {
        self.charge(now);
        self.mode = mode;
    }

    pub(crate) fn enter_svc(&mut self, now: Instant) {
        self.charge(now);
        self.svc_depth += 1;
    }

    pub(crate) fn leave_svc(&mut self, now: Instant) {
        self.charge(now);
        debug_assert!(self.svc_depth != 0);
        self.svc_depth -= 1;
    }

    pub(crate) fn sample_at_boundary(&mut self, instructions: u64, svc: u64) -> Option<RuntimeProfile> {
        // Reuse the timestamp already read when leaving the CPU batch.
        self.sample(self.last, instructions, svc, false)
    }

    pub(crate) fn sample(&mut self, now: Instant, instructions: u64, svc: u64,
                         final_sample: bool) -> Option<RuntimeProfile> {
        if !final_sample && now.duration_since(self.interval_start) < Duration::from_secs(5) {
            return None;
        }
        self.charge(now);
        let mut sample = std::mem::take(&mut self.sample);
        sample.wall = now.duration_since(self.interval_start);
        sample.instructions = instructions - self.previous_instructions;
        sample.svc_instructions = svc - self.previous_svc;
        sample.total_instructions = instructions;
        sample.total_svc = svc;
        sample.final_sample = final_sample;
        self.interval_start = now;
        self.previous_instructions = instructions;
        self.previous_svc = svc;
        Some(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(n: u64) -> Duration { Duration::from_millis(n) }

    #[test]
    fn reentrant_svc_guest_and_sleep_are_exclusive() {
        let start = Instant::now();
        let mut p = Profiler::new(start);
        p.switch(Mode::Guest, start + ms(1));
        p.switch(Mode::Host, start + ms(3));
        p.enter_svc(start + ms(3));
        p.switch(Mode::Guest, start + ms(7)); // nested run_call
        p.switch(Mode::Host, start + ms(12));
        p.enter_svc(start + ms(12)); // nested handler
        p.switch(Mode::Sleep, start + ms(18));
        p.switch(Mode::Host, start + ms(25));
        p.leave_svc(start + ms(33));
        p.leave_svc(start + ms(42));
        p.switch(Mode::Guest, start + ms(43));
        p.switch(Mode::Host, start + ms(53));
        let sample = p.sample(start + ms(54), 123, 4, true).unwrap();
        assert_eq!(sample.guest, ms(17));
        assert_eq!(sample.sleep, ms(7));
        assert_eq!(sample.host, ms(30));
        assert_eq!(sample.svc, ms(27)); // nested 6+8 charged once, not twice
        assert_eq!(sample.guest + sample.host + sample.sleep, sample.wall);
        assert_eq!((sample.instructions, sample.svc_instructions), (123, 4));
    }

    #[test]
    fn time_deadline_is_independent_of_instructions_and_keeps_active_svc() {
        let start = Instant::now();
        let mut p = Profiler::new(start);
        p.enter_svc(start);
        assert!(p.sample(start + ms(4999), 0, 0, false).is_none());
        let first = p.sample(start + ms(5000), 2, 1, false).unwrap();
        assert_eq!((first.host, first.svc, first.wall), (ms(5000), ms(5000), ms(5000)));
        p.switch(Mode::Guest, start + ms(6000));
        p.switch(Mode::Host, start + ms(7000));
        p.leave_svc(start + ms(8000));
        let second = p.sample(start + ms(10000), 5, 2, false).unwrap();
        assert_eq!((second.guest, second.host, second.svc), (ms(1000), ms(4000), ms(2000)));
        assert_eq!((second.instructions, second.svc_instructions), (3, 1));
        assert_eq!(second.total_instructions, 5);
        assert!(!second.final_sample);
    }
}
