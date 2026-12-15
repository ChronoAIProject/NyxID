//! Schedule one fact at a time, then atomically apply its validated metrics.
use chrono::Utc;
use mongodb::{
    ClientSession, Database,
    bson::{DateTime, doc},
};

use crate::{
    models::{
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        credits::Credits,
        sandbox_usage::{
            event::{COLLECTION_NAME as EVENTS, EventRecord},
            policy_epoch::{COLLECTION_NAME as POLICY_EPOCHS, PolicyEpoch},
        },
    },
    services::{
        billing::{
            BillingService, exact_migration, sandbox_financial_revision, sandbox_rates,
            sandbox_settings,
        },
        transaction_service::durable_database,
    },
};

use super::{
    Error,
    application::{ApplicationContext, FactPlan},
    contract::{Basis, ParsedEvent, digest, parse_event},
    durable_transaction, finish,
    fleet::{record_raw_financial_floor_in_session, require_raw_financial_fleet},
    pricing, provider,
};

mod eligibility;
mod prepaid;
mod proof;
use prepaid::require_policy;
use proof::{Proof, revalidate_proof, valid_epoch};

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
        {
            return Err(Error::Unavailable);
        }
        require_policy(&self.db, &service.id, epoch.effective_at_ms, None).await?;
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
        let context = ApplicationContext {
            event: &parsed.event,
            event_digest: &row.payload_digest,
            completeness_digest: &proof.coverage_digest,
            fact,
            service_id: &proof.service_id,
            policy_epoch: &proof.epoch.policy_epoch,
            target: proof.target.as_ref(),
            owner_id: &proof.owner_id,
        };
        let plan = FactPlan::read(
            db,
            None,
            context,
            pricing::segments_for(
                fact,
                proof.start,
                proof.cards.values(),
                proof.taxes.as_ref().map(|(_, profile)| profile),
            )?,
        )
        .await?;
        let prepaid_buffer = if plan.adjustment() > Credits::ZERO {
            let buffer = self.prove_raw_debit(db, &proof, &row.receipt_id).await?;
            Some(buffer)
        } else {
            None
        };
        if plan.has_new_financial_application() {
            require_raw_financial_fleet(db).await?;
        }
        let mut session = durable_transaction(db).await?;
        let result = self
            .apply_fact_in_session(
                db,
                &mut session,
                row,
                &parsed,
                &proof,
                FactAdmission {
                    context,
                    plan,
                    prepaid_buffer,
                },
            )
            .await;
        finish(&mut session, result).await
    }

    async fn apply_fact_in_session(
        &self,
        db: &Database,
        session: &mut ClientSession,
        row: &EventRecord,
        parsed: &ParsedEvent,
        proof: &Proof,
        admission: FactAdmission<'_>,
    ) -> Result<(), Error> {
        let events = db.collection::<EventRecord>(EVENTS);
        let key = doc! {"_id":&row.receipt_id,"validation_status":"validated","payload_digest":&row.payload_digest,
        "owner_id":&proof.owner_id,"next_application_fact":i64::from(row.next_application_fact),
        "financial_status":{"$in":["pending","held"]}};
        if events
            .find_one(key.clone())
            .session(&mut *session)
            .await?
            .is_none()
        {
            return Err(Error::Unavailable);
        }
        let fact = admission.context.fact;
        let owner = revalidate_proof(
            db,
            session,
            row,
            parsed,
            proof,
            fact,
            &self.config.jwt_issuer,
        )
        .await?;
        let plan = FactPlan::read(
            db,
            Some(session),
            admission.context,
            pricing::segments_for(
                fact,
                proof.start,
                proof.cards.values(),
                proof.taxes.as_ref().map(|(_, profile)| profile),
            )?,
        )
        .await?;
        if plan.commitment()? != admission.plan.commitment()? {
            return Err(Error::Unavailable);
        }
        if admission.prepaid_buffer.is_some() {
            self.recheck_raw_debit_rollout(db, &owner).await?;
        }
        if plan.has_new_financial_application() {
            let target = proof.target.as_ref().ok_or(Error::Unavailable)?;
            sandbox_financial_revision::apply_pending_in_session(
                db,
                session,
                &proof.owner_id,
                target,
                plan.adjustment(),
                admission.prepaid_buffer,
            )
            .await?;
            record_raw_financial_floor_in_session(db, session).await?;
        }
        let applied = plan.persist(db, session, fact).await?;
        let has_applied_facts = row.has_applied_facts || applied;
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
}

struct FactAdmission<'a> {
    context: ApplicationContext<'a>,
    plan: FactPlan,
    prepaid_buffer: Option<Credits>,
}
