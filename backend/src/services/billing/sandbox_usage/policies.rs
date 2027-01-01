//! Publish the records that the raw usage proof reads. One publication adds an
//! epoch for the selected person, a prepaid policy for the service and the
//! selection on the service settings. It never changes an earlier record and
//! never turns a switch on.
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};
use serde::{Deserialize, Serialize};

use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_tax_profile::BillingTaxProfile,
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS},
        credits::Credits,
        sandbox_billing_settings::{COLLECTION_NAME as SETTINGS, SandboxBillingSettings},
        sandbox_rate_card::{COLLECTION_NAME as RATES, SandboxRateCard},
        sandbox_usage::{
            event::COLLECTION_NAME as EVENTS, policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
            prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
            stream::COLLECTION_NAME as STREAMS,
        },
        service_billing::BillingMetric,
        user::COLLECTION_NAME as USERS,
    },
    services::{
        audit_service::{self, AuditActor},
        billing::{
            BillingService, sandbox_rates,
            sandbox_runtime::{self, METRICS, eligibility::require_provisioned_wallet},
            sandbox_settings::{self, minimum_prepaid_buffer},
            taxes,
        },
        feature_flag_service as flags, security_readiness_service,
        transaction_service::{begin_journaled, durable_database, run_db_only},
    },
};

use super::contract::{Basis, uuid, valid_digest};

/// The first priced cutoff follows durable activation by this long.
pub(super) const ACTIVATION_NOTICE: Duration = Duration::minutes(10);
/// Keeps one epoch far below the document limit and its checks in one transaction.
const MAX_STREAMS: usize = 1000;
const MAX_NOTICE: Duration = Duration::days(31);
const HISTORY_LIMIT: i64 = 100;
const MINUTE_SECONDS: i64 = 60;

/// What the admin states about one person's largest use. Prices and tax come
/// from NyxID. The two times include everything up to a confirmed pause.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sizing {
    pub concurrent_sandboxes: u32,
    pub cpu_millis: i64,
    pub memory_mib: i64,
    pub disk_gib: i64,
    pub reporting_lag_ms: u64,
    pub stop_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StreamFence {
    pub stream_id: String,
    pub sequence: i64,
    pub digest: String,
}

pub struct PublishPolicy {
    pub expected_version: i64,
    pub account_id: String,
    pub effective_from: DateTime<Utc>,
    pub buffer_credits: Credits,
    pub sizing: Sizing,
    pub streams: Vec<StreamFence>,
}

#[derive(Debug, Serialize)]
pub struct PolicyPreview {
    pub version: i64,
    pub account_id: String,
    pub earliest_effective_from: DateTime<Utc>,
    pub latest_effective_from: DateTime<Utc>,
    pub low_limit_credits: Credits,
    pub peak_credits_per_minute: Credits,
    pub minimum_buffer_credits: Credits,
    pub streams: Vec<StreamFence>,
    pub streams_truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct PublishedPolicy {
    pub version: i64,
    pub account_id: String,
    pub effective_from: DateTime<Utc>,
    pub buffer_credits: Credits,
    pub stream_count: i64,
    pub created_at: DateTime<Utc>,
}

/// Everything that a publication depends on, read in one snapshot.
struct Snapshot {
    settings_revision: i64,
    low_limit: Credits,
    version: i64,
    earliest: DateTime<Utc>,
    latest: DateTime<Utc>,
    stream_filter: Document,
    peak: Credits,
    minimum: Credits,
}

struct Subject<'a> {
    db: &'a Database,
    service_id: &'a str,
    namespace: &'a str,
    account_id: &'a str,
    sizing: &'a Sizing,
    taxes: BillingTaxProfile,
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::ValidationError(message.into())
}

fn whole_second_after(ms: i64) -> AppResult<DateTime<Utc>> {
    ms.checked_add(999)
        .and_then(|ms| DateTime::from_timestamp(ms.div_euclid(1000), 0))
        .ok_or_else(|| invalid("The start is out of range"))
}

/// The most that one Sandbox of this size costs in a minute, tax included, at
/// the present price and at every price that is already scheduled.
fn peak_per_minute(
    cards: &[SandboxRateCard],
    profile: &BillingTaxProfile,
    sizing: &Sizing,
) -> AppResult<Credits> {
    let amounts: [(BillingMetric, i64); METRICS.len()] = [
        (BillingMetric::SandboxCpuMillisSeconds, sizing.cpu_millis),
        (BillingMetric::SandboxMemoryMibSeconds, sizing.memory_mib),
        (BillingMetric::SandboxDiskGibSeconds, sizing.disk_gib),
    ];
    let mut peak = Credits::ZERO;
    let too_large = || invalid("The Sandbox size is too large to price for one minute");
    for card in cards {
        let mut minute = Credits::ZERO;
        for (metric, amount) in amounts {
            if amount <= 0 {
                return Err(invalid("The Sandbox size must be positive"));
            }
            let quantity = amount.checked_mul(MINUTE_SECONDS).ok_or_else(too_large)?;
            let price = card
                .prices
                .iter()
                .find(|price| price.metric == metric)
                .ok_or_else(super::pricing::invalid_price)?;
            let tax = taxes::snapshot(profile, &price.lago_metric_code)?.rate_percent;
            let base = price
                .credits_per_unit
                .checked_mul(quantity)
                .map_err(|_| too_large())?;
            let gross = taxes::gross_ceiling(base, tax).map_err(|_| too_large())?;
            minute = minute.checked_add(gross).map_err(|_| too_large())?;
        }
        peak = peak.max(minute);
    }
    Ok(peak)
}

/// A fact covers at most one minute. Price changes can split it into whole
/// seconds, and each part rounds the tax of each resource on its own.
fn largest_fact(peak: Credits) -> AppResult<Credits> {
    let roundings = i128::from(MINUTE_SECONDS) * METRICS.len() as i128;
    peak.checked_add(Credits::from_pico(roundings)?)
        .map_err(|_| invalid("The prepaid buffer is too large"))
}

impl PublishPolicy {
    /// Refuse what no stored record can make valid, before any read.
    fn check_shape(&self) -> AppResult<()> {
        if !uuid(&self.account_id) {
            return Err(invalid("account_id must be a canonical user ID"));
        }
        if self.expected_version < 0 {
            return Err(invalid("expected_version must not be negative"));
        }
        if self.effective_from.timestamp_subsec_nanos() != 0 {
            return Err(invalid("effective_from must be a whole UTC second"));
        }
        if self.streams.is_empty() {
            return Err(invalid("List at least one usage stream"));
        }
        if self.streams.len() > MAX_STREAMS {
            return Err(invalid(format!("List at most {MAX_STREAMS} usage streams")));
        }
        let distinct: BTreeSet<_> = self.streams.iter().map(|s| &s.stream_id).collect();
        if distinct.len() != self.streams.len() {
            return Err(invalid("A usage stream is listed twice"));
        }
        if self
            .streams
            .iter()
            .any(|s| s.sequence < 1 || !uuid(&s.stream_id) || !valid_digest(&s.digest))
        {
            return Err(invalid(
                "Each usage stream needs its ID, a validated sequence and that event's digest",
            ));
        }
        Ok(())
    }
}

impl Subject<'_> {
    async fn read(&self, tx: &mut ClientSession) -> AppResult<Snapshot> {
        let (db, service_id) = (self.db, self.service_id);
        let settings = db
            .collection::<SandboxBillingSettings>(SETTINGS)
            .find_one(doc! {"_id":service_id})
            .session(&mut *tx)
            .await?
            .ok_or_else(|| invalid("Select the CMA usage producer first"))?;
        let producer = settings
            .authorized_producer_service_account_id
            .ok_or_else(|| invalid("Select the CMA usage producer first"))?;
        let low_limit = settings
            .standing_low_limit_credits
            .ok_or_else(|| invalid("Set the low credit limit first"))?;
        self.require_person(tx).await?;
        // One person until the restriction history on the wallet is bounded.
        let other = db
            .collection::<Document>(POLICY_EPOCHS)
            .find_one(doc! {"account_ref":{"$ne":self.account_id}})
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await?;
        if other.is_some() {
            return Err(AppError::Conflict(
                "Another person is already selected for Sandbox billing".into(),
            ));
        }
        let activated =
            security_readiness_service::sandbox_finance_active_since(db, Some(&mut *tx))
                .await?
                .ok_or_else(|| {
                    AppError::Conflict("Sandbox finance is not active on every server yet".into())
                })?;
        #[derive(Deserialize)]
        struct Latest {
            revision: i64,
            effective_at_ms: i64,
        }
        let latest = db
            .collection::<Latest>(PREPAID_POLICIES)
            .find_one(doc! {"service_id":service_id})
            .sort(doc! {"revision":-1})
            .session(&mut *tx)
            .await?;
        let now = Utc::now();
        let notice = now + Duration::seconds(sandbox_rates::MIN_NOTICE_SECONDS);
        let earliest = notice
            .max(activated + ACTIVATION_NOTICE)
            .timestamp_millis()
            .max(
                latest
                    .as_ref()
                    .map_or(0, |latest| latest.effective_at_ms.saturating_add(1000)),
            );
        // Match the live producer and allocated basis required by settlement.
        let stream_filter = doc! {
            "owner_id":self.account_id, "producer_namespace":self.namespace,
            "producer_id":producer, "basis":Basis::Allocated.as_str(),
            "validated":{"$gt":0_i64}, "validated_digest":{"$type":"string"},
        };
        let cards = self.cards(tx).await?;
        let peak = peak_per_minute(&cards, &self.taxes, self.sizing)?;
        let minimum = minimum_prepaid_buffer(
            self.sizing.concurrent_sandboxes,
            peak,
            largest_fact(peak)?,
            self.sizing.reporting_lag_ms,
            self.sizing.stop_ms,
        )?;
        Ok(Snapshot {
            settings_revision: settings.revision,
            low_limit,
            version: latest.map_or(0, |latest| latest.revision),
            earliest: whole_second_after(earliest)?,
            latest: DateTime::from_timestamp((now + MAX_NOTICE).timestamp(), 0)
                .ok_or_else(|| invalid("The start is out of range"))?,
            stream_filter,
            peak,
            minimum,
        })
    }

    async fn require_person(&self, tx: &mut ClientSession) -> AppResult<()> {
        let account = self.account_id;
        let person = self
            .db
            .collection::<Document>(USERS)
            .find_one(doc! {
                "_id":account,"is_active":true,"deletion_requested_at":null,
                "$or":[{"user_type":"person"},{"user_type":{"$exists":false}}],
            })
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await?;
        if person.is_none() {
            return Err(invalid("Choose an active person"));
        }
        let billed = flags::personal_batch_in_session(
            self.db,
            &[account],
            &[flags::BILLING_FLAG_KEY, flags::CMA_SANDBOX_BILLING_FLAG_KEY],
            Some(&mut *tx),
        )
        .await?;
        if !billed.contains(account) {
            return Err(invalid(
                "Turn on both the billing and the CMA Sandbox billing rollout for this person first",
            ));
        }
        Ok(())
    }

    async fn preview(&self, tx: &mut ClientSession) -> AppResult<PolicyPreview> {
        let found = self.read(tx).await?;
        // stream_owner narrows the candidates. stream_accepted gives the most
        // recent receipt even when sequences arrived out of order.
        let mut streams: Vec<StreamFence> = self
            .db
            .collection::<Document>(STREAMS)
            .aggregate([
                doc! {"$match":found.stream_filter},
                doc! {"$lookup":{
                    "from":EVENTS, "localField":"_id", "foreignField":"stream_id", "as":"last",
                    "pipeline":[
                        {"$sort":{"accepted_at":-1}}, {"$limit":1},
                        {"$project":{"accepted_at":1,"_id":0}},
                    ],
                }},
                doc! {"$unwind":"$last"},
                doc! {"$sort":{"last.accepted_at":-1,"_id":1}},
                doc! {"$limit":(MAX_STREAMS + 1) as i64},
                doc! {"$project":{"_id":0,"stream_id":"$_id","sequence":"$validated","digest":"$validated_digest"}},
            ])
            .with_type::<StreamFence>()
            .session(&mut *tx)
            .await?
            .stream(&mut *tx)
            .try_collect()
            .await?;
        let streams_truncated = streams.len() > MAX_STREAMS;
        streams.truncate(MAX_STREAMS);
        Ok(PolicyPreview {
            version: found.version,
            account_id: self.account_id.to_owned(),
            earliest_effective_from: found.earliest,
            latest_effective_from: found.latest,
            low_limit_credits: found.low_limit,
            peak_credits_per_minute: found.peak,
            minimum_buffer_credits: found.minimum,
            streams,
            streams_truncated,
        })
    }

    async fn cards(&self, tx: &mut ClientSession) -> AppResult<Vec<SandboxRateCard>> {
        let rates = self.db.collection::<SandboxRateCard>(RATES);
        let now = bson::DateTime::now();
        let present = rates
            .find_one(doc! {"effective_from":{"$lte":now}})
            .sort(doc! {"effective_from":-1})
            .session(&mut *tx)
            .await?
            .ok_or_else(super::pricing::invalid_price)?;
        let mut cards: Vec<SandboxRateCard> = rates
            .find(doc! {"effective_from":{"$gt":now}})
            .session(&mut *tx)
            .await?
            .stream(&mut *tx)
            .try_collect()
            .await?;
        cards.push(present);
        Ok(cards)
    }

    /// The same evidence that the proof asks for later, each with its own refusal.
    async fn require_fences(
        &self,
        tx: &mut ClientSession,
        mut filter: Document,
        fences: &[StreamFence],
    ) -> AppResult<()> {
        #[derive(Deserialize)]
        struct Position {
            #[serde(rename = "_id")]
            id: String,
            validated: i64,
        }
        let ids: Vec<_> = fences.iter().map(|fence| &fence.stream_id).collect();
        filter.insert("_id", doc! {"$in":ids});
        let known: BTreeMap<String, i64> = self
            .db
            .collection::<Position>(STREAMS)
            .find(filter)
            .projection(doc! {"validated":1})
            .session(&mut *tx)
            .await?
            .stream(&mut *tx)
            .map_ok(|record| (record.id, record.validated))
            .try_collect()
            .await?;
        for fence in fences {
            let id = &fence.stream_id;
            let Some(validated) = known.get(id) else {
                let record = self
                    .db
                    .collection::<Document>(STREAMS)
                    .find_one(doc! {"_id":id})
                    .projection(doc! {"owner_id":1})
                    .session(&mut *tx)
                    .await?
                    .ok_or_else(|| invalid(format!("Usage stream {id} is unknown")))?;
                if record.get_str("owner_id").ok() != Some(self.account_id) {
                    return Err(invalid(format!(
                        "Usage stream {id} does not belong to this person"
                    )));
                }
                return Err(invalid(format!(
                    "Usage stream {id} does not carry billable usage of the current producer"
                )));
            };
            if fence.sequence > *validated {
                return Err(invalid(format!(
                    "The position of usage stream {id} does not match validated evidence"
                )));
            }
        }
        // Each branch uses the unique stream_sequence index. Bound both
        // query size and round trips when publishing the full preview.
        for batch in fences.chunks(100) {
            let positions: Vec<_> = batch.iter().map(|fence| doc! {
                "stream_id":&fence.stream_id,"sequence":fence.sequence,"payload_digest":&fence.digest,
            }).collect();
            let validated: BTreeSet<String> = self
                .db
                .collection::<Document>(EVENTS)
                .find(doc! {"validation_status":"validated", "$or":positions})
                .projection(doc! {"stream_id":1,"_id":0})
                .session(&mut *tx)
                .await?
                .stream(&mut *tx)
                .map_ok(|row| row.get_str("stream_id").unwrap_or_default().to_owned())
                .try_collect()
                .await?;
            if let Some(fence) = batch.iter().find(|f| !validated.contains(&f.stream_id)) {
                return Err(invalid(format!(
                    "The position of usage stream {} does not match validated evidence",
                    fence.stream_id
                )));
            }
        }
        Ok(())
    }

    async fn publish(
        &self,
        tx: &mut ClientSession,
        input: &PublishPolicy,
        actor: &AuditActor,
        key: &[u8],
    ) -> AppResult<PublishedPolicy> {
        // Every publication writes the same version-one rate card before
        // reading epochs and prices, including across catalog changes.
        sandbox_rates::fence(self.db, tx).await?;
        let found = self.read(tx).await?;
        if found.version != input.expected_version {
            return Err(AppError::Conflict(
                "Sandbox policy history changed; reload before publishing".into(),
            ));
        }
        if input.effective_from < found.earliest {
            return Err(invalid(format!(
                "effective_from must be {} or later",
                found.earliest.format("%Y-%m-%dT%H:%M:%SZ")
            )));
        }
        if input.effective_from > found.latest {
            return Err(invalid(
                "The policy cannot start more than 31 days from now",
            ));
        }
        self.require_fences(tx, found.stream_filter.clone(), &input.streams)
            .await?;
        if input.buffer_credits < found.minimum {
            return Err(invalid(format!(
                "The prepaid buffer must be at least {} credits",
                found.minimum
            )));
        }
        if found.low_limit < input.buffer_credits {
            return Err(invalid(
                "The low credit limit must be at least as large as the prepaid buffer",
            ));
        }
        let version = found
            .version
            .checked_add(1)
            .ok_or_else(|| AppError::Conflict("Sandbox policy versions exhausted".into()))?;
        let now = Utc::now();
        // The same ID in both collections. A second writer of this version
        // fails on it even without the settings row.
        let id = format!("{}:{version}", self.service_id);
        let effective_at_ms = input.effective_from.timestamp_millis();
        let fences: Vec<Document> = input
            .streams
            .iter()
            .map(|fence| {
                doc! {"stream_id":&fence.stream_id,"sequence":fence.sequence,"digest":&fence.digest}
            })
            .collect();
        self.db
            .collection::<Document>(POLICY_EPOCHS)
            .insert_one(doc! {
                "_id":&id,"account_ref":self.account_id,"service_id":self.service_id,
                "producer_namespace":self.namespace,"policy_epoch":format!("sandbox-epoch-{version}"),
                "effective_at_ms":effective_at_ms,"stream_fences":fences,
            })
            .session(&mut *tx)
            .await?;
        self.db
            .collection::<Document>(PREPAID_POLICIES)
            .insert_one(doc! {
                "_id":&id,"service_id":self.service_id,"schema_version":1_i32,
                "policy_version":format!("sandbox-prepaid-{version}"),"currency":"USD",
                "buffer_credits":input.buffer_credits,"effective_at_ms":effective_at_ms,
                "revision":version,
                "created_at":bson::DateTime::from_chrono(now),
            })
            .session(&mut *tx)
            .await?;
        // Also serializes this publication with a change of producer or limit.
        let selected = self
            .db
            .collection::<Document>(SETTINGS)
            .update_one(
                doc! {"_id":self.service_id,"revision":found.settings_revision},
                doc! {
                    "$set":{"selected_policy_id":&id,"updated_at":bson::DateTime::from_chrono(now)},
                    "$inc":{"revision":1_i64},
                },
            )
            .session(&mut *tx)
            .await?;
        if selected.matched_count != 1 {
            return Err(AppError::Conflict(
                "Sandbox settings changed; reload before publishing".into(),
            ));
        }
        // The audit count includes eligible streams outside the preview.
        let eligible = self
            .db
            .collection::<Document>(STREAMS)
            .count_documents(found.stream_filter)
            .session(&mut *tx)
            .await?;
        let omitted = eligible.saturating_sub(input.streams.len() as u64);
        let stream_count = i64::try_from(input.streams.len()).unwrap_or(i64::MAX);
        audit_service::log_actor_event_in_session(
            self.db,
            tx,
            key,
            actor,
            "sandbox_policy_published",
            serde_json::json!({
                "service_id":self.service_id,"target_user_id":self.account_id,
                "version":version,"previous_version":found.version,
                "effective_from":input.effective_from,
                "buffer_credits":input.buffer_credits,"minimum_buffer_credits":found.minimum,
                "peak_credits_per_minute":found.peak,"low_limit_credits":found.low_limit,
                "sizing":&input.sizing,"stream_count":stream_count,"omitted_streams":omitted,
            }),
        )
        .await?;
        Ok(PublishedPolicy {
            version,
            account_id: self.account_id.to_owned(),
            effective_from: input.effective_from,
            buffer_credits: input.buffer_credits,
            stream_count,
            created_at: now,
        })
    }
}

impl BillingService {
    /// Read-only. The transaction is a snapshot and is always aborted.
    pub async fn preview_sandbox_policy(
        &self,
        service_id: &str,
        account_id: &str,
        sizing: &Sizing,
    ) -> AppResult<PolicyPreview> {
        if !uuid(account_id) {
            return Err(invalid("account_id must be a canonical user ID"));
        }
        let namespace = self.policy_namespace(service_id).await?;
        let wallet = self.policy_wallet(account_id).await?;
        let subject = Subject {
            db: &self.db,
            service_id,
            namespace,
            account_id,
            sizing,
            taxes: self.policy_taxes(&wallet).await?,
        };
        let mut tx = begin_journaled(&self.db).await?;
        let preview = subject.preview(&mut tx).await;
        if tx.abort_transaction().await.is_err() {
            tracing::debug!("Sandbox policy preview snapshot was not released");
        }
        preview
    }

    pub async fn publish_sandbox_policy(
        &self,
        service_id: &str,
        input: &PublishPolicy,
        actor: &AuditActor,
        key: &[u8],
    ) -> AppResult<PublishedPolicy> {
        input.check_shape()?;
        let namespace = self.policy_namespace(service_id).await?;
        let wallet = self.policy_wallet(&input.account_id).await?;
        // The provider read stays outside the transaction.
        let taxes = self.policy_taxes(&wallet).await?;
        let subject = Subject {
            db: &self.db,
            service_id,
            namespace,
            account_id: &input.account_id,
            sizing: &input.sizing,
            taxes,
        };
        run_db_only(
            &self.db,
            &(subject, input, actor, key),
            |tx, (subject, input, actor, key)| Box::pin(subject.publish(tx, input, actor, key)),
        )
        .await
    }

    /// Settings, epochs and facts must all name the one active CMA service.
    async fn policy_namespace(&self, service_id: &str) -> AppResult<&str> {
        sandbox_runtime::uuid(service_id)?;
        if sandbox_settings::resolve_service(&self.db).await?.id != service_id {
            return Err(AppError::NotFound("CMA catalog service not found".into()));
        }
        let config = &self.config.sandbox_usage;
        if !config.ingest {
            return Err(AppError::Conflict(
                "Raw Sandbox usage is not accepted yet".into(),
            ));
        }
        config
            .namespace()
            .map_err(|_| super::pricing::invalid_price())
    }

    /// Read the tax as the provider has it now and save nothing.
    async fn policy_taxes(&self, wallet: &BillingWallet) -> AppResult<BillingTaxProfile> {
        let lago = self
            .lago
            .as_deref()
            .ok_or_else(super::pricing::invalid_price)?;
        let subscription = wallet.lago_subscription_id.as_deref().unwrap_or_default();
        let config = lago
            .tax_config(&wallet.lago_customer_id, subscription)
            .await?;
        taxes::resolve_config(&wallet.owner_id, subscription, &config)
    }

    async fn policy_wallet(&self, account_id: &str) -> AppResult<BillingWallet> {
        let wallet = self
            .db
            .collection::<BillingWallet>(WALLETS)
            .find_one(doc! {"owner_id":account_id})
            .await?
            .ok_or_else(|| invalid("This person has no billing wallet yet"))?;
        require_provisioned_wallet(&wallet)?;
        Ok(wallet)
    }
}

pub async fn list(db: &Database, service_id: &str) -> AppResult<Vec<PublishedPolicy>> {
    #[derive(Deserialize)]
    struct Policy {
        #[serde(rename = "_id")]
        id: String,
        revision: i64,
        effective_at_ms: i64,
        #[serde(with = "crate::models::credits::whole")]
        buffer_credits: Credits,
        created_at: bson::DateTime,
    }
    #[derive(Deserialize)]
    struct Epoch {
        #[serde(rename = "_id")]
        id: String,
        account_ref: String,
        stream_count: i32,
    }
    let db = durable_database(db);
    let policies: Vec<Policy> = db
        .collection::<Policy>(PREPAID_POLICIES)
        .find(doc! {"service_id":service_id})
        .sort(doc! {"revision":-1})
        .limit(HISTORY_LIMIT)
        .await?
        .try_collect()
        .await?;
    let ids: Vec<_> = policies.iter().map(|policy| &policy.id).collect();
    let mut epochs: BTreeMap<String, Epoch> = db
        .collection::<Epoch>(POLICY_EPOCHS)
        .find(doc! {"_id":{"$in":ids}})
        .projection(doc! {"account_ref":1,"stream_count":{"$size":"$stream_fences"}})
        .await?
        .map_ok(|epoch| (epoch.id.clone(), epoch))
        .try_collect()
        .await?;
    policies
        .into_iter()
        .map(|policy| {
            let missing = || AppError::Internal("A Sandbox policy has no epoch".into());
            let epoch = epochs.remove(&policy.id).ok_or_else(missing)?;
            Ok(PublishedPolicy {
                version: policy.revision,
                account_id: epoch.account_ref,
                effective_from: DateTime::from_timestamp_millis(policy.effective_at_ms)
                    .ok_or_else(missing)?,
                buffer_credits: policy.buffer_credits,
                stream_count: i64::from(epoch.stream_count),
                created_at: policy.created_at.to_chrono(),
            })
        })
        .collect()
}
