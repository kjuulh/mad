use std::{fmt::Display, pin::Pin, sync::Arc};

use tokio_util::sync::CancellationToken;

use crate::MadError;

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
    pub fn new() -> Self {
        Self::default()
    }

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
    /// Returns an optional name for the component.
    ///
    /// This name is used in logging and error messages to identify
    /// which component is being processed.
    ///
    /// # Default
    ///
    /// Returns `None` if not overridden.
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
    /// Any error returned will trigger shutdown of all other components.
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
    /// Errors during close are logged but don't prevent other components
    /// from closing.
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
    #[inline(always)]
    fn info_async(&self) -> ComponentInfo {
        self.info()
    }

    #[inline(always)]
    fn setup_async(&self) -> Pin<Box<dyn Future<Output = Result<(), MadError>> + Send + '_>> {
        Box::pin(self.setup())
    }

    #[inline(always)]
    fn run_async(
        &self,
        cancellation_token: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), MadError>> + Send + '_>> {
        Box::pin(self.run(cancellation_token))
    }

    #[inline(always)]
    fn close_async(&self) -> Pin<Box<dyn Future<Output = Result<(), MadError>> + Send + '_>> {
        Box::pin(self.close())
    }
}

#[derive(Clone)]
pub struct SharedComponent {
    component: Arc<dyn AsyncComponent + Send + Sync + 'static>,
}

impl SharedComponent {
    #[inline(always)]
    pub fn info(&self) -> ComponentInfo {
        self.component.info_async()
    }

    #[inline(always)]
    pub(crate) async fn setup(&self) -> Result<(), MadError> {
        self.component.setup_async().await
    }

    #[inline(always)]
    pub(crate) async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        self.component.run_async(cancellation_token).await
    }

    #[inline(always)]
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
    pub(crate) inner: Box<F>,
}

impl<F, Fut> ClosureComponent<F, Fut>
where
    F: Fn(CancellationToken) -> Fut + Send + Sync + 'static,
    Fut: futures::Future<Output = Result<(), MadError>> + Send + 'static,
{
    pub async fn execute(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        (*self.inner)(cancellation_token).await?;

        Ok(())
    }
}

impl<F, Fut> Component for ClosureComponent<F, Fut>
where
    F: Fn(CancellationToken) -> Fut + Send + Sync + 'static,
    Fut: futures::Future<Output = Result<(), MadError>> + Send + 'static,
{
    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        self.execute(cancellation_token).await
    }
}
