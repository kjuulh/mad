//! Paused-time helpers shared by the shutdown test suites.

#![allow(dead_code)]

use std::sync::{Arc, Mutex, mpsc::RecvTimeoutError};
use std::time::Duration;

use notmad::{Component, ComponentInfo, Mad, MadError, RunReport};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub const fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

pub const fn millis(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

#[derive(Clone)]
pub struct Clock {
    t0: Instant,
    log: Arc<Mutex<Vec<(Duration, String)>>>,
}

impl Clock {
    pub fn new() -> Self {
        Self {
            t0: Instant::now(),
            log: Arc::default(),
        }
    }

    pub fn now(&self) -> Duration {
        Instant::now() - self.t0
    }

    pub fn mark(&self, event: impl Into<String>) {
        let now = self.now();
        self.log.lock().unwrap().push((now, event.into()));
    }

    pub fn events(&self) -> Vec<(Duration, String)> {
        self.log.lock().unwrap().clone()
    }

    pub fn names(&self) -> Vec<String> {
        self.events().into_iter().map(|(_, e)| e).collect()
    }

    pub fn at(&self, event: &str) -> Duration {
        self.events()
            .into_iter()
            .find(|(_, e)| e == event)
            .map(|(t, _)| t)
            .unwrap_or_else(|| panic!("no {event:?} in {:?}", self.events()))
    }

    pub fn saw(&self, event: &str) -> bool {
        self.events().iter().any(|(_, e)| e == event)
    }
}

#[derive(Clone, Copy)]
pub enum Behaviour {
    DrainsIn(Duration),
    Hangs,
    ExitsAfter(Duration),
    FailsAfter(Duration),
    FailsDrainingIn(Duration),
    PanicsAfter(Duration),
}

pub struct Probe {
    name: &'static str,
    clock: Clock,
    behaviour: Behaviour,
    fail_setup: bool,
    setup_takes: Duration,
    cancels_in_setup: Option<CancellationToken>,
    fail_close: bool,
    close_takes: Duration,
}

pub fn probe(name: &'static str, clock: &Clock, behaviour: Behaviour) -> Probe {
    Probe {
        name,
        clock: clock.clone(),
        behaviour,
        fail_setup: false,
        setup_takes: Duration::ZERO,
        cancels_in_setup: None,
        fail_close: false,
        close_takes: Duration::ZERO,
    }
}

/// Marks `event` if dropped while armed: how a test sees a component's future
/// being aborted, or a gate's future being dropped at its timeout.
pub struct DropMark {
    clock: Clock,
    event: String,
    armed: bool,
}

impl DropMark {
    pub fn new(clock: &Clock, event: impl Into<String>) -> Self {
        Self {
            clock: clock.clone(),
            event: event.into(),
            armed: true,
        }
    }

    pub fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for DropMark {
    fn drop(&mut self) {
        if self.armed {
            self.clock.mark(self.event.clone());
        }
    }
}

impl Probe {
    pub fn failing_setup(mut self) -> Self {
        self.fail_setup = true;
        self
    }

    /// `setup()` marks "<name> set up" after `d`, or "<name> setup dropped" if
    /// its future is dropped first.
    pub fn setting_up_in(mut self, d: Duration) -> Self {
        self.setup_takes = d;
        self
    }

    /// `setup()` cancels `token` and returns in the same poll: a trigger that
    /// fires in the very tick a setup finishes.
    pub fn cancelling_in_setup(mut self, token: &CancellationToken) -> Self {
        self.cancels_in_setup = Some(token.clone());
        self
    }

    pub fn failing_close(mut self) -> Self {
        self.fail_close = true;
        self
    }

    pub fn closing_in(mut self, d: Duration) -> Self {
        self.close_takes = d;
        self
    }

    pub fn ev(&self, what: &str) -> String {
        format!("{} {what}", self.name)
    }

    pub async fn cancelled(&self, cancel: &CancellationToken) {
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
        if !self.setup_takes.is_zero() {
            let dropped = DropMark::new(&self.clock, self.ev("setup dropped"));
            tokio::time::sleep(self.setup_takes).await;
            dropped.disarm();
            self.clock.mark(self.ev("set up"));
        }
        if let Some(token) = &self.cancels_in_setup {
            token.cancel();
        }
        if self.fail_setup {
            return Err(anyhow::anyhow!("{} setup failed", self.name).into());
        }
        Ok(())
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        self.clock.mark(self.ev("started"));
        let dropped = DropMark::new(&self.clock, self.ev("dropped"));
        let res = self.behave(cancel).await;
        dropped.disarm();
        res
    }

    async fn close(&self) -> Result<(), MadError> {
        if !self.close_takes.is_zero() {
            tokio::time::sleep(self.close_takes).await;
        }
        self.clock.mark(self.ev("closed"));
        if self.fail_close {
            return Err(anyhow::anyhow!("{} close failed", self.name).into());
        }
        Ok(())
    }
}

impl Probe {
    async fn behave(&self, cancel: CancellationToken) -> Result<(), MadError> {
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
}

pub trait RunBounded {
    async fn run_bounded(&mut self) -> Result<(), MadError>;
    async fn run_report_bounded(&mut self) -> RunReport;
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
        tokio::time::timeout(secs(2 * 3600), self.run())
            .await
            .expect("run() did not return within two hours of paused time")
    }

    async fn run_report_bounded(&mut self) -> RunReport {
        tokio::time::timeout(secs(2 * 3600), self.run_with_report())
            .await
            .expect("run_with_report() did not return within two hours of paused time")
    }
}

/// Triggered at t = 0 of the run phase. Not a pre-cancelled token: that
/// stops startup before any component runs. A watcher future resolves only
/// once the runtime polls it, which is after setup as long as no `setup()`
/// yields: do not combine it with `Probe::setting_up_in`.
pub fn mad_triggered_at_start() -> Mad {
    let mut mad = Mad::builder();
    mad.signals(false)
        .shutdown_on_future(std::future::ready(()));
    mad
}

pub fn mad_triggered_at(at: Duration) -> Mad {
    let mut mad = Mad::builder();
    mad.signals(false)
        .shutdown_on_future(tokio::time::sleep(at));
    mad
}

pub fn aggregated(err: MadError) -> Vec<String> {
    match err {
        MadError::AggregateError(agg) => agg.take_errors().iter().map(|e| e.to_string()).collect(),
        other => panic!("expected AggregateError, got {other:?}"),
    }
}
