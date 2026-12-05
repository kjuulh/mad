# Decision: bound each shutdown stage, and always run its pre-stop gate

Status: proposed, 2026-12-05. Not accepted until the maintainer decides the open questions Q1–Q10 at the end of this record.
Released together as 0.15.0 on 2026-12-05 (tag `v0.15.0`); the 0.14.1 split in Q7/Q8 was dropped. A patch release would have reached consumers through `cargo update` with a longer shutdown and no `pre_stop_timeout` to bound it, so the gate fix ships with its opt-out. The 0.14.1 mentions below record the plan as it was decided.
Applies from notmad 0.15.0. The first step, the no-behaviour-change refactor of the shutdown driver, landed with this record; the reference for the shipped behaviour is [`docs/shutdown.md`](../shutdown.md).
The repository had no decision-record format of its own, so this uses context / decision / consequences / alternatives. `lib.rs:N` references are to `crates/mad/src/lib.rs` at 0.14.0 (`264ce37`), before the driver moved to `src/runtime/`.
Evidence: the characterization tests in `crates/mad/tests/characterization.rs` pin the 0.14.0 behaviour described under Context, on paused time with exact durations.

## Context

notmad 0.12–0.14 added ordered stages and per-stage pre-stop gates, but shutdown timing is still shaped by the pre-stage design:

- **One grace for every stage.** `Mad::cancellation` applies to each stage in turn, so N hung stages take N × grace. Observed: 4 × 20 s = 80 s. A service cannot give its buffer-drain stage 30 s and its HTTP stage 5 s. Nor can it state one total budget. canopy-schema-applier computes "15 + 3×20 = 75s" by hand, and forest-server forces both of its stages to 5 s, which cut stage 0's grace from about 110 s.
- **The gate is coupled to stage liveness.** The gate is skipped when every component of its stage has already returned (lib.rs:733). It is abandoned the moment the stage empties during the gate (lib.rs:763), or when every component everywhere has returned (lib.rs:760). A gate guards *external* work (the ALB window, forest's in-flight Terraform releases), so this cuts that work short. forest works around it with `HoldForDrain`, a component that exists only to keep the stage non-empty.
- **Gates are unbounded and run inline**, so a hung gate stalls shutdown (observed: a 3600 s gate takes 3600 s with a 5 s grace), and a panicking gate unwinds out of `run()`.
- **"Force" detaches.** A forced task's `JoinHandle` is dropped, not aborted. The task keeps running through later stages' drains, through `close()`, and past `run()`. It is reported as success.
- The runtime is one 250-line function with four copies of its completion loop; the gate bug came from that duplication.

## Decision

1. **Per-stage limits**, all optional, with defaults that keep today's timing:
   - `Stage::cancellation(Option<Duration>)`: the stage's graceful window. Defaults to `Mad::cancellation`.
   - `Stage::pre_stop_timeout(Duration)`: bounds the gate. Unbounded by default.
   - `Mad::shutdown_deadline(Duration)`: `run()` returns by `D` after the trigger, close included. The hard abort fires at `D − ABORT_SETTLE`, so the settle wait fits inside `D`. Unset by default.
2. **A stage's shutdown is an explicit state machine**: Gate → Drain → Abort → Stopped, each phase with one timer. The run phase then ends by `T0 + Σ(gate_i + grace_i + ABORT_SETTLE)`, or by `T0 + D` once a deadline `D` is set (each phase waits on one timer, so the bound holds phase by phase).
3. **The gate always runs once shutdown reaches its stage**, to completion or to its timeout, whatever its stage's components have done. It is polled inline under `catch_unwind`, so a panic is contained and returned as an `Err`; dropping it is its cancel (the `PreStop` trait is unchanged). The call to `wait()` is inside the guard as well, because a closure gate runs its body there, before any future exists. 0.14.1 has no opt-out: the gate runs its full configured length until `pre_stop_timeout` arrives in 0.15.
4. **On grace expiry, tasks are aborted, not detached.** notmad waits up to `ABORT_SETTLE` (100 ms) for them to unwind, then reports any still running as abandoned. *(Q1)*
5. **Tasks have an owner.** A `JoinSet` plus a root token with a drop guard mean that dropping `run()` aborts every component and watcher.
6. **Outcomes are logged, not new API.** `run()` keeps its error semantics in 0.15. Per-component outcomes (exited, drained, failed, panicked, aborted, abandoned) and gate outcomes are internal; they drive `warn!` lines naming the aborted and abandoned components and any timed-out gate. A public `run_with_report()` is an optional later PR (d). *(Q10; decided 2026-12-05: built in the quality stack's PR 4, see below.)* Forced stops become errors in 1.0. *(Q5)* A second signal forcing a hard abort is deferred. *(Q6)*
7. **Delivery in three PRs**:
   - (a) the supervisor refactor, with no behaviour change, proven by characterization tests written on 0.14.0 first. It carries temporary shims (detach-on-force and the 0.14 gate exits) that the later PRs delete, and it raises the tokio floor from `1` to `1.49`, the oldest version tested: on 2026-12-05 `cargo test --all` passed with tokio 1.49.0 and tokio-util 0.7.18 (tokio-util 0.7.20 needs tokio ≥ 1.51). CI tests the locked tokio 1.54.1; nothing older than 1.49 was tried;
   - (c) the gate fix, released with (a) as 0.14.1 (changelog: Fixed, Changed, and a note on the internal refactor);
   - (b) the timeouts and abort, released as 0.15.0;
   - (d) optional, if asked: the public report.

   (c) lands before (b). *(Q7)*

## Consequences

- forest-server drops `HoldForDrain` and can raise stage 0's grace back up, independently of stage 1's `EXIT_MARGIN`. Its budget becomes one `shutdown_deadline` instead of arithmetic across three constants. It keeps `CloseClaims` and its SIGTERM-relative drain window, because gates still start only when their stage is reached.
- Multi-stage services that set `.cancellation` (about 30 repos, all on 0.14.0) can state one total budget with `shutdown_deadline`. The grund rust-service skill should then recommend it in place of "set `.cancellation` inside the kubelet grace", which is N × grace in practice.
- A nested `Mad` (canopy-commands) is stopped for real when its parent aborts it.
- Behaviour changes that users will see:
  - 0.14.1, with no opt-out: a gate on an already-empty stage now takes its full length, including after a crash;
  - 0.15: a forced component is dropped at its next `.await` instead of running on, so components forced mid-write need a longer stage grace. forest #405's accepted "keeps running detached" behaviour ends;
  - 0.15: dropping the `run()` future stops the components;
  - 0.14.1: a gate panic becomes an `Err`;
  - 0.15: `TopologyStage` gains fields and becomes `#[non_exhaustive]`. The output stays byte-identical unless a stage overrides its grace or gate timeout.
- A task blocking its worker thread still cannot be stopped. It is now *named* as abandoned instead of reported as success.
- Startup, the `Component` and `PreStop` signatures, setup, and "any component returning shuts down the process" are unchanged.

## Alternatives considered

- **Keep one global grace and document "self-bounding" gates** (status quo). Rejected: consumers already work around it (`HoldForDrain`, hand-computed budgets), and the latent N × grace overrun is invisible.
- **Only a total deadline, no per-stage grace.** Rejected as the only knob: a deadline loses ordering when it fires, which is right for a SIGKILL backstop but wrong as the normal way to bound one slow stage.
- **Start every gate at the trigger, concurrently.** Rejected: it is a different model, consumers built on sequential gates (forest counts its window from SIGTERM itself), and it does not fix the liveness coupling on its own.
- **Make a gate skip when its stage is empty, but document it.** Rejected: the gate's purpose (external in-flight work) is independent of the stage's components; documenting the coupling keeps the trap.
- **Per-component timeouts.** Rejected: the stage is the unit of ordering; a per-component limit within a stage adds a knob without a use case.
- **Make forced stops an error now (0.15).** Deferred to 1.0: it changes exit codes for about 35 services at once, and belongs with the other planned 1.0 breaks (#68).
- **A public shutdown report in 0.15.** Deferred to an optional PR (d): it would be most of 0.15's new public surface, nobody has asked for it, and `warn!` lines already name what was abandoned.
- **Spawn each gate as a task.** Rejected: `PreStop::wait(&self)` borrows, so spawning would need `Arc<dyn PreStop>`. Inline `catch_unwind` contains panics the same way.
- **`shutdown_deadline` returning by `D + ABORT_SETTLE`.** Rejected: consumers budget against SIGKILL deadlines and should not have to subtract a hidden 100 ms.

## Where the build differs from the design (0.15)

Recorded when the timeouts landed (`feat(shutdown): bound each stage with its own grace, gate timeout and a total deadline`):

- **`TopologyStage::grace` is the stage's *effective* grace** (its own override, else `Mad::cancellation`; `None` waits forever), not "`None` unless overridden". `Stage::cancellation(None)` is an override too, so "unset" and "wait forever" both needed a value; a nested `Option` in a public field was rejected in review. A private flag records whether the stage overrides, and only then do the JSON (`"grace_ms"`, `null` for forever) and the diagram (`[grace 5s]`, `[grace unbounded]`) show it.
- **`hard` is a timer, not a token.** Every wait in the driver races `sleep_until(T0 + D − ABORT_SETTLE)` directly. That is the same guarantee without a task to cancel a token. `life` is a token, as designed: it is what a dropped `run()` cancels.
- **`run()` returns *by* T0 + D, and often before it.** The settle wait after `hard` ends as soon as every aborted component has unwound, as a stage's abort does. A run where everything unwinds returns at T0 + D − 100 ms; only a component that cannot be aborted holds it to exactly T0 + D. The test plan's "returns at exactly 30 s" is therefore asserted as 29.9 s on the paused clock, and as ≤ D in the random-configuration test.
- **Close is also skipped when the run phase ends in the instant `hard` fires**, since no settle time is left for it.
- **The abort warning for a stage and the abandoned test are one test.** A blocked thread needs a real-time runtime, so the warning naming an abandoned component is checked in the one `multi_thread` test; the paused-time tests check the aborted names.

## Open questions (decisions for the maintainer)

The Advisor column is an independent design review's position on each recommendation.

| # | Question | Recommendation | Advisor |
|---|---|---|---|
| Q1 | On grace expiry, abort tasks (0.15) or keep detaching? | **Abort.** Detach breaks stage ordering and leaks past `run()`. No opt-out until someone needs one. The 0.15 notes say forest's accepted "keeps running detached" ends. | Agree |
| Q2 | Run a gate even when the shutdown was triggered by a crash, or when its stage is empty? | **Yes, always.** The gate guards external work, not the stage's own components. No opt-out in 0.14.1; from 0.15, `pre_stop_timeout` bounds it. | Agree (with the no-opt-out wording) |
| Q3 | Bound `close()`? Today it is unbounded and sequential, and the first error skips the rest. | Cover it with `shutdown_deadline` only (skip on expiry). Separately, make close continue past an error and aggregate all errors: a `fix:` commit in (b). | Agree |
| Q4 | `ABORT_SETTLE`: constant or knob, and what value? | Constant, 100 ms, documented, counted **inside** `D` (`hard` fires at `D − ABORT_SETTLE`). A knob only on request. | Agree |
| Q5 | Make forced/abandoned an `Err` from `run()`? | Not in 0.15 (exit codes of ~35 services). Yes in 1.0, together with the planned `signals` default flip (#68) and `#[non_exhaustive] MadError`. | Agree |
| Q6 | A second SIGTERM or Ctrl-C during shutdown: jump to the hard deadline (abort everything now)? | **Defer.** It is not in the brief, it changes behaviour for every Ctrl-C user, and under ECS or k8s it never fires (one SIGTERM, then SIGKILL). A cheap follow-up once the `hard` token exists. | Defer (changed from "yes, in (b)") |
| Q7 | PR order: timeouts (b) before the gate fix (c), or the other way round? | **a → c → b.** (c) is small, removes forest's `HoldForDrain`, and ships as 0.14.1 without waiting on the API review of (b). | Agree |
| Q8 | Gate fix as a patch (0.14.1) even though it lengthens some shutdowns? | Yes. It is the documented intent ("keep the stage serving until the gate resolves"), and the longer shutdown is bounded by the user's own gate. The changelog has both "Changed" and "Fixed" (§11). | Agree |
| Q9 | Should gates instead all start at the trigger, running concurrently and each gating only its own stage's drain? | No. Sequential is the model consumers have built on (forest counts from SIGTERM itself). `shutdown_deadline` covers "a budget from the trigger". | Agree |
| Q10 | Public per-component shutdown report (`run_with_report` + `#[non_exhaustive]` outcome types)? | **Defer to optional PR (d).** In 0.15, outcomes are internal and drive `warn!` lines naming aborted and abandoned components. That keeps 0.15's public additions to three methods plus topology fields. | Defer (new). **Decided 2026-12-05: build it** (the maintainer's "excellent lifecycle manager" scope): one method, `Mad::run_with_report() -> RunReport`, with `run()` defined as its `into_result()`; `#[non_exhaustive]` types `RunReport`, `Ended`, `ComponentReport`, `ComponentOutcome`, `CloseOutcome`, `GateReport`, `GateOutcome`; outcomes recorded where the warnings come from. Ships in the 0.15.0 batch. |
