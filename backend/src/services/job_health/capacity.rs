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

impl Counters {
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
