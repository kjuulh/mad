# Decision: close what was set up when startup stops, and observe triggers during setup

Status: proposed, 2026-12-05. Accepted when the maintainer merges it.
Applies from notmad 0.15.0, released together with decision 0001's timeouts. The reference for the shipped behaviour is [`docs/shutdown.md`](../shutdown.md#startup).
Evidence: `crates/mad/tests/startup.rs` (paused time, exact durations), the flipped characterization tests `setup_error_skips_run_and_closes_what_was_set_up` and `token_cancelled_before_run_starts_nothing`, and `sigterm_during_setup_closes_what_was_set_up_and_exits_cleanly` in `crates/mad/tests/signal.rs`, which sends a real SIGTERM.

## Context

Decision 0001 left two startup gaps as known follow-ups (its design's §14):

- **A failed `setup()` closed nothing.** `run()` returned the error at once, so every component whose `setup()` had already succeeded kept whatever it opened there (connections, files, registrations) until the process exited. For a nested `Mad` the process does not exit, so they leaked.
- **Triggers were installed only after setup.** A `shutdown_on` token or future was not looked at until every `setup()` had finished; then every component started and shut down at once. SIGTERM or Ctrl-C during setup met the default signal disposition and killed the process (exit status 143), skipping every `close()`. A slow or hung `setup()` (a database that is not up yet) made both worse.

## Decision

1. **Triggers are installed before setup.** The signal handlers are registered synchronously in `run()`, before the first `setup()`, so a signal that arrives before the watcher task is first polled is still caught. The `shutdown_on` token is the trigger token's parent rather than a watched token, so a token cancelled before `run()` is seen by the first check, whatever order the runtime polls tasks in.
2. **Each `setup()` races the trigger**, trigger first. When the trigger fires, the `setup()` in progress is dropped (as a gate is: dropping is its only cancel), and no component runs. After the last `setup()`, the trigger is checked once more, so components start only if no trigger fired by then.
3. **When startup stops, `close()` runs on exactly the components whose `setup()` finished** (`Ok` or not defined), in **declaration order**, continuing past errors. The component whose `setup()` failed or was dropped is not closed: its `setup()` never finished.
4. **Results.** A setup failure returns the setup error unchanged, or, when a `close()` also fails, an `AggregateError` with the setup error first. A trigger during setup returns `Ok` (or the `close()` errors): a stop was requested, and nothing failed.
5. **Limits.** Stopping startup, by a setup failure or a trigger, is T0: `shutdown_deadline` counts from it and bounds `close()` exactly as in a normal shutdown (skipped if the deadline is within the 100 ms settle time, cut off at T0 + D otherwise). Without a deadline, `close()` is unbounded, as after a normal run, with one exception: after a setup *failure* no trigger has fired yet, so a trigger during that `close()` is the first request to stop, and it ends the close at once (the `close()` in progress is dropped, the rest are skipped and named in a `warn!`). With a deadline the trigger changes nothing there: the deadline counted from the failure is already the earlier bound. The trigger watchers stay alive through that close and are dropped before `close()` on every other path.

## Consequences

- Services that fail to start release what they opened. A nested `Mad` whose parent is cancelled before or during its setup stops cleanly instead of starting everything first.
- **Behaviour changes users will see (0.15):**
  - a `shutdown_on` token cancelled before `run()` now means no `setup()` and no component runs (was: set up, start, shut down at once);
  - SIGTERM or Ctrl-C during setup is a graceful stop and `run()` returns `Ok`, so a typical `main` exits 0 instead of being killed by the signal;
  - a failed setup now calls `close()` on the components already set up, and can return their close errors with it;
  - failing to register the signal handlers is an error from `run()` (was a panic in the watcher task, which left signals silently unhandled).
- `run()` returning `Ok` after a trigger during setup cannot be told apart from a normal run. `run_with_report()` (decision 0001, Q10) tells them apart with `Ended::TriggeredDuringSetup`.

## Not claimed

- A signal that arrives during the `close()` calls after a *trigger* stopped startup, or after a normal run, is a second request to stop and is ignored: notmad's handlers are installed, so the signal no longer kills the process, and without a deadline those `close()` calls are unbounded (a second signal forcing an abort is deferred, decision 0001 Q6). Set `shutdown_deadline` to bound them. After a setup *failure* the first signal ends the close, as decided above.
- `setup()` still has no time limit of its own. A `setup()` that blocks its thread without yielding cannot be dropped, so SIGTERM now waits for it, where before the signal killed the process at once. That is the same limit as an abandoned component.
- A `setup()` dropped mid-way gets no other signal. `Component::setup` documents that it must be cancel-safe or idempotent.

## Alternatives considered

- **Close in reverse setup order** (the RAII instinct). Rejected: setup runs in declaration order, and declaration order is already teardown order in notmad. Stage 0 is the ingress, later stages are its dependencies, and the normal close runs stage 0 first. Reversing would close the dependencies (pool, state backend) before the components that use them. One close order for the whole library: declaration order, restricted to the components set up. Do not "fix" this to reverse order.
- **Let the `setup()` in progress finish, then stop.** Rejected: a hung `setup()` would leave SIGTERM unanswered until SIGKILL. Dropping it is consistent with gates and runs its drop guards.
- **Let components start, then shut down at once** (0.14 for tokens). Rejected: components then race a stop that was requested before they started, and a pre-cancelled token's meaning depended on task scheduling.
- **An unbounded `close()` after a setup failure** (the first draft). Rejected in review: once notmad's signal handlers are installed, SIGTERM no longer kills the process, so a hung `close()` after a failed setup ignored both SIGTERM and the deadline until SIGKILL. Counting the deadline from the failure gives every shutdown path the same bound, and without a deadline a trigger during that close now ends it, since it is the first request to stop (a later review found that the deadline alone left consumers without one exposed to the same hang).
- **Return an error after a trigger during setup.** Rejected: the caller asked to stop; exit codes of services stopped during a slow startup would flip to failure.
- **Close the component whose `setup()` failed.** Rejected: its `setup()` did not finish, so `close()` would run against state it never established. Partial setup is that component's to clean up (on error, or via drop guards when dropped).
