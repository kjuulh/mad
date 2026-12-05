//! Startup: what `run()` does when a `setup()` fails or a shutdown trigger
//! fires before every component is set up (docs/decisions/0002).

mod support;

use notmad::{Mad, MadError, stage};
use support::*;
use tokio_util::sync::CancellationToken;

#[tokio::test(start_paused = true)]
async fn setup_failure_closes_only_the_components_set_up_in_declaration_order() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .add(
            stage(probe("a", &clock, Behaviour::DrainsIn(secs(0)))).and(probe(
                "b",
                &clock,
                Behaviour::DrainsIn(secs(0)),
            )),
        )
        .add(
            probe("c", &clock, Behaviour::DrainsIn(secs(0)))
                .setting_up_in(secs(2))
                .failing_setup(),
        )
        .add(probe("d", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await;

    assert_eq!(
        clock.events(),
        vec![
            (secs(0), "a setup".to_string()),
            (secs(0), "b setup".to_string()),
            (secs(0), "c setup".to_string()),
            (secs(2), "c set up".to_string()),
            (secs(2), "a closed".to_string()),
            (secs(2), "b closed".to_string()),
        ]
    );
    match res.unwrap_err() {
        MadError::Inner(e) => assert_eq!(e.to_string(), "c setup failed"),
        other => panic!("expected the setup error itself, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn close_errors_after_a_setup_failure_are_returned_with_it() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).failing_close())
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).failing_close())
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))).failing_setup())
        .run_bounded()
        .await;

    let errors = aggregated(res.unwrap_err());
    assert_eq!(errors[0], "c setup failed");
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[1].contains("a close failed"), "{errors:?}");
    assert!(errors[1].contains("b close failed"), "{errors:?}");
}

#[tokio::test(start_paused = true)]
async fn the_deadline_counts_from_a_setup_failure_and_bounds_close() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .shutdown_deadline(secs(20))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(1000)))
        .add(
            probe("b", &clock, Behaviour::DrainsIn(secs(0)))
                .setting_up_in(secs(1))
                .failing_setup(),
        )
        .run_bounded()
        .await;

    assert!(res.is_err());
    assert!(!clock.saw("a closed"));
    assert_eq!(clock.now(), secs(21));
}

#[tokio::test(start_paused = true)]
async fn close_after_a_setup_failure_is_unbounded_without_a_deadline_or_trigger() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(1000)))
        .add(
            probe("b", &clock, Behaviour::DrainsIn(secs(0)))
                .setting_up_in(secs(1))
                .failing_setup(),
        )
        .run_bounded()
        .await;

    assert!(res.is_err());
    assert_eq!(clock.at("a closed"), secs(1001));
}

#[tokio::test(start_paused = true)]
async fn a_trigger_during_close_after_a_setup_failure_stops_it_without_a_deadline() {
    let clock = Clock::new();
    let res = mad_triggered_at(secs(5))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).failing_close())
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(1000)))
        .add(
            probe("c", &clock, Behaviour::DrainsIn(secs(0)))
                .setting_up_in(secs(1))
                .failing_setup(),
        )
        .run_bounded()
        .await;

    assert_eq!(clock.now(), secs(5));
    assert!(clock.saw("a closed"));
    assert!(!clock.saw("b closed"));
    assert_eq!(
        aggregated(res.unwrap_err()),
        vec!["c setup failed", "a close failed"]
    );
}

#[tokio::test(start_paused = true)]
async fn with_a_deadline_a_trigger_does_not_shorten_close_after_a_setup_failure() {
    let clock = Clock::new();
    let res = mad_triggered_at(secs(5))
        .shutdown_deadline(secs(20))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(10)))
        .add(
            probe("b", &clock, Behaviour::DrainsIn(secs(0)))
                .setting_up_in(secs(1))
                .failing_setup(),
        )
        .run_bounded()
        .await;

    assert!(res.is_err());
    assert_eq!(clock.at("a closed"), secs(11));
}

// The trigger fired before the close began, so without a deadline nothing is
// closed: it is a request to stop that arrived first.
#[tokio::test(start_paused = true)]
async fn a_setup_failing_in_the_tick_a_trigger_fires_returns_the_setup_error() {
    let clock = Clock::new();
    let stop = CancellationToken::new();
    let res = Mad::builder()
        .signals(false)
        .shutdown_on(stop.clone())
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(
            probe("b", &clock, Behaviour::DrainsIn(secs(0)))
                .cancelling_in_setup(&stop)
                .failing_setup(),
        )
        .run_bounded()
        .await;

    match res.unwrap_err() {
        MadError::Inner(e) => assert_eq!(e.to_string(), "b setup failed"),
        other => panic!("expected the setup error itself, got {other:?}"),
    }
    assert_eq!(clock.names(), vec!["a setup", "b setup"]);
}

#[tokio::test(start_paused = true)]
async fn a_failing_first_setup_closes_nothing() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).failing_setup())
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await;

    assert!(res.is_err());
    assert_eq!(clock.names(), vec!["a setup"]);
}

#[tokio::test(start_paused = true)]
async fn a_trigger_during_setup_drops_it_and_closes_what_was_set_up() {
    let clock = Clock::new();
    mad_triggered_at(secs(5))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).setting_up_in(secs(10)))
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(
        clock.events(),
        vec![
            (secs(0), "a setup".to_string()),
            (secs(0), "b setup".to_string()),
            (secs(5), "b setup dropped".to_string()),
            (secs(5), "a closed".to_string()),
        ]
    );
    assert_eq!(clock.now(), secs(5));
}

#[tokio::test(start_paused = true)]
async fn the_deadline_counts_from_a_trigger_during_setup_and_bounds_close() {
    let clock = Clock::new();
    mad_triggered_at(secs(5))
        .shutdown_deadline(secs(20))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(60)))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).setting_up_in(secs(10)))
        .run_bounded()
        .await
        .unwrap();

    assert!(!clock.saw("a closed"));
    assert_eq!(clock.now(), secs(25));
}

#[tokio::test(start_paused = true)]
async fn close_after_a_trigger_during_setup_is_skipped_when_the_deadline_is_within_the_settle_time()
{
    let clock = Clock::new();
    mad_triggered_at(secs(5))
        .shutdown_deadline(millis(100))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).setting_up_in(secs(10)))
        .run_bounded()
        .await
        .unwrap();

    assert!(!clock.saw("a closed"));
    assert_eq!(clock.now(), secs(5));
}

#[tokio::test(start_paused = true)]
async fn a_trigger_in_the_tick_a_middle_setup_finishes_closes_that_component() {
    let clock = Clock::new();
    let stop = CancellationToken::new();
    Mad::builder()
        .signals(false)
        .shutdown_on(stop.clone())
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).cancelling_in_setup(&stop))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.names(), vec!["a setup", "a closed"]);
}

#[tokio::test(start_paused = true)]
async fn a_trigger_in_the_tick_the_last_setup_finishes_starts_nothing() {
    let clock = Clock::new();
    let stop = CancellationToken::new();
    Mad::builder()
        .signals(false)
        .shutdown_on(stop.clone())
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).cancelling_in_setup(&stop))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(
        clock.names(),
        vec!["a setup", "b setup", "a closed", "b closed"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_setup_failure_ends_the_trigger_watchers() {
    let clock = Clock::new();
    let watcher_clock = clock.clone();
    let mut mad = Mad::builder();
    mad.signals(false)
        .shutdown_on_future(async move {
            let dropped = DropMark::new(&watcher_clock, "trigger future dropped");
            std::future::pending::<()>().await;
            dropped.disarm();
        })
        .add(
            probe("a", &clock, Behaviour::DrainsIn(secs(0)))
                .setting_up_in(secs(1))
                .failing_setup(),
        );
    assert!(mad.run_bounded().await.is_err());
    tokio::task::yield_now().await;

    assert_eq!(clock.at("trigger future dropped"), secs(1));
}

#[tokio::test(start_paused = true)]
async fn a_trigger_during_setup_ends_the_other_trigger_watchers() {
    let clock = Clock::new();
    let watcher_clock = clock.clone();
    let stop = CancellationToken::new();
    let s = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(secs(3)).await;
        s.cancel();
    });
    let mut mad = Mad::builder();
    mad.signals(false)
        .shutdown_on(stop)
        .shutdown_on_future(async move {
            let dropped = DropMark::new(&watcher_clock, "trigger future dropped");
            std::future::pending::<()>().await;
            dropped.disarm();
        })
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).setting_up_in(secs(10)));
    mad.run_bounded().await.unwrap();
    tokio::task::yield_now().await;

    assert_eq!(clock.at("trigger future dropped"), secs(3));
    assert_eq!(clock.at("a setup dropped"), secs(3));
}

// An unbiased select picks a ready setup over an already-fired trigger half
// the time, so twenty rounds pin the priority to a 2^-20 chance of a miss.
#[tokio::test(start_paused = true)]
async fn an_already_fired_trigger_wins_over_a_setup_that_is_ready_at_once() {
    for _ in 0..20 {
        let clock = Clock::new();
        let stop = CancellationToken::new();
        stop.cancel();
        Mad::builder()
            .signals(false)
            .shutdown_on(stop)
            .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
            .run_bounded()
            .await
            .unwrap();
        assert_eq!(clock.names(), Vec::<String>::new());
    }
}

fn assert_send<T: Send>(_: T) {}

#[test]
fn the_run_future_is_send() {
    let mut mad = Mad::builder();
    assert_send(mad.run());
}
