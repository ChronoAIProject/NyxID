use bson::{Document, doc};
use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{ClientSession, Database};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{exact_migration, grants};
use crate::{
    errors::{AppError, AppResult},
    models::{
        credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant},
        credit_offer::{
            CLAIMS_COLLECTION_NAME as CLAIMS, COLLECTION_NAME as OFFERS, CreditOffer,
            CreditOfferClaim, OfferAudience, OfferExpiry, OfferState,
        },
        user::{COLLECTION_NAME as USERS, User},
    },
    services::{
        audit_service::{self, AuditActor},
        erasure_admission, feature_flag_service, org_membership_authority, security_effect_service,
        security_readiness_service, transaction_service,
    },
};

pub mod admin;

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_APP_NOW: DateTime<Utc>;
}

fn app_now() -> DateTime<Utc> {
    #[cfg(test)]
    if let Ok(now) = TEST_APP_NOW.try_with(|at| *at) {
        return now;
    }
    Utc::now()
}

pub const FLAG: &str = "billing:claims-refills";
pub const READINESS: &str = "billing:claims-refills-v1";

pub async fn require_enabled(db: &Database, allocations: bool) -> AppResult<()> {
    if !allocations || !feature_flag_service::credit_offers_enabled(db).await? {
        return Err(missing());
    }
    exact_migration::require_ready(db).await?;
    security_readiness_service::require_serving(db, READINESS).await
}

pub fn missing() -> AppError {
    AppError::NotFound("Credit offer not found".into())
}

fn identity(key: &str) -> String {
    Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes()).to_string()
}

fn claim_id(offer: &str, user: &str) -> String {
    identity(&format!("claim:{offer}:{user}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClaimState {
    Claimed,
    Ended,
    Paused,
    NotStarted,
    AllClaimed,
    SignedOut,
    VerifyEmail,
    NotEligible,
    Claimable,
}

fn state(offer: &CreditOffer, user: Option<&User>, now: DateTime<Utc>) -> ClaimState {
    use ClaimState::*;
    if offer.state == OfferState::Ended || offer.ends_at <= now {
        return Ended;
    }
    if offer.state != OfferState::Active {
        return Paused;
    }
    if offer.starts_at > now {
        return NotStarted;
    }
    if offer.count >= offer.max_claims {
        return AllClaimed;
    }
    let Some(user) = user else { return SignedOut };
    if !user.email_verified {
        return VerifyEmail;
    }
    let eligible = match offer.audience {
        OfferAudience::Both => true,
        OfferAudience::After => user.created_at >= offer.join_at,
        OfferAudience::Before => user.created_at < offer.join_at,
    };
    if !eligible || !user.is_active || !user.user_type.is_person() {
        return NotEligible;
    }
    Claimable
}

pub async fn viewer_state(
    db: &Database,
    offer: &CreditOffer,
    user_id: Option<&str>,
) -> AppResult<ClaimState> {
    let user = match user_id {
        Some(id) => person(db, id).await?,
        None => None,
    };
    Ok(match state(offer, user.as_ref(), app_now()) {
        ClaimState::SignedOut if user_id.is_some() => ClaimState::NotEligible,
        status => status,
    })
}

async fn person(db: &Database, id: &str) -> AppResult<Option<User>> {
    Ok(db
        .collection::<User>(USERS)
        .find_one(doc! {
            "_id": id,
            "user_type": {"$ne": "org"},
            "is_active": true,
            "platform_personal_deleting": {"$ne": true},
            "platform_personal_retirement_pending": {"$ne": true},
        })
        .await?)
}

pub async fn claimable(db: &Database, user_id: &str) -> AppResult<Vec<CreditOffer>> {
    let Some(user) = person(db, user_id).await? else {
        return Ok(vec![]);
    };
    if !user.email_verified {
        return Ok(vec![]);
    }
    let now = app_now();
    let at = bson::DateTime::from_chrono(now);
    let offers: Vec<CreditOffer> = db
        .collection::<CreditOffer>(OFFERS)
        .find(doc! {
            "state": "active",
            "starts_at": {"$lte": at},
            "ends_at": {"$gt": at},
            "$expr": {"$lt": ["$count", "$max_claims"]},
        })
        .sort(doc! {"ends_at": 1, "_id": 1})
        .await?
        .try_collect()
        .await?;
    let mut available: Vec<_> = offers
        .into_iter()
        .filter(|o| state(o, Some(&user), now) == ClaimState::Claimable)
        .collect();
    if !available.is_empty() {
        let ids: Vec<_> = available.iter().map(|o| claim_id(&o.id, user_id)).collect();
        let claimed: std::collections::HashSet<String> = db
            .collection::<CreditOfferClaim>(CLAIMS)
            .find(doc! {"user_id":user_id,"_id":{"$in":ids}})
            .await?
            .map_ok(|claim| claim.offer_id)
            .try_collect()
            .await?;
        available.retain(|o| !claimed.contains(&o.id));
    }
    Ok(available)
}

pub async fn published(db: &Database, id: &str) -> AppResult<CreditOffer> {
    transaction_service::durable_database(db)
        .collection::<CreditOffer>(OFFERS)
        .find_one(doc! {"_id":id,"state":{"$ne":"draft"}})
        .await?
        .ok_or_else(missing)
}

pub async fn receipt(db: &Database, id: &str, user: &str) -> AppResult<Option<CreditGrant>> {
    Ok(transaction_service::durable_database(db)
        .collection::<CreditGrant>(GRANTS)
        .find_one(doc! {"_id":claim_id(id,user),"recipient_user_id":user,"offer_id":id})
        .await?)
}

async fn audit(
    db: &Database,
    tx: &mut ClientSession,
    actor: &AuditActor,
    event: &str,
    offer: &CreditOffer,
) -> AppResult<()> {
    let intent = audit_service::required::intent(
        Some(actor),
        event,
        Some(serde_json::json!({"offer_id":offer.id,"version":offer.version})),
    )?;
    security_effect_service::enqueue_in_session(db, tx, &[intent]).await
}

struct Claim<'a> {
    db: &'a Database,
    actor: &'a AuditActor,
    id: &'a str,
    version: i64,
}

impl Claim<'_> {
    async fn save(&self, tx: &mut ClientSession) -> AppResult<CreditOffer> {
        let db = self.db;
        let user_id = &self.actor.user_id;
        let rows = db.collection::<CreditOffer>(OFFERS);
        let offer = rows
            .find_one(doc! {"_id":self.id,"state":{"$ne":"draft"}})
            .session(&mut *tx)
            .await?
            .ok_or_else(missing)?;
        let id = claim_id(self.id, user_id);
        let claims = db.collection::<CreditOfferClaim>(CLAIMS);
        if claims
            .find_one(doc! {"_id":&id})
            .session(&mut *tx)
            .await?
            .is_some()
        {
            return Ok(offer);
        }
        let user = db
            .collection::<User>(USERS)
            .find_one(doc! {"_id":user_id,"platform_personal_retirement_pending":{"$ne":true}})
            .session(&mut *tx)
            .await?
            .ok_or(AppError::CreditOfferForbidden("not_eligible"))?;
        let now = app_now();
        use ClaimState::*;
        match state(&offer, Some(&user), now) {
            Ended => return Err(AppError::CreditOfferConflict("ended")),
            Paused => return Err(AppError::CreditOfferConflict("paused")),
            NotStarted => return Err(AppError::CreditOfferConflict("not_started")),
            AllClaimed => return Err(AppError::CreditOfferConflict("all_claimed")),
            VerifyEmail => return Err(AppError::CreditOfferForbidden("verify_email")),
            NotEligible | SignedOut => return Err(AppError::CreditOfferForbidden("not_eligible")),
            Claimable => {}
            Claimed => return Ok(offer),
        }
        if offer.version != self.version {
            return Err(AppError::CreditOfferConflict("stale"));
        }
        org_membership_authority::fence_live_member(db, user_id, tx)
            .await
            .map_err(ineligible_on_conflict)?;
        erasure_admission::fence_in_session(db, user_id, tx)
            .await
            .map_err(ineligible_on_conflict)?;
        let expires_at = match offer.expiry {
            OfferExpiry::At { at } => at,
            OfferExpiry::Days { days } => now + Duration::days(i64::from(days)),
        };
        let mut grant = grants::GrantTerms {
            batch_id: self.id,
            amount: offer.amount,
            scope: &offer.scope,
            service_limits: &offer.service_limits,
            expires_at: Some(expires_at),
            reason: Some(&offer.title),
            granted_by: &offer.created_by,
        }
        .build(id.clone(), user_id.clone(), now);
        grant.offer_id = Some(self.id.into());
        claims
            .insert_one(CreditOfferClaim {
                id,
                offer_id: self.id.into(),
                user_id: user_id.clone(),
                claimed_at: now,
            })
            .session(&mut *tx)
            .await?;
        grants::insert_grants(db, &[grant], Some(tx)).await?;
        audit(db, tx, self.actor, "billing.offer.claimed", &offer).await?;
        let filter = doc! {
            "_id": self.id, "version": self.version, "state": "active",
            "$expr": {"$and": [
                {"$lte": ["$starts_at", "$$NOW"]},
                {"$gt": ["$ends_at", "$$NOW"]},
                {"$lt": ["$count", "$max_claims"]},
            ]},
        };
        let result = rows
            .update_one(filter, doc! {"$inc": {"count": 1_i64}})
            .session(tx)
            .await?;
        if result.matched_count == 0 {
            return Err(AppError::CreditOfferConflict("ended"));
        }
        Ok(offer)
    }
}

fn ineligible_on_conflict(error: AppError) -> AppError {
    match error {
        AppError::Conflict(_) => AppError::CreditOfferForbidden("not_eligible"),
        other => other,
    }
}

pub async fn claim(
    db: &Database,
    actor: &AuditActor,
    id: &str,
    version: i64,
) -> AppResult<(CreditOffer, CreditGrant)> {
    let db = transaction_service::durable_database(db);
    let input = Claim {
        db: &db,
        actor,
        id,
        version,
    };
    // Queue local contenders before opening snapshots. The conditional counter write
    // and transaction retry still arbitrate between servers.
    let turn = super::contention::wallet_turn(&db, &format!("offer:{id}")).await;
    let result =
        transaction_service::run_db_only(&db, &input, |tx, claim| Box::pin(claim.save(tx))).await;
    drop(turn);
    let offer = match result {
        Ok(offer) => offer,
        Err(error) => {
            if receipt(&db, id, &actor.user_id).await?.is_none() {
                return Err(if super::contention::retryable(&error) {
                    AppError::CreditOfferConflict("busy")
                } else {
                    error
                });
            }
            published(&db, id).await?
        }
    };
    let mut grant = receipt(&db, id, &actor.user_id)
        .await?
        .ok_or_else(|| AppError::Internal("Missing offer receipt".into()))?;
    if grant.issued_ledgered_at.is_none() {
        grants::journal_issuance(&db, &mut grant, app_now()).await;
    }
    Ok((offer, grant))
}

pub async fn end_due(db: &Database, allocations: bool) -> AppResult<bool> {
    match require_enabled(db, allocations).await {
        Ok(()) => {}
        Err(
            AppError::NotFound(_)
            | AppError::SecurityReadinessUnavailable
            | AppError::BillingProviderUnavailable(_),
        ) => return Ok(false),
        Err(error) => return Err(error),
    }
    db.collection::<Document>(OFFERS)
        .update_many(
            doc! {
                "state": {"$in": ["active", "paused"]},
                "$expr": {"$lte": ["$ends_at", "$$NOW"]},
            },
            doc! {"$set":{"state":"ended"},"$inc":{"version":1_i64}},
        )
        .await?;
    Ok(true)
}

pub async fn owner_links(state: &crate::AppState, user: &str) -> AppResult<Vec<serde_json::Value>> {
    require_enabled(&state.db, state.config.billing_allocations_enabled).await?;
    Ok(claimable(&state.db, user)
        .await?
        .into_iter()
        .filter_map(|offer| {
            let id = Uuid::parse_str(&offer.id).ok()?;
            let link = crate::services::assistant_links::AssistantPage::Offer { id }
                .url(&state.config.frontend_url);
            Some(serde_json::json!({"title":offer.title,"link":link}))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        models::user::UserType,
        test_utils::{connect_transaction_test_database, test_auth_user, test_user},
    };

    #[tokio::test]
    async fn independent_transactions_share_one_receipt_and_do_not_overbook() {
        let db = connect_transaction_test_database("credit_offer_transactions").await;
        let actors: Vec<_> = (0..2)
            .map(|_| AuditActor::from_auth_user(&test_auth_user(&Uuid::new_v4().to_string())))
            .collect();
        db.collection(USERS)
            .insert_many(
                actors
                    .iter()
                    .map(|a| test_user(&a.user_id, UserType::Person)),
            )
            .await
            .unwrap();
        let now = Utc::now();
        let offer = CreditOffer {
            id: Uuid::new_v4().to_string(),
            version: 1,
            state: OfferState::Active,
            count: 0,
            created_by: actors[0].user_id.clone(),
            created_at: now,
            request_hash: String::new(),
            title: "Credits".into(),
            amount: crate::models::credits::Credits::from_whole(1),
            starts_at: now - Duration::days(1),
            ends_at: now + Duration::days(1),
            expiry: OfferExpiry::Days { days: 1 },
            audience: OfferAudience::Both,
            join_at: now,
            max_claims: 1,
            scope: crate::models::billing_target::BillingServiceScope {
                all_services: true,
                ..Default::default()
            },
            service_limits: vec![],
        };
        db.collection::<CreditOffer>(OFFERS)
            .insert_one(&offer)
            .await
            .unwrap();
        let save = async |actor: &AuditActor| {
            let input = Claim {
                db: &db,
                actor,
                id: &offer.id,
                version: 1,
            };
            transaction_service::run_db_only(&db, &input, |tx, c| Box::pin(c.save(tx))).await
        };
        let (first, second, other) =
            tokio::join!(save(&actors[0]), save(&actors[0]), save(&actors[1]));
        assert_eq!(first.is_ok(), second.is_ok());
        assert_ne!(first.is_ok(), other.is_ok());
        for result in [first, second, other] {
            assert!(
                matches!(
                    result,
                    Ok(_) | Err(AppError::CreditOfferConflict("all_claimed"))
                ),
                "{result:?}"
            );
        }
        for collection in [
            CLAIMS,
            GRANTS,
            crate::models::security_effect_intent::COLLECTION_NAME,
        ] {
            assert_eq!(
                db.collection::<Document>(collection)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                1
            );
        }
        assert_eq!(published(&db, &offer.id).await.unwrap().count, 1);
    }
}
