# Shutdown reference

How `Mad::run` shuts down, what each limit does, and the bounds it keeps. For how to choose the limits, see [Fit shutdown inside a kill deadline](how-to/fit-shutdown-in-a-kill-deadline.md); for nesting, [Run a `Mad` inside another](how-to/nest-a-mad.md). The reasoning behind the design is in [decision 0001](decisions/0001-stage-timeouts-and-gate-fix.md), and for startup in [decision 0002](decisions/0002-setup-failure-and-trigger-during-setup.md).

## Phases

`run()` first installs the triggers: SIGTERM and Ctrl-C (unless `signals(false)`), the `shutdown_on` token and the `shutdown_on_future` future. It then calls `setup()` on every component in declaration order, starts every component at once, and waits for a **trigger**: one of those, or any component returning. The trigger time is **T0**.

## Startup

No component runs unless every `setup()` succeeds and no trigger has fired by the time the last one finishes.

| Event during setup | What happens | `run()` returns |
|---|---|---|
| A `setup()` returns an error (T0) | Setup stops. `close()` runs on the components whose `setup()` finished, in declaration order. The failing component is not closed. | The setup error; with any `close()` errors, all of them in an `AggregateError`, setup error first |
| A trigger fires (T0) | The `setup()` in progress is dropped at its next `.await`; that component is not closed. `close()` runs on the components whose `setup()` finished, in declaration order. | `Ok`, or the `close()` errors |

Either way a deadline counts from T0 and bounds those `close()` calls as in a normal shutdown. Without one they are unbounded, except that after a setup failure a trigger during the `close()` calls stops them: the one in progress is dropped and the rest are skipped (`shutdown requested during close() after a setup failure; the rest are not closed`).

A `shutdown_on` token cancelled before `run()` is a trigger during setup: no `setup()` runs and `run()` returns `Ok` at once.

From T0, stages shut down one at a time in declaration order. Each stage goes through:

| Phase | What happens | Ends when |
|---|---|---|
| Gate | Only if the stage has a `pre_stop` gate. Its components keep running. | The gate resolves, panics (reported as an error) or reaches its `pre_stop_timeout` (its future is dropped). Components returning, in this stage or any other, do not end it. |
| Drain | The stage's cancellation token is cancelled. | Every component of the stage has returned, or its grace has passed. |
| Abort | Each component still running is aborted, so it is dropped at its next `.await`. | Every aborted component has unwound, or 100 ms (`ABORT_SETTLE`) has passed. Components still running then are **abandoned**: they block their thread, and notmad cannot stop them. |

Then the next stage starts. After the last stage, `close()` runs on every component in declaration order, continuing past any that fail.

## Limits

| Limit | Set with | Default | Scope |
|---|---|---|---|
| Grace | `Mad::cancellation(Option<Duration>)` | 100 ms | Every stage without its own |
| Stage grace | `Stage::cancellation(Option<Duration>)` | inherits `Mad::cancellation` | One stage |
| Gate timeout | `Stage::pre_stop_timeout(Duration)` | none (unbounded) | One stage's gate |
| Shutdown deadline | `Mad::shutdown_deadline(Duration)` | none | Everything from T0, `close()` included |

A grace of `None` waits for the stage's components however long they take.

## The shutdown deadline

With a deadline `D`, notmad gives up on ordering at **T0 + D − 100 ms**:

- the current gate is dropped, and later stages' gates are skipped;
- every component still running, in every remaining stage, is aborted at once, with no grace;
- `run()` waits for aborted components to unwind until T0 + D, then returns;
- `close()` is skipped for every component. A `close()` already running when T0 + D arrives is cut off, and the components after it are not closed.

So `run()` returns by T0 + D. The 100 ms settle time is inside `D`, not added to it. If `D` is under 100 ms, the deadline fires at T0.

## Bounds

- **Per stage**: with a gate timeout `g` and a grace `c`, a stage ends within `g + c + 100 ms` of being reached.
- **Run phase**: the sum of that over every stage, measured from T0.
- **With a deadline**: by T0 + D, whatever the other limits are, `close()` included, as long as the gates and `close()` calls yield (see below).

These hold because every wait notmad makes races a timer, except where you chose no limit (a `None` grace or a gate without a timeout) and set no deadline. `tests/stage_timeouts.rs` checks them, including against 200 seeded random configurations.

## Reporting

`run()` returns `Err` for component errors and panics, pre-stop gate panics, and `close()` errors. No user hook panic unwinds out of `run()`: a panicking `setup()`, `close()` or `info()` is returned as a `RunError` (`component setup panicked: …` and so on), and the components already set up are still closed. `info()` is called once per component, before setup, and those names are used in every log line and warning. Aborted and abandoned components, timed-out gates and skipped closes are **not** errors. Each one produces a `warn!` line that names the stage and the components:

| Event | Message |
|---|---|
| A stage's grace ran out | `stage drain grace elapsed; aborted the components still running` with `aborted` and `abandoned` |
| A gate timed out | `pre-stop gate timed out; draining the stage` |
| The deadline cut a gate | `shutdown deadline reached during the pre-stop gate` |
| The deadline skipped a gate | `shutdown deadline reached; pre-stop gate skipped` |
| The deadline aborted components | `shutdown deadline reached; aborted every component still running` with `aborted` and `abandoned` |
| The deadline skipped or cut `close()` | `shutdown deadline reached; close() skipped` or `… during close(); the rest are not closed`, with `not_closed` |
| A trigger cut `close()` after a setup failure | `shutdown requested during close() after a setup failure; the rest are not closed`, with `not_closed` |

### The run report

`Mad::run_with_report()` runs exactly as `run()` and returns the same facts as data, built from the same bookkeeping as the warnings above: the components a warning names as aborted or abandoned are the ones the report marks so. `RunReport::result` is what `run()` returns; `RunReport::is_clean()` is true when there is no error, no component was aborted or abandoned, no gate timed out or was cut off, and the deadline was not reached.

| Field | Values |
|---|---|
| `ended` | `ShutdownRequested`, `ComponentReturned { name, stage }`, `SetupFailed`, `TriggeredDuringSetup`, `NoComponents` |
| `components` (every component once, declaration order) | `outcome`: `NotStarted`, `Exited` (returned before its stage drained), `Drained`, `Failed`, `Panicked`, `Aborted`, `Abandoned`; `close`: `NotSetUp`, `Closed`, `Failed`, `Panicked`, `CutOff`, `Skipped` |
| `gates` (one per stage with a gate, stage order) | `Passed`, `TimedOut`, `Panicked`, `CutOff`, `Skipped` |
| `deadline_reached` | whether `shutdown_deadline` cut a gate, a drain or `close()` short |

`CutOff` and `Skipped` say what happened, not why: `deadline_reached` tells a deadline from a trigger after a setup failure. A component that is abandoned stays `Abandoned` in the report even if its thread later lets it finish. Every type is `#[non_exhaustive]`, so match with a wildcard arm.

## Dropping `run()`

Dropping the `run()` future (for example a parent `Mad` aborting the component that runs a nested one) cancels every component's token, aborts every component task and stops the trigger watchers, including the `shutdown_on_future` future.

## Not guaranteed

- Without a deadline, a `None` grace or a gate without a timeout can wait forever.
- `setup()` has no time limit of its own; only a trigger ends it. A `setup()` that blocks its thread without yielding cannot be dropped, so SIGTERM waits for it (before 0.15 the signal killed the process at once).
- A trigger during setup makes `run()` return `Ok`, the same as a clean run. `run_with_report()` tells them apart (`Ended::TriggeredDuringSetup`).
- A signal during the `close()` calls after a normal run, or after a trigger stopped startup, is a second request to stop and is ignored. Once notmad's handlers are installed the signal no longer kills the process, so without a deadline a hung `close()` holds `run()` until the process is killed.
- An abandoned component keeps running until the process exits. Without a deadline, `close()` is still called on it after the last stage, while its `run()` may still be executing.
- Gates and `close()` run on `run()`'s own task. One that blocks its thread without yielding stalls `run()` itself, and no limit can cut it short, the deadline included.
- With a deadline of zero there is no settle time at all, so aborted components are reported as abandoned even if they would have unwound.
- Times are exact on tokio's clock; on a real one they include scheduling latency.
- After `run()` returns, tokio keeps its SIGTERM and Ctrl-C handlers installed, so a later SIGTERM does not kill the process by default.
