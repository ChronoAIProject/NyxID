use super::*;
use crate::models::api_key_credential::CredentialRevokedReason;
use crate::services::{
    api_key_credential_service as credentials, api_key_mutation_service as mutations,
    auth_agent_key_login_service as agent,
};
use futures::TryStreamExt;

async fn pending_request(
    db: &Database,
    hmac_key: &[u8],
    code: &str,
) -> AppResult<(Collection<AuthDeviceCode>, AuthDeviceCode)> {
    let normalized = normalize_user_code(code)?;
    let user_code_hmac = hmac_hex(hmac_key, normalized.as_bytes());
    let (collection, row) = find_by_user_code(db, &user_code_hmac).await?;
    if !row.supports_grant_choice {
        return Err(AppError::ValidationError("This legacy request supports account login only. Start a new login with an updated CLI.".into()));
    }
    if row.status != AuthDeviceCodeStatus::Pending {
        return Err(non_pending_approve_error(row.status));
    }
    if row.expires_at <= Utc::now() {
        return Err(AppError::AuthDeviceCodeExpired);
    }
    Ok((collection, row))
}

pub async fn options(
    db: &Database,
    hmac_key: &[u8],
    actor: &str,
    code: &str,
) -> AppResult<agent::LoginOptions> {
    pending_request(db, hmac_key, code).await?;
    agent::options_for_actor(db, actor).await
}

#[allow(clippy::too_many_arguments)]
pub async fn approve_with_agent_key(
    db: &Database,
    encryption: &EncryptionKeys,
    hmac_key: &[u8],
    input: ApproveInput,
    mut selection: agent::Selection,
    credential_expires_at: Option<DateTime<Utc>>,
    authority: crate::services::session_authority::DerivedMfaAuthority,
) -> AppResult<()> {
    let mfa_policy_revision = app_policy::authorize(db, &input.user_id, authority).await?;
    let mfa_assured = authority.verified;
    let (collection, row) = pending_request(db, hmac_key, &input.user_code).await?;
    let created_at = Utc::now();
    let credential_expires_at = Some(
        agent::prepare_issuance(
            db,
            &input.user_id,
            &mut selection,
            credential_expires_at,
            created_at,
        )
        .await?,
    );
    let key_id = match &selection {
        agent::Selection::Existing { api_key_id, .. } => {
            agent::eligible_key(db, &input.user_id, api_key_id)
                .await?
                .id
        }
        agent::Selection::New(_) => Uuid::new_v4().to_string(),
    };
    let created = matches!(selection, agent::Selection::New(_));
    let credential_id = Uuid::new_v4().to_string();
    let secret = credentials::generate_secret();
    let encrypted = record::seal(
        encryption,
        collection.name(),
        &row.id,
        &input.user_id,
        &record::grant_path(&key_id, &credential_id),
        secret.as_bytes(),
    )
    .await?;
    let contextual = encryption.contextual_record_writes();
    let context = InitiateInput {
        client_label: row.client_label.clone(),
        client_user_agent: row.client_user_agent.clone(),
        ..Default::default()
    };
    let mut transaction = db.client().start_session().await?;
    let policy_used = mfa_policy_revision.is_some();
    let policy_default = mfa_policy_revision.as_deref() == Some(app_policy::DEFAULT_REVISION);
    {
        let db_owned = db.clone();
        let hmac_owned = Zeroizing::new(hmac_key.to_vec());
        let input = input.clone();
        let row = row.clone();
        let key_id = key_id.clone();
        let credential_id = credential_id.clone();
        transaction.start_transaction().and_run2(async move |session| {
        let db = &db_owned;
        let hmac_key = hmac_owned.as_slice();
        let operation: AppResult<()> = async {
            app_policy::fence_approval(db, &input.user_id, authority, mfa_policy_revision.as_deref(), session).await?;
            let claimed = collection.find_one_and_update(
                doc! {"_id": &row.id, "status": "pending", "expires_at": {"$gt": bson::DateTime::from_chrono(Utc::now())}},
                doc! {"$set": {"status": "approved"}},
            ).session(&mut *session).await?;
            if claimed.is_none() { return Err(current_decision_error(&collection, &row.id).await?); }
            agent::issue_selected(db, &input.user_id, &row.id, &context, row.requested_profile.as_deref(), &selection,
                credential_expires_at, created_at, &key_id, &credential_id, &secret, &mut *session).await?;
            let now = Utc::now();
            if row.expires_at <= now { return Err(AppError::AuthDeviceCodeExpired); }
            let set = doc! {
                "approved_user_id": &input.user_id,
                "mfa_assured": mfa_assured,
                "mfa_policy_revision": &mfa_policy_revision,
                "approved_at": bson::DateTime::from_chrono(now),
                "approver_ip_hmac": input.approver_ip.as_deref().map(|ip| hmac_hex(hmac_key, ip.as_bytes())),
                "expires_at": bson::DateTime::from_chrono(now + Duration::seconds(60)),
                "agent_key_grant": {"api_key_id": &key_id, "credential_id": &credential_id,
                    "key_was_created": created,
                    "delivery_credential_encrypted": bson::Binary {subtype: BinarySubtype::Generic, bytes: encrypted.clone()}}
            };
            collection.update_one(doc! {"_id": &row.id}, record::approval_update(set, contextual))
                .session(&mut *session).await?;
            Ok(())
        }.await;
        mutations::transaction_result(operation)
    }).await.map_err(mutations::map_transaction_error)?;
    }
    audit_service::log_async(
        db.clone(),
        Some(input.user_id),
        "auth_device_code_approved".into(),
        Some(
            serde_json::json!({"request_id": row.id, "auth_kind": "agent_key", "mfa_policy": policy_used.then_some("approved_sign_in"), "policy_default": policy_default, "api_key_id": key_id, "credential_id": credential_id}),
        ),
        input.approver_ip,
        input.approver_user_agent,
        None,
        None,
    );
    Ok(())
}

pub(in crate::services) async fn prepare_grant(
    db: &Database,
    encryption: &EncryptionKeys,
    collection: &str,
    row: &AuthDeviceCode,
    grant: &crate::models::auth_device_code::AuthDeviceAgentKeyGrant,
) -> AppResult<agent::Delivery> {
    let credential = record::open_grant(encryption, collection, row, grant).await?;
    agent::prepare_decoded_credential_delivery(
        db,
        Some(&grant.credential_id),
        row.approved_user_id.as_deref(),
        credential,
        grant.key_was_created,
    )
    .await
}

pub async fn poll_agent_key(
    db: &Database,
    encryption: &EncryptionKeys,
    hmac_key: &[u8],
    device_code: &str,
) -> AppResult<agent::Delivery> {
    let collection = collection_for_device_code(db, device_code);
    let row = collection
        .find_one(doc! {"device_code_hmac": hmac_hex(hmac_key, device_code.as_bytes())})
        .await?
        .ok_or(AppError::AuthDeviceCodeNotFound)?;
    if row.status != AuthDeviceCodeStatus::Approved {
        return Err(non_pending_approve_error(row.status));
    }
    if row.expires_at <= Utc::now() {
        expire(db, &collection, &row).await?;
        return Err(AppError::AuthDeviceCodeExpired);
    }
    require_delivery_mfa(db, &row).await?;
    let grant = row
        .agent_key_grant
        .as_ref()
        .ok_or(AppError::AgentKeyCredentialNotFound)?;
    // KMS and parent eligibility failures retain the encrypted delivery for retry.
    let delivery = prepare_grant(db, encryption, collection.name(), &row, grant).await?;
    let context = (db, &collection, &row, delivery.api_key.owner_id.as_str());
    let claimed = crate::services::transaction_service::run_db_only(db, &context, |tx, c| {
        Box::pin(async move {
            let (db, collection, row, key_owner) = c;
            let actor = row
                .approved_user_id
                .as_deref()
                .ok_or(AppError::AuthDeviceCodeDenied)?;
            app_policy::fence(db, actor, row.mfa_policy_revision.as_deref(), tx).await?;
            agent::fence_delivery_owners(db, actor, key_owner, tx).await?;
            claim_agent_key_delivery(collection, row, tx).await
        })
    })
    .await;
    if matches!(claimed, Err(AppError::AuthDeviceCodeDenied))
        && let Some(revision) = row.mfa_policy_revision.as_deref()
    {
        app_policy::deny_undelivered(db, collection.name(), &row.id, revision).await?;
    }
    if claimed?.is_none() {
        return Err(current_decision_error(&collection, &row.id).await?);
    }
    audit_service::log_async(
        db.clone(),
        row.approved_user_id,
        "auth_device_code_delivered".into(),
        Some(
            serde_json::json!({"request_id": row.id, "auth_kind": "agent_key", "credential_id": grant.credential_id}),
        ),
        None,
        None,
        None,
        None,
    );
    Ok(delivery)
}

async fn claim_agent_key_delivery(
    collection: &Collection<AuthDeviceCode>,
    row: &AuthDeviceCode,
    transaction: &mut mongodb::ClientSession,
) -> AppResult<Option<AuthDeviceCode>> {
    let now = Utc::now();
    let claim = collection.find_one_and_update(
        doc! {"_id": &row.id, "status": "approved", "expires_at": {"$gt": bson::DateTime::from_chrono(now)}},
        doc! {
            "$set": {
                "status": "delivered",
                "delivered_at": bson::DateTime::from_chrono(now),
                "purge_at": bson::DateTime::from_chrono(now + Duration::days(1)),
            },
            "$unset": {
                "agent_key_grant.delivery_credential_encrypted": "",
                "delivery_context_version": "",
            },
        },
    );
    let claimed = claim.session(transaction).await?;
    Ok(claimed)
}

pub(super) async fn expire(
    db: &Database,
    collection: &Collection<AuthDeviceCode>,
    row: &AuthDeviceCode,
) -> AppResult<()> {
    let now = Utc::now();
    let claimed = collection
        .find_one_and_update(
            doc! {"_id": &row.id, "status": {"$in": ["pending", "approved", "expired"]},
            "expires_at": {"$lte": bson::DateTime::from_chrono(now)}},
            doc! {
                "$set": {"status": "expired"},
                "$unset": {
                    "delivery_access_token_encrypted": "",
                    "delivery_refresh_token_encrypted": "",
                    "agent_key_grant.delivery_credential_encrypted": "",
                    "delivery_context_version": "",
                },
            },
        )
        .return_document(ReturnDocument::After)
        .await?;
    if let Some(row) = claimed {
        if let Some(id) = row.approved_session_id.as_deref() {
            token_service::revoke_session(db, id, token_service::RevocationReason::Security, None)
                .await?;
        }
        if let Some(grant) = row.agent_key_grant {
            credentials::revoke(
                db,
                &grant.credential_id,
                CredentialRevokedReason::UndeliveredExpired,
            )
            .await?;
        }
        collection
            .update_one(
                doc! {"_id": &row.id, "status": "expired"},
                doc! {"$set": {"purge_at": bson::DateTime::from_chrono(now + Duration::days(1))}},
            )
            .await?;
    }
    Ok(())
}

pub async fn sweep_expired(db: &Database) -> AppResult<()> {
    for supports_grant_choice in [false, true] {
        let collection = collection_for_protocol(db, supports_grant_choice);
        let mut rows = collection.find(doc! {"status": {"$in": ["pending", "approved", "expired"]},
        "expires_at": {"$lte": bson::DateTime::from_chrono(Utc::now())}, "purge_at": Bson::Null}).await?;
        while let Some(row) = rows.try_next().await? {
            if let Err(error) = expire(db, &collection, &row).await {
                tracing::error!(request_id = %row.id, error_code = error.error_code(), "auth_device expiry cleanup failed");
            }
        }
    }
    Ok(())
}
