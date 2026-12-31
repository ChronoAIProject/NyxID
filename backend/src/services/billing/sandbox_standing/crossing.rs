//! A journal crossing is a candidate, never permission to pause or waive.
use super::super::lago_client::WalletPair;
use super::*;
use crate::models::billing_wallet::BillingWallet;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(in crate::services::billing) struct Crossing {
    pub at_ms: i64,
    pub token: String,
    #[serde(default)]
    retry_at_ms: i64,
    #[serde(default)]
    attempts: u32,
    #[serde(default)]
    refresh_required: bool,
}

impl Crossing {
    fn new(at_ms: i64) -> Self {
        Self {
            at_ms,
            token: uuid::Uuid::new_v4().to_string(),
            retry_at_ms: 0,
            attempts: 0,
            refresh_required: false,
        }
    }

    async fn save(&self, db: &Database, tx: &mut ClientSession, owner: &str) -> AppResult<()> {
        let value = bson::to_document(self).map_err(|_| unknown())?;
        if db
            .collection::<Document>(WALLETS)
            .update_one(
                doc! {"owner_id":owner},
                doc! {"$set":{"cma_crossing":value}},
            )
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

impl RestrictionHistory {
    pub(in crate::services::billing) async fn remember(
        db: &Database,
        tx: &mut ClientSession,
        owner: &str,
        at_ms: i64,
    ) -> AppResult<()> {
        let history = Self::read(db, Some(&mut *tx), owner).await?;
        // Settlement already fenced the settings row in this transaction.
        if history.crossing.is_none()
            && history.periods.last().is_none_or(|p| p.end_ms.is_some())
            && refresh::selected_service(db, tx, owner).await?.is_some()
        {
            Crossing::new(at_ms).save(db, tx, owner).await?;
        }
        Ok(())
    }
}

/// An older binary can refresh the balance without updating this subdocument.
/// Journal writes and acknowledgements move snapshot_generation legitimately.
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(in crate::services::billing) struct Baseline {
    pub pair: WalletPair,
    pub synced_ms: i64,
    #[serde(with = "crate::models::credits::whole")]
    pub balance: Credits,
}

impl Baseline {
    pub fn valid(self, wallet: &BillingWallet) -> Option<Self> {
        (self.synced_ms == wallet.balance_synced_at.timestamp_millis()
            && self.balance == wallet.balance_credits
            && wallet.lago_wallet_id.as_deref() == Some(self.pair.wallet_id.as_str()))
        .then_some(self)
    }
}

pub(super) struct Check {
    wallet: BillingWallet,
    baseline: Option<Baseline>,
    crossing: Crossing,
    restricted: bool,
    renewal: Option<i64>,
}

impl Check {
    pub fn due(&self, at: DateTime<Utc>) -> bool {
        self.crossing.retry_at_ms <= at.timestamp_millis()
    }

    /// Serialize GET and worker attempts on the wallet before leaving Mongo.
    pub async fn claim(
        &mut self,
        db: &Database,
        tx: &mut ClientSession,
        at: DateTime<Utc>,
        binding: &Binding,
    ) -> AppResult<()> {
        if !self.due(at) || self.crossing.at_ms > at.timestamp_millis() {
            return Err(unknown());
        }
        if self.renewal.is_some() {
            // A follow-up GET still needs a fresh read if unsent rows block
            // refresh. The confirmed period already exists.
            return Ok(());
        }
        // Serialize creation by GET or worker with clearing the receiver.
        // Retries already conflict with removal on the wallet itself.
        if self.crossing.attempts == 0
            && db
                .collection::<Document>(SETTINGS)
                .update_one(
                    doc! {"_id":&binding.service,"revision":binding.revision,
                    "standing_receiver_client_id":&binding.receiver},
                    doc! {"$inc":{"admission_revision":1_i64}},
                )
                .session(&mut *tx)
                .await?
                .matched_count
                != 1
        {
            return Err(unknown());
        }
        let delay = (5_i64 << self.crossing.attempts.min(3)).min(30);
        self.crossing.retry_at_ms = (at + Duration::seconds(delay)).timestamp_millis();
        self.crossing.attempts = self.crossing.attempts.saturating_add(1);
        self.crossing.save(db, tx, &self.wallet.owner_id).await
    }

    /// No transaction is open here. Only an unchanged pair can bypass the
    /// ordinary refresh and its delivery fences, even for a recent balance.
    pub async fn verify(&self, billing: &BillingService) -> Result<(), Error> {
        if self.restricted
            && !self.crossing.refresh_required
            && let Some(baseline) = &self.baseline
            && let Some(lago) = billing.lago.as_deref()
            && let Ok(Ok(reading)) = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                lago.wallet_reading(
                    &self.wallet.lago_customer_id,
                    self.wallet.lago_wallet_id.as_deref(),
                ),
            )
            .await
        {
            if reading.pair.as_ref() == Some(&baseline.pair) {
                return Ok(());
            }
            // Once movement has been seen only a full refresh can decide.
            if self.renewal.is_none() {
                sandbox_usage::fleet::require_raw_financial_fleet(&billing.db).await?;
                transaction_service::durable_database(&billing.db)
                    .collection::<Document>(WALLETS)
                    .update_one(
                        doc! {"_id":&self.wallet.id,"cma_crossing.token":&self.crossing.token,
                        "cma_crossing.attempts":i64::from(self.crossing.attempts)},
                        doc! {"$set":{"cma_crossing.refresh_required":true}},
                    )
                    .await?;
            }
        }
        webhook::queue_refresh(&billing.db, &self.wallet.id, None).await?;
        Err(Error::Unavailable)
    }

    fn proves(&self, current: &Self, at: DateTime<Utc>) -> bool {
        let same_attempt = match self.renewal {
            Some(revision) => {
                current.renewal == Some(revision)
                    && at.timestamp_millis().saturating_sub(self.crossing.at_ms) < 5000
            }
            None => {
                self.crossing.token == current.crossing.token
                    && self.crossing.attempts == current.crossing.attempts
                    && !current.crossing.refresh_required
                    && !self.due(at)
            }
        };
        same_attempt
            && self.wallet.id == current.wallet.id
            && self.wallet.lago_customer_id == current.wallet.lago_customer_id
            && self.wallet.lago_subscription_id == current.wallet.lago_subscription_id
            && self.baseline == current.baseline
            && current.restricted
    }
}

impl RestrictionHistory {
    pub(super) fn confirmation(
        &self,
        at: DateTime<Utc>,
        previous: &snapshot::Previous,
        plan: &mut rules::Plan<'_>,
        wallet: &BillingWallet,
        baseline: Option<Baseline>,
        proof: Option<&Check>,
    ) -> AppResult<Option<Box<Check>>> {
        let reason = plan.current_reason()?;
        let baseline = baseline.and_then(|b| b.valid(wallet));
        if reason == Reason::Ok
            && (!previous.reason.is_restricted() || (self.crossing.is_none() && baseline.is_some()))
        {
            return Ok(None);
        }
        // The episode can continue across a reason change. The evidence
        // for a hold cannot confirm exhaustion, even on a recent snapshot.
        let renewal = self.crossing.is_none()
            && previous.reason == reason
            && baseline.is_some()
            && !self.needs_transition(reason);
        if renewal
            && reason == Reason::CreditsExhausted
            && (plan.fresh_until(at).is_some() || wallet.pending_lago_debits == Credits::ZERO)
        {
            return Ok(None);
        }
        let check = Check {
            baseline,
            wallet: wallet.clone(),
            crossing: self
                .crossing
                .clone()
                .unwrap_or_else(|| Crossing::new(at.timestamp_millis())),
            restricted: reason.is_restricted(),
            renewal: renewal.then_some(previous.revision),
        };
        if let Some(proof) = proof {
            if !proof.proves(&check, at) {
                return Err(unknown());
            }
            plan.confirmed(at)?;
            return Ok(None);
        }
        Ok(Some(Box::new(check)))
    }
}

impl BillingService {
    /// Try once after the application batch commits. Failure leaves the durable
    /// marker for the standing worker, including on another replica.
    pub(in crate::services::billing) async fn confirm_sandbox_crossing(&self) {
        let Ok(binding) = self.standing_binding().await else {
            return;
        };
        let Some(owner) = binding.payer.as_deref() else {
            return;
        };
        if let Ok(Some(_)) = self.db.collection::<Document>(WALLETS)
            .find_one(doc!{"owner_id":owner,"cma_crossing.retry_at_ms":{"$lte":now().timestamp_millis()}})
            .projection(doc!{"_id":1}).await
        {
            let _ = self.observe(&binding,owner,None,None).await;
        }
    }
}
