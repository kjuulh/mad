//! forest-server's regression test for the pre-stop gate, ported from
//! `understory-io/forest` `apps/forest/crates/forest-server/src/release_drain.rs`
//! (main `8025a4fd`). forest kept a `HoldForDrain` component in the gated stage
//! only so that notmad would not skip its gate; the port drops it, so this test
//! passes only if the gate runs on a stage whose components have all returned.
//!
//! `ReleaseDrain` here is a cut-down copy that keeps what the test observes:
//! releases are tracked, draining closes the tracker, and the drain reports
//! whether every release stopped within its window. It accepts forest's
//! interrupt and handover graces so the test body matches forest's, but never
//! reaches them: the release finishes inside the window.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use notmad::{Component, ComponentInfo, Mad, MadError, PreStop, Stage, stage};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const INTERRUPT_GRACE: Duration = Duration::from_secs(15);
const HANDOVER_GRACE: Duration = Duration::from_secs(5);
const EXIT_MARGIN: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct ReleaseDrain {
    inner: Arc<Inner>,
}

struct Inner {
    timeout: Duration,
    tracker: TaskTracker,
    drained: CancellationToken,
    stopped_every_release: AtomicBool,
}

impl ReleaseDrain {
    fn with_graces(
        timeout: Duration,
        _interrupt_grace: Duration,
        _handover_grace: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                timeout,
                tracker: TaskTracker::new(),
                drained: CancellationToken::new(),
                stopped_every_release: AtomicBool::new(false),
            }),
        }
    }

    fn stopped_every_release(&self) -> bool {
        self.inner.drained.is_cancelled() && self.inner.stopped_every_release.load(Ordering::SeqCst)
    }

    fn spawn<F>(&self, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.inner.tracker.spawn(task);
    }

    fn start_draining(&self) {
        self.inner.tracker.close();
    }

    async fn drain(&self) {
        let _drained = self.inner.drained.clone().drop_guard();
        self.start_draining();
        if tokio::time::timeout(self.inner.timeout, self.inner.tracker.wait())
            .await
            .is_ok()
        {
            self.inner
                .stopped_every_release
                .store(true, Ordering::SeqCst);
        }
    }
}

/// forest's `staged_shutdown`, without `HoldForDrain` in the gated stage.
fn staged_shutdown(drain: &ReleaseDrain, at_sigterm: Stage, after_drain: Stage) -> Mad {
    let mut mad = Mad::builder();
    mad.add(at_sigterm.and(CloseClaims(drain.clone())))
        .add(after_drain.pre_stop(AwaitDrain(drain.clone())))
        .cancellation(Some(EXIT_MARGIN));
    mad
}

struct CloseClaims(ReleaseDrain);

impl Component for CloseClaims {
    fn info(&self) -> ComponentInfo {
        "forest-server/release-drain".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        cancellation_token.cancelled().await;
        self.0.start_draining();
        Ok(())
    }
}

struct AwaitDrain(ReleaseDrain);

impl PreStop for AwaitDrain {
    fn wait(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.0.drain())
    }

    fn label(&self) -> String {
        "after the release drain".into()
    }
}

fn release_task(
    drain: &ReleaseDrain,
    work: impl Future<Output = anyhow::Result<()>> + Send + 'static,
) -> tokio::sync::oneshot::Receiver<anyhow::Result<()>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    drain.spawn(async move {
        let result = work.await;
        let _ = tx.send(result);
    });
    rx
}

fn run(
    mut mad: Mad,
    shutdown: &CancellationToken,
) -> tokio::task::JoinHandle<Result<(), MadError>> {
    mad.signals(false).shutdown_on(shutdown.clone());
    tokio::spawn(async move { mad.run().await })
}

struct Returns;

impl Component for Returns {
    async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn the_drain_runs_even_when_everything_after_it_has_already_returned() {
    let drain = ReleaseDrain::with_graces(Duration::from_secs(60), INTERRUPT_GRACE, HANDOVER_GRACE);
    let release = release_task(&drain, async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(())
    });
    let mad = staged_shutdown(&drain, stage(Returns), stage(Returns).and(Returns));

    run(mad, &CancellationToken::new()).await.unwrap().unwrap();
    assert!(drain.stopped_every_release());
    release.await.unwrap().unwrap();
}
