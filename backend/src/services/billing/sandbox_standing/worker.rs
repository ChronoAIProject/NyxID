use super::*;
use crate::{
    models::sandbox_usage::event::COLLECTION_NAME as EVENTS,
    services::{
        coordination_service::{LeaseStore, cluster_lease_runtime},
        job_health::mongo::DbJob,
        shutdown,
    },
};
use futures::{StreamExt, TryStreamExt, stream};
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration as StdDuration, Instant},
};

const TICK: StdDuration = StdDuration::from_secs(5);
const PAGE: usize = 100;
const LEASE: &str = "billing:sandbox-standing";

#[derive(Default)]
pub(crate) struct Worker {
    spend: HashMap<String, (DateTime<Utc>, Credits)>,
    after: String,
}

async fn candidates(
    db: &Database,
    namespace: &str,
    at: DateTime<Utc>,
) -> AppResult<BTreeSet<String>> {
    // Stream next_attempt_at is a retry clock, fact heads are usage intervals.
    // Only a validated receipt records both the resolved payer and arrival.
    let mut owners = BTreeSet::new();
    for (collection, filter) in [
        (
            EVENTS,
            doc! {"producer_namespace":namespace,"validation_status":"validated",
            "accepted_at":{"$gt":bson::DateTime::from_chrono(at-Duration::minutes(10)),"$lte":bson::DateTime::from_chrono(at)}},
        ),
        (WALLETS, doc! {"cma_standing.watch":true}),
    ] {
        let mut rows = db
            .collection::<Document>(collection)
            .find(filter)
            .projection(doc! {"owner_id":1,"_id":0})
            .batch_size(1000)
            .await?;
        while let Some(row) = rows.try_next().await? {
            if let Ok(id) = row.get_str("owner_id") {
                owners.insert(id.to_owned());
            }
        }
    }
    Ok(owners)
}

impl Worker {
    async fn page(
        &mut self,
        billing: &BillingService,
        binding: &Binding,
        owners: &[&str],
    ) -> Result<(), Error> {
        let db = &billing.db;
        let at = now();
        let mut cache: HashMap<_, _> = owners
            .iter()
            .filter_map(|&owner| {
                let &(when, amount) = self.spend.get(owner)?;
                (when <= at && at - when < Duration::seconds(60))
                    .then(|| (owner.to_owned(), amount))
            })
            .collect();
        let mut tx = transaction_service::begin_journaled(db).await?;
        let settings = binding.current(db, &mut tx).await?;
        let page = snapshot::evaluate(
            db,
            &mut tx,
            &settings,
            owners,
            at,
            &cache,
            (binding.payer.as_deref(), None),
        )
        .await?;
        transaction_service::commit(&mut tx).await?;
        for (owner, amount) in page.spend {
            self.spend.insert(owner.clone(), (at, amount));
            cache.insert(owner, amount);
        }
        // A preview never writes. Reload changed owners from a fresh snapshot
        // and let the same transaction as GET decide whether to publish.
        let changes = page
            .evaluations
            .into_iter()
            .filter_map(|(id, result)| match result {
                Evaluation::Ready(d) if d.needs_observation() => Some(id),
                Evaluation::Refresh(..) => Some(id),
                Evaluation::Check(c) if c.due(at) => Some(id),
                _ => None,
            });
        let errors = stream::iter(changes)
            .map(|owner| {
                let spent = cache.get(&owner).copied();
                async move {
                    if shutdown::process().is_draining() {
                        return 0;
                    }
                    usize::from(billing.observe(binding, &owner, None, spent).await.is_err())
                }
            })
            .buffer_unordered(8)
            .fold(0, |acc, n| async move { acc + n })
            .await;
        if let Some(wallet_id) = page.recheck {
            webhook::ensure_refresh(db, &wallet_id).await?;
        }
        if errors > 0 {
            tracing::warn!(errors, "Standing observations deferred");
        }
        Ok(())
    }

    async fn scan(&mut self, billing: &BillingService, binding: &Binding) -> Result<(), Error> {
        let namespace = billing
            .config
            .sandbox_usage
            .namespace
            .as_deref()
            .ok_or(Error::Unavailable)?;
        let start = Instant::now();
        let at = now();
        self.spend
            .retain(|_, (t, _)| *t <= at && at - *t < Duration::seconds(60));
        let mut ids = candidates(&billing.db, namespace, at).await?;
        // Even a late settlement can open a period after its receipt ages out.
        ids.extend(binding.payer.iter().cloned());
        let mut ids: Vec<_> = ids.iter().map(String::as_str).collect();
        let offset = ids.partition_point(|id| *id <= self.after.as_str());
        ids.rotate_left(offset);
        for page in ids.chunks(PAGE) {
            if shutdown::process().is_draining() {
                break;
            }
            self.after = page[page.len() - 1].to_owned();
            self.page(billing, binding, page).await?;
            if start.elapsed() >= TICK {
                break;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn pass(&mut self, billing: &BillingService) -> Result<(), Error> {
        let binding = billing.standing_binding().await?;
        self.scan(billing, &binding).await
    }

    pub(crate) async fn lead(
        &mut self,
        billing: &BillingService,
        interval: &mut tokio::time::Interval,
        stop: &shutdown::Runtime,
    ) -> Result<(), Error> {
        let mut binding = match billing.available_standing_binding().await {
            Ok(Some(binding)) => binding,
            Ok(None) => {
                self.spend.clear();
                return Ok(());
            }
            Err(Error::Disabled) => {
                self.spend.clear();
                // Debit can run before a standing receiver is configured.
                // Observe recovery even when there is no new usage.
                if billing.config.sandbox_usage.debit_enabled() {
                    let service = sandbox_settings::resolve_service(&billing.db).await?;
                    let _ = billing.observe_sandbox_payer(&service.id).await?;
                }
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let runtime = cluster_lease_runtime();
        let db = transaction_service::durable_database(&billing.db);
        let Some(token) = runtime.acquire_background(&db, LEASE, stop).await? else {
            return Ok(());
        };
        // Keep the lease between ticks. Otherwise staggered replicas each
        // scan every five seconds and warm separate caches for the same owners.
        let leader = async {
            loop {
                self.scan(billing, &binding).await?;
                let Some(_work) = stop.tick(interval).await else {
                    return Ok(());
                };
                binding = match billing.available_standing_binding().await {
                    Ok(Some(next)) => next,
                    Ok(None) | Err(Error::Disabled) => return Ok(()),
                    Err(error) => return Err(error),
                };
            }
        };
        let result = runtime
            .run_while_renewed(&db, &token, Box::pin(leader))
            .await;
        self.spend.clear();
        LeaseStore::release(&db, &token).await?;
        result.unwrap_or(Err(Error::Unavailable))
    }
}

pub(crate) fn spawn(billing: Arc<BillingService>) {
    if !billing.config.sandbox_usage.ingest {
        return;
    }
    shutdown::process().spawn_recurring(DbJob::SandboxStanding, async move {
        let mut worker = Worker::default();
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let stop = shutdown::process();
        while let Some(_work) = stop.tick(&mut interval).await {
            if Box::pin(worker.lead(&billing, &mut interval, &stop))
                .await
                .is_err()
            {
                tracing::warn!("Sandbox standing pass deferred");
            }
        }
    });
}
