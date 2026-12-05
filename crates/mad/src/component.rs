use std::{fmt::Display, pin::Pin, sync::Arc};

use tokio_util::sync::CancellationToken;

use crate::MadError;

/// What a [`Component`] says about itself: its name in logs, warnings, errors
/// and the [`Topology`](crate::Topology). Without a name it displays as
/// `unknown`.
///
/// Usually built from a string:
///
/// ```rust
/// use notmad::ComponentInfo;
///
/// let info: ComponentInfo = "orders/http".into();
/// assert_eq!(info.to_string(), "orders/http");
/// assert_eq!(ComponentInfo::new().to_string(), "unknown");
/// ```
#[derive(Default, Clone)]
pub struct ComponentInfo {
    pub(crate) name: Option<String>,
}

impl Display for ComponentInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name.as_deref().unwrap_or("unknown"))
    }
}

impl ComponentInfo {
    /// An info without a name, the same as [`ComponentInfo::default`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the name, replacing any earlier one.
    pub fn with_name(&mut self, name: impl Into<String>) -> &mut Self {
        self.name = Some(name.into());
        self
    }
}

impl From<String> for ComponentInfo {
    fn from(value: String) -> Self {
        Self { name: Some(value) }
    }
}
impl From<&str> for ComponentInfo {
    fn from(value: &str) -> Self {
        Self {
            name: Some(value.into()),
        }
    }
}

/// Trait for implementing MAD components.
///
/// Components represent individual services or tasks that run as part
/// of your application. Each component has its own lifecycle with
/// optional setup and cleanup phases.
///
/// # Example
///
/// ```rust
/// use notmad::{Component, ComponentInfo, MadError};
/// use tokio_util::sync::CancellationToken;
///
/// struct DatabaseConnection {
///     url: String,
/// }
///
/// impl Component for DatabaseConnection {
///     fn info(&self) -> ComponentInfo {
///         "database".into()
///     }
///
///     async fn setup(&self) -> Result<(), MadError> {
///         println!("Connecting to database...");
///         // Initialize connection pool
///         Ok(())
///     }
///
///     async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
///         // Keep connection alive, handle queries
///         cancel.cancelled().await;
///         Ok(())
///     }
///
///     async fn close(&self) -> Result<(), MadError> {
///         println!("Closing database connection...");
///         // Clean up resources
///         Ok(())
///     }
/// }
/// ```
pub trait Component: Send + Sync + 'static {
    /// The component's name.
    ///
    /// This name is used in logging and error messages to identify
    /// which component is being processed. [`Mad::run`](crate::Mad::run)
    /// calls it once per component, before any `setup()`; if it panics,
    /// `run()` returns an error and nothing is set up.
    ///
    /// # Default
    ///
    /// An info without a name, displayed as `unknown`.
    fn info(&self) -> ComponentInfo {
        ComponentInfo::default()
    }

    /// Optional setup phase called before the component starts running.
    ///
    /// Use this for initialization tasks like:
    /// - Establishing database connections
    /// - Loading configuration
    /// - Preparing resources
    ///
    /// # Default
    ///
    /// Returns `MadError::SetupNotDefined` which is handled gracefully.
    ///
    /// `setup()` runs on every component in declaration order, after the
    /// shutdown triggers are installed. If a trigger fires while it runs,
    /// its future is dropped at the next `.await` and `close()` is not called
    /// on this component, so keep it cancel-safe or idempotent.
    ///
    /// # Errors
    ///
    /// If setup fails with an error other than `SetupNotDefined`, no
    /// component runs: `close()` is called on the components whose `setup()`
    /// finished (in declaration order, not on this one), and
    /// [`Mad::run`](crate::Mad::run) returns the error.
    fn setup(&self) -> impl Future<Output = Result<(), MadError>> + Send + '_ {
        async { Err(MadError::SetupNotDefined) }
    }

    /// Main execution phase of the component.
    ///
    /// This method should contain the primary logic of your component.
    /// It should respect the cancellation token and shut down gracefully
    /// when cancellation is requested.
    ///
    /// # Arguments
    ///
    /// * `cancellation_token` - Signal for graceful shutdown
    ///
    /// # Implementation Guidelines
    ///
    /// - Check `cancellation_token.is_cancelled()` periodically
    /// - Use `tokio::select!` with `cancellation_token.cancelled()` for async operations
    /// - Clean up resources before returning
    ///
    /// # Errors
    ///
    /// Returning at all, `Ok` or `Err`, starts shutdown of every other
    /// component. An error is returned from [`Mad::run`](crate::Mad::run),
    /// together with any others.
    fn run(
        &self,
        cancellation_token: CancellationToken,
    ) -> impl Future<Output = Result<(), MadError>> + Send + '_;

    /// Optional cleanup phase called after the component stops.
    ///
    /// Use this for cleanup tasks like:
    /// - Flushing buffers
    /// - Closing connections
    /// - Saving state
    ///
    /// # Default
    ///
    /// Returns `MadError::CloseNotDefined` which is handled gracefully.
    ///
    /// # Errors
    ///
    /// An error (or a panic) does not stop the other components from
    /// closing; every one is returned from [`Mad::run`](crate::Mad::run),
    /// together in an [`AggregateError`](crate::AggregateError) when there
    /// are several.
    fn close(&self) -> impl Future<Output = Result<(), MadError>> + Send + '_ {
        async { Err(MadError::CloseNotDefined) }
    }
}

trait AsyncComponent: Send + Sync + 'static {
    fn info_async(&self) -> ComponentInfo;

    fn setup_async(&self) -> Pin<Box<dyn Future<Output = Result<(), MadError>> + Send + '_>>;

    fn run_async(
        &self,
        cancellation_token: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), MadError>> + Send + '_>>;

    fn close_async(&self) -> Pin<Box<dyn Future<Output = Result<(), MadError>> + Send + '_>>;
}

impl<E: Component> AsyncComponent for E {
    fn info_async(&self) -> ComponentInfo {
        self.info()
    }

    fn setup_async(&self) -> Pin<Box<dyn Future<Output = Result<(), MadError>> + Send + '_>> {
        Box::pin(self.setup())
    }

    fn run_async(
        &self,
        cancellation_token: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), MadError>> + Send + '_>> {
        Box::pin(self.run(cancellation_token))
    }

    fn close_async(&self) -> Pin<Box<dyn Future<Output = Result<(), MadError>> + Send + '_>> {
        Box::pin(self.close())
    }
}

/// A type-erased, cheaply cloneable handle to a component: what
/// [`IntoComponent`] produces and what a [`Stage`](crate::Stage) holds. Clones
/// share the same component.
#[derive(Clone)]
pub struct SharedComponent {
    component: Arc<dyn AsyncComponent>,
}

impl SharedComponent {
    /// The component's [`Component::info`].
    #[must_use]
    pub fn info(&self) -> ComponentInfo {
        self.component.info_async()
    }

    pub(crate) async fn setup(&self) -> Result<(), MadError> {
        self.component.setup_async().await
    }

    pub(crate) async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        self.component.run_async(cancellation_token).await
    }

    pub(crate) async fn close(&self) -> Result<(), MadError> {
        self.component.close_async().await
    }
}

/// Trait for converting types into components.
///
/// This trait is automatically implemented for all types that implement
/// `Component + Send + Sync + 'static`, allowing them to be added to MAD
/// directly without manual conversion.
///
/// # Example
///
/// ```rust
/// use notmad::{Component, IntoComponent, Mad};
/// # use tokio_util::sync::CancellationToken;
///
/// struct MyService;
///
/// # impl Component for MyService {
/// #     async fn run(&self, _: CancellationToken) -> Result<(), notmad::MadError> { Ok(()) }
/// # }
///
/// // MyService automatically implements IntoComponent
/// Mad::builder()
///     .add(MyService);  // Works directly
/// ```
pub trait IntoComponent {
    /// Converts self into an Arc-wrapped component.
    fn into_component(self) -> SharedComponent;
}

impl<T: Component> IntoComponent for T {
    fn into_component(self) -> SharedComponent {
        SharedComponent {
            component: Arc::new(self),
        }
    }
}

pub(crate) struct ClosureComponent<F, Fut>
where
    F: Fn(CancellationToken) -> Fut + Send + Sync + 'static,
    Fut: futures::Future<Output = Result<(), MadError>> + Send + 'static,
{
    pub(crate) inner: F,
}

impl<F, Fut> Component for ClosureComponent<F, Fut>
where
    F: Fn(CancellationToken) -> Fut + Send + Sync + 'static,
    Fut: futures::Future<Output = Result<(), MadError>> + Send + 'static,
{
    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        (self.inner)(cancellation_token).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_component_info_without_a_name_displays_as_unknown_until_named() {
        let mut info = ComponentInfo::new();
        assert_eq!(info.to_string(), "unknown");
        info.with_name("http").with_name("grpc");
        assert_eq!(info.to_string(), "grpc");
    }
}
