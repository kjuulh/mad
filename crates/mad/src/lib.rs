//! # MAD - Lifecycle Manager for Rust Applications
//!
//! A simple lifecycle manager for long-running Rust applications. Run multiple services
//! concurrently with graceful shutdown handling.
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
//! ## Features
//!
//! - Run multiple components concurrently
//! - Graceful shutdown with cancellation tokens
//! - Optional lifecycle hooks: `setup()`, `run()`, `close()`
//! - Automatic error aggregation
//! - SIGTERM and Ctrl+C signal handling

mod component;
mod error;
mod mad;
mod runtime;
mod stage;
mod topology;
mod waiter;

pub use component::{Component, ComponentInfo, IntoComponent, SharedComponent};
pub use error::{AggregateError, MadError};
pub use mad::Mad;
pub use stage::{DrainAfter, IntoStage, PreStop, Stage, stage};
pub use topology::{Topology, TopologyStage};
