# Embedded execution and cancellation

Build with `--no-default-features --features embedded`. `run_hosted` remains a
blocking, single-owner entry point returning `Result<RunOutcome, String>`.
Default desktop feature selection and desktop guest exit behavior are unchanged.

## Terminal control flow

Host cancellation (`should_stop` or `Event::Quit`) is sticky. CPU batches,
syscall dispatch/return, nested guest calls and guest sleep propagate a typed
internal `CallResult`. A cancelled call does not read or fabricate a guest return
value. Guest call frames restore the host's PC/LR/SP bookkeeping on cancellation,
but no caller resumes guest execution. Embedded guest `mr_exit` without restart
is also terminal, producing `RunOutcome::Exited` before executing another guest
instruction. Startup exit does not call `on_started`.

All guest call sites in DSM and Mythroad propagate cancellation, including loader,
event, timer, pause/resume, stop/exit-event and extension callbacks. The exported
guest sleep checks cancellation in slices of at most 16 ms. Host callbacks must
remain bounded: blocking host I/O cannot be preempted by the core.

`Host::on_paused(&mut self, paused: bool)` defaults to no-op. It reports an actual
DSM pause/resume state transition **after** the associated guest callback has
returned. Repeated state requests do not notify twice; interrupted callbacks do
not notify completion. Events can be collected while guest code is running but
pause/resume is dispatched only at the top-level event-loop boundary, never by
reentering a deep guest call. A guest that never reaches that boundary may still
be stopped, but cannot be safely paused by a lifecycle event.

## Abort builds and faults

Normal exit and host cancellation do not unwind and work with `panic=abort`.
Undefined instructions, invalid guest memory, assertions, host callback panics,
and other existing emulator faults can still panic. **Abort-profile builds
cannot recover these faults**: the process terminates. Unwind builds catch panics
at `run_hosted` and return an error; allocation aborts and native faults are never
recoverable. This is not a security sandbox.

The hosted entry point selects Mini when cfunction.ext/logo.ext exists (including
hybrid packages), otherwise Full for start.mr when built with `lua`. Without that
feature it returns an explicit unsupported-runtime error. Embedded Lua uses an
instruction hook every 1000 VM instructions to propagate a host stop via a Lua
error, not a Rust panic. This covers ordinary startup/timer loops; it is not a
sandbox against malicious pcall loops or blocking native I/O. Nested native-to-Lua
access while Environment is exclusively borrowed is rejected rather than aliased.
Lua Mythroad compatibility remains partial; API availability is not guaranteed.

## Real fixture verification

```
cargo test --no-default-features --features embedded
RUSTFLAGS='-C panic=abort' cargo build --no-default-features --features embedded --example hosted_abort_probe
RUSTFLAGS='-C panic=abort' cargo run --no-default-features --features embedded --example hosted_abort_probe
```

The independent executable is necessary because stable Rust's test harness does
not support abort tests. Its self-authored ARM package exercises real loader/SVC
execution, normal exit followed by a forbidden trap, and nested stop callbacks
cancelled before their caller can continue. Unit fixtures additionally verify
pause/resume callback completion ordering, deferred startup pause, and cancelled
pause without false completion notification. Frame markers use `mr_draw_bitmap`
rather than `_DispUpEx`, which intentionally suppresses frames while paused.
