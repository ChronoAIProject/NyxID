//! A bounded wait for an existing financial operation; never changes lock semantics.
use std::time::{Duration, Instant};

use crate::errors::AppError;
use rand::RngExt;

type WalletKey = (String, String);
static WALLET_QUEUES: std::sync::LazyLock<
    dashmap::DashMap<WalletKey, std::sync::Weak<WalletQueue>>,
> = std::sync::LazyLock::new(Default::default);

struct WalletQueue {
    key: WalletKey,
    mutex: std::sync::Arc<tokio::sync::Mutex<()>>,
}

impl Drop for WalletQueue {
    fn drop(&mut self) {
        WALLET_QUEUES.remove_if(&self.key, |_, current| std::ptr::eq(current.as_ptr(), self));
    }
}

pub(super) struct WalletTurn {
    _held: tokio::sync::OwnedMutexGuard<()>,
    _queue: std::sync::Arc<WalletQueue>,
}

/// Avoid local starvation; persisted locks remain the cross-replica fence.
/// The last participant, including a cancelled waiter, removes the weak slot.
pub(super) async fn wallet_turn(db: &mongodb::Database, wallet: &str) -> WalletTurn {
    wallet_turn_for((db.name().to_owned(), wallet.to_owned())).await
}

async fn wallet_turn_for(key: WalletKey) -> WalletTurn {
    let queue = {
        let mut slot = WALLET_QUEUES.entry(key.clone()).or_default();
        match slot.upgrade() {
            Some(queue) => queue,
            None => {
                let queue = std::sync::Arc::new(WalletQueue {
                    key,
                    mutex: Default::default(),
                });
                *slot = std::sync::Arc::downgrade(&queue);
                queue
            }
        }
    };
    let held = queue.mutex.clone().lock_owned().await;
    WalletTurn {
        _held: held,
        _queue: queue,
    }
}

pub(super) struct Budget {
    deadline: Option<Instant>,
    attempts: u32,
}

impl Budget {
    pub(super) fn new() -> Self {
        Self {
            deadline: None,
            attempts: 0,
        }
    }

    fn next(&mut self) -> Option<Instant> {
        self.attempts += 1;
        let deadline = *self
            .deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_millis(1_500));
        if self.attempts >= 16 || Instant::now() >= deadline {
            return None;
        }
        Some(deadline)
    }

    pub(super) fn retry_immediately(&mut self) -> bool {
        self.next().is_some()
    }

    pub(super) async fn retry(&mut self) -> bool {
        let Some(deadline) = self.next() else {
            return false;
        };
        tokio::time::sleep(
            delay(self.attempts).min(deadline.saturating_duration_since(Instant::now())),
        )
        .await;
        Instant::now() < deadline
    }
}

fn delay(attempt: u32) -> Duration {
    let ceiling = (5_u64 << attempt.saturating_sub(1).min(4)).min(80);
    Duration::from_millis(rand::rng().random_range((ceiling * 3 / 4).max(5)..=ceiling))
}

/// The driver retries an aborted snapshot inside and_run2, before the outer
/// resource loop sees it. Spread those retries too, before the first DB command.
/// Successful first attempts retain the existing command and latency budgets.
pub(super) async fn transaction_retry(attempt: &mut u32) {
    if *attempt > 0 {
        tokio::time::sleep(delay(*attempt)).await;
    }
    *attempt = attempt.saturating_add(1);
}

pub(super) fn is_write_conflict(error: &mongodb::error::Error) -> bool {
    use mongodb::error::{ErrorKind, WriteFailure};
    match error.kind.as_ref() {
        ErrorKind::Command(command) => command.code == 112,
        ErrorKind::Write(WriteFailure::WriteError(write)) => write.code == 112,
        _ => false,
    }
}

pub(super) fn retryable(error: &AppError) -> bool {
    match error {
        error if super::recovery_batch::is_wait(error) => true,
        AppError::Conflict(_) => true,
        AppError::DatabaseError(error) => {
            !error.contains_label("UnknownTransactionCommitResult")
                && (error.contains_label("TransientTransactionError") || is_write_conflict(error))
        }
        _ => false,
    }
}

/// Preserve hard admission conflicts while retrying conflicts from resource helpers.
pub(super) fn helper_error(error: AppError) -> AppError {
    if retryable(&error) && !super::recovery_batch::is_wait(&error) {
        AppError::BillingRecoveryWaiting {
            source: Box::new(error),
        }
    } else {
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn credit_holds_wallet_queue_cancellation_and_independent_wallets() {
        let key = (uuid::Uuid::new_v4().to_string(), "wallet".to_owned());
        let first = wallet_turn_for(key.clone()).await;
        let (started, waiting) = tokio::sync::oneshot::channel();
        let cancelled = tokio::spawn({
            let key = key.clone();
            async move {
                let _ = started.send(());
                wallet_turn_for(key).await
            }
        });
        waiting.await.unwrap();
        assert!(!cancelled.is_finished());
        let other = tokio::time::timeout(
            Duration::from_secs(1),
            wallet_turn_for((key.0.clone(), "other-wallet".into())),
        )
        .await
        .unwrap();
        drop(other);
        cancelled.abort();
        assert!(matches!(cancelled.await, Err(error) if error.is_cancelled()));
        drop(first);
        assert!(!WALLET_QUEUES.contains_key(&key));

        let first = wallet_turn_for(key.clone()).await;
        let next = tokio::spawn({
            let key = key.clone();
            async move { wallet_turn_for(key).await }
        });
        tokio::task::yield_now().await;
        assert!(!next.is_finished());
        drop(first);
        drop(next.await.unwrap());
        assert!(!WALLET_QUEUES.contains_key(&key));
    }

    #[tokio::test]
    async fn credit_holds_wait_annotations_preserve_request_and_maintenance_error_contracts() {
        use super::super::recovery_batch::{annotate_waits, retry_outcome, waiting, work};
        let hard = || AppError::Internal("durable retry recorded".into());
        assert_eq!(
            annotate_waits(async { retry_outcome(7, hard()) })
                .await
                .unwrap(),
            7
        );
        assert!(
            work(annotate_waits(async { retry_outcome(7, hard()) }))
                .await
                .is_err()
        );
        let error = annotate_waits(async { Err::<(), _>(waiting(hard())) })
            .await
            .unwrap_err();
        assert!(super::super::recovery_batch::is_wait(&error));
        assert_eq!(error.status_code(), hard().status_code());
        assert_eq!(error.error_key(), hard().error_key());
        assert_eq!(error.error_code(), hard().error_code());
    }

    #[test]
    fn credit_holds_retry_driver_write_conflicts_without_retrying_hard_writes() {
        for (code, expected) in [(112, true), (11000, false), (121, false)] {
            let write =
                mongodb::bson::from_document(mongodb::bson::doc! {"code":code,"errmsg":"fixture"})
                    .unwrap();
            let error = AppError::DatabaseError(
                mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(write))
                    .into(),
            );
            assert_eq!(retryable(&error), expected);
            assert_eq!(
                super::super::recovery_batch::is_wait(&helper_error(error)),
                expected
            );
        }
        assert!(super::super::recovery_batch::is_wait(&helper_error(
            AppError::Conflict("helper is completing".into())
        )));
        assert!(!retryable(&AppError::Internal(
            "invalid financial evidence".into()
        )));
    }
}
