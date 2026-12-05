use crate::MadError;

/// The outcome of [`Mad::run_with_report`](crate::Mad::run_with_report).
///
/// `result` is exactly what [`Mad::run`](crate::Mad::run) returns. The rest
/// describes what `run` only logs: which components were aborted or
/// abandoned, which gates timed out, which `close()` calls were cut off or
/// skipped.
///
/// `components` holds every component exactly once, in declaration order (the
/// order of [`Mad::add`](crate::Mad::add) and [`Stage::and`](crate::Stage::and)),
/// including those that never started. `gates` holds one entry per stage
/// that has a pre-stop gate, in stage order.
#[derive(Debug)]
#[non_exhaustive]
pub struct RunReport {
    /// What [`Mad::run`](crate::Mad::run) returns for the same run.
    pub result: Result<(), MadError>,
    /// Why the run ended.
    pub ended: Ended,
    /// Every component, in declaration order.
    pub components: Vec<ComponentReport>,
    /// Every stage's pre-stop gate, in stage order.
    pub gates: Vec<GateReport>,
    /// Whether [`Mad::shutdown_deadline`](crate::Mad::shutdown_deadline) cut
    /// anything short: a gate, a drain, or the `close()` calls.
    pub deadline_reached: bool,
}

impl RunReport {
    /// The run's result, the same as [`Mad::run`](crate::Mad::run) returns.
    ///
    /// # Errors
    ///
    /// Component errors and panics, panicking hooks and gates, and failed
    /// `close()` calls, as for [`Mad::run`](crate::Mad::run).
    pub fn into_result(self) -> Result<(), MadError> {
        self.result
    }

    /// Whether shutdown went as planned: no error, no component aborted or
    /// abandoned, no gate timed out or cut off, and the deadline not reached.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.result.is_ok()
            && !self.deadline_reached
            && self.components.iter().all(|c| {
                !matches!(
                    c.outcome,
                    ComponentOutcome::Aborted | ComponentOutcome::Abandoned
                )
            })
            && self
                .gates
                .iter()
                .all(|g| !matches!(g.outcome, GateOutcome::TimedOut | GateOutcome::CutOff))
    }
}

/// Why a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Ended {
    /// A shutdown trigger fired after startup: SIGTERM or Ctrl-C, the
    /// [`shutdown_on`](crate::Mad::shutdown_on) token or the
    /// [`shutdown_on_future`](crate::Mad::shutdown_on_future) future.
    ShutdownRequested,
    /// A component returned (`Ok` or `Err`) or panicked on its own, which
    /// shuts down the rest.
    ComponentReturned {
        /// Its name.
        name: String,
        /// Its stage, the index into [`Mad::add`](crate::Mad::add) calls.
        stage: usize,
    },
    /// Startup failed before any component ran: a `setup()` failed or
    /// panicked, an `info()` panicked, or the signal handlers could not be
    /// installed. The error is in [`RunReport::result`].
    SetupFailed,
    /// A shutdown trigger fired before every `setup()` had finished, so no
    /// component ran.
    TriggeredDuringSetup,
    /// There were no components, so nothing ran.
    NoComponents,
}

/// What happened to one component.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ComponentReport {
    /// Its name, from [`Component::info`](crate::Component::info).
    pub name: String,
    /// Its stage, the index into [`Mad::add`](crate::Mad::add) calls.
    pub stage: usize,
    /// How its `run()` ended.
    pub outcome: ComponentOutcome,
    /// What happened to its `close()`.
    pub close: CloseOutcome,
}

/// How a component's `run()` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ComponentOutcome {
    /// It never started, because startup stopped first.
    NotStarted,
    /// It returned `Ok` on its own, before its stage was asked to drain.
    Exited,
    /// It returned `Ok` after its stage's token was cancelled.
    Drained,
    /// It returned an error (in [`RunReport::result`]).
    Failed,
    /// It panicked (in [`RunReport::result`]).
    Panicked,
    /// It outlived its stage's grace or the deadline, was aborted, and unwound.
    Aborted,
    /// It was aborted but had not unwound 100 ms later: it is blocking its
    /// thread and may still be running. It stays `Abandoned` even if it
    /// finishes later; an error it then returns is still in
    /// [`RunReport::result`].
    Abandoned,
}

/// What happened to a component's `close()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CloseOutcome {
    /// It was not called because the component's `setup()` never finished.
    NotSetUp,
    /// It returned `Ok`, or the component does not define `close()`.
    Closed,
    /// It returned an error (in [`RunReport::result`]).
    Failed,
    /// It panicked (in [`RunReport::result`]).
    Panicked,
    /// It was running when shutdown stopped waiting for it (the deadline, or a
    /// trigger after a setup failure) and was dropped.
    /// [`RunReport::deadline_reached`] says which.
    CutOff,
    /// It was never called because shutdown stopped first (the deadline, or a
    /// trigger after a setup failure).
    Skipped,
}

/// What happened to one stage's pre-stop gate.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GateReport {
    /// The stage it gates.
    pub stage: usize,
    /// Its [`PreStop::label`](crate::PreStop::label).
    pub label: String,
    /// How it ended.
    pub outcome: GateOutcome,
}

/// How a pre-stop gate ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GateOutcome {
    /// It resolved.
    Passed,
    /// Its [`pre_stop_timeout`](crate::Stage::pre_stop_timeout) passed first,
    /// and it was dropped.
    TimedOut,
    /// It panicked (in [`RunReport::result`]).
    Panicked,
    /// It was running when the deadline arrived and was dropped.
    CutOff,
    /// Shutdown never reached it: the deadline arrived before its stage, or
    /// startup stopped.
    Skipped,
}
