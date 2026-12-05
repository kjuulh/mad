use std::{any::Any, panic::AssertUnwindSafe, time::Duration};

use futures::FutureExt;

use crate::{MadError, PreStop};

use super::supervisor::Supervisor;

pub(super) async fn shut_down(
    supervisor: &mut Supervisor,
    stage: usize,
    gate: Option<&dyn PreStop>,
    grace: Option<Duration>,
) {
    if let Some(gate) = gate {
        hold_gate(supervisor, stage, gate).await;
    }

    if supervisor.live(stage) == 0 {
        return;
    }

    drain(supervisor, stage, grace).await;
}

/// The gate guards work outside the stage, so it runs to completion whatever
/// the stage's components do. `wait()` is called inside the `catch_unwind`
/// because a closure gate runs its body there, before any future exists.
async fn hold_gate(supervisor: &mut Supervisor, stage: usize, gate: &dyn PreStop) {
    tracing::debug!(
        stage,
        gate = %gate.label(),
        "pre-stop: stage still serving before drain"
    );
    let gate_done = AssertUnwindSafe(async { gate.wait().await }).catch_unwind();
    tokio::pin!(gate_done);
    let passed = loop {
        tokio::select! {
            passed = &mut gate_done => break passed,
            // An empty set completes at once; unguarded, this would spin.
            _ = supervisor.next_completion(), if supervisor.any_live() => {}
        }
    };

    if let Err(panic) = passed {
        let message = panic_message(panic.as_ref());
        tracing::error!(stage, gate = %gate.label(), "pre-stop gate panicked: {message}");
        supervisor.record_error(MadError::RunError {
            run: anyhow::anyhow!("pre-stop gate panicked: {message}"),
        });
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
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
