//! Closures as components: `Mad::add_fn` adds one as its own stage, and
//! `stage(..).and_fn` adds one to a stage next to a regular component. Every
//! component here returns on its own, and the first one to return starts
//! shutdown, so the example ends by itself.
//!
//! Run with: `cargo run -p notmad --example fn`

use notmad::{ComponentInfo, stage};
use tokio_util::sync::CancellationToken;
use tracing::Level;

struct WaitServer {}
impl notmad::Component for WaitServer {
    fn info(&self) -> ComponentInfo {
        "WaitServer".into()
    }

    async fn run(&self, cancellation: CancellationToken) -> Result<(), notmad::MadError> {
        let millis_wait = rand::random_range(500..3000);

        tracing::debug!("waiting: {}ms", millis_wait);

        // Simulates a server running for some time, which stops early when
        // asked to drain.
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_millis(millis_wait)) => {}
            () = cancellation.cancelled() => tracing::debug!("WaitServer: cancelled, stopping"),
        }

        Ok(())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(Level::TRACE)
        .init();

    let item = "some item".to_string();

    notmad::Mad::builder()
        // A regular component and a closure draining together in one stage.
        .add(stage(WaitServer {}).and_fn(|cancel| async move {
            cancel.cancelled().await;
            tracing::debug!("closure next to WaitServer: cancelled, stopping");
            Ok(())
        }))
        .add_fn(|_cancel| async move {
            let millis_wait = 50;

            tracing::debug!("waiting: {}ms", millis_wait);

            // Simulates a server running for some time. Is normally supposed to be futures blocking indefinitely
            tokio::time::sleep(std::time::Duration::from_millis(millis_wait)).await;

            Ok(())
        })
        .add_fn(move |_cancel| {
            // I am an actual closure

            let item = item.clone();

            async move {
                let _item = item;

                let millis_wait = 50;

                tracing::debug!("waiting: {}ms", millis_wait);

                // Simulates a server running for some time. Is normally supposed to be futures blocking indefinitely
                tokio::time::sleep(std::time::Duration::from_millis(millis_wait)).await;

                Ok(())
            }
        })
        .run()
        .await?;

    Ok(())
}
