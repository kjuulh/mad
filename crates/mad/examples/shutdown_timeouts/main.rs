//! Bounding a staged shutdown: a gate with a timeout, a grace per stage, and
//! one deadline for the whole thing.
//!
//! The shape is a service behind a load balancer:
//!   * stage 0 — `http`: keeps serving through a pre-stop gate while the load
//!     balancer deregisters the task, then drains quickly;
//!   * stage 1 — `buffer`: flushes buffered events, which can take a while, so
//!     it gets a longer grace of its own;
//!   * stage 2 — `stuck`: a component that ignores its token, as a bug would,
//!     in a stage told to wait for its components however long they take.
//!
//! Each stage gets its own limit, and `shutdown_deadline` caps the total below
//! whatever kills the process (ECS `stopTimeout`, the Kubernetes termination
//! grace period): it is what finally stops `stuck`. The durations are scaled
//! down so the example runs in about three seconds; the `warn!` lines show what
//! each limit cut short.
//!
//! Run with: `cargo run -p notmad --example shutdown_timeouts`

use std::time::{Duration, Instant};

use notmad::{Component, ComponentInfo, Mad, MadError, stage};
use tokio_util::sync::CancellationToken;

struct Http;

impl Component for Http {
    fn info(&self) -> ComponentInfo {
        "http".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        cancel.cancelled().await;
        println!("http: draining in-flight requests");
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(())
    }
}

struct Buffer;

impl Component for Buffer {
    fn info(&self) -> ComponentInfo {
        "buffer".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        cancel.cancelled().await;
        println!("buffer: flushing");
        tokio::time::sleep(Duration::from_millis(700)).await;
        println!("buffer: flushed");
        Ok(())
    }
}

struct Stuck;

impl Component for Stuck {
    fn info(&self) -> ComponentInfo {
        "stuck".into()
    }

    async fn run(&self, _cancel: CancellationToken) -> Result<(), MadError> {
        std::future::pending().await
    }
}

/// Stands in for a gate that waits on something external, such as in-flight
/// jobs finishing elsewhere, which may never happen.
async fn wait_for_external_drain() {
    std::future::pending::<()>().await
}

#[tokio::main]
async fn main() -> Result<(), MadError> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .init();

    let mut app = Mad::builder();
    app.cancellation(Some(Duration::from_millis(200)))
        .add(
            stage(Http)
                .pre_stop(wait_for_external_drain)
                .pre_stop_timeout(Duration::from_millis(500)),
        )
        .add(stage(Buffer).cancellation(Some(Duration::from_secs(1))))
        .add(stage(Stuck).cancellation(None))
        .shutdown_deadline(Duration::from_secs(2))
        // Stands in for SIGTERM arriving after a second.
        .shutdown_on_future(tokio::time::sleep(Duration::from_secs(1)));

    println!("{}", app.topology());

    let started = Instant::now();
    app.run().await?;
    println!("stopped {:?} after the start", started.elapsed());
    Ok(())
}
