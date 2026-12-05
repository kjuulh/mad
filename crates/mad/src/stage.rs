use tokio_util::sync::CancellationToken;

use crate::component::ClosureComponent;
use crate::{IntoComponent, MadError, SharedComponent};

/// A shutdown stage: one or more components that start and drain together (in
/// parallel). Create one with [`stage`], chain more components with
/// [`Stage::and`], and pass it to [`Mad::add`](crate::Mad::add).
pub struct Stage {
    pub(crate) components: Vec<SharedComponent>,
    pub(crate) pre_stop: Option<Box<dyn PreStop>>,
}

impl Stage {
    /// Add another component to this stage. Members of a stage run and drain in
    /// parallel.
    pub fn and(mut self, component: impl IntoComponent) -> Self {
        self.components.push(component.into_component());
        self
    }

    /// Add a closure component to this stage — sugar for [`Stage::and`] over an
    /// `add_fn`-style closure.
    pub fn and_fn<F, Fut>(self, f: F) -> Self
    where
        F: Fn(CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: futures::Future<Output = Result<(), MadError>> + Send + 'static,
    {
        self.and(ClosureComponent { inner: Box::new(f) })
    }

    /// Keep this stage **serving** for `delay` once shutdown reaches it, *before*
    /// its components are asked to drain — sugar for `.pre_stop(DrainAfter(delay))`.
    ///
    /// Sized to the ALB/ECS deregistration window: ECS deregisters the task from
    /// the target group (and drives the load balancer's connection draining) out
    /// of band, so the app just has to stay up long enough that already-routed /
    /// in-flight requests land on a live listener. After the delay, the stage
    /// drains normally (graceful cancel, then the force-timeout backstop).
    ///
    /// ```rust,no_run
    /// # use notmad::{Component, Mad, stage};
    /// # use std::time::Duration;
    /// # use tokio_util::sync::CancellationToken;
    /// # #[derive(Clone)] struct S;
    /// # impl Component for S { async fn run(&self, _: CancellationToken) -> Result<(), notmad::MadError> { Ok(()) } }
    /// # async fn example(http: S, grpc: S) -> Result<(), notmad::MadError> {
    /// Mad::builder()
    ///     .add(stage(http).and(grpc).drain_after(Duration::from_secs(20)))
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn drain_after(self, delay: std::time::Duration) -> Self {
        self.pre_stop(DrainAfter(delay))
    }

    /// Install a custom [`PreStop`] gate: the stage keeps serving until the gate
    /// resolves, then drains. Use [`DrainAfter`] for a fixed delay (see
    /// [`Stage::drain_after`]), or any async task — poll target health, wait for
    /// an in-flight counter to hit zero, block on a channel. The gate runs even
    /// if the stage's components have already returned. It must be
    /// self-bounding; the force-timeout only applies once draining has begun.
    pub fn pre_stop(mut self, pre_stop: impl PreStop) -> Self {
        self.pre_stop = Some(Box::new(pre_stop));
        self
    }
}

/// A pre-stop gate: an async task run once, when shutdown reaches a stage,
/// *before* that stage's components are cancelled. The stage keeps running (and
/// serving) until [`PreStop::wait`] resolves, then it drains as usual.
///
/// The common case is a fixed [`DrainAfter`] delay matching the ALB/ECS
/// deregistration window, but any async task works — poll a target-group health
/// signal, wait for an in-flight request counter to reach zero, block on a
/// channel, etc. Implemented for any `Fn() -> Future<Output = ()>`, so a closure
/// works directly.
///
/// The gate runs to completion once shutdown reaches its stage, whatever the
/// stage's components have done: it guards work outside the stage, so it still
/// runs when every component of the stage has already returned, when they return
/// while it waits, and when the shutdown was caused by a component crashing. A
/// gate that panics is reported as an error from [`Mad::run`](crate::Mad::run),
/// and its stage still drains.
///
/// The gate must be **self-bounding** (resolve in finite time): the force-timeout
/// configured via [`Mad::cancellation`](crate::Mad::cancellation) only kicks in *after* draining begins, so
/// a gate that never resolves stalls shutdown.
pub trait PreStop: Send + Sync + 'static {
    /// Keep the stage serving until this future resolves, then drain.
    fn wait(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>;

    /// Short label for the shutdown [`Topology`](crate::Topology) diagram. Defaults to `"pre-stop"`.
    fn label(&self) -> String {
        "pre-stop".to_string()
    }
}

/// The common [`PreStop`] gate: keep the stage serving for a fixed delay (≈ the
/// ALB/ECS deregistration window) before draining. See [`Stage::drain_after`].
pub struct DrainAfter(pub std::time::Duration);

impl PreStop for DrainAfter {
    fn wait(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        let delay = self.0;
        Box::pin(async move { tokio::time::sleep(delay).await })
    }

    fn label(&self) -> String {
        format!("drain-after {:?}", self.0)
    }
}

impl<F, Fut> PreStop for F
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    fn wait(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(self())
    }
}

/// Start a [`Stage`] from a single component; chain more with [`Stage::and`]:
///
/// ```rust
/// # use notmad::{Component, Mad, stage};
/// # use tokio_util::sync::CancellationToken;
/// # #[derive(Clone)] struct S;
/// # impl Component for S { async fn run(&self, _: CancellationToken) -> Result<(), notmad::MadError> { Ok(()) } }
/// # let (http, grpc) = (S, S);
/// Mad::builder().add(stage(http).and(grpc));
/// ```
pub fn stage(component: impl IntoComponent) -> Stage {
    Stage {
        components: vec![component.into_component()],
        pre_stop: None,
    }
}

/// Anything [`Mad::add`](crate::Mad::add) accepts: a single component (a one-member stage), or a
/// [`Stage`] built with [`stage`] + [`Stage::and`].
///
/// `and` lives on [`Stage`], not on components, so a lone component and "a stage
/// of components" stay distinct — you opt into a stage explicitly via [`stage`].
pub trait IntoStage {
    /// Convert into a [`Stage`].
    fn into_stage(self) -> Stage;
}

impl<T: IntoComponent> IntoStage for T {
    fn into_stage(self) -> Stage {
        Stage {
            components: vec![self.into_component()],
            pre_stop: None,
        }
    }
}

impl IntoStage for Stage {
    fn into_stage(self) -> Stage {
        self
    }
}
