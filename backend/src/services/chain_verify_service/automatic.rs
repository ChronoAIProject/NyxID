use super::{ChainVerifyOutcome, run_once, verify_audit_chunk};
use crate::{
    errors::AppResult,
    services::{
        coordination_service::{LeaseStore, cluster_lease_runtime},
        job_health::{self, mongo::Metrics},
        shutdown::Runtime,
    },
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::time::Instant;

pub(super) const LEASE: &str = "audit:chain-verify";
const MAX_CHUNKS: usize = 64;
const MAX_WINDOW: Duration = Duration::from_secs(180);
const PAUSE: Duration = Duration::from_millis(500);

pub(super) async fn run(
    db: &mongodb::Database,
    audit_key: &[u8],
    ledger_key: &[u8],
    shutdown: &Runtime,
    metrics: &Metrics,
    max_connections: u32,
    interval: Duration,
) -> AppResult<()> {
    let runtime = cluster_lease_runtime();
    let Some(token) = runtime.acquire_background(db, LEASE, shutdown).await? else {
        job_health::skipped();
        return Ok(());
    };
    let deadline = Instant::now() + MAX_WINDOW.min(interval / 2);
    let lost = AtomicBool::new(false);
    let pass = async {
        // Always give both chains their ordinary check before extending the audit walk.
        let mut audit = run_once(db, audit_key, ledger_key).await?.audit;
        let pass_count = audit.pre_chain_count.and_then(|n| u64::try_from(n).ok());
        for _ in 1..MAX_CHUNKS {
            if audit.cursor_seq == 1
                || audit.outcome == ChainVerifyOutcome::Broken
                || lost.load(Ordering::Relaxed)
                || Instant::now() + PAUSE >= deadline
            {
                break;
            }
            tokio::select! {
                biased;
                () = shutdown.intake_stopped() => break,
                () = tokio::time::sleep(PAUSE) => {},
            }
            if lost.load(Ordering::Relaxed)
                || Instant::now() >= deadline
                || (max_connections != 0
                    && metrics.connections_in_use() * 2 >= max_connections as usize)
            {
                break;
            }
            audit = verify_audit_chunk(db, audit_key, pass_count).await?;
            job_health::checkpoint(audit.outcome == ChainVerifyOutcome::Ok);
        }
        Ok(())
    };
    tokio::pin!(pass);
    let result = match runtime.run_while_renewed(db, &token, &mut pass).await {
        Some(result) => result,
        None => {
            // Finish publishing an in-flight finding even after losing ownership.
            lost.store(true, Ordering::Relaxed);
            pass.await
        }
    };
    LeaseStore::release(db, &token).await?;
    result
}
