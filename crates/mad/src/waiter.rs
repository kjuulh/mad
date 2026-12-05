//! Waiter components for MAD.
//!
//! This module provides waiter components that simply wait for cancellation
//! without performing any work. Useful for keeping the application alive
//! or as placeholders in conditional component loading.

use tokio_util::sync::CancellationToken;

use crate::{Component, ComponentInfo, MadError, SharedComponent};

/// Waits for cancellation in place of a component, keeping its name
/// (`waiter/<name>`) so a disabled component still shows up in logs and the
/// topology. Without one it is named `waiter`.
#[derive(Default)]
pub struct Waiter {
    comp: Option<SharedComponent>,
}

impl Waiter {
    /// Stands in for `c`, whose `run` is never called.
    pub fn new(c: SharedComponent) -> Self {
        Self { comp: Some(c) }
    }
}

impl Component for Waiter {
    fn info(&self) -> ComponentInfo {
        match self.comp.as_ref().and_then(|c| c.info().name) {
            Some(name) => format!("waiter/{name}").into(),
            None => "waiter".into(),
        }
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        cancellation_token.cancelled().await;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IntoComponent;

    struct Named(Option<&'static str>);

    impl Component for Named {
        fn info(&self) -> ComponentInfo {
            self.0.map(ComponentInfo::from).unwrap_or_default()
        }

        async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
            unreachable!("a waiter never runs what it stands in for")
        }
    }

    #[test]
    fn a_waiter_is_named_after_what_it_stands_in_for() {
        assert_eq!(Waiter::default().info().to_string(), "waiter");
        assert_eq!(
            Waiter::new(Named(Some("http")).into_component())
                .info()
                .to_string(),
            "waiter/http"
        );
        assert_eq!(
            Waiter::new(Named(None).into_component()).info().to_string(),
            "waiter"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiter_returns_once_cancelled_without_running_what_it_stands_in_for() {
        let cancel = CancellationToken::new();
        let waiter = Waiter::new(Named(Some("http")).into_component());
        let token = cancel.child_token();
        let run = tokio::spawn(async move { waiter.run(token).await });
        tokio::task::yield_now().await;
        assert!(!run.is_finished());
        cancel.cancel();
        run.await.unwrap().unwrap();
    }
}
