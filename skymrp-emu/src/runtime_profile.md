# Embedded execution profiling (first performance iteration)

Profiling is opt-in and starts after construction of the embedded Environment.
Existing hosts remain source-compatible: `Host::runtime_profiling_enabled()`
defaults to false and `Host::on_runtime_profile()` defaults to a no-op. The
existing million-instruction `on_cpu_progress` API and guest instruction/SVC
counting are unchanged.

## Enable in mrp-vita

- Vita: create an empty `ux0:data/mrp-vita/profile.enable` file before launching
  the guest. Remove it and launch a new worker to disable profiling.
- Native host/probes: set `MRP_EXEC_PROFILE=1` before launching. Any other value,
  or an unset variable, disables profiling.
- The choice is captured once per worker, with `execution profiling enabled=...`
  logged once. It does not inspect files or environment variables on callbacks.
- Compare the same scene/input/timing with profiling off and on to estimate the
  instrumentation's effect; the normal path performs no new profile clock reads.
  Profiling-off workers retain the preexisting million-instruction callback's
  `native_mips_wall` baseline (at least five seconds between lines). That older
  baseline depends on guest instruction progress and may not report while idle.
  Profiling-on workers suppress that old line in favor of the extended sample.

## `perf` fields

| Field | Meaning |
| --- | --- |
| `native_instructions`, `svc` | Cumulative ARM/Thumb steps and SVC steps, including return-to-host SVCs. |
| `instructions_interval`, `svc_interval` | Corresponding interval deltas. |
| `interval_ms` | Actual monotonic wall interval; approximately five seconds, not a fixed denominator. |
| `native_mips_wall` | Interval instructions / wall seconds / 1,000,000. |
| `native_mips_guest_wall` | Interval instructions / exclusive interpreter wall seconds / 1,000,000. Zero if the denominator is zero. |
| `guest_ms` | Time inside native interpreter batches; SVC instruction decoding is here, host dispatch is not. |
| `host_ms` | Remaining runtime time: host dispatch, callbacks, Lua VM, I/O, polling, bookkeeping and profiling overhead. |
| `svc_host_ms` | Exclusive host time with at least one guest SVC handler active. A subset of `host_ms`, NOT another additive bucket. Nested guest calls and explicit sleeps are excluded. |
| `sleep_ms` | Actual wall time in explicit guest sleep and event-loop sleep calls, including oversleep. Stop/poll checks between sleep slices stay in host time. |
| `guest_pct`, `host_pct`, `sleep_pct` | Fractions of the actual wall interval, summing to approximately 100% after rounding. |
| `final` | Final partial interval after ordinary exit, stop or runtime error. Not guaranteed after panic, process abort or construction failure. |
| `thread_cpu` | `unavailable`: these measurements are wall time, not OS thread CPU time. |

## Accounting and delivery

Exactly one of guest, host and sleep is active; their durations sum to the
interval wall duration. SVC nesting depth is maintained separately from the
active category. A host SVC that reenters `run_call` pauses host/SVC accounting
while the nested interpreter runs. A nested SVC's host time is charged once,
not once for every enclosing handler. Returning with cancellation/error also
closes SVC accounting before propagating the original result.

The profiler reads `Instant` at interpreter batch (at most 1000 instructions,
or early SVC return), SVC-dispatch, and explicit-sleep boundaries, never in the
instruction loop. Reporting at CPU boundaries reuses the boundary timestamp.
Event-loop ticks and completed sleep slices also check the time deadline,
independent of the million-instruction notification. Other safe checks, such
as Lua cancellation hooks, poll the clock once per 1024 checks. Logging and
formatting happen only for emitted samples. There is no profiler thread, no
extra sleep, and no change to instruction budgets, input processing, timer
calculation or cancellation semantics.

## Limits and overhead

- Clock reads and duration arithmetic are not free. SVC-heavy programs can
  execute many short batches per second, so boundary profiling may measurably
  slow them down; do not claim negligible overhead before a Vita A/B run.
- Instrumentation overhead and callback logging are included in wall buckets;
  precise clock-boundary overhead may fall in an adjacent category.
- OS preemption and uninstrumented blocking (for example filesystem I/O) are
  charged to the active category. `host_ms` is not pure CPU usage, and
  `native_mips_guest_wall` is not guest hardware MHz or host CPU utilization.
  Portable, verified Vita thread CPU timing is deliberately not assumed.
- Lua VM execution is host time, not native ARM/Thumb execution. A Full Lua
  workload can validly report zero native instructions while remaining busy.
- Package loading before Environment construction and the final reporting
  callback itself are outside the measured run interval.
- Long noncooperative host operations can delay reporting and cancellation;
  reports occur at the next safe boundary, not from an asynchronous timer.
  The five-second cadence is approximate, especially when using throttled Lua
  hooks. Each report uses its actual duration.
- This does not alter interpreter implementation, batch sizes, CPU semantics,
  timer behavior or run scheduling; it supplies evidence for later tuning.
