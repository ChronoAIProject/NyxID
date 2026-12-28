use std::time::Duration;

use bson::doc;
use mongodb::{
    ClientSession, Database,
    options::{ReadConcern, WriteConcern},
};
use subtle::ConstantTimeEq;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use super::{
    AppError, AppResult, AuditActor, COLLECTION_NAME as LOGINS, EncryptionKeys, Input, SavedLogin,
    preparation::{prepare_login, write_intent},
    receipt_authority,
    receipt_identity::{FINGERPRINT_VERSION, RequestId, fingerprint},
    receipt_indexes::SCOPE_INDEX,
    validate,
};
use crate::{
    models::{
        saved_login_create_receipt::{COLLECTION_NAME as RECEIPTS, SavedLoginCreateReceipt},
        security_effect_intent::SecurityEffectIntent,
    },
    services::{
        erasure_admission, feature_flag_service, node_service, security_effect_service,
        security_readiness_service, transaction_service,
    },
};

pub(crate) const READINESS: &str = "machine:saved-login-create-receipts-v1";
pub(crate) const FLAG: &str = "assistant:saved-login-creations";
const CREATE_LIMIT: Duration = Duration::from_secs(30);
const TRANSACTION_ATTEMPTS: usize = 3;

pub(crate) enum CreateOutcome {
    Created(SavedLogin),
    Replayed(SavedLogin),
}

struct Operation<'a> {
    db: Database,
    actor: &'a str,
    owner: &'a str,
    request: RequestId,
    fingerprint: String,
    deadline: Instant,
}

struct Prepared {
    login: SavedLogin,
    receipt: SavedLoginCreateReceipt,
    intent: SecurityEffectIntent,
}

pub(crate) async fn create_for_actor(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &AuditActor,
    owner: &str,
    request_id: String,
    input: Input,
) -> AppResult<CreateOutcome> {
    let deadline = Instant::now() + CREATE_LIMIT;
    match timeout_at(
        deadline,
        create(db, keys, actor, owner, request_id, input, deadline),
    )
    .await
    {
        Err(_) | Ok(Err(AppError::DatabaseError(_) | AppError::Internal(_))) => {
            tracing::warn!("Saved login creation storage is unavailable");
            Err(AppError::SavedLoginCreateRetry)
        }
        Ok(result) => result,
    }
}

async fn create(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &AuditActor,
    owner: &str,
    request_id: String,
    input: Input,
    deadline: Instant,
) -> AppResult<CreateOutcome> {
    let db = transaction_service::durable_database(db);
    let actor_id = actor.user_id.as_str();
    receipt_authority::authorize(&db, actor_id, owner).await?;
    let request = RequestId::parse(request_id)?;
    request.eligible(receipt_authority::database_now(&db, actor_id, None).await?)?;
    let normalized_totp = validate(&input)?;
    let fingerprint = fingerprint(actor_id, owner, &request, &input)?;
    let operation = Operation {
        db,
        actor: actor_id,
        owner,
        request,
        fingerprint,
        deadline,
    };
    if let Some(login) = operation.recover().await? {
        return Ok(CreateOutcome::Replayed(login));
    }

    operation.require_authoring().await?;
    // Bind replays to the exact submitted credentials, normalize only for storage.
    let mut input = input;
    input.totp_secret = normalized_totp;
    let login = prepare_login(keys, Uuid::new_v4().to_string(), owner, None, input).await?;
    let intent = write_intent(actor, &login, false)?;
    let receipt = SavedLoginCreateReceipt {
        id: Uuid::new_v4().to_string(),
        user_id: owner.into(),
        actor_user_id: actor_id.into(),
        request_id: operation.request.as_str().into(),
        login_id: login.id.clone(),
        fingerprint_version: FINGERPRINT_VERSION,
        fingerprint: operation.fingerprint.clone(),
        retry_until: operation.request.retry_until,
        purge_after: operation.request.purge_after,
    };
    operation
        .claim(Prepared {
            login,
            receipt,
            intent,
        })
        .await
}

impl Operation<'_> {
    fn within_deadline(&self) -> AppResult<()> {
        if Instant::now() >= self.deadline {
            return Err(AppError::SavedLoginCreateRetry);
        }
        Ok(())
    }

    async fn check_eligible(&self, tx: Option<&mut ClientSession>) -> AppResult<()> {
        self.within_deadline()?;
        let now = receipt_authority::database_now(&self.db, self.actor, tx).await?;
        self.within_deadline()?;
        self.request.eligible(now)
    }

    async fn authorize(&self) -> AppResult<()> {
        receipt_authority::authorize(&self.db, self.actor, self.owner).await
    }

    async fn authorize_result(&self) -> AppResult<()> {
        // Authority loss takes precedence over expiry and other receipt results.
        let eligibility = self.check_eligible(None).await;
        self.authorize().await?;
        self.within_deadline()?;
        eligibility
    }

    async fn recover(&self) -> AppResult<Option<SavedLogin>> {
        self.authorize_result().await?;
        let Some(receipt) = self
            .db
            .collection::<SavedLoginCreateReceipt>(RECEIPTS)
            .find_one(self.request.scope(self.actor, self.owner))
            .await?
        else {
            return Ok(None);
        };
        self.authorize_result().await?;
        if receipt.fingerprint_version != FINGERPRINT_VERSION
            || receipt.retry_until != self.request.retry_until
            || receipt.purge_after != self.request.purge_after
        {
            return Err(AppError::SavedLoginCreateRetry);
        }
        if !bool::from(
            receipt
                .fingerprint
                .as_bytes()
                .ct_eq(self.fingerprint.as_bytes()),
        ) {
            return Err(AppError::SavedLoginCreateConflict);
        }
        let login = self
            .db
            .collection::<SavedLogin>(LOGINS)
            .find_one(doc! {"_id":receipt.login_id, "user_id":self.owner})
            .await;
        self.authorize_result().await?;
        login?
            .map(Some)
            .ok_or(AppError::SavedLoginCreateUnavailable)
    }

    async fn require_authoring(&self) -> AppResult<()> {
        self.authorize().await?;
        self.check_eligible(None).await?;
        if !feature_flag_service::personal_flag_enabled(&self.db, self.actor, FLAG).await? {
            return Err(AppError::SavedLoginCreateRetry);
        }
        match security_readiness_service::require_serving(&self.db, READINESS).await {
            Err(AppError::SecurityReadinessUnavailable) => Err(AppError::SavedLoginCreateRetry),
            result => result,
        }
    }

    async fn claim(&self, row: Prepared) -> AppResult<CreateOutcome> {
        for attempt in 0..TRANSACTION_ATTEMPTS {
            if let Err(gate) = self.require_authoring().await {
                // A concurrent admitted request may have won as admission closed.
                return self
                    .recover()
                    .await?
                    .map(CreateOutcome::Replayed)
                    .ok_or(gate);
            }
            let mut tx = self.db.client().start_session().await?;
            tx.start_transaction()
                .read_concern(ReadConcern::snapshot())
                .write_concern(WriteConcern::majority())
                .max_commit_time(Duration::from_secs(2))
                .await?;
            match self.insert(&row, &mut tx).await {
                Ok(()) => {
                    self.within_deadline()?;
                    if transaction_service::commit(&mut tx).await.is_ok() {
                        self.authorize().await?;
                        self.within_deadline()?;
                        return Ok(CreateOutcome::Created(row.login));
                    }
                    // An empty majority read cannot establish that an ambiguous
                    // COMMIT aborted. Only positively observed recovery is safe.
                    tracing::warn!("Saved login creation commit outcome requires recovery");
                    return match self.recover().await {
                        Ok(Some(login)) => Ok(CreateOutcome::Replayed(login)),
                        Ok(None) | Err(AppError::SavedLoginCreateUnavailable) => {
                            Err(AppError::SavedLoginCreateRetry)
                        }
                        Err(error) => Err(error),
                    };
                }
                Err(error) => {
                    if tx.abort_transaction().await.is_err() {
                        tracing::warn!("Saved login creation transaction abort was not confirmed");
                    }
                    self.authorize().await?;
                    if !retryable_body(&error) {
                        return Err(error);
                    }
                    if let Some(login) = self.recover().await? {
                        return Ok(CreateOutcome::Replayed(login));
                    }
                    tokio::time::sleep(Duration::from_millis(20 * (attempt as u64 + 1))).await;
                }
            }
        }
        tracing::warn!("Saved login creation exhausted transaction retries");
        Err(AppError::SavedLoginCreateRetry)
    }

    async fn insert(&self, row: &Prepared, tx: &mut ClientSession) -> AppResult<()> {
        self.check_eligible(Some(&mut *tx)).await?;
        receipt_authority::fence(&self.db, self.actor, self.owner, tx).await?;
        self.check_eligible(Some(&mut *tx)).await?;
        self.db
            .collection::<SavedLoginCreateReceipt>(RECEIPTS)
            .insert_one(&row.receipt)
            .session(&mut *tx)
            .await?;
        self.db
            .collection::<SavedLogin>(LOGINS)
            .insert_one(&row.login)
            .session(&mut *tx)
            .await?;
        security_effect_service::enqueue_in_session(
            &self.db,
            tx,
            std::slice::from_ref(&row.intent),
        )
        .await?;
        self.check_eligible(Some(tx)).await
    }
}

fn retryable_body(error: &AppError) -> bool {
    matches!(error, AppError::DatabaseError(error) if
        error.contains_label("TransientTransactionError")
        || node_service::is_duplicate_key_on_index(error, SCOPE_INDEX)
        || error.get_custom::<erasure_admission::OwnerFenceCreationRace>().is_some())
}
