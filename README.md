# notmad

notmad runs the long-lived parts of a Rust service (servers, consumers, background workers) side by side and shuts them down **in order, within a time budget**. You do not have to choose between a load balancer that still sends requests to a stopping service and an orchestrator that kills it after a fixed period.

## Install

```toml
[dependencies]
notmad = "0.15"
tokio = { version = "1", features = ["full"] }
tokio-util = "0.7"
```

## Quick start

A component runs until its cancellation token fires, then stops:

```rust
use notmad::{Component, Mad};
use tokio_util::sync::CancellationToken;

struct MyService;

impl Component for MyService {
    async fn run(&self, cancel: CancellationToken) -> Result<(), notmad::MadError> {
        println!("running");
        cancel.cancelled().await;
        println!("stopped");
        Ok(())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    Mad::builder().add(MyService).run().await?;
    Ok(())
}
```

`run()` returns on SIGTERM or Ctrl-C, or when any component returns. Components can also implement `setup()` and `close()`, and a closure works as a component through `add_fn`.

## Shut down in stages

Each `add` call is a **stage**. Every stage starts at once. On shutdown, stages drain in the order they were added, each fully before the next, so put the ingress first and what it depends on later:

```rust
use notmad::{Mad, stage};
use std::time::Duration;

Mad::builder()
    .add(stage(http).and(grpc).drain_after(Duration::from_secs(20))) // stays up while the load balancer deregisters
    .add(consumer)
    .add(publisher)                                                  // still running while the others drain
    .run()
    .await?;
```

`drain_after` (or any `pre_stop` gate) keeps a stage serving for a while before its components are cancelled. `app.topology()` prints the resulting order.

## Shutdown timeouts

By default every stage gets 100 ms (`Mad::cancellation`) before notmad aborts what is still running, gates are unbounded, and nothing caps the total. To stop in order before your platform's SIGKILL (ECS `stopTimeout`, the Kubernetes termination grace period), bound the whole shutdown and give the slow stages their own grace:

```rust
app.cancellation(Some(Duration::from_secs(5)))
    .add(stage(http).drain_after(Duration::from_secs(20)))
    .add(stage(buffer_flush).cancellation(Some(Duration::from_secs(30))))
    .shutdown_deadline(Duration::from_secs(100)); // ECS kills at 120 s
```

What outlives its grace or the deadline is aborted at its next `.await` and named in a `warn!` line; that is not an error from `run()`. [Fit shutdown inside a kill deadline](docs/how-to/fit-shutdown-in-a-kill-deadline.md) walks through choosing the values, and `cargo run -p notmad --example shutdown_timeouts` shows each limit fire.

## More

- [API documentation](https://docs.rs/notmad)
- How-to: [fit shutdown inside a kill deadline](docs/how-to/fit-shutdown-in-a-kill-deadline.md), [run a `Mad` inside another](docs/how-to/nest-a-mad.md)
- Reference: [shutdown](docs/shutdown.md): startup, phases, limits, bounds and what is not guaranteed
- [Examples](crates/mad/examples)
- [Changelog](CHANGELOG.md), including breaking changes and migrations
- Decision records: [bounded shutdown stages](docs/decisions/0001-stage-timeouts-and-gate-fix.md), [startup failures and triggers during setup](docs/decisions/0002-setup-failure-and-trigger-during-setup.md)

The canonical repository is [git.kjuulh.io/kjuulh/mad](https://git.kjuulh.io/kjuulh/mad); GitHub is a mirror. MIT licensed.
