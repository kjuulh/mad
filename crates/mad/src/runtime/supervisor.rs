use std::collections::HashMap;

use tokio::task::{self, AbortHandle, JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{AggregateError, ComponentOutcome, MadError, Stage};

/// Owns every component task and is the only place their completions are
/// recorded, so each phase of a stage's shutdown, the warnings and the run
/// report all see the same bookkeeping.
///
/// Dropping it aborts every task still in the set: a dropped `run()` stops its
/// components instead of leaving them running unowned.
pub(crate) struct Supervisor {
    tasks: JoinSet<Result<(), MadError>>,
    slots: HashMap<task::Id, Slot>,
    stages: Vec<StageState>,
    names: Vec<String>,
    outcomes: Vec<Option<ComponentOutcome>>,
    errors: Vec<MadError>,
}

struct Slot {
    position: usize,
    stage: usize,
    abort: AbortHandle,
}

struct StageState {
    token: CancellationToken,
    live: usize,
}

pub(crate) struct Aborted {
    id: task::Id,
    position: usize,
    name: String,
}

/// A component that returned or was aborted: its position in declaration
/// order.
pub(crate) struct Completed {
    pub(crate) position: usize,
}

impl Supervisor {
    /// Starts every component of every stage at once. Each stage's token is a
    /// child of `life`, so whatever ends `run()` also cancels every component.
    /// `names` holds every component's name in declaration order.
    pub(crate) fn spawn(stages: &[Stage], names: &[String], life: &CancellationToken) -> Self {
        let mut supervisor = Self {
            tasks: JoinSet::new(),
            slots: HashMap::new(),
            stages: Vec::with_capacity(stages.len()),
            names: names.to_vec(),
            outcomes: vec![None; names.len()],
            errors: Vec::new(),
        };

        let mut position = 0;
        for (stage, members) in stages.iter().enumerate() {
            let token = life.child_token();
            for comp in &members.components {
                let comp = comp.clone();
                let cancel = token.child_token();
                let component = names[position].clone();
                let abort = supervisor.tasks.spawn(async move {
                    tracing::debug!(component, stage, "mad running");
                    comp.run(cancel).await
                });
                supervisor.slots.insert(
                    abort.id(),
                    Slot {
                        position,
                        stage,
                        abort,
                    },
                );
                position += 1;
            }
            supervisor.stages.push(StageState {
                token,
                live: members.components.len(),
            });
        }

        supervisor
    }

    /// Waits for the next component to finish in any stage and records it.
    /// Returns `None` once every component has finished.
    pub(crate) async fn next_completion(&mut self) -> Option<Completed> {
        let (id, res) = match self.tasks.join_next_with_id().await? {
            Ok((id, res)) => (id, Ok(res)),
            // Two ways here: the component panicked, or `abort` /
            // `abort_all` cancelled it.
            Err(join) => (join.id(), Err(join)),
        };
        let slot = self
            .slots
            .remove(&id)
            .expect("every component task is registered when it is spawned");
        let stage = slot.stage;
        self.stages[stage].live -= 1;

        let name = &self.names[slot.position];
        let outcome = match res {
            Ok(Ok(())) => {
                tracing::debug!(component = %name, stage, "component completed");
                if self.stages[stage].token.is_cancelled() {
                    ComponentOutcome::Drained
                } else {
                    ComponentOutcome::Exited
                }
            }
            Ok(Err(e)) => {
                tracing::debug!(error = e.to_string(), component = %name, stage, "component completed with error");
                self.errors.push(e);
                ComponentOutcome::Failed
            }
            // Q5 in docs/decisions/0001: an abort is logged, not an error, until 1.0.
            Err(join) if join.is_cancelled() => {
                tracing::debug!(component = %name, stage, "component aborted");
                ComponentOutcome::Aborted
            }
            Err(join) => {
                let e = run_error(&join);
                tracing::debug!(error = e.to_string(), component = %name, stage, "component panicked");
                self.errors.push(e);
                ComponentOutcome::Panicked
            }
        };
        // Once warned about as abandoned, a component stays abandoned even if
        // its blocked thread lets it finish later, so logs and report agree.
        let recorded = &mut self.outcomes[slot.position];
        if *recorded != Some(ComponentOutcome::Abandoned) {
            *recorded = Some(outcome);
        }

        Some(Completed {
            position: slot.position,
        })
    }

    pub(crate) fn live(&self, stage: usize) -> usize {
        self.stages[stage].live
    }

    pub(crate) fn any_live(&self) -> bool {
        !self.tasks.is_empty()
    }

    pub(crate) fn name(&self, position: usize) -> &str {
        &self.names[position]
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
                    position: slot.position,
                    name: self.names[slot.position].clone(),
                }
            })
            .collect();
        // The map iterates in random order; the warning should not.
        aborted.sort_by_key(|a| a.position);
        aborted
    }

    /// Records the aborted components still running as abandoned (blocking
    /// their worker thread, so the abort cannot take effect), then names the
    /// abandoned and the aborted ones from the recorded outcomes, so the
    /// warning says what the report says. A component that finished on its
    /// own before the abort took effect is in neither list.
    pub(crate) fn split_abandoned<'a>(
        &mut self,
        aborted: &'a [Aborted],
    ) -> (Vec<&'a str>, Vec<&'a str>) {
        for a in aborted {
            if self.slots.contains_key(&a.id) {
                self.outcomes[a.position] = Some(ComponentOutcome::Abandoned);
            }
        }
        let named = |wanted: ComponentOutcome| {
            aborted
                .iter()
                .filter(|a| self.outcomes[a.position] == Some(wanted))
                .map(|a| a.name.as_str())
                .collect()
        };
        (
            named(ComponentOutcome::Abandoned),
            named(ComponentOutcome::Aborted),
        )
    }

    /// The run's result and every component's outcome in declaration order.
    /// A component with none was still running when shutdown gave up on it.
    pub(crate) fn finish(mut self) -> (Result<(), MadError>, Vec<ComponentOutcome>) {
        let outcomes = self
            .outcomes
            .iter()
            .map(|o| o.unwrap_or(ComponentOutcome::Abandoned))
            .collect();
        let result = if self.errors.is_empty() {
            Ok(())
        } else {
            Err(MadError::AggregateError(AggregateError::new(
                std::mem::take(&mut self.errors),
            )))
        };
        (result, outcomes)
    }
}

fn run_error(join: &JoinError) -> MadError {
    if join.is_panic() {
        MadError::RunError {
            run: anyhow::anyhow!("component panicked: {join}"),
        }
    } else {
        MadError::RunError {
            run: anyhow::anyhow!("component faced unknown error: {join}"),
        }
    }
}
