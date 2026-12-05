use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::component::ClosureComponent;
use crate::runtime::{self, CloseBudget, Deadline, Limits, Shutdown, Triggers};
use crate::waiter::Waiter;
use crate::{
    AggregateError, IntoComponent, IntoStage, MadError, SharedComponent, Stage, Topology,
    TopologyStage,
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
        self.topology_named(&names)
    }

    fn topology_named(&self, names: &[String]) -> Topology {
        let mut names = names.iter().cloned();
        Topology {
            stages: self
                .stages
                .iter()
                .enumerate()
                .map(|(index, stage)| TopologyStage {
                    index,
                    pre_stop: stage.pre_stop.as_ref().map(|p| p.label()),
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
        tracing::info!("running mad setup");

        let components: Vec<SharedComponent> = self
            .stages
            .iter()
            .flat_map(|s| s.components.iter().cloned())
            .collect();
        let names = component_names(&self.stages)?;
        tracing::debug!("shutdown topology:\n{}", self.topology_named(&names));

        if components.is_empty() {
            tracing::debug!("no components to run");
            tracing::info!("mad is closed down");
            return Ok(());
        }

        let triggers = Triggers {
            signals: self.handle_signals,
            token: self.external_shutdown.clone(),
            future: self.external_shutdown_task.take(),
        };
        let (trigger, watchers) = triggers.install().map_err(|e| {
            MadError::Inner(anyhow::anyhow!("install the shutdown signal handlers: {e}"))
        })?;

        let (run_result, set_up, budget, stoppable) =
            match setup_components(&components, &names, &trigger, self.shutdown_deadline).await {
                Startup::Ready => {
                    tracing::debug!("running components");
                    let limits = Limits {
                        grace: self.should_cancel,
                        deadline: self.shutdown_deadline,
                    };
                    let Shutdown { result, close } =
                        runtime::run(&self.stages, &names, limits, &trigger).await;
                    (result, components.len(), close, false)
                }
                Startup::Stopped {
                    result,
                    set_up,
                    close,
                    stoppable,
                } => (result, set_up, close, stoppable),
            };
        let watchers = if stoppable {
            Some(watchers)
        } else {
            drop(watchers);
            None
        };
        let close_result = close_components(
            &components[..set_up],
            &names,
            budget,
            stoppable.then_some(&trigger),
        )
        .await;
        drop(watchers);

        tracing::info!("mad is closed down");
        match (run_result, close_result) {
            (Err(run), Err(close)) => Err(MadError::AggregateError(AggregateError::new(vec![
                run, close,
            ]))),
            (Ok(()), Ok(())) => Ok(()),
            (Ok(()), Err(close)) => Err(close),
            (Err(run), Ok(())) => Err(run),
        }
    }
}

enum Startup {
    Ready,
    Stopped {
        result: Result<(), MadError>,
        set_up: usize,
        close: CloseBudget,
        /// No trigger has fired yet and nothing bounds the close, so a
        /// trigger during it is the first request to stop and ends it.
        stoppable: bool,
    },
}

/// Every name up front, so no later log line or warning calls a user's
/// `info()` again: a panicking one would otherwise unwind out of `run()`
/// whenever that log level is enabled.
fn component_names(stages: &[Stage]) -> Result<Vec<String>, MadError> {
    let mut names = Vec::new();
    for (stage, members) in stages.iter().enumerate() {
        for (member, comp) in members.components.iter().enumerate() {
            let name = std::panic::catch_unwind(AssertUnwindSafe(|| comp.info().to_string()))
                .map_err(|panic| {
                    let message = runtime::panic::message(panic.as_ref());
                    tracing::error!(stage, member, "component info() panicked: {message}");
                    MadError::RunError {
                        run: anyhow::anyhow!(
                            "component info panicked: {message} (stage {stage}, member {member})"
                        ),
                    }
                })?;
            names.push(name);
        }
    }
    Ok(names)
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
        return stopped(Err(error), index, deadline);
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
    stopped(Ok(()), set_up, deadline)
}

/// Stopping startup is a shutdown trigger like any other: the deadline
/// counts from here.
fn stopped(result: Result<(), MadError>, set_up: usize, deadline: Option<Duration>) -> Startup {
    Startup::Stopped {
        stoppable: result.is_err() && deadline.is_none(),
        result,
        set_up,
        close: Deadline::starting_now(deadline).close_budget(),
    }
}

async fn close_components(
    components: &[SharedComponent],
    names: &[String],
    budget: CloseBudget,
    stop: Option<&CancellationToken>,
) -> Result<(), MadError> {
    tracing::debug!("closing components");

    let not_closed = |from: usize| -> &[String] { &names[from..components.len()] };
    let until = match budget {
        CloseBudget::Skip => {
            tracing::warn!(
                not_closed = ?not_closed(0),
                "shutdown deadline reached; close() skipped"
            );
            return Ok(());
        }
        CloseBudget::Until(at) => Some(at),
        CloseBudget::Unbounded => None,
    };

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
        let closed = tokio::select! {
            biased;
            () = stopped => {
                tracing::warn!(
                    not_closed = ?not_closed(index),
                    "shutdown requested during close() after a setup failure; the rest are not closed"
                );
                break;
            }
            closed = close => closed,
        };
        let Some(closed) = closed else {
            tracing::warn!(
                not_closed = ?not_closed(index),
                "shutdown deadline reached during close(); the rest are not closed"
            );
            break;
        };
        let closed = closed.map_err(|message| {
            tracing::error!(component = %name, "close() panicked: {message}");
            MadError::RunError {
                run: anyhow::anyhow!("component close panicked: {message}"),
            }
        });
        match closed.and_then(|closed| closed) {
            Ok(()) | Err(MadError::CloseNotDefined) => {}
            // One component failing to close is no reason to leave the
            // others' connections and files open.
            Err(e) => errors.push(e),
        }
    }

    tracing::debug!("closed components");

    match errors.len() {
        0 => Ok(()),
        1 => Err(errors.remove(0)),
        _ => Err(MadError::AggregateError(AggregateError::new(errors))),
    }
}
