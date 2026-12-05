//! Characterization tests: they pin how `Mad::run` behaves in 0.14.0, on
//! paused time with exact durations, so a change to the shutdown driver shows
//! up as a changed number rather than as a flaky timeout.
//!
//! Some of them pin behaviour that is known to be wrong (a forced component is
//! detached and reported as success). Those say so; they exist so the behaviour
//! changes only in a commit that means to change it. Tests that such a commit
//! flipped name it.

use std::sync::{Arc, Mutex, mpsc::RecvTimeoutError};
use std::time::Duration;

use notmad::{Component, ComponentInfo, Mad, MadError, stage};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

const fn millis(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

#[derive(Clone)]
struct Clock {
    t0: Instant,
    log: Arc<Mutex<Vec<(Duration, String)>>>,
}

impl Clock {
    fn new() -> Self {
        Self {
            t0: Instant::now(),
            log: Arc::default(),
        }
    }

    fn now(&self) -> Duration {
        Instant::now() - self.t0
    }

    fn mark(&self, event: impl Into<String>) {
        let now = self.now();
        self.log.lock().unwrap().push((now, event.into()));
    }

    fn events(&self) -> Vec<(Duration, String)> {
        self.log.lock().unwrap().clone()
    }

    fn names(&self) -> Vec<String> {
        self.events().into_iter().map(|(_, e)| e).collect()
    }

    fn at(&self, event: &str) -> Duration {
        self.events()
            .into_iter()
            .find(|(_, e)| e == event)
            .map(|(t, _)| t)
            .unwrap_or_else(|| panic!("no {event:?} in {:?}", self.events()))
    }

    fn saw(&self, event: &str) -> bool {
        self.events().iter().any(|(_, e)| e == event)
    }
}

#[derive(Clone, Copy)]
enum Behaviour {
    DrainsIn(Duration),
    Hangs,
    ExitsAfter(Duration),
    FailsAfter(Duration),
    FailsDrainingIn(Duration),
    PanicsAfter(Duration),
}

struct Probe {
    name: &'static str,
    clock: Clock,
    behaviour: Behaviour,
    fail_setup: bool,
    fail_close: bool,
}

fn probe(name: &'static str, clock: &Clock, behaviour: Behaviour) -> Probe {
    Probe {
        name,
        clock: clock.clone(),
        behaviour,
        fail_setup: false,
        fail_close: false,
    }
}

impl Probe {
    fn failing_setup(mut self) -> Self {
        self.fail_setup = true;
        self
    }

    fn failing_close(mut self) -> Self {
        self.fail_close = true;
        self
    }

    fn ev(&self, what: &str) -> String {
        format!("{} {what}", self.name)
    }

    async fn cancelled(&self, cancel: &CancellationToken) {
        cancel.cancelled().await;
        self.clock.mark(self.ev("cancelled"));
    }
}

impl Component for Probe {
    fn info(&self) -> ComponentInfo {
        self.name.into()
    }

    async fn setup(&self) -> Result<(), MadError> {
        self.clock.mark(self.ev("setup"));
        if self.fail_setup {
            return Err(anyhow::anyhow!("{} setup failed", self.name).into());
        }
        Ok(())
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        self.clock.mark(self.ev("started"));
        match self.behaviour {
            Behaviour::DrainsIn(d) => {
                self.cancelled(&cancel).await;
                tokio::time::sleep(d).await;
                self.clock.mark(self.ev("stopped"));
                Ok(())
            }
            Behaviour::Hangs => {
                self.cancelled(&cancel).await;
                std::future::pending().await
            }
            Behaviour::ExitsAfter(d) => {
                tokio::time::sleep(d).await;
                self.clock.mark(self.ev("stopped"));
                Ok(())
            }
            Behaviour::FailsAfter(d) => {
                tokio::time::sleep(d).await;
                self.clock.mark(self.ev("stopped"));
                Err(anyhow::anyhow!("{} failed", self.name).into())
            }
            Behaviour::FailsDrainingIn(d) => {
                self.cancelled(&cancel).await;
                tokio::time::sleep(d).await;
                self.clock.mark(self.ev("stopped"));
                Err(anyhow::anyhow!("{} failed draining", self.name).into())
            }
            Behaviour::PanicsAfter(d) => {
                tokio::time::sleep(d).await;
                panic!("{} panicked on purpose", self.name);
            }
        }
    }

    async fn close(&self) -> Result<(), MadError> {
        self.clock.mark(self.ev("closed"));
        if self.fail_close {
            return Err(anyhow::anyhow!("{} close failed", self.name).into());
        }
        Ok(())
    }
}

trait RunBounded {
    async fn run_bounded(&mut self) -> Result<(), MadError>;
}

// A shutdown that waits forever would otherwise hang the test binary; on the
// paused clock the bound is reached at once, so the test fails instead. A busy
// loop never lets the paused clock advance, so a wall-clock watchdog aborts the
// binary for that case.
impl RunBounded for Mad {
    async fn run_bounded(&mut self) -> Result<(), MadError> {
        let (_finished, watchdog) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            if watchdog.recv_timeout(secs(60)) == Err(RecvTimeoutError::Timeout) {
                eprintln!("run() spun for 60 s of wall time without letting paused time advance");
                std::process::abort();
            }
        });
        tokio::time::timeout(secs(24 * 3600), self.run())
            .await
            .expect("run() did not return within a day of paused time")
    }
}

fn mad_triggered_at_start() -> Mad {
    let token = CancellationToken::new();
    token.cancel();
    let mut mad = Mad::builder();
    mad.signals(false).shutdown_on(token);
    mad
}

fn mad_triggered_at(at: Duration) -> Mad {
    let mut mad = Mad::builder();
    mad.signals(false)
        .shutdown_on_future(tokio::time::sleep(at));
    mad
}

fn aggregated(err: MadError) -> Vec<String> {
    match err {
        MadError::AggregateError(agg) => agg.take_errors().iter().map(|e| e.to_string()).collect(),
        other => panic!("expected AggregateError, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn stages_cancel_in_declaration_order_at_exact_times() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(10)))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(1))))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(1))))
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(1))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a cancelled"), secs(0));
    assert_eq!(clock.at("b cancelled"), secs(1));
    assert_eq!(clock.at("c cancelled"), secs(2));
    assert_eq!(clock.now(), secs(3));
}

#[tokio::test(start_paused = true)]
async fn stage_members_cancel_together_and_next_waits_for_slowest() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(10)))
        .add(
            stage(probe("fast", &clock, Behaviour::DrainsIn(secs(1)))).and(probe(
                "slow",
                &clock,
                Behaviour::DrainsIn(secs(3)),
            )),
        )
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("fast cancelled"), secs(0));
    assert_eq!(clock.at("slow cancelled"), secs(0));
    assert_eq!(clock.at("fast stopped"), secs(1));
    assert_eq!(clock.at("next cancelled"), secs(3));
    assert_eq!(clock.now(), secs(3));
}

#[tokio::test(start_paused = true)]
async fn hung_stage_is_forced_at_exactly_the_default_grace() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .add(probe("hung", &clock, Behaviour::Hangs))
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("hung cancelled"), secs(0));
    assert_eq!(clock.at("next cancelled"), millis(100));
    assert_eq!(clock.now(), millis(100));
}

#[tokio::test(start_paused = true)]
async fn hung_stage_is_forced_at_exactly_the_configured_grace() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(5)))
        .add(probe("hung", &clock, Behaviour::Hangs))
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("next cancelled"), secs(5));
    assert_eq!(clock.now(), secs(5));
}

#[tokio::test(start_paused = true)]
async fn cancellation_none_waits_for_a_slow_stage_however_long() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(None)
        .add(probe("slow", &clock, Behaviour::DrainsIn(secs(3600))))
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("slow stopped"), secs(3600));
    assert_eq!(clock.at("next cancelled"), secs(3600));
}

#[tokio::test(start_paused = true)]
async fn n_hung_stages_take_n_times_grace() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(20)))
        .add(probe("a", &clock, Behaviour::Hangs))
        .add(probe("b", &clock, Behaviour::Hangs))
        .add(probe("c", &clock, Behaviour::Hangs))
        .add(probe("d", &clock, Behaviour::Hangs))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a cancelled"), secs(0));
    assert_eq!(clock.at("b cancelled"), secs(20));
    assert_eq!(clock.at("c cancelled"), secs(40));
    assert_eq!(clock.at("d cancelled"), secs(60));
    assert_eq!(clock.now(), secs(80));
}

// Known-wrong 0.14 behaviour: force detaches the task instead of stopping it.
#[tokio::test(start_paused = true)]
async fn forced_component_reports_ok_and_keeps_running() {
    let ticks = Arc::new(Mutex::new(0u32));
    let t = ticks.clone();
    let res = mad_triggered_at_start()
        .add_fn(move |_ignored| {
            let t = t.clone();
            async move {
                loop {
                    tokio::time::sleep(millis(10)).await;
                    *t.lock().unwrap() += 1;
                }
            }
        })
        .run_bounded()
        .await;

    assert!(res.is_ok(), "a forced stop is not an error: {res:?}");
    let at_return = *ticks.lock().unwrap();
    tokio::time::sleep(secs(1)).await;
    assert!(
        *ticks.lock().unwrap() > at_return,
        "the forced task is still running after run() returned"
    );
}

// Flipped by "fix(shutdown): run a stage's pre-stop gate even when its
// components have returned". 0.14 skipped this gate and returned at t = 0.
#[tokio::test(start_paused = true)]
async fn gate_runs_when_stage_already_empty() {
    let clock = Clock::new();
    let gate_clock = clock.clone();
    Mad::builder()
        .signals(false)
        .add(probe("waits", &clock, Behaviour::DrainsIn(secs(0))))
        .add(
            stage(probe("returns", &clock, Behaviour::ExitsAfter(secs(0)))).pre_stop(move || {
                let c = gate_clock.clone();
                async move {
                    c.mark("gate started");
                    tokio::time::sleep(secs(30)).await;
                    c.mark("gate passed");
                }
            }),
        )
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("returns stopped"), secs(0));
    assert_eq!(clock.at("waits cancelled"), secs(0));
    assert_eq!(clock.at("gate started"), secs(0));
    assert_eq!(clock.at("gate passed"), secs(30));
    assert_eq!(clock.now(), secs(30));
}

// Flipped by "fix(shutdown): run a stage's pre-stop gate even when its
// components have returned". 0.14 dropped the gate when its stage emptied at
// t = 5 s and returned then.
#[tokio::test(start_paused = true)]
async fn gate_runs_to_completion_when_stage_empties_during_it() {
    let clock = Clock::new();
    mad_triggered_at(secs(1))
        .add(stage(probe("a", &clock, Behaviour::ExitsAfter(secs(5)))).drain_after(secs(30)))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a stopped"), secs(5));
    assert_eq!(clock.now(), secs(31));
}

// 0.14 also ended a gate once every component in every stage had returned.
#[tokio::test(start_paused = true)]
async fn gate_runs_when_every_component_everywhere_has_returned() {
    let clock = Clock::new();
    let gate_clock = clock.clone();
    mad_triggered_at(secs(1))
        .add(stage(probe("a", &clock, Behaviour::ExitsAfter(secs(5)))).drain_after(secs(30)))
        .add(
            stage(probe("b", &clock, Behaviour::ExitsAfter(secs(5)))).pre_stop(move || {
                let c = gate_clock.clone();
                async move {
                    c.mark("second gate started");
                    tokio::time::sleep(secs(10)).await;
                }
            }),
        )
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a stopped"), secs(5));
    assert_eq!(clock.at("b stopped"), secs(5));
    assert_eq!(clock.at("second gate started"), secs(31));
    assert_eq!(clock.now(), secs(41));
}

#[tokio::test(start_paused = true)]
async fn gate_panic_is_reported_and_stage_still_drains() {
    let clock = Clock::new();
    let res = mad_triggered_at_start()
        .cancellation(Some(secs(10)))
        .add(
            stage(probe("gated", &clock, Behaviour::DrainsIn(secs(1)))).pre_stop(|| async {
                tokio::time::sleep(secs(2)).await;
                panic!("gate boom");
            }),
        )
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await;

    assert_eq!(clock.at("gated cancelled"), secs(2));
    assert_eq!(clock.at("gated stopped"), secs(3));
    assert_eq!(clock.at("next cancelled"), secs(3));
    assert!(clock.saw("gated closed") && clock.saw("next closed"));
    assert_eq!(clock.now(), secs(3));
    assert_eq!(
        aggregated(res.unwrap_err()),
        vec!["pre-stop gate panicked: gate boom"]
    );
}

#[tokio::test(start_paused = true)]
async fn errors_during_a_gate_are_reported_in_the_order_they_happened() {
    let clock = Clock::new();
    let res = mad_triggered_at_start()
        .add(
            stage(probe("http", &clock, Behaviour::FailsAfter(secs(5)))).pre_stop(|| async {
                tokio::time::sleep(secs(30)).await;
                panic!("gate boom");
            }),
        )
        .run_bounded()
        .await;

    assert_eq!(clock.at("http stopped"), secs(5));
    assert_eq!(clock.now(), secs(30));
    assert_eq!(
        aggregated(res.unwrap_err()),
        vec!["http failed", "pre-stop gate panicked: gate boom"]
    );
}

// A closure gate runs its body when the gate is called, before any future
// exists, so that panic must be contained as well.
#[tokio::test(start_paused = true)]
async fn gate_that_panics_before_returning_a_future_is_reported() {
    let clock = Clock::new();
    let res = mad_triggered_at_start()
        .cancellation(Some(secs(10)))
        .add(
            stage(probe("gated", &clock, Behaviour::DrainsIn(secs(1))))
                .pre_stop(|| -> std::future::Ready<()> { panic!("gate refused to start") }),
        )
        .run_bounded()
        .await;

    assert_eq!(clock.at("gated cancelled"), secs(0));
    assert_eq!(clock.now(), secs(1));
    assert_eq!(
        aggregated(res.unwrap_err()),
        vec!["pre-stop gate panicked: gate refused to start"]
    );
}

#[tokio::test(start_paused = true)]
async fn gate_runs_after_component_crash_trigger() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .cancellation(Some(secs(10)))
        .add(stage(probe("http", &clock, Behaviour::PanicsAfter(secs(3)))).drain_after(secs(20)))
        .add(probe("db", &clock, Behaviour::DrainsIn(secs(1))))
        .run_bounded()
        .await;

    assert_eq!(clock.at("db cancelled"), secs(23));
    assert_eq!(clock.now(), secs(24));
    let errors = aggregated(res.unwrap_err());
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("component panicked") && errors[0].contains("http panicked on purpose"),
        "{errors:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn gate_delays_drain_by_exactly_its_length() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .add(stage(probe("gated", &clock, Behaviour::DrainsIn(secs(0)))).drain_after(secs(20)))
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("gated cancelled"), secs(20));
    assert_eq!(clock.at("next cancelled"), secs(20));
    assert_eq!(clock.now(), secs(20));
}

#[tokio::test(start_paused = true)]
async fn later_gate_starts_only_when_its_stage_is_reached() {
    let clock = Clock::new();
    mad_triggered_at(secs(2))
        .cancellation(Some(secs(10)))
        .add(stage(probe("a", &clock, Behaviour::DrainsIn(secs(1)))).drain_after(secs(5)))
        .add(stage(probe("b", &clock, Behaviour::DrainsIn(secs(1)))).drain_after(secs(7)))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a cancelled"), secs(7));
    assert_eq!(clock.at("b cancelled"), secs(15));
    assert_eq!(clock.now(), secs(16));
}

#[tokio::test(start_paused = true)]
async fn completion_in_another_stage_during_a_gate_does_not_end_it() {
    let clock = Clock::new();
    let res = mad_triggered_at_start()
        .cancellation(Some(secs(10)))
        .add(stage(probe("gated", &clock, Behaviour::DrainsIn(secs(0)))).drain_after(secs(20)))
        .add(probe("middle", &clock, Behaviour::DrainsIn(secs(0))))
        .add(probe("late", &clock, Behaviour::FailsAfter(secs(5))))
        .run_bounded()
        .await;

    assert_eq!(clock.at("late stopped"), secs(5));
    assert_eq!(clock.at("gated cancelled"), secs(20));
    assert_eq!(clock.at("middle cancelled"), secs(20));
    assert_eq!(clock.now(), secs(20));
    assert_eq!(aggregated(res.unwrap_err()), vec!["late failed"]);
}

#[tokio::test(start_paused = true)]
async fn gate_is_unbounded_by_grace() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(5)))
        .add(stage(probe("a", &clock, Behaviour::DrainsIn(secs(0)))).drain_after(secs(3600)))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a cancelled"), secs(3600));
    assert_eq!(clock.now(), secs(3600));
}

#[tokio::test(start_paused = true)]
async fn grace_counts_from_the_end_of_the_gate() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(5)))
        .add(stage(probe("hung", &clock, Behaviour::Hangs)).drain_after(secs(10)))
        .add(probe("next", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("hung cancelled"), secs(10));
    assert_eq!(clock.at("next cancelled"), secs(15));
}

#[tokio::test(start_paused = true)]
async fn first_completion_triggers_ordered_shutdown() {
    let clock = Clock::new();
    Mad::builder()
        .signals(false)
        .cancellation(Some(secs(10)))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(1))))
        .add(probe("done", &clock, Behaviour::ExitsAfter(secs(5))))
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(1))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("done stopped"), secs(5));
    assert_eq!(clock.at("a cancelled"), secs(5));
    assert_eq!(clock.at("c cancelled"), secs(6));
    assert!(!clock.saw("done cancelled"));
    assert_eq!(clock.now(), secs(7));
}

#[tokio::test(start_paused = true)]
async fn first_error_is_aggregated_with_later_ones() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .cancellation(Some(secs(10)))
        .add(probe(
            "drainer",
            &clock,
            Behaviour::FailsDrainingIn(secs(5)),
        ))
        .add(probe("first", &clock, Behaviour::FailsAfter(secs(2))))
        .add(probe("second", &clock, Behaviour::FailsAfter(secs(3))))
        .add(probe("ok", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await;

    assert_eq!(clock.at("drainer cancelled"), secs(2));
    assert_eq!(clock.at("ok cancelled"), secs(7));
    assert_eq!(
        aggregated(res.unwrap_err()),
        vec!["first failed", "second failed", "drainer failed draining"]
    );
}

#[tokio::test(start_paused = true)]
async fn panic_is_reported_as_run_error() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .cancellation(Some(secs(10)))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(1))))
        .add(probe("boom", &clock, Behaviour::PanicsAfter(secs(2))))
        .run_bounded()
        .await;

    assert_eq!(clock.at("a cancelled"), secs(2));
    assert_eq!(clock.now(), secs(3));
    let errors = aggregated(res.unwrap_err());
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].starts_with("component panicked: ")
            && errors[0].contains("boom panicked on purpose"),
        "{errors:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn external_token_triggers_shutdown() {
    let clock = Clock::new();
    let token = CancellationToken::new();
    let t = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(secs(7)).await;
        t.cancel();
    });
    Mad::builder()
        .signals(false)
        .shutdown_on(token)
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a cancelled"), secs(7));
}

#[tokio::test(start_paused = true)]
async fn external_future_triggers_shutdown() {
    let clock = Clock::new();
    mad_triggered_at(secs(3))
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a cancelled"), secs(3));
}

#[tokio::test(start_paused = true)]
async fn token_cancelled_before_run_is_seen() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a cancelled"), secs(0));
}

#[tokio::test(start_paused = true)]
async fn the_earliest_trigger_wins() {
    let clock = Clock::new();
    let token = CancellationToken::new();
    let t = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(secs(9)).await;
        t.cancel();
    });
    mad_triggered_at(secs(4))
        .shutdown_on(token)
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(clock.at("a cancelled"), secs(4));
    assert_eq!(clock.now(), secs(4));
}

#[tokio::test(start_paused = true)]
async fn close_runs_in_declaration_order_after_all_stages() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .cancellation(Some(secs(10)))
        .add(
            stage(probe("a", &clock, Behaviour::DrainsIn(secs(1)))).and(probe(
                "b",
                &clock,
                Behaviour::DrainsIn(secs(2)),
            )),
        )
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(1))))
        .run_bounded()
        .await
        .unwrap();

    let closes: Vec<_> = clock
        .events()
        .into_iter()
        .filter(|(_, e)| e.ends_with("closed"))
        .collect();
    assert_eq!(
        closes,
        vec![
            (secs(3), "a closed".to_string()),
            (secs(3), "b closed".to_string()),
            (secs(3), "c closed".to_string()),
        ]
    );
    assert_eq!(clock.at("c stopped"), secs(3));
}

// Known-wrong 0.14 behaviour: one failing close skips the rest.
#[tokio::test(start_paused = true)]
async fn close_stops_at_first_error() {
    let clock = Clock::new();
    let res = mad_triggered_at_start()
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).failing_close())
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))).failing_close())
        .run_bounded()
        .await;

    assert!(clock.saw("b closed"));
    assert!(!clock.saw("c closed"), "{:?}", clock.names());
    match res.unwrap_err() {
        MadError::Inner(e) => assert_eq!(e.to_string(), "b close failed"),
        other => panic!("expected the close error itself, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn run_and_close_errors_are_aggregated_together() {
    let clock = Clock::new();
    let res = Mad::builder()
        .signals(false)
        .add(probe("a", &clock, Behaviour::FailsAfter(secs(1))).failing_close())
        .run_bounded()
        .await;

    match res.unwrap_err() {
        MadError::AggregateError(agg) => {
            let errors = agg.take_errors();
            assert_eq!(errors.len(), 2);
            assert_eq!(
                aggregated(errors.into_iter().next().unwrap()),
                vec!["a failed"]
            );
        }
        other => panic!("expected AggregateError, got {other:?}"),
    }
    assert!(clock.saw("a closed"));
}

#[tokio::test(start_paused = true)]
async fn setup_error_skips_run_and_close() {
    let clock = Clock::new();
    let res = mad_triggered_at_start()
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))))
        .add(probe("b", &clock, Behaviour::DrainsIn(secs(0))).failing_setup())
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await;

    assert_eq!(clock.names(), vec!["a setup", "b setup"]);
    match res.unwrap_err() {
        MadError::Inner(e) => assert_eq!(e.to_string(), "b setup failed"),
        other => panic!("expected the setup error itself, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn setup_runs_in_declaration_order_before_any_component_starts() {
    let clock = Clock::new();
    mad_triggered_at_start()
        .add(
            stage(probe("a", &clock, Behaviour::DrainsIn(secs(0)))).and(probe(
                "b",
                &clock,
                Behaviour::DrainsIn(secs(0)),
            )),
        )
        .add(probe("c", &clock, Behaviour::DrainsIn(secs(0))))
        .run_bounded()
        .await
        .unwrap();

    assert_eq!(&clock.names()[..3], ["a setup", "b setup", "c setup"]);
}

#[tokio::test(start_paused = true)]
async fn no_components_returns_ok_immediately() {
    let clock = Clock::new();
    Mad::builder().signals(false).run_bounded().await.unwrap();
    assert_eq!(clock.now(), secs(0));
}

#[tokio::test(start_paused = true)]
async fn no_components_ignores_triggers() {
    let clock = Clock::new();
    Mad::builder()
        .signals(false)
        .shutdown_on(CancellationToken::new())
        .shutdown_on_future(std::future::pending())
        .run_bounded()
        .await
        .unwrap();
    assert_eq!(clock.now(), secs(0));
}

#[test]
fn topology_json_and_display_unchanged() {
    struct Named(&'static str);
    impl Component for Named {
        fn info(&self) -> ComponentInfo {
            self.0.into()
        }
        async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
            Ok(())
        }
    }
    struct Anonymous;
    impl Component for Anonymous {
        async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
            Ok(())
        }
    }

    let mut app = Mad::builder();
    app.add(
        stage(Named("http"))
            .and(Named("grpc"))
            .drain_after(secs(20)),
    )
    .add(Named("worker \"q\""))
    .add(stage(Anonymous).pre_stop(|| async {}))
    .add_wait();
    let topo = app.topology();

    assert_eq!(topo.to_json(), JSON_GOLDEN);
    assert_eq!(topo.to_string(), DISPLAY_GOLDEN);

    let empty = Mad::builder().topology();
    assert_eq!(empty.to_json(), "{\"stages\":[]}");
    assert_eq!(empty.to_string(), EMPTY_DISPLAY_GOLDEN);
}

const JSON_GOLDEN: &str = "{\"stages\":[{\"index\":0,\"drain_order\":1,\"parallel\":true,\"pre_stop\":\"drain-after 20s\",\"components\":[\"http\",\"grpc\"]},{\"index\":1,\"drain_order\":2,\"parallel\":false,\"pre_stop\":null,\"components\":[\"worker \\\"q\\\"\"]},{\"index\":2,\"drain_order\":3,\"parallel\":false,\"pre_stop\":\"pre-stop\",\"components\":[\"unknown\"]},{\"index\":3,\"drain_order\":4,\"parallel\":false,\"pre_stop\":null,\"components\":[\"waiter\"]}]}";
const DISPLAY_GOLDEN: &str = "\
notmad shutdown topology — 4 stage(s)
  startup:  all stages start concurrently
  shutdown: stages drain top-to-bottom, each fully before the next
└─ stage 0 — drains 1st  (parallel)  [drain-after 20s]
   • http
   • grpc
   ▼
   └─ stage 1 — drains #2
      • worker \"q\"
      ▼
      └─ stage 2 — drains #3  [pre-stop]
         • unknown
         ▼
         └─ stage 3 — drains last
            • waiter
";
const EMPTY_DISPLAY_GOLDEN: &str = "\
notmad shutdown topology — 0 stage(s)
  startup:  all stages start concurrently
  shutdown: stages drain top-to-bottom, each fully before the next
  (no components)
";

#[tokio::test(start_paused = true)]
async fn dropping_run_before_components_are_polled_still_starts_them() {
    let clock = Clock::new();
    let mut mad = Mad::builder();
    mad.signals(false)
        .add(probe("a", &clock, Behaviour::DrainsIn(secs(0))));
    tokio::select! {
        biased;
        _ = mad.run() => panic!("run() returned without a trigger"),
        _ = async {} => {}
    }
    tokio::time::sleep(secs(1)).await;

    assert!(clock.saw("a started"), "{:?}", clock.names());
}

#[tokio::test(start_paused = true)]
async fn dropping_run_leaves_components_running() {
    let ticks = Arc::new(Mutex::new(0u32));
    let t = ticks.clone();
    let mut mad = Mad::builder();
    mad.signals(false).add_fn(move |_cancel| {
        let t = t.clone();
        async move {
            loop {
                tokio::time::sleep(millis(10)).await;
                *t.lock().unwrap() += 1;
            }
        }
    });
    let res = tokio::time::timeout(secs(1), mad.run()).await;
    assert!(res.is_err(), "run() returned without a trigger");

    let at_drop = *ticks.lock().unwrap();
    tokio::time::sleep(secs(1)).await;
    assert!(*ticks.lock().unwrap() > at_drop);
}

// Not 0.14 behaviour: there the panicking wrapper was never recorded, so run()
// either hung or returned Ok. It is now handled like any other component panic.
#[tokio::test(start_paused = true)]
async fn a_panicking_info_is_reported_as_a_component_panic() {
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
    let res = mad_triggered_at(secs(5))
        .add(stage(BadInfo).and(probe("waits", &clock, Behaviour::DrainsIn(secs(0)))))
        .run_bounded()
        .await;

    assert_eq!(clock.at("waits cancelled"), secs(0));
    let errors = aggregated(res.unwrap_err());
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].starts_with("component panicked: ") && errors[0].contains("info boom"),
        "{errors:?}"
    );
}
