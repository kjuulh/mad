# Fit shutdown inside a kill deadline

Your platform sends SIGTERM, waits a fixed time, then sends SIGKILL: ECS waits `stopTimeout` (30 s by default, at most 120 s on Fargate), Kubernetes waits `terminationGracePeriodSeconds` (30 s by default). Anything still running at the kill is cut off out of order, and `close()` never runs. This guide sets notmad's limits so it stops everything in order before that happens. What each limit does exactly is in the [shutdown reference](../shutdown.md).

## 1. Set the deadline from the kill deadline

```rust
app.shutdown_deadline(Duration::from_secs(100)); // ECS stopTimeout = 120 s
```

`shutdown_deadline` counts from the trigger (SIGTERM, or a failed or interrupted startup) and covers every gate, every drain and every `close()`. The 100 ms notmad waits for aborted components to unwind is inside it. Leave slack below the kill deadline for what happens outside `run()`: flushing telemetry, the runtime shutting down, and the platform's own signal delivery. Ten to twenty percent is a reasonable start.

## 2. Give each stage the grace it needs

```rust
app.cancellation(Some(Duration::from_secs(5)))             // the default for every stage
    .add(stage(http).drain_after(Duration::from_secs(20)))   // ingress: 20 s gate, then 5 s
    .add(stage(buffer).cancellation(Some(Duration::from_secs(30)))) // the flush needs time
    .add(stage(db_pool));                                     // 5 s
```

A stage's grace starts when its token is cancelled, after its gate. Stages run one after another, so the run phase takes at most the sum over stages of gate + grace + 100 ms: here (20 + 5) + 30 + 5 s plus 0.3 s, about 60 s. Every `close()` comes after that, and nothing bounds it but the deadline, so this plan leaves about 40 s of the 100 s for closing pools, flushing clients and the like. A slow `close()` is the usual reason a deadline fires; plan for it. The deadline is the backstop, not the plan.

## 3. Bound gates that wait on something external

```rust
app.add(stage(jobs_api).pre_stop(wait_for_jobs).pre_stop_timeout(Duration::from_secs(60)));
```

A stage has one gate: `drain_after` is a `pre_stop` gate too, so a later `pre_stop` on the same stage replaces it.

A gate starts when shutdown **reaches its stage**, not at SIGTERM. A window that must count from SIGTERM itself (for example "keep serving until 20 s after SIGTERM, whatever the earlier stages did") is yours to compute inside the gate; put the deadline behind it as the backstop.

## 4. Check what a deadline cut short

When the deadline fires, notmad gives up on ordering: it drops the current gate, skips later gates, aborts every component still running, and skips `close()` (one already running is cut off). None of that is an error from `run()`; `warn!` lines name what happened, for example:

```text
shutdown deadline reached during the pre-stop gate
shutdown deadline reached; aborted every component still running aborted=[..] abandoned=[..]
shutdown deadline reached; close() skipped not_closed=[..]
```

The [reference](../shutdown.md#reporting) lists every one. To act on them in code (an exit code, an alert), call `run_with_report()` instead of `run()` and read `deadline_reached`, `is_clean()` and the per-component outcomes.

Seeing these in production means the plan did not fit the deadline. Bound what was unbounded (give the gate a timeout, give a `None` grace a value), or shorten a stage's grace. If the work really needs more time, raise the platform's kill deadline and `shutdown_deadline` together. Run [`examples/shutdown_timeouts`](../../crates/mad/examples/shutdown_timeouts/main.rs) to watch each limit fire.
