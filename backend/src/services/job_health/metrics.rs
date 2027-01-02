//! Private, memory-only exposition of the same observations as worker-health JSON.
use std::{fmt::Write, sync::Arc};

use axum::{Router, http::header, routing::get};
use chrono::{DateTime, Utc};
use tokio::{net::TcpListener, task::JoinHandle};

use super::Jobs;
use crate::services::shutdown::Runtime;

// Keep the expected label budget independent of the renderer in scrape tests.
// 88 wall clocks and 74 pairs of MongoDB count and duration histograms.
#[cfg(test)]
pub(crate) const FIXED_PHASE_SAMPLES: usize = 88 * 20 + 74 * (14 + 16);

#[cfg(test)]
pub(crate) fn assert_phase_counts(scrape: &str, phases: &[&str], count: u64) {
    for phase in phases {
        for family in ["seconds", "mongodb_commands", "mongodb_duration_seconds"] {
            let line =
                format!(r#"nyxid_assistant_phase_{family}_count{{phase="{phase}"}} {count}"#);
            assert!(scrape.lines().any(|l| l == line), "missing {line}");
        }
    }
}

#[cfg(test)]
pub(crate) fn phase_commands(scrape: &str, phase: &str) -> u64 {
    let label = format!(r#"nyxid_assistant_phase_mongodb_commands_sum{{phase="{phase}"}} "#);
    scrape
        .lines()
        .find_map(|l| l.strip_prefix(&label))
        .unwrap()
        .parse()
        .unwrap()
}

const STATES: [&str; 5] = ["starting", "live", "failed", "stale", "disabled"];

fn timestamp(value: Option<DateTime<Utc>>) -> f64 {
    value.map_or(0.0, |time| time.timestamp_millis() as f64 / 1000.0)
}

pub(crate) fn render(jobs: &Jobs, draining: bool) -> String {
    let snapshot = jobs.snapshot();
    let mut text = String::with_capacity(4096);
    // Names and labels are closed constants. Formatting into String cannot fail.
    for (name, help) in [
        ("enabled", "Whether this worker is configured enabled."),
        (
            "state",
            "One-hot worker state, derived using monotonic staleness.",
        ),
        (
            "heartbeat_timestamp_seconds",
            "Last worker observation in Unix seconds; 0 if unobserved.",
        ),
        (
            "last_success_timestamp_seconds",
            "Last successful pass in Unix seconds; 0 if unobserved.",
        ),
        (
            "last_failure_timestamp_seconds",
            "Last failure in Unix seconds, retained after recovery; 0 if unobserved.",
        ),
    ] {
        writeln!(
            text,
            "# HELP nyxid_job_{name} {help}\n# TYPE nyxid_job_{name} gauge"
        )
        .expect("format metrics into String");
        for (job, status) in &snapshot {
            if name == "state" {
                for state in STATES {
                    writeln!(
                        text,
                        "nyxid_job_state{{worker=\"{job}\",state=\"{state}\"}} {}",
                        u8::from(status.status == state)
                    )
                    .expect("format metrics into String");
                }
            } else {
                let value = match name {
                    "enabled" => f64::from(status.status != "disabled"),
                    "heartbeat_timestamp_seconds" => timestamp(status.heartbeat_at),
                    "last_success_timestamp_seconds" => timestamp(status.last_success_at),
                    "last_failure_timestamp_seconds" => timestamp(status.last_failure_at),
                    _ => unreachable!("closed metric names"),
                };
                writeln!(text, "nyxid_job_{name}{{worker=\"{job}\"}} {value}")
                    .expect("format metrics into String");
            }
        }
    }
    writeln!(text, "# HELP nyxid_draining Whether this process is intentionally draining.\n# TYPE nyxid_draining gauge\nnyxid_draining {}", u8::from(draining))
        .expect("format metrics into String");
    jobs.capacity.render(&mut text);
    jobs.assistant.render(&mut text);
    jobs.mongodb.render(&mut text);
    jobs.requests.render(&mut text);
    jobs.analytics.render(&mut text);
    jobs.discovery.render(&mut text);
    text
}

/// Unconfigured metrics consume no port. Explicit configuration must bind.
pub(crate) async fn bind(address: Option<&str>) -> std::io::Result<Option<TcpListener>> {
    match address {
        Some(address) => TcpListener::bind(address).await.map(Some),
        None => Ok(None),
    }
}

pub(crate) fn router(jobs: Arc<Jobs>, runtime: Runtime) -> Router {
    Router::new().route(
        "/metrics",
        get(move || async move {
            (
                [
                    (
                        header::CONTENT_TYPE,
                        "text/plain; version=0.0.4; charset=utf-8",
                    ),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                render(&jobs, runtime.is_draining()) + &super::memory::render(),
            )
        }),
    )
}

/// Lives across intentional drain, without counting scrapes as admitted work or
/// making collector availability a dependency of business readiness/shutdown.
pub(crate) struct Listener(JoinHandle<()>);

impl Listener {
    pub(crate) fn serve(listener: TcpListener, jobs: Arc<Jobs>, runtime: Runtime) -> Self {
        Self(tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router(jobs, runtime)).await {
                tracing::error!(%error, "Private metrics listener failed");
            }
        }))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.0.abort();
    }
}
