use std::time::Duration;

use crate::PreStop;

use super::supervisor::Supervisor;

pub(super) async fn shut_down(
    supervisor: &mut Supervisor,
    stage: usize,
    gate: Option<&dyn PreStop>,
    grace: Option<Duration>,
) {
    // A stage whose components have all returned is skipped, gate included.
    // That is a known bug (docs/decisions/0001): the gate guards work outside
    // the stage, whatever its components have done.
    if supervisor.live(stage) == 0 {
        return;
    }

    if let Some(gate) = gate {
        hold_gate(supervisor, stage, gate).await;
    }

    if supervisor.live(stage) == 0 {
        return;
    }

    drain(supervisor, stage, grace).await;
}

/// Keeps the stage serving until its gate resolves. Completions that arrive
/// meanwhile are recorded. The gate also ends early once its own stage has
/// emptied, which cuts short the external work it guards (a known bug,
/// docs/decisions/0001).
async fn hold_gate(supervisor: &mut Supervisor, stage: usize, gate: &dyn PreStop) {
    tracing::debug!(
        stage,
        gate = %gate.label(),
        "pre-stop: stage still serving before drain"
    );
    let gate = gate.wait();
    tokio::pin!(gate);
    loop {
        tokio::select! {
            _ = &mut gate => break,
            completed = supervisor.next_completion() => if completed.is_none() {
                break;
            },
        }
        if supervisor.live(stage) == 0 {
            break;
        }
    }
}

async fn drain(supervisor: &mut Supervisor, stage: usize, grace: Option<Duration>) {
    tracing::debug!(stage, remaining = supervisor.live(stage), "draining stage");
    supervisor.cancel(stage);

    let deadline = async {
        match grace {
            Some(d) => tokio::time::sleep(d).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(deadline);
    let mut forced = false;

    while supervisor.live(stage) > 0 {
        tokio::select! {
            completed = supervisor.next_completion() => if completed.is_none() {
                break;
            },
            _ = &mut deadline, if !forced => {
                tracing::warn!(stage, "stage drain grace elapsed; forcing stop");
                forced = true;
                supervisor.force(stage);
            }
        }
    }
}
