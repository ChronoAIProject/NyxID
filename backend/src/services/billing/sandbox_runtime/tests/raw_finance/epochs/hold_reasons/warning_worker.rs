use std::{
    io::Write,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tracing::instrument::WithSubscriber;

use super::super::super::cadence::next_pass;
use super::*;
use crate::services::billing::sandbox_usage::hold::WARNING_INTERVAL;

#[derive(Clone, Default)]
struct LogOutput(Arc<Mutex<Vec<u8>>>);

impl Write for LogOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogOutput {
    fn application_warnings(&self) -> usize {
        let bytes = self.0.lock().unwrap();
        std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|row| {
                let fields = &row["fields"];
                fields["message"] == "Billing reconcile sweep failed"
                    && fields["application_due"] == true
            })
            .count()
    }
}

#[tokio::test]
async fn hold_warning_limit_survives_successful_worker_pass() {
    let f = fixture("sandbox_hold_warning_worker").await;
    let stream = Stream::open(&f).await;
    let event = stream.fact(&f, 0);
    submit_fact(&f, &stream, &event, None).await;
    let event_id = event["event_id"].as_str().unwrap();
    f.provider.balance_readback.store(true, Ordering::SeqCst);

    let output = LogOutput::default();
    let writer = output.clone();
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .json()
            .without_time()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let jobs = Jobs::new(&stream.billing.config);
    let (tx, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = Runtime::default();
    let worker = shutdown.spawn_worker(
        RECONCILE_PASSES
            .scope(
                tx,
                run_reconcile_worker(
                    stream.billing.reconciler(),
                    300,
                    jobs.billing_reconcile.clone(),
                    shutdown.clone(),
                ),
            )
            .with_subscriber(dispatch),
    );
    next_pass(&mut passes, false).await.send(()).unwrap();
    let first = next_pass(&mut passes, true).await;
    let started = Instant::now();
    let failed_at = jobs.snapshot()["billing_reconcile"]
        .last_failure_at
        .unwrap();
    assert_eq!(output.application_warnings(), 1);
    assert_eq!(
        event_row(&f, &event).await.hold_reason.as_deref(),
        Some(Reason::PolicyUnproven.as_str())
    );
    let later = bson::DateTime::from_millis(bson::DateTime::now().timestamp_millis() + 300_000);
    set_fields(&f, EVENTS, key(&event), doc! {"next_attempt_at":later}).await;
    first.send(()).unwrap();

    let idle = next_pass(&mut passes, true).await;
    assert!(jobs.snapshot()["billing_reconcile"].last_success_at > Some(failed_at));
    assert_eq!(output.application_warnings(), 1);
    retry_raw_event(&f, event_id).await;
    idle.send(()).unwrap();

    let repeated = next_pass(&mut passes, true).await;
    assert!(jobs.snapshot()["billing_reconcile"].last_failure_at > Some(failed_at));
    assert!(started.elapsed() < WARNING_INTERVAL);
    assert_eq!(output.application_warnings(), 1);
    assert!(shutdown.begin_drain().is_some());
    repeated.send(()).unwrap();
    worker.await.unwrap();
    f.db.drop().await.unwrap();
}
