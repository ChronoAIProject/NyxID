//! Backend-owned personal wallet lifecycle. Account creation commits the setup
//! obligation; discovery also covers older accounts and missed lifecycle hooks.
//! GET handlers only observe this state. Money/provider effects stay in ensure_wallet.
use crate::services::job_health::mongo::DbJob;
use std::collections::HashSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};
use uuid::Uuid;

use super::{BillingService, exact_migration, provisioning, recovery_batch::Failures};
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_wallet_setup::{BillingWalletSetup, COLLECTION_NAME as SETUPS, SetupFailure},
        user::{COLLECTION_NAME as USERS, User},
    },
    services::{
        coordination_service::{LeaseStore, LeaseToken, cluster_lease_runtime},
        erasure_admission, feature_flag_service, shutdown, transaction_service,
    },
};

const LEASE: &str = "billing:personal-wallet-setup";
const DISCOVERY_PAGE: i64 = 100;
const ATTEMPT_BATCH: usize = 5;
const DUE_CANDIDATES: i64 = 100;
const TICK_SECS: u64 = 5;

/// All fields describe a read-only observation. Wallet projection stays in the
/// HTTP layer, alongside the existing dedicated response DTO.
pub struct Readiness {
    pub status: &'static str,
    pub reason: Option<&'static str>,
    pub retry_after_seconds: Option<i64>,
    pub wallet: Option<crate::models::billing_wallet::BillingWallet>,
}

fn observation(status: &'static str, reason: &'static str, retry: Option<i64>) -> Readiness {
    Readiness {
        status,
        reason: Some(reason),
        retry_after_seconds: retry,
        wallet: None,
    }
}

async fn active_person(db: &Database, owner: &str) -> AppResult<bool> {
    let user = db
        .collection::<User>(USERS)
        .find_one(doc! {"_id":owner})
        .await?;
    Ok(
        user.is_some_and(|user| user.is_active && user.user_type.is_person())
            && !erasure_admission::is_erasure_accepted(db, owner).await?,
    )
}

pub async fn readiness(
    db: &Database,
    billing: &BillingService,
    owner: &str,
) -> AppResult<Readiness> {
    if !active_person(db, owner).await? {
        return Ok(observation("not_eligible", "account_ineligible", None));
    }
    if !billing.billing_enabled() {
        return Ok(observation("disabled", "billing_disabled", None));
    }
    if !billing.lago_configured() {
        return Ok(observation("disabled", "provider_not_configured", None));
    }
    if !feature_flag_service::billing_rollout_enabled(db, owner, owner).await? {
        return Ok(observation("disabled", "rollout_disabled", None));
    }
    if !exact_migration::ready(db).await? {
        return Ok(observation("provisioning", "accounting_not_ready", Some(5)));
    }
    if let Some(wallet) = billing.get_wallet(owner).await? {
        return Ok(Readiness {
            status: "ready",
            reason: None,
            retry_after_seconds: None,
            wallet: Some(wallet),
        });
    }
    let setup = db
        .collection::<BillingWalletSetup>(SETUPS)
        .find_one(doc! {"owner_id":owner})
        .await?;
    if let Some(setup) = setup
        && let Some(failure) = setup.failure
    {
        let reason = match failure {
            SetupFailure::ProviderUnavailable => "provider_unavailable",
            SetupFailure::SetupFailed => "setup_failed",
        };
        let retry = (setup.next_attempt_at - Utc::now())
            .num_seconds()
            .clamp(5, 60);
        return Ok(observation("failed", reason, Some(retry)));
    }
    // A durable active-person row is covered by the discovery worker even if
    // an older writer never recorded an explicit obligation. No GET enqueues it.
    Ok(observation("provisioning", "setup_pending", Some(5)))
}

/// Called in the SAME transaction as user insertion (public and invited signup).
pub(crate) async fn record_signup(
    db: &Database,
    user: &User,
    tx: &mut ClientSession,
) -> AppResult<()> {
    if user.is_active && user.user_type.is_person() {
        record_in_session(db, &user.id, tx).await?;
    }
    Ok(())
}

async fn record_in_session(db: &Database, owner: &str, tx: &mut ClientSession) -> AppResult<()> {
    erasure_admission::fence_in_session(db, owner, tx).await?;
    let now = Utc::now();
    let setup = BillingWalletSetup {
        id: Uuid::new_v4().to_string(),
        owner_id: owner.to_owned(),
        attempts: 0,
        failure: None,
        next_attempt_at: now,
        created_at: now,
        updated_at: now,
    };
    let document = bson::to_document(&setup).map_err(|e| AppError::Internal(e.to_string()))?;
    db.collection::<Document>(SETUPS)
        .update_one(doc! {"owner_id":owner}, doc! {"$setOnInsert":document})
        .upsert(true)
        .session(tx)
        .await?;
    Ok(())
}

async fn queued(db: &Database, owner: &str) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(SETUPS)
        .find_one(doc! {"owner_id":owner})
        .projection(doc! {"_id":1})
        .await?
        .is_some())
}

async fn enqueue_after_login(db: &Database, owner: &str) -> AppResult<()> {
    if active_person(db, owner).await?
        && feature_flag_service::billing_rollout_enabled(db, owner, owner).await?
        && !queued(db, owner).await?
        && provisioning::get_wallet(db, owner).await?.is_none()
    {
        enqueue(db, owner).await?;
    }
    Ok(())
}

async fn enqueue(db: &Database, owner: &str) -> AppResult<()> {
    transaction_service::run_db_only(db, &(db, owner), |tx, &(db, owner)| {
        Box::pin(async move {
            let user = db
                .collection::<User>(USERS)
                .find_one(doc! {"_id":owner})
                .session(&mut *tx)
                .await?;
            let Some(user) = user.filter(|user| user.is_active && user.user_type.is_person())
            else {
                return Ok(());
            };
            if db
                .collection::<Document>(SETUPS)
                .find_one(doc! {"owner_id":owner})
                .session(&mut *tx)
                .await?
                .is_some()
            {
                return Ok(());
            }
            if db
                .collection::<Document>(crate::models::billing_wallet::COLLECTION_NAME)
                .find_one(doc! {"owner_id":owner})
                .session(&mut *tx)
                .await?
                .is_none()
            {
                record_signup(db, &user, tx).await?;
            }
            Ok(())
        })
    })
    .await
}

/// Signup/login remains successful during provider outages. Failed/aborted
/// enqueue is recovered by discovery from the already durable account row.
pub(crate) async fn after_human_login(db: &Database, owner: &str) {
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        Box::pin(enqueue_after_login(db, owner)),
    )
    .await
    {
        Ok(Ok(())) => {}
        _ => tracing::warn!(
            owner_id = owner,
            "Personal wallet setup enqueue deferred to discovery"
        ),
    }
}

fn retry_delay(attempts: i64) -> i64 {
    (5_i64 * (1_i64 << attempts.clamp(0, 6))).min(300)
}

fn continuing(running: &AtomicBool, shutdown: &shutdown::Runtime) -> bool {
    running.load(Ordering::Acquire) && !shutdown.is_draining()
}

/// Read only the owner keys from the unique indexes.
async fn existing(db: &Database, collection: &str, owners: &[&str]) -> AppResult<HashSet<String>> {
    #[derive(serde::Deserialize)]
    struct Existing {
        owner_id: String,
    }
    Ok(db
        .collection::<Existing>(collection)
        .find(doc! {"owner_id":{"$in":owners}})
        .projection(doc! {"_id":0,"owner_id":1})
        .await?
        .map_ok(|row| row.owner_id)
        .try_collect()
        .await?)
}

async fn candidates(db: &Database, owners: &[&str]) -> AppResult<HashSet<String>> {
    if owners.is_empty() {
        return Ok(HashSet::new());
    }
    let (queued, wallets) = tokio::try_join!(
        existing(db, SETUPS, owners),
        existing(db, crate::models::billing_wallet::COLLECTION_NAME, owners)
    )?;
    let missing: Vec<_> = owners
        .iter()
        .copied()
        .filter(|owner| !queued.contains(*owner) && !wallets.contains(*owner))
        .collect();
    let mut enabled = feature_flag_service::personal_batch(
        db,
        &missing,
        &[feature_flag_service::BILLING_FLAG_KEY],
    )
    .await?;
    erasure_admission::exclude_accepted(db, &mut enabled).await?;
    Ok(enabled)
}

/// A bounded page advances durably only under the discovery lease. Incomplete
/// pages may repeat after a crash; owner-unique obligations make that harmless.
async fn discover(
    db: &Database,
    token: &LeaseToken,
    running: &AtomicBool,
    shutdown: &shutdown::Runtime,
) -> AppResult<()> {
    let checkpoint = LeaseStore::load_checkpoint(db, token).await?;
    let after = checkpoint
        .as_ref()
        .and_then(bson::Bson::as_document)
        .and_then(|d| d.get_str("after").ok())
        .unwrap_or("");
    let people: Vec<Document> = db
        .collection::<Document>(USERS)
        .find(doc! {"is_active":true,"user_type":{"$ne":"org"},"_id":{"$gt":after}})
        .projection(doc! {"_id":1})
        .sort(doc! {"_id":1})
        .limit(DISCOVERY_PAGE)
        .await?
        .try_collect()
        .await?;
    if !continuing(running, shutdown) {
        return Ok(());
    }
    let owners = people
        .iter()
        .map(|row| {
            row.get_str("_id")
                .map_err(|e| AppError::Internal(e.to_string()))
        })
        .collect::<AppResult<Vec<_>>>()?;
    let selected = candidates(db, &owners).await.unwrap_or_else(|_| {
        tracing::warn!("Wallet page selection failed, checking owners individually");
        owners.iter().map(|id| (*id).to_owned()).collect()
    });
    let mut failures = Failures::default();
    for owner in owners {
        if !continuing(running, shutdown) {
            return failures.finish(());
        }
        if !selected.contains(owner) {
            continue;
        }
        failures
            .unit(async {
                if feature_flag_service::billing_rollout_enabled(db, owner, owner).await?
                    && active_person(db, owner).await?
                    && !queued(db, owner).await?
                    && provisioning::get_wallet(db, owner).await?.is_none()
                {
                    enqueue(db, owner).await?;
                }
                Ok(())
            })
            .await;
    }
    if continuing(running, shutdown) {
        let next = if people.len() < DISCOVERY_PAGE as usize {
            ""
        } else {
            people
                .last()
                .and_then(|p| p.get_str("_id").ok())
                .unwrap_or("")
        };
        LeaseStore::store_checkpoint(db, token, bson::Bson::Document(doc! {"after":next})).await?;
    }
    failures.finish(())
}

async fn run_pass(
    db: &Database,
    billing: &BillingService,
    token: &LeaseToken,
    running: &AtomicBool,
    shutdown: &shutdown::Runtime,
) -> AppResult<()> {
    let mut failures = Failures::default();
    failures.unit(discover(db, token, running, shutdown)).await;
    let due: Vec<BillingWalletSetup> = db
        .collection::<BillingWalletSetup>(SETUPS)
        .find(doc! {"next_attempt_at":{"$lte":bson::DateTime::now()}})
        .sort(doc! {"next_attempt_at":1,"_id":1})
        .limit(DUE_CANDIDATES)
        .await?
        .try_collect()
        .await?;
    let mut attempts = 0;
    for setup in due {
        if !continuing(running, shutdown) || attempts >= ATTEMPT_BATCH {
            break;
        }
        failures.unit(async {
            let rows = db.collection::<Document>(SETUPS);
            if !active_person(db, &setup.owner_id).await? {
                rows.delete_one(doc! {"_id":&setup.id}).await?;
                return Ok(());
            }
            if !feature_flag_service::billing_rollout_enabled(db, &setup.owner_id, &setup.owner_id).await? {
                // The durable user discoverer re-enrolls later enablement.
                // Keep any uncertain provider receipt in its separate lease.
                rows.delete_one(doc! {"_id":&setup.id}).await?;
                return Ok(());
            }
            // Recheck accounting at the owner boundary. The provisioner also
            // fences admission; neither route may dispatch before cutover.
            if !exact_migration::ready(db).await? { return Ok(()); }
            attempts += 1;
            match Box::pin(billing.ensure_wallet(&setup.owner_id)).await {
                Ok(_) => { rows.delete_one(doc! {"_id":&setup.id}).await?; }
                Err(error) => {
                    let failure = match error {
                        AppError::BillingProviderUnavailable(_) | AppError::BillingNotConfigured(_) => SetupFailure::ProviderUnavailable,
                        _ => SetupFailure::SetupFailed,
                    };
                    let now = Utc::now();
                    rows.update_one(doc! {"_id":&setup.id}, doc! {"$inc":{"attempts":1_i64},"$set":{
                        "failure":bson::to_bson(&failure).map_err(|e| AppError::Internal(e.to_string()))?,
                        "updated_at":bson::DateTime::from_chrono(now),
                        "next_attempt_at":bson::DateTime::from_chrono(now+Duration::seconds(retry_delay(setup.attempts)))
                    }}).await?;
                    tracing::warn!(owner_id = %setup.owner_id, error_code = error.error_code(), "Personal wallet setup deferred");
                }
            }
            Ok(())
        }).await;
    }
    failures.finish(())
}

pub(crate) async fn run_once(db: &Database, billing: &BillingService) -> AppResult<()> {
    Box::pin(run_once_with_shutdown(db, billing, &shutdown::process())).await
}

pub(crate) async fn run_once_with_shutdown(
    db: &Database,
    billing: &BillingService,
    shutdown: &shutdown::Runtime,
) -> AppResult<()> {
    if !billing.billing_enabled()
        || !billing.lago_configured()
        || !exact_migration::ready(db).await?
    {
        return Ok(());
    }
    let Some(_work) = shutdown.background() else {
        return Ok(());
    };
    let db = transaction_service::durable_database(db);
    let runtime = cluster_lease_runtime();
    let Some(token) = runtime.acquire(&db, LEASE).await? else {
        return Ok(());
    };
    let running = AtomicBool::new(true);
    let pass = Box::pin(run_pass(&db, billing, &token, &running, shutdown));
    tokio::pin!(pass);
    let outcome = {
        let renewed = runtime.run_while_renewed(&db, &token, &mut pass);
        tokio::pin!(renewed);
        tokio::select! {
            biased;
            () = shutdown.intake_stopped() => {
                running.store(false, Ordering::Release);
                renewed.await
            },
            result = &mut renewed => result,
        }
    };
    let result = match outcome {
        Some(result) => result,
        None => {
            running.store(false, Ordering::Release);
            pass.await
        }
    };
    LeaseStore::release(&db, &token).await?;
    result
}

pub fn spawn(billing: Arc<BillingService>, db: Database) {
    shutdown::process().spawn_recurring(DbJob::WalletDiscovery, async move {
        let shutdown = shutdown::process();
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(TICK_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while let Some(_work) = shutdown.tick(&mut interval).await {
            if let Err(error) = Box::pin(run_once(&db, &billing)).await {
                tracing::warn!(
                    error_code = error.error_code(),
                    "Personal wallet lifecycle pass deferred"
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn setup_retry_is_bounded_even_after_many_attempts() {
        assert_eq!(
            (0..8).map(super::retry_delay).collect::<Vec<_>>(),
            vec![5, 10, 20, 40, 80, 160, 300, 300]
        );
        assert_eq!(super::retry_delay(i64::MAX), 300);
    }
}
