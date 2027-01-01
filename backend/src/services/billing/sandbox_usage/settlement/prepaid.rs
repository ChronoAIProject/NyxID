use mongodb::{
    ClientSession, Database,
    bson::{Bson, Document, doc, from_document},
};

use crate::models::{
    credits::Credits,
    sandbox_billing_settings::{COLLECTION_NAME as SETTINGS, SandboxBillingSettings},
    sandbox_usage::{
        policy_epoch::{COLLECTION_NAME as POLICY_EPOCHS, PolicyEpoch},
        prepaid_policy::{COLLECTION_NAME as PREPAID_POLICIES, PrepaidPolicy},
    },
};

use super::super::{
    Error,
    contract::text,
    hold::{Hold, Reason},
};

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

impl PrepaidLimit {
    pub(super) async fn payer(
        &self,
        db: &Database,
        mut session: Option<&mut ClientSession>,
    ) -> Result<Option<String>, Error> {
        let settings = db.collection::<Document>(SETTINGS);
        let read = settings.find_one(doc! {"_id":&self.service_id});
        let Some(raw) = (match session.as_deref_mut() {
            Some(tx) => read.session(tx).await?,
            None => read.await?,
        }) else {
            return Ok(None);
        };
        let fixture = fixture_payer(&raw);
        let settings: SandboxBillingSettings =
            from_document(raw).map_err(|_| Error::Unavailable)?;
        if settings
            .standing_low_limit_credits
            .is_none_or(|low| low < self.buffer)
        {
            return Ok(None);
        }
        if let Some(payer) = fixture {
            return Ok(Some(payer));
        }
        let Some(selected) = settings.selected_policy_id else {
            return Ok(None);
        };
        let epochs = db.collection::<PolicyEpoch>(POLICY_EPOCHS);
        let read = epochs.find_one(doc! {"_id":selected,"service_id":&self.service_id});
        let epoch = match session {
            Some(tx) => read.session(tx).await?,
            None => read.await?,
        };
        Ok(epoch.map(|epoch| epoch.account_ref))
    }

    pub(super) async fn require_selected(
        &self,
        db: &Database,
        owner: &str,
        mut session: Option<&mut ClientSession>,
    ) -> Result<(), Error> {
        // Late usage must satisfy both today's limit and the pinned buffer.
        // Repeat the selection read inside the transaction that books the fact.
        let current = require_policy(
            db,
            &self.service_id,
            chrono::Utc::now().timestamp_millis(),
            session.as_deref_mut(),
        )
        .await?;
        let required = if current.buffer > self.buffer {
            &current
        } else {
            self
        };
        if required
            .payer(db, session)
            .await
            .hold(Reason::PolicyUnproven)?
            .as_deref()
            != Some(owner)
        {
            return Err(Error::Unavailable).hold(Reason::PolicyUnproven);
        }
        Ok(())
    }
}

pub(super) async fn require_policy(
    db: &Database,
    service_id: &str,
    at_ms: i64,
    session: Option<&mut ClientSession>,
) -> Result<PrepaidLimit, Error> {
    read_policy(db, service_id, at_ms, session)
        .await
        .hold(Reason::PolicyUnproven)
}

async fn read_policy(
    db: &Database,
    service_id: &str,
    at_ms: i64,
    mut session: Option<&mut ClientSession>,
) -> Result<PrepaidLimit, Error> {
    let policies = db.collection::<Document>(PREPAID_POLICIES);
    let query = policies
        .find_one(doc! {"service_id":service_id,"effective_at_ms":{"$lte":at_ms}})
        .sort(doc! {"effective_at_ms":-1});
    let mut selected = match session.as_deref_mut() {
        Some(session) => query.session(session).await?,
        None => query.await?,
    }
    .ok_or(Error::Unavailable)?;
    let id = selected.remove("_id").ok_or(Error::Unavailable)?;
    let policy: PrepaidPolicy = from_document(selected).map_err(|_| Error::Unavailable)?;
    if policy.schema_version != 1
        || policy.currency != "USD"
        || policy.effective_at_ms < 0
        || policy.effective_at_ms % 1000 != 0
        || policy.revision < 1
        || !text(&policy.policy_version)
    {
        return Err(Error::Unavailable);
    }
    let at_cutoff = policies
        .count_documents(doc! {
            "service_id":service_id,"effective_at_ms":policy.effective_at_ms,
        })
        .limit(2);
    let matches = match session {
        Some(session) => at_cutoff.session(session).await?,
        None => at_cutoff.await?,
    };
    if matches != 1 || policy.buffer_credits <= Credits::ZERO {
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

/// Older settlement tests select a person without a publication.
fn fixture_payer(settings: &Document) -> Option<String> {
    if !cfg!(test) {
        return None;
    }
    settings.get_str("fixture_payer").ok().map(str::to_owned)
}
