//! Admin-authored producer authority for the existing CMA catalog service.
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};

use crate::{
    errors::{AppError, AppResult},
    models::{
        credits::Credits,
        downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService},
        sandbox_billing::WINDOW_COLLECTION,
        sandbox_billing_settings::{COLLECTION_NAME as SETTINGS, SandboxBillingSettings},
        sandbox_usage::prepaid_policy::{COLLECTION_NAME as PREPAID_POLICIES, PrepaidPolicy},
        service_account::{COLLECTION_NAME as ACCOUNTS, ServiceAccount, ServiceAccountPurpose},
    },
    services::audit_service::{self, AuditActor},
};

pub const CMA_SLUG: &str = "cma";

pub async fn resolve_service(db: &Database) -> AppResult<DownstreamService> {
    let mut services: Vec<DownstreamService> = db
        .collection::<DownstreamService>(SERVICES)
        .find(doc! {"slug": CMA_SLUG, "is_active": true})
        .limit(2)
        .await?
        .try_collect()
        .await?;
    if services.len() != 1 {
        return Err(AppError::BillingProviderUnavailable(
            "CMA catalog service is missing or ambiguous".into(),
        ));
    }
    let service = services.pop().unwrap();
    super::sandbox_runtime::uuid(&service.id)?;
    Ok(service)
}

pub async fn load(db: &Database, service_id: &str) -> AppResult<Option<SandboxBillingSettings>> {
    Ok(db
        .collection::<SandboxBillingSettings>(SETTINGS)
        .find_one(doc! {"_id": service_id})
        .await?)
}

pub async fn for_producer(db: &Database, producer_id: &str) -> AppResult<SandboxBillingSettings> {
    let mut settings: Vec<SandboxBillingSettings> = db
        .collection::<SandboxBillingSettings>(SETTINGS)
        .find(doc! {"authorized_producer_service_account_id": producer_id})
        .limit(2)
        .await?
        .try_collect()
        .await?;
    if settings.len() != 1 {
        return Err(AppError::Forbidden(
            "Sandbox billing requires an authorized producer".into(),
        ));
    }
    Ok(settings.pop().unwrap())
}

#[derive(Default)]
pub struct StandingUpdate {
    pub receiver: Option<Option<String>>,
    pub limit: Option<Option<Credits>>,
}

/// The largest buffer of the version in effect and of every scheduled one.
/// Publication also writes the settings row, so both see the same versions.
async fn required_buffer(
    db: &Database,
    service_id: &str,
    session: &mut ClientSession,
) -> AppResult<Option<Credits>> {
    let now = Utc::now().timestamp_millis();
    let mut versions = db
        .collection::<PrepaidPolicy>(PREPAID_POLICIES)
        .find(doc! {"service_id":service_id})
        .sort(doc! {"revision":-1})
        .session(&mut *session)
        .await?;
    let mut required: Option<Credits> = None;
    while let Some(version) = versions.next(session).await.transpose()? {
        required = required.max(Some(version.buffer_credits));
        if version.effective_at_ms <= now {
            break;
        }
    }
    Ok(required)
}

pub async fn update(
    db: &Database,
    service_id: &str,
    producer_id: Option<&str>,
    expected_revision: i64,
    standing: StandingUpdate,
    actor: &AuditActor,
    key: &[u8],
) -> AppResult<SandboxBillingSettings> {
    super::sandbox_runtime::uuid(service_id)?;
    if let Some(id) = producer_id {
        super::sandbox_runtime::uuid(id)?;
    }
    let service = resolve_service(db).await?;
    if service.id != service_id {
        return Err(AppError::ValidationError(
            "Sandbox billing settings belong to the active CMA service".into(),
        ));
    }
    let mut session = db.client().start_session().await?;
    session.start_transaction().await?;
    let settings = db.collection::<SandboxBillingSettings>(SETTINGS);
    let current = settings
        .find_one(doc! {"_id": service_id})
        .session(&mut session)
        .await?;
    let revision = current.as_ref().map_or(0, |s| s.revision);
    if revision != expected_revision {
        return Err(AppError::Conflict(
            "Sandbox settings changed; reload before saving".into(),
        ));
    }
    let previous = current
        .as_ref()
        .and_then(|s| s.authorized_producer_service_account_id.as_deref());
    let old_receiver = current
        .as_ref()
        .and_then(|s| s.standing_receiver_client_id.as_deref());
    let old_limit = current.as_ref().and_then(|s| s.standing_low_limit_credits);
    let receiver = standing
        .receiver
        .unwrap_or_else(|| old_receiver.map(str::to_owned));
    let limit = standing.limit.unwrap_or(old_limit);
    if let Some(current) = current.as_ref().filter(|_| {
        previous == producer_id && receiver.as_deref() == old_receiver && limit == old_limit
    }) {
        return Ok(current.clone());
    }
    if limit.is_some_and(|v| v <= Credits::ZERO) {
        return Err(AppError::ValidationError(
            "Standing limit must be positive".into(),
        ));
    }
    // Without a limit there is no receiver either, so switching off always works.
    if let Some(value) = limit.filter(|_| limit != old_limit)
        && let Some(buffer) = required_buffer(db, service_id, &mut session).await?
        && value < buffer
    {
        return Err(AppError::ValidationError(format!(
            "The low credit limit must cover the prepaid buffer of {buffer} credits"
        )));
    }
    if let Some(client) = receiver.as_deref() {
        super::sandbox_runtime::uuid(client)?;
        if producer_id.is_none()
            || limit.is_none()
            || !crate::services::identity_event_service::receiver_active(db, &mut session, client)
                .await?
        {
            return Err(AppError::ValidationError(
                "Standing requires an active receiver, producer and limit".into(),
            ));
        }
    }
    // Both publication and admission touch this row. Changing the pin cannot
    // race a newly funded window and strand its retained evidence.
    let changed = db.collection::<Document>(SERVICES).update_one(
        doc! {"_id": service_id, "slug": CMA_SLUG, "is_active": true, "updated_at": bson::DateTime::from_chrono(service.updated_at)},
        doc! {"$inc": {"sandbox_billing_revision": 1_i64}},
    ).session(&mut session).await?;
    if changed.matched_count != 1 {
        return Err(AppError::Conflict(
            "CMA service changed; reload before saving".into(),
        ));
    }
    if let Some(old) = previous.filter(|_| previous != producer_id)
        && db
            .collection::<Document>(WINDOW_COLLECTION)
            .find_one(doc! {"producer_id": old, "finalized_at": bson::Bson::Null})
            .session(&mut session)
            .await?
            .is_some()
    {
        return Err(AppError::Conflict("Submit evidence for funded Sandbox windows before changing the producer; rotate the existing account's credentials for continuity".into()));
    }
    if let Some(id) = producer_id.filter(|_| previous != producer_id || receiver.is_some()) {
        let account = db
            .collection::<ServiceAccount>(ACCOUNTS)
            .find_one(doc! {"_id": id, "is_active": true})
            .session(&mut session)
            .await?
            .ok_or_else(|| {
                AppError::ValidationError(
                    "Sandbox producer must be an active service account".into(),
                )
            })?;
        let mut scopes = account.allowed_scopes.split_whitespace();
        let paid_windows = scopes
            .clone()
            .any(|scope| scope == super::sandbox_runtime::WRITE_SCOPE);
        let raw_reads = scopes
            .clone()
            .any(|scope| scope == super::sandbox_usage::READ_SCOPE);
        let raw_writes = scopes.any(|scope| scope == super::sandbox_usage::WRITE_SCOPE);
        if account.purpose != ServiceAccountPurpose::General
            || (receiver.is_some() && !raw_reads)
            || !(paid_windows || raw_reads && raw_writes)
        {
            return Err(AppError::ValidationError(
                "Sandbox producer requires General purpose and the supported Sandbox scopes".into(),
            ));
        }
        if settings
            .find_one(
                doc! {"_id": {"$ne": service_id}, "authorized_producer_service_account_id": id},
            )
            .session(&mut session)
            .await?
            .is_some()
        {
            return Err(AppError::Conflict(
                "Sandbox producer already belongs to another service".into(),
            ));
        }
        // The pin grants arbitrary-owner producer authority. Only platform
        // admins may subsequently manage this account, including its secret.
        db.collection::<Document>(ACCOUNTS).update_one(doc! {"_id": id}, doc! {"$set": {"platform_protected": true}, "$inc": {"sandbox_billing_revision": 1_i64}})
            .session(&mut session).await?;
    }
    let next = SandboxBillingSettings {
        service_id: service_id.into(),
        authorized_producer_service_account_id: producer_id.map(str::to_owned),
        standing_receiver_client_id: receiver,
        standing_low_limit_credits: limit,
        selected_policy_id: current
            .as_ref()
            .and_then(|settings| settings.selected_policy_id.clone()),
        revision: revision
            .checked_add(1)
            .ok_or_else(|| AppError::Conflict("Sandbox settings revision exhausted".into()))?,
        updated_at: Utc::now(),
    };
    settings
        .replace_one(doc! {"_id": service_id}, &next)
        .upsert(true)
        .session(&mut session)
        .await?;
    if old_receiver.is_some() && next.standing_receiver_client_id.is_none() {
        // The single CMA receiver serves all crossings. Preserve every
        // published period, including those needed by late disk facts.
        db.collection::<Document>(crate::models::billing_wallet::COLLECTION_NAME)
            .update_many(
                doc! {"cma_crossing":{"$exists":true}},
                doc! {"$unset":{"cma_crossing":""}},
            )
            .session(&mut session)
            .await?;
    }
    audit_service::log_actor_event_in_session(db, &mut session, key, actor, "sandbox_billing_producer_updated", serde_json::json!({
        "previous_receiver": old_receiver, "receiver": next.standing_receiver_client_id,
        "previous_limit": old_limit, "limit": limit,
        "service_id": service_id, "before": previous, "after": producer_id, "revision": next.revision,
    })).await?;
    session.commit_transaction().await?;
    Ok(next)
}

/// Shared by policy preview and publication. Both amounts include the maximum
/// tax and segment rounding. Lag includes reporting, transit and pending work.
/// Stop time includes a retried pause. Round the two delays up separately.
pub fn minimum_prepaid_buffer(
    quota: u32,
    peak_per_minute: Credits,
    max_fact: Credits,
    lag_ms: u64,
    stop_ms: u64,
) -> AppResult<Credits> {
    if quota == 0
        || peak_per_minute <= Credits::ZERO
        || max_fact <= Credits::ZERO
        || lag_ms == 0
        || stop_ms == 0
    {
        return Err(AppError::ValidationError(
            "Sandbox buffer inputs must be positive".into(),
        ));
    }
    let minutes = lag_ms.div_ceil(60_000) + stop_ms.div_ceil(60_000);
    let too_large = || AppError::ValidationError("The prepaid buffer is too large".into());
    let minutes = i64::try_from(minutes).map_err(|_| too_large())?;
    let exposure = peak_per_minute
        .checked_mul(i64::from(quota))
        .and_then(|peak| peak.checked_mul(minutes))
        .map_err(|_| too_large())?;
    Ok(max_fact.max(exposure))
}

#[cfg(test)]
#[test]
fn buffer_uses_one_quota_rounded_lag_and_stop_including_retry() {
    let rate: Credits = "0.009064704".parse().unwrap();
    assert_eq!(
        minimum_prepaid_buffer(10, rate, rate, 300_000, 120_001).unwrap(),
        "0.72517632".parse::<Credits>().unwrap()
    );
    let large = Credits::from_whole(1);
    assert_eq!(minimum_prepaid_buffer(1, rate, large, 1, 1).unwrap(), large);
    assert_eq!(
        minimum_prepaid_buffer(1, rate, rate, 60_001, 60_001).unwrap(),
        rate.checked_mul(4).unwrap()
    );
    assert!(minimum_prepaid_buffer(0, rate, rate, 1, 1).is_err());
    assert!(
        minimum_prepaid_buffer(
            u32::MAX,
            Credits::from_whole(i64::MAX),
            rate,
            u64::MAX,
            u64::MAX
        )
        .is_err()
    );
}
