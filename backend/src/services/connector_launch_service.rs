use chrono::{Duration, Utc};
use mongodb::bson::{DateTime, Document, doc};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::aes::{EncryptionKeys, RecordContext};
use crate::crypto::record_field::historical::HistoricalAad;
use crate::crypto::token::{constant_time_eq, hash_token};
use crate::errors::{AppError, AppResult};
use crate::models::oauth_state::{COLLECTION_NAME, OAuthState, PendingOAuthCallback};

pub const CALLBACK_PATH: &str = "/api/v1/providers/callback";

pub fn cookie_name(state_id: &str) -> String {
    // Cookie names are fixed ASCII and per attempt, so simultaneous browser
    // launches cannot overwrite one another's proof.
    format!("nyx_connector_{}", &hash_token(state_id)[..24])
}

pub fn matching_proof(state: &OAuthState, cookie: Option<&str>) -> Option<String> {
    let (Some(expected), Some(cookie)) = (&state.launch_proof_hash, cookie) else {
        return None;
    };
    let actual = hash_token(cookie);
    constant_time_eq(expected.as_bytes(), actual.as_bytes()).then_some(actual)
}

fn available_state() -> Document {
    doc! {
        "consumed": {"$ne": true},
        "expires_at": {"$gt": DateTime::now()},
        "device_code_encrypted": null,
    }
}

fn unbound_state(id: &str) -> Document {
    let mut filter = available_state();
    filter.insert("_id", id);
    filter.insert("pending_callback", mongodb::bson::Bson::Null);
    filter
}

pub async fn claim_browser(
    db: &mongodb::Database,
    state: &OAuthState,
    proof_hash: &str,
) -> AppResult<OAuthState> {
    let mut filter = unbound_state(&state.id);
    filter.insert("launch_proof_hash", proof_hash);
    claim(db, filter).await
}

pub async fn stage(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    state: &OAuthState,
    code: &str,
) -> AppResult<String> {
    stage_outcome(db, keys, state, code, None).await
}

pub async fn stage_provider_error(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    state: &OAuthState,
    error: &str,
) -> AppResult<String> {
    // Retain only protocol error codes, never provider descriptions.
    if !matches!(
        error,
        "invalid_request"
            | "unauthorized_client"
            | "access_denied"
            | "unsupported_response_type"
            | "invalid_scope"
            | "server_error"
            | "temporarily_unavailable"
            | "provider_error"
            | "invalid_client"
            | "invalid_grant"
            | "unrecognized"
    ) {
        return Err(invalid_launch());
    }
    stage_outcome(db, keys, state, "provider-error", Some(error)).await
}

async fn stage_outcome(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    state: &OAuthState,
    code: &str,
    error: Option<&str>,
) -> AppResult<String> {
    if code.is_empty() || code.len() > 8192 {
        return Err(invalid_launch());
    }
    let continuation_id = Uuid::new_v4().to_string();
    let context_fields = [
        "pending_callback",
        &state.provider_config_id,
        &continuation_id,
    ];
    let context = RecordContext::new(COLLECTION_NAME, &state.id, &state.user_id, &context_fields)?;
    let (encrypted, context_version) = if keys.contextual_record_writes() {
        (keys.encrypt_record(code.as_bytes(), &context).await?, 3)
    } else {
        (
            HistoricalAad::connector_callback(
                &state.id,
                &state.user_id,
                &state.provider_config_id,
                &continuation_id,
            )
            .seal(keys, code.as_bytes())
            .await?,
            2,
        )
    };
    let pending = PendingOAuthCallback {
        id: continuation_id.clone(),
        encrypted_code: hex::encode(encrypted),
        context_version,
        provider_error: error.map(str::to_owned),
        expires_at: (Utc::now() + Duration::minutes(5)).min(state.expires_at),
    };
    let pending = mongodb::bson::to_document(&pending)
        .map_err(|_| AppError::Internal("Could not stage connector authorization".into()))?;
    let result = super::transaction_service::durable_database(db)
        .collection::<OAuthState>(COLLECTION_NAME)
        .update_one(
            unbound_state(&state.id),
            doc! {"$set": {"pending_callback": pending}},
        )
        .await?;
    if result.modified_count != 1 {
        return Err(invalid_launch());
    }
    Ok(continuation_id)
}

fn pending_filter(id: &str) -> AppResult<Document> {
    if id.len() != 36 || Uuid::parse_str(id).is_err() {
        return Err(invalid_launch());
    }
    let mut filter = available_state();
    filter.insert("pending_callback.id", id);
    filter.insert("pending_callback.expires_at", doc! {"$gt": DateTime::now()});
    Ok(filter)
}

fn continuation_filter(id: &str, user_id: &str) -> AppResult<Document> {
    let mut filter = pending_filter(id)?;
    filter.insert("user_id", user_id);
    Ok(filter)
}

/// Locate a browser-bound continuation without granting execution authority.
pub async fn pending(db: &mongodb::Database, id: &str) -> AppResult<OAuthState> {
    db.collection::<OAuthState>(COLLECTION_NAME)
        .find_one(pending_filter(id)?)
        .await?
        .ok_or_else(invalid_launch)
}

pub async fn confirm_by_launch_proof(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    id: &str,
    proof_hash: &str,
) -> AppResult<(OAuthState, Zeroizing<String>)> {
    let mut filter = pending_filter(id)?;
    filter.insert("launch_proof_hash", proof_hash);
    decrypt_pending(keys, claim(db, filter).await?).await
}

pub async fn preview(db: &mongodb::Database, id: &str, user_id: &str) -> AppResult<OAuthState> {
    db.collection::<OAuthState>(COLLECTION_NAME)
        .find_one(continuation_filter(id, user_id)?)
        .await?
        .ok_or_else(invalid_launch)
}

pub async fn confirm(
    db: &mongodb::Database,
    keys: &EncryptionKeys,
    id: &str,
    user_id: &str,
) -> AppResult<(OAuthState, Zeroizing<String>)> {
    let state = claim(db, continuation_filter(id, user_id)?).await?;
    decrypt_pending(keys, state).await
}

async fn decrypt_pending(
    keys: &EncryptionKeys,
    state: OAuthState,
) -> AppResult<(OAuthState, Zeroizing<String>)> {
    let pending = state.pending_callback.as_ref().ok_or_else(invalid_launch)?;
    let context_fields = ["pending_callback", &state.provider_config_id, &pending.id];
    let context = RecordContext::new(COLLECTION_NAME, &state.id, &state.user_id, &context_fields)?;
    let encrypted = hex::decode(&pending.encrypted_code).map_err(|_| invalid_launch())?;
    let plaintext = match pending.context_version {
        3 => keys.decrypt_record(&encrypted, &context).await?,
        2 if keys.allow_legacy_record_reads() => {
            HistoricalAad::connector_callback(
                &state.id,
                &state.user_id,
                &state.provider_config_id,
                &pending.id,
            )
            .open(keys, &encrypted)
            .await?
        }
        _ => return Err(invalid_launch()),
    };
    let code = std::str::from_utf8(&plaintext).map_err(|_| invalid_launch())?;
    Ok((state, Zeroizing::new(code.to_owned())))
}

async fn claim(db: &mongodb::Database, filter: Document) -> AppResult<OAuthState> {
    super::transaction_service::durable_database(db)
        .collection::<OAuthState>(COLLECTION_NAME)
        .find_one_and_update(
            filter,
            doc! {"$set": {"consumed": true}, "$unset": {"pending_callback": ""}},
        )
        .await?
        .ok_or_else(invalid_launch)
}

fn invalid_launch() -> AppError {
    AppError::NotFound(
        "This connection request has expired or is unavailable to your account.".into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oauth_state(user_id: &str, launch: Option<&str>) -> OAuthState {
        let mut state = mongodb::bson::from_document::<OAuthState>(doc! {
            "_id": Uuid::new_v4().to_string(),
            "user_id": user_id,
            "provider_config_id": Uuid::new_v4().to_string(),
            "expires_at": DateTime::from_chrono(Utc::now() + Duration::minutes(10)),
            "created_at": DateTime::now(),
        })
        .unwrap();
        state.launch_proof_hash = launch.map(hash_token);
        state
    }

    #[tokio::test]
    async fn connector_launch_claim_requires_matching_proof_and_one_winner() {
        let db =
            crate::test_utils::connect_transaction_test_database("connector_launch_cookie").await;
        let user_id = Uuid::new_v4().to_string();
        let state = oauth_state(&user_id, Some("browser-proof"));
        db.collection::<OAuthState>(COLLECTION_NAME)
            .insert_one(&state)
            .await
            .unwrap();
        assert!(matching_proof(&state, None).is_none());
        assert!(matching_proof(&state, Some("different-proof")).is_none());
        assert!(
            claim_browser(&db, &state, &hash_token("different-proof"))
                .await
                .is_err()
        );
        let proof = matching_proof(&state, Some("browser-proof")).unwrap();
        let (first, second) = tokio::join!(
            claim_browser(&db, &state, &proof),
            claim_browser(&db, &state, &proof),
        );
        assert_ne!(first.is_ok(), second.is_ok());
    }

    #[tokio::test]
    async fn connector_launch_staged_proof_is_atomic_and_owner_confirmation_stays_available() {
        let db =
            crate::test_utils::connect_transaction_test_database("connector_staged_proof").await;
        let app = crate::test_utils::test_app_state(db.clone());
        let user = Uuid::new_v4().to_string();
        let oauth = oauth_state(&user, Some("browser-proof"));
        db.collection::<OAuthState>(COLLECTION_NAME)
            .insert_one(&oauth)
            .await
            .unwrap();
        let id = stage(&db, &app.encryption_keys, &oauth, "provider-code")
            .await
            .unwrap();
        assert!(
            confirm_by_launch_proof(&db, &app.encryption_keys, &id, &hash_token("wrong"))
                .await
                .is_err()
        );
        let proof = hash_token("browser-proof");
        let (first, second) = tokio::join!(
            confirm_by_launch_proof(&db, &app.encryption_keys, &id, &proof),
            confirm_by_launch_proof(&db, &app.encryption_keys, &id, &proof),
        );
        assert_ne!(first.is_ok(), second.is_ok());
        assert_eq!(first.or(second).unwrap().1.as_str(), "provider-code");
        assert!(
            confirm(&db, &app.encryption_keys, &id, &user)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn connector_launch_encryption_supports_both_writer_modes_and_rejects_identity_swaps() {
        let db = crate::test_utils::connect_transaction_test_database("connector_encryption_modes")
            .await;
        for contextual in [false, true] {
            let mut keys = crate::test_utils::test_encryption_keys();
            keys.set_contextual_record_writes(contextual);
            let source = oauth_state(&Uuid::new_v4().to_string(), Some("proof"));
            db.collection::<OAuthState>(COLLECTION_NAME)
                .insert_one(&source)
                .await
                .unwrap();
            let id = stage(&db, &keys, &source, "provider-code").await.unwrap();
            let saved = pending(&db, &id).await.unwrap();
            assert_eq!(
                saved.pending_callback.as_ref().unwrap().context_version,
                if contextual { 3 } else { 2 }
            );
            assert_eq!(
                decrypt_pending(&keys, saved.clone())
                    .await
                    .unwrap()
                    .1
                    .as_str(),
                "provider-code"
            );
            for field in ["id", "user", "provider", "pending"] {
                let mut swapped = saved.clone();
                let other = Uuid::new_v4().to_string();
                match field {
                    "id" => swapped.id = other,
                    "user" => swapped.user_id = other,
                    "provider" => swapped.provider_config_id = other,
                    _ => swapped.pending_callback.as_mut().unwrap().id = other,
                }
                assert!(decrypt_pending(&keys, swapped).await.is_err(), "{field}");
            }
            let mut unmarked = mongodb::bson::to_document(&saved).unwrap();
            unmarked
                .get_document_mut("pending_callback")
                .unwrap()
                .remove("context_version");
            let unmarked = mongodb::bson::from_document(unmarked).unwrap();
            assert_eq!(decrypt_pending(&keys, unmarked).await.is_ok(), contextual);
            keys.set_allow_legacy_record_reads(false);
            assert_eq!(decrypt_pending(&keys, saved).await.is_ok(), contextual);
        }
    }

    #[tokio::test]
    async fn connector_launch_legacy_continuation_is_encrypted_owner_bound_and_one_time() {
        let db =
            crate::test_utils::connect_transaction_test_database("connector_launch_legacy").await;
        let app = crate::test_utils::test_app_state(db.clone());
        let user_id = Uuid::new_v4().to_string();
        let other_id = Uuid::new_v4().to_string();
        let state = oauth_state(&user_id, None);
        let rows = db.collection::<OAuthState>(COLLECTION_NAME);
        rows.insert_one(&state).await.unwrap();
        assert!(matching_proof(&state, Some("old-browser")).is_none());
        let (first, second) = tokio::join!(
            stage(&db, &app.encryption_keys, &state, "provider-code"),
            stage(&db, &app.encryption_keys, &state, "provider-code"),
        );
        assert_ne!(first.is_ok(), second.is_ok());
        let id = first.or(second).unwrap();
        let staged = preview(&db, &id, &user_id).await.unwrap();
        assert!(!staged.consumed);
        assert_ne!(
            staged.pending_callback.unwrap().encrypted_code,
            "provider-code"
        );
        assert!(preview(&db, &id, &other_id).await.is_err());
        assert!(
            confirm(&db, &app.encryption_keys, &id, &other_id)
                .await
                .is_err()
        );
        assert_eq!(
            confirm(&db, &app.encryption_keys, &id, &user_id)
                .await
                .unwrap()
                .1
                .as_str(),
            "provider-code"
        );
        assert!(
            confirm(&db, &app.encryption_keys, &id, &user_id)
                .await
                .is_err()
        );
        let saved = rows
            .find_one(doc! {"_id": &state.id})
            .await
            .unwrap()
            .unwrap();
        assert!(saved.consumed && saved.pending_callback.is_none());

        let mut expired = oauth_state(&user_id, None);
        expired.expires_at = Utc::now() - Duration::minutes(1);
        rows.insert_one(&expired).await.unwrap();
        assert!(
            stage(&db, &app.encryption_keys, &expired, "provider-code")
                .await
                .is_err()
        );
    }
}
