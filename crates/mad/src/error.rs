use std::{error::Error, fmt::Display};

/// Error type for MAD operations.
///
/// This enum represents all possible errors that can occur during
/// the lifecycle of MAD components.
#[derive(thiserror::Error, Debug)]
pub enum MadError {
    /// Generic error wrapper for anyhow errors.
    ///
    /// This variant is used when components return errors via the `?` operator
    /// or when converting from `anyhow::Error`.
    #[error(transparent)]
    Inner(anyhow::Error),

    /// A failure notmad reports on a component's behalf: a component or
    /// pre-stop gate that panicked, or a `setup()`, `close()` or `info()`
    /// that panicked (`"component setup panicked: …"` and so on).
    #[error(transparent)]
    RunError {
        /// What failed, with the panic message.
        run: anyhow::Error,
    },

    /// For components to return from `close()`; notmad itself returns a
    /// failing `close()`'s own error as-is.
    #[error("component(s) failed during close")]
    CloseError {
        /// The underlying failure.
        #[source]
        close: anyhow::Error,
    },

    /// Multiple errors from different components.
    ///
    /// This is used when multiple components fail simultaneously,
    /// allowing all errors to be reported rather than just the first one.
    #[error("{0}")]
    AggregateError(AggregateError),

    /// Returned when a component doesn't implement the optional setup method.
    ///
    /// This is not typically an error condition as setup is optional.
    #[error("setup not defined")]
    SetupNotDefined,

    /// Returned when a component doesn't implement the optional close method.
    ///
    /// This is not typically an error condition as close is optional.
    #[error("close not defined")]
    CloseNotDefined,
}

impl From<anyhow::Error> for MadError {
    fn from(value: anyhow::Error) -> Self {
        Self::Inner(value)
    }
}

/// Container for multiple errors from different components.
///
/// When multiple components fail, their errors are collected
/// into this struct to provide complete error reporting.
#[derive(Debug, thiserror::Error)]
pub struct AggregateError {
    errors: Vec<MadError>,
}

impl AggregateError {
    pub(crate) fn new(errors: Vec<MadError>) -> Self {
        Self { errors }
    }

    /// Returns a slice of all contained errors, in the order they happened.
    ///
    /// # Example
    ///
    /// ```rust
    /// use notmad::{Mad, MadError};
    ///
    /// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
    /// let result = Mad::builder()
    ///     .signals(false)
    ///     .add_fn(|_| async { Err(anyhow::anyhow!("orders failed").into()) })
    ///     .run()
    ///     .await;
    ///
    /// match result {
    ///     Err(MadError::AggregateError(agg)) => {
    ///         for error in agg.get_errors() {
    ///             eprintln!("component error: {error}");
    ///         }
    ///         assert_eq!(agg.get_errors().len(), 1);
    ///     }
    ///     other => panic!("expected an AggregateError, got {other:?}"),
    /// }
    /// # });
    /// ```
    #[must_use]
    pub fn get_errors(&self) -> &[MadError] {
        &self.errors
    }

    /// Consumes the aggregate and returns its errors, in the order they
    /// happened.
    #[must_use]
    pub fn take_errors(self) -> Vec<MadError> {
        self.errors
    }
}

impl Display for AggregateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.errors.is_empty() {
            return Ok(());
        }

        if self.errors.len() == 1 {
            return write!(f, "{}", self.errors[0]);
        }

        writeln!(f, "{} component errors occurred:", self.errors.len())?;
        for (i, error) in self.errors.iter().enumerate() {
            write!(f, "\n[Component {}] {}", i + 1, error)?;

            // Print the error chain for each component error
            let mut source = error.source();
            let mut level = 1;
            while let Some(err) = source {
                write!(f, "\n  {level}. {err}")?;
                source = err.source();
                level += 1;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Component, ComponentInfo, Mad};
    use tokio_util::sync::CancellationToken;

    #[test]
    fn each_aggregated_error_lists_its_source_chain_numbered_from_one() {
        let deep = || {
            anyhow::Error::from(std::io::Error::other("disk gone"))
                .context("read config")
                .context("start db")
        };
        let agg = AggregateError::new(vec![MadError::Inner(deep()), MadError::Inner(deep())]);

        assert_eq!(agg.get_errors().len(), 2);
        assert_eq!(
            agg.to_string(),
            "2 component errors occurred:\n\
             \n[Component 1] start db\n  1. read config\n  2. disk gone\
             \n[Component 2] start db\n  1. read config\n  2. disk gone"
        );
    }

    #[test]
    fn test_error_chaining_display() {
        // Test single error with context chain
        let base_error = std::io::Error::new(std::io::ErrorKind::NotFound, "file not found");
        let error = anyhow::Error::from(base_error)
            .context("failed to read configuration")
            .context("unable to initialize database")
            .context("service startup failed");

        let mad_error = MadError::Inner(error);
        let display = format!("{}", mad_error);

        // Should display the top-level error message
        assert!(display.contains("service startup failed"));

        // Test error chain iteration
        if let MadError::Inner(ref e) = mad_error {
            let chain: Vec<String> = e.chain().map(|c| c.to_string()).collect();
            assert_eq!(chain.len(), 4);
            assert_eq!(chain[0], "service startup failed");
            assert_eq!(chain[1], "unable to initialize database");
            assert_eq!(chain[2], "failed to read configuration");
            assert_eq!(chain[3], "file not found");
        }
    }

    #[test]
    fn test_aggregate_error_display() {
        let error1 = MadError::Inner(
            anyhow::anyhow!("database connection failed")
                .context("failed to connect to PostgreSQL"),
        );

        let error2 = MadError::Inner(
            anyhow::anyhow!("port already in use")
                .context("failed to bind to port 8080")
                .context("web server initialization failed"),
        );

        let aggregate = MadError::AggregateError(AggregateError {
            errors: vec![error1, error2],
        });

        let display = format!("{}", aggregate);

        // Check that it shows multiple errors
        assert!(display.contains("2 component errors occurred"));
        assert!(display.contains("[Component 1]"));
        assert!(display.contains("[Component 2]"));

        // Check that context chains are displayed
        assert!(display.contains("failed to connect to PostgreSQL"));
        assert!(display.contains("database connection failed"));
        assert!(display.contains("web server initialization failed"));
        assert!(display.contains("failed to bind to port 8080"));
        assert!(display.contains("port already in use"));
    }

    #[test]
    fn test_single_error_aggregate() {
        let error = MadError::Inner(anyhow::anyhow!("single error"));
        let aggregate = AggregateError {
            errors: vec![error],
        };

        let display = format!("{}", aggregate);
        // Single error should be displayed directly
        assert!(display.contains("single error"));
        assert!(!display.contains("component errors occurred"));
    }

    #[test]
    fn test_error_source_chain() {
        let error = MadError::Inner(
            anyhow::anyhow!("root cause")
                .context("middle layer")
                .context("top layer"),
        );

        // Test that we can access the error chain
        if let MadError::Inner(ref e) = error {
            let chain: Vec<String> = e.chain().map(|c| c.to_string()).collect();
            assert_eq!(chain.len(), 3);
            assert_eq!(chain[0], "top layer");
            assert_eq!(chain[1], "middle layer");
            assert_eq!(chain[2], "root cause");
        } else {
            panic!("Expected MadError::Inner");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn test_component_error_propagation() {
        struct FailingComponent;

        impl Component for FailingComponent {
            fn info(&self) -> ComponentInfo {
                "test-component".into()
            }

            async fn run(&self, _cancel: CancellationToken) -> Result<(), MadError> {
                Err(anyhow::anyhow!("IO error")
                    .context("failed to open file")
                    .context("component initialization failed")
                    .into())
            }
        }

        let mut mad = Mad::builder();
        mad.add(FailingComponent)
            .cancellation(Some(std::time::Duration::from_millis(100)));
        let result = tokio::time::timeout(std::time::Duration::from_secs(24 * 3600), mad.run())
            .await
            .expect("run() did not return within a day of paused time");

        assert!(result.is_err());
        let error = result.unwrap_err();

        // Check error display
        let display = format!("{}", error);
        assert!(display.contains("component initialization failed"));
    }
}
