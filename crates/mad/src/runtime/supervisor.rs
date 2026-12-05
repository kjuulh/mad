use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

use tokio::task::{self, AbortHandle, JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{AggregateError, MadError, Stage};

/// Owns every component task and is the only place their completions are
/// recorded, so each phase of a stage's shutdown sees the same bookkeeping.
///
/// Dropping it aborts every task still in the set: a dropped `run()` stops its
/// components instead of leaving them running unowned.
pub(crate) struct Supervisor {
    tasks: JoinSet<Result<(), MadError>>,
    slots: HashMap<task::Id, Slot>,
    stages: Vec<StageState>,
    errors: Vec<MadError>,
}

struct Slot {
    stage: usize,
    index: usize,
    // Filled in by the task itself, so a panicking `info()` surfaces as that
    // component's panic rather than as a panic out of `run()`.
    name: Arc<OnceLock<String>>,
    abort: AbortHandle,
}

struct StageState {
    token: CancellationToken,
    live: usize,
}

pub(crate) struct Aborted {
    id: task::Id,
    order: (usize, usize),
    name: String,
}

impl Supervisor {
    /// Starts every component of every stage at once. Each stage's token is a
    /// child of `life`, so whatever ends `run()` also cancels every component.
    pub(crate) fn spawn(stages: &[Stage], life: &CancellationToken) -> Self {
        let mut supervisor = Self {
            tasks: JoinSet::new(),
            slots: HashMap::new(),
            stages: Vec::with_capacity(stages.len()),
            errors: Vec::new(),
        };

        for (stage, members) in stages.iter().enumerate() {
            let token = life.child_token();
            for (index, comp) in members.components.iter().enumerate() {
                let comp = comp.clone();
                let cancel = token.child_token();
                let name = Arc::new(OnceLock::new());
                let named = name.clone();
                let abort = supervisor.tasks.spawn(async move {
                    let info = comp.info();
                    let _ = named.set(info.to_string());
                    tracing::debug!(component = %info, stage, "mad running");
                    comp.run(cancel).await
                });
                supervisor.slots.insert(
                    abort.id(),
                    Slot {
                        stage,
                        index,
                        name,
                        abort,
                    },
                );
            }
            supervisor.stages.push(StageState {
                token,
                live: members.components.len(),
            });
        }

        supervisor
    }

    /// Waits for the next component to finish in any stage and records it.
    /// Returns its stage, or `None` once every component has finished.
    pub(crate) async fn next_completion(&mut self) -> Option<usize> {
        let (id, res) = match self.tasks.join_next_with_id().await? {
            Ok((id, res)) => (id, Ok(res)),
            // Two ways here: the component panicked (its `info()` included),
            // or `abort` / `abort_all` cancelled it.
            Err(join) => (join.id(), Err(join)),
        };
        let slot = self
            .slots
            .remove(&id)
            .expect("every component task is registered when it is spawned");
        self.stages[slot.stage].live -= 1;

        let stage = slot.stage;
        let name = slot.name.get();
        match res {
            Ok(Ok(())) => tracing::debug!(component = ?name, stage, "component completed"),
            Ok(Err(e)) => {
                tracing::debug!(error = e.to_string(), component = ?name, stage, "component completed with error");
                self.errors.push(e);
            }
            // Q5 in docs/decisions/0001: an abort is logged, not an error, until 1.0.
            Err(join) if join.is_cancelled() => {
                tracing::debug!(component = ?name, stage, "component aborted");
            }
            Err(join) => {
                let e = run_error(join);
                tracing::debug!(error = e.to_string(), component = ?name, stage, "component panicked");
                self.errors.push(e);
            }
        }

        Some(stage)
    }

    pub(crate) fn live(&self, stage: usize) -> usize {
        self.stages[stage].live
    }

    pub(crate) fn any_live(&self) -> bool {
        !self.tasks.is_empty()
    }

    pub(crate) fn is_live(&self, aborted: &Aborted) -> bool {
        self.slots.contains_key(&aborted.id)
    }

    pub(crate) fn record_error(&mut self, error: MadError) {
        self.errors.push(error);
    }

    pub(crate) fn cancel(&self, stage: usize) {
        self.stages[stage].token.cancel();
    }

    /// Aborts the stage's live components. They unwind at their next `.await`.
    pub(crate) fn abort(&self, stage: usize) -> Vec<Aborted> {
        self.abort_where(|slot| slot.stage == stage)
    }

    pub(crate) fn abort_all(&self) -> Vec<Aborted> {
        self.abort_where(|_| true)
    }

    fn abort_where(&self, matches: impl Fn(&Slot) -> bool) -> Vec<Aborted> {
        let mut aborted: Vec<_> = self
            .slots
            .iter()
            .filter(|(_, slot)| matches(slot))
            .map(|(id, slot)| {
                slot.abort.abort();
                Aborted {
                    id: *id,
                    order: (slot.stage, slot.index),
                    name: slot
                        .name
                        .get()
                        .cloned()
                        .unwrap_or_else(|| "unknown".to_string()),
                }
            })
            .collect();
        // The map iterates in random order; the warning should not.
        aborted.sort_by_key(|a| a.order);
        aborted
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

impl Aborted {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

fn run_error(join: JoinError) -> MadError {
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
