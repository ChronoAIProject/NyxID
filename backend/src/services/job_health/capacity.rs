//! Process-local counters for NyxAgent admission.
use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};
use tokio::time::{Instant, Sleep};

use crate::models::assistant_conversation::TurnOrigin;

#[derive(Clone, Copy)]
pub(crate) enum Origin {
    Chat,
    Trigger,
    Channel,
    Event,
}

impl From<TurnOrigin> for Origin {
    fn from(origin: TurnOrigin) -> Self {
        match origin {
            TurnOrigin::User | TurnOrigin::Group | TurnOrigin::Orchestrator => Self::Chat,
            TurnOrigin::Trigger => Self::Trigger,
            TurnOrigin::Channel => Self::Channel,
            TurnOrigin::Event => Self::Event,
        }
    }
}

impl Origin {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Trigger => "trigger",
            Self::Channel => "channel",
            Self::Event => "event",
        }
    }
}

#[derive(Default)]
pub(crate) struct Counters {
    refusals: AtomicU64,
    exhausted: AtomicU64,
    wait_ns: AtomicU64,
    #[cfg(test)]
    backoff_deadlines: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<Instant>>,
}

#[derive(Default)]
pub(crate) struct Capacity([Counters; 4]);

impl Capacity {
    pub(crate) fn for_turn(&self, origin: TurnOrigin) -> &Counters {
        &self.0[Origin::from(origin) as usize]
    }

    pub(super) fn render(&self, text: &mut String) {
        for (name, help) in [
            ("refusals_total", "NyxAgent 503 capacity_exceeded replies."),
            (
                "exhausted_total",
                "Turns settled after exhausting capacity retries.",
            ),
            (
                "wait_seconds_total",
                "Seconds spent in backoff after 503 capacity_exceeded.",
            ),
        ] {
            let metric = format!("nyxid_assistant_capacity_{name}");
            writeln!(text, "# HELP {metric} {help}\n# TYPE {metric} counter").unwrap();
            for origin in [
                Origin::Chat,
                Origin::Trigger,
                Origin::Channel,
                Origin::Event,
            ] {
                let counters = &self.0[origin as usize];
                write!(text, "{metric}{{origin=\"{}\"}} ", origin.label()).unwrap();
                match name {
                    "refusals_total" => writeln!(text, "{}", counters.refusals.load(Relaxed)),
                    "exhausted_total" => writeln!(text, "{}", counters.exhausted.load(Relaxed)),
                    "wait_seconds_total" => {
                        writeln!(text, "{}", counters.wait_ns.load(Relaxed) as f64 / 1e9)
                    }
                    _ => unreachable!(),
                }
                .unwrap();
            }
        }
    }
}

#[cfg(test)]
pub(crate) struct Backoffs(tokio::sync::mpsc::UnboundedReceiver<Instant>);

#[cfg(test)]
impl Backoffs {
    /// Advance only once the worker has armed the actual retry timer.
    pub(crate) async fn advance(&mut self, count: usize) {
        for _ in 0..count {
            let deadline = tokio::time::timeout(std::time::Duration::from_secs(12), self.0.recv())
                .await
                .expect("scheduled refusal retry")
                .unwrap();
            crate::test_utils::with_manual_clock(tokio::time::advance(
                deadline.saturating_duration_since(Instant::now()),
            ))
            .await;
        }
    }
}

impl Counters {
    #[cfg(test)]
    pub(crate) fn observe_backoffs(&self) -> Backoffs {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.backoff_deadlines.set(tx).unwrap();
        Backoffs(rx)
    }

    pub(crate) fn refused(&self) {
        self.refusals.fetch_add(1, Relaxed);
    }

    pub(crate) fn exhausted(&self) {
        self.exhausted.fetch_add(1, Relaxed);
    }

    pub(crate) async fn backoff(&self, capacity: bool, sleep: Sleep) {
        let _timer = capacity.then(|| Backoff {
            total: &self.wait_ns,
            start: Instant::now(),
            deadline: sleep.deadline(),
        });
        #[cfg(test)]
        if let Some(tx) = self.backoff_deadlines.get() {
            tx.send(sleep.deadline()).unwrap();
        }
        sleep.await;
    }
}

// Stop, handoff and task cancellation may drop a partially elapsed sleep.
struct Backoff<'a> {
    total: &'a AtomicU64,
    start: Instant,
    deadline: Instant,
}

impl Drop for Backoff<'_> {
    fn drop(&mut self) {
        let elapsed = self
            .deadline
            .min(Instant::now())
            .saturating_duration_since(self.start);
        self.total.fetch_add(elapsed.as_nanos() as u64, Relaxed);
    }
}
