# Run a `Mad` inside another

Run a group of components as one component of a parent `Mad`, for example a worker pool with its own drain order, inside a service whose top-level `Mad` owns the process.

```rust
struct Workers;

impl Component for Workers {
    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        Mad::builder()
            .signals(false)       // the parent owns SIGTERM and Ctrl-C
            .shutdown_on(cancel)  // drain when the parent reaches this stage
            .add(queue_consumer)
            .add(outbox)
            .run()
            .await
    }
}

Mad::builder()
    .add(http)
    .add(stage(Workers).cancellation(Some(Duration::from_secs(30))))
    .run()
    .await?;
```

- **Turn the child's signals off.** Two `Mad`s both trapping SIGTERM race each other; only the top-level one should.
- **Fit the child's limits inside the parent stage's grace.** When the parent's grace for `Workers` runs out, it aborts the component, and dropping the child's `run()` stops every child component at its next `.await`, ordered or not, and skips every child `close()`. Give the child a `shutdown_deadline` a little below that grace if its own order or its `close()` hooks matter.
- A token cancelled before the child's `run()` starts nothing, so a parent that is already shutting down does not start the child.

[`examples/nested`](../../crates/mad/examples/nested/main.rs) shows the parent's grace stopping a child component that ignores its token.
