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

By default every stage gets the same 100 ms grace (`Mad::cancellation`) before notmad aborts what is still running. Gates are unbounded, and nothing caps the total. To fit shutdown inside a kill deadline, such as ECS `stopTimeout` or the Kubernetes termination grace period:

1. **Bound the whole shutdown** below the kill deadline. `run()` returns by this time after the trigger, `close()` included:

   ```rust
   app.shutdown_deadline(Duration::from_secs(100)); // ECS kills at 120 s
   ```

2. **Give each stage the grace it needs.** A stage without its own grace inherits `Mad::cancellation`:

   ```rust
   app.cancellation(Some(Duration::from_secs(5)))
       .add(stage(http))                                                // 5 s
       .add(stage(buffer_flush).cancellation(Some(Duration::from_secs(30)))); // 30 s
   ```

3. **Bound gates that wait on something external:**

   ```rust
   app.add(stage(http).pre_stop(wait_for_jobs).pre_stop_timeout(Duration::from_secs(60)));
   ```

When a grace or the deadline runs out, notmad aborts the components still running: each is dropped at its next `.await`. A `warn!` line names them. Aborts are not errors from `run()`. Run [`examples/shutdown_timeouts`](crates/mad/examples/shutdown_timeouts/main.rs) to see each limit fire:

```sh
cargo run -p notmad --example shutdown_timeouts
```

[docs/shutdown.md](docs/shutdown.md) is the reference for what each limit does, the bounds notmad guarantees, and what it does not.

## More

- [API documentation](https://docs.rs/notmad)
- [Examples](crates/mad/examples)
- [Changelog](CHANGELOG.md), including breaking changes and migrations
- [Decision record: bounded shutdown stages](docs/decisions/0001-stage-timeouts-and-gate-fix.md)

The canonical repository is [git.kjuulh.io/kjuulh/mad](https://git.kjuulh.io/kjuulh/mad); GitHub is a mirror. MIT licensed.
