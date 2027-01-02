//! MongoDB client observations. Only constants below reach the private listener.
mod background;
use super::histogram::Histogram;
pub(crate) use background::{DbJob, current_worker, inherit};
use std::{
    cell::Cell,
    fmt::Write,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

const MS: [u64; 13] = [1, 2, 5, 10, 15, 25, 50, 100, 200, 500, 1000, 2500, 5000];
const COUNTS: [u64; 11] = [0, 1, 2, 4, 8, 16, 32, 64, 128, 256, 512];
type Timer = Histogram<{ MS.len() }>;

const COLLECTIONS: [&str; 20] = [
    "other",
    "users",
    "api_keys",
    "user_services",
    "user_endpoints",
    "user_api_keys",
    "downstream_services",
    "agent_service_bindings",
    "node_service_bindings",
    "org_memberships",
    "assistant_conversations",
    "assistant_agent_credentials",
    "assistant_messages",
    "assistant_service_execution",
    "assistant_acknowledgements",
    "assistant_agents",
    "usage_meter",
    "service_pools",
    "service_endpoints",
    "audit_log",
];
const COMMANDS: [&str; 11] = [
    "other",
    "find",
    "aggregate",
    "insert",
    "update",
    "delete",
    "findAndModify",
    "getMore",
    "commitTransaction",
    "abortTransaction",
    "count",
];
const OUTCOMES: [&str; 2] = ["success", "error"];

// MongoDB calls the synchronous command callback in the polling task. Each
// scope is fresh, including when a future is polled alongside another request.
tokio::task_local! {
    static CURRENT: Cell<Usage>;
}

pub(crate) fn scope<F: Future>(future: F) -> impl Future<Output = F::Output> {
    CURRENT.scope(Cell::default(), future)
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Usage {
    commands: u64,
    duration: Duration,
}

impl Usage {
    pub(crate) fn current() -> Self {
        CURRENT.try_with(Cell::get).unwrap_or_default()
    }

    pub(crate) fn since(self) -> Self {
        let now = Self::current();
        Self {
            commands: now.commands.saturating_sub(self.commands),
            duration: now.duration.saturating_sub(self.duration),
        }
    }

    pub(crate) fn add(&mut self, other: Self) {
        self.commands += other.commands;
        self.duration += other.duration;
    }
}

#[derive(Default)]
pub(crate) struct Phase {
    commands: Histogram<{ COUNTS.len() }>,
    duration: Timer,
}

impl Phase {
    pub(crate) fn observe(&self, usage: Usage) {
        self.commands.observe_count(&COUNTS, usage.commands);
        self.duration.observe(&MS, usage.duration);
    }
}

macro_rules! phases {
    ($($phase:ident),+ $(,)?) => {
        #[derive(Default)]
        pub(crate) struct Phases {
            $(pub(crate) $phase: Phase,)+
        }

        impl Phases {
            fn render(&self, text: &mut String) {
                let count = "nyxid_assistant_phase_mongodb_commands";
                let time = "nyxid_assistant_phase_mongodb_duration_seconds";
                histogram(text, count, "Completed MongoDB commands per observed phase.");
                $(self.$phase.commands.render_count(text, count, concat!("phase=\"", stringify!($phase), "\""), &COUNTS);)+
                histogram(text, time, "Sum of MongoDB command durations per observed phase, including overlap.");
                $(self.$phase.duration.render(text, time, concat!("phase=\"", stringify!($phase), "\""), &MS);)+
            }
        }
    };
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
    model_output_write,
    model_settle,
    turn_worker,
    engine_headers,
    model_headers,
    model_final_revalidate,
    model_dispatch_permit,
    turn_admission,
    engine_prepare,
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
    assistant_revalidation,
    connection_resolution
);

fn histogram(text: &mut String, name: &str, help: &str) {
    writeln!(text, "# HELP {name} {help}\n# TYPE {name} histogram").unwrap();
}

#[derive(Default)]
pub(crate) struct Metrics {
    // Allocate only observed series, without a map lock in the driver callback.
    commands: [[[OnceLock<Box<Timer>>; 2]; COMMANDS.len()]; COLLECTIONS.len()],
    checkout: [Timer; 2],
    in_use: AtomicUsize,
    background: background::Background,
    pub(crate) phases: Phases,
}

impl Metrics {
    pub(crate) fn command(
        &self,
        collection: Option<&str>,
        name: &str,
        failed: bool,
        duration: Duration,
    ) {
        let c = COLLECTIONS
            .iter()
            .position(|&v| Some(v) == collection)
            .unwrap_or(0);
        let op = COMMANDS.iter().position(|&v| v == name).unwrap_or(0);
        self.background.command(op);
        self.commands[c][op][failed as usize]
            .get_or_init(Box::default)
            .observe(&MS, duration);
        let _ = CURRENT.try_with(|cell| {
            let mut usage = cell.get();
            usage.add(Usage {
                commands: 1,
                duration,
            });
            cell.set(usage);
        });
    }

    pub(crate) fn checkout(&self, failed: bool, duration: Duration) {
        self.checkout[failed as usize].observe(&MS, duration);
    }

    pub(crate) fn connections_in_use(&self) -> usize {
        self.in_use.load(Relaxed)
    }

    pub(crate) fn set_in_use(&self, value: usize) {
        self.in_use.store(value, Relaxed);
    }

    pub(super) fn render(&self, text: &mut String) {
        let name = "nyxid_mongodb_command_duration_seconds";
        histogram(
            text,
            name,
            "Client command seconds excluding connection checkout.",
        );
        let mut totals = String::new();
        for (c, collection) in COLLECTIONS.iter().enumerate() {
            for (op, command) in COMMANDS.iter().enumerate() {
                for (i, outcome) in OUTCOMES.iter().enumerate() {
                    let Some(timer) = self.commands[c][op][i].get() else {
                        continue;
                    };
                    let labels = format!(
                        r#"collection="{collection}",command="{command}",outcome="{outcome}""#
                    );
                    let n = timer.render(text, name, &labels, &MS);
                    writeln!(totals, "nyxid_mongodb_commands_total{{{labels}}} {n}").unwrap();
                }
            }
        }
        writeln!(text, "# HELP nyxid_mongodb_commands_total Completed MongoDB command attempts.\n# TYPE nyxid_mongodb_commands_total counter").unwrap();
        text.push_str(&totals);
        let name = "nyxid_mongodb_connection_checkout_duration_seconds";
        histogram(
            text,
            name,
            "Connection checkout seconds including connection establishment.",
        );
        let mut failures = 0;
        for (i, outcome) in OUTCOMES.iter().enumerate() {
            let n = self.checkout[i].render(text, name, &format!(r#"outcome="{outcome}""#), &MS);
            if i == 1 {
                failures = n;
            }
        }
        writeln!(text, "# HELP nyxid_mongodb_connection_checkout_failures_total Failed connection checkouts.\n# TYPE nyxid_mongodb_connection_checkout_failures_total counter\nnyxid_mongodb_connection_checkout_failures_total {failures}").unwrap();
        writeln!(text, "# HELP nyxid_mongodb_connections_in_use Currently checked out connections across pools.\n# TYPE nyxid_mongodb_connections_in_use gauge\nnyxid_mongodb_connections_in_use {}", self.in_use.load(Relaxed)).unwrap();
        self.background.render(text);
        self.phases.render(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_labels_and_checkout_totals_match_histograms() {
        let metrics = Metrics::default();
        for n in 0..1000 {
            metrics.command(
                Some(&format!("private-{n}")),
                "secret",
                true,
                Duration::from_millis(5),
            );
        }
        metrics.command(
            Some("user_services"),
            "find",
            false,
            Duration::from_millis(6),
        );
        metrics.checkout(true, Duration::from_secs(6));
        metrics.checkout(false, Duration::ZERO);
        metrics.set_in_use(2);
        let mut text = String::new();
        metrics.render(&mut text);
        assert!(!text.contains("private-") && !text.contains("secret"));
        assert_eq!(text.matches("nyxid_mongodb_commands_total{").count(), 2);
        assert!(text.contains(r#"nyxid_mongodb_commands_total{collection="other",command="other",outcome="error"} 1000"#));
        assert!(text.contains(r#"nyxid_mongodb_command_duration_seconds_bucket{collection="other",command="other",outcome="error",le="0.005"} 1000"#));
        assert!(text.contains(r#"nyxid_mongodb_command_duration_seconds_sum{collection="user_services",command="find",outcome="success"} 0.006"#));
        assert!(text.contains(
            r#"nyxid_mongodb_connection_checkout_duration_seconds_bucket{outcome="error",le="5"} 0"#
        ));
        assert!(text.contains("nyxid_mongodb_connection_checkout_failures_total 1\n"));
        assert!(text.contains("nyxid_mongodb_connections_in_use 2\n"));
    }

    #[tokio::test]
    async fn stop_watcher_reads_do_not_count_toward_engine_preparation() {
        use crate::services::{
            assistant_nyxagent as engine, assistant_nyxagent_runtime::watch_stop,
            org_agent_tests::Fixture,
        };
        let db = page_tests::database("watcher_scope").await;
        let f = Fixture::with_db(db.clone()).await;
        let input: engine::TurnRequest =
            serde_json::from_value(serde_json::json!({"text":"hello"})).unwrap();
        let row = Box::pin(engine::begin_turn(
            &db,
            &f.admin,
            &input,
            &f.state.encryption_keys,
        ))
        .await
        .unwrap();
        let turn_id = &row.active_turn.as_ref().unwrap().turn_id;
        engine::request_stop(&db, &f.admin, &row.id).await.unwrap();
        scope(async {
            let preparing = Usage::current();
            let (read, stopped) = tokio::join!(
                engine::load_owned_thread(&db, &f.admin, &row.id),
                watch_stop(&f.state, &row, turn_id),
            );
            assert!(read.unwrap().active_turn.unwrap().stop_requested);
            assert_eq!(stopped.code, "cancelled");
            // Only the preparation read belongs to this task-local interval.
            assert_eq!(preparing.since().commands, 1);
        })
        .await;
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn isolated_scopes_count_completed_attempts_without_wait_or_spawned_work() {
        let metrics = std::sync::Arc::new(Metrics::default());
        let run = |n| {
            let metrics = metrics.clone();
            scope(async move {
                for _ in 0..n {
                    tokio::task::yield_now().await;
                    metrics.checkout(false, Duration::from_secs(1));
                    metrics.command(None, "find", true, Duration::from_millis(3));
                }
                let spawned = metrics.clone();
                tokio::spawn(async move {
                    spawned.command(None, "find", false, Duration::from_secs(1));
                })
                .await
                .unwrap();
                Usage::current()
            })
        };
        let (a, b) = tokio::join!(run(1), run(5));
        assert_eq!(
            a,
            Usage {
                commands: 1,
                duration: Duration::from_millis(3)
            }
        );
        assert_eq!(
            b,
            Usage {
                commands: 5,
                duration: Duration::from_millis(15)
            }
        );
        assert_eq!(Usage::current(), Usage::default());
    }
}

#[cfg(test)]
pub(crate) mod page_tests;
#[cfg(test)]
mod worker_tests;
