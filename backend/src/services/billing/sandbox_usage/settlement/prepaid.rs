use mongodb::{
    ClientSession, Database,
    bson::{Bson, Document, doc, from_document},
};

use crate::models::{
    credits::Credits,
    sandbox_usage::prepaid_policy::{COLLECTION_NAME as PREPAID_POLICIES, PrepaidPolicy},
};

use super::super::{Error, contract::text};

#[derive(PartialEq)]
pub(super) struct PrepaidLimit {
    id: Bson,
    service_id: String,
    version: String,
    revision: i64,
    effective_at_ms: i64,
    currency: String,
    pub(super) buffer: Credits,
}

pub(super) async fn require_policy(
    db: &Database,
    service_id: &str,
    at_ms: i64,
    session: Option<&mut ClientSession>,
) -> Result<PrepaidLimit, Error> {
    let policies = db.collection::<Document>(PREPAID_POLICIES);
    let query = policies
        .find_one(doc! {"service_id":service_id,"effective_at_ms":{"$lte":at_ms}})
        .sort(doc! {"effective_at_ms":-1});
    let mut selected = match session {
        Some(session) => query.session(session).await?,
        None => query.await?,
    }
    .ok_or(Error::Unavailable)?;
    let id = selected.remove("_id").ok_or(Error::Unavailable)?;
    let policy: PrepaidPolicy = from_document(selected).map_err(|_| Error::Unavailable)?;
    if policy.schema_version != 1
        || policy.currency != "USD"
        || policy.buffer_credits < Credits::ZERO
        || policy.effective_at_ms < 0
        || policy.effective_at_ms % 1000 != 0
        || policy.revision < 1
        || !text(&policy.policy_version)
    {
        return Err(Error::Unavailable);
    }
    Ok(PrepaidLimit {
        id,
        service_id: service_id.to_owned(),
        version: policy.policy_version,
        revision: policy.revision,
        effective_at_ms: policy.effective_at_ms,
        currency: policy.currency,
        buffer: policy.buffer_credits,
    })
}
