use super::*;
use crate::{handlers::health::worker_health_router, test_utils::test_app_config};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn scrape(jobs: &Arc<Jobs>, runtime: &Runtime) -> String {
    let response = metrics::router(jobs.clone(), runtime.clone())
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(
        response.headers()["content-type"],
        "text/plain; version=0.0.4; charset=utf-8"
    );
    let text = String::from_utf8(
        // Fixed phase families alone exceed the previous fixture body budget.
        to_bytes(response.into_body(), 512 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    // Only some platforms report the allocator, and its values never repeat.
    text.split_inclusive('\n')
        .filter(|line| !line.contains("nyxid_allocator_"))
        .collect()
}

fn sample(text: &str, name: &str) -> f64 {
    text.lines()
        .find_map(|line| line.strip_prefix(&format!("{name} ")))
        .unwrap_or_else(|| panic!("missing sample {name}"))
        .parse()
        .unwrap()
}

async fn scrape_samples(
    jobs: &Arc<Jobs>,
    runtime: &Runtime,
) -> std::collections::BTreeMap<String, f64> {
    scrape(jobs, runtime)
        .await
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let (series, value) = line.split_once(' ').unwrap();
            (series.to_owned(), value.parse().unwrap())
        })
        .collect()
}

#[test]
fn assistant_histogram_tracks_inclusive_target_and_overflow() {
    let metrics = assistant::Assistant::default();
    for micros in [3_000_000, 3_000_001, 60_000_001] {
        metrics.first_text.observe(Duration::from_micros(micros));
    }
    let mut text = String::new();
    metrics.render(&mut text);
    for (bound, count) in [
        ("2", 0.0),
        ("3", 1.0),
        ("4", 2.0),
        ("60", 2.0),
        ("+Inf", 3.0),
    ] {
        let name =
            format!(r#"nyxid_assistant_phase_seconds_bucket{{phase="first_text",le="{bound}"}}"#);
        assert_eq!(sample(&text, &name), count);
    }
    assert_eq!(
        sample(
            &text,
            r#"nyxid_assistant_phase_seconds_count{phase="first_text"}"#
        ),
        3.0
    );
    assert_eq!(
        sample(
            &text,
            r#"nyxid_assistant_phase_seconds_sum{phase="first_text"}"#
        ),
        66.000002
    );
}

#[test]
fn live_reply_times_each_observed_milestone_once() {
    let metrics = Arc::new(assistant::Assistant::default());
    let mut reply = assistant::LiveReply::new(metrics.clone());
    for (ms, event) in [
        (10, json!({"event":"turn.notice"})),
        (20, json!({"event":"turn.status","engine_accepted":false})),
        (30, json!({"event":"turn.status","engine_accepted":true})),
        (40, json!({"event":"turn.status","engine_accepted":true})),
        (50, json!({"event":"block.delta","text":" \n"})),
        (80, json!({"event":"block.delta","text":"private answer"})),
        (90, json!({"event":"block.delta","text":"more"})),
        (100, json!({"event":"turn.completed","status":"completed"})),
        (120, json!({"event":"turn.completed","status":"completed"})),
    ] {
        reply.event(&event, Duration::from_millis(ms));
    }
    let mut text = String::new();
    metrics.render(&mut text);
    assert!(!text.contains("private answer"));
    for (phase, seconds) in [
        ("first_event", 0.01),
        ("engine_accepted", 0.03),
        ("first_text", 0.08),
        ("accepted_to_text", 0.05),
        ("text_to_terminal", 0.02),
        ("turn_total", 0.1),
    ] {
        let metric = |suffix| {
            sample(
                &text,
                &format!(r#"nyxid_assistant_phase_seconds_{suffix}{{phase="{phase}"}}"#),
            )
        };
        assert_eq!(metric("count"), 1.0);
        assert_eq!(metric("sum"), seconds);
    }
}

#[test]
fn missing_acceptance_disconnect_and_failed_terminal_leave_gaps() {
    let metrics = Arc::new(assistant::Assistant::default());
    assistant::LiveReply::new(metrics.clone())
        .event(&json!({"event":"turn.notice"}), Duration::from_millis(1));
    let mut reply = assistant::LiveReply::new(metrics.clone());
    reply.event(
        &json!({"event":"block.delta","text":"partial"}),
        Duration::from_secs(1),
    );
    reply.event(
        &json!({"event":"turn.completed","status":"failed"}),
        Duration::from_secs(2),
    );
    let mut text = String::new();
    metrics.render(&mut text);
    let count = |phase| {
        sample(
            &text,
            &format!(r#"nyxid_assistant_phase_seconds_count{{phase="{phase}"}}"#),
        )
    };
    assert_eq!(count("turn_total"), 0.0);
    assert_eq!(count("first_event"), 2.0);
    assert_eq!(count("first_text"), 1.0);
    assert_eq!(count("engine_accepted"), 0.0);
    assert_eq!(count("accepted_to_text"), 0.0);
    assert_eq!(count("text_to_terminal"), 0.0);
}

#[tokio::test(start_paused = true)]
async fn metrics_export_all_fixed_series_and_retain_failures_across_scrapes() {
    let config = test_app_config();
    let jobs = Arc::new(Jobs::new(&config));
    let runtime = Runtime::default();
    let initial = scrape_samples(&jobs, &runtime).await;
    // Job/drain series, assistant histograms, analytics gauge and stages,
    // product HTTP outcomes, and server milestones.
    assert_eq!(
        initial.len(),
        58 + metrics::FIXED_PHASE_SAMPLES + 1 + 24 + 17 * 7 + 17 + 2 * 16 + 2
    );
    assert_eq!(initial["nyxid_draining"], 0.0);
    for job in [
        "turn_sweep",
        "schedules",
        "billing_reconcile",
        "channel_polls",
        "chain_verify",
    ] {
        let enabled = job != "chain_verify";
        let state = if enabled { "starting" } else { "disabled" };
        assert_eq!(
            initial[&format!(r#"nyxid_job_enabled{{worker="{job}"}}"#)],
            f64::from(enabled)
        );
        for label in ["starting", "live", "failed", "stale", "disabled"] {
            assert_eq!(
                initial[&format!(r#"nyxid_job_state{{worker="{job}",state="{label}"}}"#)],
                f64::from(state == label)
            );
        }
        for field in ["heartbeat", "last_success", "last_failure"] {
            assert_eq!(
                initial[&format!(r#"nyxid_job_{field}_timestamp_seconds{{worker="{job}"}}"#)],
                0.0
            );
        }
    }
    let worker = &jobs.billing_reconcile;
    worker.finish(false);
    let failure = worker.status().last_failure_at.unwrap();
    worker.progress();
    worker
        .observe(async {
            skipped();
            Ok::<_, ()>(())
        })
        .await
        .unwrap();
    let recovered = scrape_samples(&jobs, &runtime).await;
    assert_eq!(
        recovered[r#"nyxid_job_state{worker="billing_reconcile",state="live"}"#],
        1.0
    );
    assert_eq!(
        recovered[r#"nyxid_job_state{worker="billing_reconcile",state="starting"}"#],
        0.0
    );
    assert_eq!(
        recovered[r#"nyxid_job_state{worker="billing_reconcile",state="failed"}"#],
        0.0
    );
    assert_eq!(
        recovered[r#"nyxid_job_last_failure_timestamp_seconds{worker="billing_reconcile"}"#],
        failure.timestamp_millis() as f64 / 1000.0
    );
    assert_eq!(
        recovered[r#"nyxid_job_last_success_timestamp_seconds{worker="billing_reconcile"}"#],
        0.0
    );
    worker.finish(false);
    jobs.turn_sweep.finish(true);
    runtime.begin_drain();
    let failed = scrape_samples(&jobs, &runtime).await;
    assert_eq!(failed["nyxid_draining"], 1.0);
    assert_eq!(
        failed[r#"nyxid_job_state{worker="billing_reconcile",state="failed"}"#],
        1.0
    );
    assert_eq!(
        failed[r#"nyxid_job_state{worker="billing_reconcile",state="live"}"#],
        0.0
    );
    assert_eq!(
        failed[r#"nyxid_job_last_success_timestamp_seconds{worker="turn_sweep"}"#],
        jobs.turn_sweep
            .status()
            .last_success_at
            .unwrap()
            .timestamp_millis() as f64
            / 1000.0
    );
    let restarted = Arc::new(Jobs::new(&config));
    assert_eq!(
        scrape_samples(&restarted, &Runtime::default()).await,
        initial
    );
}

#[tokio::test]
async fn private_scrape_reports_public_api_and_unmatched_requests() {
    let state = crate::test_utils::test_app_state_no_db().await;
    let jobs = state.jobs.clone();
    let (public, api) = crate::routes::build_router_with_state(state.clone());
    let app = crate::mw::request_metrics::with_request_trace(
        public.merge(api).with_state(state),
        Some(jobs.requests.clone()),
    );
    let cases = [
        ("/public/s/demo/secret", "/public/s/{slug}/{*path}", "demo"),
        (
            "/api/v1/llm/demo/v1/secret",
            "/api/v1/llm/{provider_slug}/v1/{*path}",
            "demo",
        ),
        ("/health", "/health", ""),
        ("/unknown/secret", "<unmatched>", ""),
    ];
    for (path, _, _) in cases {
        let request = Request::builder()
            .method("TRACE")
            .uri(path)
            .body(Body::empty())
            .unwrap();
        drop(app.clone().oneshot(request).await.unwrap());
    }
    let runtime = Runtime::default();
    let text = scrape(&jobs, &runtime).await;
    for (_, route, service) in cases {
        let labels = format!(r#"{{route="{route}",service="{service}"}}"#);
        assert_eq!(
            sample(&text, &format!("nyxid_http_requests_total{labels}")),
            1.0
        );
        assert_eq!(
            sample(&text, &format!("nyxid_http_requests_in_flight{labels}")),
            0.0
        );
    }
    assert!(!text.contains("secret"));
    assert_eq!(scrape(&jobs, &runtime).await, text);
}

#[tokio::test(start_paused = true)]
async fn metrics_initialize_all_jobs_and_states_and_reset_on_restart() {
    let mut config = test_app_config();
    config.channel_poll_interval_secs = 0;
    config.chain_verify_interval_secs = 3600;
    let jobs = Arc::new(Jobs::new(&config));
    let runtime = Runtime::default();
    let initial = scrape(&jobs, &runtime).await;
    assert!(initial.ends_with('\n'));
    assert_eq!(
        initial
            .lines()
            .filter(|line| line.starts_with("# HELP "))
            .count(),
        33
    );
    let types: Vec<_> = initial
        .lines()
        .filter(|line| line.starts_with("# TYPE "))
        .collect();
    assert_eq!(types.len(), 33);
    assert!(types.contains(&"# TYPE nyxid_oidc_discovery_requests_total counter"));
    assert_eq!(
        types.iter().filter(|line| line.ends_with(" gauge")).count(),
        10
    );
    for family in ["refusals_total", "exhausted_total", "wait_seconds_total"] {
        let name = format!("nyxid_assistant_capacity_{family}");
        assert!(types.contains(&format!("# TYPE {name} counter").as_str()));
        for origin in ["chat", "trigger", "channel", "event"] {
            assert_eq!(
                sample(&initial, &format!("{name}{{origin=\"{origin}\"}}")),
                0.0
            );
        }
    }
    let mut identities = std::collections::BTreeSet::new();
    for line in initial.lines().filter(|line| !line.starts_with('#')) {
        let (identity, value) = line.split_once(' ').unwrap();
        assert!(identities.insert(identity), "duplicate sample {identity}");
        assert!(value.parse::<f64>().unwrap().is_finite());
        if let Some((_, labels)) = identity.split_once('{') {
            for label in labels.strip_suffix('}').unwrap().split(',') {
                let (name, _) = label.split_once('=').unwrap();
                assert!(
                    if identity.starts_with("nyxid_assistant_phase_") {
                        matches!(name, "phase" | "le")
                    } else if identity.starts_with("nyxid_analytics_pipeline_total") {
                        matches!(name, "stream" | "stage")
                    } else if identity.starts_with("nyxid_product_http_operations_total") {
                        matches!(name, "operation" | "outcome")
                    } else if identity.starts_with("nyxid_product_milestones_total") {
                        name == "milestone"
                    } else if identity
                        .starts_with("nyxid_mongodb_connection_checkout_duration_seconds_")
                    {
                        matches!(name, "outcome" | "le")
                    } else {
                        matches!(name, "worker" | "state" | "origin")
                    },
                    "unexpected label {name}"
                );
            }
        } else {
            assert!(matches!(
                identity,
                "nyxid_draining"
                    | "nyxid_analytics_enabled"
                    | "nyxid_mongodb_connections_in_use"
                    | "nyxid_mongodb_connection_checkout_failures_total"
            ));
        }
    }
    assert_eq!(
        initial
            .lines()
            .filter(|line| !line.starts_with('#'))
            .count(),
        58 + metrics::FIXED_PHASE_SAMPLES + 1 + 24 + 17 * 7 + 17 + 2 * 16 + 2
    );
    assert_eq!(sample(&initial, "nyxid_draining"), 0.0);
    for (job, status) in jobs.snapshot() {
        assert_eq!(
            sample(&initial, &format!("nyxid_job_enabled{{worker=\"{job}\"}}")),
            f64::from(job != "channel_polls")
        );
        for state in ["starting", "live", "failed", "stale", "disabled"] {
            assert_eq!(
                sample(
                    &initial,
                    &format!("nyxid_job_state{{worker=\"{job}\",state=\"{state}\"}}")
                ),
                f64::from(state == status.status)
            );
        }
        for metric in ["heartbeat", "last_success", "last_failure"] {
            assert_eq!(
                sample(
                    &initial,
                    &format!("nyxid_job_{metric}_timestamp_seconds{{worker=\"{job}\"}}")
                ),
                0.0
            );
        }
    }
    jobs.turn_sweep.finish(false);
    jobs.channel_polls.finish(true);
    let reset = Arc::new(Jobs::new(&config));
    assert_eq!(scrape(&reset, &runtime).await, initial);
    assert_eq!(
        sample(
            &scrape(&jobs, &runtime).await,
            "nyxid_job_heartbeat_timestamp_seconds{worker=\"channel_polls\"}"
        ),
        0.0
    );
}

#[tokio::test(start_paused = true)]
async fn metrics_match_json_preserve_between_scrape_failure_and_never_refresh_a_stopped_replica() {
    let config = test_app_config();
    let jobs = Arc::new(Jobs::new(&config));
    let other = Arc::new(Jobs::new(&config));
    let runtime = Runtime::default();
    scrape(&jobs, &runtime).await;
    jobs.turn_sweep.finish(false);
    let failed = scrape(&jobs, &runtime).await;
    assert_eq!(
        sample(
            &failed,
            "nyxid_job_state{worker=\"turn_sweep\",state=\"failed\"}"
        ),
        1.0
    );
    jobs.turn_sweep.finish(true);
    // This entire failure/recovery also happened between the other replica's scrapes.
    other.turn_sweep.finish(false);
    other.turn_sweep.finish(true);
    let recovered = scrape(&jobs, &runtime).await;
    let failure = sample(
        &recovered,
        "nyxid_job_last_failure_timestamp_seconds{worker=\"turn_sweep\"}",
    );
    assert!(failure > 0.0);
    assert_eq!(
        failure,
        sample(
            &failed,
            "nyxid_job_last_failure_timestamp_seconds{worker=\"turn_sweep\"}"
        )
    );
    assert_eq!(
        sample(
            &recovered,
            "nyxid_job_state{worker=\"turn_sweep\",state=\"failed\"}"
        ),
        0.0
    );
    assert!(
        sample(
            &scrape(&other, &runtime).await,
            "nyxid_job_last_failure_timestamp_seconds{worker=\"turn_sweep\"}"
        ) > 0.0
    );
    for _ in 0..6 {
        tokio::time::advance(Duration::from_secs(10)).await;
        other.turn_sweep.finish(true);
        let text = scrape(&jobs, &runtime).await;
        for (job, status) in jobs.snapshot() {
            for state in ["starting", "live", "failed", "stale", "disabled"] {
                assert_eq!(
                    sample(
                        &text,
                        &format!("nyxid_job_state{{worker=\"{job}\",state=\"{state}\"}}")
                    ),
                    f64::from(state == status.status)
                );
            }
        }
        assert_eq!(
            sample(
                &text,
                "nyxid_job_heartbeat_timestamp_seconds{worker=\"turn_sweep\"}"
            ),
            sample(
                &recovered,
                "nyxid_job_heartbeat_timestamp_seconds{worker=\"turn_sweep\"}"
            )
        );
    }
    assert_eq!(
        sample(
            &scrape(&jobs, &runtime).await,
            "nyxid_job_state{worker=\"turn_sweep\",state=\"stale\"}"
        ),
        1.0
    );
    assert_eq!(
        sample(
            &scrape(&other, &runtime).await,
            "nyxid_job_state{worker=\"turn_sweep\",state=\"live\"}"
        ),
        1.0
    );
    runtime.begin_drain();
    let drained = scrape(&jobs, &runtime).await;
    assert_eq!(sample(&drained, "nyxid_draining"), 1.0);
    assert_eq!(
        sample(
            &drained,
            "nyxid_job_state{worker=\"turn_sweep\",state=\"stale\"}"
        ),
        1.0
    );
    assert_eq!(
        sample(&scrape(&other, &Runtime::default()).await, "nyxid_draining"),
        0.0
    );
}

#[tokio::test]
async fn metrics_listener_has_no_internal_or_public_routes() {
    let jobs = Arc::new(Jobs::new(&test_app_config()));
    let runtime = Runtime::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = metrics::Listener::serve(listener, jobs, runtime.clone());
    let client = reqwest::Client::new();
    for path in [
        "/",
        "/health",
        "/ready",
        "/internal/v1/health/jobs",
        "/internal/v1/nodes",
    ] {
        assert_eq!(
            client
                .get(format!("http://{addr}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    runtime.begin_drain();
    let response = client
        .get(format!("http://{addr}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        sample(&response.text().await.unwrap(), "nyxid_draining"),
        1.0
    );
    drop(server);
    tokio::time::timeout(Duration::from_secs(1), async {
        while tokio::net::TcpStream::connect(addr).await.is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("metrics listener closes after its owner is dropped");
}

#[tokio::test(start_paused = true)]
async fn stopped_worker_goes_stale_even_while_scraped_and_another_replica_runs() {
    let mut config = test_app_config();
    config.chain_verify_interval_secs = 3600;
    let jobs = Arc::new(Jobs::new(&config));
    let other_replica = Jobs::new(&config);
    let worker = jobs.chain_verify.clone();
    let task = tokio::spawn(async move {
        let runtime = Runtime::default();
        let mut hourly = tokio::time::interval(Duration::from_secs(3600));
        while let Some(_work) = worker.tick(&runtime, &mut hourly).await {
            worker.finish(true);
        }
    });
    tokio::task::yield_now().await;
    assert_eq!(jobs.chain_verify.status().status, "live");
    let last_success = jobs.chain_verify.status().last_success_at.unwrap();
    // Long scheduled waits prove worker liveness without running another scan.
    for _ in 0..12 {
        tokio::time::advance(HEARTBEAT).await;
        tokio::task::yield_now().await;
        let status = jobs.chain_verify.status();
        assert_eq!(status.status, "live");
        assert_eq!(status.last_success_at, Some(last_success));
        assert_eq!(
            sample(
                &scrape(&jobs, &Runtime::default()).await,
                "nyxid_job_state{worker=\"chain_verify\",state=\"live\"}"
            ),
            1.0
        );
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let heartbeat = jobs.chain_verify.status().heartbeat_at;
    for seconds in (10..=80).step_by(10) {
        tokio::time::advance(Duration::from_secs(10)).await;
        other_replica.chain_verify.finish(true);
        let status = jobs.snapshot();
        assert_eq!(status["chain_verify"].last_success_at, Some(last_success));
        assert_eq!(
            status["chain_verify"].status,
            if seconds >= 60 { "stale" } else { "live" }
        );
        let text = scrape(&jobs, &Runtime::default()).await;
        assert_eq!(
            sample(
                &text,
                "nyxid_job_state{worker=\"chain_verify\",state=\"stale\"}"
            ),
            f64::from(seconds >= 60)
        );
        assert_eq!(
            sample(
                &text,
                "nyxid_job_state{worker=\"chain_verify\",state=\"live\"}"
            ),
            f64::from(seconds < 60)
        );
        assert_eq!(
            sample(
                &text,
                "nyxid_job_heartbeat_timestamp_seconds{worker=\"chain_verify\"}"
            ),
            heartbeat.unwrap().timestamp_millis() as f64 / 1000.0
        );
        assert_eq!(jobs.chain_verify.status().heartbeat_at, heartbeat);
        assert_eq!(other_replica.chain_verify.status().status, "live");
    }
}

#[tokio::test(start_paused = true)]
async fn only_work_progress_can_keep_an_active_pass_live() {
    let job = Job::new(true);
    let worker = job.clone();
    let task = tokio::spawn(async move {
        worker
            .observe(async {
                for _ in 0..8 {
                    checkpoint(true);
                    tokio::time::sleep(HEARTBEAT).await;
                }
                std::future::pending::<Result<(), ()>>().await
            })
            .await
    });
    tokio::task::yield_now().await;
    for _ in 0..8 {
        tokio::time::advance(HEARTBEAT).await;
        tokio::task::yield_now().await;
        assert_eq!(job.status().status, "live");
        assert!(job.status().last_success_at.is_none());
    }
    tokio::time::advance(STALE).await;
    checkpoint(true); // unscoped manual work
    assert_eq!(job.status().status, "stale");
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn failed_substep_survives_a_successful_return_and_recovery_preserves_evidence() {
    let job = Job::new(true);
    let failed_pass = async {
        checkpoint(false);
        checkpoint(true);
        Ok::<_, ()>(())
    };
    job.observe(failed_pass).await.unwrap();
    assert_eq!(job.status().status, "failed");
    assert!(job.status().last_success_at.is_none());
    let failure = job.status().last_failure_at.unwrap();
    job.observe(async {
        skipped();
        Ok::<_, ()>(())
    })
    .await
    .unwrap();
    assert_eq!(job.status().status, "live");
    assert!(job.status().last_success_at.is_none());
    job.observe(async { Ok::<_, ()>(()) }).await.unwrap();
    assert_eq!(job.status().status, "live");
    assert!(job.status().last_success_at.is_some());
    assert_eq!(job.status().last_failure_at, Some(failure));
}

#[tokio::test(start_paused = true)]
async fn internal_response_has_only_fixed_metadata_and_reports_unstarted_disabled_and_drain() {
    let mut config = test_app_config();
    config.channel_poll_interval_secs = 0;
    config.chain_verify_interval_secs = 3600;
    let jobs = Arc::new(Jobs::new(&config));
    let runtime = Runtime::default();
    let app = worker_health_router(jobs.clone(), runtime.clone());
    assert_eq!(jobs.turn_sweep.status().status, "starting");
    let _ = jobs
        .schedules
        .observe(async { Err::<(), _>("private driver detail") })
        .await;
    tokio::time::advance(STALE).await;
    jobs.schedules.progress();
    runtime.begin_drain();
    let response = app
        .oneshot(
            Request::get("/internal/v1/health/jobs")
                .header("Authorization", "Bearer private-test-value")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["content-type"], "application/json");
    let bytes = to_bytes(response.into_body(), 2048).await.unwrap();
    let actual: Value = serde_json::from_slice(&bytes).unwrap();
    let empty = |status| json!({"status":status, "heartbeat_at":null, "last_success_at":null, "last_failure_at":null});
    assert_eq!(
        actual,
        json!({
            "draining":true,
            "jobs":{
                "billing_reconcile": empty("stale"),
                "chain_verify": empty("stale"),
                "channel_polls": empty("disabled"),
                "schedules":{
                    "status":"failed",
                    "heartbeat_at":jobs.schedules.status().heartbeat_at.unwrap(),
                    "last_failure_at":jobs.schedules.status().last_failure_at.unwrap(),
                    "last_success_at":null
                },
                "turn_sweep":empty("stale"),
            }
        })
    );
}

#[tokio::test]
async fn worker_health_is_absent_from_the_public_listener() {
    let state = crate::test_utils::test_app_state_no_db().await;
    let (public, private) = crate::routes::build_router_with_state(state.clone());
    let app = public.merge(private).with_state(state);
    for path in ["/internal/v1/health/jobs", "/metrics"] {
        let response = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn metrics_are_absent_from_the_internal_listener() {
    let state = crate::test_utils::test_app_state_no_db().await;
    let app = crate::services::node_dispatch::internal_router(
        state.node_dispatch.clone(),
        crate::services::node_ws_manager::node_proxy_ws_message_size_limit(
            state.config.proxy_max_body_size,
        ),
        Duration::from_secs(state.config.internal_duplex_handshake_timeout_secs),
    )
    .merge(worker_health_router(
        state.jobs.clone(),
        state.shutdown.clone(),
    ));
    let response = app
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn aborting_the_real_scheduler_expires_its_last_successful_empty_scan() {
    let db = crate::test_utils::connect_test_database("scheduler_heartbeat")
        .await
        .unwrap();
    crate::services::trigger_schedule::indexes(&db)
        .await
        .unwrap();
    let state = crate::test_utils::test_app_state(db.clone());
    let worker = crate::handlers::trigger_scheduler::spawn(state.clone());
    let job = &state.jobs.schedules;
    tokio::time::timeout(Duration::from_secs(5), async {
        while job.status().last_success_at.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("scheduler completed the empty scan");
    assert_eq!(job.status().status, "live");
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    db.drop().await.unwrap();
    tokio::time::pause();
    tokio::time::advance(STALE).await;
    assert_eq!(job.status().status, "stale");
}

#[tokio::test(start_paused = true)]
async fn intentionally_bounded_delivery_wait_remains_live_and_keeps_its_deadline() {
    let jobs = Arc::new(Jobs::new(&test_app_config()));
    let job = jobs.schedules.clone();
    let worker = job.clone();
    let task = tokio::spawn(async move {
        worker
            .observe(bounded_wait(
                Duration::from_secs(180),
                std::future::pending::<()>(),
            ))
            .await
    });
    tokio::task::yield_now().await;
    let initial_heartbeat = sample(
        &scrape(&jobs, &Runtime::default()).await,
        "nyxid_job_heartbeat_timestamp_seconds{worker=\"schedules\"}",
    );
    // Tokio's paused clock does not advance the UTC clock used by exposition.
    // Wait for a distinct UTC millisecond before the next worker observation.
    let clock_deadline = std::time::Instant::now() + Duration::from_secs(1);
    while Utc::now().timestamp_millis() as f64 / 1000.0 <= initial_heartbeat {
        assert!(std::time::Instant::now() < clock_deadline);
        tokio::task::yield_now().await;
    }
    for _ in 0..11 {
        tokio::time::advance(HEARTBEAT).await;
        tokio::task::yield_now().await;
        assert_eq!(job.status().status, "live");
        assert!(job.status().last_success_at.is_none());
        let text = scrape(&jobs, &Runtime::default()).await;
        assert_eq!(
            sample(
                &text,
                "nyxid_job_state{worker=\"schedules\",state=\"live\"}"
            ),
            1.0
        );
        assert_eq!(
            sample(
                &text,
                "nyxid_job_last_success_timestamp_seconds{worker=\"schedules\"}"
            ),
            0.0
        );
        assert!(
            sample(
                &text,
                "nyxid_job_heartbeat_timestamp_seconds{worker=\"schedules\"}"
            ) > initial_heartbeat
        );
    }
    tokio::time::advance(HEARTBEAT).await;
    assert!(task.await.unwrap().is_err());
    assert_eq!(job.status().status, "failed");
}

#[tokio::test(start_paused = true)]
async fn metrics_lease_contender_does_not_claim_a_successful_billing_pass() {
    let jobs = Arc::new(Jobs::new(&test_app_config()));
    jobs.billing_reconcile.progress();
    jobs.billing_reconcile
        .observe(async {
            skipped();
            Ok::<_, ()>(())
        })
        .await
        .unwrap();
    let text = scrape(&jobs, &Runtime::default()).await;
    assert_eq!(
        sample(
            &text,
            "nyxid_job_state{worker=\"billing_reconcile\",state=\"live\"}"
        ),
        1.0
    );
    assert_eq!(
        sample(
            &text,
            "nyxid_job_last_success_timestamp_seconds{worker=\"billing_reconcile\"}"
        ),
        0.0
    );
}

#[test]
fn metrics_config_rejects_invalid_addresses() {
    let mut config = test_app_config();
    config.metrics_bind_addr = None;
    config.validate_metrics_config();
    for address in ["", "localhost:9091", "9091", "0.0.0.0:65536"] {
        let mut config = test_app_config();
        config.metrics_bind_addr = Some(address.to_owned());
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || config.validate_metrics_config()
            ))
            .is_err(),
            "{address}"
        );
    }
    for address in [
        "127.0.0.1:9091",
        "0.0.0.0:9091",
        "[::1]:9091",
        "127.0.0.1:0",
    ] {
        let mut config = test_app_config();
        config.metrics_bind_addr = Some(address.to_owned());
        config.validate_metrics_config();
    }
}

#[tokio::test]
async fn metrics_binding_is_opt_in_and_explicit_conflicts_are_errors() {
    // Two backends on the same host need no metrics port when unconfigured.
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = occupied.local_addr().unwrap().to_string();
    for _ in 0..2 {
        assert!(metrics::bind(None).await.unwrap().is_none());
    }
    let error = metrics::bind(Some(&address)).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
    drop(occupied);
    let listener = metrics::bind(Some(&address)).await.unwrap().unwrap();
    assert_eq!(listener.local_addr().unwrap().to_string(), address);
}

#[tokio::test(start_paused = true)]
async fn capacity_backoff_only_accumulates_elapsed_refusal_sleep() {
    use crate::models::assistant_conversation::TurnOrigin;

    let jobs = Arc::new(Jobs::new(&test_app_config()));
    let counters = jobs.capacity.for_turn(TurnOrigin::Trigger);
    let sleep = counters.backoff(true, tokio::time::sleep(Duration::from_secs(60)));
    let interrupted = tokio::time::timeout(Duration::from_millis(250), sleep).await;
    assert!(interrupted.is_err());
    counters
        .backoff(false, tokio::time::sleep(Duration::from_secs(10)))
        .await;
    counters
        .backoff(true, tokio::time::sleep(Duration::from_secs(2)))
        .await;
    assert_eq!(
        sample(
            &scrape(&jobs, &Runtime::default()).await,
            r#"nyxid_assistant_capacity_wait_seconds_total{origin="trigger"}"#
        ),
        2.25
    );
}

#[tokio::test]
async fn private_scrapes_reuse_background_counts_without_database_commands() {
    let jobs = Arc::new(Jobs::new(&test_app_config()));
    let runtime = Runtime::default();
    mongo::DbJob::Schedules.scope(async {
        jobs.mongodb.command(Some("users"), "find", false, Duration::ZERO);
        let before = mongo::Usage::current();
        for _ in 0..2 {
            let text = scrape(&jobs, &runtime).await;
            assert_eq!(sample(&text, r#"nyxid_background_mongodb_commands_total{worker="schedules",command="find"}"#), 1.0);
        }
        assert_eq!(mongo::Usage::current(), before);
    }).await;
}

#[tokio::test]
async fn mongo_admission_excludes_auth_and_forwarding_and_includes_nested_phases() {
    use crate::mw::request_trace::{self, Phase, PhaseTimer};
    let jobs = Jobs::new(&test_app_config());
    let command = || {
        jobs.mongodb
            .command(Some("usage_meter"), "find", false, Duration::from_millis(7))
    };
    request_trace::proxy_phases(async {
        command();
        request_trace::start_exchange();
        PhaseTimer::start(Phase::ConnectionResolution).finish();
        for _ in 0..2 {
            let _timer = PhaseTimer::start(Phase::AssistantAdmission);
            command();
        }
        {
            let _billing = PhaseTimer::start(Phase::BillingAdmission);
            command();
            let _funding = PhaseTimer::start(Phase::FundingTransaction);
            command();
        }
        let at_forwarding = request_trace::admission_usage();
        command();
        request_trace::observe_model_admission(&jobs, at_forwarding);
    })
    .await;
    let mut text = String::new();
    jobs.mongodb.render(&mut text);
    for (phase, commands) in [
        ("model_admission", 4),
        ("assistant_check", 2),
        ("billing_admission", 2),
        ("funding_transaction", 1),
        ("connection_resolution", 0),
    ] {
        let value = |suffix: &str| {
            sample(
                &text,
                &format!(r#"nyxid_assistant_phase_mongodb_{suffix}{{phase="{phase}"}}"#),
            )
        };
        assert_eq!(value("commands_count"), 1.);
        assert_eq!(value("commands_sum"), f64::from(commands));
        assert_eq!(
            value("duration_seconds_sum"),
            f64::from(commands * 7) / 1000.
        );
    }
    assert_eq!(
        sample(
            &text,
            r#"nyxid_assistant_phase_mongodb_commands_count{phase="assistant_revalidation"}"#
        ),
        0.
    );
    assert_eq!(
        sample(
            &text,
            r#"nyxid_assistant_phase_mongodb_commands_bucket{phase="connection_resolution",le="0"}"#
        ),
        1.
    );
}

#[tokio::test(start_paused = true)]
async fn model_details_accumulate_hops_and_skip_unreached_phases() {
    use crate::mw::request_trace::{
        model::{self, Admission as Billing, SendPhase},
        proxy_phases,
    };
    let jobs = Jobs::new(&test_app_config());
    let wait = |ms| tokio::time::sleep(Duration::from_millis(ms));
    proxy_phases(async {
        let exchange = crate::mw::request_trace::start_exchange();
        jobs.mongodb
            .command(Some("users"), "find", false, Duration::from_millis(1));
        model::begin(true);
        model::resolved(exchange);
        Billing::Approval.measure(wait(2)).await;
        for _ in 0..2 {
            Billing::Meter
                .measure(async {
                    jobs.mongodb.command(
                        Some("usage_meter"),
                        "find",
                        false,
                        Duration::from_millis(1),
                    );
                    wait(3).await;
                })
                .await;
        }
        Billing::Retry.measure(wait(5)).await;
        model::start_forwarding();
        SendPhase::Http.measure(wait(50)).await;
        model::start_forwarding();
        for _ in 0..2 {
            SendPhase::Validation
                .measure(async {
                    jobs.mongodb
                        .command(None, "find", false, Duration::from_millis(1));
                    wait(7).await;
                })
                .await;
            SendPhase::Http.measure(wait(11)).await;
        }
        assert_eq!(model::send_times().unwrap().attempts, 2);
        model::publish(&jobs, Duration::from_millis(41));
    })
    .await;
    proxy_phases(async {
        model::begin(false);
        Billing::Wallet.measure(wait(1)).await;
        assert!(model::send_times().is_none());
        model::begin(true);
        SendPhase::Permit.measure(wait(2)).await;
        let failure = SendPhase::Http
            .measure(async { Err::<(), _>("transport") })
            .await;
        assert!(failure.is_err());
        // No successful response to publish.
    })
    .await;
    // Cancellation before a successful direct SSE response cannot publish a sample.
    proxy_phases(async {
        model::begin(true);
        Billing::Wallet.measure(wait(1)).await;
        let timeout =
            tokio::time::timeout(Duration::from_millis(1), SendPhase::Http.measure(wait(10)));
        assert!(timeout.await.is_err());
        assert_eq!(model::send_times().unwrap().attempts, 0);
    })
    .await;
    let text = metrics::render(&jobs, false);
    for (phase, ms) in [
        ("billing_meter", 6),
        ("billing_retry", 5),
        ("model_final_revalidate", 14),
        ("model_http_headers", 22),
        ("model_send_other", 5),
    ] {
        let read = |suffix| {
            sample(
                &text,
                &format!(r#"nyxid_assistant_phase_seconds_{suffix}{{phase="{phase}"}}"#),
            )
        };
        assert_eq!(read("count"), 1.);
        assert_eq!(read("sum"), f64::from(ms) / 1000.);
    }
    assert_eq!(
        sample(
            &text,
            r#"nyxid_assistant_phase_mongodb_commands_sum{phase="billing_meter"}"#
        ),
        2.
    );
    for phase in ["model_final_revalidate", "model_headers"] {
        assert_eq!(
            sample(
                &text,
                &format!(r#"nyxid_assistant_phase_mongodb_commands_sum{{phase="{phase}"}}"#)
            ),
            2.
        );
    }
    assert_eq!(
        sample(
            &text,
            r#"nyxid_assistant_phase_mongodb_commands_sum{phase="model_route"}"#
        ),
        1.
    );
    assert_eq!(
        sample(
            &text,
            r#"nyxid_assistant_phase_seconds_sum{phase="model_approval"}"#
        ),
        0.002
    );
    for phase in ["billing_wallet", "model_dispatch_permit"] {
        assert_eq!(
            sample(
                &text,
                &format!(r#"nyxid_assistant_phase_seconds_count{{phase="{phase}"}}"#)
            ),
            0.
        );
    }
}
