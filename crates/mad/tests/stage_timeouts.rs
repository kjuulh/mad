//! Per-stage grace, pre-stop gate timeouts and the total shutdown deadline.
//!
//! Everything runs on paused time with exact durations, except
//! `blocking_component_is_abandoned_and_next_stage_proceeds`: a task blocking
//! its thread cannot exist on a paused current-thread runtime.

mod support;

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use notmad::{
    Component, ComponentInfo, ComponentOutcome, GateOutcome, Mad, MadError, RunReport, stage,
};
use tokio_util::sync::CancellationToken;
use tracing_test::traced_test;

use support::*;

/// The time notmad gives aborted components to unwind (`ABORT_SETTLE`).
const SETTLE: Duration = millis(100);

#[tokio::test(start_paused = true)]
async fn stage_grace_overrides_global() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(1)))
        .add(stage(probe("hung", &clock, Behaviour::Hangs)).cancellation(Some(secs(5))))
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("hung dropped"), secs(5));
    assert_eq!(clock.at("next cancelled"), secs(5));
}

#[tokio::test(start_paused = true)]
async fn stages_without_override_use_global() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(1)))
        .add(stage(probe("a", &clock, Behaviour::Hangs)).cancellation(Some(secs(5))))
        .add(probe("b", &clock, Behaviour::Hangs))
        .add(probe("c", &clock, Behaviour::Hangs))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("b cancelled"), secs(5));
    assert_eq!(clock.at("b dropped"), secs(6));
    assert_eq!(clock.at("c dropped"), secs(7));
    assert_eq!(clock.now(), secs(7));
}

#[tokio::test(start_paused = true)]
async fn stage_grace_none_waits_forever_unless_deadline() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .add(stage(probe("slow", &clock, Behaviour::DrainsIn(secs(3600)))).cancellation(None))
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();
    assert_eq!(clock.at("slow stopped"), secs(3600));
    assert_eq!(clock.at("next cancelled"), secs(3600));

    let clock = Clock::new();
    mad_triggered_at_start()
        .add(stage(probe("hung", &clock, Behaviour::Hangs)).cancellation(None))
        .shutdown_deadline(secs(10))
        .run_bounded()
        .await
        .unwrap();
    assert_eq!(clock.at("hung dropped"), secs(10) - SETTLE);
    assert_eq!(clock.now(), secs(10) - SETTLE);
}

#[tokio::test(start_paused = true)]
async fn stage_cancellation_none_overrides_global_some_and_unset_inherits() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(1)))
        .add(probe("inherits", &clock, Behaviour::Hangs))
        .add(stage(probe("forever", &clock, Behaviour::Hangs)).cancellation(None))
        .shutdown_deadline(secs(10))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("inherits dropped"), secs(1));
    assert_eq!(clock.at("forever cancelled"), secs(1));
    assert_eq!(clock.at("forever dropped"), secs(10) - SETTLE);
}

#[tokio::test(start_paused = true)]
#[traced_test]
async fn pre_stop_timeout_drops_gate_at_exactly_limit() {
    let clock = Clock::new();
    let gate_clock = clock.clone();
    mad_triggered_at_start()
        .add(
            stage(probe("gated", &clock, Behaviour::Hangs))
                .pre_stop(move || {
                    let dropped = DropMark::new(&gate_clock, "gate dropped");
                    async move {
                        std::future::pending::<()>().await;
                        dropped.disarm();
                    }
                })
                .pre_stop_timeout(secs(20))
                .cancellation(Some(secs(5))),
        )
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("gate dropped"), secs(20));
    assert_eq!(clock.at("gated cancelled"), secs(20));
    assert_eq!(clock.at("gated dropped"), secs(25));
    assert_eq!(clock.at("next cancelled"), secs(25));
    assert!(logs_contain("pre-stop gate timed out; draining the stage"));
}

#[tokio::test(start_paused = true)]
async fn gate_that_finishes_before_its_timeout_is_not_cut() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .add(
            stage(probe("gated", &clock, Behaviour::DrainsIn(secs(0))))
                .drain_after(secs(3))
                .pre_stop_timeout(secs(20)),
        )
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("gated cancelled"), secs(3));
    assert_eq!(clock.now(), secs(3));
}

#[tokio::test(start_paused = true)]
async fn forced_component_is_aborted_before_next_stage_cancels() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .add(probe("hung", &clock, Behaviour::Hangs))
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    let names = clock.names();
    let dropped = names.iter().position(|e| e == "hung dropped").unwrap();
    let next = names.iter().position(|e| e == "next cancelled").unwrap();
    assert!(dropped < next, "{names:?}");
    assert_eq!(clock.at("hung dropped"), clock.at("next cancelled"));
}

#[tokio::test(start_paused = true)]
#[traced_test]
async fn aborted_component_reported_aborted_with_name() {
    let clock = Clock::new();
    let res = mad_triggered_at_start()
        .cancellation(Some(secs(2)))
        .add(
            stage(probe("quick", &clock, Behaviour::DrainsIn(secs(1))))
                .and(probe("hung", &clock, Behaviour::Hangs))
                .and(probe("stuck", &clock, Behaviour::Hangs)),
        )
        .run_bounded()
        .await;

    assert!(res.is_ok(), "{res:?}");
    assert!(logs_contain(
        "stage=0 grace=Some(2s) aborted=[\"hung\", \"stuck\"] abandoned=[]"
    ));
}

#[tokio::test(start_paused = true)]
async fn aborts_are_not_errors_but_failures_still_are() {
    let clock = Clock::new();
    let res = mad_triggered_at_start()
        .add(stage(probe("hung", &clock, Behaviour::Hangs)).and(probe(
            "bad",
            &clock,
            Behaviour::FailsDrainingIn(millis(50)),
        )))
        .run_bounded()
        .await;

    assert!(clock.saw("hung dropped"));
    assert_eq!(aggregated(res.unwrap_err()), vec!["bad failed draining"]);
}

#[tokio::test(start_paused = true)]
#[traced_test]
async fn hung_everything_returns_at_the_deadline() {
    let clock = Clock::new();
    let hung_gate = || std::future::pending::<()>();
    let res = mad_triggered_at_start()
        .cancellation(None)
        .add(stage(probe("a", &clock, Behaviour::Hangs)).pre_stop(hung_gate))
        .add(stage(probe("b", &clock, Behaviour::Hangs)).pre_stop(hung_gate))
        .add(probe("c", &clock, Behaviour::Hangs))
        .shutdown_deadline(secs(30))
        .run_bounded()
        .await;

    assert!(res.is_ok(), "{res:?}");
    // `hard` fires at D − ABORT_SETTLE. Every component unwinds at once on
    // the paused clock, so the settle wait ends early; a component that could
    // not unwind would hold run() to exactly D (see the blocking test).
    assert_eq!(clock.now(), secs(30) - SETTLE);
    for name in ["a", "b", "c"] {
        assert_eq!(clock.at(&format!("{name} dropped")), secs(30) - SETTLE);
        assert!(!clock.saw(&format!("{name} closed")), "{:?}", clock.names());
    }
    assert!(!clock.saw("a cancelled"), "the deadline gives no grace");
    assert!(logs_contain(
        "shutdown deadline reached; aborted every component still running \
         aborted=[\"a\", \"b\", \"c\"] abandoned=[]"
    ));
    assert!(logs_contain(
        "shutdown deadline reached; close() skipped not_closed=[\"a\", \"b\", \"c\"]"
    ));
}

#[tokio::test(start_paused = true)]
#[traced_test]
async fn deadline_mid_gate_skips_later_gates() {
    let clock = Clock::new();
    let (first, second) = (clock.clone(), clock.clone());
    mad_triggered_at_start()
        .add(
            stage(probe("a", &clock, Behaviour::DrainsIn(secs(0)))).pre_stop(move || {
                let dropped = DropMark::new(&first, "first gate dropped");
                async move {
                    tokio::time::sleep(secs(20)).await;
                    dropped.disarm();
                }
            }),
        )
        .add(
            stage(probe("b", &clock, Behaviour::DrainsIn(secs(0)))).pre_stop(move || {
                second.mark("second gate started");
                async {}
            }),
        )
        .shutdown_deadline(secs(15))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("first gate dropped"), secs(15) - SETTLE);
    assert!(!clock.saw("second gate started"));
    assert!(logs_contain(
        "shutdown deadline reached; pre-stop gate skipped stage=1 gate=pre-stop"
    ));
    logs_assert(|lines| {
        match lines
            .iter()
            .filter(|l| l.contains("pre-stop gate skipped"))
            .count()
        {
            1 => Ok(()),
            n => Err(format!("only the later gate is skipped, not {n}")),
        }
    });
}

#[tokio::test(start_paused = true)]
async fn deadline_counts_from_the_trigger() {
    let clock = Clock::new();
    mad_triggered_at(secs(5))
        .add(stage(probe("hung", &clock, Behaviour::Hangs)).cancellation(None))
        .shutdown_deadline(secs(10))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("hung cancelled"), secs(5));
    assert_eq!(clock.now(), secs(15) - SETTLE);
}

#[tokio::test(start_paused = true)]
async fn deadline_shorter_than_the_settle_fires_at_the_trigger() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .add(probe("hung", &clock, Behaviour::Hangs))
        .shutdown_deadline(millis(40))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("hung dropped"), secs(0));
    assert!(!clock.saw("hung cancelled"));
}

#[tokio::test(start_paused = true)]
#[traced_test]
async fn deadline_cuts_a_running_close_at_exactly_the_deadline() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(1))))
        .add(probe("slow", &clock, Behaviour::DrainsIn(secs(1))).closing_in(secs(60)))
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(1))))
        .cancellation(Some(secs(5)))
        .shutdown_deadline(secs(10))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a closed"), secs(3));
    assert!(!clock.saw("slow closed") && !clock.saw("c closed"));
    assert_eq!(clock.now(), secs(10));
    assert!(logs_contain("not_closed=[\"slow\", \"c\"]"));
}

#[tokio::test(start_paused = true)]
async fn deadline_cut_close_still_reports_earlier_close_errors() {
    let clock = Clock::new();
    let res = mad_triggered_at_start()
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))).failing_close())
        .add(probe("slow", &clock, Behaviour::DrainsIn(secs(0))).closing_in(secs(60)))
        .shutdown_deadline(secs(10))
        .run_bounded()
        .await;

    assert_eq!(clock.now(), secs(10));
    match res.unwrap_err() {
        MadError::Inner(e) => assert_eq!(e.to_string(), "a close failed"),
        other => panic!("expected the close error itself, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn deadline_not_reached_changes_nothing() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(10)))
        .add(stage(probe("a", &clock, Behaviour::DrainsIn(secs(1)))).drain_after(secs(2)))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(1))).closing_in(secs(1)))
        .shutdown_deadline(secs(60))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a cancelled"), secs(2));
    assert_eq!(clock.at("b cancelled"), secs(3));
    assert_eq!(clock.at("b closed"), secs(5));
    assert_eq!(clock.now(), secs(5));
}

// The run phase ending in the instant `hard` fires still counts: there is no
// settle time left for close() to use. A gate is polled by the driver itself,
// so its end and `hard` are seen in the same poll and the gate wins the tie.
#[tokio::test(start_paused = true)]
async fn close_is_skipped_when_the_run_phase_ends_as_the_deadline_fires() {
    let clock = Clock::new();
    Mad::builder()
        .signals(false)
        .add(
            stage(probe("a", &clock, Behaviour::ExitsAfter(secs(0))))
                .drain_after(secs(10) - SETTLE),
        )
        .shutdown_deadline(secs(10))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.now(), secs(10) - SETTLE);
    assert!(!clock.saw("a closed"), "{:?}", clock.names());
}

#[tokio::test(start_paused = true)]
async fn clean_drain_adds_no_settle_time() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(5)))
        .add(
            stage(probe("a", &clock, Behaviour::DrainsIn(secs(1)))).and(probe(
                "b",
                &clock,
                Behaviour::DrainsIn(secs(2)),
            )),
        )
        .add(probe("next", &clock, Behaviour::DrainsIn(millis(300))))
        .shutdown_deadline(secs(60))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("next cancelled"), secs(2));
    assert_eq!(clock.now(), secs(2) + millis(300));
}

#[tokio::test(start_paused = true)]
async fn trigger_watchers_end_with_run() {
    let clock = Clock::new();
    let watcher_clock = clock.clone();
    let mut mad = Mad::builder();
    mad.signals(false)
        .shutdown_on(CancellationToken::new())
        .shutdown_on_future(async move {
            let dropped = DropMark::new(&watcher_clock, "trigger future dropped");
            std::future::pending::<()>().await;
            dropped.disarm();
        })
        .add(probe("exits", &clock, Behaviour::ExitsAfter(secs(1))));
    mad.run_bounded().await.unwrap();
    tokio::task::yield_now().await;

    assert_eq!(clock.at("trigger future dropped"), secs(1));
}

#[test]
fn topology_shows_grace_and_gate_timeout_only_when_overridden() {
    struct Named(&'static str);
    impl Component for Named {
        fn info(&self) -> ComponentInfo {
            self.0.into()
        }
        async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
            Ok(())
        }
    }

    let mut app = Mad::builder();
    app.cancellation(Some(secs(9)))
        .add(
            stage(Named("http"))
                .drain_after(secs(20))
                .pre_stop_timeout(secs(30))
                .cancellation(Some(millis(1500))),
        )
        // A gate timeout without a gate does nothing, so it is not shown.
        .add(stage(Named("worker")).pre_stop_timeout(secs(5)))
        .add(stage(Named("buffer")).cancellation(None))
        .shutdown_deadline(secs(100));
    let topo = app.topology();

    assert_eq!(
        topo.to_json(),
        "{\"stages\":[\
         {\"index\":0,\"drain_order\":1,\"parallel\":false,\"pre_stop\":\"drain-after 20s\",\"pre_stop_timeout_ms\":30000,\"grace_ms\":1500,\"components\":[\"http\"]},\
         {\"index\":1,\"drain_order\":2,\"parallel\":false,\"pre_stop\":null,\"components\":[\"worker\"]},\
         {\"index\":2,\"drain_order\":3,\"parallel\":false,\"pre_stop\":null,\"grace_ms\":null,\"components\":[\"buffer\"]}]}"
    );
    assert_eq!(
        topo.to_string(),
        "\
notmad shutdown topology — 3 stage(s)
  startup:  all stages start concurrently
  shutdown: stages drain top-to-bottom, each fully before the next
└─ stage 0 — drains 1st  [drain-after 20s]  [gate ≤ 30s]  [grace 1.5s]
   • http
   ▼
   └─ stage 1 — drains #2
      • worker
      ▼
      └─ stage 2 — drains last  [grace unbounded]
         • buffer
"
    );
    assert_eq!(topo.stages[0].grace, Some(millis(1500)));
    assert_eq!(topo.stages[1].grace, Some(secs(9)), "inherited");
    assert_eq!(topo.stages[2].grace, None);
    assert_eq!(topo.stages[0].pre_stop_timeout, Some(secs(30)));
}

/// Blocks its worker thread inside `poll` once cancelled, so an abort cannot
/// take effect, until the test drops the sender. A channel rather than a
/// barrier: releasing must not block the test if the blocker never got there.
struct BlocksThread(Mutex<mpsc::Receiver<()>>);

impl Component for BlocksThread {
    fn info(&self) -> ComponentInfo {
        "blocker".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        cancel.cancelled().await;
        let _ = self.0.lock().unwrap().recv();
        Ok(())
    }
}

// The one real-time test: an abandoned task needs a thread it can block.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[traced_test]
async fn blocking_component_is_abandoned_and_next_stage_proceeds() {
    let (release, blocked) = mpsc::channel::<()>();
    let next_cancelled = Arc::new(Mutex::new(None));
    let seen = next_cancelled.clone();
    let started = std::time::Instant::now();

    let res = tokio::time::timeout(
        secs(5),
        Mad::builder()
            .signals(false)
            .shutdown_on_future(tokio::time::sleep(millis(10)))
            .add(
                stage(BlocksThread(Mutex::new(blocked)))
                    .and_fn(|_ignored| std::future::pending())
                    .cancellation(Some(millis(50))),
            )
            .add_fn(move |cancel| {
                let seen = seen.clone();
                async move {
                    cancel.cancelled().await;
                    *seen.lock().unwrap() = Some(started.elapsed());
                    Ok(())
                }
            })
            .run_with_report(),
    )
    .await;

    let next_at = *next_cancelled.lock().unwrap();
    let returned_at = started.elapsed();
    // Assert before releasing, so the blocked worker is released whatever
    // fails; dropping the runtime would otherwise wait on it forever.
    let checks = std::panic::catch_unwind(|| {
        let report = res.as_ref().expect("run_with_report() returned in time");
        assert!(report.result.is_ok(), "{report:?}");
        let blocker = &report.components[0];
        assert_eq!(blocker.name, "blocker");
        assert_eq!(blocker.outcome, ComponentOutcome::Abandoned);
        assert_eq!(report.components[1].outcome, ComponentOutcome::Aborted);
        let next_at = next_at.expect("the next stage was cancelled");
        assert!(next_at >= millis(10) + millis(50) + SETTLE, "{next_at:?}");
        assert!(next_at < secs(2), "{next_at:?}");
        assert!(returned_at < secs(2), "{returned_at:?}");
        assert!(logs_contain(
            "stage=0 grace=Some(50ms) aborted=[\"unknown\"] abandoned=[\"blocker\"]"
        ));
    });
    drop(release);
    checks.unwrap();
}

/// splitmix64: a seeded generator, so a failing configuration can be replayed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, in_n: u64) -> bool {
        self.below(in_n) == 0
    }
}

#[derive(Debug)]
struct StageConfig {
    // Some(d): drains d after its cancel; None: hangs.
    members: Vec<Option<Duration>>,
    grace: Option<Duration>,
    gate: Option<Duration>,
    gate_timeout: Option<Duration>,
}

// Every component's drain ends on a half second, gates on a quarter, limits
// on whole seconds and `hard` on .65: no two timers of one stage ever tie, so
// the expected end is exact rather than a race.
fn random_config(rng: &mut Rng) -> (Vec<StageConfig>, Option<Duration>) {
    let stages: Vec<_> = (0..1 + rng.below(4))
        .map(|_| StageConfig {
            members: (0..1 + rng.below(3))
                .map(|_| (!rng.chance(3)).then(|| secs(rng.below(8)) + millis(500)))
                .collect(),
            grace: (!rng.chance(5)).then(|| secs(rng.below(6))),
            gate: rng.chance(2).then(|| secs(rng.below(10)) + millis(250)),
            gate_timeout: rng.chance(2).then(|| secs(rng.below(8))),
        })
        .collect();
    let unbounded = stages
        .iter()
        .any(|s| s.grace.is_none() && s.members.iter().any(Option::is_none));
    let deadline = (unbounded || rng.chance(2)).then(|| secs(rng.below(40)) + millis(750));
    (stages, deadline)
}

/// When shutdown must end, by the model in docs/decisions/0001: per stage, the
/// gate up to its timeout, then the drain up to its grace; aborted components
/// unwind at once on the paused clock. `hard` cuts it short.
fn expected_end(stages: &[StageConfig], deadline: Option<Duration>) -> (Duration, bool) {
    let hard = deadline.map(|d| d.saturating_sub(SETTLE));
    let mut t = Duration::ZERO;
    for stage in stages {
        let mut end = t;
        if let Some(gate) = stage.gate {
            end += stage.gate_timeout.map_or(gate, |limit| gate.min(limit));
        }
        let slowest = stage
            .members
            .iter()
            .try_fold(Duration::ZERO, |slowest, m| m.map(|d| slowest.max(d)));
        end += match (slowest, stage.grace) {
            (Some(slowest), Some(grace)) => slowest.min(grace),
            (Some(slowest), None) => slowest,
            (None, Some(grace)) => grace,
            (None, None) => Duration::MAX / 2,
        };
        if let Some(hard) = hard
            && hard < end
        {
            return (hard, true);
        }
        t = end;
    }
    (t, false)
}

#[tokio::test(start_paused = true)]
async fn random_configs_stay_within_the_sum() {
    let mut rng = Rng(0x5EED_0F57_47E5);
    let mut fired = 0;
    for case in 0..200 {
        let (stages, deadline) = random_config(&mut rng);
        let clock = Clock::new();
        let (mut mad, names) = build_random(&stages, deadline, &clock);

        mad.run_bounded().await.unwrap();
        let elapsed = clock.now();
        let (expected, deadline_fired) = expected_end(&stages, deadline);
        let context = format!("case {case}: {stages:#?}, deadline {deadline:?}");

        assert_eq!(elapsed, expected, "{context}");
        let sum: Duration = stages
            .iter()
            .map(|s| {
                s.gate_timeout.or(s.gate).unwrap_or_default()
                    + s.grace.unwrap_or(Duration::MAX / 8)
                    + SETTLE
            })
            .sum();
        assert!(elapsed <= sum, "{context}");
        if let Some(d) = deadline {
            assert!(elapsed <= d, "{context}");
        }
        if deadline_fired {
            fired += 1;
        } else {
            assert_stages_stop_in_order(&clock, &names, &context);
        }

        // The same configuration again, through run_with_report.
        let (mut mad, _) = build_random(&stages, deadline, &Clock::new());
        let report = mad.run_report_bounded().await;
        assert!(report.result.is_ok(), "{context}");
        assert_eq!(report.deadline_reached, deadline_fired, "{context}");
        if !deadline_fired {
            assert_report_matches_the_model(&report, &stages, &context);
        }
    }
    assert!(
        (20..180).contains(&fired),
        "the seed covers both endings: {fired}"
    );
}

fn build_random(
    stages: &[StageConfig],
    deadline: Option<Duration>,
    clock: &Clock,
) -> (Mad, Vec<Vec<String>>) {
    let mut mad = mad_triggered_at_start();
    if let Some(d) = deadline {
        mad.shutdown_deadline(d);
    }
    let mut names = Vec::new();
    for (i, config) in stages.iter().enumerate() {
        let mut members = config.members.iter().enumerate().map(|(j, m)| {
            let name: &'static str = Box::leak(format!("s{i}c{j}").into_boxed_str());
            let behaviour = m.map_or(Behaviour::Hangs, Behaviour::DrainsIn);
            probe(name, clock, behaviour)
        });
        let mut built = stage(members.next().unwrap());
        for member in members {
            built = built.and(member);
        }
        built = built.cancellation(config.grace);
        if let Some(gate) = config.gate {
            built = built.drain_after(gate);
        }
        if let Some(limit) = config.gate_timeout {
            built = built.pre_stop_timeout(limit);
        }
        mad.add(built);
        names.push(
            (0..config.members.len())
                .map(|j| format!("s{i}c{j}"))
                .collect::<Vec<_>>(),
        );
    }
    (mad, names)
}

/// Without the deadline every outcome follows from the configuration alone:
/// a member drains if it finishes within its grace and is aborted otherwise,
/// and a gate passes if it finishes within its timeout.
fn assert_report_matches_the_model(report: &RunReport, stages: &[StageConfig], context: &str) {
    let expected: Vec<ComponentOutcome> = stages
        .iter()
        .flat_map(|s| {
            s.members.iter().map(|m| match (m, s.grace) {
                (Some(d), Some(grace)) if *d > grace => ComponentOutcome::Aborted,
                (Some(_), _) => ComponentOutcome::Drained,
                (None, _) => ComponentOutcome::Aborted,
            })
        })
        .collect();
    let got: Vec<_> = report.components.iter().map(|c| c.outcome).collect();
    assert_eq!(got, expected, "{context}");

    let expected: Vec<GateOutcome> = stages
        .iter()
        .filter_map(|s| {
            let gate = s.gate?;
            Some(match s.gate_timeout {
                Some(limit) if limit < gate => GateOutcome::TimedOut,
                _ => GateOutcome::Passed,
            })
        })
        .collect();
    let got: Vec<_> = report.gates.iter().map(|g| g.outcome).collect();
    assert_eq!(got, expected, "{context}");
}

/// No stage's components are cancelled before every component of the stage
/// before it has ended (returned, or been aborted and dropped).
fn assert_stages_stop_in_order(clock: &Clock, names: &[Vec<String>], context: &str) {
    let log = clock.names();
    let position = |event: &str| log.iter().position(|e| e == event);
    for pair in names.windows(2) {
        let previous_ended = pair[0]
            .iter()
            .map(|n| {
                position(&format!("{n} stopped"))
                    .or_else(|| position(&format!("{n} dropped")))
                    .unwrap_or_else(|| panic!("{n} never ended: {log:?}\n{context}"))
            })
            .max()
            .unwrap();
        for n in &pair[1] {
            if let Some(cancelled) = position(&format!("{n} cancelled")) {
                assert!(cancelled > previous_ended, "{n}: {log:?}\n{context}");
            }
        }
    }
}
