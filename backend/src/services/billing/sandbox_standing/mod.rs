//! An observation and its targeted hint are one durable operation. This path
//! never reserves or consumes funds.
mod crossing;
#[cfg(test)]
pub(crate) mod pair_fixture;
mod refresh;
pub(super) use refresh::Refresh;
pub(super) mod rules;
mod snapshot;
pub(super) use snapshot::unsupported_allowances;
mod worker;
#[cfg(test)]
pub(crate) use worker::Worker;
pub(crate) use worker::spawn;

use std::collections::HashMap;

use super::{
    BillingService, exact_migration,
    sandbox_runtime::{self, ProducerAuthority},
    sandbox_settings,
    sandbox_usage::{self, Error, READ_SCOPE},
    webhook,
};
use crate::services::shutdown;
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_wallet::COLLECTION_NAME as WALLETS,
        credits::Credits,
        sandbox_billing_settings::{COLLECTION_NAME as SETTINGS, SandboxBillingSettings},
    },
    services::{
        coordination_service::RateWindowStore, identity_event_service as events,
        transaction_service,
    },
};
use chrono::{DateTime, Duration, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};
pub(crate) use rules::Reason;
use snapshot::Evaluation;

#[cfg(test)]
tokio::task_local! {pub(crate) static CLOCK: DateTime<Utc>;}
fn now() -> DateTime<Utc> {
    #[cfg(test)]
    if let Ok(t) = CLOCK.try_with(|t| *t) {
        return t;
    }
    Utc::now()
}

fn unknown() -> AppError {
    AppError::BillingProviderUnavailable("Sandbox standing is unavailable".into())
}

pub(crate) struct Standing {
    pub service_id: String,
    pub revision: i64,
    pub restricted_since_revision: Option<i64>,
    pub reason: Reason,
    pub low: bool,
    pub observed_at_ms: i64,
    pub valid_until_ms: i64,
}

struct Binding {
    payer: Option<String>,
    service: String,
    receiver: String,
    revision: i64,
}

impl BillingService {
    async fn standing_binding(&self) -> Result<Binding, Error> {
        self.available_standing_binding()
            .await?
            .ok_or(Error::Unavailable)
    }

    // A missing payer pauses observations. Requests still fail closed and
    // the worker can distinguish that pause from a failing prerequisite.
    async fn available_standing_binding(&self) -> Result<Option<Binding>, Error> {
        let config = &self.config.sandbox_usage;
        if !config.ingest {
            return Err(Error::Disabled);
        }
        let settings = self
            .db
            .collection::<SandboxBillingSettings>(SETTINGS)
            .find_one(doc! {"standing_receiver_client_id":{"$type":"string"}})
            .await?
            .ok_or(Error::Disabled)?;
        let service = sandbox_settings::resolve_service(&self.db).await?;
        if service.id != settings.service_id {
            return Err(Error::Unavailable);
        }
        let receiver = settings
            .standing_receiver_client_id
            .ok_or(Error::Disabled)?;
        if !self.billing_enabled() {
            return Err(Error::Unavailable);
        }
        sandbox_usage::schema::require_standing_ready(&self.db).await?;
        exact_migration::require_ready(&self.db).await?;
        let payer = if config.debit_enabled() {
            let Some(payer) = sandbox_usage::debit_payer(&self.db, &service.id, None).await? else {
                return Ok(None);
            };
            Some(payer)
        } else {
            None
        };
        Ok(Some(Binding {
            payer,
            service: service.id,
            receiver,
            revision: settings.revision,
        }))
    }

    pub(crate) async fn standing(
        &self,
        actor: &str,
        scope: &str,
        jti: &str,
        owner: &str,
    ) -> Result<(Standing, String), Error> {
        let producer =
            sandbox_runtime::authorize_producer_for_scope(&self.db, actor, scope, jti, READ_SCOPE)
                .await?;
        sandbox_runtime::uuid(owner).map_err(|_| Error::Invalid)?;
        let binding = self.standing_binding().await?;
        if producer.service_id() != binding.service {
            return Err(Error::Forbidden);
        }
        let window = RateWindowStore::admit(
            &self.db,
            "sandbox_standing_read",
            actor,
            600,
            std::time::Duration::from_secs(60),
        )
        .await?;
        if !window.allowed {
            return Err(Error::RateLimited(
                (window.reset_at - Utc::now()).num_seconds().clamp(1, 3600) as u64,
            ));
        }
        let origin = url::Url::parse(&self.config.frontend_url).map_err(|_| Error::Unavailable)?;
        if origin.scheme() != "https" || origin.host_str().is_none() {
            return Err(Error::Unavailable);
        }
        let link = format!(
            "{}/billing?tab=billing&action=topup",
            origin.origin().ascii_serialization()
        );
        // A closed HTTP connection can drop the join handle, but the tracked
        // task still finishes or aborts its transaction, including commit retries.
        let billing = self.clone();
        let owner = owner.to_owned();
        let observe = async move {
            billing
                .observe(&binding, &owner, Some(&producer), None)
                .await
        };
        #[cfg(test)]
        let observe = {
            let clock = CLOCK.try_with(|t| *t).ok();
            async move {
                match clock {
                    Some(t) => CLOCK.scope(t, observe).await,
                    None => observe.await,
                }
            }
        };
        let standing = shutdown::process()
            .spawn(observe)
            .await
            .map_err(|_| Error::Unavailable)??;
        if standing.valid_until_ms <= now().timestamp_millis() {
            return Err(Error::Unavailable);
        }
        Ok((standing, link))
    }

    async fn observe(
        &self,
        binding: &Binding,
        owner: &str,
        producer: Option<&ProducerAuthority>,
        cached: Option<Credits>,
    ) -> Result<Standing, Error> {
        let mut cache = HashMap::new();
        if let Some(amount) = cached {
            cache.insert(owner.to_owned(), amount);
        }
        let mut proof: Option<Box<crossing::Check>> = None;
        for attempt in 0..2 {
            let context = (
                &self.db,
                binding,
                owner,
                producer,
                &cache,
                proof.as_deref(),
                attempt,
            );
            let outcome = transaction_service::run_journaled(
                &self.db,
                &context,
                |tx, &(db, binding, owner, producer, cache, proof, attempt)| {
                    Box::pin(async move {
                        if binding.payer.as_deref() == Some(owner) {
                            sandbox_usage::fleet::require_raw_financial_fleet_in_session(db, tx).await?;
                        }
                        let settings = binding.current(db, tx).await?;
                        if let Some(p) = producer
                            && settings.authorized_producer_service_account_id.as_deref()
                                != Some(p.id())
                        {
                            return Err(AppError::Forbidden("Sandbox producer changed".into()));
                        }
                        let at = now();
                        let mut page = snapshot::evaluate(
                            db, tx, &settings, &[owner], at, cache, (binding.payer.as_deref(), proof),
                        ).await?;
                        match page.evaluations.remove(owner) {
                            Some(Evaluation::Ready(decision)) => {
                                let standing =
                                    publish(db, tx, binding, owner, producer, at, *decision).await?;
                                Ok(Ok(standing))
                            }
                            Some(Evaluation::Check(mut check)) if attempt == 0 => {
                                check.claim(db, tx, at, binding).await?;
                                Ok(Err(Evaluation::Check(check)))
                            }
                            Some(Evaluation::Refresh(wallet, cancel)) if attempt == 0 => {
                                // Cancel before any independent refresh of an expired answer.
                                if let Some(token) = cancel {
                                    if let Some(p) = producer {
                                        sandbox_runtime::fence_producer(db, tx, p).await?;
                                    }
                                    db.collection::<Document>(WALLETS)
                                        .update_one(doc! {"_id":&wallet.id,"cma_crossing.token":token},
                                            doc! {"$unset":{"cma_crossing":""}})
                                        .session(tx).await?;
                                }
                                Ok(Err(Evaluation::Refresh(wallet, None)))
                            }
                            _ => Err(unknown()),
                        }
                    })
                },
                |err| {
                    matches!(err, AppError::DatabaseError(e) if e.contains_label("TransientTransactionError"))
                },
            )
            .await?;
            let wallet = match outcome {
                Ok(standing) => return Ok(standing),
                Err(Evaluation::Check(check)) => {
                    check.verify(self).await?;
                    proof = Some(check);
                    continue;
                }
                Err(Evaluation::Refresh(wallet, _)) => wallet,
                Err(_) => return Err(Error::Unavailable),
            };
            // Never wait on Lago in a transaction. The existing refresh uses
            // the snapshot generation and its delivery fences. Always reread.
            let lago = self.lago.as_deref().ok_or(Error::Unavailable)?;
            let amount = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                webhook::provider_snapshot(lago, &wallet),
            )
            .await
            .map_err(|_| Error::Unavailable)??;
            webhook::refresh_wallet_balance(&self.db, &wallet, amount).await?;
        }
        Err(Error::Unavailable)
    }
}

impl Binding {
    async fn current(
        &self,
        db: &Database,
        tx: &mut ClientSession,
    ) -> AppResult<SandboxBillingSettings> {
        if let Some(expected) = &self.payer
            && sandbox_usage::debit_payer(db, &self.service, Some(&mut *tx))
                .await
                .map_err(|_| unknown())?
                .as_ref()
                != Some(expected)
        {
            return Err(unknown());
        }
        let filter = doc! {
            "_id": &self.service,
            "standing_receiver_client_id": &self.receiver,
            "revision": self.revision,
            "authorized_producer_service_account_id": {"$type": "string"},
        };
        let settings = db
            .collection::<SandboxBillingSettings>(SETTINGS)
            .find_one(filter)
            .session(&mut *tx)
            .await?
            .ok_or_else(unknown)?;
        if db
            .collection::<Document>(crate::models::downstream_service::COLLECTION_NAME)
            .find_one(doc! {"_id":&self.service,"slug":sandbox_settings::CMA_SLUG,"is_active":true})
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await?
            .is_none()
            || !events::receiver_active(db, tx, &self.receiver).await?
        {
            return Err(unknown());
        }
        Ok(settings)
    }
}

async fn publish(
    db: &Database,
    tx: &mut ClientSession,
    binding: &Binding,
    owner: &str,
    producer: Option<&ProducerAuthority>,
    at: DateTime<Utc>,
    decision: snapshot::Decision,
) -> AppResult<Standing> {
    let revision = decision
        .previous
        .revision
        .checked_add(i64::from(decision.changed()))
        .ok_or_else(unknown)?;
    let answer = decision.answer;
    let restricted_since_revision = rules::restriction_start(
        decision.previous.reason,
        decision.previous.restricted_since_revision,
        answer.reason,
        revision,
    )?;
    let low = answer.threshold.is_some();
    if decision.needs_observation()
        && let Some(producer) = producer
    {
        sandbox_runtime::fence_producer(db, tx, producer).await?;
    }
    decision
        .observe_history(db, tx, owner, at.timestamp_millis())
        .await?;
    if decision.changed() {
        let mut filter = doc! {"owner_id":owner};
        if decision.previous.revision == 0 {
            filter.insert("cma_standing", doc! {"$exists":false});
        } else {
            filter.insert("cma_standing.revision", decision.previous.revision);
        }
        let mut state = doc! {
            "service_id": &binding.service,
            "revision": revision,
            "observed_at_ms":at.timestamp_millis(),
            "reason": bson::to_bson(&answer.reason).map_err(|_| unknown())?,
            "threshold": answer.threshold,
            "watch": low || answer.reason.is_restricted(),
        };
        if let Some(start) = restricted_since_revision {
            state.insert("restricted_since_revision", start);
        }
        let changed = db
            .collection::<Document>(WALLETS)
            .update_one(filter, doc! {"$set":{"cma_standing":state}})
            .session(&mut *tx)
            .await?;
        if changed.matched_count != 1 {
            return Err(unknown());
        }
        events::standing_changed(
            db,
            tx,
            &binding.receiver,
            &binding.service,
            owner,
            revision,
            restricted_since_revision,
        )
        .await?;
        if now() >= answer.until {
            return Err(unknown());
        }
    }
    Ok(Standing {
        service_id: binding.service.clone(),
        revision,
        restricted_since_revision,
        reason: answer.reason,
        low,
        observed_at_ms: at.timestamp_millis(),
        valid_until_ms: answer.until.timestamp_millis(),
    })
}

/// Stored beside the latest standing revision, independent of outbox TTL.
/// Serialize transitions with the same wallet write as the debit or answer.
#[derive(Default)]
pub(super) struct RestrictionHistory {
    pub periods: Vec<rules::Restriction>,
    pub crossing: Option<crossing::Crossing>,
    legacy: bool,
}

impl RestrictionHistory {
    fn from_wallet(wallet: &Document) -> AppResult<Self> {
        let crossing = wallet
            .get("cma_crossing")
            .cloned()
            .map(bson::from_bson)
            .transpose()
            .map_err(|_| unknown())?;
        match wallet.get("cma_restrictions") {
            Some(periods) => Ok(Self {
                periods: bson::from_bson(periods.clone()).map_err(|_| unknown())?,
                legacy: false,
                crossing,
            }),
            // A standing-only server did not timestamp the stop. Protect all
            // potentially overlapping usage without guessing a revision.
            None if wallet
                .get_document("cma_standing")
                .ok()
                .and_then(|s| s.get("reason"))
                .is_some_and(|r| {
                    bson::from_bson::<Reason>(r.clone()).is_ok_and(Reason::is_restricted)
                }) =>
            {
                Ok(Self {
                    periods: vec![rules::Restriction {
                        start_ms: 0,
                        end_ms: None,
                    }],
                    legacy: true,
                    crossing,
                })
            }
            None => Ok(Self {
                crossing,
                ..Self::default()
            }),
        }
    }

    pub async fn read(
        db: &Database,
        tx: Option<&mut ClientSession>,
        owner: &str,
    ) -> AppResult<Self> {
        let wallets = db.collection::<Document>(WALLETS);
        let read = wallets
            .find_one(doc! {"owner_id":owner})
            .projection(doc! {"cma_crossing":1,"cma_restrictions":1, "cma_standing.reason":1});
        let wallet = match tx {
            Some(tx) => read.session(tx).await?,
            None => read.await?,
        }
        .ok_or_else(unknown)?;
        Self::from_wallet(&wallet)
    }

    // Unlike restriction_start, keep the waiver open on NotBilled. Leaving selection proves no recovery.
    fn needs_transition(&self, reason: Reason) -> bool {
        self.legacy
            || reason != Reason::NotBilled
                && self.periods.last().is_some_and(|p| p.end_ms.is_none()) != reason.is_restricted()
    }

    fn resolved_crossing(&self, reason: Reason) -> Option<&crossing::Crossing> {
        self.crossing
            .as_ref()
            .filter(|_| reason != Reason::NotBilled)
    }
}

impl snapshot::Decision {
    async fn observe_history(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        owner: &str,
        at: i64,
    ) -> AppResult<()> {
        let reason = self.answer.reason;
        let history = &self.history;
        let resolved = history.resolved_crossing(reason);
        let mut update = if !self.write_period {
            if resolved.is_none() {
                return Ok(());
            }
            doc! {}
        } else if history.legacy || reason.is_restricted() {
            let start = if history.legacy {
                0
            } else {
                resolved.map_or(at, |c| c.at_ms)
            };
            let end = (reason == Reason::Ok).then_some(at);
            doc! {"$push":{"cma_restrictions":{"start_ms":start,"end_ms":end}}}
        } else {
            let index = history.periods.len() - 1;
            let mut fields = doc! {};
            fields.insert(
                format!("cma_restrictions.{index}.end_ms"),
                at.max(history.periods[index].start_ms.saturating_add(1)),
            );
            doc! {"$set":fields}
        };
        let mut filter = doc! {"owner_id":owner};
        if let Some(crossing) = resolved {
            filter.insert("cma_crossing.token", &crossing.token);
            update.insert("$unset", doc! {"cma_crossing":""});
        }
        if db
            .collection::<Document>(WALLETS)
            .update_one(filter, update)
            .session(tx)
            .await?
            .matched_count
            != 1
        {
            return Err(unknown());
        }
        Ok(())
    }
}
