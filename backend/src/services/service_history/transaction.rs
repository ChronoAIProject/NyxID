//! A session accepted by the journal can only be created by starting a transaction.
use mongodb::{ClientSession, Database, error::Result};
use rand::RngExt;
use std::time::Duration;
use tokio::time::Instant;

#[derive(Debug)]
pub(super) struct ConcurrentHeadCreation;
pub(crate) fn retryable(error: &mongodb::error::Error) -> bool {
    if error
        .get_custom::<crate::services::skill_template_catalog_service::CatalogWriteConflict>()
        .is_some()
    {
        return true;
    }
    error
        .get_custom::<crate::services::node_credential_delivery::SlotCreationRace>()
        .is_some()
        || error
            .get_custom::<crate::services::node_service::BindingCreationRace>()
            .is_some()
        || error
            .get_custom::<crate::services::mcp_session_storage::ConcurrentMcpClaim>()
            .is_some()
        || error.contains_label("TransientTransactionError")
        || error
            .get_custom::<crate::services::erasure_admission::OwnerFenceCreationRace>()
            .is_some()
        || error.get_custom::<ConcurrentHeadCreation>().is_some()
        || error
            .get_custom::<crate::services::billing::rate_cache::EpochCreationRace>()
            .is_some()
        || error
            .get_custom::<crate::services::audit_chain_service::AuditHeadCollision>()
            .is_some()
}

fn commit_error(error: mongodb::error::Error, was_unknown: bool) -> mongodb::error::Error {
    if was_unknown || error.contains_label("UnknownTransactionCommitResult") {
        crate::services::api_key_mutation_service::abort_transaction(
            crate::services::transaction_service::indeterminate_commit(),
        )
    } else {
        error
    }
}

pub struct Transaction {
    session: ClientSession,
}
impl std::ops::Deref for Transaction {
    type Target = ClientSession;
    fn deref(&self) -> &Self::Target {
        &self.session
    }
}
impl std::ops::DerefMut for Transaction {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}
impl<'a> From<&'a mut Transaction> for &'a mut ClientSession {
    fn from(value: &'a mut Transaction) -> Self {
        &mut value.session
    }
}

/// Spaces out attempts at a contended transaction. Writers of one row that
/// retry at once mostly abort each other. A growing random pause lets the one
/// that holds the row finish.
pub(crate) struct Retry {
    deadline: Instant,
    attempt: u32,
}

impl Retry {
    pub(crate) fn within(limit: Duration) -> Self {
        Self {
            deadline: Instant::now() + limit,
            attempt: 0,
        }
    }

    /// Wait before the next attempt. Returns false once the time is used up.
    pub(crate) async fn pause(&mut self) -> bool {
        if Instant::now() >= self.deadline {
            return false;
        }
        let ceiling = 5_u64 << self.attempt.min(6);
        self.attempt += 1;
        let wait = rand::rng().random_range(0..=ceiling);
        tokio::time::sleep(Duration::from_millis(wait)).await;
        true
    }
}

/// Commit, or report with `false` that the whole transaction must run again.
/// An unknown outcome repeats only the commit, never the mutation.
pub(crate) async fn commit(session: &mut ClientSession, retry: &mut Retry) -> Result<bool> {
    let mut unknown = false;
    loop {
        let Err(error) = session.commit_transaction().await else {
            return Ok(true);
        };
        let repeat = error.contains_label("UnknownTransactionCommitResult");
        let restart = !repeat && !unknown && error.contains_label("TransientTransactionError");
        if !(repeat || restart) || !retry.pause().await {
            return Err(commit_error(error, unknown));
        }
        if restart {
            return Ok(false);
        }
        unknown = true;
    }
}

pub async fn run<R, F>(db: &Database, mut callback: F) -> Result<R>
where
    F: for<'a> AsyncFnMut(&'a mut Transaction) -> Result<R>,
{
    let mut transaction = Transaction {
        session: db.client().start_session().await?,
    };
    let mut retry = Retry::within(Duration::from_secs(120));
    loop {
        transaction
            .session
            .start_transaction()
            .read_concern(mongodb::options::ReadConcern::snapshot())
            .write_concern(mongodb::options::WriteConcern::majority())
            .await?;
        match callback(&mut transaction).await {
            Ok(value) => {
                if commit(&mut transaction.session, &mut retry).await? {
                    return Ok(value);
                }
            }
            Err(error) => {
                let _ = transaction.session.abort_transaction().await;
                if !retryable(&error) || !retry.pause().await {
                    return Err(error);
                }
            }
        }
    }
}

// Explicit Send callback boundary for credential copy transactions. Owning
// each retry snapshot avoids higher-ranked async-closure lifetime inference
// leaking into callers that spawn credential resolution.
pub(crate) async fn run_send<R, C: Sync, F>(
    db: &Database,
    context: &C,
    mut callback: F,
) -> Result<R>
where
    R: Send,
    F: Send
        + for<'a> FnMut(
            &'a mut Transaction,
            &'a C,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<R>> + Send + 'a>>,
{
    let mut transaction = Transaction {
        session: db.client().start_session().await?,
    };
    let mut retry = Retry::within(Duration::from_secs(120));
    loop {
        transaction
            .session
            .start_transaction()
            .read_concern(mongodb::options::ReadConcern::snapshot())
            .write_concern(mongodb::options::WriteConcern::majority())
            .await?;
        match callback(&mut transaction, context).await {
            Ok(value) => {
                if commit(&mut transaction.session, &mut retry).await? {
                    return Ok(value);
                }
            }
            Err(error) => {
                let _ = transaction.session.abort_transaction().await;
                if !retryable(&error) || !retry.pause().await {
                    return Err(error);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_contended_transaction_keeps_trying_without_spinning() {
        let mut retry = Retry::within(Duration::from_secs(10));
        let started = Instant::now();
        let mut attempts = 0;
        while retry.pause().await {
            attempts += 1;
        }
        // The pause stays under a third of a second, so the limit is kept and
        // a waiter still notices soon that the row is free.
        assert!(started.elapsed() < Duration::from_millis(10_400));
        assert!((31..150).contains(&attempts), "{attempts}");
    }

    #[tokio::test]
    async fn many_writers_of_one_owner_all_commit() {
        use crate::services::{erasure_admission, transaction_service::run_db_only};
        let db = crate::test_utils::connect_transaction_test_database("contended_owner").await;
        let writes = (0..24).map(|_| {
            run_db_only(&db, &db, |tx, db| {
                Box::pin(async move {
                    erasure_admission::fence_in_session(db, "person", tx).await?;
                    // A real writer reads more while it holds the row.
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    Ok(())
                })
            })
        });
        for result in futures::future::join_all(writes).await {
            result.unwrap();
        }
        let fence = db
            .collection::<bson::Document>(erasure_admission::COLLECTION)
            .find_one(bson::doc! {"_id":"person"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fence.get_i64("revision").unwrap(), 24);
        db.drop().await.unwrap();
    }
}
