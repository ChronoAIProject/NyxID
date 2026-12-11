//! Schedule one fact at a time, then atomically apply its validated metrics.
use chrono::Utc;
use mongodb::{
    ClientSession, Database,
    bson::{DateTime, doc},
};

use crate::{
    models::{
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        sandbox_usage::{
            EVENTS, EventRecord, FactApplicationStatus, POLICY_EPOCHS, PolicyEpoch, PriceSegment,
        },
    },
    services::{
        billing::{
            BillingService, exact_migration, sandbox_rates, sandbox_runtime::METRICS,
            sandbox_settings, taxes,
        },
        feature_flag_service::{self, CMA_SANDBOX_BILLING_FLAG_KEY},
        transaction_service::durable_database,
    },
};

use super::{
    Error,
    application::{MetricApplication, apply_in_session},
    contract::{Basis, ParsedEvent, digest, parse_event},
    durable_transaction,
    facts::Fact,
    finish, provider,
};

mod proof;
use proof::{Proof, require_policy, revalidate_proof, valid_epoch};

const RETRY_MS: i64 = 5_000;

impl BillingService {
    pub(crate) async fn prepare_sandbox_usage_debit(&self) -> Result<(), Error> {
        if !self.config.sandbox_usage.debit {
            return Ok(());
        }
        super::schema::require_ready(&self.db).await?;
        exact_migration::require_ready(&self.db).await?;
        let service = sandbox_settings::resolve_service(&self.db).await?;
        let namespace = self.config.sandbox_usage.namespace()?;
        let epoch = self
            .db
            .collection::<PolicyEpoch>(POLICY_EPOCHS)
            .find_one(doc! {"service_id":&service.id,"producer_namespace":namespace})
            .await?
            .ok_or(Error::Unavailable)?;
        let card = sandbox_rates::effective(&self.db, Utc::now()).await?;
        if self.config.billing_fail_closed
            || self.lago.is_none()
            || !valid_epoch(&epoch)
            || card.sync_status != crate::models::service_billing::PricingSyncStatus::Synced
            || card.plan_code != self.config.lago_plan_code
            || !feature_flag_service::personal_flag_enabled(
                &self.db,
                &epoch.account_ref,
                CMA_SANDBOX_BILLING_FLAG_KEY,
            )
            .await?
        {
            return Err(Error::Unavailable);
        }
        require_policy(&self.db, &service.id, epoch.effective_at_ms).await?;
        let wallet = self
            .db
            .collection::<BillingWallet>(WALLETS)
            .find_one(doc! {"owner_id":&epoch.account_ref})
            .await?
            .ok_or(Error::Unavailable)?;
        let target = provider::target(&wallet, &self.config.lago_plan_code)?;
        let lago = self.lago.as_deref().ok_or(Error::Unavailable)?;
        provider::verify_wallet(lago, &target).await?;
        provider::verify_card(&self.db, lago, &target, &card).await?;
        Ok(())
    }

    pub(in crate::services::billing) async fn apply_sandbox_usage(&self) -> Result<bool, Error> {
        if !self.config.sandbox_usage.debit_enabled() {
            return Ok(false);
        }
        let db = durable_database(&self.db);
        let events = db.collection::<EventRecord>(EVENTS);
        let Some(row) = events
            .find_one(doc! {
                "validation_status":"validated",
                "financial_status":{"$in":["pending","held"]},
                "next_attempt_at":{"$lte":DateTime::now()},
            })
            .sort(doc! {"next_attempt_at":1,"_id":1})
            .await?
        else {
            return Ok(false);
        };
        let result = self.apply_sandbox_fact(&db, &row).await;
        if result.is_err() {
            events.update_one(
                doc! {"_id":&row.receipt_id,"next_application_fact":i64::from(row.next_application_fact),
                      "financial_status":{"$in":["pending","held"]}},
                doc! {"$set":{
                    "financial_status":"held",
                    "next_attempt_at":DateTime::from_millis(DateTime::now().timestamp_millis()+RETRY_MS),
                }},
            ).await?;
        }
        result.map(|()| true)
    }

    async fn apply_sandbox_fact(&self, db: &Database, row: &EventRecord) -> Result<(), Error> {
        let parsed = parse_event(&row.payload.bytes)?;
        if digest(&row.payload.bytes) != row.payload_digest
            || parsed.event.schema_version != 2
            || parsed.event.basis != Basis::Allocated
        {
            return Err(Error::Invalid);
        }
        if parsed.facts.is_empty() {
            let update = db
                .collection::<EventRecord>(EVENTS)
                .update_one(
                    doc! {"_id":&row.receipt_id,"financial_status":{"$in":["pending","held"]}},
                    doc! {"$set":{"financial_status":"shadow"}},
                )
                .await?;
            return if update.matched_count == 1 {
                Ok(())
            } else {
                Err(Error::Unavailable)
            };
        }
        let index = row.next_application_fact as usize;
        let fact = parsed.facts.get(index).ok_or(Error::Unavailable)?;
        let proof = self.prove_sandbox_fact(db, row, &parsed, fact).await?;
        let mut session = durable_transaction(db).await?;
        let result = apply_fact_in_session(
            db,
            &mut session,
            row,
            &parsed,
            fact,
            proof,
            &self.config.jwt_issuer,
        )
        .await;
        finish(&mut session, result).await
    }
}

async fn apply_fact_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &EventRecord,
    parsed: &ParsedEvent,
    fact: &Fact,
    proof: Proof,
    issuer: &str,
) -> Result<(), Error> {
    let events = db.collection::<EventRecord>(EVENTS);
    let key = doc! {"_id":&row.receipt_id,"validation_status":"validated","payload_digest":&row.payload_digest,
    "owner_id":&proof.wallet.owner_id,"next_application_fact":i64::from(row.next_application_fact),
    "financial_status":{"$in":["pending","held"]}};
    if events
        .find_one(key.clone())
        .session(&mut *session)
        .await?
        .is_none()
    {
        return Err(Error::Unavailable);
    }
    revalidate_proof(db, session, row, parsed, &proof, issuer).await?;
    let mut has_applied_facts = row.has_applied_facts;
    for metric in METRICS
        .into_iter()
        .filter(|_| !proof.cards.is_empty() || fact.evidence_revision.0 > 1)
    {
        let mut prices = Vec::new();
        if let Some((_, tax_profile)) = &proof.taxes {
            let mut cards = proof.cards.values().peekable();
            while let Some(card) = cards.next() {
                let price = card
                    .prices
                    .iter()
                    .find(|price| price.metric == metric)
                    .ok_or(Error::Unavailable)?;
                prices.push(PriceSegment {
                    start_ms: proof.start.max(card.effective_from.timestamp_millis()),
                    end_ms: cards.peek().map_or(fact.end_ms.bson(), |next| {
                        next.effective_from.timestamp_millis()
                    }),
                    rate_card_id: card.id.clone(),
                    rate_card_version: card.version,
                    lago_metric_code: price.lago_metric_code.clone(),
                    rate: price.credits_per_unit,
                    tax: Some(taxes::snapshot(tax_profile, &price.lago_metric_code)?),
                });
            }
        }
        let applied = apply_in_session(
            db,
            session,
            MetricApplication {
                event: &parsed.event,
                event_digest: &row.payload_digest,
                completeness_digest: &proof.coverage_digest,
                fact,
                metric,
                service_id: &proof.service_id,
                policy_epoch: &proof.epoch.policy_epoch,
                target: &proof.target,
                wallet: &proof.wallet,
                prices,
            },
        )
        .await?;
        has_applied_facts |= applied == FactApplicationStatus::Applied;
    }
    let next = row
        .next_application_fact
        .checked_add(1)
        .ok_or(Error::Unavailable)?;
    let status = if next as usize != parsed.facts.len() {
        "pending"
    } else if has_applied_facts {
        "applied"
    } else {
        "shadow"
    };
    let changed = events
        .update_one(
            key,
            doc! {"$set":{
                "next_application_fact":i64::from(next),"has_applied_facts":has_applied_facts,
                "financial_status":status,"next_attempt_at":DateTime::now(),
            }},
        )
        .session(session)
        .await?;
    if changed.modified_count != 1 {
        return Err(Error::Unavailable);
    }
    Ok(())
}
