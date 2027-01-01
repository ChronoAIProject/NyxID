//! Personal-to-organization credit contributions. Grant movements and their
//! receipt commit with the journal and both account checkpoints.
use chrono::{DateTime, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_credit_transfer::{
            BillingCreditTransfer, COLLECTION_NAME as TRANSFERS, CreditTransferSourceKind,
            CreditTransferStatus, CreditTransferTriggerKind,
        },
        billing_target::BillingTargetKind,
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        credit_grant::{
            COLLECTION_NAME as GRANTS, CreditGrant, CreditGrantStatus, CreditGrantTransferOrigin,
        },
        credits::Credits,
        org_membership::{COLLECTION_NAME as MEMBERSHIPS, OrgMembership, OrgRole},
        user::{COLLECTION_NAME as USERS, User},
    },
    services::{org_membership_authority, transaction_service},
};

pub const FLAG: &str = "experimental:org-credit-funding";
pub const READINESS: &str = "billing:org-credit-funding-v1";

#[derive(Clone, Debug)]
pub struct TransferInput {
    pub destination_org_id: String,
    pub source_kind: CreditTransferSourceKind,
    pub source_grant_id: Option<String>,
    pub amount: Credits,
    pub idempotency_key: String,
    pub note: Option<String>,
}

pub fn validate_input(input: &mut TransferInput) -> AppResult<()> {
    if input.amount <= Credits::ZERO
        || input.amount > Credits::from_whole(super::grants::MAX_GRANT_CREDITS)
    {
        return Err(AppError::ValidationError(
            "Transfer amount must be positive and at most 1000000 credits".into(),
        ));
    }
    Uuid::parse_str(&input.destination_org_id)
        .map_err(|_| AppError::ValidationError("destination_org_id must be a UUID".into()))?;
    match (input.source_kind, input.source_grant_id.as_deref()) {
        (CreditTransferSourceKind::Grant, Some(id)) => {
            Uuid::parse_str(id)
                .map_err(|_| AppError::ValidationError("source_grant_id must be a UUID".into()))?;
        }
        (CreditTransferSourceKind::Wallet, None) => {}
        _ => {
            return Err(AppError::ValidationError(
                "Select exactly one eligible funding source".into(),
            ));
        }
    }
    if !(8..=128).contains(&input.idempotency_key.len())
        || !input
            .idempotency_key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_:.".contains(&c))
    {
        return Err(AppError::ValidationError("Invalid idempotency key".into()));
    }
    input.note = input
        .note
        .take()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if input.note.as_ref().is_some_and(|s| s.chars().count() > 280) {
        return Err(AppError::ValidationError(
            "Transfer note must be at most 280 characters".into(),
        ));
    }
    Ok(())
}

pub(super) fn new_transfer(
    actor: &str,
    input: &TransferInput,
    now: DateTime<Utc>,
) -> BillingCreditTransfer {
    let id = Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("billing-credit-transfer:{actor}:{}", input.idempotency_key).as_bytes(),
    )
    .to_string();
    let canonical = serde_json::json!([
        actor,
        input.destination_org_id,
        input.source_kind,
        input.source_grant_id,
        input.amount.to_string(),
        input.note
    ]);
    let request_fingerprint = hex::encode(Sha256::digest(canonical.to_string()));
    BillingCreditTransfer {
        id,
        idempotency_key: input.idempotency_key.clone(),
        request_fingerprint,
        trigger_kind: CreditTransferTriggerKind::Manual,
        funding_link_id: None,
        funding_link_revision: None,
        funding_link_period_start: None,
        actor_user_id: actor.into(),
        source_owner_id: actor.into(),
        destination_owner_id: input.destination_org_id.clone(),
        source_kind: input.source_kind,
        source_grant_id: input.source_grant_id.clone(),
        destination_grant_id: None,
        amount: input.amount,
        status: CreditTransferStatus::Pending,
        provider_input: None,
        provider_receipt: None,
        lease_until: None,
        processing_token: None,
        recovery_attempts: 0,
        note: input.note.clone(),
        grant_expires_at: None,
        grant_scope: None,
        grant_has_service_limits: false,
        failure_code: None,
        failure_message: None,
        created_at: now,
        updated_at: now,
        completed_at: None,
    }
}

pub async fn check_rollout(db: &Database, actor: &str, org: &str, role: OrgRole) -> AppResult<()> {
    use crate::services::feature_flag_service as flags;
    if !flags::personal_flag_enabled(db, actor, FLAG).await?
        || !flags::resolve_enabled_features(db, org, actor, role)
            .await?
            .iter()
            .any(|key| key == FLAG)
        || !flags::resolve_enabled_features(db, org, "", OrgRole::Member)
            .await?
            .iter()
            .any(|key| key == FLAG)
        || !flags::billing_rollout_enabled(db, actor, actor).await?
        || !flags::resolve_enabled_features(db, org, "", OrgRole::Member)
            .await?
            .iter()
            .any(|key| key == flags::BILLING_FLAG_KEY)
    {
        return Err(AppError::Forbidden(
            "Organization credit funding is unavailable".into(),
        ));
    }
    crate::services::security_readiness_service::require_serving(db, READINESS).await?;
    super::exact_migration::require_ready(db).await
}

pub async fn member_role(db: &Database, actor: &str, org: &str) -> AppResult<OrgRole> {
    let member = db.collection::<User>(USERS)
        .find_one(doc! {"_id":actor,"user_type":{"$ne":"org"},"is_active":true,"platform_personal_deleting":{"$ne":true}})
        .await?;
    let destination = db.collection::<User>(USERS)
        .find_one(doc! {"_id":org,"user_type":"org","is_active":true,"platform_personal_deleting":{"$ne":true},"credit_funding_deleting":{"$ne":true}})
        .await?;
    let membership = crate::services::org_service::get_active_membership(db, org, actor).await?;
    match (member, destination, membership) {
        (Some(_), Some(_), Some(row)) if row.role.can_proxy() => Ok(row.role),
        _ => Err(AppError::Forbidden(
            "Active organization membership is required".into(),
        )),
    }
}

pub(super) async fn fence_authority(
    db: &Database,
    session: &mut ClientSession,
    actor: &str,
    org: &str,
    admin: bool,
) -> AppResult<()> {
    org_membership_authority::fence_live_member(db, actor, session).await?;
    org_membership_authority::fence_org(db, org, session).await?;
    let destination = db.collection::<User>(USERS)
        .find_one(doc! {"_id":org,"user_type":"org","is_active":true,"platform_personal_deleting":{"$ne":true},"credit_funding_deleting":{"$ne":true}})
        .session(&mut *session).await?;
    let membership = db
        .collection::<OrgMembership>(MEMBERSHIPS)
        .find_one(doc! {"org_user_id":org,"member_user_id":actor,"revoked_at":null})
        .session(&mut *session)
        .await?;
    if destination.is_none()
        || !membership.is_some_and(|row| row.role.can_proxy() && (!admin || row.role.can_admin()))
    {
        return Err(AppError::Forbidden(
            "Active organization membership is required".into(),
        ));
    }
    Ok(())
}

pub fn wallet_ready(wallet: &BillingWallet) -> bool {
    !wallet.is_suspended()
        && wallet.lago_wallet_id.is_some()
        && wallet.lago_subscription_id.is_some()
}

pub(super) async fn require_destination_wallet(
    db: &Database,
    session: &mut ClientSession,
    org: &str,
) -> AppResult<()> {
    let wallet = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"owner_id":org})
        .session(&mut *session)
        .await?;
    if let Some(wallet) = wallet.filter(wallet_ready) {
        // Serialize with suspension, provisioning, and deletion. The update
        // has no financial effect and does not alter the balance timestamp.
        let result = db
            .collection::<Document>(WALLETS)
            .update_one(
                doc! {"_id":wallet.id},
                doc! {"$inc":{"funding_authority_revision":1_i64}},
            )
            .session(&mut *session)
            .await?;
        if result.matched_count == 1 {
            return Ok(());
        }
    }
    Err(AppError::Conflict(
        "Organization wallet is unavailable".into(),
    ))
}

pub fn grant_eligible(grant: &CreditGrant, now: DateTime<Utc>, _org: &str) -> bool {
    grant.target_kind == BillingTargetKind::SelectedUsers
        && grant.allow_org_transfer
        && grant.transfer_origin.is_none()
        && grant.status == CreditGrantStatus::Active
        && grant.issued_ledgered_at.is_some()
        && grant.revoke_requested_at.is_none()
        && grant.active_settlement.is_none()
        && grant.expires_at.is_none_or(|expiry| expiry > now)
}

pub(super) async fn move_grant_in_session(
    db: &Database,
    session: &mut ClientSession,
    transfer: &mut BillingCreditTransfer,
    now: DateTime<Utc>,
    allow_capped: bool,
) -> AppResult<()> {
    let source_id = transfer
        .source_grant_id
        .as_deref()
        .ok_or_else(|| AppError::ValidationError("Grant source is required".into()))?;
    let grants = db.collection::<CreditGrant>(GRANTS);
    let source = grants
        .find_one(doc! {"_id":source_id,"recipient_user_id":&transfer.source_owner_id})
        .session(&mut *session)
        .await?
        .filter(|grant| grant_eligible(grant, now, &transfer.destination_owner_id))
        .ok_or_else(|| AppError::Conflict("Grant is unavailable for transfer".into()))?;
    if transfer.amount > super::grants::available_grant(&source)? {
        return Err(AppError::ValidationError(
            "Transfer exceeds available grant credits".into(),
        ));
    }
    if !source.service_limits.is_empty() && !allow_capped {
        return Err(AppError::Conflict(
            "Credit allocation policies are unavailable".into(),
        ));
    }
    if !source.service_limits.is_empty()
        && (source
            .service_limits
            .iter()
            .any(|rule| rule.reserved != Credits::ZERO)
            || source.reserved != Credits::ZERO
            || transfer.amount != source.remaining
            || super::service_limits::realizable(&source)? <= Credits::ZERO)
    {
        return Err(AppError::ValidationError(
            "Grants with service limits require a full remaining transfer with no holds".into(),
        ));
    }
    let remaining = source.remaining.checked_sub(transfer.amount)?;
    let transferred = source.transferred_out.checked_add(transfer.amount)?;
    let now_bson = bson::DateTime::from_chrono(now);
    let mut updates =
        doc! {"remaining":remaining,"transferred_out":transferred,"updated_at":now_bson};
    if remaining == Credits::ZERO {
        updates.insert("status", "consumed");
        updates.insert("consumed_at", now_bson);
    }
    let result = grants.update_one(
        doc! {"_id":source_id,"status":"active","revoke_requested_at":null,"active_settlement":null,
            "remaining":source.remaining,"reserved":source.reserved,"allow_org_transfer":true},
        doc! {"$set":updates}
    ).session(&mut *session).await?;
    if result.matched_count != 1 {
        return Err(AppError::Conflict(
            "Grant changed during transfer; retry".into(),
        ));
    }
    let destination_id = Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        format!("credit-transfer-grant:{}", transfer.id).as_bytes(),
    )
    .to_string();
    let mut destination = source.clone();
    destination.id = destination_id.clone();
    destination.schedule_origin = None;
    destination.batch_id = transfer.id.clone();
    destination.recipient_user_id = transfer.destination_owner_id.clone();
    destination.target_kind = BillingTargetKind::SelectedUsers;
    destination.target_org_ids.clear();
    destination.target_group_ids.clear();
    destination.amount = transfer.amount;
    destination.amount_credits = transfer.amount.display_whole();
    destination.remaining = transfer.amount;
    destination.reserved = Credits::ZERO;
    for rule in &mut destination.service_limits {
        rule.limit = super::service_limits::rule_available(rule)?.min(transfer.amount);
        rule.reserved = Credits::ZERO;
        rule.consumed = Credits::ZERO;
    }
    destination.allow_org_transfer = false;
    destination.transferred_out = Credits::ZERO;
    destination.written_off_returns = Credits::ZERO;
    destination.transfer_origin = Some(CreditGrantTransferOrigin {
        transfer_id: transfer.id.clone(),
        source_grant_id: source.id.clone(),
        donor_user_id: transfer.source_owner_id.clone(),
        transferred_at: now,
    });
    destination.created_at = now;
    destination.updated_at = now;
    destination.issued_ledgered_at = Some(now);
    grants
        .insert_one(&destination)
        .session(&mut *session)
        .await?;
    super::ledger::append_in_session(
        db,
        session,
        super::ledger::exact_entry(
            &transfer.destination_owner_id,
            &transfer.id,
            "credit_transfer_grant",
            format!("credit-transfer:{}:grant", transfer.id),
            super::ledger::transfer(
                format!("grant:{destination_id}"),
                format!("grant:{}", source.id),
                transfer.amount,
            ),
            None,
        ),
    )
    .await?;
    transfer.destination_grant_id = Some(destination_id);
    transfer.grant_expires_at = source.expires_at;
    transfer.grant_scope = Some(source.scope);
    transfer.grant_has_service_limits = !source.service_limits.is_empty();
    transfer.status = CreditTransferStatus::Completed;
    transfer.updated_at = now;
    transfer.completed_at = Some(now);
    Ok(())
}

/// Ledger sequence collisions are definite transaction aborts. Retrying the
/// whole database-only operation gives it a fresh journal/account snapshot.
pub(super) async fn run_ledger_transaction<C: Sync, R: Send + 'static, F>(
    db: &Database,
    context: &C,
    mut operation: F,
) -> AppResult<R>
where
    F: Send
        + for<'a> FnMut(&'a mut ClientSession, &'a C) -> futures::future::BoxFuture<'a, AppResult<R>>,
{
    for attempt in 0..16 {
        match transaction_service::run_db_only(db, context, &mut operation).await {
            Err(AppError::DatabaseError(error))
                if super::ledger::is_duplicate_key_error(&error) && attempt < 15 =>
            {
                continue;
            }
            result => return result,
        }
    }
    unreachable!()
}

pub async fn submit_grant(
    db: &Database,
    actor: &str,
    mut input: TransferInput,
    allow_capped: bool,
) -> AppResult<(BillingCreditTransfer, bool)> {
    validate_input(&mut input)?;
    if input.source_kind != CreditTransferSourceKind::Grant {
        return Err(AppError::ValidationError("Grant source required".into()));
    }
    let candidate = new_transfer(actor, &input, Utc::now());
    super::exact_migration::require_ready(db).await?;
    let durable = transaction_service::durable_database(db);
    run_ledger_transaction(&durable, &candidate, |session, candidate| {
        let db = durable.clone();
        Box::pin(async move {
            let collection = db.collection::<BillingCreditTransfer>(TRANSFERS);
            if let Some(existing) = collection
                .find_one(doc! {"_id":&candidate.id})
                .session(&mut *session)
                .await?
            {
                if existing.request_fingerprint != candidate.request_fingerprint {
                    return Err(AppError::Conflict(
                        "Idempotency key was used for different transfer settings".into(),
                    ));
                }
                return Ok((existing, true));
            }
            fence_authority(
                &db,
                session,
                &candidate.actor_user_id,
                &candidate.destination_owner_id,
                false,
            )
            .await?;
            require_destination_wallet(&db, session, &candidate.destination_owner_id).await?;
            let mut transfer = candidate.clone();
            move_grant_in_session(&db, session, &mut transfer, Utc::now(), allow_capped).await?;
            collection
                .insert_one(&transfer)
                .session(&mut *session)
                .await?;
            Ok((transfer, false))
        })
    })
    .await
}

#[cfg(test)]
mod tests;

pub mod wallet;

pub(crate) async fn guard_owner_departure_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
) -> AppResult<()> {
    let active = db
        .collection::<BillingCreditTransfer>(TRANSFERS)
        .find_one(doc! {
            "$or":[{"source_owner_id":owner},{"destination_owner_id":owner}],
            "status":{"$in":["pending","source_held","provider_committed","manual_review_required"]}
        })
        .session(&mut *session)
        .await?;
    if active.is_some() {
        return Err(AppError::Conflict(
            "Wait for outstanding credit transfer recovery before deleting this account".into(),
        ));
    }
    Ok(())
}
