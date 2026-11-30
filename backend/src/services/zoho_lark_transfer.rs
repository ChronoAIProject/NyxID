//! An exact resource pair, a human review and one durable Drive write barrier.
pub(crate) mod chat;
pub(crate) mod provider;

use super::{erasure_admission, transaction_service};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::zoho_lark_transfer::{
        COLLECTION_NAME, Preview, ResourceIdentity, Transfer, TransferScope, TransferState,
    },
    mw::auth::AuthUser,
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::{Database, options::ReturnDocument};
use serde::Serialize;
use uuid::Uuid;

const REVIEW_MINUTES: i64 = 10;
const ATTEMPT_MINUTES: i64 = 3;

pub(super) fn require_transfer_actor(auth: &AuthUser) -> AppResult<()> {
    if let Some(chat) = auth.assistant_chat.as_deref() {
        if chat::available(chat)
            && auth.auth_method == crate::mw::auth::AuthMethod::ApiKey
            && auth.assistant_turn_fence.is_some()
            && auth.api_key_id.as_deref() == Some(chat.api_key_id.as_str())
            && chat.user_id == auth.user_id.to_string()
        {
            return Ok(());
        }
        return Err(AppError::Forbidden(
            "A live personal NyxBot owner turn is required".into(),
        ));
    }
    crate::mw::auth::require_first_party_human(auth)
}

fn identity_key(identity: &ResourceIdentity) -> AppResult<String> {
    Ok(super::internal_auth::sha256_hex(
        &serde_json::to_vec(identity)
            .map_err(|_| AppError::Internal("Cannot identify transfer".into()))?,
    ))
}

fn raw_resources(owner: &str, scope: &TransferScope) -> Document {
    doc! {"user_id":owner,"scope.account_id":&scope.account_id,
    "scope.message_id":&scope.message_id,
    "scope.attachment_id":&scope.attachment_id,
    "scope.destination_folder_token":&scope.destination_folder_token}
}

fn history_conflict() -> AppError {
    AppError::Conflict("Archive history cannot be proved for these resources".into())
}

// Released dev has no archive writer. Only an installation that ran an older
// unreleased draft needs to stop those writers and acknowledge the drain.
async fn require_resource_writer(
    state: &AppState,
    owner: &str,
    scope: &TransferScope,
) -> AppResult<()> {
    let mut legacy = raw_resources(owner, scope);
    legacy.insert("resource_key", bson::Bson::Null);
    if !state.config.zoho_lark_transfer_prerelease_drained
        && transaction_service::durable_database(&state.db)
            .collection::<Document>(COLLECTION_NAME)
            .find_one(legacy)
            .projection(doc! {"_id":1})
            .await?
            .is_some()
    {
        return Err(AppError::Conflict(
            "Archive draft history requires its older writers to be drained before use".into(),
        ));
    }
    Ok(())
}

pub(super) async fn save_review_proven(
    db: &Database,
    owner: &str,
    scope: TransferScope,
    review: Preview,
    identity: ResourceIdentity,
) -> AppResult<Transfer> {
    let key = identity_key(&identity)?;
    let now = Utc::now();
    let proposed = Transfer {
        id: Uuid::new_v4().to_string(),
        user_id: owner.into(),
        scope,
        // Retain the older index, but new keys are independent of aliases.
        scope_key: key.clone(),
        resource_key: Some(key),
        resource_identity: Some(identity),
        review,
        confirmation: Uuid::new_v4().to_string(),
        state: TransferState::Reviewed,
        attempt: None,
        file_token: None,
        created_at: now,
        updated_at: now,
        deadline_at: now + Duration::minutes(REVIEW_MINUTES),
    };
    transaction_service::run_db_only(db, &(db.clone(), proposed), |tx, (db, proposed)| {
        Box::pin(async move {
            erasure_admission::fence_in_session(db, &proposed.user_id, tx).await?;
            let rows = db.collection::<Transfer>(COLLECTION_NAME);
            let mut filter = raw_resources(&proposed.user_id, &proposed.scope);
            // Unknown historical realms block the raw tuple. Proven distinct
            // modern realms do not share a mutex or expose one another's token.
            filter.insert(
                "$or",
                bson::bson!([
                    {"resource_key":&proposed.resource_key}, {"resource_key":null}
                ]),
            );
            let mut cursor = rows.find(filter).limit(2).session(&mut *tx).await?;
            let candidates: Vec<Transfer> = cursor.stream(&mut *tx).try_collect().await?;
            if candidates.len() > 1 {
                return Err(history_conflict());
            }
            let Some(mut existing) = candidates.into_iter().next() else {
                rows.insert_one(proposed).session(tx).await?;
                return Ok(proposed.clone());
            };
            if existing.resource_key.is_none() {
                // Exact historic bindings include the provider base and epoch.
                // Fresh metadata alone cannot identify an old row after re-add.
                if existing.scope != proposed.scope || existing.review != proposed.review {
                    return Err(history_conflict());
                }
                existing.resource_key.clone_from(&proposed.resource_key);
                existing
                    .resource_identity
                    .clone_from(&proposed.resource_identity);
                existing.scope_key.clone_from(&proposed.scope_key);
                rows.replace_one(doc! {"_id":&existing.id}, &existing)
                    .session(&mut *tx)
                    .await?;
            } else if existing.resource_identity != proposed.resource_identity {
                return Err(history_conflict());
            }
            if existing.state == TransferState::Reviewed
                || (existing.state == TransferState::Preparing
                    && existing.deadline_at <= proposed.created_at)
            {
                if existing.state == TransferState::Reviewed
                    && existing.deadline_at > proposed.created_at
                    && existing.scope == proposed.scope
                    && existing.review == proposed.review
                {
                    return Ok(existing);
                }
                let updated = Transfer {
                    id: existing.id,
                    created_at: existing.created_at,
                    ..proposed.clone()
                };
                rows.replace_one(doc! {"_id":&updated.id}, &updated)
                    .session(tx)
                    .await?;
                return Ok(updated);
            }
            if existing.review.filename != proposed.review.filename
                || existing.review.size != proposed.review.size
            {
                return Err(history_conflict());
            }
            // Never rebind an active attempt or reuse a human approval for an
            // alias. A terminal receipt may replay only this proved identity.
            Ok(existing)
        })
    })
    .await
}

pub(crate) async fn review(
    state: &AppState,
    auth: &AuthUser,
    scope: TransferScope,
) -> AppResult<Transfer> {
    require_transfer_actor(auth)?;
    require_resource_writer(state, &auth.user_id.to_string(), &scope).await?;
    let (review, resource) = Box::pin(provider::preview(state, auth, &scope)).await?;
    save_review_proven(
        &transaction_service::durable_database(&state.db),
        &auth.user_id.to_string(),
        scope,
        review,
        resource,
    )
    .await
}

async fn require_unambiguous_history(db: &Database, row: &Transfer) -> AppResult<()> {
    let identity = row
        .resource_identity
        .as_ref()
        .ok_or_else(history_conflict)?;
    if row.resource_key.as_deref() != Some(identity_key(identity)?.as_str())
        || identity.account_id != row.scope.account_id
        || identity.message_id != row.scope.message_id
        || identity.attachment_id != row.scope.attachment_id
        || identity.destination_folder_token != row.scope.destination_folder_token
    {
        return Err(history_conflict());
    }
    let mut history = raw_resources(&row.user_id, &row.scope);
    history.insert(
        "$or",
        bson::bson!([
            {"resource_key":&row.resource_key},{"resource_key":null}
        ]),
    );
    if row.resource_key.is_none()
        || db
            .collection::<Document>(COLLECTION_NAME)
            .count_documents(history)
            .limit(2)
            .await?
            != 1
    {
        return Err(history_conflict());
    }
    Ok(())
}

async fn verify_receipt_authority(
    state: &AppState,
    auth: &AuthUser,
    row: &Transfer,
    scope: &TransferScope,
) -> AppResult<()> {
    require_resource_writer(state, &auth.user_id.to_string(), scope).await?;
    require_unambiguous_history(&transaction_service::durable_database(&state.db), row).await?;
    let (preview, identity) = Box::pin(provider::preview(state, auth, scope)).await?;
    if row.user_id != auth.user_id.to_string()
        || row.resource_identity.as_ref() != Some(&identity)
        || row.resource_key.as_deref() != Some(identity_key(&identity)?.as_str())
        || row.review.filename != preview.filename
        || row.review.size != preview.size
    {
        return Err(history_conflict());
    }
    Ok(())
}

async fn authorized_wait_for_receipt(
    state: &AppState,
    auth: &AuthUser,
    row: Transfer,
    scope: &TransferScope,
) -> AppResult<Receipt> {
    let db = transaction_service::durable_database(&state.db);
    wait_for_receipt(&db, row.clone()).await?;
    let latest = owned(&db, &row.user_id, &row.id).await?;
    verify_receipt_authority(state, auth, &latest, scope).await?;
    receipt(&latest)
}

async fn owned(db: &Database, owner: &str, id: &str) -> AppResult<Transfer> {
    db.collection::<Transfer>(COLLECTION_NAME)
        .find_one(doc! {"_id":id,"user_id":owner})
        .await?
        .ok_or_else(|| AppError::NotFound("Transfer not found".into()))
}

#[derive(Serialize)]
pub struct Receipt {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_token: Option<String>,
}

pub(crate) fn receipt(row: &Transfer) -> AppResult<Receipt> {
    let status = match row.state {
        TransferState::Succeeded => "succeeded",
        TransferState::Uncertain => "uncertain",
        TransferState::Dispatching if row.deadline_at <= Utc::now() => "uncertain",
        TransferState::Dispatching | TransferState::Preparing => "in_progress",
        TransferState::Reviewed => "confirmation_required",
    };
    let file_token = if row.state == TransferState::Succeeded {
        Some(
            row.file_token
                .clone()
                .ok_or_else(|| AppError::Internal("Transfer receipt unavailable".into()))?,
        )
    } else {
        None
    };
    Ok(Receipt { status, file_token })
}

async fn claim(db: &Database, row: &Transfer) -> AppResult<Option<Transfer>> {
    let now = Utc::now();
    Ok(db
        .collection::<Transfer>(COLLECTION_NAME)
        .find_one_and_update(
            doc! {"_id": &row.id, "user_id": &row.user_id, "confirmation": &row.confirmation,
            "state": "reviewed", "deadline_at": {"$gt": bson::DateTime::from_chrono(now)}},
            doc! {"$set":{"state":"preparing", "attempt":Uuid::new_v4().to_string(),
            "updated_at":bson::DateTime::from_chrono(now),
            "deadline_at":bson::DateTime::from_chrono(now + Duration::minutes(ATTEMPT_MINUTES))}},
        )
        .return_document(ReturnDocument::After)
        .await?)
}

async fn transition(
    db: &Database,
    row: &Transfer,
    from: TransferState,
    mut update: Document,
) -> AppResult<Transfer> {
    let mut filter = doc! {"_id":&row.id, "user_id":&row.user_id, "attempt": &row.attempt,
    "state":bson::to_bson(&from).expect("enum serializes as a string")};
    let now = Utc::now();
    if update.get_str("state") == Ok("dispatching") {
        filter.insert("deadline_at", doc! {"$gt":bson::DateTime::from_chrono(now)});
        update.insert(
            "deadline_at",
            bson::DateTime::from_chrono(now + Duration::minutes(ATTEMPT_MINUTES)),
        );
    }
    update.insert("updated_at", bson::DateTime::from_chrono(now));
    db.collection::<Transfer>(COLLECTION_NAME)
        .find_one_and_update(filter, doc! {"$set":update})
        .return_document(ReturnDocument::After)
        .await?
        .ok_or_else(|| {
            AppError::Conflict("Transfer attempt changed; review the transfer again".into())
        })
}

async fn wait_for_receipt(db: &Database, mut row: Transfer) -> AppResult<Receipt> {
    // A duplicate normally sees the winner's file token on the same request.
    // Slow providers can outlive the request budget; a later review replays it.
    let stop = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(
        row.state,
        TransferState::Preparing | TransferState::Dispatching
    ) && row.deadline_at > Utc::now()
        && tokio::time::Instant::now() < stop
    {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        row = owned(db, &row.user_id, &row.id).await?;
    }
    receipt(&row)
}

pub(crate) async fn confirm(
    state: &AppState,
    auth: &AuthUser,
    id: &str,
    confirmation: &str,
) -> AppResult<Receipt> {
    require_transfer_actor(auth)?;
    let db = transaction_service::durable_database(&state.db);
    let owner = auth.user_id.to_string();
    let row = owned(&db, &owner, id).await?;
    require_resource_writer(state, &owner, &row.scope).await?;
    if row.confirmation != confirmation {
        return Err(AppError::Conflict(
            "Confirmation changed; review the transfer again".into(),
        ));
    }
    let Some(attempt) = claim(&db, &row).await? else {
        let latest = owned(&db, &owner, id).await?;
        if latest.state == TransferState::Reviewed {
            return Err(AppError::Conflict(
                "Confirmation expired or changed; review the transfer again".into(),
            ));
        }
        return authorized_wait_for_receipt(state, auth, latest, &row.scope).await;
    };
    let evidence = provider::SendEvidence::default();
    let operation = async {
        match Box::pin(provider::prepare_upload(
            state,
            auth,
            &attempt.scope,
            &attempt.review,
        ))
        .await
        {
            Ok(upload) => Box::pin(upload.send(state, auth, &attempt, &evidence)).await,
            Err(error) => provider::UploadOutcome::Rejected(error),
        }
    };
    tokio::pin!(operation);
    let mut renewal = tokio::time::interval(std::time::Duration::from_secs(10));
    renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    renewal.tick().await;
    let outcome = loop {
        tokio::select! {
            biased;
            result = &mut operation => break result,
            _ = renewal.tick() => {
                // Approval waiting renews admission, never the wire deadline.
                if !evidence.possible_send()
                    && let Err(error) = renew_admission(state, auth, &attempt).await
                {
                    break provider::UploadOutcome::Rejected(error);
                }
            }
        }
    };
    let update = match outcome {
        provider::UploadOutcome::Succeeded { file_token } => {
            doc! {"state":"succeeded", "file_token":file_token}
        }
        provider::UploadOutcome::Uncertain => doc! {"state":"uncertain"},
        provider::UploadOutcome::Rejected(error) => {
            invalidate_unsent(&db, &attempt).await?;
            return Err(error);
        }
    };
    receipt(&transition(&db, &attempt, TransferState::Dispatching, update).await?)
}

pub(super) async fn begin_dispatch(
    state: &AppState,
    owner: &str,
    id: &str,
    attempt: &str,
) -> AppResult<()> {
    let db = transaction_service::durable_database(&state.db);
    let row = owned(&db, owner, id).await?;
    require_resource_writer(state, owner, &row.scope).await?;
    require_unambiguous_history(&db, &row).await?;
    let now = Utc::now();
    let updated = db
        .collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":id,"user_id":owner,"state":"preparing","attempt":attempt,
            "deadline_at":{"$gt":bson::DateTime::from_chrono(now)}},
            doc! {"$set":{"state":"dispatching","updated_at":bson::DateTime::from_chrono(now),
            "deadline_at":bson::DateTime::from_chrono(now + Duration::minutes(ATTEMPT_MINUTES))}},
        )
        .await?;
    if updated.modified_count != 1 {
        return Err(AppError::Conflict(
            "The approved archive attempt is no longer dispatchable".into(),
        ));
    }
    Ok(())
}

async fn renew_admission(state: &AppState, auth: &AuthUser, row: &Transfer) -> AppResult<()> {
    require_transfer_actor(auth)?;
    if let Some(chat) = auth.assistant_chat.as_deref() {
        chat::require_current_turn(&state.db, chat).await?;
    }
    let db = transaction_service::durable_database(&state.db);
    let now = Utc::now();
    let renewed = db
        .collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&row.id,"user_id":&row.user_id,"attempt":&row.attempt,"state":"preparing",
            "deadline_at":{"$gt":bson::DateTime::from_chrono(now)}},
            doc! {"$set":{"updated_at":bson::DateTime::from_chrono(now),
            "deadline_at":bson::DateTime::from_chrono(now + Duration::minutes(ATTEMPT_MINUTES))}},
        )
        .await?;
    if renewed.matched_count != 1 {
        return Err(AppError::Conflict(
            "Archive admission changed; review it again".into(),
        ));
    }
    Ok(())
}

pub(super) async fn require_live_attempt(
    db: &Database,
    owner: &str,
    id: &str,
    attempt: &str,
) -> AppResult<()> {
    let db = transaction_service::durable_database(db);
    let filter = doc! {"_id":id,"user_id":owner,"state":{"$in":["preparing","dispatching"]},"attempt":attempt,
    "deadline_at":{"$gt":bson::DateTime::now()}};
    if db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Err(AppError::Conflict(
            "The approved archive attempt is no longer dispatchable".into(),
        ));
    }
    Ok(())
}

async fn invalidate_unsent(db: &Database, row: &Transfer) -> AppResult<()> {
    // A trusted no-send result can follow a durable CAS whose acknowledgement
    // was lost, or a node's explicit credential/destination refusal. Neither
    // permits an external write; fence the exact attempt in either phase.
    let result = db
        .collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&row.id,"user_id":&row.user_id,"attempt":&row.attempt,
            "state":{"$in":["preparing","dispatching"]}},
            doc! {"$set":{"state":"reviewed","deadline_at":bson::DateTime::now(),
            "confirmation":Uuid::new_v4().to_string(),"attempt":bson::Bson::Null,
            "updated_at":bson::DateTime::now()}},
        )
        .await?;
    if result.matched_count != 1 {
        return Err(AppError::Conflict(
            "Archive attempt changed; review it again".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
fn synthetic_identity(scope: &TransferScope) -> ResourceIdentity {
    ResourceIdentity {
        source_namespace: "https://mail.zoho.eu/api".into(),
        destination_namespace: "https://open.larksuite.com/open-apis".into(),
        account_id: scope.account_id.clone(),
        message_id: scope.message_id.clone(),
        attachment_id: scope.attachment_id.clone(),
        destination_folder_token: scope.destination_folder_token.clone(),
    }
}
#[cfg(test)]
pub(super) async fn save_review(
    db: &Database,
    owner: &str,
    scope: TransferScope,
    preview: Preview,
) -> AppResult<Transfer> {
    let proof = synthetic_identity(&scope);
    save_review_proven(db, owner, scope, preview, proof).await
}

#[cfg(test)]
mod ledger_tests {
    use super::*;
    use crate::test_utils::connect_transaction_test_database;

    fn scope() -> TransferScope {
        TransferScope {
            source_connection_id: Uuid::new_v4().to_string(),
            account_id: "11".into(),
            folder_id: "22".into(),
            message_id: "33".into(),
            attachment_id: "44".into(),
            destination_connection_id: Uuid::new_v4().to_string(),
            destination_folder_token: "testFolder".into(),
        }
    }
    fn preview() -> Preview {
        Preview {
            filename: "synthetic.pdf".into(),
            size: 17,
            source_binding: "source".into(),
            destination_binding: "dest".into(),
        }
    }
    async fn database(prefix: &str) -> Database {
        let db = connect_transaction_test_database(prefix).await;
        crate::db::ensure_zoho_lark_transfer_indexes(&db)
            .await
            .unwrap();
        transaction_service::durable_database(&db)
    }

    #[tokio::test]
    async fn concurrent_review_and_confirm_share_one_receipt() {
        let db = database("zoho_lark_concurrent").await;
        let pair = scope();
        let (a, b) = tokio::join!(
            save_review(&db, "owner", pair.clone(), preview()),
            save_review(&db, "owner", pair.clone(), preview())
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.id, b.id);
        assert_eq!(a.confirmation, b.confirmation);
        let (first, second) = tokio::join!(claim(&db, &a), claim(&db, &b));
        let claimants: Vec<_> = [first.unwrap(), second.unwrap()]
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(claimants.len(), 1);
        let winner = &claimants[0];
        let active = transition(
            &db,
            winner,
            TransferState::Preparing,
            doc! {"state":"dispatching"},
        )
        .await
        .unwrap();
        let (duplicate, saved) = tokio::join!(
            wait_for_receipt(&db, active),
            transition(
                &db,
                winner,
                TransferState::Dispatching,
                doc! {"state":"succeeded", "file_token":"lark-fixture-id"}
            )
        );
        let replay = save_review(&db, "owner", pair, preview()).await.unwrap();
        for actual in [
            duplicate.unwrap(),
            receipt(&saved.unwrap()).unwrap(),
            receipt(&replay).unwrap(),
        ] {
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::json!({"status":"succeeded","file_token":"lark-fixture-id"})
            );
        }
    }

    #[tokio::test]
    async fn crash_fence_prevents_late_upload_and_uncertain_replay() {
        let db = database("zoho_lark_crash").await;
        let pair = scope();
        let row = save_review(&db, "owner", pair.clone(), preview())
            .await
            .unwrap();
        let stale = claim(&db, &row).await.unwrap().unwrap();
        let rows = db.collection::<Transfer>(COLLECTION_NAME);
        let expire = || {
            rows.update_one(
                doc! {"_id":&row.id},
                doc! {"$set":{"deadline_at":bson::DateTime::from_millis(0)}},
            )
        };
        expire().await.unwrap();
        let replacement = save_review(&db, "owner", pair.clone(), preview())
            .await
            .unwrap();
        assert_ne!(replacement.confirmation, row.confirmation);
        assert!(claim(&db, &row).await.unwrap().is_none());
        let current = claim(&db, &replacement).await.unwrap().unwrap();
        assert!(
            transition(
                &db,
                &stale,
                TransferState::Preparing,
                doc! {"state":"dispatching"}
            )
            .await
            .is_err()
        );
        transition(
            &db,
            &current,
            TransferState::Preparing,
            doc! {"state":"dispatching"},
        )
        .await
        .unwrap();
        let current_attempt = current.attempt.as_deref().unwrap();
        let stale_attempt = stale.attempt.as_deref().unwrap();
        require_live_attempt(&db, "owner", &row.id, current_attempt)
            .await
            .unwrap();
        assert!(
            require_live_attempt(&db, "owner", &row.id, stale_attempt)
                .await
                .is_err()
        );
        expire().await.unwrap();
        assert!(
            require_live_attempt(&db, "owner", &row.id, current_attempt)
                .await
                .is_err()
        );
        let unresolved = save_review(&db, "owner", pair.clone(), preview())
            .await
            .unwrap();
        assert_eq!(receipt(&unresolved).unwrap().status, "uncertain");
        assert!(claim(&db, &unresolved).await.unwrap().is_none());
        // A late acknowledgement can complete only the original fenced attempt.
        transition(
            &db,
            &current,
            TransferState::Dispatching,
            doc! {"state":"succeeded","file_token":"fixture"},
        )
        .await
        .unwrap();
        assert!(owned(&db, "other", &row.id).await.is_err());
        let new_scope = TransferScope {
            destination_folder_token: "secondFolder".into(),
            ..pair
        };
        let other = save_review(&db, "owner", new_scope, preview())
            .await
            .unwrap();
        assert_ne!(row.id, other.id);
        assert!(claim(&db, &other).await.unwrap().is_some());
    }
    #[tokio::test]
    async fn resource_alias_claims_and_terminal_epoch_replay_share_one_mutex() {
        let db = database("zoho_lark_alias_mutex").await;
        for terminal in [TransferState::Succeeded, TransferState::Uncertain] {
            let mut pair = scope();
            pair.destination_folder_token = Uuid::new_v4().simple().to_string();
            let mut alias = pair.clone();
            alias.source_connection_id = Uuid::new_v4().to_string();
            alias.destination_connection_id = Uuid::new_v4().to_string();
            let (a, b) = tokio::join!(
                save_review(&db, "owner", pair.clone(), preview()),
                save_review(&db, "owner", alias.clone(), preview())
            );
            let (a, b) = (a.unwrap(), b.unwrap());
            assert_eq!(a.id, b.id);
            assert_ne!(
                a.confirmation, b.confirmation,
                "an alias needs its own exact review"
            );
            let (a_claim, b_claim) = tokio::join!(claim(&db, &a), claim(&db, &b));
            let winners: Vec<_> = [a_claim.unwrap(), b_claim.unwrap()]
                .into_iter()
                .flatten()
                .collect();
            assert_eq!(winners.len(), 1);
            let winner = &winners[0];
            let active = save_review(&db, "owner", pair.clone(), preview())
                .await
                .unwrap();
            assert!(active.scope == winner.scope && active.confirmation == winner.confirmation);
            transition(
                &db,
                winner,
                TransferState::Preparing,
                doc! {"state":"dispatching"},
            )
            .await
            .unwrap();
            let update = if terminal == TransferState::Succeeded {
                doc! {"state":"succeeded","file_token":"owner-receipt"}
            } else {
                doc! {"state":"uncertain"}
            };
            transition(&db, winner, TransferState::Dispatching, update)
                .await
                .unwrap();
            // Permute one/both aliases, credential epochs and a mailbox move.
            for (source, destination, folder) in [
                (
                    &pair.source_connection_id,
                    &alias.destination_connection_id,
                    "22",
                ),
                (
                    &alias.source_connection_id,
                    &pair.destination_connection_id,
                    "23",
                ),
                (
                    &alias.source_connection_id,
                    &alias.destination_connection_id,
                    "24",
                ),
            ] {
                let selection = TransferScope {
                    source_connection_id: source.clone(),
                    destination_connection_id: destination.clone(),
                    folder_id: folder.into(),
                    ..pair.clone()
                };
                let rotated = Preview {
                    source_binding: Uuid::new_v4().to_string(),
                    destination_binding: Uuid::new_v4().to_string(),
                    ..preview()
                };
                let replay = save_review(&db, "owner", selection, rotated).await.unwrap();
                assert_eq!(replay.id, winner.id);
                assert_eq!(replay.state, terminal);
                assert!(claim(&db, &replay).await.unwrap().is_none());
                assert_eq!(
                    receipt(&replay).unwrap().file_token.as_deref(),
                    (terminal == TransferState::Succeeded).then_some("owner-receipt")
                );
            }
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn resource_realms_owners_and_different_attachments_remain_independent() {
        let db = database("zoho_lark_resource_realms").await;
        let pair = scope();
        let eu = save_review(&db, "owner", pair.clone(), preview())
            .await
            .unwrap();
        let us_identity = ResourceIdentity {
            source_namespace: "https://mail.zoho.com/api".into(),
            ..synthetic_identity(&pair)
        };
        let us = save_review_proven(&db, "owner", pair.clone(), preview(), us_identity.clone())
            .await
            .unwrap();
        let other_owner = save_review(&db, "other", pair.clone(), preview())
            .await
            .unwrap();
        let different = TransferScope {
            attachment_id: "45".into(),
            ..pair.clone()
        };
        let attachment = save_review(&db, "owner", different, preview())
            .await
            .unwrap();
        let mailbox = TransferScope {
            account_id: "12".into(),
            ..pair.clone()
        };
        let account = save_review(&db, "owner", mailbox, preview()).await.unwrap();
        for row in [&us, &other_owner, &attachment, &account] {
            assert_ne!(eu.id, row.id);
        }
        for (row, token) in [(&eu, "eu-file"), (&us, "us-file")] {
            let claimed = claim(&db, row).await.unwrap().unwrap();
            transition(
                &db,
                &claimed,
                TransferState::Preparing,
                doc! {"state":"dispatching"},
            )
            .await
            .unwrap();
            transition(
                &db,
                &claimed,
                TransferState::Dispatching,
                doc! {"state":"succeeded","file_token":token},
            )
            .await
            .unwrap();
        }
        let eu = save_review(&db, "owner", pair.clone(), preview())
            .await
            .unwrap();
        let us = save_review_proven(&db, "owner", pair, preview(), us_identity)
            .await
            .unwrap();
        assert_eq!(receipt(&eu).unwrap().file_token.as_deref(), Some("eu-file"));
        assert_eq!(receipt(&us).unwrap().file_token.as_deref(), Some("us-file"));
        db.drop().await.unwrap();
    }

    async fn historical(db: &Database, scope: TransferScope, state: TransferState) -> Transfer {
        let mut row = save_review(db, "owner", scope, preview()).await.unwrap();
        row.resource_key = None;
        row.resource_identity = None;
        row.scope_key =
            super::super::internal_auth::sha256_hex(&serde_json::to_vec(&row.scope).unwrap());
        row.state = state;
        row.attempt = Some(Uuid::new_v4().to_string());
        row.deadline_at = Utc::now() - Duration::minutes(1);
        row.file_token = (state == TransferState::Succeeded).then(|| "historic-owner-file".into());
        db.collection::<Transfer>(COLLECTION_NAME)
            .replace_one(doc! {"_id":&row.id}, &row)
            .await
            .unwrap();
        row
    }

    #[tokio::test]
    async fn legacy_history_requires_proof_and_ambiguous_groups_never_choose_receipts() {
        let db = database("zoho_lark_legacy_proof").await;
        for terminal in [
            TransferState::Succeeded,
            TransferState::Uncertain,
            TransferState::Dispatching,
        ] {
            let mut pair = scope();
            pair.destination_folder_token = Uuid::new_v4().simple().to_string();
            let old = historical(&db, pair.clone(), terminal).await;
            let alias = TransferScope {
                source_connection_id: Uuid::new_v4().to_string(),
                ..pair.clone()
            };
            assert!(save_review(&db, "owner", alias, preview()).await.is_err());
            let rotated = Preview {
                source_binding: "rotated".into(),
                ..preview()
            };
            assert!(
                save_review(&db, "owner", pair.clone(), rotated)
                    .await
                    .is_err()
            );
            let other_realm = ResourceIdentity {
                source_namespace: "https://mail.zoho.com/api".into(),
                ..synthetic_identity(&pair)
            };
            // The proposed proof cannot replace the legacy bindings' namespace.
            // The production preview binds its regional base into source_binding.
            let different_binding = Preview {
                source_binding: "us-region".into(),
                ..preview()
            };
            assert!(
                save_review_proven(&db, "owner", pair.clone(), different_binding, other_realm)
                    .await
                    .is_err()
            );
            let adopted = save_review(&db, "owner", pair.clone(), preview())
                .await
                .unwrap();
            assert_eq!(adopted.id, old.id);
            assert_eq!(adopted.state, terminal);
            assert!(adopted.resource_identity.is_some());
            assert!(claim(&db, &adopted).await.unwrap().is_none());
            // Recreate an ambiguous earlier-draft alias alongside the adopted row.
            let mut ambiguous = old.clone();
            ambiguous.id = Uuid::new_v4().to_string();
            ambiguous.scope.source_connection_id = Uuid::new_v4().to_string();
            ambiguous.scope_key = Uuid::new_v4().to_string();
            ambiguous.file_token = Some("must-never-return-this-token".into());
            db.collection::<Transfer>(COLLECTION_NAME)
                .insert_one(&ambiguous)
                .await
                .unwrap();
            assert!(matches!(
                save_review(&db, "owner", pair, preview()).await,
                Err(AppError::Conflict(_))
            ));
            assert_eq!(
                db.collection::<Transfer>(COLLECTION_NAME)
                    .count_documents(doc! {"_id":{"$in":[&old.id,&ambiguous.id]}})
                    .await
                    .unwrap(),
                2
            );
        }
        db.drop().await.unwrap();
    }
}
