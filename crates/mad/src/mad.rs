use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::component::ClosureComponent;
use crate::runtime::{self, CloseBudget, Deadline, Limits, Shutdown, Triggers};
use crate::waiter::Waiter;
use crate::{
    AggregateError, CloseOutcome, ComponentInfo, ComponentOutcome, ComponentReport, Ended,
    GateOutcome, GateReport, IntoComponent, IntoStage, MadError, RunReport, SharedComponent, Stage,
    Topology, TopologyStage,
};

/// The main lifecycle manager for running multiple components.
///
/// `Mad` orchestrates the lifecycle of multiple components, ensuring they
/// start up in order, run concurrently, and shut down gracefully.
///
/// # Example
///
/// ```rust
/// use notmad::{Component, Mad};
/// use tokio_util::sync::CancellationToken;
///
/// struct MyComponent;
///
/// impl Component for MyComponent {
///     async fn run(&self, _cancel: CancellationToken) -> Result<(), notmad::MadError> {
///         Ok(())
///     }
/// }
///
/// # async fn example() -> Result<(), notmad::MadError> {
/// Mad::builder()
///     .add(MyComponent)
///     .run()
///     .await?;
/// # Ok(())
/// # }
/// ```
pub struct Mad {
    /// Components grouped into ordered shutdown stages — one per [`Mad::add`]
    /// call. Startup is concurrent across all stages; shutdown drains stages in
    /// declaration order — the first (outermost / ingress) stage first —
    /// advancing only once a stage has fully stopped. Group several components
    /// into a single parallel stage with [`stage`](crate::stage) + [`Stage::and`].
    stages: Vec<Stage>,

    should_cancel: Option<std::time::Duration>,

    shutdown_deadline: Option<std::time::Duration>,

    /// Whether to install the OS signal handler (SIGTERM / Ctrl-C) that begins
    /// shutdown. On by default; disable with [`Mad::signals`] for a nested `Mad`
    /// whose parent owns the process signals.
    handle_signals: bool,

    /// An external token that, when cancelled, begins this `Mad`'s ordered
    /// shutdown — set via [`Mad::shutdown_on`]. Lets a parent drive a nested
    /// `Mad`'s drain instead of (or alongside) OS signals.
    external_shutdown: Option<CancellationToken>,

    /// A raw future (axum `with_graceful_shutdown`-style) that, when it resolves,
    /// begins shutdown — set via [`Mad::shutdown_on_future`]. Bridged to the
    /// internal shutdown token when `run` starts (so it's polled on the runtime,
    /// not at build time).
    external_shutdown_task: Option<Pin<Box<dyn std::future::Future<Output = ()> + Send>>>,
}

impl Mad {
    /// Creates a new `Mad` builder.
    ///
    /// This is the entry point for constructing a MAD application.
    /// Components are added using the builder pattern before calling `run()`.
    ///
    /// # Example
    ///
    /// ```rust
    /// use notmad::Mad;
    ///
    /// let mut app = Mad::builder();
    /// ```
    #[must_use]
    pub fn builder() -> Self {
        Self {
            stages: Vec::new(),

            should_cancel: Some(std::time::Duration::from_millis(100)),
            shutdown_deadline: None,
            handle_signals: true,
            external_shutdown: None,
            external_shutdown_task: None,
        }
    }

    /// Adds a **shutdown stage** to the application.
    ///
    /// `add` takes anything that is [`IntoStage`]: a single component (the
    /// common case — a component is itself a one-member stage), or several
    /// components grouped into one stage with [`stage`](crate::stage) + [`Stage::and`] /
    /// [`Stage::and_fn`]. **Each `add` call is its own stage.**
    ///
    /// All components across all stages **start concurrently**. On shutdown,
    /// stages are drained **in the order they were added**: the first stage is
    /// cancelled and fully drained — while every later stage is still running,
    /// so in-flight work isn't starved of its dependencies — then the next
    /// stage, and so on. Components within one stage are cancelled together and
    /// drain in parallel. Each stage gets its own drain grace (see
    /// [`Mad::cancellation`] and [`Stage::cancellation`]) before its remaining
    /// components are aborted.
    ///
    /// So declare your outermost / ingress layer first and its dependencies
    /// later. (This is the inverse of go-garden's `Add`, which sets up in add
    /// order and tears down in reverse — here add order *is* drain order.)
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use notmad::{Mad, Component, stage};
    /// # use tokio_util::sync::CancellationToken;
    /// # #[derive(Clone)] struct S;
    /// # impl Component for S { async fn run(&self, _: CancellationToken) -> Result<(), notmad::MadError> { Ok(()) } }
    /// # async fn example(http: S, grpc: S, consumer: S, publisher: S) -> Result<(), notmad::MadError> {
    /// Mad::builder()
    ///     .add(stage(http).and(grpc))   // stage 0 — ingress (http + grpc), drains first, in parallel
    ///     .add(consumer)                // stage 1 — a lone component is a one-member stage
    ///     .add(publisher)               // stage 2 — drains last
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn add(&mut self, stage: impl IntoStage) -> &mut Self {
        self.stages.push(stage.into_stage());

        self
    }

    /// Conditionally adds a component based on a boolean condition.
    ///
    /// If the condition is false, a waiter component is added instead,
    /// which simply waits for cancellation without doing any work.
    ///
    /// # Arguments
    ///
    /// * `condition` - If true, adds the component; if false, adds a waiter
    /// * `component` - The component to add if condition is true
    ///
    /// # Example
    ///
    /// ```rust
    /// use notmad::Mad;
    /// # use notmad::Component;
    /// # use tokio_util::sync::CancellationToken;
    /// # struct DebugService;
    /// # impl Component for DebugService {
    /// #     async fn run(&self, _: CancellationToken) -> Result<(), notmad::MadError> { Ok(()) }
    /// # }
    ///
    /// let enable_debug = std::env::var("DEBUG").is_ok();
    ///
    /// Mad::builder()
    ///     .add_conditional(enable_debug, DebugService);
    /// ```
    pub fn add_conditional(&mut self, condition: bool, component: impl IntoComponent) -> &mut Self {
        if condition {
            self.add(component)
        } else {
            self.add(Waiter::new(component.into_component()))
        }
    }

    /// Adds a waiter component that does nothing but wait for cancellation.
    ///
    /// This is useful when you need a placeholder component or want
    /// the application to keep running without any specific work.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # async fn example() {
    /// use notmad::Mad;
    ///
    /// Mad::builder()
    ///     .add_wait()  // Keeps the app running until shutdown signal
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    pub fn add_wait(&mut self) -> &mut Self {
        self.add(Waiter::default())
    }

    /// Adds a closure or function as a component.
    ///
    /// This is a convenient way to add simple components without
    /// creating a full struct that implements `Component`.
    ///
    /// # Arguments
    ///
    /// * `f` - A closure that takes a `CancellationToken` and returns a future
    ///
    /// # Example
    ///
    /// ```rust
    /// use notmad::Mad;
    /// use tokio_util::sync::CancellationToken;
    ///
    /// Mad::builder()
    ///     .add_fn(|cancel: CancellationToken| async move {
    ///         while !cancel.is_cancelled() {
    ///             println!("Working...");
    ///             tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    ///         }
    ///         Ok(())
    ///     });
    /// ```
    pub fn add_fn<F, Fut>(&mut self, f: F) -> &mut Self
    where
        F: Fn(CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<(), MadError>> + Send + 'static,
    {
        let comp = ClosureComponent { inner: f };

        self.add(comp)
    }

    /// The default graceful window of every stage: how long a stage's
    /// components get, after their token is cancelled, before notmad aborts the
    /// ones still running. **100 ms by default.**
    ///
    /// Each stage waits this long in turn, so N stages that all hang take
    /// N × this value. Override it per stage with [`Stage::cancellation`], and
    /// bound the whole shutdown with [`Mad::shutdown_deadline`].
    ///
    /// # Arguments
    ///
    /// * `should_cancel` - Duration to wait after cancellation before aborting.
    ///   Pass `None` to wait indefinitely.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # async fn example() {
    /// use notmad::Mad;
    /// use std::time::Duration;
    ///
    /// Mad::builder()
    ///     .cancellation(Some(Duration::from_secs(30)))  // 30 second grace period
    ///     .run()
    ///     .await;
    /// # }
    /// ```
    pub fn cancellation(&mut self, should_cancel: Option<std::time::Duration>) -> &mut Self {
        self.should_cancel = should_cancel;

        self
    }

    /// Bound the whole shutdown: [`run`](Mad::run) returns at most `deadline`
    /// after shutdown is triggered, across every stage's gate and drain and
    /// every component's `close()`. **Unset by default.**
    ///
    /// Set it below whatever kills the process after its stop signal (ECS
    /// `stopTimeout`, the Kubernetes termination grace period) so notmad gets to
    /// stop components in order before the kill does it out of order. The
    /// 100 ms notmad waits for aborted components to unwind is inside
    /// `deadline`, not added to it.
    ///
    /// When it is reached, ordering is given up: the current gate is dropped,
    /// later gates are skipped, every component still running is aborted, and
    /// `close()` is not called on any component (a `close()` already running is
    /// cut off). `warn!` lines name what was aborted, abandoned and not closed.
    /// None of that is an error from `run`.
    ///
    /// Gates and `close()` run on `run`'s own task, so the deadline can only cut
    /// them at an `.await`: one that blocks its thread delays `run` with it.
    ///
    /// ```rust
    /// # use notmad::{Component, Mad, MadError, stage};
    /// # use std::time::Duration;
    /// # use tokio_util::sync::CancellationToken;
    /// # struct Hangs;
    /// # impl Component for Hangs {
    /// #     async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
    /// #         std::future::pending().await
    /// #     }
    /// # }
    /// # tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true)
    /// #     .build().unwrap().block_on(async {
    /// let started = tokio::time::Instant::now();
    /// Mad::builder()
    /// #   .signals(false).shutdown_on_future(std::future::ready(()))
    ///     .cancellation(Some(Duration::from_secs(20)))
    ///     // Four stages that each use their full 20 s grace would take 80 s...
    ///     .add(Hangs)
    ///     .add(Hangs)
    ///     .add(Hangs)
    ///     .add(Hangs)
    ///     // ...but the process is killed 120 s after SIGTERM, and other work
    ///     // needs time too, so stop by 30 s.
    ///     .shutdown_deadline(Duration::from_secs(30))
    ///     .run()
    ///     .await?;
    ///
    /// assert!(started.elapsed() <= Duration::from_secs(30));
    /// # Ok::<_, MadError>(())
    /// # }).unwrap();
    /// ```
    pub fn shutdown_deadline(&mut self, deadline: std::time::Duration) -> &mut Self {
        self.shutdown_deadline = Some(deadline);

        self
    }

    /// Enable or disable the built-in OS signal handler (SIGTERM / Ctrl-C) that
    /// begins shutdown. **Enabled by default.**
    ///
    /// Disable it for a **nested `Mad`** — one run as a component inside another
    /// `Mad` (or otherwise embedded in a process whose lifecycle something else
    /// owns). Two `Mad`s both trapping the process signals race each other; the
    /// inner one should instead be driven by its parent via [`Mad::shutdown_on`]
    /// so it drains as part of the parent's ordered shutdown.
    ///
    /// ```rust,no_run
    /// # use notmad::Mad;
    /// # use tokio_util::sync::CancellationToken;
    /// # async fn example(parent_cancel: CancellationToken) -> Result<(), notmad::MadError> {
    /// // A nested Mad: the parent owns process signals and drives shutdown.
    /// Mad::builder()
    ///     .signals(false)
    ///     .shutdown_on(parent_cancel)
    ///     .run()
    ///     .await
    /// # }
    /// ```
    ///
    /// > **Note:** the default is `true` for backwards compatibility, but a
    /// > self-signal-trapping default is the wrong choice for the common
    /// > embedded case. The next breaking release should flip this to **off by
    /// > default** (opt in to signal handling at the process's top-level `Mad`).
    pub fn signals(&mut self, enabled: bool) -> &mut Self {
        self.handle_signals = enabled;

        self
    }

    /// Begin this `Mad`'s ordered shutdown when `token` is cancelled — in
    /// addition to (or, with [`Mad::signals`]`(false)`, instead of) OS signals.
    ///
    /// This is how a parent drives a **nested `Mad`**: hand it the cancellation
    /// token the parent passes to the wrapping component's `run`, so the inner
    /// `Mad` drains in step with the parent's staged shutdown rather than only
    /// on its own process signal.
    pub fn shutdown_on(&mut self, token: CancellationToken) -> &mut Self {
        self.external_shutdown = Some(token);

        self
    }

    /// Begin this `Mad`'s ordered shutdown when `task` (a raw future) resolves —
    /// the same ergonomic shape as axum's `with_graceful_shutdown`. Internally
    /// this is bridged to a cancellation token (the future is polled on the
    /// runtime when [`run`](Mad::run) starts, then cancels the token), so both
    /// styles are available: pass a [`CancellationToken`] to [`Mad::shutdown_on`],
    /// or an `async` block here.
    ///
    /// ```rust,no_run
    /// # use notmad::Mad;
    /// # async fn example() -> Result<(), notmad::MadError> {
    /// Mad::builder()
    ///     .shutdown_on_future(async {
    ///         let _ = tokio::signal::ctrl_c().await;
    ///     })
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn shutdown_on_future<F>(&mut self, task: F) -> &mut Self
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.external_shutdown_task = Some(Box::pin(task));

        self
    }

    /// Describe the shutdown [`Topology`]: the stages in drain order and the
    /// components in each. Handy to log at startup so the shutdown ordering is
    /// visible — `println!("{}", app.topology())` prints a nested diagram, and
    /// [`Topology::to_json`] emits JSON.
    #[must_use]
    pub fn topology(&self) -> Topology {
        let names: Vec<String> = self
            .stages
            .iter()
            .flat_map(|s| &s.components)
            .map(|c| c.info().to_string())
            .collect();
        let labels: Vec<_> = self
            .stages
            .iter()
            .map(|s| s.pre_stop.as_ref().map(|p| p.label()))
            .collect();
        self.topology_named(&names, &labels)
    }

    fn topology_named(&self, names: &[String], labels: &[Option<String>]) -> Topology {
        let mut names = names.iter().cloned();
        Topology {
            stages: self
                .stages
                .iter()
                .enumerate()
                .map(|(index, stage)| TopologyStage {
                    index,
                    pre_stop: labels[index].clone(),
                    components: names.by_ref().take(stage.components.len()).collect(),
                    grace: stage.grace.unwrap_or(self.should_cancel),
                    grace_overridden: stage.grace.is_some(),
                    pre_stop_timeout: stage.pre_stop_timeout,
                })
                .collect(),
        }
    }

    /// Runs all components until completion or shutdown.
    ///
    /// This method:
    /// 1. Installs the shutdown triggers (signals, [`Mad::shutdown_on`],
    ///    [`Mad::shutdown_on_future`])
    /// 2. Calls `setup()` on all components (in order)
    /// 3. Starts all components concurrently
    /// 4. Waits for a shutdown trigger or for any component to return
    /// 5. Shuts the stages down in order: each stage's gate, then its drain,
    ///    then an abort of whatever is still running after its grace
    /// 6. Calls `close()` on all components (in order)
    ///
    /// When `setup()` fails, or a shutdown trigger fires before every
    /// `setup()` has finished, no component runs: `close()` is called on the
    /// components whose `setup()` finished, in declaration order. A trigger
    /// drops the `setup()` still in progress, and that component is not
    /// closed. [`shutdown_deadline`](Mad::shutdown_deadline) counts from the
    /// failure or the trigger and bounds those `close()` calls as it bounds a
    /// normal shutdown.
    ///
    /// # Errors
    ///
    /// See the returns below; aborted, abandoned and timed-out work is
    /// logged, not returned.
    ///
    /// # Returns
    ///
    /// * `Ok(())` if all components shut down cleanly, or were aborted or
    ///   abandoned at a grace or the [`shutdown_deadline`](Mad::shutdown_deadline)
    ///   (logged with `warn!`, not an error), or a trigger stopped startup
    /// * `Err(MadError)` if a `setup()` fails, a component's `run()` fails or
    ///   panics, a pre-stop gate panics, or a `close()` fails. A `setup()`
    ///   error is returned as-is unless a `close()` fails too, in which case
    ///   both are returned in an [`AggregateError`]
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use notmad::Mad;
    /// # async fn example() -> Result<(), notmad::MadError> {
    /// Mad::builder()
    ///     .add_wait()
    ///     .run()
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn run(&mut self) -> Result<(), MadError> {
        self.run_with_report().await.into_result()
    }

    /// Runs exactly as [`Mad::run`] does, and reports what happened: why the
    /// run ended, how each component's `run()` and `close()` ended, how each
    /// pre-stop gate ended, and whether the deadline cut anything short. Use it
    /// when aborted or abandoned components, or a deadline that fired, should
    /// change what the process does (an exit code, an alert); `run` only logs
    /// them.
    ///
    /// [`RunReport::result`](crate::RunReport::result) is what `run` would
    /// have returned, and [`RunReport::is_clean`](crate::RunReport::is_clean)
    /// says whether shutdown went as planned.
    ///
    /// ```rust
    /// # use notmad::{Component, ComponentInfo, ComponentOutcome, Ended, Mad, MadError, stage};
    /// # use std::time::Duration;
    /// # use tokio_util::sync::CancellationToken;
    /// # struct Hangs;
    /// # impl Component for Hangs {
    /// #     fn info(&self) -> ComponentInfo { "flusher".into() }
    /// #     async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
    /// #         std::future::pending().await
    /// #     }
    /// # }
    /// # tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true)
    /// #     .build().unwrap().block_on(async {
    /// let report = Mad::builder()
    /// #   .signals(false).shutdown_on_future(std::future::ready(()))
    ///     .add(stage(Hangs).cancellation(Some(Duration::from_secs(5))))
    ///     .run_with_report()
    ///     .await;
    ///
    /// assert!(report.result.is_ok()); // an abort is not an error...
    /// assert!(!report.is_clean()); // ...but it is not a clean shutdown
    /// assert_eq!(report.ended, Ended::ShutdownRequested);
    /// assert_eq!(report.components[0].name, "flusher");
    /// assert_eq!(report.components[0].outcome, ComponentOutcome::Aborted);
    /// # });
    /// ```
    pub async fn run_with_report(&mut self) -> RunReport {
        tracing::info!("running mad setup");

        let components: Vec<SharedComponent> = self
            .stages
            .iter()
            .flat_map(|s| s.components.iter().cloned())
            .collect();
        let stage_of: Vec<usize> = self
            .stages
            .iter()
            .enumerate()
            .flat_map(|(index, s)| std::iter::repeat_n(index, s.components.len()))
            .collect();
        let gates: Vec<Option<GateOutcome>> = self
            .stages
            .iter()
            .map(|s| s.pre_stop.as_ref().map(|_| GateOutcome::Skipped))
            .collect();
        let labels = gate_labels(&self.stages);
        let not_started = |names: &[String], result, ended| {
            report(
                &labels,
                result,
                ended,
                names,
                &stage_of,
                vec![ComponentOutcome::NotStarted; names.len()],
                vec![CloseOutcome::NotSetUp; names.len()],
                gates.clone(),
                false,
            )
        };

        let (names, failed) = component_names(&self.stages);
        if let Some(error) = failed {
            return not_started(&names, Err(error), Ended::SetupFailed);
        }
        tracing::debug!(
            "shutdown topology:\n{}",
            self.topology_named(&names, &labels)
        );

        if components.is_empty() {
            tracing::debug!("no components to run");
            tracing::info!("mad is closed down");
            return not_started(&names, Ok(()), Ended::NoComponents);
        }

        let triggers = Triggers {
            signals: self.handle_signals,
            token: self.external_shutdown.clone(),
            future: self.external_shutdown_task.take(),
        };
        let (trigger, watchers) = match triggers.install() {
            Ok(installed) => installed,
            Err(e) => {
                let error =
                    MadError::Inner(anyhow::anyhow!("install the shutdown signal handlers: {e}"));
                return not_started(&names, Err(error), Ended::SetupFailed);
            }
        };

        let (shutdown, set_up, stoppable) =
            match setup_components(&components, &names, &trigger, self.shutdown_deadline).await {
                Startup::Ready => {
                    tracing::debug!("running components");
                    let limits = Limits {
                        grace: self.should_cancel,
                        deadline: self.shutdown_deadline,
                    };
                    let shutdown =
                        runtime::run(&self.stages, &names, &labels, limits, &trigger).await;
                    (shutdown, components.len(), false)
                }
                Startup::Stopped {
                    result,
                    set_up,
                    close,
                    ended,
                    stoppable,
                } => (
                    Shutdown {
                        result,
                        close,
                        ended,
                        outcomes: vec![ComponentOutcome::NotStarted; components.len()],
                        gates: gates.clone(),
                        deadline_reached: false,
                    },
                    set_up,
                    stoppable,
                ),
            };
        let watchers = if stoppable {
            Some(watchers)
        } else {
            drop(watchers);
            None
        };
        let Closed {
            result: close_result,
            mut outcomes,
            deadline_reached,
        } = close_components(
            &components[..set_up],
            &names,
            shutdown.close,
            stoppable.then_some(&trigger),
        )
        .await;
        drop(watchers);
        outcomes.resize(components.len(), CloseOutcome::NotSetUp);

        tracing::info!("mad is closed down");
        let result = match (shutdown.result, close_result) {
            (Err(run), Err(close)) => Err(MadError::AggregateError(AggregateError::new(vec![
                run, close,
            ]))),
            (Ok(()), Ok(())) => Ok(()),
            (Ok(()), Err(close)) => Err(close),
            (Err(run), Ok(())) => Err(run),
        };
        report(
            &labels,
            result,
            shutdown.ended,
            &names,
            &stage_of,
            shutdown.outcomes,
            outcomes,
            shutdown.gates,
            shutdown.deadline_reached || deadline_reached,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn report(
    labels: &[Option<String>],
    result: Result<(), MadError>,
    ended: Ended,
    names: &[String],
    stage_of: &[usize],
    outcomes: Vec<ComponentOutcome>,
    closes: Vec<CloseOutcome>,
    gates: Vec<Option<GateOutcome>>,
    deadline_reached: bool,
) -> RunReport {
    RunReport {
        result,
        ended,
        components: names
            .iter()
            .zip(stage_of)
            .zip(outcomes.into_iter().zip(closes))
            .map(|((name, &stage), (outcome, close))| ComponentReport {
                name: name.clone(),
                stage,
                outcome,
                close,
            })
            .collect(),
        gates: labels
            .iter()
            .zip(gates)
            .enumerate()
            .filter_map(|(stage, (label, outcome))| {
                Some(GateReport {
                    stage,
                    label: label.clone()?,
                    outcome: outcome?,
                })
            })
            .collect(),
        deadline_reached,
    }
}

enum Startup {
    Ready,
    Stopped {
        result: Result<(), MadError>,
        set_up: usize,
        close: CloseBudget,
        ended: Ended,
        /// No trigger has fired yet and nothing bounds the close, so a
        /// trigger during it is the first request to stop and ends it.
        stoppable: bool,
    },
}

/// Every name up front, so no later log line or warning calls a user's
/// `info()` again: a panicking one would otherwise unwind out of `run()`
/// whenever that log level is enabled.
///
/// After a panic the remaining components are not asked; the report names
/// them, and the one that panicked, `unknown`.
fn component_names(stages: &[Stage]) -> (Vec<String>, Option<MadError>) {
    let mut names = Vec::new();
    let mut failed = None;
    for (stage, members) in stages.iter().enumerate() {
        for (member, comp) in members.components.iter().enumerate() {
            if failed.is_some() {
                names.push(ComponentInfo::default().to_string());
                continue;
            }
            match std::panic::catch_unwind(AssertUnwindSafe(|| comp.info().to_string())) {
                Ok(name) => names.push(name),
                Err(panic) => {
                    let message = runtime::panic::message(panic.as_ref());
                    tracing::error!(stage, member, "component info() panicked: {message}");
                    failed = Some(MadError::RunError {
                        run: anyhow::anyhow!(
                            "component info panicked: {message} (stage {stage}, member {member})"
                        ),
                    });
                    names.push(ComponentInfo::default().to_string());
                }
            }
        }
    }
    (names, failed)
}

/// Every gate's label up front, for the same reason as the names: `label()`
/// is user code, and the report needs it even when no log line is enabled.
/// A panicking one is logged and replaced by the default label.
fn gate_labels(stages: &[Stage]) -> Vec<Option<String>> {
    stages
        .iter()
        .enumerate()
        .map(|(stage, s)| {
            let gate = s.pre_stop.as_ref()?;
            Some(
                std::panic::catch_unwind(AssertUnwindSafe(|| gate.label())).unwrap_or_else(
                    |panic| {
                        let message = runtime::panic::message(panic.as_ref());
                        tracing::error!(stage, "pre-stop gate label() panicked: {message}");
                        "pre-stop".to_string()
                    },
                ),
            )
        })
        .collect()
}

async fn setup_components(
    components: &[SharedComponent],
    names: &[String],
    trigger: &CancellationToken,
    deadline: Option<Duration>,
) -> Startup {
    tracing::debug!("setting up components");

    for (index, (comp, name)) in components.iter().zip(names).enumerate() {
        tracing::trace!(component = %name, "mad setting up");

        let setup = tokio::select! {
            biased;
            () = trigger.cancelled() => return interrupted(index, deadline),
            setup = runtime::panic::caught(comp.setup()) => setup,
        };
        let error = match setup {
            Ok(Ok(()) | Err(MadError::SetupNotDefined)) => continue,
            Ok(Err(error)) => error,
            Err(message) => {
                tracing::error!(component = %name, "setup() panicked: {message}");
                MadError::RunError {
                    run: anyhow::anyhow!("component setup panicked: {message}"),
                }
            }
        };
        tracing::debug!(component = %name, "setup failed; closing the components already set up");
        return stopped(Err(error), index, deadline, Ended::SetupFailed);
    }
    if trigger.is_cancelled() {
        return interrupted(components.len(), deadline);
    }

    tracing::debug!("finished setting up components");
    Startup::Ready
}

fn interrupted(set_up: usize, deadline: Option<Duration>) -> Startup {
    tracing::info!(
        set_up,
        "shutdown triggered during setup; no component was started"
    );
    stopped(Ok(()), set_up, deadline, Ended::TriggeredDuringSetup)
}

/// Stopping startup is a shutdown trigger like any other: the deadline
/// counts from here.
fn stopped(
    result: Result<(), MadError>,
    set_up: usize,
    deadline: Option<Duration>,
    ended: Ended,
) -> Startup {
    Startup::Stopped {
        stoppable: result.is_err() && deadline.is_none(),
        result,
        set_up,
        close: Deadline::starting_now(deadline).close_budget(),
        ended,
    }
}

struct Closed {
    result: Result<(), MadError>,
    /// One per component passed in, in the same order.
    outcomes: Vec<CloseOutcome>,
    deadline_reached: bool,
}

async fn close_components(
    components: &[SharedComponent],
    names: &[String],
    budget: CloseBudget,
    stop: Option<&CancellationToken>,
) -> Closed {
    tracing::debug!("closing components");

    let not_closed = |from: usize| -> &[String] { &names[from..components.len()] };
    let mut outcomes = vec![CloseOutcome::Skipped; components.len()];
    let until = match budget {
        CloseBudget::Skip => {
            tracing::warn!(
                not_closed = ?not_closed(0),
                "shutdown deadline reached; close() skipped"
            );
            return Closed {
                result: Ok(()),
                outcomes,
                deadline_reached: true,
            };
        }
        CloseBudget::Until(at) => Some(at),
        CloseBudget::Unbounded => None,
    };

    let mut deadline_reached = false;
    let mut errors = Vec::new();
    for (index, (comp, name)) in components.iter().zip(names).enumerate() {
        tracing::trace!(component = %name, "mad closing");
        let close = async {
            let close = runtime::panic::caught(comp.close());
            match until {
                Some(at) => tokio::time::timeout_at(at, close).await.ok(),
                None => Some(close.await),
            }
        };
        let stopped = async {
            match stop {
                Some(trigger) => trigger.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let stopped_already = stop.is_some_and(CancellationToken::is_cancelled);
        let closed = tokio::select! {
            biased;
            () = stopped => {
                tracing::warn!(
                    not_closed = ?not_closed(index),
                    "shutdown requested during close() after a setup failure; the rest are not closed"
                );
                if !stopped_already {
                    outcomes[index] = CloseOutcome::CutOff;
                }
                break;
            }
            closed = close => closed,
        };
        let Some(closed) = closed else {
            tracing::warn!(
                not_closed = ?not_closed(index),
                "shutdown deadline reached during close(); the rest are not closed"
            );
            outcomes[index] = CloseOutcome::CutOff;
            deadline_reached = true;
            break;
        };
        outcomes[index] = match closed {
            Ok(Ok(()) | Err(MadError::CloseNotDefined)) => CloseOutcome::Closed,
            // One component failing to close is no reason to leave the
            // others' connections and files open.
            Ok(Err(e)) => {
                errors.push(e);
                CloseOutcome::Failed
            }
            Err(message) => {
                tracing::error!(component = %name, "close() panicked: {message}");
                errors.push(MadError::RunError {
                    run: anyhow::anyhow!("component close panicked: {message}"),
                });
                CloseOutcome::Panicked
            }
        };
    }

    tracing::debug!("closed components");

    let result = match errors.len() {
        0 => Ok(()),
        1 => Err(errors.remove(0)),
        _ => Err(MadError::AggregateError(AggregateError::new(errors))),
    };
    Closed {
        result,
        outcomes,
        deadline_reached,
    }
}
