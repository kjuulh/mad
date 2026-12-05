use std::time::Duration;

use tokio::time::Instant;

use crate::{GateOutcome, MadError, PreStop};

use super::{ABORT_SETTLE, Deadline, DeadlineReached, supervisor::Supervisor, until};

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
    gate: Option<(&dyn PreStop, &str, &mut GateOutcome)>,
    limits: StageLimits,
    deadline: &Deadline,
) -> Result<(), DeadlineReached> {
    if let Some((gate, label, outcome)) = gate {
        *outcome = hold_gate(
            supervisor,
            stage,
            gate,
            label,
            limits.gate_timeout,
            deadline,
        )
        .await;
        if *outcome == GateOutcome::CutOff {
            return Err(DeadlineReached);
        }
    }

    if supervisor.live(stage) == 0 {
        return Ok(());
    }

    drain(supervisor, stage, limits.grace, deadline).await
}

enum GateEnd {
    Finished(Result<(), String>),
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
    label: &str,
    timeout: Option<Duration>,
    deadline: &Deadline,
) -> GateOutcome {
    tracing::debug!(
        stage,
        gate = %label,
        "pre-stop: stage still serving before drain"
    );
    let gate_done = super::panic::caught(async { gate.wait().await });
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
        GateEnd::Finished(Ok(())) => GateOutcome::Passed,
        GateEnd::Finished(Err(message)) => {
            tracing::error!(stage, gate = %label, "pre-stop gate panicked: {message}");
            supervisor.record_error(MadError::RunError {
                run: anyhow::anyhow!("pre-stop gate panicked: {message}"),
            });
            GateOutcome::Panicked
        }
        GateEnd::TimedOut => {
            tracing::warn!(
                stage,
                gate = %label,
                timeout = ?timeout,
                "pre-stop gate timed out; draining the stage"
            );
            GateOutcome::TimedOut
        }
        GateEnd::Deadline => {
            tracing::warn!(
                stage,
                gate = %label,
                "shutdown deadline reached during the pre-stop gate"
            );
            GateOutcome::CutOff
        }
    }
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

    let (abandoned, aborted) = supervisor.split_abandoned(&aborted);
    tracing::warn!(
        stage,
        grace = ?grace,
        aborted = ?aborted,
        abandoned = ?abandoned,
        "stage drain grace elapsed; aborted the components still running"
    );
    Ok(())
}
