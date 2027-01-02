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
    mcp_initialize,
    model_complete,
    turn_queue,
    engine_attempt,
    engine_outcome,
    model_route,
    model_request_prepare,
    model_approval,
    model_identity,
    model_dispatch_prepare,
    model_mark_forwarded,
    turn_auth,
    turn_request,
    turn_policy,
    turn_claim,
    turn_handoff,
    engine_context,
    engine_notes,
    engine_guidance,
    engine_input,
    engine_stream,
    engine_execution,
    turn_finalize,
    turn_settlement,
    mcp_list,
    mcp_auth,
    mcp_session,
    mcp_catalog,
    mcp_grants,
    mcp_platform,
    mcp_connections,
    mcp_endpoints,
    mcp_assembly,
    mcp_spec_fetch,
    mcp_spec_parse,
    mcp_filter,
    mcp_definitions,
    mcp_schema,
    mcp_encode,
    mcp_call,
    mcp_call_prepare,
    mcp_dispatch,
    mcp_result,
    model_to_headers,
    model_auth,
    credential_load,
    execution_permission,
    model_accept,
    model_relay,
    model_settle,
    turn_worker,
    turn_total,
    connection_resolution,
    model_admission_other,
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

/// Pair wall time with driver work from the same polling task. The guard
/// stays inside that scope, including across early returns and cancellation.
pub(crate) struct Interval<'a> {
    timer: &'a Timer,
    database: &'a super::mongo::Phase,
    start: tokio::time::Instant,
    usage: super::mongo::Usage,
}

impl<'a> Interval<'a> {
    /// For a fresh request scope classified only after authentication.
    pub(crate) fn include_scope_start(&mut self, start: tokio::time::Instant) {
        self.start = start;
        self.usage = super::mongo::Usage::default();
    }

    pub(crate) fn new(timer: &'a Timer, database: &'a super::mongo::Phase) -> Self {
        Self {
            timer,
            database,
            start: tokio::time::Instant::now(),
            usage: super::mongo::Usage::current(),
        }
    }
}

impl Drop for Interval<'_> {
    fn drop(&mut self) {
        self.timer.observe(self.start.elapsed());
        self.database.observe(self.usage.since());
    }
}

/// A catalog stage may outlive the task-local borrow used to start it.
pub(crate) struct OwnedInterval {
    jobs: std::sync::Arc<super::Jobs>,
    start: tokio::time::Instant,
    usage: super::mongo::Usage,
    publish: fn(&super::Jobs, Duration, super::mongo::Usage),
}

impl OwnedInterval {
    pub(crate) fn new(
        jobs: std::sync::Arc<super::Jobs>,
        publish: fn(&super::Jobs, Duration, super::mongo::Usage),
    ) -> Self {
        Self {
            jobs,
            publish,
            start: tokio::time::Instant::now(),
            usage: super::mongo::Usage::current(),
        }
    }
}

impl Drop for OwnedInterval {
    fn drop(&mut self) {
        (self.publish)(&self.jobs, self.start.elapsed(), self.usage.since());
    }
}

macro_rules! interval {
    ($jobs:expr, $name:ident) => {
        $crate::services::job_health::assistant::Interval::new(
            &$jobs.assistant.$name,
            &$jobs.mongodb.phases.$name,
        )
    };
}
pub(crate) use interval;

/// Only the original POST subscription owns these clocks. A replay has no POST origin.
pub(crate) struct LiveReply {
    metrics: Arc<Assistant>,
    first: bool,
    accepted: Option<Duration>,
    text: Option<Duration>,
    terminal: bool,
}

impl LiveReply {
    pub(crate) fn new(metrics: Arc<Assistant>) -> Self {
        Self {
            metrics,
            first: true,
            accepted: None,
            text: None,
            terminal: false,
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
            Some("turn.completed") if !self.terminal && event["status"] == "completed" => {
                self.terminal = true;
                self.metrics.turn_total.observe(elapsed);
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
