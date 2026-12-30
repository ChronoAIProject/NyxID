//! Fixed, process-local distributions. A missing milestone contributes no sample.
use super::histogram::Histogram;
use std::{fmt::Write, sync::Arc, time::Duration};

const NAME: &str = "nyxid_assistant_phase_seconds";
const BOUNDS_MS: [u64; 17] = [
    1, 5, 10, 25, 50, 100, 200, 300, 500, 1_000, 2_000, 3_000, 4_000, 5_000, 10_000, 30_000, 60_000,
];

// One list defines storage, the only legal phase labels and their scrape order.
macro_rules! phases {
    ($($phase:ident),+ $(,)?) => {
        #[derive(Default)]
        pub(crate) struct Assistant {
            $(pub(crate) $phase: Timer,)+
        }

        impl Assistant {
            pub(super) fn render(&self, text: &mut String) {
                writeln!(text, "# HELP {NAME} Elapsed seconds at NyxAgent turn and model stream phases.\n# TYPE {NAME} histogram").unwrap();
                $(self.$phase.0.render(text, NAME, concat!("phase=\"", stringify!($phase), "\""), &BOUNDS_MS);)+
            }
        }
    };
}

#[derive(Default)]
pub(crate) struct Timer(Histogram<{ BOUNDS_MS.len() }>);

impl Timer {
    pub(crate) fn observe(&self, elapsed: Duration) {
        self.0.observe(&BOUNDS_MS, elapsed);
    }
}

phases!(
    turn_admission,
    first_event,
    engine_accepted,
    first_text,
    accepted_to_text,
    text_to_terminal,
    engine_prepare,
    engine_headers,
    engine_text,
    engine_output_write,
    model_admission,
    assistant_check,
    billing_admission,
    funding_transaction,
    billing_rollout,
    billing_wallet,
    billing_meter,
    billing_entitlements,
    billing_rates,
    billing_period,
    billing_tax,
    billing_wallet_wait,
    billing_funding_prepare,
    billing_retry,
    model_final_revalidate,
    model_dispatch_permit,
    model_http_headers,
    model_send_other,
    assistant_revalidation,
    model_headers,
    model_output,
    model_text,
    model_output_write,
    model_text_relay,
);

/// Only the original POST subscription owns these clocks. A replay has no POST origin.
pub(crate) struct LiveReply {
    metrics: Arc<Assistant>,
    first: bool,
    accepted: Option<Duration>,
    text: Option<Duration>,
}

impl LiveReply {
    pub(crate) fn new(metrics: Arc<Assistant>) -> Self {
        Self {
            metrics,
            first: true,
            accepted: None,
            text: None,
        }
    }

    /// True exactly when this event contributes the first-text sample.
    pub(crate) fn event(&mut self, event: &serde_json::Value, elapsed: Duration) -> bool {
        if self.first {
            self.first = false;
            self.metrics.first_event.observe(elapsed);
        }
        match event["event"].as_str() {
            Some("turn.status") if self.accepted.is_none() && event["engine_accepted"] == true => {
                self.accepted = Some(elapsed);
                self.metrics.engine_accepted.observe(elapsed);
            }
            Some("block.delta")
                if self.text.is_none()
                    && event["text"].as_str().is_some_and(|s| !s.trim().is_empty()) =>
            {
                self.text = Some(elapsed);
                self.metrics.first_text.observe(elapsed);
                if let Some(at) = self.accepted {
                    self.metrics
                        .accepted_to_text
                        .observe(elapsed.saturating_sub(at));
                }
                return true;
            }
            Some("turn.completed") if event["status"] == "completed" => {
                if let Some(at) = self.text {
                    self.metrics
                        .text_to_terminal
                        .observe(elapsed.saturating_sub(at));
                }
            }
            _ => {}
        }
        false
    }
}
