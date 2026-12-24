//! Explicit donor and organization consent. Replenishment moves value into
//! the organization through the same accounting operation as a contribution.
use crate::services::job_health::mongo::DbJob;
use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};
use uuid::Uuid;

use super::{
    periods::{RecurringUtcPeriod, recurring_utc_window},
    transfers::{self, TransferInput},
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_credit_transfer::{
            BillingCreditTransfer, COLLECTION_NAME as TRANSFERS, CreditTransferSourceKind,
            CreditTransferTriggerKind,
        },
        billing_funding_link::{
            BillingFundingLink, COLLECTION_NAME as LINKS, FundingLinkPeriodKind, FundingLinkStatus,
        },
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant},
        credits::Credits,
        org_membership::OrgRole,
    },
    services::transaction_service,
};

#[derive(Clone, Debug)]
pub struct LinkTerms {
    pub allowed_source_kinds: Vec<CreditTransferSourceKind>,
    pub threshold: Credits,
    pub replenish_amount: Credits,
    pub period_kind: Option<FundingLinkPeriodKind>,
    pub period_limit: Option<Credits>,
    pub total_limit: Credits,
    pub expires_at: Option<DateTime<Utc>>,
    pub cooldown_secs: i64,
}

impl LinkTerms {
    pub fn validate(&self, now: DateTime<Utc>) -> AppResult<()> {
        let max = Credits::from_whole(10_000_000);
        if self.allowed_source_kinds.is_empty()
            || self.allowed_source_kinds.len() > 2
            || (self.allowed_source_kinds.len() == 2
                && self.allowed_source_kinds[0] == self.allowed_source_kinds[1])
        {
            return Err(AppError::ValidationError(
                "Select one or more distinct funding sources".into(),
            ));
        }
        if self.threshold < Credits::ZERO
            || self.threshold > max
            || self.replenish_amount <= Credits::ZERO
            || self.replenish_amount > Credits::from_whole(1_000_000)
            || self.total_limit < self.replenish_amount
            || self.total_limit > max
            || self.period_kind.is_some() != self.period_limit.is_some()
            || self
                .period_limit
                .is_some_and(|n| n < self.replenish_amount || n > self.total_limit)
            || self.expires_at.is_some_and(|expiry| expiry <= now)
            || !(60..=86400).contains(&self.cooldown_secs)
        {
            return Err(AppError::ValidationError(
                "Invalid replenishment threshold, limits, expiry, or cooldown".into(),
            ));
        }
        if self
            .allowed_source_kinds
            .contains(&CreditTransferSourceKind::Wallet)
            && self.replenish_amount.pico() % 10_000_000_000 != 0
        {
            return Err(AppError::ValidationError(
                "Wallet contributions require increments of 0.01 credits".into(),
            ));
        }
        Ok(())
    }
}

fn period_start(kind: Option<FundingLinkPeriodKind>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    kind.map(|kind| {
        recurring_utc_window(
            match kind {
                FundingLinkPeriodKind::Daily => RecurringUtcPeriod::Daily,
                FundingLinkPeriodKind::Weekly => RecurringUtcPeriod::Weekly,
                FundingLinkPeriodKind::Monthly => RecurringUtcPeriod::Monthly,
            },
            now,
        )
        .start
    })
}

pub async fn create(
    db: &Database,
    actor: &str,
    org: &str,
    terms: LinkTerms,
    attach_now: bool,
) -> AppResult<BillingFundingLink> {
    let now = Utc::now();
    terms.validate(now)?;
    let role = transfers::member_role(db, actor, org).await?;
    transfers::check_rollout(db, actor, org, role).await?;
    let link = BillingFundingLink {
        id: Uuid::new_v4().to_string(),
        org_id: org.into(),
        donor_user_id: actor.into(),
        revision: 1,
        consent_revision: 1,
        status: if attach_now {
            FundingLinkStatus::Active
        } else {
            FundingLinkStatus::PendingOrgApproval
        },
        paused_by_donor: false,
        paused_by_org: false,
        allowed_source_kinds: terms.allowed_source_kinds,
        threshold: terms.threshold,
        replenish_amount: terms.replenish_amount,
        period_kind: terms.period_kind,
        period_limit: terms.period_limit,
        total_limit: terms.total_limit,
        expires_at: terms.expires_at,
        cooldown_secs: terms.cooldown_secs,
        total_reserved: Credits::ZERO,
        total_transferred: Credits::ZERO,
        current_period_start: period_start(terms.period_kind, now),
        current_period_reserved: Credits::ZERO,
        current_period_transferred: Credits::ZERO,
        active_replenishment_transfer_id: None,
        last_replenished_at: None,
        last_attempt_at: None,
        last_failure_code: None,
        consented_at: now,
        consented_by: actor.into(),
        org_approved_at: attach_now.then_some(now),
        org_approved_by: attach_now.then(|| actor.to_owned()),
        revoked_at: None,
        revoked_by: None,
        revoked_reason: None,
        created_at: now,
        updated_at: now,
    };
    transaction_service::run_db_only(db, &link, |session, link| {
        let db = db.clone();
        Box::pin(async move {
            transfers::fence_authority(&db, session, &link.donor_user_id, &link.org_id, attach_now)
                .await?;
            transfers::require_destination_wallet(&db, session, &link.org_id).await?;
            let collection = db.collection::<BillingFundingLink>(LINKS);
            if collection
                 .find_one(doc! {"org_id":&link.org_id,"donor_user_id":&link.donor_user_id,"status":{"$ne":"revoked"}})
                .session(&mut *session)
                .await?
                .is_some()
            {
                return Err(AppError::Conflict(
                    "An organization funding link already exists".into(),
                ));
            }
            if attach_now && collection.find_one(doc! {"org_id":&link.org_id,"status":{"$in":["active","paused"]}})
                .session(&mut *session).await?.is_some() {
                return Err(AppError::Conflict("An accepted funding link already exists".into()));
            }
            collection.insert_one(link).session(&mut *session).await?;
            Ok(link.clone())
        })
    })
    .await
}

pub async fn get(db: &Database, id: &str) -> AppResult<BillingFundingLink> {
    db.collection::<BillingFundingLink>(LINKS)
        .find_one(doc! {"_id":id})
        .await?
        .ok_or_else(|| AppError::NotFound("Funding link not found".into()))
}

pub async fn list(
    db: &Database,
    actor: &str,
    org: Option<&str>,
) -> AppResult<Vec<BillingFundingLink>> {
    let filter = if let Some(org) = org {
        if transfers::member_role(db, actor, org).await? != OrgRole::Admin {
            return Err(AppError::Forbidden(
                "Organization administrator is required".into(),
            ));
        }
        doc! {"org_id":org}
    } else {
        doc! {"donor_user_id":actor}
    };
    db.collection::<BillingFundingLink>(LINKS)
        .find(filter)
        .sort(doc! {"updated_at":-1})
        .limit(100)
        .await?
        .try_collect()
        .await
        .map_err(Into::into)
}

pub async fn labels(
    db: &Database,
    links: &[BillingFundingLink],
) -> AppResult<std::collections::HashMap<String, String>> {
    let ids: Vec<_> = links
        .iter()
        .flat_map(|link| [&link.org_id, &link.donor_user_id])
        .collect();
    let mut cursor = db
        .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .find(doc! {"_id":{"$in":ids}})
        .await?;
    let mut labels = std::collections::HashMap::new();
    while let Some(user) = cursor.try_next().await? {
        let label = user.display_name.unwrap_or_else(|| {
            if user.user_type == crate::models::user::UserType::Org {
                user.id.clone()
            } else {
                user.email.clone()
            }
        });
        labels.insert(user.id, label);
    }
    Ok(labels)
}

pub async fn attach(
    db: &Database,
    actor: &str,
    id: &str,
    consent_revision: i64,
) -> AppResult<BillingFundingLink> {
    let existing = get(db, id).await?;
    let role = transfers::member_role(db, actor, &existing.org_id).await?;
    if role != OrgRole::Admin {
        return Err(AppError::Forbidden(
            "Organization administrator is required".into(),
        ));
    }
    transfers::check_rollout(db, actor, &existing.org_id, role).await?;
    let actor_owned = actor.to_owned();
    transaction_service::run_db_only(db, &existing, |session, existing| {
        let db = db.clone();
        let actor = actor_owned.clone();
        Box::pin(async move {
            let actor = actor.as_str();
            transfers::fence_authority(&db,session,actor,&existing.org_id,true).await?;
            transfers::fence_authority(&db,session,&existing.donor_user_id,&existing.org_id,false).await?;
            transfers::require_destination_wallet(&db,session,&existing.org_id).await?;
            let links = db.collection::<BillingFundingLink>(LINKS);
            if links.find_one(doc! {"org_id":&existing.org_id,"status":{"$in":["active","paused"]}})
                .session(&mut *session).await?.is_some() {
                return Err(AppError::Conflict("An accepted funding link already exists".into()));
            }
            links.find_one_and_update(doc! {"_id":&existing.id,"status":"pending_org_approval","consent_revision":consent_revision},
                doc! {"$set":{"status":"active","paused_by_donor":false,"paused_by_org":false,"org_approved_by":actor,"org_approved_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()},"$inc":{"revision":1_i64}})
                .return_document(mongodb::options::ReturnDocument::After).session(&mut *session).await?
                .ok_or_else(|| AppError::Conflict("Funding consent changed; review the current terms".into()))
        })
    }).await
}

pub async fn disconnect(
    db: &Database,
    actor: &str,
    id: &str,
    revision: i64,
) -> AppResult<BillingFundingLink> {
    let existing = get(db, id).await?;
    let actor_owned = actor.to_owned();
    transaction_service::run_db_only(db, &existing, |session, existing| {
        let db = db.clone();
        let actor = actor_owned.clone();
        Box::pin(async move {
            let actor = actor.as_str();
            if existing.donor_user_id != actor {
                transfers::fence_authority(&db,session,actor,&existing.org_id,true).await?;
            } else {
                crate::services::org_membership_authority::fence_live_member(&db,actor,session).await?;
            }
            db.collection::<BillingFundingLink>(LINKS).find_one_and_update(
                doc! {"_id":&existing.id,"revision":revision,"status":{"$ne":"revoked"}},
                doc! {"$set":{"status":"revoked","revoked_at":bson::DateTime::now(),"revoked_by":actor,
                    "revoked_reason":"disconnected","updated_at":bson::DateTime::now()},"$inc":{"revision":1_i64}}
            ).return_document(mongodb::options::ReturnDocument::After).session(&mut *session).await?
                .ok_or_else(|| AppError::Conflict("Funding link changed; reload before disconnecting".into()))
        })
    }).await
}

/// Donor membership and person lifecycle changes close future contributions
/// inside the transaction that removes their authority.
pub(crate) async fn revoke_in_session(
    db: &Database,
    session: &mut ClientSession,
    mut filter: Document,
    reason: &str,
) -> AppResult<()> {
    filter.insert("status", doc! {"$ne":"revoked"});
    db.collection::<BillingFundingLink>(LINKS).update_many(filter,doc! {"$set":{
        "status":"revoked","revoked_at":bson::DateTime::now(),"revoked_reason":reason,"updated_at":bson::DateTime::now()
    },"$inc":{"revision":1_i64}}).session(session).await?;
    Ok(())
}

fn budget(link: &mut BillingFundingLink, now: DateTime<Utc>) -> AppResult<Credits> {
    let start = period_start(link.period_kind, now);
    if start != link.current_period_start {
        if link.current_period_reserved != Credits::ZERO {
            return Err(AppError::Conflict(
                "Funding contribution is still completing".into(),
            ));
        }
        link.current_period_start = start;
        link.current_period_transferred = Credits::ZERO;
    }
    let total = link
        .total_limit
        .checked_sub(link.total_transferred)?
        .checked_sub(link.total_reserved)?;
    let period = link
        .period_limit
        .map(|limit| {
            limit
                .checked_sub(link.current_period_transferred)?
                .checked_sub(link.current_period_reserved)
        })
        .transpose()?;
    Ok(period
        .map_or(total, |period| total.min(period))
        .max(Credits::ZERO)
        .min(link.replenish_amount))
}

async fn replenish_grant(
    db: &Database,
    candidate: &BillingFundingLink,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let role = transfers::member_role(db, &candidate.donor_user_id, &candidate.org_id).await?;
    transfers::check_rollout(db, &candidate.donor_user_id, &candidate.org_id, role).await?;
    transfers::run_ledger_transaction(db, candidate, |session, candidate| {
        let db = db.clone();
        Box::pin(async move {
            transfers::fence_authority(
                &db,
                session,
                &candidate.donor_user_id,
                &candidate.org_id,
                false,
            )
            .await?;
            transfers::require_destination_wallet(&db, session, &candidate.org_id).await?;
            let links = db.collection::<BillingFundingLink>(LINKS);
            let Some(mut link) = links
                .find_one(doc! {"_id":&candidate.id,"status":"active",
                "revision":candidate.revision,"active_replenishment_transfer_id":null})
                .session(&mut *session)
                .await?
            else {
                return Ok(());
            };
            if link.expires_at.is_some_and(|expiry| expiry <= now)
                || link
                    .last_attempt_at
                    .is_some_and(|at| at + Duration::seconds(link.cooldown_secs) > now)
            {
                return Ok(());
            }
            let grants = db.collection::<CreditGrant>(GRANTS);
            let unrestricted = doc! {"status":"active","issued_ledgered_at":{"$type":"date"},
            "revoke_requested_at":null,"active_settlement":null,"remaining":{"$gt":0},
            "scope.all_services":true,"service_limits":{"$in":[[],null]},
            "$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::from_chrono(now)}}]};
            let available = destination_spendable(&db, &link.org_id, now, Some(&mut *session))
                .await?
                .ok_or_else(|| AppError::Conflict("Organization wallet is unavailable".into()))?;
            if available >= link.threshold {
                links.update_one(doc! {"_id":&link.id,"revision":link.revision,"status":"active"},
                    doc! {"$set":{"last_attempt_at":bson::DateTime::from_chrono(now),"last_failure_code":null}})
                    .session(&mut *session).await?;
                return Ok(());
            }
            let maximum = budget(&mut link, now)?;
            link.last_attempt_at = Some(now);
            link.updated_at = now;
            if maximum == Credits::ZERO {
                link.last_failure_code = Some("limit_reached".into());
            } else if link
                .allowed_source_kinds
                .contains(&CreditTransferSourceKind::Grant)
            {
                let mut donor_filter = unrestricted;
                donor_filter.insert("recipient_user_id", &link.donor_user_id);
                donor_filter.insert("allow_org_transfer", true);
                donor_filter.insert("transfer_origin", bson::Bson::Null);
                let mut cursor = grants.find(donor_filter).session(&mut *session).await?;
                let mut selected = None::<(CreditGrant, Credits)>;
                while let Some(grant) = cursor.next(&mut *session).await.transpose()? {
                    if !transfers::grant_eligible(&grant, now, &link.org_id) {
                        continue;
                    }
                    let value = super::grants::available_grant(&grant)?;
                    if value > Credits::ZERO
                        && selected.as_ref().is_none_or(|(current, _)| {
                            match (grant.expires_at, current.expires_at) {
                                (Some(a), Some(b)) => a < b,
                                (Some(_), None) => true,
                                _ => false,
                            }
                        })
                    {
                        selected = Some((grant, value));
                    }
                }
                if let Some((grant, available)) = selected {
                    let amount = maximum.min(available);
                    let mut transfer = transfers::new_transfer(
                        &link.donor_user_id,
                        &TransferInput {
                            destination_org_id: link.org_id.clone(),
                            source_kind: CreditTransferSourceKind::Grant,
                            source_grant_id: Some(grant.id),
                            amount,
                            idempotency_key: Uuid::new_v4().to_string(),
                            note: None,
                        },
                        now,
                    );
                    transfer.trigger_kind = CreditTransferTriggerKind::LinkedAuto;
                    transfer.funding_link_id = Some(link.id.clone());
                    transfer.funding_link_revision = Some(link.revision);
                    transfer.funding_link_period_start = link.current_period_start;
                    transfers::move_grant_in_session(&db, session, &mut transfer, now,false).await?;
                    db.collection::<BillingCreditTransfer>(TRANSFERS)
                        .insert_one(&transfer)
                        .session(&mut *session)
                        .await?;
                    link.total_transferred = link.total_transferred.checked_add(amount)?;
                    if link.period_kind.is_some() {
                        link.current_period_transferred =
                            link.current_period_transferred.checked_add(amount)?;
                    }
                    link.last_replenished_at = Some(now);
                    link.last_failure_code = None;
                } else {
                    link.last_failure_code =
                        Some("funding_source_insufficient_or_unavailable".into());
                }
            } else {
                link.last_failure_code = Some("funding_source_insufficient_or_unavailable".into());
            }
            links
                .replace_one(
                    doc! {"_id":&link.id,"revision":link.revision,"status":"active"},
                    &link,
                )
                .session(&mut *session)
                .await?;
            Ok(())
        })
    })
    .await
}

async fn destination_spendable(
    db: &Database,
    org: &str,
    now: DateTime<Utc>,
    mut session: Option<&mut ClientSession>,
) -> AppResult<Option<Credits>> {
    let wallets = db.collection::<BillingWallet>(WALLETS);
    let wallet = match session.as_deref_mut() {
        Some(session) => {
            wallets
                .find_one(doc! {"owner_id":org})
                .session(session)
                .await?
        }
        None => wallets.find_one(doc! {"owner_id":org}).await?,
    };
    let Some(wallet) = wallet.filter(transfers::wallet_ready) else {
        return Ok(None);
    };
    let mut available = wallet.available_credits()?.max(Credits::ZERO);
    let grants = db.collection::<CreditGrant>(GRANTS);
    let filter = doc! {"recipient_user_id":org,"status":"active",
    "issued_ledgered_at":{"$type":"date"},"revoke_requested_at":null,"scope.all_services":true,
    "service_limits":{"$in":[[],null]},"$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::from_chrono(now)}}]};
    if let Some(session) = session {
        let mut cursor = grants.find(filter).session(&mut *session).await?;
        while let Some(grant) = cursor.next(&mut *session).await.transpose()? {
            available = available.checked_add(super::grants::available_grant(&grant)?)?;
        }
    } else {
        let mut cursor = grants.find(filter).await?;
        while let Some(grant) = cursor.try_next().await? {
            available = available.checked_add(super::grants::available_grant(&grant)?)?;
        }
    }
    Ok(Some(available))
}

async fn record_attempt(
    db: &Database,
    link: &BillingFundingLink,
    now: DateTime<Utc>,
    failure: Option<&str>,
) -> AppResult<()> {
    db.collection::<BillingFundingLink>(LINKS)
        .update_one(
            doc! {"_id":&link.id,"revision":link.revision,"status":"active","active_replenishment_transfer_id":null},
            doc! {"$set":{"last_attempt_at":bson::DateTime::from_chrono(now),"last_failure_code":failure}},
        )
        .await?;
    Ok(())
}

pub async fn reconcile(
    db: &Database,
    lago: Option<&dyn super::lago_client::LagoApi>,
    now: DateTime<Utc>,
) -> AppResult<()> {
    super::exact_migration::require_ready(db).await?;
    let durable = transaction_service::durable_database(db);
    let db = &durable;
    let links = db.collection::<BillingFundingLink>(LINKS);
    let mut cursor=links.find(doc! {"status":"active","active_replenishment_transfer_id":null,
        "$or":[{"last_attempt_at":null},{"$expr":{"$lte":[{"$add":["$last_attempt_at",{"$multiply":["$cooldown_secs",1000]}]},bson::DateTime::from_chrono(now)]}}]})
        .sort(doc! {"last_attempt_at":1,"_id":1}).limit(50).await?;
    while let Some(link) = cursor.try_next().await? {
        if !super::reconcile::continue_reconcile() {
            break;
        }
        let Some(_claim) = crate::services::shutdown::process().background() else {
            break;
        };
        let result=async {
            let role=transfers::member_role(db,&link.donor_user_id,&link.org_id).await?;
            transfers::check_rollout(db,&link.donor_user_id,&link.org_id,role).await?;
            if link.expires_at.is_some_and(|expiry|expiry<=now) {
                links.update_one(doc! {"_id":&link.id,"revision":link.revision,"status":"active","active_replenishment_transfer_id":null},
                    doc! {"$set":{"status":"revoked","revoked_at":bson::DateTime::from_chrono(now),"revoked_reason":"expired"},"$inc":{"revision":1_i64}}).await?;
                return Ok(());
            }
            let Some(available) = destination_spendable(db, &link.org_id, now, None).await? else {
                return record_attempt(db, &link, now, Some("destination_unavailable")).await;
            };
            if available >= link.threshold {
                return record_attempt(db, &link, now, None).await;
            }
            // Evaluate the frozen priority list. A wallet attempt can be
            // omitted when no compatible spendable bought funds exist.
            for kind in &link.allowed_source_kinds {
                match kind {
                    CreditTransferSourceKind::Wallet => {
                        if let Some(lago)=lago && replenish_wallet(db,lago,&link,now).await? {
                            return Ok(());
                        }
                    }
                    CreditTransferSourceKind::Grant => {
                        let candidates=super::grants::list_active_for_user(db,&link.donor_user_id,now).await?;
                        if candidates.iter().any(|grant|transfers::grant_eligible(grant,now,&link.org_id) &&
                            grant.scope.all_services && grant.service_limits.is_empty() &&
                            super::grants::available_grant(grant).is_ok_and(|value|value>Credits::ZERO)) {
                            return replenish_grant(db,&link,now).await;
                        }
                    }
                }
            }
            links.update_one(doc! {"_id":&link.id,"revision":link.revision,"status":"active","active_replenishment_transfer_id":null},
                doc! {"$set":{"last_attempt_at":bson::DateTime::from_chrono(now),"last_failure_code":"funding_source_insufficient_or_unavailable"}}).await?;
            Ok::<(),AppError>(())
        }.await;
        if let Err(error) = result {
            tracing::warn!(link_id=%link.id,%error,"Organization funding replenishment deferred");
            links.update_one(doc! {"_id":&link.id,"revision":link.revision,"status":"active","active_replenishment_transfer_id":null},
                doc! {"$set":{"last_attempt_at":bson::DateTime::from_chrono(now),"last_failure_code":"funding_source_insufficient_or_unavailable"}}).await?;
        }
    }
    Ok(())
}

pub fn spawn(db: Database, lago: Option<std::sync::Arc<dyn super::lago_client::LagoApi>>) {
    crate::services::shutdown::process().spawn_recurring(DbJob::FundingLinks, async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let Some(_work) = crate::services::shutdown::process()
                .tick(&mut interval)
                .await
            else {
                break;
            };
            if let Err(error) = reconcile(&db, lago.as_deref(), Utc::now()).await {
                tracing::warn!(%error,"Organization funding sweep deferred");
            }
            if let Some(lago) = &lago
                && let Err(error) = transfers::wallet::recover(&db, lago.as_ref(), Utc::now()).await
            {
                tracing::warn!(%error,"Credit transfer recovery sweep deferred");
            }
        }
    });
}

pub async fn update(
    db: &Database,
    actor: &str,
    id: &str,
    revision: i64,
    terms: LinkTerms,
    attach_now: bool,
) -> AppResult<BillingFundingLink> {
    terms.validate(Utc::now())?;
    let existing = get(db, id).await?;
    if existing.donor_user_id != actor {
        return Err(AppError::Forbidden(
            "Only the donor can change funding consent".into(),
        ));
    }
    let role = transfers::member_role(db, actor, &existing.org_id).await?;
    transfers::check_rollout(db, actor, &existing.org_id, role).await?;
    let context = (existing, terms);
    transaction_service::run_db_only(db, &context, |session, context| {
        let db = db.clone();
        Box::pin(async move {
            let (existing, terms) = context;
            transfers::fence_authority(
                &db,
                session,
                &existing.donor_user_id,
                &existing.org_id,
                attach_now,
            )
            .await?;
            let links = db.collection::<BillingFundingLink>(LINKS);
            let Some(mut live) = links
                .find_one(
                    doc! {"_id":&existing.id,"revision":revision,"status":{"$ne":"revoked"},
                    "active_replenishment_transfer_id":null},
                )
                .session(&mut *session)
                .await?
            else {
                return Err(AppError::Conflict(
                    "Funding link changed or is completing a transfer".into(),
                ));
            };
            if attach_now {
                transfers::require_destination_wallet(&db, session, &existing.org_id).await?;
                if links.find_one(doc! {"org_id":&existing.org_id,"_id":{"$ne":&existing.id},"status":{"$in":["active","paused"]}})
                    .session(&mut *session).await?.is_some() {
                    return Err(AppError::Conflict("An accepted funding link already exists".into()));
                }
            }
            let now = Utc::now();
            if terms.total_limit < live.total_transferred
                || terms
                    .period_limit
                    .is_some_and(|limit| limit < live.current_period_transferred)
            {
                return Err(AppError::ValidationError(
                    "New limits cannot be lower than existing contributions".into(),
                ));
            }
            // A changed recurrence can grant a fresh budget within a current
            // period. Require a new link for period-kind changes after use.
            if live.period_kind != terms.period_kind && live.total_transferred > Credits::ZERO {
                return Err(AppError::Conflict(
                    "Period type cannot change after contributions have completed".into(),
                ));
            }
            live.allowed_source_kinds = terms.allowed_source_kinds.clone();
            live.threshold = terms.threshold;
            live.replenish_amount = terms.replenish_amount;
            live.period_kind = terms.period_kind;
            live.period_limit = terms.period_limit;
            live.total_limit = terms.total_limit;
            live.expires_at = terms.expires_at;
            live.cooldown_secs = terms.cooldown_secs;
            live.revision += 1;
            live.consent_revision += 1;
            live.consented_at = now;
            live.status = if attach_now { FundingLinkStatus::Active } else { FundingLinkStatus::PendingOrgApproval };
            live.paused_by_donor=false;
            live.paused_by_org=false;
            live.org_approved_at = attach_now.then_some(now);
            live.org_approved_by = attach_now.then(|| existing.donor_user_id.clone());
            live.updated_at = now;
            links
                .replace_one(doc! {"_id":&live.id,"revision":revision}, &live)
                .session(&mut *session)
                .await?;
            Ok(live)
        })
    })
    .await
}

pub async fn set_paused(
    db: &Database,
    actor: &str,
    id: &str,
    revision: i64,
    paused: bool,
) -> AppResult<BillingFundingLink> {
    let existing = get(db, id).await?;
    if !paused {
        let role = transfers::member_role(db, actor, &existing.org_id).await?;
        transfers::check_rollout(db, actor, &existing.org_id, role).await?;
        let donor_role =
            transfers::member_role(db, &existing.donor_user_id, &existing.org_id).await?;
        transfers::check_rollout(db, &existing.donor_user_id, &existing.org_id, donor_role).await?;
    }
    let actor = actor.to_owned();
    transaction_service::run_db_only(db,&existing,|session,existing| {
        let db=db.clone();
        let actor=actor.clone();
        Box::pin(async move {
            let donor=actor==existing.donor_user_id;
            let admin=if donor {
                let membership=db.collection::<crate::models::org_membership::OrgMembership>(crate::models::org_membership::COLLECTION_NAME)
                    .find_one(doc! {"org_user_id":&existing.org_id,"member_user_id":&actor,"revoked_at":null})
                    .session(&mut *session).await?;
                let admin=membership.is_some_and(|row|row.role.can_admin());
                if admin {
                    transfers::fence_authority(&db,session,&actor,&existing.org_id,true).await?;
                } else {
                    crate::services::org_membership_authority::fence_live_member(&db,&actor,session).await?;
                }
                admin
            } else {
                transfers::fence_authority(&db,session,&actor,&existing.org_id,true).await?;
                true
            };
            let links=db.collection::<BillingFundingLink>(LINKS);
            let mut live=links.find_one(doc! {"_id":&existing.id,"revision":revision,"status":{"$in":["active","paused"]}})
                .session(&mut *session).await?.ok_or_else(||AppError::Conflict("Funding status changed; reload the link".into()))?;
            if live.status==FundingLinkStatus::Paused && !live.paused_by_donor && !live.paused_by_org {
                // A paused row from an earlier build carries no party identity.
                live.paused_by_donor=true;live.paused_by_org=true;
            }
            if !paused {
                transfers::fence_authority(&db,session,&live.donor_user_id,&live.org_id,false).await?;
                transfers::require_destination_wallet(&db,session,&live.org_id).await?;
                if !(donor && live.paused_by_donor || admin && live.paused_by_org) {
                    return Err(AppError::Conflict("Only the party that paused funding can resume it".into()));
                }
            }
            if donor { live.paused_by_donor=paused; }
            if admin { live.paused_by_org=paused; }
            live.status=if live.paused_by_donor || live.paused_by_org {FundingLinkStatus::Paused}else{FundingLinkStatus::Active};
            live.revision+=1;
            live.updated_at=Utc::now();
            links.replace_one(doc! {"_id":&live.id,"revision":revision},&live).session(&mut *session).await?;
            Ok(live)
        })
    }).await
}

pub(super) async fn reserve_wallet_link_in_session(
    db: &Database,
    session: &mut ClientSession,
    transfer: &mut BillingCreditTransfer,
) -> AppResult<bool> {
    let links = db.collection::<BillingFundingLink>(LINKS);
    let mut link = links
        .find_one(
            doc! {"_id":&transfer.funding_link_id,"revision":transfer.funding_link_revision,
            "status":"active","active_replenishment_transfer_id":null},
        )
        .session(&mut *session)
        .await?
        .ok_or_else(|| AppError::Conflict("Funding link consent changed".into()))?;
    let now = Utc::now();
    if link.donor_user_id != transfer.source_owner_id
        || link.org_id != transfer.destination_owner_id
        || !link
            .allowed_source_kinds
            .contains(&CreditTransferSourceKind::Wallet)
        || link.expires_at.is_some_and(|expiry| expiry <= now)
        || link
            .last_attempt_at
            .is_some_and(|at| at + Duration::seconds(link.cooldown_secs) > now)
        || transfer.amount > budget(&mut link, now)?
    {
        return Err(AppError::Conflict(
            "Funding link no longer authorizes this amount".into(),
        ));
    }
    // Source selection outside this transaction is advisory. Confirm the
    // recipient really needs replenishment in the live financial snapshot.
    transfers::require_destination_wallet(db, session, &link.org_id).await?;
    let available = destination_spendable(db, &link.org_id, now, Some(&mut *session))
        .await?
        .ok_or_else(|| AppError::Conflict("Destination unavailable".into()))?;
    if available >= link.threshold {
        links.update_one(doc! {"_id":&link.id,"revision":link.revision,"status":"active"},
            doc! {"$set":{"last_attempt_at":bson::DateTime::from_chrono(now),"last_failure_code":null}})
            .session(&mut *session).await?;
        return Ok(false);
    }
    link.total_reserved = link.total_reserved.checked_add(transfer.amount)?;
    if link.period_kind.is_some() {
        link.current_period_reserved = link.current_period_reserved.checked_add(transfer.amount)?;
    }
    transfer.funding_link_period_start = link.current_period_start;
    link.active_replenishment_transfer_id = Some(transfer.id.clone());
    link.last_attempt_at = Some(now);
    link.updated_at = now;
    links
        .replace_one(
            doc! {"_id":&link.id,"revision":link.revision,"status":"active"},
            &link,
        )
        .session(&mut *session)
        .await?;
    Ok(true)
}

pub(super) async fn finish_wallet_link_in_session(
    db: &Database,
    session: &mut ClientSession,
    transfer: &BillingCreditTransfer,
    committed: bool,
) -> AppResult<()> {
    let links = db.collection::<BillingFundingLink>(LINKS);
    let mut link = links
        .find_one(
            doc! {"_id":&transfer.funding_link_id,"active_replenishment_transfer_id":&transfer.id},
        )
        .session(&mut *session)
        .await?
        .ok_or_else(|| AppError::Internal("Funding link hold disappeared".into()))?;
    if link.total_reserved < transfer.amount
        || link.current_period_start != transfer.funding_link_period_start
    {
        return Err(AppError::Internal(
            "Funding link hold is inconsistent".into(),
        ));
    }
    link.total_reserved = link.total_reserved.checked_sub(transfer.amount)?;
    if link.period_kind.is_some() {
        if link.current_period_reserved < transfer.amount {
            return Err(AppError::Internal(
                "Funding period hold is inconsistent".into(),
            ));
        }
        link.current_period_reserved = link.current_period_reserved.checked_sub(transfer.amount)?;
        if committed {
            link.current_period_transferred = link
                .current_period_transferred
                .checked_add(transfer.amount)?;
        }
    }
    if committed {
        link.total_transferred = link.total_transferred.checked_add(transfer.amount)?;
        link.last_replenished_at = Some(Utc::now());
        link.last_failure_code = None;
    } else {
        link.last_failure_code = Some("provider_unavailable".into());
    }
    link.active_replenishment_transfer_id = None;
    link.updated_at = Utc::now();
    links
        .replace_one(
            doc! {"_id":&link.id,"active_replenishment_transfer_id":&transfer.id},
            &link,
        )
        .session(&mut *session)
        .await?;
    Ok(())
}

async fn replenish_wallet(
    db: &Database,
    lago: &dyn super::lago_client::LagoApi,
    link: &BillingFundingLink,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    if !lago.supports_wallet_transfers() {
        return Ok(false);
    }
    let mut view = link.clone();
    let maximum = budget(&mut view, now)?;
    let Some(source) = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"owner_id":&link.donor_user_id})
        .await?
    else {
        return Ok(false);
    };
    let available = match transfers::wallet::transferable_balance(lago, &source, now).await {
        Ok(available) => available,
        Err(AppError::CreditTransferUnsupported(_) | AppError::BillingProviderUnavailable(_)) => {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let amount = maximum.min(available);
    let amount = Credits::from_pico(amount.pico() / 10_000_000_000 * 10_000_000_000)?;
    if amount == Credits::ZERO {
        return Ok(false);
    }
    let status = match transfers::wallet::submit_linked(db, lago, link, amount).await {
        Ok(status) => status,
        Err(
            AppError::CreditTransferUnsupported(_)
            | AppError::BillingProviderUnavailable(_)
            | AppError::InsufficientCredits,
        ) => return Ok(false),
        Err(error) => return Err(error),
    };
    // An admitted, unresolved operation owns the budget. A definitive rejection
    // releases it, permitting the next consented source to be considered.
    Ok(status.is_none_or(|status| {
        status != crate::models::billing_credit_transfer::CreditTransferStatus::Failed
    }))
}
