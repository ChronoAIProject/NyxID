//! Private, per-replica Prometheus endpoint for the worker health snapshot.
use std::{ffi::OsString, fmt::Write, net::SocketAddr, sync::Arc};

use axum::{Router, http::header, routing::get};
use chrono::{DateTime, Utc};
use tokio::net::TcpListener;
use tokio_util::task::AbortOnDropHandle;

use crate::services::{
    job_health::{JobStatus, Jobs},
    shutdown::Runtime,
};

pub(crate) async fn start(
    bind: Option<OsString>,
    jobs: Arc<Jobs>,
    shutdown: Runtime,
) -> Option<AbortOnDropHandle<()>> {
    let bind = bind?;
    let Some(addr) = bind.to_str().and_then(|s| s.parse::<SocketAddr>().ok()) else {
        tracing::error!("METRICS_BIND_ADDR must be an IP socket address");
        return None;
    };
    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(%addr, %error, "Failed to bind metrics listener");
            return None;
        }
    };
    tracing::info!(addr = %listener.local_addr().unwrap_or(addr), "Private metrics listener started");
    let stop = shutdown.stop_token();
    let app = router(jobs, shutdown);
    Some(AbortOnDropHandle::new(tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
        {
            tracing::error!(%error, "Metrics listener failed");
        }
    })))
}

pub(crate) fn router(jobs: Arc<Jobs>, shutdown: Runtime) -> Router {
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
                render(&jobs, shutdown.is_draining()),
            )
        }),
    )
}

fn gauge(text: &mut String, name: &str, help: &str) {
    writeln!(text, "# HELP {name} {help}\n# TYPE {name} gauge").unwrap();
}

fn render(jobs: &Jobs, draining: bool) -> String {
    let jobs = jobs.snapshot();
    let mut text = String::new();
    gauge(
        &mut text,
        "nyxid_job_enabled",
        "Whether this worker is configured to run.",
    );
    for (job, status) in &jobs {
        writeln!(
            text,
            "nyxid_job_enabled{{job=\"{job}\"}} {}",
            u8::from(status.status != "disabled")
        )
        .unwrap();
    }
    gauge(
        &mut text,
        "nyxid_job_state",
        "One for the current worker state, zero for each other state.",
    );
    for (job, status) in &jobs {
        for state in ["starting", "live", "failed", "stale", "disabled"] {
            writeln!(
                text,
                "nyxid_job_state{{job=\"{job}\",state=\"{state}\"}} {}",
                u8::from(status.status == state)
            )
            .unwrap();
        }
    }
    let mut timestamps = |name, help, get: fn(&JobStatus) -> Option<DateTime<Utc>>| {
        gauge(&mut text, name, help);
        for (job, status) in &jobs {
            let seconds = get(status).map_or(0.0, |at| at.timestamp_micros() as f64 / 1_000_000.0);
            writeln!(text, "{name}{{job=\"{job}\"}} {seconds}").unwrap();
        }
    };
    timestamps(
        "nyxid_job_heartbeat_timestamp_seconds",
        "Unix time of the latest worker observation, or zero.",
        |s| s.heartbeat_at,
    );
    timestamps(
        "nyxid_job_last_success_timestamp_seconds",
        "Unix time of the last successful pass, or zero.",
        |s| s.last_success_at,
    );
    timestamps(
        "nyxid_job_last_failure_timestamp_seconds",
        "Unix time of the last failure, retained after recovery, or zero.",
        |s| s.last_failure_at,
    );
    gauge(
        &mut text,
        "nyxid_draining",
        "Whether this process is draining.",
    );
    writeln!(text, "nyxid_draining {}", u8::from(draining)).unwrap();
    text
}
