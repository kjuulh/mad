pub(crate) mod panic;
mod stage;
mod supervisor;
mod trigger;

use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{MadError, Stage};

use stage::{StageLimits, split_abandoned};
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
    limits: Limits,
    trigger: &CancellationToken,
) -> Shutdown {
    let life = CancellationToken::new();
    // Cancelled however run() ends, including its future being dropped.
    let _life = life.clone().drop_guard();
    let mut supervisor = Supervisor::spawn(stages, names, &life);

    // Any component returning on its own also starts shutdown, keeping
    // notmad's original "first one done stops the rest".
    tokio::select! {
        _ = trigger.cancelled() => {
            tracing::debug!("beginning ordered shutdown (signal or external token)");
        }
        Some(_) = supervisor.next_completion() => {
            tracing::debug!("beginning ordered shutdown (component completed)");
        }
    }
    let deadline = Deadline::starting_now(limits.deadline);

    // One stage at a time, each fully stopped before the next is asked to
    // drain, so a stage's dependencies (later stages) stay alive while it
    // finishes in-flight work.
    for (index, stage) in stages.iter().enumerate() {
        let stage_limits = StageLimits {
            grace: stage.grace.unwrap_or(limits.grace),
            gate_timeout: stage.pre_stop_timeout,
        };
        let stopped = stage::shut_down(
            &mut supervisor,
            index,
            stage.pre_stop.as_deref(),
            stage_limits,
            &deadline,
        )
        .await;
        if let Err(DeadlineReached) = stopped {
            skip_later_gates(&stages[index + 1..], index + 1);
            abort_everything(&mut supervisor, &deadline).await;
            return Shutdown {
                result: supervisor.into_result(),
                close: CloseBudget::Skip,
            };
        }
    }

    tracing::debug!("ran components");
    Shutdown {
        result: supervisor.into_result(),
        close: deadline.close_budget(),
    }
}

fn skip_later_gates(stages: &[Stage], first: usize) {
    for (offset, stage) in stages.iter().enumerate() {
        if let Some(gate) = &stage.pre_stop {
            tracing::warn!(
                stage = first + offset,
                gate = %gate.label(),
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

    let (abandoned, aborted) = split_abandoned(supervisor, &aborted);
    tracing::warn!(
        aborted = ?aborted,
        abandoned = ?abandoned,
        "shutdown deadline reached; aborted every component still running"
    );
}
