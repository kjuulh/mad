pub(crate) mod panic;
mod stage;
mod supervisor;
mod trigger;

use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{ComponentOutcome, Ended, GateOutcome, MadError, Stage};

use stage::StageLimits;
use supervisor::Supervisor;
pub(crate) use trigger::Triggers;

/// How long aborted components get to unwind before they are reported as
/// abandoned. Counted inside the shutdown deadline, not added to it.
pub(crate) const ABORT_SETTLE: Duration = Duration::from_millis(100);

pub(crate) struct Limits {
    pub(crate) grace: Option<Duration>,
    pub(crate) deadline: Option<Duration>,
}

pub(crate) struct Shutdown {
    pub(crate) result: Result<(), MadError>,
    pub(crate) close: CloseBudget,
    pub(crate) ended: Ended,
    /// Every component's, in declaration order.
    pub(crate) outcomes: Vec<ComponentOutcome>,
    /// One per stage; `None` for a stage without a gate.
    pub(crate) gates: Vec<Option<GateOutcome>>,
    pub(crate) deadline_reached: bool,
}

pub(crate) enum CloseBudget {
    Unbounded,
    Until(Instant),
    Skip,
}

pub(crate) struct DeadlineReached;

/// The shutdown deadline, counted from the trigger. `hard` fires
/// `ABORT_SETTLE` before `end` so the last abort's settle wait fits inside it.
pub(crate) struct Deadline {
    hard: Option<Instant>,
    end: Option<Instant>,
}

impl Deadline {
    pub(crate) fn starting_now(deadline: Option<Duration>) -> Self {
        let t0 = Instant::now();
        Self {
            hard: deadline.map(|d| t0 + d.saturating_sub(ABORT_SETTLE)),
            end: deadline.map(|d| t0 + d),
        }
    }

    pub(crate) async fn hard(&self) {
        until(self.hard).await;
    }

    pub(crate) fn close_budget(&self) -> CloseBudget {
        match (self.hard, self.end) {
            (Some(hard), _) if Instant::now() >= hard => CloseBudget::Skip,
            (_, Some(end)) => CloseBudget::Until(end),
            _ => CloseBudget::Unbounded,
        }
    }
}

/// Resolves at `at`, or never when there is no limit.
pub(crate) async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

pub(crate) async fn run(
    stages: &[Stage],
    names: &[String],
    labels: &[Option<String>],
    limits: Limits,
    trigger: &CancellationToken,
) -> Shutdown {
    let life = CancellationToken::new();
    // Cancelled however run() ends, including its future being dropped.
    let _life = life.clone().drop_guard();
    let mut supervisor = Supervisor::spawn(stages, names, &life);

    // Any component returning on its own also starts shutdown, keeping
    // notmad's original "first one done stops the rest".
    // Biased so a trigger and a completion in the same poll always report
    // the trigger: `ended` is public data, not just a log line.
    let ended = tokio::select! {
        biased;
        _ = trigger.cancelled() => {
            tracing::debug!("beginning ordered shutdown (signal or external token)");
            Ended::ShutdownRequested
        }
        Some(completed) = supervisor.next_completion() => {
            tracing::debug!("beginning ordered shutdown (component completed)");
            Ended::ComponentReturned {
                name: supervisor.name(completed.position).to_string(),
                stage: stage_of(stages, completed.position),
            }
        }
    };
    let deadline = Deadline::starting_now(limits.deadline);
    let mut gates: Vec<Option<GateOutcome>> = stages
        .iter()
        .map(|s| s.pre_stop.as_ref().map(|_| GateOutcome::Skipped))
        .collect();

    // One stage at a time, each fully stopped before the next is asked to
    // drain, so a stage's dependencies (later stages) stay alive while it
    // finishes in-flight work.
    for (index, stage) in stages.iter().enumerate() {
        let stage_limits = StageLimits {
            grace: stage.grace.unwrap_or(limits.grace),
            gate_timeout: stage.pre_stop_timeout,
        };
        let gate = stage
            .pre_stop
            .as_deref()
            .zip(labels[index].as_deref())
            .zip(gates[index].as_mut())
            .map(|((gate, label), outcome)| (gate, label, outcome));
        let stopped = stage::shut_down(&mut supervisor, index, gate, stage_limits, &deadline).await;
        if let Err(DeadlineReached) = stopped {
            skip_later_gates(&labels[index + 1..], index + 1);
            abort_everything(&mut supervisor, &deadline).await;
            let (result, outcomes) = supervisor.finish();
            return Shutdown {
                result,
                close: CloseBudget::Skip,
                ended,
                outcomes,
                gates,
                deadline_reached: true,
            };
        }
    }

    tracing::debug!("ran components");
    let (result, outcomes) = supervisor.finish();
    Shutdown {
        result,
        close: deadline.close_budget(),
        ended,
        outcomes,
        gates,
        deadline_reached: false,
    }
}

fn stage_of(stages: &[Stage], position: usize) -> usize {
    let mut first = 0;
    for (index, stage) in stages.iter().enumerate() {
        first += stage.components.len();
        if position < first {
            return index;
        }
    }
    unreachable!("position {position} is past the last component")
}

fn skip_later_gates(labels: &[Option<String>], first: usize) {
    for (offset, label) in labels.iter().enumerate() {
        if let Some(gate) = label {
            tracing::warn!(
                stage = first + offset,
                gate = %gate,
                "shutdown deadline reached; pre-stop gate skipped"
            );
        }
    }
}

/// The deadline gives up on ordering: every stage not yet stopped is aborted
/// together, and whatever has not unwound by the end is abandoned.
async fn abort_everything(supervisor: &mut Supervisor, deadline: &Deadline) {
    let aborted = supervisor.abort_all();
    let settled = until(deadline.end);
    tokio::pin!(settled);

    while supervisor.any_live() {
        tokio::select! {
            biased;
            _ = supervisor.next_completion() => {}
            _ = &mut settled => break,
        }
    }

    let (abandoned, aborted) = supervisor.split_abandoned(&aborted);
    tracing::warn!(
        aborted = ?aborted,
        abandoned = ?abandoned,
        "shutdown deadline reached; aborted every component still running"
    );
}
