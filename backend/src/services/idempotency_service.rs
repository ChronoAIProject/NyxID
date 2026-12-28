//! Only claim admission is retryable. No application or provider work in the
//! transaction. A crash before recording the result leaves the claim closed.
use super::{erasure_admission, org_membership_authority, transaction_service};
use crate::{
    crypto::hmac_keys::HmacKeyInit,
    errors::{AppError, AppResult, CreationConflict},
    models::api_creation_receipt::{ApiCreationReceipt, COLLECTION_NAME},
    mw::auth::AuthUser,
};
use bson::doc;
use hmac::{Hmac, Mac};
use mongodb::{Database, IndexModel, options::IndexOptions};
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

pub(crate) const SPECIALIST: &str = "assistant/nyxagent/agents";

pub(crate) const WINDOW_SECONDS: i64 = 24 * 60 * 60;

pub(crate) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<ApiCreationReceipt>(COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id":1,"actor_user_id":1,"scope":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"actor_user_id":1,"_id":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        ])
        .await?;
    Ok(())
}

pub(crate) struct Attempt {
    request_key: [u8; 32],
    fingerprint: String,
}

impl Attempt {
    pub(crate) fn new<T: serde::Serialize>(
        key: &[u8],
        body: &T,
        signing_key: &[u8],
    ) -> AppResult<Self> {
        if key.is_empty() || key.len() > 128 || !key.iter().all(|byte| byte.is_ascii_graphic()) {
            return Err(AppError::ValidationError("Invalid Idempotency-Key".into()));
        }
        let invalid = |_| AppError::ValidationError("Invalid creation request".into());
        // Compare the deserialized operation, including defaults. Sort nested
        // arbitrary JSON values (for example, exact parameter constraints).
        let mut normalized = serde_json::to_value(body).map_err(invalid)?;
        normalized.sort_all_objects();
        let body = zeroize::Zeroizing::new(serde_json::to_vec(&normalized).map_err(invalid)?);
        // Key the body digest because these requests can contain low-entropy
        // credentials. Key rotation must fail closed on a fingerprint mismatch,
        // so the separate lookup identity is independent of the signing key.
        let mut mac =
            Hmac::<Sha256>::new_from_slice(signing_key).expect("HMAC accepts any key length");
        mac.update(b"nyxid:api-create:body:v1\0");
        mac.update(key);
        mac.update(&[0]);
        mac.update(&body);
        Ok(Self {
            request_key: Sha256::digest(key).into(),
            fingerprint: hex::encode(mac.finalize().into_bytes()),
        })
    }
}

pub(crate) struct Claim {
    db: Database,
    id: String,
}

/// Call only after the operation's own actor, scope and owner checks.
pub(crate) async fn begin(
    db: &Database,
    operation: &str,
    auth: &AuthUser,
    owner: &str,
    attempt: Option<Attempt>,
) -> AppResult<Option<Claim>> {
    let Some(attempt) = attempt else {
        return Ok(None);
    };
    let db = transaction_service::durable_database(db);
    // Refreshing an access token must not change retry identity.
    let scope = serde_json::to_vec(&(
        operation,
        &auth.oauth_client_id,
        &auth.acting_client_id,
        &auth.api_key_id,
        attempt.request_key,
    ))
    .expect("strings and bytes serialize");
    let row = ApiCreationReceipt {
        id: Uuid::new_v4().to_string(),
        user_id: owner.into(),
        actor_user_id: auth.user_id.to_string(),
        scope: hex::encode(Sha256::digest(scope)),
        fingerprint: attempt.fingerprint,
        resource_id: None,
        secret_unavailable: false,
        expires_at: bson::DateTime::from_chrono(
            chrono::Utc::now() + chrono::Duration::seconds(WINDOW_SECONDS),
        ),
    };
    // All contenders write the same erasure fence before reading the receipt.
    // The unique scope index additionally protects against concurrent inserts.
    let specialist = operation == SPECIALIST;
    transaction_service::run_db_only(&db, &(db.clone(), row), move |session, (db, row)| {
        Box::pin(async move {
            erasure_admission::fence_in_session(db, &row.actor_user_id, session).await?;
            if row.user_id != row.actor_user_id {
                erasure_admission::fence_in_session(db, &row.user_id, session).await?;
                if specialist {
                    // Specialist creation is also available to active Members.
                    use super::org_agent_service::{MemberFence, eligible_membership};
                    eligible_membership(
                        db,
                        session,
                        &row.actor_user_id,
                        &row.user_id,
                        MemberFence::MemberAndOrg,
                    )
                    .await?;
                } else if !org_membership_authority::fence_owner_write_in_session(
                    db,
                    session,
                    &row.actor_user_id,
                    &row.user_id,
                )
                .await?
                {
                    return Err(AppError::OrgRoleInsufficient(
                        "Organization write access required".into(),
                    ));
                }
            }
            let rows = db.collection::<ApiCreationReceipt>(COLLECTION_NAME);
            let scope = doc! {
                "user_id": &row.user_id,
                "actor_user_id": &row.actor_user_id,
                "scope": &row.scope,
            };
            if let Some(existing) = rows.find_one(scope).session(&mut *session).await? {
                let reason = if existing.fingerprint != row.fingerprint {
                    CreationConflict::Mismatch
                } else if let Some(resource_id) = existing.resource_id {
                    CreationConflict::Completed {
                        resource_id,
                        secret_unavailable: existing.secret_unavailable,
                    }
                } else {
                    CreationConflict::Unsettled
                };
                return Err(AppError::CreationConflict(reason));
            }
            rows.insert_one(row).session(session).await?;
            Ok(Some(Claim {
                db: db.clone(),
                id: row.id.clone(),
            }))
        })
    })
    .await
}

impl Claim {
    /// Never replace a successful response (possibly the only copy of a
    /// secret) with a storage error. A lost completion cannot admit a retry.
    pub(crate) async fn complete(self, resource_id: &str, secret_unavailable: bool) {
        let result = self
            .db
            .collection::<ApiCreationReceipt>(COLLECTION_NAME)
            .update_one(
                doc! {"_id":self.id,"resource_id":null},
                doc! {"$set":{"resource_id":resource_id,"secret_unavailable":secret_unavailable}},
            )
            .await;
        if !matches!(result, Ok(update) if update.matched_count == 1) {
            tracing::warn!("Could not confirm the creation receipt");
        }
    }
}
