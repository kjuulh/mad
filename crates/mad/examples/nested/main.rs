//! A `Mad` inside a component of another `Mad`.
//!
//! The parent owns the process signals and the shutdown order. Its second
//! stage, `workers`, runs a child `Mad` with `signals(false)` and
//! `shutdown_on(token)`, so the child starts draining exactly when the parent
//! reaches that stage, after the parent's `http` stage has stopped.
//!
//! The child's `stuck` component ignores its token in a stage told to wait
//! forever. The parent's grace for `workers` (500 ms) is what ends it: the
//! parent aborts the `workers` component, dropping the child's `run()` future
//! stops the child's components, and `stuck`'s drop guard runs. Give a child
//! limits that fit inside its parent stage's grace, or this is how it ends.
//!
//! The parent triggers itself after one second so the example finishes on its
//! own; Ctrl-C works too.
//!
//! Run with: `cargo run -p notmad --example nested`

use std::time::{Duration, Instant};

use notmad::{Component, ComponentInfo, Mad, MadError, stage};
use tokio_util::sync::CancellationToken;

fn log(started: Instant, line: &str) {
    println!("[{:>5} ms] {line}", started.elapsed().as_millis());
}

struct Workers {
    started: Instant,
}

impl Component for Workers {
    fn info(&self) -> ComponentInfo {
        "workers".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        let started = self.started;
        let mut child = Mad::builder();
        child
            .signals(false)
            .shutdown_on(cancel)
            .add(
                stage(Queue {
                    started,
                    name: "child/orders",
                })
                .and(Queue {
                    started,
                    name: "child/emails",
                }),
            )
            .add(stage(Stuck { started }).cancellation(None));
        child.run().await
    }
}

struct Queue {
    started: Instant,
    name: &'static str,
}

impl Component for Queue {
    fn info(&self) -> ComponentInfo {
        self.name.into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        cancel.cancelled().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        log(self.started, &format!("{} drained", self.name));
        Ok(())
    }
}

struct Stuck {
    started: Instant,
}

struct Dropped(Instant);

impl Drop for Dropped {
    fn drop(&mut self) {
        log(
            self.0,
            "child/stuck dropped: the parent's grace aborted the child Mad",
        );
    }
}

impl Component for Stuck {
    fn info(&self) -> ComponentInfo {
        "child/stuck".into()
    }

    async fn run(&self, _cancel: CancellationToken) -> Result<(), MadError> {
        let _dropped = Dropped(self.started);
        std::future::pending().await
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let started = Instant::now();

    Mad::builder()
        .shutdown_on_future(tokio::time::sleep(Duration::from_secs(1)))
        .add_fn(move |cancel: CancellationToken| async move {
            cancel.cancelled().await;
            log(started, "http stopped");
            Ok(())
        })
        .add(stage(Workers { started }).cancellation(Some(Duration::from_millis(500))))
        .run()
        .await?;

    log(started, "parent returned");
    Ok(())
}
