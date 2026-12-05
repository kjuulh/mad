//! # notmad
//!
//! Runs the long-lived parts of a service (servers, consumers, background
//! workers) side by side, and shuts them down in order, within a time budget.
//!
//! ## Quick Start
//!
//! ```rust,no_run
//! use notmad::{Component, Mad};
//! use tokio_util::sync::CancellationToken;
//!
//! struct MyService;
//!
//! impl Component for MyService {
//!     async fn run(&self, cancel: CancellationToken) -> Result<(), notmad::MadError> {
//!         println!("Running...");
//!         cancel.cancelled().await;
//!         println!("Stopped");
//!         Ok(())
//!     }
//! }
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     Mad::builder()
//!         .add(MyService)
//!         .run()
//!         .await?;
//!     Ok(())
//! }
//! ```
//!
//! ## What it does
//!
//! - **Components** ([`Component`], or a closure with [`Mad::add_fn`]) run
//!   concurrently, each with a cancellation token; any one returning starts
//!   shutdown. Optional `setup()` and `close()` hooks run before and after.
//! - **Stages**: each [`Mad::add`] is a stage, and stages drain in the order
//!   added, each fully before the next. Group components into one stage with
//!   [`stage`] and [`Stage::and`].
//! - **Pre-stop gates** ([`Stage::drain_after`], [`Stage::pre_stop`]) keep a
//!   stage serving while a load balancer deregisters it.
//! - **Limits**: a grace per stage ([`Mad::cancellation`],
//!   [`Stage::cancellation`]), a gate timeout ([`Stage::pre_stop_timeout`]) and
//!   one deadline for the whole shutdown ([`Mad::shutdown_deadline`]). What
//!   outlives its grace is aborted.
//! - **Triggers**: SIGTERM and Ctrl-C ([`Mad::signals`]), a token
//!   ([`Mad::shutdown_on`]) or a future ([`Mad::shutdown_on_future`]),
//!   observed from before the first `setup()`.
//! - **Errors** from components, panics in any hook and failed `close()`
//!   calls are returned from [`Mad::run`] together; `close()` runs on every
//!   component that was set up, even after one fails, within the deadline.
//!
//! The shutdown reference,
//! [`docs/shutdown.md`](https://git.kjuulh.io/kjuulh/mad/src/tag/v0.15.0/docs/shutdown.md)
//! in the repository, covers the phases, the limits and the bounds notmad
//! keeps.

#![warn(missing_docs)]

mod component;
mod error;
mod mad;
mod report;
mod runtime;
mod stage;
mod topology;
mod waiter;

pub use component::{Component, ComponentInfo, IntoComponent, SharedComponent};
pub use error::{AggregateError, MadError};
pub use mad::Mad;
pub use report::{
    CloseOutcome, ComponentOutcome, ComponentReport, Ended, GateOutcome, GateReport, RunReport,
};
pub use stage::{DrainAfter, IntoStage, PreStop, Stage, stage};
pub use topology::{Topology, TopologyStage};
