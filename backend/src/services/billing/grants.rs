use super::recovery_batch::{self, Failures};
use crate::models::credits::Credits;
#[cfg(test)]
pub const CREDIT_MICROS: i64 = 1_000_000;
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, Bson, Document, doc};
use mongodb::options::ReturnDocument;
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::models::billing_ledger::BillingLedgerEventType;
use crate::models::billing_target::{BillingServiceScope, BillingTargetKind};
use crate::models::credit_grant::{
    COLLECTION_NAME as CREDIT_GRANTS, CreditGrant, CreditGrantStatus,
};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
};
use crate::models::user::{COLLECTION_NAME as USERS, User};

pub const MAX_GRANT_CREDITS: i64 = 1_000_000;
pub const MAX_SELECTED_USERS: usize = 500;
/// Bounded expansion for organization/group one-shot grants.
pub const MAX_MEMBER_RECIPIENTS: usize = 100_000;
pub const MAX_SCOPED_SERVICES: usize = 100;
pub const MAX_GRANT_REASON_LEN: usize = 2_000;
const EXPIRY_SWEEP_BATCH: i64 = 500;
const MAX_EXPIRATIONS_PER_TICK: usize = 10_000;
const LEDGER_RECOVERY_BATCH: i64 = 500;
pub const INLINE_ISSUANCE_LEDGER_LIMIT: usize = 50;

pub fn available_grant(grant: &CreditGrant) -> AppResult<Credits> {
    Ok(grant
        .remaining
        .checked_sub(super::service_limits::held(grant)?)?
        .max(Credits::ZERO))
}

pub fn service_scope_applies(
    scope: &BillingServiceScope,
    service_id: Option<&str>,
    service_slug: Option<&str>,
) -> bool {
    if scope.all_services {
        return true;
    }
    match service_id {
        Some(id) if !scope.service_ids.is_empty() => scope.service_ids.iter().any(|v| v == id),
        _ => service_slug.is_some_and(|slug| scope.service_slugs.iter().any(|v| v == slug)),
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct IssueCreditGrantInput {
    // Preserve legacy retry payloads when no new consent was requested.
    #[serde(skip_serializing_if = "is_false")]
    pub allow_org_transfer: bool,
    pub amount_credits: i64,
    pub target_kind: BillingTargetKind,
    pub target_user_ids: Vec<String>,
    pub target_org_ids: Vec<String>,
    pub target_group_ids: Vec<String>,
    pub all_services: bool,
    pub service_refs: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub reason: Option<String>,
    pub granted_by: String,
    pub amount: Option<Credits>,
    pub service_limits: Vec<crate::models::credit_service_limit::CreditServiceLimitInput>,
    pub request_id: Option<String>,
}

pub(super) fn is_false(value: &bool) -> bool {
    !*value
}

pub(super) struct GrantTerms<'a> {
    pub batch_id: &'a str,
    pub amount: Credits,
    pub scope: &'a BillingServiceScope,
    pub service_limits: &'a [crate::models::credit_service_limit::CreditServiceLimit],
    pub expires_at: Option<DateTime<Utc>>,
    pub reason: Option<&'a str>,
    pub granted_by: &'a str,
}

impl GrantTerms<'_> {
    pub fn build(&self, id: String, recipient_user_id: String, now: DateTime<Utc>) -> CreditGrant {
        CreditGrant {
            id,
            batch_id: self.batch_id.into(),
            offer_id: None,
            refill_seq: 0,
            refill_origin: None,
            schedule_origin: None,
            recipient_user_id,
            target_kind: BillingTargetKind::SelectedUsers,
            target_org_ids: Vec::new(),
            target_group_ids: Vec::new(),
            amount_credits: self.amount.display_whole(),
            amount: self.amount,
            remaining: self.amount,
            reserved: Credits::ZERO,
            scope: self.scope.clone(),
            service_limits: self.service_limits.to_vec(),
            expires_at: self.expires_at,
            reason: self.reason.map(str::to_owned),
            granted_by: self.granted_by.into(),
            status: CreditGrantStatus::Active,
            issued_ledgered_at: None,
            terminal_ledgered_at: None,
            allow_org_transfer: false,
            transfer_origin: None,
            transferred_out: Credits::ZERO,
            written_off_returns: Credits::ZERO,
            terminal_amount: Credits::ZERO,
            active_settlement: None,
            created_at: now,
            updated_at: now,
            consumed_at: None,
            expired_at: None,
            revoked_at: None,
            revoke_requested_at: None,
            revoke_requested_by: None,
        }
    }
}

pub(super) async fn insert_grants(
    db: &mongodb::Database,
    grants: &[CreditGrant],
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<()> {
    let rows = db.collection::<CreditGrant>(CREDIT_GRANTS);
    let insert = rows.insert_many(grants);
    match session {
        Some(tx) => insert.session(tx).await?,
        None => insert.await?,
    };
    Ok(())
}

pub(super) async fn journal_issuance(
    db: &mongodb::Database,
    grant: &mut CreditGrant,
    now: DateTime<Utc>,
) {
    if super::ledger::record_grant_event(
        db,
        BillingLedgerEventType::GrantIssued,
        &grant.recipient_user_id,
        &grant.id,
        grant.amount,
        None,
        format!("grant-issued:{}", grant.id),
    )
    .await
    {
        match mark_issued_ledgered(db, &grant.id, now).await {
            Ok(()) => grant.issued_ledgered_at = Some(now),
            Err(error) => {
                tracing::warn!(grant_id = %grant.id, %error, "grant issuance ledger marker will retry");
            }
        }
    }
}

pub async fn issue_grants(
    db: &mongodb::Database,
    input: IssueCreditGrantInput,
) -> AppResult<Vec<CreditGrant>> {
    super::exact_migration::require_ready(db).await?;
    if input.allow_org_transfer {
        validate_org_transfer_policy(db, input.target_kind, &input.target_user_ids).await?;
    }
    if input.amount.is_none() && !(1..=MAX_GRANT_CREDITS).contains(&input.amount_credits) {
        return Err(AppError::ValidationError(format!(
            "amount_credits must be between 1 and {MAX_GRANT_CREDITS}"
        )));
    }
    let amount = input
        .amount
        .unwrap_or(Credits::from_whole(input.amount_credits));
    if amount <= Credits::ZERO || amount > Credits::from_whole(MAX_GRANT_CREDITS) {
        return Err(AppError::ValidationError(
            "Allocation amount must be positive and at most 1000000 credits".into(),
        ));
    }
    let payload = serde_json::to_string(&input).map_err(|e| AppError::Internal(e.to_string()))?;
    let previous =
        super::submissions::existing(db, &input.granted_by, input.request_id.as_deref(), &payload)
            .await?;
    let (recipients, scope, service_limits, now, batch_id) = if let Some(row) = previous {
        decode_issue_snapshot(row)?
    } else {
        validate_issue_input(&input)?;
        let recipients = resolve_recipients(
            db,
            input.target_kind,
            &input.target_user_ids,
            &input.target_org_ids,
            &input.target_group_ids,
        )
        .await?;
        if recipients.is_empty() {
            return Err(AppError::ValidationError(
                "credit grant has no eligible user recipients".into(),
            ));
        }
        let scope = resolve_service_scope(db, input.all_services, &input.service_refs).await?;
        let rules =
            super::service_limits::resolve(db, &scope, amount, &input.service_limits).await?;
        let now = Utc::now();
        if let Some(key) = input.request_id.as_deref() {
            let snapshot = doc! { "recipients": &recipients,
            "scope": bson::to_bson(&scope).map_err(|e| AppError::Internal(e.to_string()))?,
            "service_limits": bson::to_bson(&rules).map_err(|e| AppError::Internal(e.to_string()))? };
            decode_issue_snapshot(
                super::submissions::freeze(db, &input.granted_by, key, &payload, snapshot).await?,
            )?
        } else {
            (recipients, scope, rules, now, Uuid::new_v4().to_string())
        }
    };
    let reason = input
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    let retryable = input.request_id.is_some();

    let terms = GrantTerms {
        batch_id: &batch_id,
        amount,
        scope: &scope,
        service_limits: &service_limits,
        expires_at: input.expires_at,
        reason: reason.as_deref(),
        granted_by: &input.granted_by,
    };
    let mut grants: Vec<CreditGrant> = recipients
        .into_iter()
        .map(|recipient| {
            let id = if retryable {
                Uuid::new_v5(
                    &Uuid::NAMESPACE_OID,
                    format!("{batch_id}:{recipient}").as_bytes(),
                )
            } else {
                Uuid::new_v4()
            };
            let mut grant = terms.build(id.to_string(), recipient, now);
            grant.target_kind = input.target_kind;
            grant.target_org_ids = input.target_org_ids.clone();
            grant.target_group_ids = input.target_group_ids.clone();
            grant.allow_org_transfer = input.allow_org_transfer;
            grant
        })
        .collect();

    disable_org_transfer_for_org_recipients(db, &mut grants).await?;
    if retryable {
        for chunk in grants.chunks(super::schedules::DISBURSEMENT_CHUNK) {
            super::schedules::insert_grant_chunk(db, chunk).await?;
        }
    } else {
        insert_grants(db, &grants, None).await?;
    }
    // Hash-chain appends serialize on the ledger head. Keep the admin request
    // bounded for platform-wide batches; remaining grants stay deliberately
    // unspendable until recover_unledgered_events journals them.
    for grant in grants.iter_mut().take(INLINE_ISSUANCE_LEDGER_LIMIT) {
        journal_issuance(db, grant, now).await;
    }
    // Legacy requests have no stable retry identity. Preserve their original
    // successful response even if a later read would fail after the write.
    if !retryable {
        return Ok(grants);
    }
    let ids: Vec<_> = grants.iter().map(|g| g.id.as_str()).collect();
    Ok(db
        .collection::<CreditGrant>(CREDIT_GRANTS)
        .find(doc! { "_id": { "$in": ids } })
        .sort(doc! { "recipient_user_id": 1 })
        .await?
        .try_collect()
        .await?)
}

type IssueSnapshot = (
    Vec<String>,
    BillingServiceScope,
    Vec<crate::models::credit_service_limit::CreditServiceLimit>,
    DateTime<Utc>,
    String,
);
fn decode_issue_snapshot(
    row: crate::models::credit_allocation_request::CreditAllocationRequest,
) -> AppResult<IssueSnapshot> {
    #[derive(serde::Deserialize)]
    struct Snapshot {
        recipients: Vec<String>,
        scope: BillingServiceScope,
        service_limits: Vec<crate::models::credit_service_limit::CreditServiceLimit>,
    }
    let snapshot: Snapshot = bson::from_document(row.snapshot)
        .map_err(|e| AppError::Internal(format!("Allocation snapshot is invalid: {e}")))?;
    Ok((
        snapshot.recipients,
        snapshot.scope,
        snapshot.service_limits,
        row.created_at,
        row.id,
    ))
}

pub(super) async fn validate_org_transfer_policy(
    db: &mongodb::Database,
    kind: BillingTargetKind,
    recipients: &[String],
) -> AppResult<()> {
    if kind != BillingTargetKind::SelectedUsers {
        return Err(AppError::ValidationError(
            "Transferable grants require individually selected personal recipients".into(),
        ));
    }
    for chunk in recipients.chunks(500) {
        if db
            .collection::<Document>(USERS)
            .find_one(doc! {"_id":{"$in":chunk},"user_type":"org"})
            .await?
            .is_some()
        {
            return Err(AppError::ValidationError(
                "Organization recipients cannot receive transferable grants".into(),
            ));
        }
    }
    crate::services::security_readiness_service::require_serving(db, super::transfers::READINESS)
        .await
}

pub(super) async fn disable_org_transfer_for_org_recipients(
    db: &mongodb::Database,
    grants: &mut [CreditGrant],
) -> AppResult<()> {
    let ids: Vec<_> = grants
        .iter()
        .filter(|grant| grant.allow_org_transfer)
        .map(|grant| grant.recipient_user_id.clone())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let mut orgs = std::collections::HashSet::new();
    for chunk in ids.chunks(500) {
        let mut cursor = db
            .collection::<bson::Document>(USERS)
            .find(doc! {"_id":{"$in":chunk},"user_type":"org"})
            .projection(doc! {"_id":1})
            .await?;
        while let Some(user) = cursor.try_next().await? {
            if let Ok(id) = user.get_str("_id") {
                orgs.insert(id.to_owned());
            }
        }
    }
    for grant in grants {
        if orgs.contains(&grant.recipient_user_id) {
            grant.allow_org_transfer = false;
        }
    }
    Ok(())
}

pub async fn list_grants(
    db: &mongodb::Database,
    recipient_user_id: Option<&str>,
    schedule_id: Option<&str>,
    limit: i64,
    skip: u64,
) -> AppResult<(Vec<CreditGrant>, u64)> {
    let mut filter = doc! {};
    if let Some(user_id) = recipient_user_id {
        filter.insert("recipient_user_id", user_id);
    }
    if let Some(schedule_id) = schedule_id {
        filter.insert("schedule_origin.schedule_id", schedule_id);
    }
    let collection = db.collection::<CreditGrant>(CREDIT_GRANTS);
    let total = collection.count_documents(filter.clone()).await?;
    let rows = collection
        .find(filter)
        .sort(doc! { "created_at": -1, "_id": -1 })
        .skip(skip)
        .limit(limit.clamp(1, 500))
        .await?
        .try_collect()
        .await?;
    Ok((rows, total))
}

pub async fn list_active_for_user(
    db: &mongodb::Database,
    user_id: &str,
    as_of: impl Into<Option<DateTime<Utc>>>,
) -> AppResult<Vec<CreditGrant>> {
    db.collection::<CreditGrant>(CREDIT_GRANTS)
        .find(active_for_user_filter(user_id, as_of.into()))
        .sort(doc! { "created_at": 1 })
        .await?
        .try_collect()
        .await
        .map_err(Into::into)
}

pub(super) fn unexpired_filter(as_of: Option<DateTime<Utc>>) -> Document {
    let now = as_of.map_or_else(
        || Bson::String("$$NOW".into()),
        |at| Bson::DateTime(bson::DateTime::from_chrono(at)),
    );
    doc! {"$or": [
        {"expires_at": Bson::Null},
        {"$expr": {"$gt": ["$expires_at", now]}},
    ]}
}

pub(crate) fn active_for_user_filter(user_id: &str, as_of: Option<DateTime<Utc>>) -> Document {
    let mut filter = unexpired_filter(as_of);
    filter.extend(doc! {
        "recipient_user_id": user_id,
        "status": "active",
        "revoke_requested_at": Bson::Null,
        "issued_ledgered_at": { "$type": "date" },
        "remaining": { "$gt": 0_i64 },
    });
    filter
}

/// Reclaim a root allocation and every unspent one-hop contribution under
/// the same transaction. Updating the root serializes with a concurrent
/// contribution, even when the root became consumed by a full transfer.
async fn request_reclaim_tree(
    db: &mongodb::Database,
    grant_id: &str,
    actor: Option<&str>,
    immediate: bool,
) -> AppResult<(Vec<CreditGrant>, bool)> {
    use crate::services::transaction_service;
    let context = (grant_id.to_owned(), actor.map(str::to_owned));
    transaction_service::run_db_only(db, &context, |session, context| {
        let db = db.clone();
        Box::pin(async move {
            let now = bson::DateTime::now();
            let grants = db.collection::<CreditGrant>(CREDIT_GRANTS);
            grants
                .find_one(doc! {"_id": &context.0})
                .session(&mut *session)
                .await?
                .ok_or_else(|| AppError::NotFound("Credit allocation not found".into()))?;
            let mut filter = doc! {
                "$or": [{"_id": &context.0}, {"transfer_origin.source_grant_id": &context.0}],
                "status": "active"
            };
            // Immediate reclaim may not leave a partial tree. Read actual
            // holds under the same snapshot that fences the root and children.
            let mut cursor = grants.find(filter.clone()).session(&mut *session).await?;
            let mut affected = Vec::new();
            while let Some(grant) = cursor.next(&mut *session).await.transpose()? {
                if immediate
                    && (grant.reserved != Credits::ZERO || grant.active_settlement.is_some())
                {
                    return Err(AppError::BadRequest(
                        "credit grant is not active or has an in-flight settlement".into(),
                    ));
                }
                affected.push(grant);
            }
            if immediate && affected.is_empty() {
                return Err(AppError::BadRequest(
                    "credit grant is not active or has an in-flight settlement".into(),
                ));
            }
            let mut consumed = filter.clone();
            consumed.insert("status", "consumed");
            consumed.insert("reclaim_revision", doc! {"$in":[null,0_i64]});
            let fenced = grants
                .update_many(consumed, doc! {"$set":{"reclaim_revision":1_i64}})
                .session(&mut *session)
                .await?;
            if affected.is_empty() {
                return Ok((affected, fenced.modified_count > 0));
            }
            let updated = if immediate {
                grants.update_many(filter, vec![doc! {"$set":{
                    "status":"revoked","terminal_amount":"$remaining","remaining":Credits::ZERO,
                    "reserved":Credits::ZERO,"revoked_at":now,"updated_at":now
                }}]).session(&mut *session).await?
            } else {
                filter.insert("revoke_requested_at", Bson::Null);
                grants.update_many(filter, doc! {"$set":{
                    "revoke_requested_at":now,"revoke_requested_by":&context.1,"updated_at":now
                }}).session(&mut *session).await?
            };
            Ok((
                affected,
                fenced.modified_count > 0 || updated.modified_count > 0,
            ))
        })
    })
    .await
}

pub async fn revoke_grant_immediate(
    db: &mongodb::Database,
    grant_id: &str,
) -> AppResult<(CreditGrant, bool)> {
    super::exact_migration::require_ready(db).await?;
    let (affected, changed) = request_reclaim_tree(db, grant_id, None, true).await?;
    for grant in affected {
        if super::ledger::record_grant_event(
            db,
            BillingLedgerEventType::GrantRevoked,
            &grant.recipient_user_id,
            &grant.id,
            grant.remaining.max(Credits::ZERO),
            None,
            format!("grant-revoked:{}", grant.id),
        )
        .await
            && let Err(error) = mark_terminal_ledgered(db, &grant.id, Utc::now()).await
        {
            tracing::warn!(grant_id = %grant.id, %error, "grant revocation ledger marker will retry");
        }
    }
    let grant = db
        .collection::<CreditGrant>(CREDIT_GRANTS)
        .find_one(doc! {"_id":grant_id})
        .await?
        .ok_or_else(|| AppError::Internal("revoked credit grant disappeared".into()))?;
    Ok((grant, changed))
}

pub async fn request_revoke_grant(
    db: &mongodb::Database,
    grant_id: &str,
    actor: Option<&str>,
) -> AppResult<(CreditGrant, bool)> {
    super::exact_migration::require_ready(db).await?;
    let (affected, mut changed) = request_reclaim_tree(db, grant_id, actor, false).await?;
    for grant in affected {
        changed |= finalize_reclaim(db, &grant.id).await?;
    }
    let grant = db
        .collection::<CreditGrant>(CREDIT_GRANTS)
        .find_one(doc! {"_id": grant_id})
        .await?
        .ok_or_else(|| AppError::NotFound("Credit allocation not found".into()))?;
    Ok((grant, changed))
}

pub async fn finalize_reclaim(db: &mongodb::Database, grant_id: &str) -> AppResult<bool> {
    let now = Utc::now();
    let previous = db
        .collection::<CreditGrant>(CREDIT_GRANTS)
        .find_one_and_update(
            doc! { "_id": grant_id, "status": "active", "revoke_requested_at": { "$type": "date" },
            "reserved": Credits::ZERO, "active_settlement": Bson::Null },
            vec![
                doc! { "$set": { "status": "revoked", "terminal_amount": "$remaining",
                "remaining": Credits::ZERO, "revoked_at": bson::DateTime::from_chrono(now),
                "updated_at": bson::DateTime::from_chrono(now) } },
            ],
        )
        .return_document(ReturnDocument::Before)
        .await?;
    let changed = previous.is_some();
    if let Some(grant) = previous
        && super::ledger::record_grant_event(
            db,
            BillingLedgerEventType::GrantRevoked,
            &grant.recipient_user_id,
            &grant.id,
            grant.remaining.max(Credits::ZERO),
            None,
            format!("grant-revoked:{}", grant.id),
        )
        .await
    {
        mark_terminal_ledgered(db, grant_id, now).await?;
    }
    Ok(changed)
}

async fn finalize_pending_reclaims(
    db: &mongodb::Database,
    failures: &mut Failures,
) -> AppResult<u64> {
    let mut cursor = db
        .collection::<bson::Document>(CREDIT_GRANTS)
        .find(doc! {
            "status": "active", "revoke_requested_at": { "$type": "date" },
            "reserved": Credits::ZERO, "active_settlement": Bson::Null,
        })
        .limit(recovery_batch::limit(500))
        .await?;
    let mut count = 0;
    while let Some(raw) = cursor.try_next().await? {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        if failures
            .unit(async {
                let grant: CreditGrant = recovery_batch::decode(&raw)?;
                finalize_reclaim(db, &grant.id).await
            })
            .await
            .is_some()
        {
            count += 1;
        }
    }
    Ok(count)
}

pub async fn expire_due_grants(db: &mongodb::Database, now: DateTime<Utc>) -> AppResult<u64> {
    super::exact_migration::require_ready(db).await?;
    let mut failures = Failures::default();
    finalize_pending_reclaims(db, &mut failures).await?;
    let mut failed_ids = Vec::new();
    let mut expired = 0;
    let mut examined = 0;
    while examined < recovery_batch::limit(MAX_EXPIRATIONS_PER_TICK as i64) as usize {
        let batch_limit = recovery_batch::limit(EXPIRY_SWEEP_BATCH)
            .min(recovery_batch::limit(MAX_EXPIRATIONS_PER_TICK as i64) - examined as i64);
        let mut filter = doc! {
            "status": "active",
            "revoke_requested_at": Bson::Null,
            "reserved": Credits::ZERO,
            "expires_at": { "$lte": bson::DateTime::from_chrono(now) },
            "$or": [
                { "active_settlement": Bson::Null },
                { "active_settlement": { "$exists": false } },
            ],
        };
        if !failed_ids.is_empty() {
            filter.insert("_id", doc! {"$nin":&failed_ids});
        }
        let due: Vec<bson::Document> = db
            .collection::<bson::Document>(CREDIT_GRANTS)
            .find(filter)
            .sort(doc! {"expires_at":1,"_id":1})
            .limit(batch_limit)
            .await?
            .try_collect()
            .await?;
        if due.is_empty() {
            break;
        }
        examined += due.len();
        let short_batch = due.len() < batch_limit as usize;
        for raw in due {
            if !super::reconcile::continue_reconcile() {
                return failures.finish(expired);
            }
            let result: AppResult<()> = async {
                let grant: CreditGrant = recovery_batch::decode(&raw)?;
                let result = db
                    .collection::<CreditGrant>(CREDIT_GRANTS)
                    .find_one_and_update(
                        doc! {
                                "_id": &grant.id,
                                "status": "active",
                        "revoke_requested_at": Bson::Null,
                                "reserved": Credits::ZERO,
                                "expires_at": { "$lte": bson::DateTime::from_chrono(now) },
                                "$or": [
                                    { "active_settlement": Bson::Null },
                                    { "active_settlement": { "$exists": false } },
                                ],
                            },
                        vec![doc! { "$set": {
                            "status": "expired",
                            "terminal_amount": "$remaining",
                            "remaining": Credits::ZERO,
                            "reserved": Credits::ZERO,
                            "expired_at": bson::DateTime::from_chrono(now),
                            "updated_at": bson::DateTime::from_chrono(now),
                        } }],
                    )
                    .await?;
                let Some(grant) = result else {
                    return Ok(());
                };
                expired += 1;
                if super::ledger::record_grant_event(
                    db,
                    BillingLedgerEventType::GrantExpired,
                    &grant.recipient_user_id,
                    &grant.id,
                    grant.remaining.max(Credits::ZERO),
                    None,
                    format!("grant-expired:{}", grant.id),
                )
                .await
                {
                    mark_terminal_ledgered(db, &grant.id, now).await?;
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                failed_ids.push(raw.get("_id").cloned().unwrap_or(Bson::Null));
                failures.note(error);
            }
        }
        if short_batch {
            break;
        }
    }
    failures.finish(expired)
}

/// Retry grant lifecycle journal writes left pending by a process crash or a
/// transient ledger failure. Grants are not spendable until issuance is
/// ledgered; terminal mutations remain observable and retry here until their
/// corresponding immutable entry is confirmed by dedupe key.
pub async fn recover_unledgered_events(
    db: &mongodb::Database,
    now: DateTime<Utc>,
) -> AppResult<u64> {
    super::exact_migration::require_ready(db).await?;
    let grants: Vec<bson::Document> = db
        .collection::<bson::Document>(CREDIT_GRANTS)
        .find(super::recovery_indexes::pending_grant_events())
        .sort(doc! {"created_at":1,"_id":1})
        .limit(recovery_batch::limit(LEDGER_RECOVERY_BATCH))
        .await?
        .try_collect()
        .await?;
    let mut recovered = 0;
    let mut failures = Failures::default();
    for raw in grants {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        failures
            .unit(async {
                let grant: CreditGrant = recovery_batch::decode(&raw)?;
                if grant.issued_ledgered_at.is_none()
                    && grant.transfer_origin.is_none()
                    && super::ledger::record_grant_event(
                        db,
                        BillingLedgerEventType::GrantIssued,
                        &grant.recipient_user_id,
                        &grant.id,
                        grant.amount,
                        None,
                        format!("grant-issued:{}", grant.id),
                    )
                    .await
                {
                    mark_issued_ledgered(db, &grant.id, now).await?;
                    recovered += 1;
                }

                let terminal = match grant.status {
                    CreditGrantStatus::Expired => Some((
                        BillingLedgerEventType::GrantExpired,
                        grant.terminal_amount.max(Credits::ZERO),
                        format!("grant-expired:{}", grant.id),
                    )),
                    CreditGrantStatus::Revoked => Some((
                        BillingLedgerEventType::GrantRevoked,
                        grant.terminal_amount.max(Credits::ZERO),
                        format!("grant-revoked:{}", grant.id),
                    )),
                    CreditGrantStatus::Active | CreditGrantStatus::Consumed => None,
                };
                if grant.terminal_ledgered_at.is_none()
                    && let Some((event_type, amount, dedupe_key)) = terminal
                    && super::ledger::record_grant_event(
                        db,
                        event_type,
                        &grant.recipient_user_id,
                        &grant.id,
                        amount,
                        None,
                        dedupe_key,
                    )
                    .await
                {
                    mark_terminal_ledgered(db, &grant.id, now).await?;
                    recovered += 1;
                }
                Ok(())
            })
            .await;
    }
    failures.finish(recovered)
}

pub(super) async fn mark_issued_ledgered(
    db: &mongodb::Database,
    grant_id: &str,
    now: DateTime<Utc>,
) -> AppResult<()> {
    db.collection::<CreditGrant>(CREDIT_GRANTS)
        .update_one(
            doc! { "_id": grant_id },
            doc! { "$set": {
                "issued_ledgered_at": bson::DateTime::from_chrono(now),
                "updated_at": bson::DateTime::from_chrono(now),
            } },
        )
        .await?;
    Ok(())
}

async fn mark_terminal_ledgered(
    db: &mongodb::Database,
    grant_id: &str,
    now: DateTime<Utc>,
) -> AppResult<()> {
    db.collection::<CreditGrant>(CREDIT_GRANTS)
        .update_one(
            doc! { "_id": grant_id },
            doc! { "$set": {
                "terminal_ledgered_at": bson::DateTime::from_chrono(now),
                "updated_at": bson::DateTime::from_chrono(now),
            } },
        )
        .await?;
    Ok(())
}

fn validate_issue_input(input: &IssueCreditGrantInput) -> AppResult<()> {
    if input.amount.is_none() && !(1..=MAX_GRANT_CREDITS).contains(&input.amount_credits) {
        return Err(AppError::ValidationError(format!(
            "amount_credits must be between 1 and {MAX_GRANT_CREDITS}"
        )));
    }
    super::targets::validate_shape(
        input.target_kind,
        &input.target_user_ids,
        &input.target_org_ids,
        &input.target_group_ids,
    )?;
    if input.all_services && !input.service_refs.is_empty() {
        return Err(AppError::ValidationError(
            "all-services grants must not include service_refs".to_string(),
        ));
    }
    if !input.all_services
        && (input.service_refs.is_empty() || input.service_refs.len() > MAX_SCOPED_SERVICES)
    {
        return Err(AppError::ValidationError(format!(
            "service-scoped grants require 1-{MAX_SCOPED_SERVICES} services"
        )));
    }
    if input
        .reason
        .as_ref()
        .is_some_and(|reason| reason.trim().len() > MAX_GRANT_REASON_LEN)
    {
        return Err(AppError::ValidationError(format!(
            "reason must not exceed {MAX_GRANT_REASON_LEN} characters"
        )));
    }
    if input
        .expires_at
        .is_some_and(|expires_at| expires_at <= Utc::now())
    {
        return Err(AppError::ValidationError(
            "expires_at must be in the future".to_string(),
        ));
    }
    Ok(())
}

/// Resolve recipients after `validate_issue_input` has checked target shape.
pub(super) async fn resolve_recipients(
    db: &mongodb::Database,
    target_kind: BillingTargetKind,
    selected: &[String],
    orgs: &[String],
    groups: &[String],
) -> AppResult<Vec<String>> {
    if matches!(
        target_kind,
        BillingTargetKind::OrgMembers | BillingTargetKind::Groups
    ) {
        super::targets::validate_existing(db, target_kind, selected, orgs, groups).await?;
        let recipients = super::targets::member_recipients(
            db,
            target_kind,
            orgs,
            groups,
            None,
            None,
            MAX_MEMBER_RECIPIENTS + 1,
        )
        .await?;
        if recipients.len() > MAX_MEMBER_RECIPIENTS {
            return Err(AppError::ValidationError(format!(
                "credit grant exceeds {MAX_MEMBER_RECIPIENTS} resolved recipients; use a credit schedule"
            )));
        }
        return Ok(recipients);
    }
    // Billing owners are polymorphic user rows: both people and organization
    // accounts may own a wallet and consume a grant.
    let mut filter = doc! { "is_active": true };
    if target_kind == BillingTargetKind::SelectedUsers {
        filter.insert("_id", doc! { "$in": selected });
    }
    let users: Vec<User> = db
        .collection::<User>(USERS)
        .find(filter)
        .sort(doc! { "_id": 1 })
        .await?
        .try_collect()
        .await?;
    if target_kind == BillingTargetKind::SelectedUsers && users.len() != selected.len() {
        return Err(AppError::ValidationError(
            "one or more target users do not exist or are inactive".to_string(),
        ));
    }
    Ok(users.into_iter().map(|user| user.id).collect())
}

pub(super) async fn resolve_service_scope(
    db: &mongodb::Database,
    all_services: bool,
    references: &[String],
) -> AppResult<BillingServiceScope> {
    if all_services {
        return Ok(BillingServiceScope {
            all_services: true,
            service_ids: Vec::new(),
            service_slugs: Vec::new(),
        });
    }
    let normalized: std::collections::BTreeSet<&str> = references
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect();
    if normalized.len() != references.len() {
        return Err(AppError::ValidationError(
            "service_refs must be unique and non-empty".to_string(),
        ));
    }
    let values: Vec<&str> = normalized.into_iter().collect();
    let services: Vec<DownstreamService> = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find(doc! {
            "$or": [
                { "_id": { "$in": &values } },
                { "slug": { "$in": &values } },
            ]
        })
        .await?
        .try_collect()
        .await?;
    let mut resolved = std::collections::BTreeMap::new();
    for reference in values {
        // Resolve each input, rather than comparing aggregate result counts:
        // one ID can also be another row's slug. IDs remain authoritative and
        // that collision must not conceal a separate unknown reference.
        let service = services
            .iter()
            .find(|service| service.id == reference)
            .or_else(|| services.iter().find(|service| service.slug == reference))
            .ok_or_else(|| {
                AppError::ValidationError("one or more scoped services were not found".into())
            })?;
        if resolved
            .insert(service.id.clone(), service.slug.clone())
            .is_some()
        {
            return Err(AppError::ValidationError(
                "service_refs must identify distinct services, including aliases".into(),
            ));
        }
    }
    Ok(BillingServiceScope {
        all_services: false,
        service_ids: resolved.keys().cloned().collect(),
        service_slugs: resolved.into_values().collect(),
    })
}

#[cfg(test)]
mod tests {
    use crate::models::billing_ledger::{BillingLedgerEntry, COLLECTION_NAME as BILLING_LEDGER};
    use crate::models::user::{UserProfileConfig, UserType};
    use crate::test_utils::connect_test_database;

    use super::*;

    fn user(id: &str, user_type: UserType, active: bool) -> User {
        let now = Utc::now();
        User {
            execution_permission_enrollment: None,
            id: id.to_string(),
            email: format!("{id}@example.com"),
            password_hash: user_type.is_person().then(|| "hash".to_string()),
            display_name: Some(id.to_string()),
            slug: user_type.is_org().then(|| id.to_string()),
            avatar_url: None,
            email_verified: true,
            email_verification_token: None,
            email_verification_expires_at: None,
            password_reset_token: None,
            password_reset_expires_at: None,
            is_active: active,
            is_admin: false,
            is_operator: false,
            role_ids: Vec::new(),
            group_ids: Vec::new(),
            invite_code_id: None,
            mfa_enabled: false,
            social_provider: None,
            social_provider_id: None,
            user_type,
            primary_org_id: None,
            created_at: now,
            updated_at: now,
            last_login_at: None,
            profile_config: UserProfileConfig::default(),
        }
    }

    #[test]
    fn issue_validation_enforces_bounds_and_target_shape() {
        let base = IssueCreditGrantInput {
            allow_org_transfer: false,
            amount: None,
            service_limits: Vec::new(),
            request_id: None,
            amount_credits: 10,
            target_kind: BillingTargetKind::SelectedUsers,
            target_user_ids: vec!["user-1".to_string()],
            target_org_ids: Vec::new(),
            target_group_ids: Vec::new(),
            all_services: true,
            service_refs: Vec::new(),
            expires_at: Some(Utc::now() + chrono::Duration::days(1)),
            reason: Some("Launch credit".to_string()),
            granted_by: "admin-1".to_string(),
        };
        assert!(validate_issue_input(&base).is_ok());
        assert!(
            validate_issue_input(&IssueCreditGrantInput {
                amount_credits: 0,
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            validate_issue_input(&IssueCreditGrantInput {
                allow_org_transfer: false,
                target_kind: BillingTargetKind::AllUsers,
                ..base
            })
            .is_err()
        );
    }

    #[tokio::test]
    async fn all_users_grant_snapshots_active_people_and_organizations() {
        let Some(db) = connect_test_database("credit_grant_all_billing_owners").await else {
            return;
        };
        super::super::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        db.collection::<User>(USERS)
            .insert_many([
                user("person-1", UserType::Person, true),
                user("org-1", UserType::Org, true),
                user("inactive-1", UserType::Person, false),
            ])
            .await
            .expect("insert billing owners");

        let grants = issue_grants(
            &db,
            IssueCreditGrantInput {
                allow_org_transfer: false,
                amount: None,
                service_limits: Vec::new(),
                request_id: None,
                amount_credits: 25,
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: Vec::new(),
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                all_services: true,
                service_refs: Vec::new(),
                expires_at: None,
                reason: Some("Launch".to_string()),
                granted_by: "admin-1".to_string(),
            },
        )
        .await
        .expect("issue grants");

        let recipients: std::collections::BTreeSet<&str> = grants
            .iter()
            .map(|grant| grant.recipient_user_id.as_str())
            .collect();
        assert_eq!(
            recipients,
            std::collections::BTreeSet::from(["org-1", "person-1"])
        );
        assert_eq!(
            db.collection::<BillingLedgerEntry>(BILLING_LEDGER)
                .count_documents(doc! { "movement": "grant_issued" })
                .await
                .expect("count grant ledger entries"),
            2
        );
    }

    #[tokio::test]
    async fn large_batch_defers_activation_until_ledger_recovery() {
        let Some(db) = connect_test_database("credit_grant_deferred_activation").await else {
            return;
        };
        super::super::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        let users: Vec<User> = (0..=INLINE_ISSUANCE_LEDGER_LIMIT)
            .map(|index| user(&format!("owner-{index:03}"), UserType::Person, true))
            .collect();
        db.collection::<User>(USERS)
            .insert_many(users)
            .await
            .expect("insert billing owners");

        let grants = issue_grants(
            &db,
            IssueCreditGrantInput {
                allow_org_transfer: false,
                amount: None,
                service_limits: Vec::new(),
                request_id: None,
                amount_credits: 10,
                target_kind: BillingTargetKind::AllUsers,
                target_user_ids: Vec::new(),
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                all_services: true,
                service_refs: Vec::new(),
                expires_at: None,
                reason: Some("large launch batch".to_string()),
                granted_by: "admin-1".to_string(),
            },
        )
        .await
        .expect("issue large batch");

        assert_eq!(grants.len(), INLINE_ISSUANCE_LEDGER_LIMIT + 1);
        assert_eq!(
            grants
                .iter()
                .filter(|grant| grant.issued_ledgered_at.is_some())
                .count(),
            INLINE_ISSUANCE_LEDGER_LIMIT
        );
        let pending_owner = grants
            .iter()
            .find(|grant| grant.issued_ledgered_at.is_none())
            .expect("one deferred grant")
            .recipient_user_id
            .clone();
        assert!(
            list_active_for_user(&db, &pending_owner, Utc::now())
                .await
                .expect("list pending owner's grants")
                .is_empty(),
            "a deferred grant must remain unspendable"
        );

        assert_eq!(
            recover_unledgered_events(&db, Utc::now())
                .await
                .expect("recover deferred issuance"),
            1
        );
        assert_eq!(
            list_active_for_user(&db, &pending_owner, Utc::now())
                .await
                .expect("list activated grants")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn expiry_and_revocation_preserve_in_flight_reservations() {
        let Some(db) = connect_test_database("credit_grant_expiry_and_revoke").await else {
            return;
        };
        super::super::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        let now = Utc::now();
        let due = CreditGrant {
            service_limits: Vec::new(),
            revoke_requested_at: None,
            revoke_requested_by: None,
            id: "grant-due".to_string(),
            batch_id: "batch-1".to_string(),
            offer_id: None,
            refill_seq: 0,
            refill_origin: None,
            schedule_origin: None,
            recipient_user_id: "owner-1".to_string(),
            target_kind: BillingTargetKind::SelectedUsers,
            target_org_ids: Vec::new(),
            target_group_ids: Vec::new(),
            amount_credits: 2,
            amount: crate::models::credits::Credits::from_micros(2 * CREDIT_MICROS),
            remaining: crate::models::credits::Credits::from_micros(2 * CREDIT_MICROS),
            reserved: Credits::ZERO,
            scope: BillingServiceScope {
                all_services: true,
                service_ids: Vec::new(),
                service_slugs: Vec::new(),
            },
            expires_at: Some(now),
            reason: None,
            granted_by: "admin-1".to_string(),
            status: CreditGrantStatus::Active,
            issued_ledgered_at: Some(now),
            terminal_ledgered_at: None,
            allow_org_transfer: false,
            transfer_origin: None,
            transferred_out: crate::models::credits::Credits::ZERO,
            written_off_returns: crate::models::credits::Credits::ZERO,
            terminal_amount: Credits::ZERO,
            active_settlement: None,
            created_at: now - chrono::Duration::days(1),
            updated_at: now,
            consumed_at: None,
            expired_at: None,
            revoked_at: None,
        };
        let mut reserved = due.clone();
        reserved.id = "grant-reserved".to_string();
        reserved.expires_at = Some(now - chrono::Duration::seconds(1));
        reserved.reserved = crate::models::credits::Credits::from_micros(CREDIT_MICROS);
        db.collection::<CreditGrant>(CREDIT_GRANTS)
            .insert_many([due, reserved])
            .await
            .expect("insert grants");

        assert_eq!(expire_due_grants(&db, now).await.expect("expire grants"), 1);
        assert!(revoke_grant_immediate(&db, "grant-reserved").await.is_err());
        let due = db
            .collection::<CreditGrant>(CREDIT_GRANTS)
            .find_one(doc! { "_id": "grant-due" })
            .await
            .expect("find due grant")
            .expect("due grant exists");
        let reserved = db
            .collection::<CreditGrant>(CREDIT_GRANTS)
            .find_one(doc! { "_id": "grant-reserved" })
            .await
            .expect("find reserved grant")
            .expect("reserved grant exists");

        assert_eq!(due.status, CreditGrantStatus::Expired);
        assert_eq!(
            due.remaining,
            crate::models::credits::Credits::from_micros(0)
        );
        assert_eq!(
            due.terminal_amount,
            crate::models::credits::Credits::from_micros(2 * CREDIT_MICROS)
        );
        assert_eq!(reserved.status, CreditGrantStatus::Active);
        assert_eq!(
            reserved.remaining,
            crate::models::credits::Credits::from_micros(2 * CREDIT_MICROS)
        );
    }

    #[tokio::test]
    async fn expiry_sweep_processes_more_than_one_legacy_batch() {
        let Some(db) = connect_test_database("credit_grant_expiry_budget_loop").await else {
            return;
        };
        super::super::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        let now = Utc::now();
        let grant_count = EXPIRY_SWEEP_BATCH as usize + 1;
        let grants: Vec<CreditGrant> = (0..grant_count)
            .map(|index| CreditGrant {
                service_limits: Vec::new(),
                revoke_requested_at: None,
                revoke_requested_by: None,
                id: format!("grant-expiry-budget-{index:04}"),
                batch_id: "batch-expiry-budget".to_string(),
                offer_id: None,
                refill_seq: 0,
                refill_origin: None,
                schedule_origin: None,
                recipient_user_id: format!("owner-expiry-budget-{index:04}"),
                target_kind: BillingTargetKind::SelectedUsers,
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                amount_credits: 1,
                amount: crate::models::credits::Credits::from_micros(CREDIT_MICROS),
                remaining: crate::models::credits::Credits::from_micros(CREDIT_MICROS),
                reserved: Credits::ZERO,
                scope: BillingServiceScope {
                    all_services: true,
                    service_ids: Vec::new(),
                    service_slugs: Vec::new(),
                },
                expires_at: Some(now),
                reason: None,
                granted_by: "admin-1".to_string(),
                status: CreditGrantStatus::Active,
                issued_ledgered_at: Some(now),
                terminal_ledgered_at: None,
                allow_org_transfer: false,
                transfer_origin: None,
                transferred_out: crate::models::credits::Credits::ZERO,
                written_off_returns: crate::models::credits::Credits::ZERO,
                terminal_amount: Credits::ZERO,
                active_settlement: None,
                created_at: now - chrono::Duration::days(1),
                updated_at: now,
                consumed_at: None,
                expired_at: None,
                revoked_at: None,
            })
            .collect();
        db.collection::<CreditGrant>(CREDIT_GRANTS)
            .insert_many(grants)
            .await
            .expect("insert due grants across expiry batches");

        assert_eq!(
            expire_due_grants(&db, now)
                .await
                .expect("expire all due grants in one tick"),
            grant_count as u64
        );
        assert_eq!(
            db.collection::<CreditGrant>(CREDIT_GRANTS)
                .count_documents(doc! { "status": "expired" })
                .await
                .expect("count expired grants"),
            grant_count as u64
        );
    }

    #[tokio::test]
    async fn reconcile_recovers_missing_issue_and_terminal_ledger_entries() {
        let Some(db) = connect_test_database("credit_grant_ledger_recovery").await else {
            return;
        };
        super::super::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
            super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        ));
        let now = Utc::now();
        db.collection::<CreditGrant>(CREDIT_GRANTS)
            .insert_one(CreditGrant {
                service_limits: Vec::new(),
                revoke_requested_at: None,
                revoke_requested_by: None,
                id: "grant-ledger-recovery".to_string(),
                batch_id: "batch-ledger-recovery".to_string(),
                offer_id: None,
                refill_seq: 0,
                refill_origin: None,
                schedule_origin: None,
                recipient_user_id: "owner-ledger-recovery".to_string(),
                target_kind: BillingTargetKind::SelectedUsers,
                target_org_ids: Vec::new(),
                target_group_ids: Vec::new(),
                amount_credits: 3,
                amount: crate::models::credits::Credits::from_micros(3 * CREDIT_MICROS),
                remaining: crate::models::credits::Credits::from_micros(0),
                reserved: Credits::ZERO,
                scope: BillingServiceScope {
                    all_services: true,
                    service_ids: Vec::new(),
                    service_slugs: Vec::new(),
                },
                expires_at: None,
                reason: Some("recovery".to_string()),
                granted_by: "admin-1".to_string(),
                status: CreditGrantStatus::Revoked,
                issued_ledgered_at: None,
                terminal_ledgered_at: None,
                allow_org_transfer: false,
                transfer_origin: None,
                transferred_out: crate::models::credits::Credits::ZERO,
                written_off_returns: crate::models::credits::Credits::ZERO,
                terminal_amount: crate::models::credits::Credits::from_micros(2_500_000),
                active_settlement: None,
                created_at: now - chrono::Duration::minutes(1),
                updated_at: now,
                consumed_at: None,
                expired_at: None,
                revoked_at: Some(now),
            })
            .await
            .expect("insert recovery grant");

        assert_eq!(
            recover_unledgered_events(&db, now)
                .await
                .expect("recover grant ledger"),
            2
        );
        let recovered = db
            .collection::<CreditGrant>(CREDIT_GRANTS)
            .find_one(doc! { "_id": "grant-ledger-recovery" })
            .await
            .expect("find recovered grant")
            .expect("recovered grant exists");
        assert_eq!(
            recovered
                .issued_ledgered_at
                .map(|value| value.timestamp_millis()),
            Some(now.timestamp_millis())
        );
        assert_eq!(
            recovered
                .terminal_ledgered_at
                .map(|value| value.timestamp_millis()),
            Some(now.timestamp_millis())
        );
        let entries: Vec<BillingLedgerEntry> = db
            .collection::<BillingLedgerEntry>(BILLING_LEDGER)
            .find(doc! { "reference_id": "grant-ledger-recovery" })
            .await
            .expect("find recovery ledger entries")
            .try_collect()
            .await
            .expect("collect recovery ledger entries");
        assert_eq!(entries.len(), 2);
        let revoked = entries
            .iter()
            .find(|entry| entry.movement.as_deref() == Some("grant_revoked"))
            .expect("revocation entry");
        assert_eq!(revoked.postings[0].amount, Credits::from_micros(2_500_000));
    }
}
