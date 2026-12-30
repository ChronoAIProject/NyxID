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

pub(crate) fn app_now() -> DateTime<Utc> {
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

#[derive(serde::Deserialize)]
struct OfferSnapshot {
    offer: CreditOffer,
    now: bson::DateTime,
}

impl OfferSnapshot {
    fn projection() -> Document {
        doc! {"_id":0, "offer":"$$ROOT", "now":"$$NOW"}
    }

    async fn published(db: &Database, id: &str, tx: Option<&mut ClientSession>) -> AppResult<Self> {
        let rows = db.collection::<Self>(OFFERS);
        let read = rows
            .find_one(doc! {"_id":id,"state":{"$ne":"draft"}})
            .projection(Self::projection());
        match tx {
            Some(tx) => read.session(tx).await?,
            None => read.await?,
        }
        .ok_or_else(missing)
    }

    fn state(&self, user: Option<&User>) -> ClaimState {
        use ClaimState::*;
        let offer = &self.offer;
        let now = self.now.to_chrono();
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
        if !eligible(offer, user) {
            return NotEligible;
        }
        Claimable
    }

    fn check_claim(&self, user: &User, version: i64) -> AppResult<()> {
        use ClaimState::*;
        match self.state(Some(user)) {
            Ended => Err(AppError::CreditOfferConflict("ended")),
            Paused => Err(AppError::CreditOfferConflict("paused")),
            NotStarted => Err(AppError::CreditOfferConflict("not_started")),
            AllClaimed => Err(AppError::CreditOfferConflict("all_claimed")),
            VerifyEmail => Err(AppError::CreditOfferForbidden("verify_email")),
            NotEligible | SignedOut => Err(AppError::CreditOfferForbidden("not_eligible")),
            Claimable if self.offer.version != version => {
                Err(AppError::CreditOfferConflict("stale"))
            }
            Claimable | Claimed => Ok(()),
        }
    }
}

pub async fn viewer_state(
    db: &Database,
    id: &str,
    user_id: Option<&str>,
) -> AppResult<(CreditOffer, ClaimState)> {
    let snapshot =
        OfferSnapshot::published(&transaction_service::durable_database(db), id, None).await?;
    let user = match user_id {
        Some(id) => person(db, id).await?,
        None => None,
    };
    let status = match snapshot.state(user.as_ref()) {
        ClaimState::SignedOut if user_id.is_some() => ClaimState::NotEligible,
        status => status,
    };
    Ok((snapshot.offer, status))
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

fn eligible(offer: &CreditOffer, user: &User) -> bool {
    user.is_active
        && user.user_type.is_person()
        && match offer.audience {
            OfferAudience::Both => true,
            OfferAudience::After => user.created_at >= offer.join_at,
            OfferAudience::Before => user.created_at < offer.join_at,
        }
}

fn claim_filter() -> Document {
    doc! {
        "state": "active",
        "$expr": {"$and": [
            {"$lte": ["$starts_at", "$$NOW"]},
            {"$gt": ["$ends_at", "$$NOW"]},
            {"$lt": ["$count", "$max_claims"]},
        ]},
    }
}

pub async fn claimable(db: &Database, user_id: &str) -> AppResult<Vec<CreditOffer>> {
    let Some(user) = person(db, user_id).await? else {
        return Ok(vec![]);
    };
    if !user.email_verified {
        return Ok(vec![]);
    }
    let mut available: Vec<_> = db
        .collection::<CreditOffer>(OFFERS)
        .find(claim_filter())
        .sort(doc! {"ends_at": 1, "_id": 1})
        .await?
        .try_filter(|offer| std::future::ready(eligible(offer, &user)))
        .try_collect()
        .await?;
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
    Ok(
        OfferSnapshot::published(&transaction_service::durable_database(db), id, None)
            .await?
            .offer,
    )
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
        let snapshot = OfferSnapshot::published(db, self.id, Some(tx)).await?;
        let id = claim_id(self.id, user_id);
        let claims = db.collection::<CreditOfferClaim>(CLAIMS);
        if claims
            .find_one(doc! {"_id":&id})
            .session(&mut *tx)
            .await?
            .is_some()
        {
            return Ok(snapshot.offer);
        }
        let user = db
            .collection::<User>(USERS)
            .find_one(doc! {"_id":user_id,"platform_personal_retirement_pending":{"$ne":true}})
            .session(&mut *tx)
            .await?
            .ok_or(AppError::CreditOfferForbidden("not_eligible"))?;
        snapshot.check_claim(&user, self.version)?;
        let now = snapshot.now.to_chrono();
        let offer = snapshot.offer;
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
        let mut filter = claim_filter();
        filter.insert("_id", self.id);
        filter.insert("version", self.version);
        let result = db
            .collection::<CreditOffer>(OFFERS)
            .update_one(filter, doc! {"$inc": {"count": 1_i64}})
            .session(&mut *tx)
            .await?;
        if result.matched_count == 0 {
            let current = OfferSnapshot::published(db, self.id, Some(tx)).await?;
            current.check_claim(&user, self.version)?;
            return Err(AppError::CreditOfferConflict("stale"));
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
