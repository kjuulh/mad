use std::{collections::HashMap, error::Error};

use tokio::task::{self, JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{AggregateError, MadError, SharedComponent, Stage};

/// What forcing a stage does to the components still running in it.
pub(crate) enum ForcePolicy {
    /// Stop waiting for the component and report it as `Ok`, leaving its task
    /// running. A detached task outlives its stage, which breaks stage
    /// ordering (docs/decisions/0001); it is what released versions do.
    Detach,
}

/// Owns every component task and is the only place their completions are
/// recorded, so each phase of a stage's shutdown sees the same bookkeeping.
pub(crate) struct Supervisor {
    tasks: JoinSet<Completion>,
    stage_of: HashMap<task::Id, usize>,
    stages: Vec<StageTokens>,
    errors: Vec<MadError>,
}

struct StageTokens {
    graceful: CancellationToken,
    force: CancellationToken,
    live: usize,
}

struct Completion {
    name: Option<String>,
    res: Result<(), MadError>,
}

impl Supervisor {
    pub(crate) fn spawn(stages: &[Stage], policy: ForcePolicy) -> Self {
        let mut supervisor = Self {
            tasks: JoinSet::new(),
            stage_of: HashMap::new(),
            stages: Vec::with_capacity(stages.len()),
            errors: Vec::new(),
        };

        for (index, stage) in stages.iter().enumerate() {
            let tokens = StageTokens {
                graceful: CancellationToken::new(),
                force: CancellationToken::new(),
                live: stage.components.len(),
            };
            for comp in &stage.components {
                let task = match policy {
                    ForcePolicy::Detach => detach_on_force(
                        comp.clone(),
                        index,
                        tokens.graceful.child_token(),
                        tokens.force.child_token(),
                    ),
                };
                let id = supervisor.tasks.spawn(task).id();
                supervisor.stage_of.insert(id, index);
            }
            supervisor.stages.push(tokens);
        }

        supervisor
    }

    /// Waits for the next component to finish in any stage and records it.
    /// Returns its stage, or `None` once every component has finished.
    pub(crate) async fn next_completion(&mut self) -> Option<usize> {
        let (id, Completion { name, res }) = match self.tasks.join_next_with_id().await? {
            Ok(joined) => joined,
            // Only reachable if the wrapper task itself panicked, i.e. a
            // component's `info()` panicked before its `run` was spawned.
            Err(join) => (
                join.id(),
                Completion {
                    name: None,
                    res: Err(run_error(join)),
                },
            ),
        };
        let stage = self
            .stage_of
            .remove(&id)
            .expect("every component task is registered when it is spawned");
        self.stages[stage].live -= 1;

        match res {
            Err(e) => {
                tracing::debug!(error = e.to_string(), component = ?name, stage, "component completed with error");
                self.errors.push(e);
            }
            Ok(_) => tracing::debug!(component = ?name, stage, "component completed"),
        }

        Some(stage)
    }

    pub(crate) fn live(&self, stage: usize) -> usize {
        self.stages[stage].live
    }

    pub(crate) fn any_live(&self) -> bool {
        !self.tasks.is_empty()
    }

    pub(crate) fn record_error(&mut self, error: MadError) {
        self.errors.push(error);
    }

    pub(crate) fn cancel(&self, stage: usize) {
        self.stages[stage].graceful.cancel();
    }

    pub(crate) fn force(&self, stage: usize) {
        self.stages[stage].force.cancel();
    }

    pub(crate) fn into_result(mut self) -> Result<(), MadError> {
        if self.errors.is_empty() {
            return Ok(());
        }
        Err(MadError::AggregateError(AggregateError::new(
            std::mem::take(&mut self.errors),
        )))
    }
}

impl Drop for Supervisor {
    // A dropped run() leaves the wrapper tasks running, as plain spawns did:
    // a wrapper aborted before its first poll would never start its component.
    fn drop(&mut self) {
        self.tasks.detach_all();
    }
}

/// Runs the component in a task of its own and reports how it ended. When
/// `force` fires first the inner task's handle is dropped, which detaches it.
async fn detach_on_force(
    comp: SharedComponent,
    stage: usize,
    graceful: CancellationToken,
    force: CancellationToken,
) -> Completion {
    let info = comp.info().clone();

    tracing::debug!(component = %info, stage, "mad running");

    let handle = tokio::spawn(async move { comp.run(graceful).await });

    let res = tokio::select! {
        _ = force.cancelled() => Ok(()),
        res = handle => match res {
            Ok(res) => res,
            Err(join) => Err(run_error(join)),
        },
    };

    Completion {
        name: info.name,
        res,
    }
}

fn run_error(join: JoinError) -> MadError {
    match join.source() {
        Some(error) => MadError::RunError {
            run: anyhow::anyhow!("component aborted: {:?}", error),
        },
        None => {
            if join.is_panic() {
                MadError::RunError {
                    run: anyhow::anyhow!("component panicked: {}", join),
                }
            } else {
                MadError::RunError {
                    run: anyhow::anyhow!("component faced unknown error: {}", join),
                }
            }
        }
    }
}
