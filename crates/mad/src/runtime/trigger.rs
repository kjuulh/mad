use std::{future::Future, pin::Pin};

use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub(crate) struct Triggers {
    pub(crate) signals: bool,
    pub(crate) token: Option<CancellationToken>,
    pub(crate) future: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl Triggers {
    /// Returns a token cancelled by whichever trigger fires first, and the
    /// watchers that cancel it. Dropping the watchers aborts them, so nothing
    /// installed here outlives `run()`, the `shutdown_on_future` future
    /// included.
    ///
    /// The external token is the parent rather than a watched token so that
    /// one cancelled before `run()` is seen by setup's first check, whatever
    /// order the runtime polls tasks in.
    ///
    /// The signal handlers are registered here, not inside the watcher, so a
    /// signal that arrives before the runtime first polls the watcher is
    /// still caught rather than killing the process.
    pub(crate) fn install(self) -> std::io::Result<(CancellationToken, JoinSet<()>)> {
        let fired = self
            .token
            .as_ref()
            .map_or_else(CancellationToken::new, CancellationToken::child_token);
        let mut watchers = JoinSet::new();

        if self.signals {
            let mut interrupt = signal(SignalKind::interrupt())?;
            let mut terminate = signal(SignalKind::terminate())?;
            let fired = fired.clone();
            watchers.spawn(async move {
                tokio::select! {
                    _ = interrupt.recv() => {}
                    _ = terminate.recv() => {}
                }
                tracing::debug!("shutdown signal received");
                fired.cancel();
            });
        }
        if let Some(task) = self.future {
            let fired = fired.clone();
            watchers.spawn(async move {
                task.await;
                tracing::debug!("external shutdown future resolved");
                fired.cancel();
            });
        }

        Ok((fired, watchers))
    }
}
