use super::*;
use crate::models::{credit_service_limit::CreditServiceLimitInput, credits::Credits};
use mongodb::options::ReturnDocument;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub fn timestamp(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn invalid() -> AppError {
    AppError::ValidationError("Invalid credit offer terms".into())
}

fn parse_time(value: &str) -> AppResult<DateTime<Utc>> {
    let time = value.parse::<DateTime<Utc>>().map_err(|_| invalid())?;
    if timestamp(time) != value {
        return Err(invalid());
    }
    Ok(time)
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum CreditOfferExpiry {
    At { at: String },
    Days { days: u16 },
}

impl From<OfferExpiry> for CreditOfferExpiry {
    fn from(value: OfferExpiry) -> Self {
        match value {
            OfferExpiry::At { at } => Self::At { at: timestamp(at) },
            OfferExpiry::Days { days } => Self::Days { days },
        }
    }
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferLimit {
    pub service_refs: Vec<String>,
    pub amount: String,
    pub label: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCreditOffer {
    pub request_id: Uuid,
    pub title: String,
    pub amount: String,
    pub starts_at: String,
    pub ends_at: String,
    pub expiry: CreditOfferExpiry,
    pub audience: OfferAudience,
    #[serde(default, deserialize_with = "present")]
    pub join_at: Option<String>,
    pub max_claims: i64,
    pub all_services: bool,
    pub service_refs: Vec<String>,
    pub service_limits: Vec<OfferLimit>,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditCreditOffer {
    pub version: i64,
    #[serde(default, deserialize_with = "present")]
    pub state: Option<OfferState>,
    #[serde(default, deserialize_with = "present")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub amount: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub starts_at: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub ends_at: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub expiry: Option<CreditOfferExpiry>,
    #[serde(default, deserialize_with = "present")]
    pub audience: Option<OfferAudience>,
    #[serde(default, deserialize_with = "present")]
    pub join_at: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub max_claims: Option<i64>,
    #[serde(default, deserialize_with = "present")]
    pub all_services: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub service_refs: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub service_limits: Option<Vec<OfferLimit>>,
}

fn amount(value: &str) -> AppResult<Credits> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty()
        || value.ends_with('.')
        || fraction.len() > 12
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let n = value.parse::<Credits>().map_err(|_| invalid())?;
    if n <= Credits::ZERO || n > Credits::from_whole(grants::MAX_GRANT_CREDITS) {
        return Err(invalid());
    }
    Ok(n)
}

fn expiry(value: CreditOfferExpiry) -> AppResult<OfferExpiry> {
    match value {
        CreditOfferExpiry::Days {
            days: days @ 1..=3650,
        } => Ok(OfferExpiry::Days { days }),
        CreditOfferExpiry::At { at } => Ok(OfferExpiry::At {
            at: parse_time(&at)?,
        }),
        _ => Err(invalid()),
    }
}

pub fn limits(offer: &CreditOffer) -> Vec<OfferLimit> {
    offer
        .service_limits
        .iter()
        .map(|l| OfferLimit {
            service_refs: l.service_ids.clone(),
            amount: l.limit.to_string(),
            label: l.label.clone(),
        })
        .collect()
}

async fn validate(
    db: &Database,
    offer: &mut CreditOffer,
    all: bool,
    refs: &[String],
    limits: Vec<OfferLimit>,
) -> AppResult<()> {
    if !(1..=120).contains(&offer.title.chars().count())
        || offer.starts_at >= offer.ends_at
        || matches!(offer.expiry, OfferExpiry::At { at } if at < offer.ends_at)
        || !(1..=9_007_199_254_740_991).contains(&offer.max_claims)
        || offer.amount.checked_mul(offer.max_claims).is_err()
        || offer.max_claims < offer.count
        || all != refs.is_empty()
        || refs.len() > grants::MAX_SCOPED_SERVICES
    {
        return Err(invalid());
    }
    offer.scope = grants::resolve_service_scope(db, all, refs).await?;
    let inputs = limits
        .into_iter()
        .map(|l| {
            Ok(CreditServiceLimitInput {
                amount: amount(&l.amount)?,
                label: l.label,
                service_refs: l.service_refs,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    offer.service_limits =
        super::super::service_limits::resolve(db, &offer.scope, offer.amount, &inputs).await?;
    Ok(())
}

fn effective_offer(snapshot: OfferSnapshot) -> CreditOffer {
    let mut offer = snapshot.offer;
    if offer.state != OfferState::Draft && offer.ends_at <= snapshot.now.to_chrono() {
        offer.state = OfferState::Ended;
    }
    offer
}

fn replay(saved: OfferSnapshot, hash: &str) -> AppResult<CreditOffer> {
    if saved.offer.request_hash != hash {
        return Err(AppError::CreditOfferConflict("key_reused"));
    }
    Ok(effective_offer(saved))
}

pub async fn create(
    db: &Database,
    actor: &AuditActor,
    body: CreateCreditOffer,
) -> AppResult<CreditOffer> {
    let db = transaction_service::durable_database(db);
    let id = identity(&format!("offer:{}:{}", actor.user_id, body.request_id));
    let hash = hex::encode(Sha256::digest(
        serde_json::to_vec(&body).map_err(|_| invalid())?,
    ));
    let rows = db.collection::<OfferSnapshot>(OFFERS);
    let saved = |id: &str| {
        rows.find_one(doc! {"_id":id})
            .projection(OfferSnapshot::projection())
    };
    if let Some(saved) = saved(&id).await? {
        return replay(saved, &hash);
    }
    let starts_at = parse_time(&body.starts_at)?;
    let ends_at = parse_time(&body.ends_at)?;
    let now = super::super::database_now(&db).await?;
    if ends_at <= now {
        return Err(invalid());
    }
    let mut offer = CreditOffer {
        id,
        version: 1,
        count: 0,
        state: OfferState::Draft,
        created_by: actor.user_id.clone(),
        created_at: now,
        request_hash: hash,
        title: body.title.trim().into(),
        amount: amount(&body.amount)?,
        starts_at,
        ends_at,
        expiry: expiry(body.expiry)?,
        audience: body.audience,
        join_at: body
            .join_at
            .as_deref()
            .map(parse_time)
            .transpose()?
            .unwrap_or(starts_at),
        max_claims: body.max_claims,
        scope: Default::default(),
        service_limits: vec![],
    };
    validate(
        &db,
        &mut offer,
        body.all_services,
        &body.service_refs,
        body.service_limits,
    )
    .await?;
    let result =
        transaction_service::run_db_only(&db, &(&db, actor, &offer), |tx, (db, actor, offer)| {
            Box::pin(async move {
                db.collection::<CreditOffer>(OFFERS)
                    .insert_one(*offer)
                    .session(&mut *tx)
                    .await?;
                audit(db, tx, actor, "billing.offer.created", offer).await
            })
        })
        .await;
    if let Err(error) = result {
        let saved = saved(&offer.id).await?.ok_or(error)?;
        return replay(saved, &offer.request_hash);
    }
    Ok(offer)
}

pub async fn edit(
    db: &Database,
    actor: &AuditActor,
    id: &str,
    body: EditCreditOffer,
) -> AppResult<CreditOffer> {
    let snapshot = transaction_service::durable_database(db)
        .collection::<OfferSnapshot>(OFFERS)
        .find_one(doc! {"_id":id})
        .projection(OfferSnapshot::projection())
        .await?
        .ok_or_else(missing)?;
    let mut offer = effective_offer(snapshot);
    if offer.state == OfferState::Ended {
        return Err(AppError::CreditOfferConflict("ended"));
    }
    if offer.version != body.version {
        return Err(AppError::CreditOfferConflict("stale"));
    }
    let proposed_end = body.ends_at.as_deref().map(parse_time).transpose()?;
    let mut filter = doc! {"_id":id,"version":body.version};
    let mut deadline = doc! {"$gt": ["$ends_at", "$$NOW"]};
    let changes = body.title.is_some()
        || body.amount.is_some()
        || body.starts_at.is_some()
        || proposed_end.is_some()
        || body.expiry.is_some()
        || body.audience.is_some()
        || body.join_at.is_some()
        || body.max_claims.is_some()
        || body.all_services.is_some()
        || body.service_refs.is_some()
        || body.service_limits.is_some();
    if changes == body.state.is_some() {
        return Err(invalid());
    }
    if let Some(state) = body.state {
        use OfferState::*;
        if !matches!(
            (offer.state, state),
            (Draft | Paused, Active) | (Active, Paused) | (Active | Paused, Ended)
        ) {
            return Err(AppError::CreditOfferConflict("invalid_state"));
        }
        offer.state = state;
    } else {
        let original = (offer.amount, offer.expiry);
        if let Some(v) = body.amount {
            offer.amount = amount(&v)?;
        }
        if let Some(v) = body.expiry {
            offer.expiry = expiry(v)?;
        }
        if let Some(v) = body.title {
            offer.title = v.trim().into();
        }
        if let Some(v) = body.starts_at {
            offer.starts_at = parse_time(&v)?;
        }
        if let Some(end) = proposed_end {
            offer.ends_at = end;
            let future = doc! {"$gt": [bson::DateTime::from_chrono(end), "$$NOW"]};
            deadline = if offer.state == OfferState::Draft {
                future
            } else {
                doc! {"$and": [deadline, future]}
            };
        }
        if let Some(v) = body.audience {
            offer.audience = v;
        }
        if let Some(v) = body.join_at {
            offer.join_at = parse_time(&v)?;
        }
        if let Some(v) = body.max_claims {
            offer.max_claims = v;
            filter.insert("count", doc! {"$lte":v});
        }
        if original != (offer.amount, offer.expiry) {
            filter.insert("count", 0_i64);
        }
        let all = body.all_services.unwrap_or(offer.scope.all_services);
        let refs = body
            .service_refs
            .unwrap_or_else(|| offer.scope.service_ids.clone());
        let limits = body.service_limits.unwrap_or_else(|| limits(&offer));
        validate(db, &mut offer, all, &refs, limits).await?;
    }
    filter.insert("$expr", deadline);
    let mut changes = bson::to_document(&offer).map_err(|_| invalid())?;
    for field in [
        "_id",
        "version",
        "count",
        "created_by",
        "created_at",
        "request_hash",
    ] {
        changes.remove(field);
    }
    let update = doc! {"$set":changes,"$inc":{"version":1_i64}};
    transaction_service::run_db_only(
        db,
        &(db, actor, filter, update, proposed_end),
        |tx, (db, actor, filter, update, proposed_end)| {
            Box::pin(async move {
                let rows = db.collection::<CreditOffer>(OFFERS);
                let saved = rows
                    .find_one_and_update(filter.clone(), update.clone())
                    .return_document(ReturnDocument::After)
                    .session(&mut *tx)
                    .await?;
                let Some(saved) = saved else {
                    let current = rows
                        .clone_with_type::<OfferSnapshot>()
                        .find_one(doc! {"_id":filter.get("_id").cloned()})
                        .projection(OfferSnapshot::projection())
                        .session(tx)
                        .await?
                        .ok_or_else(missing)?;
                    let now = current.now.to_chrono();
                    let stored = effective_offer(current);
                    let reason = if stored.state == OfferState::Ended
                        || (proposed_end.is_none() && stored.ends_at <= now)
                    {
                        "ended"
                    } else if proposed_end.is_some_and(|end| end <= now) {
                        return Err(invalid());
                    } else if filter.get_i64("version") != Ok(stored.version) {
                        "stale"
                    } else if filter.get_i64("count").ok() == Some(0) {
                        "locked"
                    } else {
                        return Err(invalid());
                    };
                    return Err(AppError::CreditOfferConflict(reason));
                };
                audit(db, tx, actor, "billing.offer.updated", &saved).await?;
                Ok(saved)
            })
        },
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub after: Option<Uuid>,
    pub limit: Option<i64>,
}

impl Page {
    pub fn size(&self) -> AppResult<i64> {
        let n = self.limit.unwrap_or(50);
        if !(1..=100).contains(&n) {
            return Err(invalid());
        }
        Ok(n)
    }

    async fn filter(
        &self,
        db: &Database,
        collection: &str,
        field: &str,
        mut query: Document,
    ) -> AppResult<Document> {
        if let Some(after) = self.after {
            let id = after.to_string();
            let mut cursor = query.clone();
            cursor.insert("_id", &id);
            let row = db
                .collection::<Document>(collection)
                .find_one(cursor)
                .await?
                .ok_or_else(invalid)?;
            let at = row.get_datetime(field).map_err(|_| invalid())?;
            query.insert(
                "$or",
                vec![doc! {field:{"$lt":at}}, doc! {field:at,"_id":{"$lt":id}}],
            );
        }
        Ok(query)
    }
}

pub async fn offers(db: &Database, page: &Page) -> AppResult<Vec<CreditOffer>> {
    let n = page.size()?;
    let filter = page.filter(db, OFFERS, "created_at", doc! {}).await?;
    Ok(db
        .collection::<OfferSnapshot>(OFFERS)
        .find(filter)
        .projection(OfferSnapshot::projection())
        .sort(doc! {"created_at":-1,"_id":-1})
        .limit(n + 1)
        .await?
        .map_ok(effective_offer)
        .try_collect()
        .await?)
}

pub async fn claims(db: &Database, id: &str, page: &Page) -> AppResult<Vec<CreditOfferClaim>> {
    let n = page.size()?;
    if db
        .collection::<CreditOffer>(OFFERS)
        .find_one(doc! {"_id":id})
        .await?
        .is_none()
    {
        return Err(missing());
    }
    let filter = page
        .filter(db, CLAIMS, "claimed_at", doc! {"offer_id":id})
        .await?;
    Ok(db
        .collection::<CreditOfferClaim>(CLAIMS)
        .find(filter)
        .sort(doc! {"claimed_at":-1,"_id":-1})
        .limit(n + 1)
        .await?
        .try_collect()
        .await?)
}

#[derive(Deserialize)]
pub struct Claimant {
    #[serde(rename = "_id")]
    id: String,
    pub display_name: Option<String>,
    pub email: Option<String>,
}

pub async fn claimants(
    db: &Database,
    claims: &[CreditOfferClaim],
) -> AppResult<HashMap<String, Claimant>> {
    if claims.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<_> = claims.iter().map(|c| c.user_id.as_str()).collect();
    Ok(db
        .collection::<Claimant>(USERS)
        .find(doc! {"_id": {"$in": ids}})
        .projection(doc! {"_id": 1, "display_name": 1, "email": 1})
        .await?
        .map_ok(|user| (user.id.clone(), user))
        .try_collect()
        .await?)
}
