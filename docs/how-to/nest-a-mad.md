# Run a `Mad` inside another

Run a group of components as one component of a parent `Mad`, for example a worker pool with its own drain order, inside a service whose top-level `Mad` owns the process.

```rust
struct Workers;

impl Component for Workers {
    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        Mad::builder()
            .signals(false)       // the parent owns SIGTERM and Ctrl-C
            .shutdown_on(cancel)  // drain when the parent reaches this stage
            .cancellation(None)   // inherit the parent stage's grace, not 100 ms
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
- **The child's own grace applies first, and it defaults to 100 ms.** Without `cancellation(..)` on the child, the child aborts its components 100 ms after the parent reaches this stage, and the parent's 30 s is never used.
- **Inherit, or fit inside, the parent stage's grace.** When the parent's grace for `Workers` runs out, it aborts the component, and dropping the child's `run()` stops every child component at its next `.await`, ordered or not, and skips every child `close()`.
  - When the child is one stage and no component has a `close()`, set `cancellation(None)` and let the parent's grace be the only bound.
  - When the child's stage order or its `close()` hooks matter, give its stages the graces they need and a `shutdown_deadline` that fits under the parent stage's grace, so the child finishes in order before the parent aborts it.
- **A library that hands out a nested `Mad` as a `Component` ties its users to its notmad minor version.** The `Component` trait must be the one the user's `Mad` uses, so bumping notmad in that library is a breaking change for its users, who must bump notmad with it.
- A token cancelled before the child's `run()` starts nothing, so a parent that is already shutting down does not start the child.

[`examples/nested`](../../crates/mad/examples/nested/main.rs) shows the parent's grace stopping a child component that ignores its token.
