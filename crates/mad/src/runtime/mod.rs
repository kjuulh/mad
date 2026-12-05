mod stage;
mod supervisor;
mod trigger;

use std::time::Duration;

use crate::{MadError, Stage};

use supervisor::{ForcePolicy, Supervisor};
pub(crate) use trigger::Triggers;

pub(crate) async fn run(
    stages: &[Stage],
    grace: Option<Duration>,
    triggers: Triggers,
) -> Result<(), MadError> {
    let mut supervisor = Supervisor::spawn(stages, ForcePolicy::Detach);
    let trigger = triggers.install();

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

    // One stage at a time, each fully stopped before the next is asked to
    // drain, so a stage's dependencies (later stages) stay alive while it
    // finishes in-flight work.
    for (index, stage) in stages.iter().enumerate() {
        stage::shut_down(&mut supervisor, index, stage.pre_stop.as_deref(), grace).await;
    }

    tracing::debug!("ran components");
    supervisor.into_result()
}
