use std::{
    cell::Cell,
    future::Future,
    sync::Mutex,
    time::{Duration, Instant},
};

use mongodb::{
    Collection,
    bson::{DateTime, doc},
};

use crate::{errors::AppError, models::sandbox_usage::event::EventRecord};

use super::{Error, contract::uuid};

const RETRY_MS: i64 = 5_000;
pub(in crate::services::billing) const WARNING_INTERVAL: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::billing) enum Reason {
    PolicyUnproven,
    StreamMissing,
    NamespaceMismatch,
    EvidenceUnproven,
    LineageInvalid,
    FleetUnready,
    ProviderUnproven,
    DebitIneligible,
    InternalRetry,
}

impl Reason {
    const COUNT: usize = Self::InternalRetry as usize + 1;

    pub(in crate::services::billing) fn as_str(self) -> &'static str {
        match self {
            Self::PolicyUnproven => "policy_unproven",
            Self::StreamMissing => "stream_missing",
            Self::NamespaceMismatch => "namespace_mismatch",
            Self::EvidenceUnproven => "evidence_unproven",
            Self::LineageInvalid => "lineage_invalid",
            Self::FleetUnready => "fleet_unready",
            Self::ProviderUnproven => "provider_unproven",
            Self::DebitIneligible => "debit_ineligible",
            Self::InternalRetry => "internal_retry",
        }
    }
}

tokio::task_local! { static ATTEMPT: Cell<Option<Reason>>; }

pub(super) async fn capture(
    future: impl Future<Output = Result<(), Error>>,
) -> (Result<(), Error>, Reason) {
    ATTEMPT
        .scope(Cell::new(None), async {
            let result = future.await;
            let reason = if matches!(&result, Err(Error::Database(_))) {
                Reason::InternalRetry
            } else {
                ATTEMPT.with(|slot| slot.get().unwrap_or(Reason::InternalRetry))
            };
            (result, reason)
        })
        .await
}

fn record(reason: Reason, database: bool) {
    let _ = ATTEMPT.try_with(|slot| {
        if database {
            slot.set(Some(Reason::InternalRetry));
        } else if slot.get().is_none() {
            slot.set(Some(reason));
        }
    });
}

pub(in crate::services::billing) trait Hold {
    fn hold(self, reason: Reason) -> Self;
}

impl<T> Hold for Result<T, Error> {
    fn hold(self, reason: Reason) -> Self {
        self.inspect_err(|error| record(reason, matches!(error, Error::Database(_))))
    }
}

impl<T> Hold for Result<T, AppError> {
    fn hold(self, reason: Reason) -> Self {
        self.inspect_err(|error| record(reason, app_database_error(error)))
    }
}

fn app_database_error(error: &AppError) -> bool {
    match error {
        AppError::DatabaseError(_) => true,
        AppError::BillingRecoveryWaiting { source }
        | AppError::BillingRecoveryFailed { source, .. } => app_database_error(source),
        _ => false,
    }
}

pub(in crate::services::billing) async fn persist(
    events: &Collection<EventRecord>,
    row: &EventRecord,
    reason: Reason,
) -> Result<(), Error> {
    let updated = events
        .update_one(
            doc! {
                "_id":&row.receipt_id,"validation_status":"validated","payload_digest":&row.payload_digest,
                "financial_status":{"$in":["pending","held"]},
                "next_application_fact":i64::from(row.next_application_fact),"next_attempt_at":row.next_attempt_at,
            },
            doc! {"$set":{
                "financial_status":"held","hold_reason":reason.as_str(),
                "next_attempt_at":DateTime::from_millis(DateTime::now().timestamp_millis()+RETRY_MS),
            }},
        )
        .await?;
    if updated.matched_count == 1 {
        WARNINGS.warn(
            Instant::now(),
            reason,
            row.next_application_fact,
            &row.stream_id,
            &row.event_id,
        );
    }
    Ok(())
}

struct WarningLimiter(Mutex<[Option<Instant>; Reason::COUNT]>);

static WARNINGS: WarningLimiter = WarningLimiter::new();

impl WarningLimiter {
    const fn new() -> Self {
        Self(Mutex::new([None; Reason::COUNT]))
    }

    fn allow(&self, now: Instant, reason: Reason) -> bool {
        let mut slots = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let last = &mut slots[reason as usize];
        if last.is_some_and(|previous| now.saturating_duration_since(previous) < WARNING_INTERVAL) {
            return false;
        }
        *last = Some(now);
        true
    }

    fn warn(&self, now: Instant, reason: Reason, fact_index: u32, stream_id: &str, event_id: &str) {
        if self.allow(now, reason) {
            tracing::warn!(
                hold_reason = reason.as_str(),
                fact_index,
                stream_id = uuid(stream_id).then_some(stream_id),
                event_id = uuid(event_id).then_some(event_id),
                "Raw Sandbox settlement held"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::billing::reconcile::warn_reconcile_failure;
    use std::{io::Write, sync::Arc};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn hold_warnings_are_bounded_per_process() {
        let output = Capture::default();
        let writer = output.clone();
        let dispatch = tracing::Dispatch::new(
            tracing_subscriber::fmt()
                .json()
                .without_time()
                .with_writer(move || writer.clone())
                .finish(),
        );
        let local = WarningLimiter::new();
        let replica = WarningLimiter::new();
        let now = Instant::now();
        let stream = "00000000-0000-4000-8000-000000000001";
        let event = "00000000-0000-4000-8000-000000000002";
        let reason = Reason::StreamMissing;

        std::thread::scope(|scope| {
            for _ in 0..8 {
                let local = &local;
                let dispatch = &dispatch;
                scope.spawn(move || {
                    tracing::dispatcher::with_default(dispatch, || {
                        local.warn(now, reason, 2, stream, event);
                    });
                });
            }
        });
        tracing::dispatcher::with_default(&dispatch, || {
            local.warn(
                now + WARNING_INTERVAL - Duration::from_secs(1),
                reason,
                2,
                stream,
                event,
            );
            local.warn(
                now,
                Reason::LineageInvalid,
                3,
                "fixture-payload",
                "fixture-owner",
            );
            replica.warn(now, reason, 2, stream, event);
            local.warn(now + WARNING_INTERVAL, reason, 2, stream, event);
        });
        let mut last_application_warning = None;
        let first = AppError::Internal("first application failure".into());
        let changed = AppError::Internal("changed application failure".into());
        let second = Duration::from_secs(1);
        tracing::dispatcher::with_default(&dispatch, || {
            for (elapsed, application_due, error, warnings) in [
                (Duration::ZERO, true, Some(&first), 1),
                (second, true, None, 1),
                (second * 2, true, None, 1),
                (second * 3, true, None, 1),
                (second * 4, true, None, 1),
                (second * 5, true, Some(&first), 1),
                (WARNING_INTERVAL - second, true, Some(&first), 1),
                (WARNING_INTERVAL, true, Some(&first), 2),
                (WARNING_INTERVAL + second, true, Some(&changed), 3),
                (WARNING_INTERVAL + second * 2, false, Some(&first), 4),
                (WARNING_INTERVAL + second * 3, false, Some(&first), 5),
                (WARNING_INTERVAL + second * 4, true, Some(&changed), 5),
            ] {
                if let Some(error) = error {
                    warn_reconcile_failure(
                        &mut last_application_warning,
                        application_due,
                        error,
                        now + elapsed,
                    );
                }
                let lines = output
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|&&byte| byte == b'\n')
                    .count();
                assert_eq!(lines, 4 + warnings, "at {elapsed:?}");
            }
        });
        let lines: Vec<serde_json::Value> = std::str::from_utf8(&output.0.lock().unwrap())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 9);
        for (line, (application_due, error)) in lines[4..].iter().zip([
            (true, &first),
            (true, &first),
            (true, &changed),
            (false, &first),
            (false, &first),
        ]) {
            assert_eq!(
                line["fields"],
                serde_json::json!({
                    "message":"Billing reconcile sweep failed",
                    "application_due":application_due,
                    "error":error.to_string(),
                })
            );
        }
        assert_eq!(
            lines[0]["fields"],
            serde_json::json!({
                "message":"Raw Sandbox settlement held","hold_reason":"stream_missing",
                "fact_index":2,"stream_id":stream,"event_id":event,
            })
        );
        assert_eq!(
            lines[1]["fields"],
            serde_json::json!({
                "message":"Raw Sandbox settlement held","hold_reason":"lineage_invalid","fact_index":3,
            })
        );
        assert_eq!(lines[2]["fields"], lines[0]["fields"]);
        assert_eq!(lines[3]["fields"], lines[0]["fields"]);

        let (error, reason) =
            capture(async { Err(Error::Unavailable).hold(Reason::EvidenceUnproven) }).await;
        assert!(matches!(error, Err(Error::Unavailable)));
        assert_eq!(reason, Reason::EvidenceUnproven);
        let (error, reason) = capture(async {
            Result::<(), AppError>::Err(mongodb::error::Error::custom("fixture decode").into())
                .hold(Reason::EvidenceUnproven)?;
            Ok(())
        })
        .await;
        assert!(matches!(error, Err(Error::Database(_))));
        assert_eq!(reason, Reason::InternalRetry);
        let (_, reason) = capture(async { Err(Error::Unavailable) }).await;
        assert_eq!(reason, Reason::InternalRetry);
    }
}
