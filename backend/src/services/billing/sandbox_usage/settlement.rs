//! Schedule one fact at a time, then atomically apply its validated metrics.
use chrono::Utc;
use mongodb::{ClientSession, Database, bson::doc};
use tokio::time::Instant;

use crate::{
    models::{
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        credits::Credits,
        sandbox_usage::event::{COLLECTION_NAME as EVENTS, EventRecord},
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
    hold::{self, Hold, Reason, Retry},
    pricing, provider,
};

mod eligibility;
mod epoch;
mod pass;
pub(in crate::services::billing) use pass::ApplicationPass;
mod prepaid;
mod progress;
mod proof;
use prepaid::require_policy;
use progress::{Attempt, Progress};
use proof::{Proof, revalidate_proof};

pub(in crate::services::billing) async fn debit_payer(
    db: &Database,
    service: &str,
    mut tx: Option<&mut ClientSession>,
) -> Result<Option<String>, Error> {
    require_policy(
        db,
        service,
        Utc::now().timestamp_millis(),
        tx.as_deref_mut(),
    )
    .await?
    .payer(db, tx)
    .await
}

async fn require_settlement_fleet(db: &Database) -> Result<(), Error> {
    require_raw_financial_fleet(db)
        .await
        .hold(Reason::FleetUnready)?;
    Ok(())
}

/// The check asks the provider, so an outage must not bring it back every pass.
pub(in crate::services::billing) const DEBIT_RECHECK: std::time::Duration =
    std::time::Duration::from_secs(30);

#[derive(Debug, PartialEq)]
pub(in crate::services::billing) enum DebitCheck {
    Configuration,
    Retry(&'static str),
}

impl BillingService {
    pub(crate) async fn prepare_sandbox_usage_debit(&self) -> Result<(), Error> {
        match self.check_sandbox_usage_debit().await {
            Ok(()) => Ok(()),
            Err(DebitCheck::Configuration) => Err(Error::Unavailable),
            Err(DebitCheck::Retry(reason)) => {
                self.pause_sandbox_debit();
                tracing::error!(reason = reason, "Sandbox debit paused");
                Ok(())
            }
        }
    }

    fn pause_sandbox_debit(&self) {
        *self.sandbox_debit_retry.lock().unwrap() = Some(Instant::now() + DEBIT_RECHECK);
    }

    /// One deadline shared by all application passes in this process. After
    /// startup succeeds, each fact still needs its own live proof.
    pub(in crate::services::billing) async fn sandbox_debit_ready(&self) -> bool {
        let next = *self.sandbox_debit_retry.lock().unwrap();
        let Some(next) = next else { return true };
        if Instant::now() < next {
            return false;
        }
        // Only the leased worker gets here, so one check runs at a time. The
        // lock is free meanwhile, other billing work goes on.
        if self.check_sandbox_usage_debit().await.is_err() {
            self.pause_sandbox_debit();
            return false;
        }
        *self.sandbox_debit_retry.lock().unwrap() = None;
        tracing::info!("Sandbox debit resumed");
        true
    }

    pub(in crate::services::billing) async fn check_sandbox_usage_debit(
        &self,
    ) -> Result<(), DebitCheck> {
        use DebitCheck::{Configuration, Retry};
        if !self.config.sandbox_usage.debit {
            return Ok(());
        }
        let namespace = self
            .config
            .sandbox_usage
            .namespace()
            .map_err(|_| Configuration)?;
        let lago = self
            .lago
            .as_deref()
            .filter(|_| !self.config.billing_fail_closed)
            .ok_or(Configuration)?;
        super::schema::require_ready(&self.db)
            .await
            .map_err(|_| Retry("usage schema"))?;
        exact_migration::require_ready(&self.db)
            .await
            .map_err(|_| Retry("exact accounting"))?;
        let service = sandbox_settings::resolve_service(&self.db)
            .await
            .map_err(|_| Retry("catalog service"))?;
        let payer = debit_payer(&self.db, &service.id, None)
            .await
            .map_err(|_| Retry("effective policy or payer"))?
            .ok_or(Retry("payer selection or low limit"))?;
        let db = durable_database(&self.db);
        let epoch = epoch::readiness_sample(&db, &service.id, namespace, &payer)
            .await
            .map_err(|_| Retry("fleet activation or epoch cutoff"))?;
        let card = sandbox_rates::effective(&self.db, Utc::now())
            .await
            .map_err(|_| Retry("rate card"))?;
        if card.sync_status != crate::models::service_billing::PricingSyncStatus::Synced
            || card.plan_code != self.config.lago_plan_code
        {
            return Err(Retry("rate card sync or plan"));
        }
        let policy = require_policy(&self.db, &service.id, epoch.effective_at_ms, None)
            .await
            .map_err(|_| Retry("prepaid policy at cutoff"))?;
        policy
            .require_selected(&self.db, &epoch.account_ref, None)
            .await
            .map_err(|_| Retry("payer or buffer recheck"))?;
        let wallet = self
            .db
            .collection::<BillingWallet>(WALLETS)
            .find_one(doc! {"owner_id":&epoch.account_ref})
            .await
            .map_err(|_| Retry("wallet"))?
            .ok_or(Retry("wallet"))?;
        let target = provider::target(&wallet, &self.config.lago_plan_code)
            .map_err(|_| Retry("wallet configuration"))?;
        provider::verify_wallet(lago, &target)
            .await
            .map_err(|_| Retry("provider wallet"))?;
        provider::verify_card(&self.db, lago, &target, &card)
            .await
            .map_err(|_| Retry("provider prices"))?;
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::services::billing) async fn apply_sandbox_usage(&self) -> Result<bool, Error> {
        if !self.sandbox_debit_ready().await {
            return Ok(false);
        }
        self.apply_sandbox_usage_in_pass(&mut ApplicationPass::default())
            .await
    }

    pub(in crate::services::billing) async fn apply_sandbox_usage_in_pass(
        &self,
        pass: &mut ApplicationPass,
    ) -> Result<bool, Error> {
        if !self.config.sandbox_usage.debit_enabled() {
            return Ok(false);
        }
        let db = durable_database(&self.db);
        let events = db.collection::<EventRecord>(EVENTS);
        let Some(row) = pass.next(&events).await? else {
            return Ok(false);
        };
        hold::CONTENTION
            .scope(std::cell::Cell::new(false), async {
                let mut retry = None;
                let (result, reason) =
                    hold::capture(self.apply_sandbox_fact(&db, &row, &mut retry, pass)).await;
                if result.is_err() {
                    if let Some(retry) = &mut retry
                        && require_raw_financial_fleet(&db).await.is_err()
                    {
                        retry.next_cursor = row.next_application_fact;
                        retry.more_above = false;
                    }
                    hold::persist(&events, &row, reason, retry).await?;
                    if hold::CONTENTION.with(std::cell::Cell::get) {
                        return Ok(true);
                    }
                }
                result.map(|()| true)
            })
            .await
    }

    async fn apply_sandbox_fact(
        &self,
        db: &Database,
        row: &EventRecord,
        retry: &mut Option<Retry>,
        pass: &mut ApplicationPass,
    ) -> Result<(), Error> {
        let parsed = parse_event(&row.payload.bytes)?;
        if digest(&row.payload.bytes) != row.payload_digest
            || parsed.event.schema_version != 2
            || parsed.event.basis != Basis::Allocated
        {
            return Err(Error::Invalid);
        }
        require_settlement_fleet(db).await?;
        let progress = if parsed.facts.is_empty() {
            Progress {
                count: 0,
                has_applied: false,
                attempt: None,
            }
        } else {
            Progress::read(db, row, &parsed).await?
        };
        let Some(attempt) = &progress.attempt else {
            let update = db
                .collection::<EventRecord>(EVENTS)
                .update_one(
                    hold::attempt_filter(row),
                    progress.success_update(None, false),
                )
                .await?;
            if update.matched_count == 0 {
                pass.skip(row);
            }
            return Ok(());
        };
        *retry = Some(attempt.retry);
        if attempt.incomplete_triple {
            return Err(Error::Unavailable).hold(Reason::LineageInvalid);
        }
        let fact = &parsed.facts[attempt.retry.fact_index as usize];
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
        if fact.evidence_revision.0 > 1 && plan.increases() {
            proof
                .prepaid
                .require_selected(db, &proof.owner_id, None)
                .await?;
        }
        plan.check_buffer(proof.prepaid.buffer)?;
        let prepaid_buffer = if plan.needs_authority(db, context).await? {
            let buffer = self.prove_raw_debit(db, &proof, &row.receipt_id).await?;
            Some(buffer)
        } else {
            None
        };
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
                    progress: &progress,
                    attempt,
                },
            )
            .await;
        if matches!(result, Ok(false)) {
            // A competing booking can still be invisible to the next due query.
            let _ = session.abort_transaction().await;
            pass.skip(row);
            return Ok(());
        }
        finish(&mut session, result.map(|_| ())).await
    }

    async fn apply_fact_in_session(
        &self,
        db: &Database,
        session: &mut ClientSession,
        row: &EventRecord,
        parsed: &ParsedEvent,
        proof: &Proof,
        admission: FactAdmission<'_>,
    ) -> Result<bool, Error> {
        super::fleet::require_raw_financial_fleet_in_session(db, session)
            .await
            .hold(Reason::FleetUnready)?;
        let events = db.collection::<EventRecord>(EVENTS);
        if !hold::claim(&events, row, session).await? {
            return Ok(false);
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
        let mut plan = FactPlan::read(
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
        if fact.evidence_revision.0 == 1 || plan.increases() {
            proof
                .prepaid
                .require_selected(db, &proof.owner_id, Some(session))
                .await?;
        }
        if admission.prepaid_buffer.is_some() {
            self.recheck_raw_debit_rollout(db, &owner)
                .await
                .hold(Reason::DebitIneligible)?;
        }
        if plan.has_new_financial_application() {
            let target = proof.target.as_ref().ok_or(Error::Unavailable)?;
            plan.check_buffer(proof.prepaid.buffer)?;
            plan.fund(
                db,
                session,
                admission.context,
                admission.prepaid_buffer.is_some(),
            )
            .await?;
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
        let changed = events
            .update_one(
                doc! {"_id":&row.receipt_id},
                admission
                    .progress
                    .success_update(Some(admission.attempt), applied),
            )
            .session(session)
            .await?;
        if changed.modified_count != 1 {
            return Err(Error::Unavailable);
        }
        Ok(true)
    }
}

struct FactAdmission<'a> {
    context: ApplicationContext<'a>,
    plan: FactPlan,
    prepaid_buffer: Option<Credits>,
    progress: &'a Progress,
    attempt: &'a Attempt,
}
