//! Timing and endpoint receipts for the followed funded fixture only.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{sync::watch, time::Instant};

const UNFUNDED: usize = 0;
const FUNDING: usize = 1;
const FUNDED: usize = 2;
const CLOSED: usize = 3;
const ENTRY: usize = 4;

#[derive(Clone, Copy)]
pub(crate) struct ModelEntry {
    phase: usize,
    setup: bool,
}

pub(crate) struct FollowedTrace {
    // Phase and total entries share a linearization point at funding changes.
    phase_entries: AtomicUsize,
    setup_entries: AtomicUsize,
    guest_entries: AtomicUsize,
    pre_deadline: AtomicUsize,
    bad_phase: AtomicUsize,
    bad_source: AtomicUsize,
    timeouts: AtomicUsize,
    late_observations: AtomicUsize,
    setup_finished: AtomicUsize,
    guest_finished: AtomicUsize,
    expected_event: String,
    deadline: watch::Receiver<Option<Instant>>,
}

impl FollowedTrace {
    pub(crate) fn new(
        expected_event: String,
        deadline: watch::Receiver<Option<Instant>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            phase_entries: AtomicUsize::new(UNFUNDED),
            setup_entries: AtomicUsize::new(0),
            guest_entries: AtomicUsize::new(0),
            pre_deadline: AtomicUsize::new(0),
            bad_phase: AtomicUsize::new(0),
            bad_source: AtomicUsize::new(0),
            timeouts: AtomicUsize::new(0),
            late_observations: AtomicUsize::new(0),
            setup_finished: AtomicUsize::new(0),
            guest_finished: AtomicUsize::new(0),
            expected_event,
            deadline,
        })
    }

    /// Called synchronously by the endpoint, before constructing its future.
    pub(crate) fn enter(&self, setup: bool) -> ModelEntry {
        let phase = self.phase_entries.fetch_add(ENTRY, Ordering::SeqCst) % ENTRY;
        if setup {
            &self.setup_entries
        } else {
            &self.guest_entries
        }
        .fetch_add(1, Ordering::SeqCst);
        if self.deadline.borrow().is_none() {
            self.pre_deadline.fetch_add(1, Ordering::SeqCst);
        }
        if phase != FUNDED {
            self.bad_phase.fetch_add(1, Ordering::SeqCst);
        }
        ModelEntry { phase, setup }
    }

    pub(crate) fn begin_funding(&self) -> bool {
        self.phase_entries
            .compare_exchange(UNFUNDED, FUNDING, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub(crate) fn funded(&self) -> bool {
        self.phase_entries
            .compare_exchange(FUNDING, FUNDED, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub(crate) fn assert_no_entries(&self, calls: &Calls, no_wallet: &str) {
        assert_eq!(
            self.phase_entries.load(Ordering::SeqCst),
            UNFUNDED,
            "no-wallet endpoint entry: {no_wallet}; {}",
            self.diagnostic(calls)
        );
    }

    pub(crate) fn authenticate(&self, entry: ModelEntry, row: &AssistantConversation) {
        let matches = row.guest_model_setup == entry.setup
            && row.guest_turn != entry.setup
            && row
                .channel
                .as_ref()
                .and_then(|o| o.native_event_id.as_deref())
                == Some(self.expected_event.as_str())
            && (entry.setup
                || row
                    .active_turn
                    .as_ref()
                    .and_then(|t| t.channel_event_id.as_deref())
                    == Some(self.expected_event.as_str()));
        if !matches {
            self.bad_source.fetch_add(1, Ordering::SeqCst);
        }
        assert!(matches, "model entry does not bind funded event 502");
    }

    pub(crate) async fn record(
        &self,
        deadline: Instant,
        calls: &Calls,
        observation: Value,
    ) -> bool {
        let mut calls = calls.lock().await;
        if Instant::now() >= deadline {
            self.late_observations.fetch_add(1, Ordering::SeqCst);
            return false;
        }
        calls.push(observation);
        if Instant::now() >= deadline {
            let _ = calls.pop();
            self.late_observations.fetch_add(1, Ordering::SeqCst);
            return false;
        }
        true
    }

    pub(crate) async fn run<F>(
        self: Arc<Self>,
        entry: ModelEntry,
        callback: impl FnOnce(Instant) -> F,
    ) -> axum::response::Response
    where
        F: std::future::Future<Output = axum::response::Response>,
    {
        // An unfunded entry remains evidence and never waits to become funded.
        if entry.phase != FUNDED {
            return Self::failure("fixture_unfunded_model_entry");
        }
        let mut published = self.deadline.clone();
        let deadline = match published.wait_for(Option::is_some).await {
            Ok(value) => (*value).unwrap(),
            Err(_) => return Self::failure("fixture_funded_deadline_unpublished"),
        };
        if Instant::now() >= deadline {
            self.timeouts.fetch_add(1, Ordering::SeqCst);
            return Self::failure("fixture_model_callback_timeout");
        }
        match tokio::time::timeout_at(deadline, callback(deadline)).await {
            Ok(response) if Instant::now() < deadline => {
                if entry.setup {
                    &self.setup_finished
                } else {
                    &self.guest_finished
                }
                .fetch_add(1, Ordering::SeqCst);
                response
            }
            _ => {
                self.timeouts.fetch_add(1, Ordering::SeqCst);
                Self::failure("fixture_model_callback_timeout")
            }
        }
    }

    pub(crate) fn failure(code: &'static str) -> axum::response::Response {
        (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({"error":{"code":code}})),
        )
            .into_response()
    }

    pub(crate) fn diagnostic(&self, calls: &Calls) -> Value {
        let packed = self.phase_entries.load(Ordering::SeqCst);
        let observations = calls
            .try_lock()
            .map(|c| json!(*c))
            .unwrap_or_else(|_| json!("observation sink busy"));
        json!({
            "expected_event":self.expected_event,
            "phase":packed % ENTRY,"entries":packed / ENTRY,
            "setup_entries":self.setup_entries.load(Ordering::SeqCst),
            "guest_entries":self.guest_entries.load(Ordering::SeqCst),
            "pre_deadline_entries":self.pre_deadline.load(Ordering::SeqCst),
            "bad_phase":self.bad_phase.load(Ordering::SeqCst),
            "bad_source":self.bad_source.load(Ordering::SeqCst),
            "timeouts":self.timeouts.load(Ordering::SeqCst),
            "late_observations":self.late_observations.load(Ordering::SeqCst),
            "setup_finished":self.setup_finished.load(Ordering::SeqCst),
            "guest_finished":self.guest_finished.load(Ordering::SeqCst),
            "observations":observations,
        })
    }

    pub(crate) fn finished(&self) -> bool {
        self.setup_finished.load(Ordering::SeqCst) >= 1
            && self.guest_finished.load(Ordering::SeqCst) >= 1
    }

    pub(crate) fn close_success(&self, calls: &Calls) {
        let packed = FUNDED + 2 * ENTRY;
        assert!(
            self.phase_entries
                .compare_exchange(
                    packed,
                    packed - FUNDED + CLOSED,
                    Ordering::SeqCst,
                    Ordering::SeqCst
                )
                .is_ok()
                && self.setup_entries.load(Ordering::SeqCst) == 1
                && self.guest_entries.load(Ordering::SeqCst) == 1
                && self.setup_finished.load(Ordering::SeqCst) == 1
                && self.guest_finished.load(Ordering::SeqCst) == 1
                && self.bad_phase.load(Ordering::SeqCst) == 0
                && self.bad_source.load(Ordering::SeqCst) == 0
                && self.timeouts.load(Ordering::SeqCst) == 0
                && self.late_observations.load(Ordering::SeqCst) == 0,
            "funded model endpoint receipts: {}",
            self.diagnostic(calls)
        );
    }
}
