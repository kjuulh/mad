//! `Mad::run_with_report`: why a run ended and what happened to every
//! component, `close()` and gate, matching what `run()` returns and logs.

mod support;

use notmad::{
    CloseOutcome as Close, Component, ComponentInfo, ComponentOutcome as Outcome, Ended,
    GateOutcome as Gate, Mad, MadError, RunReport, stage,
};
use support::*;
use tokio_util::sync::CancellationToken;
use tracing_test::traced_test;

fn outcomes(report: &RunReport) -> Vec<(&str, usize, Outcome, Close)> {
    report
        .components
        .iter()
        .map(|c| (c.name.as_str(), c.stage, c.outcome, c.close))
        .collect()
}

fn gates(report: &RunReport) -> Vec<(usize, &str, Gate)> {
    report
        .gates
        .iter()
        .map(|g| (g.stage, g.label.as_str(), g.outcome))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_clean_run_reports_every_component_drained_and_closed() {
    let clock = Clock::new();
    let report = mad_triggered_at(secs(2))
        .cancellation(Some(secs(5)))
        .add(
            stage(probe("a", &clock, Behaviour::DrainsIn(secs(1))))
                .and(probe("b", &clock, Behaviour::DrainsIn(secs(0))))
                .drain_after(secs(3)),
        )
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))))
        .add(stage(probe("d", &clock, Behaviour::DrainsIn(secs(0)))).pre_stop(|| async {}))
        .run_report_bounded()
        .await;

    assert!(report.result.is_ok());
    assert!(report.is_clean());
    assert_eq!(report.ended, Ended::ShutdownRequested);
    assert!(!report.deadline_reached);
    assert_eq!(
        outcomes(&report),
        vec![
            ("a", 0, Outcome::Drained, Close::Closed),
            ("b", 0, Outcome::Drained, Close::Closed),
            ("c", 1, Outcome::Drained, Close::Closed),
            ("d", 2, Outcome::Drained, Close::Closed),
        ]
    );
    assert_eq!(
        gates(&report),
        vec![
            (0, "drain-after 3s", Gate::Passed),
            (2, "pre-stop", Gate::Passed)
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_component_returning_on_its_own_ends_the_run_and_is_reported_as_exited() {
    let clock = Clock::new();
    let report = Mad::builder()
        .signals(false)
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(probe("b", &clock, Behaviour::ExitsAfter(secs(2))))
        .run_report_bounded()
        .await;

    assert_eq!(
        report.ended,
        Ended::ComponentReturned {
            name: "b".to_string(),
            stage: 1,
        }
    );
    assert_eq!(
        outcomes(&report),
        vec![
            ("a", 0, Outcome::Drained, Close::Closed),
            ("b", 1, Outcome::Exited, Close::Closed),
        ]
    );
    assert!(report.is_clean());
}

#[tokio::test(start_paused = true)]
async fn failures_and_panics_are_reported_per_component_and_in_the_result() {
    let clock = Clock::new();
    let report = mad_triggered_at(secs(5))
        .add(probe("fails", &clock, Behaviour::FailsAfter(secs(1))))
        .add(probe("panics", &clock, Behaviour::PanicsAfter(secs(1))))
        .add(probe("ok", &clock, Behaviour::DrainsIn(secs(0))))
        .run_report_bounded()
        .await;

    assert_eq!(
        report.ended,
        Ended::ComponentReturned {
            name: "fails".to_string(),
            stage: 0,
        }
    );
    assert_eq!(
        outcomes(&report),
        vec![
            ("fails", 0, Outcome::Failed, Close::Closed),
            ("panics", 1, Outcome::Panicked, Close::Closed),
            ("ok", 2, Outcome::Drained, Close::Closed),
        ]
    );
    assert_eq!(aggregated(report.result.unwrap_err()).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn an_abort_at_the_grace_and_a_gate_timeout_are_not_errors_but_not_clean() {
    let clock = Clock::new();
    let report = mad_triggered_at(secs(1))
        .add(
            stage(probe("hangs", &clock, Behaviour::Hangs))
                .pre_stop(std::future::pending::<()>)
                .pre_stop_timeout(secs(2))
                .cancellation(Some(secs(3))),
        )
        .run_report_bounded()
        .await;

    assert!(report.result.is_ok());
    assert!(!report.is_clean());
    assert!(!report.deadline_reached);
    assert_eq!(
        outcomes(&report),
        vec![("hangs", 0, Outcome::Aborted, Close::Closed)]
    );
    assert_eq!(gates(&report), vec![(0, "pre-stop", Gate::TimedOut)]);
}

#[tokio::test(start_paused = true)]
async fn a_panicking_gate_is_reported() {
    let clock = Clock::new();
    let report = mad_triggered_at(secs(1))
        .add(
            stage(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
                .pre_stop(|| async { panic!("gate boom") }),
        )
        .run_report_bounded()
        .await;

    assert_eq!(gates(&report), vec![(0, "pre-stop", Gate::Panicked)]);
    assert!(report.result.is_err());
}

// The deadline lands in stage 1's gate: that gate is cut off, stage 2's is
// skipped, every component still running is aborted and close() is skipped.
// The warn! line names exactly the components the report marks aborted.
#[tokio::test(start_paused = true)]
#[traced_test]
async fn the_deadline_is_reported_and_matches_the_warning() {
    let clock = Clock::new();
    let report = mad_triggered_at(secs(1))
        .shutdown_deadline(secs(10))
        .cancellation(Some(secs(5)))
        .add(probe("s0", &clock, Behaviour::DrainsIn(secs(1))))
        .add(stage(probe("s1", &clock, Behaviour::DrainsIn(secs(0)))).drain_after(secs(60)))
        .add(stage(probe("s2", &clock, Behaviour::DrainsIn(secs(0)))).drain_after(secs(5)))
        .run_report_bounded()
        .await;

    assert!(report.result.is_ok());
    assert!(report.deadline_reached);
    assert!(!report.is_clean());
    assert_eq!(
        outcomes(&report),
        vec![
            ("s0", 0, Outcome::Drained, Close::Skipped),
            ("s1", 1, Outcome::Aborted, Close::Skipped),
            ("s2", 2, Outcome::Aborted, Close::Skipped),
        ]
    );
    assert_eq!(
        gates(&report),
        vec![
            (1, "drain-after 60s", Gate::CutOff),
            (2, "drain-after 5s", Gate::Skipped)
        ]
    );
    assert!(logs_contain("aborted=[\"s1\", \"s2\"] abandoned=[]"));
}

#[tokio::test(start_paused = true)]
async fn close_outcomes_cover_failure_panic_and_a_deadline_cut() {
    struct PanicsInClose;
    impl Component for PanicsInClose {
        fn info(&self) -> ComponentInfo {
            "panics".into()
        }
        async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
            cancel.cancelled().await;
            Ok(())
        }
        async fn close(&self) -> Result<(), MadError> {
            panic!("close boom")
        }
    }

    let clock = Clock::new();
    let report = mad_triggered_at(secs(1))
        .shutdown_deadline(secs(10))
        .add(probe("fails", &clock, Behaviour::DrainsIn(secs(0))).failing_close())
        .add(PanicsInClose)
        .add(probe("slow", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(60)))
        .add(probe("after", &clock, Behaviour::DrainsIn(secs(0))))
        .run_report_bounded()
        .await;

    assert!(report.deadline_reached);
    assert_eq!(
        report
            .components
            .iter()
            .map(|c| c.close)
            .collect::<Vec<_>>(),
        vec![
            Close::Failed,
            Close::Panicked,
            Close::CutOff,
            Close::Skipped
        ]
    );
    assert_eq!(clock.now(), secs(11));
}

#[tokio::test(start_paused = true)]
async fn a_setup_failure_reports_what_was_set_up_and_closed() {
    let clock = Clock::new();
    let report = Mad::builder()
        .signals(false)
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).failing_setup())
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))))
        .run_report_bounded()
        .await;

    assert_eq!(report.ended, Ended::SetupFailed);
    assert_eq!(
        outcomes(&report),
        vec![
            ("a", 0, Outcome::NotStarted, Close::Closed),
            ("b", 1, Outcome::NotStarted, Close::NotSetUp),
            ("c", 2, Outcome::NotStarted, Close::NotSetUp),
        ]
    );
    assert!(!report.is_clean());
}

#[tokio::test(start_paused = true)]
async fn a_trigger_during_setup_is_told_apart_from_a_clean_run() {
    let clock = Clock::new();
    let report = mad_triggered_at(secs(5))
        .add(stage(probe("a", &clock, Behaviour::DrainsIn(secs(0)))).drain_after(secs(1)))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).setting_up_in(secs(10)))
        .run_report_bounded()
        .await;

    assert!(report.result.is_ok());
    assert_eq!(report.ended, Ended::TriggeredDuringSetup);
    assert_eq!(
        outcomes(&report),
        vec![
            ("a", 0, Outcome::NotStarted, Close::Closed),
            ("b", 1, Outcome::NotStarted, Close::NotSetUp),
        ]
    );
    assert_eq!(gates(&report), vec![(0, "drain-after 1s", Gate::Skipped)]);
}

#[tokio::test(start_paused = true)]
async fn a_trigger_cutting_the_close_after_a_setup_failure_is_reported() {
    let clock = Clock::new();
    let report = mad_triggered_at(secs(5))
        .add(probe("slow", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(1000)))
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .add(
            probe("fails", &clock, Behaviour::DrainsIn(secs(0)))
                .setting_up_in(secs(1))
                .failing_setup(),
        )
        .run_report_bounded()
        .await;

    assert_eq!(report.ended, Ended::SetupFailed);
    assert!(!report.deadline_reached);
    assert_eq!(
        report
            .components
            .iter()
            .map(|c| c.close)
            .collect::<Vec<_>>(),
        vec![Close::CutOff, Close::Skipped, Close::NotSetUp]
    );
}

#[tokio::test(start_paused = true)]
async fn a_deadline_cutting_the_close_after_a_setup_failure_is_reported() {
    let clock = Clock::new();
    let report = Mad::builder()
        .signals(false)
        .shutdown_deadline(secs(20))
        .add(probe("slow", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(1000)))
        .add(
            probe("fails", &clock, Behaviour::DrainsIn(secs(0)))
                .setting_up_in(secs(1))
                .failing_setup(),
        )
        .run_report_bounded()
        .await;

    assert!(report.deadline_reached);
    assert_eq!(
        report
            .components
            .iter()
            .map(|c| c.close)
            .collect::<Vec<_>>(),
        vec![Close::CutOff, Close::NotSetUp]
    );
}

#[tokio::test(start_paused = true)]
async fn no_components_is_reported() {
    let report = Mad::builder().signals(false).run_report_bounded().await;

    assert_eq!(report.ended, Ended::NoComponents);
    assert!(report.components.is_empty());
    assert!(report.is_clean());
}

#[tokio::test(start_paused = true)]
async fn a_panicking_info_reports_every_component_not_started() {
    struct BadInfo;
    impl Component for BadInfo {
        fn info(&self) -> ComponentInfo {
            panic!("info boom")
        }
        async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
            Ok(())
        }
    }
    let clock = Clock::new();
    let report = mad_triggered_at(secs(1))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(BadInfo)
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))))
        .run_report_bounded()
        .await;

    assert_eq!(report.ended, Ended::SetupFailed);
    assert_eq!(
        outcomes(&report),
        vec![
            ("a", 0, Outcome::NotStarted, Close::NotSetUp),
            ("unknown", 1, Outcome::NotStarted, Close::NotSetUp),
            ("unknown", 2, Outcome::NotStarted, Close::NotSetUp),
        ]
    );
    assert!(report.result.is_err());
}

#[tokio::test(start_paused = true)]
async fn run_returns_exactly_the_reports_result() {
    let clock = Clock::new();
    let build = |clock: &Clock| {
        let mut mad = mad_triggered_at(secs(1));
        mad.add(probe("a", clock, Behaviour::FailsDrainingIn(secs(0))).failing_close())
            .add(probe("b", clock, Behaviour::PanicsAfter(secs(3))));
        mad
    };
    let run = build(&clock).run_bounded().await.unwrap_err();
    let report = build(&clock).run_report_bounded().await;

    assert_eq!(report.result.unwrap_err().to_string(), run.to_string());
}

/// A gate whose `label()` panics. It is user code the report needs, so it is
/// read once, under `catch_unwind`, and replaced by the default.
struct BadLabel;

impl notmad::PreStop for BadLabel {
    fn wait(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }

    fn label(&self) -> String {
        panic!("label boom")
    }
}

#[tokio::test(start_paused = true)]
async fn a_panicking_gate_label_does_not_unwind_out_of_run_or_the_report() {
    let clock = Clock::new();
    mad_triggered_at(secs(1))
        .add(stage(probe("a", &clock, Behaviour::DrainsIn(secs(0)))).pre_stop(BadLabel))
        .run_bounded()
        .await
        .unwrap();

    let report = mad_triggered_at(secs(1))
        .add(stage(probe("a", &clock, Behaviour::DrainsIn(secs(0)))).pre_stop(BadLabel))
        .run_report_bounded()
        .await;
    assert!(report.result.is_ok());
    assert_eq!(gates(&report), vec![(0, "pre-stop", Gate::Passed)]);
}

#[tokio::test(start_paused = true)]
async fn a_deadline_during_a_drain_aborts_that_stage_and_every_later_one() {
    let clock = Clock::new();
    let report = mad_triggered_at(secs(1))
        .cancellation(Some(secs(30)))
        .shutdown_deadline(secs(10))
        .add(probe("s0", &clock, Behaviour::DrainsIn(secs(2))))
        .add(probe("s1", &clock, Behaviour::Hangs))
        .add(stage(probe("s2", &clock, Behaviour::DrainsIn(secs(0)))).drain_after(secs(1)))
        .run_report_bounded()
        .await;

    assert!(report.deadline_reached);
    assert_eq!(
        outcomes(&report),
        vec![
            ("s0", 0, Outcome::Drained, Close::Skipped),
            ("s1", 1, Outcome::Aborted, Close::Skipped),
            ("s2", 2, Outcome::Aborted, Close::Skipped),
        ]
    );
    assert_eq!(gates(&report), vec![(2, "drain-after 1s", Gate::Skipped)]);
}

// A component holding the shutdown token returns Ok as soon as it fires, so
// the trigger and its completion are ready together; the trigger is reported.
#[tokio::test(start_paused = true)]
async fn a_trigger_and_a_completion_together_report_the_trigger() {
    for _ in 0..20 {
        let stop = CancellationToken::new();
        let held = stop.clone();
        let s = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(secs(1)).await;
            s.cancel();
        });
        let report = Mad::builder()
            .signals(false)
            .shutdown_on(stop)
            .add_fn(move |_| {
                let held = held.clone();
                async move {
                    held.cancelled().await;
                    Ok(())
                }
            })
            .run_report_bounded()
            .await;
        assert_eq!(report.ended, Ended::ShutdownRequested);
    }
}
