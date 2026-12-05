use std::{any::Any, panic::AssertUnwindSafe, time::Duration};

use futures::FutureExt;
use tokio::time::Instant;

use crate::{MadError, PreStop};

use super::{
    ABORT_SETTLE, Deadline, DeadlineReached,
    supervisor::{Aborted, Supervisor},
    until,
};

pub(super) struct StageLimits {
    pub(super) grace: Option<Duration>,
    pub(super) gate_timeout: Option<Duration>,
}

/// Gate → Drain → Abort → Stopped. Every wait below races a timer or the
/// deadline, except where the user chose no limit, so a stage cannot outlast
/// `gate_timeout + grace + ABORT_SETTLE`.
pub(super) async fn shut_down(
    supervisor: &mut Supervisor,
    stage: usize,
    gate: Option<&dyn PreStop>,
    limits: StageLimits,
    deadline: &Deadline,
) -> Result<(), DeadlineReached> {
    if let Some(gate) = gate {
        hold_gate(supervisor, stage, gate, limits.gate_timeout, deadline).await?;
    }

    if supervisor.live(stage) == 0 {
        return Ok(());
    }

    drain(supervisor, stage, limits.grace, deadline).await
}

enum GateEnd {
    Finished(std::thread::Result<()>),
    TimedOut,
    Deadline,
}

/// The gate guards work outside the stage, so it runs to completion whatever
/// the stage's components do. `wait()` is called inside the `catch_unwind`
/// because a closure gate runs its body there, before any future exists.
/// Dropping the gate's future is the only cancel a gate gets.
async fn hold_gate(
    supervisor: &mut Supervisor,
    stage: usize,
    gate: &dyn PreStop,
    timeout: Option<Duration>,
    deadline: &Deadline,
) -> Result<(), DeadlineReached> {
    tracing::debug!(
        stage,
        gate = %gate.label(),
        "pre-stop: stage still serving before drain"
    );
    let gate_done = AssertUnwindSafe(async { gate.wait().await }).catch_unwind();
    tokio::pin!(gate_done);
    let timed_out = until(timeout.map(|t| Instant::now() + t));
    tokio::pin!(timed_out);
    let end = loop {
        tokio::select! {
            biased;
            passed = &mut gate_done => break GateEnd::Finished(passed),
            // An empty set completes at once; unguarded, this would spin.
            _ = supervisor.next_completion(), if supervisor.any_live() => {}
            _ = &mut timed_out => break GateEnd::TimedOut,
            _ = deadline.hard() => break GateEnd::Deadline,
        }
    };

    match end {
        GateEnd::Finished(Ok(())) => {}
        GateEnd::Finished(Err(panic)) => {
            let message = panic_message(panic.as_ref());
            tracing::error!(stage, gate = %gate.label(), "pre-stop gate panicked: {message}");
            supervisor.record_error(MadError::RunError {
                run: anyhow::anyhow!("pre-stop gate panicked: {message}"),
            });
        }
        GateEnd::TimedOut => {
            tracing::warn!(
                stage,
                gate = %gate.label(),
                timeout = ?timeout,
                "pre-stop gate timed out; draining the stage"
            );
        }
        GateEnd::Deadline => {
            tracing::warn!(
                stage,
                gate = %gate.label(),
                "shutdown deadline reached during the pre-stop gate"
            );
            return Err(DeadlineReached);
        }
    }
    Ok(())
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
}

async fn drain(
    supervisor: &mut Supervisor,
    stage: usize,
    grace: Option<Duration>,
    deadline: &Deadline,
) -> Result<(), DeadlineReached> {
    tracing::debug!(stage, remaining = supervisor.live(stage), "draining stage");
    supervisor.cancel(stage);

    let grace_over = until(grace.map(|g| Instant::now() + g));
    tokio::pin!(grace_over);

    while supervisor.live(stage) > 0 {
        tokio::select! {
            biased;
            // `live` counting a task the set no longer holds would otherwise
            // spin here instead of ending the phase.
            completed = supervisor.next_completion() => if completed.is_none() {
                break;
            },
            _ = &mut grace_over => return abort(supervisor, stage, grace, deadline).await,
            _ = deadline.hard() => return Err(DeadlineReached),
        }
    }
    Ok(())
}

async fn abort(
    supervisor: &mut Supervisor,
    stage: usize,
    grace: Option<Duration>,
    deadline: &Deadline,
) -> Result<(), DeadlineReached> {
    let aborted = supervisor.abort(stage);
    let settled = tokio::time::sleep(ABORT_SETTLE);
    tokio::pin!(settled);

    while supervisor.live(stage) > 0 {
        tokio::select! {
            biased;
            completed = supervisor.next_completion() => if completed.is_none() {
                break;
            },
            _ = &mut settled => break,
            _ = deadline.hard() => return Err(DeadlineReached),
        }
    }

    let (abandoned, aborted) = split_abandoned(supervisor, &aborted);
    tracing::warn!(
        stage,
        grace = ?grace,
        aborted = ?aborted,
        abandoned = ?abandoned,
        "stage drain grace elapsed; aborted the components still running"
    );
    Ok(())
}

/// Splits aborted components into those still running (abandoned: blocking
/// their worker thread, so the abort cannot take effect) and those that unwound.
pub(super) fn split_abandoned<'a>(
    supervisor: &Supervisor,
    aborted: &'a [Aborted],
) -> (Vec<&'a str>, Vec<&'a str>) {
    let (abandoned, unwound): (Vec<_>, Vec<_>) =
        aborted.iter().partition(|a| supervisor.is_live(a));
    (
        abandoned.into_iter().map(Aborted::name).collect(),
        unwound.into_iter().map(Aborted::name).collect(),
    )
}
