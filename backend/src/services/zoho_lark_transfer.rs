//! An exact resource pair, a human review and one durable Drive write barrier.
pub(crate) mod chat;
pub(crate) mod provider;

use super::{erasure_admission, transaction_service};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::zoho_lark_transfer::{
        COLLECTION_NAME, Preview, Transfer, TransferScope, TransferState,
    },
    mw::auth::AuthUser,
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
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

pub(super) async fn save_review(
    db: &Database,
    owner: &str,
    scope: TransferScope,
    review: Preview,
) -> AppResult<Transfer> {
    // The compound unique index also starts with the owner for bounded erasure.
    let key = super::internal_auth::sha256_hex(
        &serde_json::to_vec(&scope)
            .map_err(|_| AppError::Internal("Cannot identify transfer".into()))?,
    );
    let now = Utc::now();
    let proposed = Transfer {
        id: Uuid::new_v4().to_string(),
        user_id: owner.into(),
        scope,
        scope_key: key,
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
            let existing = rows
                .find_one(doc! { "user_id": &proposed.user_id, "scope_key": &proposed.scope_key })
                .session(&mut *tx)
                .await?;
            let Some(existing) = existing else {
                rows.insert_one(proposed).session(tx).await?;
                return Ok(proposed.clone());
            };
            if existing.state == TransferState::Reviewed
                || (existing.state == TransferState::Preparing
                    && existing.deadline_at <= proposed.created_at)
            {
                if existing.state == TransferState::Reviewed
                    && existing.deadline_at > proposed.created_at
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
            if existing.review.source_binding != proposed.review.source_binding
                || existing.review.destination_binding != proposed.review.destination_binding
            {
                return Err(AppError::Conflict(
                    "A transfer exists for these resources under a different connection binding"
                        .into(),
                ));
            }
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
    let review = Box::pin(provider::preview(state, auth, &scope)).await?;
    save_review(
        &transaction_service::durable_database(&state.db),
        &auth.user_id.to_string(),
        scope,
        review,
    )
    .await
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
    let db = transaction_service::durable_database(&state.db);
    let owner = auth.user_id.to_string();
    let row = owned(&db, &owner, id).await?;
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
        return wait_for_receipt(&db, latest).await;
    };
    let upload = match Box::pin(provider::prepare_upload(
        state,
        auth,
        &attempt.scope,
        &attempt.review,
    ))
    .await
    {
        Ok(upload) => upload,
        Err(error) => {
            invalidate_review(&db, &attempt, TransferState::Preparing).await?;
            return Err(error);
        }
    };
    // Majority acknowledgement is required before the first possible Drive write.
    transition(
        &db,
        &attempt,
        TransferState::Preparing,
        doc! {"state":"dispatching"},
    )
    .await?;
    let update = match Box::pin(upload.send(state, auth, &attempt)).await {
        provider::UploadOutcome::Succeeded { file_token } => {
            doc! {"state":"succeeded", "file_token":file_token}
        }
        provider::UploadOutcome::Uncertain => doc! {"state":"uncertain"},
        provider::UploadOutcome::Rejected(error) => {
            invalidate_review(&db, &attempt, TransferState::Dispatching).await?;
            return Err(error);
        }
    };
    receipt(&transition(&db, &attempt, TransferState::Dispatching, update).await?)
}

pub(super) async fn require_live_dispatch(
    db: &Database,
    owner: &str,
    id: &str,
    attempt: &str,
) -> AppResult<()> {
    let db = transaction_service::durable_database(db);
    let filter = doc! {"_id":id,"user_id":owner,"state":"dispatching","attempt":attempt,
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

async fn invalidate_review(db: &Database, row: &Transfer, from: TransferState) -> AppResult<()> {
    transition(
        db,
        row,
        from,
        doc! {"state":"reviewed", "deadline_at":bson::DateTime::now(),
        "confirmation":Uuid::new_v4().to_string(), "attempt":bson::Bson::Null},
    )
    .await?;
    Ok(())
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
        require_live_dispatch(&db, "owner", &row.id, current_attempt)
            .await
            .unwrap();
        assert!(
            require_live_dispatch(&db, "owner", &row.id, stale_attempt)
                .await
                .is_err()
        );
        expire().await.unwrap();
        assert!(
            require_live_dispatch(&db, "owner", &row.id, current_attempt)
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
}
