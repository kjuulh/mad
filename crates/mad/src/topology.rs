use std::fmt::Write as _;
use std::{fmt::Display, time::Duration};

/// A snapshot of the app's shutdown topology: the stages in **drain order**
/// (stage 0 drains first, each fully before the next) and the components in
/// each. Obtain it with [`Mad::topology`](crate::Mad::topology) and render it as a nested diagram via
/// the [`Display`](std::fmt::Display) impl, or as JSON with [`Topology::to_json`].
///
/// ```rust
/// # use notmad::{Component, Mad, stage};
/// # use tokio_util::sync::CancellationToken;
/// # #[derive(Clone)] struct S;
/// # impl Component for S {
/// #     fn info(&self) -> notmad::ComponentInfo { "svc".into() }
/// #     async fn run(&self, _: CancellationToken) -> Result<(), notmad::MadError> { Ok(()) }
/// # }
/// # let (http, grpc, publisher) = (S, S, S);
/// let mut app = Mad::builder();
/// app.add(stage(http).and(grpc)).add(publisher);
/// println!("{}", app.topology());       // pretty nested diagram
/// println!("{}", app.topology().to_json());
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Topology {
    /// Stages in drain order — index 0 drains first, each fully before the next.
    pub stages: Vec<TopologyStage>,
}

/// One stage within a [`Topology`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TopologyStage {
    /// Declaration index, which is also the drain order (0 drains first).
    pub index: usize,
    /// The pre-stop gate's label, if this stage has one (see [`Stage::pre_stop`](crate::Stage::pre_stop)
    /// / [`Stage::drain_after`](crate::Stage::drain_after)) — e.g. `"drain-after 20s"`. `None` if the stage
    /// begins draining immediately on shutdown.
    pub pre_stop: Option<String>,
    /// Names of the components in this stage. They start and drain in parallel.
    pub components: Vec<String>,
    /// The stage's graceful window: its own
    /// [`Stage::cancellation`](crate::Stage::cancellation) if it sets one,
    /// otherwise [`Mad::cancellation`](crate::Mad::cancellation). `None` means
    /// it waits for its components however long they take. The JSON and the
    /// diagram show it only on a stage that sets its own.
    pub grace: Option<Duration>,
    /// The stage's [`Stage::pre_stop_timeout`](crate::Stage::pre_stop_timeout),
    /// if set. `None` means the gate (if any) is unbounded. The JSON and the
    /// diagram show it only on a stage that has a gate, since it does nothing
    /// without one.
    pub pre_stop_timeout: Option<Duration>,
    pub(crate) grace_overridden: bool,
}

impl Topology {
    /// Render as compact JSON (dependency-free).
    #[must_use]
    pub fn to_json(&self) -> String {
        fn esc(s: &str) -> String {
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
        }
        let mut out = String::from("{\"stages\":[");
        for (i, st) in self.stages.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let pre_stop = match &st.pre_stop {
                Some(label) => format!("\"{}\"", esc(label)),
                None => "null".to_string(),
            };
            let _ = write!(
                out,
                "{{\"index\":{},\"drain_order\":{},\"parallel\":{},\"pre_stop\":{pre_stop},",
                st.index,
                st.index + 1,
                st.components.len() > 1,
            );
            // Only stages that override a limit gain keys, so the output for
            // a 0.14 configuration stays byte-identical.
            if let (Some(_), Some(timeout)) = (&st.pre_stop, st.pre_stop_timeout) {
                let _ = write!(out, "\"pre_stop_timeout_ms\":{},", timeout.as_millis());
            }
            if st.grace_overridden {
                match st.grace {
                    Some(grace) => {
                        let _ = write!(out, "\"grace_ms\":{},", grace.as_millis());
                    }
                    None => out.push_str("\"grace_ms\":null,"),
                }
            }
            out.push_str("\"components\":[");
            for (j, c) in st.components.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push('"');
                out.push_str(&esc(c));
                out.push('"');
            }
            out.push_str("]}");
        }
        out.push_str("]}");
        out
    }
}

impl Display for Topology {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "notmad shutdown topology — {} stage(s)",
            self.stages.len()
        )?;
        writeln!(f, "  startup:  all stages start concurrently")?;
        writeln!(
            f,
            "  shutdown: stages drain top-to-bottom, each fully before the next"
        )?;
        if self.stages.is_empty() {
            return writeln!(f, "  (no components)");
        }
        let last = self.stages.len() - 1;
        for st in &self.stages {
            let indent = "   ".repeat(st.index);
            let order = match st.index {
                0 => "drains 1st".to_string(),
                i if i == last => "drains last".to_string(),
                i => format!("drains #{}", i + 1),
            };
            let parallel = if st.components.len() > 1 {
                "  (parallel)"
            } else {
                ""
            };
            let gate = match &st.pre_stop {
                Some(label) => format!("  [{label}]"),
                None => String::new(),
            };
            let gate_timeout = match (&st.pre_stop, st.pre_stop_timeout) {
                (Some(_), Some(timeout)) => format!("  [gate ≤ {timeout:?}]"),
                _ => String::new(),
            };
            let grace = match (st.grace_overridden, st.grace) {
                (false, _) => String::new(),
                (true, Some(grace)) => format!("  [grace {grace:?}]"),
                (true, None) => "  [grace unbounded]".to_string(),
            };
            writeln!(
                f,
                "{indent}└─ stage {} — {order}{parallel}{gate}{gate_timeout}{grace}",
                st.index
            )?;
            let ci = format!("{indent}   ");
            if st.components.is_empty() {
                writeln!(f, "{ci}• (empty)")?;
            } else {
                for c in &st.components {
                    writeln!(f, "{ci}• {c}")?;
                }
            }
            if st.index != last {
                writeln!(f, "{ci}▼")?;
            }
        }
        Ok(())
    }
}
