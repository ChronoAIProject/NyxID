//! Durable admission for MCP sessions and their per-owner slots.
use std::time::Duration;

use chrono::Utc;
use mongodb::bson::{self, doc};
use mongodb::error::{Error, ErrorKind, WriteFailure};
use rand::{Rng, seq::IteratorRandom};
use tokio::time::Instant;

use crate::errors::AppError;
use crate::models::{
    mcp_notification::{COLLECTION_NAME as MCP_NOTIFICATION_COLLECTION, McpSessionNotification},
    mcp_session::{
        MAX_PER_USER_SESSIONS, MCP_SESSION_COLLECTION, MCP_SESSION_MAX_IDLE_SECS,
        MCP_SESSION_SLOT_COLLECTION, McpSessionRecord, McpSessionSlot, McpSessionStore,
        SESSION_RECLAIM_IDLE_SECS,
    },
};

use super::{
    api_key_mutation_service::{abort_transaction, transaction_result},
    erasure_admission::{OwnerFenceCreationRace, fence_in_session},
    mcp_session_storage::{self as storage, ConcurrentMcpClaim},
};

const SESSION_CREATE_ATTEMPTS: usize = 12;
const SESSION_RETRY_BUDGET: Duration = Duration::from_millis(600);

fn is_claim_race(error: &Error) -> bool {
    error.get_custom::<OwnerFenceCreationRace>().is_some()
        || error.get_custom::<ConcurrentMcpClaim>().is_some()
}

fn is_write_conflict(error: &Error) -> bool {
    match error.kind.as_ref() {
        ErrorKind::Command(command) => command.code == 112,
        ErrorKind::Write(WriteFailure::WriteError(write)) => write.code == 112,
        _ => false,
    }
}

impl McpSessionStore {
    pub async fn create(&self, user_id: &str) -> Result<Option<String>, mongodb::error::Error> {
        self.create_with_proxy_access(user_id, false, false).await
    }

    pub async fn create_with_proxy_access(
        &self,
        user_id: &str,
        proxy_authorized: bool,
        session_fallback_allowed: bool,
    ) -> Result<Option<String>, mongodb::error::Error> {
        self.create_with_parent_session(user_id, proxy_authorized, session_fallback_allowed, None)
            .await
    }

    pub async fn create_with_parent_session(
        &self,
        user_id: &str,
        proxy_authorized: bool,
        session_fallback_allowed: bool,
        parent_session_id: Option<&str>,
    ) -> Result<Option<String>, mongodb::error::Error> {
        if self.db.is_none() {
            return Ok(self.create_in_memory(
                user_id,
                proxy_authorized,
                session_fallback_allowed,
                parent_session_id,
            ));
        }

        // Serialize local attempts on the same owner fence. Bound queueing and
        // backoff together, but never cancel an in-flight commit.
        let deadline = Instant::now() + SESSION_RETRY_BUDGET;
        let lock = self.admission_lock(user_id);
        for attempt in 0..SESSION_CREATE_ATTEMPTS {
            let guard = tokio::time::timeout_at(deadline, lock.lock())
                .await
                .map_err(|_| abort_transaction(AppError::ServiceConcurrencyLimited))?;
            let result = self
                .create_durable_session(
                    user_id,
                    proxy_authorized,
                    session_fallback_allowed,
                    parent_session_id,
                )
                .await;
            drop(guard);
            match result {
                // Retrying an indeterminate commit could create a second session.
                Err(error)
                    if !error.contains_label("UnknownTransactionCommitResult")
                        && (error.contains_label("TransientTransactionError")
                            || is_claim_race(&error)) =>
                {
                    let ceiling = 4_u64 << attempt.min(4);
                    let delay = Duration::from_millis(rand::thread_rng().gen_range(0..=ceiling));
                    if attempt + 1 == SESSION_CREATE_ATTEMPTS || Instant::now() + delay >= deadline
                    {
                        return Err(if is_claim_race(&error) || is_write_conflict(&error) {
                            abort_transaction(AppError::ServiceConcurrencyLimited)
                        } else {
                            error
                        });
                    }
                    tokio::time::sleep(delay).await;
                }
                result => return result,
            }
        }
        unreachable!("the final attempt returns its result")
    }

    async fn create_durable_session(
        &self,
        user_id: &str,
        proxy_authorized: bool,
        session_fallback_allowed: bool,
        parent_session_id: Option<&str>,
    ) -> Result<Option<String>, mongodb::error::Error> {
        let db = self.db.as_ref().expect("durable session store");

        let now = Utc::now();
        let mut transaction = db.client().start_session().await?;
        transaction.start_transaction().await?;
        // Pick a candidate from one snapshot. The conditional upsert remains
        // authoritative if another replica claims the slot concurrently.
        let occupied = storage::occupied_slots(
            db,
            &mut transaction,
            user_id,
            bson::DateTime::from_chrono(now),
        )
        .await?;
        let slot = (0..MAX_PER_USER_SESSIONS as i32)
            .filter(|n| !occupied.contains(n))
            .choose(&mut rand::thread_rng());
        let Some(slot) = slot else {
            transaction.abort_transaction().await?;
            return self
                .replace_oldest_idle_session(
                    user_id,
                    proxy_authorized,
                    session_fallback_allowed,
                    parent_session_id,
                )
                .await;
        };
        let expires_at = now + chrono::Duration::seconds(MCP_SESSION_MAX_IDLE_SECS as i64);
        let session_id = uuid::Uuid::new_v4().to_string();
        let slot_id = format!("{user_id}:{slot}");
        let storage_id = storage::issuance_key(db, &mut transaction, &session_id).await?;
        let record = McpSessionRecord {
            id: storage_id.clone(),
            user_id: user_id.to_string(),
            client_info: None,
            activated_service_ids: Vec::new(),
            proxy_authorized,
            session_fallback_allowed,
            parent_session_id: parent_session_id.map(str::to_owned),
            notification_sequence: 0,
            created_at: now,
            absolute_expires_at: None,
            last_active_at: now,
            expires_at,
        };
        if let Err(error) = db
            .collection::<McpSessionSlot>(MCP_SESSION_SLOT_COLLECTION)
            .update_one(
                doc! {
                    "_id": &slot_id,
                    "$or": [
                        { "expires_at": { "$lte": bson::DateTime::from_chrono(now) } },
                        { "session_id": &storage_id },
                    ],
                },
                doc! { "$set": {
                    "user_id": user_id,
                    "session_id": &storage_id,
                    "slot": slot,
                    "expires_at": bson::DateTime::from_chrono(expires_at),
                }},
            )
            .upsert(true)
            .session(&mut transaction)
            .await
        {
            let _ = transaction.abort_transaction().await;
            return Err(storage::claim_error(error));
        }
        if storage_id == session_id {
            storage::fence_activation(db, &mut transaction).await?;
        }
        if let Err(error) =
            transaction_result(fence_in_session(db, user_id, &mut transaction).await)
        {
            let _ = transaction.abort_transaction().await;
            return Err(error);
        }
        if let Err(error) = db
            .collection::<McpSessionRecord>(MCP_SESSION_COLLECTION)
            .insert_one(&record)
            .session(&mut transaction)
            .await
        {
            let _ = transaction.abort_transaction().await;
            return Err(error);
        }
        transaction.commit_transaction().await?;
        self.hydrate(record);
        Ok(Some(session_id))
    }

    /// At capacity, replace one idle session atomically with its admission slot.
    /// Touches update the same record in a transaction, so concurrent activity
    /// conflicts with reclamation instead of reviving an evicted session.
    async fn replace_oldest_idle_session(
        &self,
        user_id: &str,
        proxy_authorized: bool,
        session_fallback_allowed: bool,
        parent_session_id: Option<&str>,
    ) -> Result<Option<String>, mongodb::error::Error> {
        let db = self.db.as_ref().expect("durable session store");
        let now = Utc::now();
        let cutoff = now - chrono::Duration::seconds(SESSION_RECLAIM_IDLE_SECS);
        let mut transaction = db.client().start_session().await?;
        transaction.start_transaction().await?;
        if let Err(error) =
            transaction_result(fence_in_session(db, user_id, &mut transaction).await)
        {
            let _ = transaction.abort_transaction().await;
            return Err(error);
        }
        let old = db
            .collection::<McpSessionRecord>(MCP_SESSION_COLLECTION)
            .find_one_and_delete(doc! {
                "user_id": user_id,
                "last_active_at": { "$lte": bson::DateTime::from_chrono(cutoff) },
                "expires_at": { "$gt": bson::DateTime::from_chrono(now) },
            })
            .sort(doc! { "last_active_at": 1, "_id": 1 })
            .session(&mut transaction)
            .await?;
        let Some(old) = old else {
            transaction.abort_transaction().await?;
            return Ok(None);
        };
        let id = uuid::Uuid::new_v4().to_string();
        let storage_id =
            super::mcp_session_storage::issuance_key(db, &mut transaction, &id).await?;
        if storage_id == id {
            super::mcp_session_storage::fence_activation(db, &mut transaction).await?;
        }
        let expires_at = now + chrono::Duration::seconds(MCP_SESSION_MAX_IDLE_SECS as i64);
        let slot = db
            .collection::<McpSessionSlot>(MCP_SESSION_SLOT_COLLECTION)
            .update_one(
                doc! { "user_id": user_id, "session_id": &old.id },
                doc! { "$set": {
                    "session_id": &storage_id,
                    "expires_at": bson::DateTime::from_chrono(expires_at),
                }},
            )
            .session(&mut transaction)
            .await?;
        if slot.matched_count != 1 {
            transaction.abort_transaction().await?;
            return Ok(None);
        }
        let record = McpSessionRecord {
            id: storage_id,
            user_id: user_id.to_string(),
            client_info: None,
            activated_service_ids: Vec::new(),
            proxy_authorized,
            session_fallback_allowed,
            parent_session_id: parent_session_id.map(str::to_owned),
            notification_sequence: 0,
            created_at: now,
            absolute_expires_at: None,
            last_active_at: now,
            expires_at,
        };
        db.collection::<McpSessionRecord>(MCP_SESSION_COLLECTION)
            .insert_one(&record)
            .session(&mut transaction)
            .await?;
        db.collection::<McpSessionNotification>(MCP_NOTIFICATION_COLLECTION)
            .delete_many(doc! { "session_id": &old.id })
            .session(&mut transaction)
            .await?;
        transaction.commit_transaction().await?;
        self.evict(&old.id);
        self.hydrate(record);
        Ok(Some(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A slow database can exhaust a creator's wait budget, which callers see
    // as a retryable 429. Retry only that outcome, as a client would.
    async fn create_retrying(store: &McpSessionStore, owner: &str) -> Option<String> {
        for _ in 0..100 {
            match store.create(owner).await {
                Ok(id) => return id,
                Err(error) => {
                    match crate::services::api_key_mutation_service::map_transaction_error(error) {
                        AppError::ServiceConcurrencyLimited => {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        other => panic!("unexpected session admission error: {other}"),
                    }
                }
            }
        }
        panic!("session admission kept exhausting its wait budget");
    }

    #[tokio::test]
    async fn concurrent_session_admission_fills_each_slot_once() {
        use crate::test_utils::connect_transaction_test_database;
        use futures::{TryStreamExt, future::join_all};
        use std::collections::HashSet;

        let db = connect_transaction_test_database("mcp_concurrent_admission").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let stores = [
            McpSessionStore::with_db(db.clone()),
            McpSessionStore::with_db(db.clone()),
        ];
        let results = join_all(
            (0..MAX_PER_USER_SESSIONS).map(|i| create_retrying(&stores[i % stores.len()], &owner)),
        )
        .await;
        let ids: HashSet<_> = results
            .into_iter()
            .map(|result| result.expect("available slot"))
            .collect();
        assert_eq!(ids.len(), MAX_PER_USER_SESSIONS);
        assert_eq!(stores[0].create(&owner).await.unwrap(), None);

        let sessions: HashSet<_> = db
            .collection::<McpSessionRecord>(MCP_SESSION_COLLECTION)
            .find(doc! {"user_id": &owner})
            .await
            .unwrap()
            .map_ok(|session| session.id)
            .try_collect()
            .await
            .unwrap();
        let slots: HashSet<_> = db
            .collection::<McpSessionSlot>(MCP_SESSION_SLOT_COLLECTION)
            .find(doc! {"user_id": &owner})
            .await
            .unwrap()
            .map_ok(|slot| slot.session_id)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(sessions, ids);
        assert_eq!(slots, ids);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn durable_admission_refuses_account_erasure_without_creating_or_replacing_a_session() {
        use crate::errors::AppError;
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::services::{api_key_mutation_service, personal_erasure_service};
        use crate::test_utils::{connect_transaction_test_database, test_user};

        let db = connect_transaction_test_database("mcp_erasure_admission").await;
        personal_erasure_service::ensure_indexes(&db).await.unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&owner, UserType::Person),
                test_user(&other, UserType::Person),
            ])
            .await
            .unwrap();
        let store = McpSessionStore::with_db(db.clone());
        let existing = store.create(&owner).await.unwrap().expect("active owner");
        let sessions = db.collection::<bson::Document>(MCP_SESSION_COLLECTION);
        sessions
            .update_one(
                doc! {"_id": &existing},
                doc! {"$set": {"last_active_at": bson::DateTime::from_chrono(Utc::now() - chrono::Duration::hours(2))}},
            )
            .await
            .unwrap();
        let slots = db.collection::<bson::Document>(MCP_SESSION_SLOT_COLLECTION);
        let owner_filter = doc! {"user_id": &owner};
        let session_before = sessions.find_one(owner_filter.clone()).await.unwrap();
        let slot_before = slots.find_one(owner_filter.clone()).await.unwrap();
        personal_erasure_service::accept(&db, &owner, &owner, None)
            .await
            .unwrap();

        let replica = McpSessionStore::with_db(db.clone());
        let new_session = replica.create(&owner).await.unwrap_err();
        let replacement = replica
            .replace_oldest_idle_session(&owner, true, false, None)
            .await
            .unwrap_err();
        for error in [new_session, replacement] {
            assert!(matches!(
                api_key_mutation_service::map_transaction_error(error),
                AppError::Conflict(_)
            ));
        }
        assert_eq!(
            sessions
                .count_documents(owner_filter.clone())
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            slots.count_documents(owner_filter.clone()).await.unwrap(),
            1
        );
        assert_eq!(
            sessions.find_one(owner_filter.clone()).await.unwrap(),
            session_before
        );
        assert_eq!(slots.find_one(owner_filter).await.unwrap(), slot_before);
        assert!(replica.create(&other).await.unwrap().is_some());
    }
}
