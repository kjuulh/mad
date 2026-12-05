//! No user hook panic unwinds out of `run()`: a panicking `setup()`,
//! `close()` or `info()` comes back as an error, and the components already
//! set up are still closed.

mod support;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use notmad::{Component, ComponentInfo, Mad, MadError};
use support::*;
use tokio_util::sync::CancellationToken;
use tracing_test::traced_test;

struct PanicsIn {
    hook: &'static str,
}

impl Component for PanicsIn {
    fn info(&self) -> ComponentInfo {
        if self.hook == "info" {
            panic!("info boom");
        }
        "panics".into()
    }

    async fn setup(&self) -> Result<(), MadError> {
        if self.hook == "setup" {
            tokio::time::sleep(secs(1)).await;
            panic!("setup boom");
        }
        Ok(())
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        cancel.cancelled().await;
        Ok(())
    }

    async fn close(&self) -> Result<(), MadError> {
        match self.hook {
            "close" => panic!("close boom"),
            "setup" => panic!("closed although its setup() never finished"),
            _ => Ok(()),
        }
    }
}

fn run_error(err: &MadError) -> String {
    match err {
        MadError::RunError { run } => run.to_string(),
        other => panic!("expected RunError, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_panicking_setup_is_an_error_and_what_was_set_up_is_closed() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(PanicsIn { hook: "setup" })
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await;

    assert_eq!(
        clock.events(),
        vec![
            (secs(0), "a setup".to_string()),
            (secs(1), "a closed".to_string())
        ]
    );
    assert_eq!(
        run_error(&res.unwrap_err()),
        "component setup panicked: setup boom"
    );
}

#[tokio::test(start_paused = true)]
async fn a_panicking_close_is_an_error_and_later_components_are_still_closed() {
    let clock = Clock::new();
    let res = mad_triggered_at(secs(2))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(PanicsIn { hook: "close" })
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await;

    assert!(clock.saw("a closed"));
    assert!(clock.saw("c closed"));
    assert_eq!(clock.now(), secs(2));
    assert_eq!(
        run_error(&res.unwrap_err()),
        "component close panicked: close boom"
    );
}

#[tokio::test(start_paused = true)]
async fn a_close_panic_and_a_trigger_after_a_setup_failure_both_hold() {
    let clock = Clock::new();
    let res = mad_triggered_at(secs(5))
        .add(PanicsIn { hook: "close" })
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(1000)))
        .add(
            probe("c", &clock, Behaviour::DrainsIn(secs(0)))
                .setting_up_in(secs(1))
                .failing_setup(),
        )
        .run_bounded()
        .await;

    assert_eq!(clock.now(), secs(5));
    assert!(!clock.saw("b closed"));
    assert_eq!(
        aggregated(res.unwrap_err()),
        vec!["c setup failed", "component close panicked: close boom"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_panicking_close_is_aggregated_with_close_errors() {
    let clock = Clock::new();
    let res = mad_triggered_at(secs(2))
        .add(PanicsIn { hook: "close" })
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).failing_close())
        .run_bounded()
        .await;

    assert_eq!(
        aggregated(res.unwrap_err()),
        vec!["component close panicked: close boom", "b close failed"]
    );
}

// A capturing subscriber at trace level turns on every log line that names a
// component; none of them may call info() again.
#[tokio::test(start_paused = true)]
#[traced_test]
async fn a_panicking_info_is_an_error_whatever_the_log_level() {
    let res = mad_triggered_at(secs(2))
        .add(PanicsIn { hook: "info" })
        .run_bounded()
        .await;

    assert_eq!(
        run_error(&res.unwrap_err()),
        "component info panicked: info boom (stage 0, member 0)"
    );
}

/// Panics on any call after the first, so a log line or warning that asks
/// for the name again would unwind out of `run()`.
struct NamedOnce(Arc<AtomicUsize>);

impl Component for NamedOnce {
    fn info(&self) -> ComponentInfo {
        if self.0.fetch_add(1, Ordering::SeqCst) > 0 {
            panic!("info() called again");
        }
        "named-once".into()
    }

    async fn setup(&self) -> Result<(), MadError> {
        Ok(())
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        cancel.cancelled().await;
        std::future::pending().await
    }

    async fn close(&self) -> Result<(), MadError> {
        tokio::time::sleep(secs(100)).await;
        Ok(())
    }
}

// Trace level enables every line that names a component: setup, run, the
// abort at the grace and the close the deadline cuts off.
#[tokio::test(start_paused = true)]
#[traced_test]
async fn info_is_called_once_through_setup_abort_and_a_deadline_cut_close() {
    let calls = Arc::new(AtomicUsize::new(0));
    mad_triggered_at(secs(2))
        .cancellation(Some(secs(1)))
        .shutdown_deadline(secs(3))
        .add(NamedOnce(calls.clone()))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(logs_contain("component=named-once"));
    assert!(logs_contain("aborted=[\"named-once\"]"));
    assert!(logs_contain("not_closed=[\"named-once\"]"));
}

/// Panics in the plain `fn` part of a hook, before any future exists.
struct PanicsBeforeItsFuture {
    hook: &'static str,
}

impl Component for PanicsBeforeItsFuture {
    fn info(&self) -> ComponentInfo {
        "eager".into()
    }

    fn setup(&self) -> impl Future<Output = Result<(), MadError>> + Send + '_ {
        assert!(self.hook != "setup", "eager setup boom");
        async { Ok(()) }
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        cancel.cancelled().await;
        Ok(())
    }

    fn close(&self) -> impl Future<Output = Result<(), MadError>> + Send + '_ {
        assert!(self.hook != "close", "eager close boom");
        async { Ok(()) }
    }
}

#[tokio::test(start_paused = true)]
async fn a_setup_that_panics_before_returning_its_future_is_an_error() {
    let res = mad_triggered_at(secs(2))
        .add(PanicsBeforeItsFuture { hook: "setup" })
        .run_bounded()
        .await;

    assert_eq!(
        run_error(&res.unwrap_err()),
        "component setup panicked: eager setup boom"
    );
}

#[tokio::test(start_paused = true)]
async fn a_close_that_panics_before_returning_its_future_under_a_deadline_is_an_error() {
    let clock = Clock::new();
    let res = mad_triggered_at(secs(2))
        .shutdown_deadline(secs(10))
        .add(PanicsBeforeItsFuture { hook: "close" })
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await;

    assert!(clock.saw("c closed"));
    assert_eq!(
        run_error(&res.unwrap_err()),
        "component close panicked: eager close boom"
    );
}
