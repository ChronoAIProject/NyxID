//! Transactional identity invalidations. A missed acknowledgement is safe
//! to repeat because receivers deduplicate on the immutable event ID.
use crate::services::job_health::mongo::DbJob;
use std::{sync::Arc, time::Duration};

use bson::{Document, doc};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database, IndexModel,
    options::{IndexOptions, ReturnDocument},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{oauth_client_webhook_record as secrets, webhook_delivery_service as webhook};
use crate::{
    crypto::aes::EncryptionKeys,
    errors::{AppError, AppResult},
    models::oauth_client::{COLLECTION_NAME as CLIENTS, OauthClient},
};

pub(crate) const COLLECTION_NAME: &str = "identity_event_outbox";
const RETRY_HOURS: i64 = 24;
const LEASE_SECONDS: i64 = 60;

#[derive(Serialize)]
#[serde(tag = "event_type", content = "data")]
pub(crate) enum Event<'a> {
    #[serde(rename = "session.revoked")]
    SessionRevoked {
        user_id: &'a str,
        session_id: &'a str,
    },
    #[serde(rename = "user.tokens_revoked")]
    TokensRevoked { user_id: &'a str },
    #[serde(rename = "user.disabled")]
    Disabled { user_id: &'a str },
    #[serde(rename = "oauth_consent.revoked")]
    ConsentRevoked {
        user_id: &'a str,
        client_id: &'a str,
    },
    #[serde(rename = "agent_key.revoked")]
    KeyRevoked { user_id: &'a str, key_id: &'a str },
    #[serde(rename = "agent_key.rotated")]
    KeyRotated { user_id: &'a str, key_id: &'a str },
    #[serde(rename = "organization_member.removed")]
    MemberRemoved {
        organization_id: &'a str,
        user_id: &'a str,
    },
    #[serde(rename = "organization_member.role_changed")]
    RoleChanged {
        organization_id: &'a str,
        user_id: &'a str,
    },
    #[serde(rename = "organization.deleted")]
    OrganizationDeleted { organization_id: &'a str },
    #[serde(rename = "signing_keys.changed")]
    SigningKeysChanged {},
}

#[derive(Deserialize)]
struct Receiver {
    #[serde(rename = "_id")]
    id: String,
    identity_event_generation: String,
}

#[derive(Deserialize)]
struct Delivery {
    #[serde(rename = "_id")]
    id: String,
    client_id: String,
    generation: String,
    body: String,
    standing_service_id: Option<String>,
    claim: String,
    attempts: i64,
    created_at: bson::DateTime,
}

fn enabled() -> Document {
    doc! {"is_active":true, "identity_event_generation":{"$type":"string"}}
}

pub async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<Document>(CLIENTS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"is_active":1,"identity_event_generation":1,"_id":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(enabled())
                        .build(),
                )
                .build(),
        )
        .await?;
    let outbox = db.collection::<Document>(COLLECTION_NAME);
    for keys in [
        doc! {"failed":1,"due_at":1,"_id":1},
        doc! {"failed":1,"created_at":1},
        doc! {"user_id":1},
    ] {
        outbox
            .create_index(IndexModel::builder().keys(keys).build())
            .await?;
    }
    outbox
        .create_index(
            IndexModel::builder()
                .keys(doc! {"created_at":1})
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(48 * 3600))
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

async fn receiver(db: &Database, tx: &mut ClientSession, id: &str) -> AppResult<Option<Receiver>> {
    let mut filter = enabled();
    filter.insert("_id", id);
    Ok(db
        .collection::<Receiver>(CLIENTS)
        .find_one(filter)
        .projection(doc! {"_id":1,"identity_event_generation":1})
        .session(tx)
        .await?)
}

pub(crate) async fn receiver_active(
    db: &Database,
    tx: &mut ClientSession,
    id: &str,
) -> AppResult<bool> {
    Ok(receiver(db, tx, id).await?.is_some())
}

// Deliberately outside Event: this payload must never reach broadcast emitters.
pub(crate) async fn standing_changed(
    db: &Database,
    tx: &mut ClientSession,
    client: &str,
    service: &str,
    user: &str,
    revision: i64,
    restricted_since_revision: Option<i64>,
) -> AppResult<()> {
    let target = receiver(db, tx, client).await?.ok_or_else(invalid)?;
    let payload = serde_json::json!({"event_type":"billing.standing_changed","data":{
        "user_id":user,"service_id":service,"standing_revision":revision.to_string(),
        "restricted_since_revision":restricted_since_revision.map(|r|r.to_string())
    }});
    enqueue_to(db, tx, &[target], &[payload], Some(service)).await
}

async fn receivers(db: &Database, tx: &mut ClientSession) -> AppResult<Vec<Receiver>> {
    // A covered partial index is empty on installations without a receiver.
    // Never cache a negative result across registration transactions.
    Ok(db
        .collection::<Receiver>(CLIENTS)
        .find(enabled())
        .projection(doc! {"_id":1,"identity_event_generation":1})
        .session(&mut *tx)
        .await?
        .stream(tx)
        .try_collect()
        .await?)
}

pub(crate) async fn emit(db: &Database, tx: &mut ClientSession, event: Event<'_>) -> AppResult<()> {
    emit_many(db, tx, &[event]).await
}

pub(crate) async fn emit_many(
    db: &Database,
    tx: &mut ClientSession,
    events: &[Event<'_>],
) -> AppResult<()> {
    if events.is_empty() {
        return Ok(());
    }
    let targets = receivers(db, tx).await?;
    enqueue(db, tx, &targets, events).await
}

async fn enqueue(
    db: &Database,
    tx: &mut ClientSession,
    targets: &[Receiver],
    events: &[Event<'_>],
) -> AppResult<()> {
    enqueue_to(db, tx, targets, events, None).await
}

async fn enqueue_to<T: Serialize + Sync>(
    db: &Database,
    tx: &mut ClientSession,
    targets: &[Receiver],
    events: &[T],
    service: Option<&str>,
) -> AppResult<()> {
    if targets.is_empty() {
        return Ok(());
    }
    let now = Utc::now();
    let mut rows = Vec::new();
    for event in events {
        let mut payload = serde_json::to_value(event).map_err(|_| invalid())?;
        payload["occurred_at"] = serde_json::json!(now);
        for target in targets {
            let id = Uuid::new_v4().to_string();
            payload["event_id"] = serde_json::json!(id);
            let mut row = doc! {"_id":id, "client_id":&target.id, "generation":&target.identity_event_generation,
            "user_id":payload["data"]["user_id"].as_str(), "body":payload.to_string(),
            "created_at":bson::DateTime::from_chrono(now), "due_at":bson::DateTime::from_chrono(now),
            "attempts":0_i64, "failed":false};
            if let Some(service) = service {
                row.insert("standing_service_id", service);
            }
            rows.push(row);
            if rows.len() == 256 {
                db.collection::<Document>(COLLECTION_NAME)
                    .insert_many(std::mem::take(&mut rows))
                    .session(&mut *tx)
                    .await?;
            }
        }
    }
    if !rows.is_empty() {
        db.collection::<Document>(COLLECTION_NAME)
            .insert_many(rows)
            .session(tx)
            .await?;
    }
    Ok(())
}

fn invalid() -> AppError {
    AppError::Internal("Invalid identity event metadata".into())
}

// Client withdrawal and personal erasure can invalidate many independent
// grants. Read identifiers only, in pages, in the retiring transaction.
pub(crate) async fn revoke_consents(
    db: &Database,
    tx: &mut ClientSession,
    client_id: &str,
) -> AppResult<()> {
    let at = super::key_service::client_keys::cutoff(db, tx, client_id, None).await?;
    db.collection::<Document>(CLIENTS)
        .update_one(
            doc! {"_id":client_id},
            doc! {"$max":{"client_keys_revoked_at":at}},
        )
        .session(&mut *tx)
        .await?;
    let filter = doc! {"client_id":client_id};
    let targets = receivers(db, tx).await?;
    removed_rows(
        db,
        tx,
        &targets,
        crate::models::consent::COLLECTION_NAME,
        filter,
    )
    .await
}

// Acceptance is the authority change. Physical cleanup can take place
// later and must not need to reconstruct revocations from erased records.
pub(crate) async fn erasure(db: &Database, tx: &mut ClientSession, user_id: &str) -> AppResult<()> {
    // The deleting owner already fences every app key. Emit once at acceptance.
    let targets = receivers(db, tx).await?;
    removed_rows(
        db,
        tx,
        &targets,
        crate::models::consent::COLLECTION_NAME,
        doc! {"user_id":user_id},
    )
    .await?;
    removed_rows(
        db,
        tx,
        &targets,
        crate::models::api_key::COLLECTION_NAME,
        doc! {"user_id":user_id,"is_active":true},
    )
    .await
}

async fn removed_rows(
    db: &Database,
    tx: &mut ClientSession,
    targets: &[Receiver],
    collection: &str,
    filter: Document,
) -> AppResult<()> {
    if targets.is_empty() {
        return Ok(());
    }
    let mut cursor = db
        .collection::<Document>(collection)
        .find(filter)
        .projection(doc! {"user_id":1,"client_id":1})
        .batch_size(128)
        .session(&mut *tx)
        .await?;
    loop {
        let mut rows = Vec::new();
        while rows.len() < 128 {
            let Some(row) = cursor.next(&mut *tx).await.transpose()? else {
                break;
            };
            rows.push(row);
        }
        let events = rows
            .iter()
            .map(|row| {
                let user_id = row.get_str("user_id").map_err(|_| invalid())?;
                if collection == crate::models::api_key::COLLECTION_NAME {
                    Ok(Event::KeyRevoked {
                        user_id,
                        key_id: row.get_str("_id").map_err(|_| invalid())?,
                    })
                } else {
                    Ok(Event::ConsentRevoked {
                        user_id,
                        client_id: row.get_str("client_id").map_err(|_| invalid())?,
                    })
                }
            })
            .collect::<AppResult<Vec<_>>>()?;
        enqueue(db, tx, targets, &events).await?;
        if rows.len() < 128 {
            return Ok(());
        }
    }
}

pub(crate) fn fingerprint(mut keys: Vec<serde_json::Value>) -> String {
    use sha2::{Digest, Sha256};
    keys.sort_by_cached_key(|key| key.to_string());
    hex::encode(Sha256::digest(serde_json::Value::Array(keys).to_string()))
}

// Signing keys are configured at process startup, outside MongoDB. Observe
// each receiver's transition atomically with its notification. Repeated
// starts with the same public set are a no-op.
async fn observe_keys(db: &Database, fingerprint: &str) -> AppResult<()> {
    super::transaction_service::run_db_only(db, &(db, fingerprint), |tx, ctx| {
        Box::pin(async move {
            let (db, fingerprint) = *ctx;
            let mut filter = enabled();
            filter.insert("identity_event_jwks", doc! {"$ne":fingerprint});
            let clients = db.collection::<Receiver>(CLIENTS);
            let targets: Vec<Receiver> = clients
                .find(filter.clone())
                .projection(doc! {"_id":1,"identity_event_generation":1})
                .session(&mut *tx)
                .await?
                .stream(&mut *tx)
                .try_collect()
                .await?;
            if !targets.is_empty() {
                clients
                    .update_many(filter, doc! {"$set":{"identity_event_jwks":fingerprint}})
                    .session(&mut *tx)
                    .await?;
                enqueue(db, tx, &targets, &[Event::SigningKeysChanged {}]).await?;
            }
            Ok(())
        })
    })
    .await
}

async fn claim(db: &Database) -> AppResult<Option<Delivery>> {
    let now = Utc::now();
    Ok(db
        .collection::<Delivery>(COLLECTION_NAME)
        .find_one_and_update(
            doc! {"failed":false,"due_at":{"$lte":bson::DateTime::from_chrono(now)}},
            doc! {"$inc":{"attempts":1_i64},"$set":{"claim":Uuid::new_v4().to_string(),
            "due_at":bson::DateTime::from_chrono(now+chrono::Duration::seconds(LEASE_SECONDS))}},
        )
        .sort(doc! {"due_at":1,"_id":1})
        .return_document(ReturnDocument::After)
        .await?)
}

enum Outcome {
    LeaseLost,
    Delivered,
    Retry,
    Failed,
}

async fn send(db: &Database, keys: &EncryptionKeys, row: &Delivery) -> AppResult<Outcome> {
    if Utc::now() >= row.created_at.to_chrono() + chrono::Duration::hours(RETRY_HOURS) {
        return Ok(Outcome::Failed);
    }
    if let Some(service) = &row.standing_service_id
        && db
            .collection::<Document>(crate::models::sandbox_billing_settings::COLLECTION_NAME)
            .find_one(doc! {"_id":service,"standing_receiver_client_id":&row.client_id})
            .projection(doc! {"_id":1})
            .await?
            .is_none()
    {
        return Ok(Outcome::Failed);
    }
    let current = doc! {
        "_id": &row.client_id,
        "is_active": true,
        "identity_event_generation": &row.generation,
    };
    let Some(client) = db
        .collection::<OauthClient>(CLIENTS)
        .find_one(current)
        .await?
    else {
        return Ok(Outcome::Failed);
    };
    let (Some(url), Some(encrypted)) = (
        client.identity_event_url.as_deref(),
        client.identity_event_secret_encrypted.as_deref(),
    ) else {
        return Ok(Outcome::Failed);
    };
    let secret = secrets::open(keys, &client, secrets::IDENTITY, encrypted).await?;
    if secret.is_empty() {
        return Err(invalid());
    }
    let (target, http) = super::proxy_destination::http::signed_webhook(url)?;
    // Decryption and DNS may stall. Only start the HTTP request if this
    // worker still owns the lease with time for the entire attempt.
    let deadline = Utc::now() + chrono::Duration::seconds(5);
    let lease = doc! {
        "_id": &row.id, "claim": &row.claim,
        "due_at": {"$gt": bson::DateTime::from_chrono(deadline)}
    };
    if db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(lease)
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Ok(Outcome::LeaseLost);
    }
    let timestamp = Utc::now().timestamp().to_string();
    let signature =
        webhook::compute_timestamped_signature(&secret, &timestamp, row.body.as_bytes());
    let response = http
        .post(target)
        .timeout(Duration::from_secs(5))
        .header("Content-Type", "application/json")
        .header("X-NyxID-Delivery-Id", &row.id)
        .header("X-NyxID-Timestamp", timestamp)
        .header("X-NyxID-Signature", format!("sha256={signature}"))
        .body(row.body.clone())
        .send()
        .await;
    Ok(match response {
        Ok(response) if response.status().is_success() => Outcome::Delivered,
        _ => Outcome::Retry,
    })
}

async fn dispatch(db: &Database, keys: &EncryptionKeys, row: Delivery) -> AppResult<()> {
    let result = tokio::time::timeout(Duration::from_secs(20), send(db, keys, &row)).await;
    let exact = doc! {"_id":&row.id, "claim":&row.claim};
    let collection = db.collection::<Document>(COLLECTION_NAME);
    match result {
        Ok(Ok(Outcome::LeaseLost)) => {}
        Ok(Ok(Outcome::Delivered)) => {
            collection.delete_one(exact).await?;
        }
        Ok(Ok(Outcome::Failed)) => {
            collection
                .update_one(
                    exact,
                    doc! {"$set":{"failed":true},"$unset":{"claim":"","body":""}},
                )
                .await?;
        }
        _ => {
            let delay = chrono::Duration::seconds(1_i64 << row.attempts.clamp(1, 10));
            let due = (Utc::now() + delay)
                .min(row.created_at.to_chrono() + chrono::Duration::hours(RETRY_HOURS));
            collection
                .update_one(
                    exact,
                    doc! {"$set":{"due_at":bson::DateTime::from_chrono(due)},"$unset":{"claim":""}},
                )
                .await?;
        }
    }
    Ok(())
}

pub fn start(db: Database, keys: Arc<EncryptionKeys>, fingerprint: String) {
    let db = super::transaction_service::durable_database(&db);
    super::shutdown::process().spawn_recurring(DbJob::IdentityEvents, async move {
        let mut observed = false;
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        while let Some(_work) = super::shutdown::process().tick(&mut interval).await {
            if !observed {
                observed = observe_keys(&db, &fingerprint).await.is_ok();
                if !observed {
                    tracing::error!("Identity signing key observation failed");
                }
            }
            for _ in 0..50 {
                if super::shutdown::process().is_draining() {
                    break;
                }
                match claim(&db).await {
                    Ok(Some(row)) => {
                        if dispatch(&db, &keys, row).await.is_err() {
                            tracing::error!("Identity event settlement failed");
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        tracing::error!("Identity event claim failed");
                        break;
                    }
                }
            }
        }
    });
}

#[derive(Debug, Serialize)]
pub struct Diagnostics {
    pub oldest_pending_age_seconds: Option<i64>,
    pub failed: u64,
    pub failed_at_least: bool,
}

pub async fn diagnostics(db: &Database) -> AppResult<Diagnostics> {
    let rows = db.collection::<Document>(COLLECTION_NAME);
    let oldest = rows
        .find_one(doc! {"failed":false})
        .sort(doc! {"created_at":1})
        .projection(doc! {"_id":0,"created_at":1})
        .max_time(Duration::from_secs(2))
        .await?;
    const LIMIT: u64 = 1_000;
    let failed = rows
        .count_documents(doc! {"failed":true})
        .limit(LIMIT + 1)
        .max_time(Duration::from_secs(2))
        .await?;
    Ok(Diagnostics {
        oldest_pending_age_seconds: oldest
            .map(|row| {
                row.get_datetime("created_at")
                    .map(|at| (Utc::now() - at.to_chrono()).num_seconds().max(0))
                    .map_err(|_| invalid())
            })
            .transpose()?,
        failed: failed.min(LIMIT),
        failed_at_least: failed > LIMIT,
    })
}

#[cfg(test)]
mod tests;
