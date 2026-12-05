use std::{future::Future, pin::Pin};

use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

pub(crate) struct Triggers {
    pub(crate) signals: bool,
    pub(crate) token: Option<CancellationToken>,
    pub(crate) future: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl Triggers {
    /// Returns a token cancelled by whichever trigger fires first.
    ///
    /// The watchers are detached rather than owned by `run()`: a user's
    /// `shutdown_on_future` future is polled until it resolves, even after
    /// `run()` has returned, and dropping it early would be observable through
    /// its drop side effects.
    pub(crate) fn install(self) -> CancellationToken {
        let fired = CancellationToken::new();

        if self.signals {
            let fired = fired.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = signal_unix_terminate() => {}
                }
                tracing::debug!("shutdown signal received");
                fired.cancel();
            });
        }
        if let Some(external) = self.token {
            let fired = fired.clone();
            tokio::spawn(async move {
                external.cancelled().await;
                tracing::debug!("external shutdown token cancelled");
                fired.cancel();
            });
        }
        if let Some(task) = self.future {
            let fired = fired.clone();
            tokio::spawn(async move {
                task.await;
                tracing::debug!("external shutdown future resolved");
                fired.cancel();
            });
        }

        fired
    }
}

async fn signal_unix_terminate() {
    let mut sigterm = signal(SignalKind::terminate()).expect("Failed to bind SIGTERM handler");
    sigterm.recv().await;
}
