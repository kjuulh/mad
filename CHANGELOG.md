# Changelog
All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.15.1] - 2026-12-24

### Docs
- say a nested Mad's 100 ms default grace runs before the parent's
  nest-a-mad.md gave the parent stage 30 s and the child no cancellation, so
  on 0.15 the child aborts its components 100 ms after the parent reaches the
  stage and the parent's 30 s is never used. On 0.14 that was harmless (the
  components were detached, not stopped), which is why 0.15.0's migration
  notes missed it. canopy-commands shipped exactly this shape and would have
  dropped every in-flight command at 100 ms (understory-io/canopy-util-rs#56).
  
  The how-to now sets cancellation(None) in the example, states the rule
  (inherit when the child is one stage without close(); otherwise stage
  graces plus a shutdown_deadline under the parent's grace), and says a
  library exposing a nested Mad as a Component ties its users to its notmad
  minor version. CHANGELOG [Unreleased] gains the missing migration bullet.
  
  What does not change: no code or API; the nested example already sets its
  own stage grace.
- pin the shutdown reference link to v0.15.0 and date the 0.15.0 release
  The crate docs linked the repository root, so a reader of the docs.rs
  page had to find docs/shutdown.md themselves and would land on whatever
  main holds, not the text that matches the version they read. The link
  now points at docs/shutdown.md under the v0.15.0 tag. Decision 0001's
  status note gains the release date and tag.
  
  What does not change: any code or public API.
  
  Verified rather than reasoned: the tag URL returns 200; cargo doc with
  -D warnings passes.

### Fixed
- *(deps)* update rust crate thiserror to v2.0.24 (#110)
- *(deps)* update rust crate thiserror to v2.0.22 (#109)
- *(deps)* update rust crate rand to v0.10.5 (#104)

### Other
- *(deps)* update rust crate tokio to v1.55.0 (#108)
- *(deps)* update rust crate libc to v0.2.192 (#107)
- *(deps)* update tokio-tracing monorepo (#106)
- *(deps)* update rust crate tokio to v1.54.2 (#105)

### Docs
- Migration from 0.14, missing from 0.15.0's notes: a nested `Mad` left at the
  default grace now aborts its components 100 ms after the parent reaches its
  stage. In 0.14 they were detached and kept running. Set the child's grace, or
  use `cancellation(None)` to inherit the parent's. `docs/how-to/nest-a-mad.md`
  now says so, and that a library exposing a nested `Mad` as a `Component` ties
  its users to its notmad minor version.

## [0.15.0] - 2026-12-05

### Added
- `Mad::run_with_report()`: runs exactly as `run()` and returns a `RunReport`
  with `run()`'s result, why the run ended (`Ended`), every component's
  outcome (`Exited`, `Drained`, `Failed`, `Panicked`, `Aborted`, `Abandoned`,
  `NotStarted`) and `close()` outcome, every gate's outcome, whether the
  deadline cut anything short, and `is_clean()`. It is how a process can act
  on what `run()` only logs (aborted or abandoned components, a deadline that
  fired), and tells a trigger during setup apart from a clean run. All new
  types are `#[non_exhaustive]`.
- Per-stage shutdown limits, all optional, with defaults that keep 0.14's timing:
  - `Stage::cancellation(Option<Duration>)`: the stage's own grace. A stage
    without it inherits `Mad::cancellation`, as before; `None` waits forever.
  - `Stage::pre_stop_timeout(Duration)`: drops the stage's pre-stop gate after
    this long, then the stage drains with its full grace. Gates stay unbounded
    without it.
  - `Mad::shutdown_deadline(Duration)`: `run()` returns at most this long after
    shutdown is triggered, across every stage and `close()` (a gate or `close()`
    that blocks its thread without yielding can still overrun it). When it is reached,
    the current gate is dropped, later gates are skipped, every component still
    running is aborted, and `close()` is skipped. The 100 ms notmad waits for
    aborted components to unwind is inside the deadline, not added to it.
- `TopologyStage::grace` (the stage's effective grace: its own, or
  `Mad::cancellation`; `None` waits forever) and `TopologyStage::pre_stop_timeout`.
  The topology's JSON (`grace_ms`, `pre_stop_timeout_ms`) and diagram
  (`[grace 5s]`, `[gate ≤ 30s]`) show them only for stages that set them, so the
  output for an existing configuration is byte-identical.
- `#[must_use]` on the `Stage` builder methods and `stage()`, and on
  `Mad::builder`, `Mad::topology`, `Topology::to_json`, `ComponentInfo::new`,
  `SharedComponent::info` and `AggregateError::{get_errors, take_errors}`.
  Discarding one (for example `stage(x).cancellation(..)` without passing the
  result on) was a silent bug; it is now a compiler warning.
- `warn!` lines that name the components aborted or abandoned at a grace or the
  deadline, gates that timed out or were skipped, and components whose `close()`
  the deadline skipped. See `docs/shutdown.md`.

### Fixed
- A failed `setup()` closes the components already set up. Before, `run()`
  returned the error at once and every component whose `setup()` had succeeded
  kept what it opened. `close()` now runs on exactly the components whose
  `setup()` finished, in declaration order (not on the failing one); the setup
  error is returned as before, together with any `close()` errors in an
  `AggregateError`. See `docs/decisions/0002`.
- A shutdown trigger during setup is observed. The triggers are installed
  before the first `setup()`; when one fires, the `setup()` in progress is
  dropped, no component runs, the components already set up are closed, and
  `run()` returns `Ok`. `shutdown_deadline` counts from the trigger, or from a
  setup failure, and bounds those `close()` calls. Without a deadline, a
  trigger during the `close()` calls after a setup failure stops them, so
  SIGTERM is never swallowed by a hung `close()` there.
- Failing to register the SIGTERM/Ctrl-C handlers is an error from `run()`.
  Before, a SIGTERM registration failure panicked inside the watcher task
  (signals then went unhandled), and a Ctrl-C registration failure shut the
  service down as soon as it started.
- `close()` runs on every component even when an earlier one fails. Before, the
  first failing `close()` skipped every component after it. A single close error
  is returned as before; several are returned together as an `AggregateError`.
- A stage's pre-stop gate now always runs once shutdown reaches the stage. Before, it
  was skipped when every component of the stage had already returned, and abandoned
  as soon as the stage emptied during the gate (or every component in every stage had
  returned). Components that only existed to keep a gated stage non-empty (forest's
  `HoldForDrain`) can go.
- A panicking pre-stop gate no longer unwinds out of `Mad::run`; it is reported as an
  error and the stage still drains.
- A panicking `setup()`, `close()` or `info()` no longer unwinds out of
  `Mad::run`; it is returned as an error (`RunError("component setup
  panicked: …")`, `… close panicked: …`, `… info panicked: …`) and the
  components already set up are still closed. A panicking `close()` no longer
  skips the components after it. Every component's `info()` is read once,
  before setup, so a panicking one stops `run()` before anything is set up,
  with an error naming its stage and position. Before, a panicking `info()`
  could make `run()` hang (when a later stage was still running), swallow the
  panic and return `Ok`, or unwind when the debug topology log or a trace line
  was enabled.

### Changed
- **SIGTERM or Ctrl-C during setup is a graceful stop.** Before, the default
  signal disposition killed the process (exit status 143) and skipped every
  `close()`; now `run()` returns `Ok`, so a typical `main` exits 0. A `setup()`
  that blocks its thread without yielding now holds off the signal until it
  finishes or the process is killed.
- **A `shutdown_on` token cancelled before `run()` means nothing starts**: no
  `setup()` runs and `run()` returns `Ok`. Before, every component was set up
  and started, then shut down at once. Likewise a `shutdown_on_future` future
  that resolves during setup now stops startup; before, it was first polled
  after setup.
- **A component still running when its stage's grace runs out is aborted, not
  detached.** It is dropped at its next `.await`, so its drop guards run, and the
  next stage starts only once it has unwound (or after 100 ms, if it blocks its
  thread and cannot be aborted; it is then logged as abandoned). Before, it kept
  running through later stages' drains, `close()` and past `run()`, reported as
  a success. This ends the "keeps running detached" behaviour that forest #405
  accepted. An abort is still not an error from `run()`.
- **Dropping the `run()` future stops the components**: their tokens are
  cancelled and their tasks aborted. Before, they kept running, unowned. A
  nested `Mad` run inside a component now stops when that component is aborted.
- The trigger watchers stop when `run()` returns, so a `shutdown_on_future`
  future that has not resolved by then is dropped instead of polled forever.
- `Topology` and `TopologyStage` are `#[non_exhaustive]`. Building them with a
  struct literal no longer compiles; reading their fields is unaffected.
- Shutdown can take longer: a gate on a stage whose components have already returned,
  or return while it waits, now runs for its full configured length, including after a
  component crash (e.g. an ingress stage's `drain_after` window after its server
  died). Bound it with `Stage::pre_stop_timeout` if that is unwanted.
- `Mad::run` returns `Err` (not a panic) when a pre-stop gate panics:
  `RunError("pre-stop gate panicked: …")`, alongside any component errors.
- Log targets are now module paths under `notmad::` (for example
  `notmad::runtime::stage`) instead of `notmad`. Prefix filters such as
  `RUST_LOG=notmad=debug` are unaffected; only an exact match on the target
  `notmad` changes.
- The minimum tokio version is 1.49 (was any 1.x).
- Internal: the shutdown driver was restructured into a supervisor with
  per-stage phases. It changes no behaviour beyond the entries above;
  characterization tests pin the 0.14.0 behaviour.

### Migration
- A test or nested `Mad` that cancelled its `shutdown_on` token before `run()`
  to get "start, then shut down at once" now starts nothing. Cancel the token
  from a component's `run()` instead: that is the only trigger guaranteed to
  fire after startup (a short sleep races a slow `setup()`).
- A `setup()` that must not be interrupted half-way should be cancel-safe or
  idempotent: it is now dropped when shutdown is triggered during startup.
- A component that relied on running past its stage's grace (finishing a write
  after being "forced") is now dropped at its next `.await`. Give its stage a
  grace long enough for the work: `stage(c).cancellation(Some(..))`.
- If you computed a shutdown budget by hand (`gate + stages × grace`), set
  `Mad::shutdown_deadline` below your kill deadline instead, and give each stage
  only the grace it needs.
- Code that builds a `Topology` or `TopologyStage` with a struct literal must
  get it from `Mad::topology()` instead.
- Tests that compare `Topology` output exactly change only once a stage calls
  `Stage::cancellation` or `Stage::pre_stop_timeout`.

## [0.14.0] - 2026-07-07

### Added
- opt-out OS signal handling + external shutdown triggers (#69)

### Other
- clone over public git.kjuulh.io instead of internal host (#70)

### Added
- `Mad::signals(bool)` toggles the built-in OS signal handler (SIGTERM / Ctrl-C).
  **Enabled by default** (backwards-compatible). Disable it for a *nested* `Mad`
  — one run as a component inside another `Mad` — so the two don't both trap the
  process signals and race; drive the inner one from its parent instead.
- `Mad::shutdown_on(CancellationToken)` and `Mad::shutdown_on_future(impl Future)`
  begin ordered shutdown when the token is cancelled / the future resolves — in
  addition to (or, with `signals(false)`, instead of) OS signals. The future
  form mirrors axum's `with_graceful_shutdown` and is bridged to a token
  internally; use it to drive a nested `Mad` from its parent's cancellation.

### Deprecated / planned breaking change
- `signals(true)` is the default only for backwards compatibility. A `Mad`
  embedded as a component (the common case) should not trap process signals —
  the top-level `Mad` should. **The next breaking release (1.0) should flip the
  default to signals *off***, with the process's outermost `Mad` opting in via
  `signals(true)`. Tracked in issue #68.

## [0.13.0] - 2026-07-07

### Added
- per-stage pre-stop gate for graceful edge draining (#66)

### Added
- Per-stage **pre-stop gate** for graceful edge draining. `stage(x).drain_after(d)`
  keeps a stage *serving* for `d` after shutdown begins, before its components are
  asked to drain — sized to the ALB/ECS deregistration window so already-routed /
  in-flight requests still land on a live listener (ECS deregisters the target and
  drives the load balancer's connection draining out of band; the app just has to
  stay up long enough). After the delay the stage drains as usual, with the
  force-timeout as the backstop.
- `Stage::pre_stop(impl PreStop)` for an arbitrary async gate, not just a fixed
  delay: `PreStop` is implemented for any `Fn() -> Future<Output = ()>` (so a
  closure works directly) and for the provided `DrainAfter(Duration)`. Use it to
  wait on an in-flight counter reaching zero, an external signal, target-health
  polling, etc. The gate must be self-bounding — the force-timeout only applies
  once draining has begun.
- The shutdown [`Topology`] now surfaces each stage's pre-stop gate: a
  `pre_stop: Option<String>` label on `TopologyStage`, shown in the diagram
  (`[drain-after 20s]`) and JSON (`"pre_stop": "drain-after 20s"`).

## [0.12.0] - 2026-07-07

> Released as 0.12.0 rather than 0.11.0: crates.io already had a `notmad 0.11.0`
> (published ahead of the git tags), so this staged-shutdown release takes the
> next free version. There is no 0.11.0 on crates.io that contains this feature.

### Added
- ordered staged graceful shutdown (add + IntoStage) (#62)
  Shutdown is now staged and ordered. `Mad::add` takes an `IntoStage` — a single
  component (a component is itself a one-member stage), or several grouped into one
  parallel stage with `stage(a).and(b).and_fn(..)`. Each `add` call is its own
  stage; stages drain in declaration order (outermost/ingress first), each fully
  before the next is cancelled, so an ingress stage finishes its in-flight work
  while the resources it depends on stay alive. Startup stays concurrent.
  
  Additive, not a breaking change: existing `add(component)` calls keep compiling
  and behaving as before, since a lone component is treated as a one-member stage.
  `and` lives on `Stage` (reached via `stage(..)`), not on components, so a lone
  component and a stage-of-components stay distinct. This is the inverse of
  go-garden's `Add` (setup add-order, teardown reverse): here add order *is* drain
  order. The combinator style mirrors mire-sagas.
  
  Components that must shut down together (the old all-at-once behaviour) go in one
  stage — `add(stage(a).and(b).and(c))`.
  
  - new `Stage` + `stage()` + `IntoStage`; `add` takes `impl IntoStage`.
  - `Mad::topology()` -> `Topology`: stages in drain order; render as a nested
  diagram (Display) or JSON (to_json), also logged at debug in run(). Mirrors
  go-garden's service-flow graphic.
  - pressure tests (ordering proven): strict N-stage order; parallel-in-stage +
  next-waits-for-all; dependency-stays-alive-during-drain; unresponsive stage
  force-stopped then next proceeds; topology shape/JSON; and an in-process
  ALB/ECS load test (24 clients, 0 dropped + correct order).
  - `staged_shutdown_demo` bin + `tests/signal.rs`: a real process driven with
  real SIGTERM / SIGKILL, asserting the OS signal path, ordered drain, honored
  pre-stop delays, zero dropped requests, and exit codes.
  - `staged_shutdown` example prints the topology and hammers ingress under load.
  - drive-by: fix existing examples/tests for rand 0.10.
  - bump 0.11 -> 0.12.
- bump v0.11
- replace async-trait with erased box type

### Fixed
- *(deps)* update rust crate rand to v0.10.2 (#63)
- *(deps)* update rust crate rand to v0.10.1 (#56)
- *(deps)* update rust-futures monorepo to v0.3.32 (#50)
- *(deps)* update rust crate rand to 0.10.0 (#49)
- *(deps)* update rust crate thiserror to v2.0.18 (#46)
- *(deps)* update rust crate tokio-util to v0.7.18 (#45)

### Other
- cuddle-please release + crates.io publish pipelines (#65)
- add Woodpecker pipeline (fmt, clippy, test, build) (#64)
- *(deps)* update rust crate anyhow to v1.0.103 (#61)
- *(deps)* update rust crate tokio to v1.52.3 (#60)
- *(deps)* update rust crate tokio to v1.52.2 (#59)
- *(deps)* update rust crate tokio to v1.52.1 (#58)
- *(deps)* update rust crate tokio to v1.52.0 (#57)
- *(deps)* update rust crate tokio to v1.51.1 (#55)
- *(deps)* update rust crate tokio to v1.51.0 (#54)
- *(deps)* update rust crate tracing-subscriber to v0.3.23 (#53)
- *(deps)* update rust crate tokio to v1.50.0 (#52)
- *(deps)* update rust crate anyhow to v1.0.102 (#51)
- *(deps)* update rust crate tracing-test to v0.2.6 (#48)
- *(deps)* update rust crate anyhow to v1.0.101 (#47)
- name() -> info() and removed async_trait
- *(deps)* update rust crate tokio to v1.49.0 (#44)
- *(deps)* update rust crate tracing to v0.1.44 (#43)
- *(deps)* update tokio-tracing monorepo (#41)

### Added
- `Mad::topology()` -> `Topology`: the stages in drain order with their
  components. Render it as a nested "middleware" diagram (its `Display` impl) or
  as JSON (`Topology::to_json`) to make the shutdown ordering obvious; it's also
  logged at `debug` in `run()`.
- `staged_shutdown_demo` binary — a real-process staged-shutdown demo under
  concurrent load, driven by process-level tests (`tests/signal.rs`) that send
  real SIGTERM / SIGKILL to verify the OS signal path, ordered drain, honored
  pre-stop delays, zero dropped requests, and exit codes.

### Changed (BREAKING)
- Ordered, staged graceful shutdown. `Mad::add` now takes an `IntoStage`: a
  single component (a component is itself a one-member stage), or several
  components grouped into one parallel stage with `stage(a).and(b).and_fn(..)`.
  **Each `add` call is its own stage.** On shutdown, stages drain in declaration
  order — the first (outermost / ingress) stage first, each drained fully before
  the next is cancelled — so an ingress stage finishes its in-flight work while
  the resources it depends on (queues, publishers, pools) are still alive.
  Startup stays concurrent across all stages.

  `and` lives on `Stage` (reached via `stage(..)`), not on components, so a lone
  component and a stage-of-components stay distinct. This is the inverse of
  go-garden's `Add` (set up in add order, tear down in reverse); here **add
  order is drain order**.

  Migration: the previous "all components shut down together" behaviour is now a
  single stage — `.add(stage(a).and(b).and(c))`. Independent, ordered layers use
  separate `.add(..)` calls. See the new `staged_shutdown` example.

## [0.10.0] - 2025-11-15

### Added
- implement take errors

## [0.9.0] - 2025-11-15

### Added
- mad not properly surfaces panics
- add publish
- add readme

### Fixed
- *(deps)* update all dependencies (#38)

### Other
- *(deps)* update rust crate tracing-subscriber to v0.3.20 (#37)

## [0.8.1] - 2025-08-09

### Other
- error logging

## [0.8.0] - 2025-08-08

### Added
- add docs
- update readme

## [0.7.5] - 2025-07-24

### Added
- print big inner

### Other
- more error correction
- correct error test to not be as verbose

## [0.7.4] - 2025-07-24

### Added
- cleanup aggregate error for single error

## [0.7.3] - 2025-07-24

### Added
- automatic conversion from anyhow::Error and access to aggregate errors

### Fixed
- *(deps)* update all dependencies (#30)

## [0.7.2] - 2025-06-25

### Added
- add wait
- add conditional, allows adding or waiting for close

### Fixed
- *(deps)* update rust crate async-trait to v0.1.86 (#28)
- *(deps)* update rust crate rand to 0.9.0 (#27)
- *(deps)* update rust crate thiserror to v2.0.11 (#26)
- *(deps)* update all dependencies (#25)
- *(deps)* update rust crate async-trait to v0.1.84 (#24)
- *(deps)* update rust crate thiserror to v2.0.9 (#22)
- *(deps)* update rust crate thiserror to v2.0.8 (#21)
- *(deps)* update rust crate thiserror to v2.0.7 (#20)
- *(deps)* update rust crate thiserror to v2.0.6 (#19)
- *(deps)* update rust crate thiserror to v2.0.5 (#18)
- *(deps)* update rust crate tokio-util to v0.7.13 (#17)

### Other
- chore

- *(deps)* update all dependencies (#29)
- *(deps)* update rust crate anyhow to v1.0.95 (#23)
- *(deps)* update all dependencies (#16)
- *(deps)* update rust crate tracing-subscriber to v0.3.19 (#15)
- *(deps)* update rust crate tracing to v0.1.41 (#13)

## [0.7.1] - 2024-11-24

### Fixed
- make sure to close on final

## [0.7.0] - 2024-11-24

### Added
- actually bubble up errors

### Fixed
- *(deps)* update rust crate thiserror to v2 (#9)

## [0.6.0] - 2024-11-23

### Added
- adding test to make sure we can gracefully shutdown
- make sure to close down properly

## [0.5.0] - 2024-11-19

### Added
- update name
- respect sigterm
- include author
- update with rename

### Docs
- add examples

## [0.4.0] - 2024-08-07

### Added
- add correction
- add small docs

## [0.3.0] - 2024-08-07

### Added
- add add_fn to execute immediate lambdas

## [0.2.1] - 2024-08-07

### Docs
- add a small readme

## [0.2.0] - 2024-08-07

### Added
- with ctrl-c signal

## [0.1.0] - 2024-08-07

### Added
- workspace package
- workspace true
- add cancellation
- add basic

### Fixed
- tests
