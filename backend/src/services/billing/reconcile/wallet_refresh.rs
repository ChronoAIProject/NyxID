use futures::TryStreamExt;
use mongodb::{
    Collection,
    bson::{Document, doc},
};

use crate::errors::AppResult;
use crate::models::billing_wallet::{BillingWallet, COLLECTION_NAME as BILLING_WALLET};
use crate::services::billing::{
    lago_client::LagoApi, reconcile_status::Pass, recovery_batch, webhook,
};

use super::{BillingReconciler, ReconcileStats, continue_reconcile};

const MAX_WALLET_REFRESH_BATCH: usize = 100;

impl BillingReconciler {
    pub(super) async fn refresh_wallet_balances_step(
        &self,
        lago: &dyn LagoApi,
        stats: &mut ReconcileStats,
        report: &mut Pass,
    ) {
        let result = self
            .rotate_wallet_balances(lago, stats, report.wallet_after())
            .await;
        report.record("wallet_balances", result);
    }

    #[cfg(test)]
    pub(in crate::services::billing) async fn refresh_wallet_balances(
        &self,
        lago: &dyn LagoApi,
        stats: &mut ReconcileStats,
    ) -> AppResult<()> {
        self.rotate_wallet_balances(lago, stats, &mut None).await
    }

    /// Pull wallet balances from Lago into the local cache. Webhooks are the
    /// primary balance signal, but deployments Lago cannot reach (or missed
    /// deliveries) would otherwise never converge.
    async fn rotate_wallet_balances(
        &self,
        lago: &dyn LagoApi,
        stats: &mut ReconcileStats,
        wallet_after: &mut Option<String>,
    ) -> AppResult<()> {
        let wallets = self.db.collection::<Document>(BILLING_WALLET);
        let rows = wallet_page(&wallets, wallet_after.as_deref()).await?;
        if rows.is_empty() && continue_reconcile() {
            *wallet_after = None;
        }
        let mut failures = recovery_batch::Failures::default();
        for raw in rows {
            if !continue_reconcile() {
                break;
            }
            let completed = failures
                .unit(async {
                    let wallet: BillingWallet = recovery_batch::decode(&raw)?;
                    let balance = webhook::provider_effective_balance(lago, &wallet).await;
                    // No write has begun; a lost pass can discard this read.
                    if !continue_reconcile() {
                        return Ok(false);
                    }
                    match balance {
                        Ok(balance_credits) => {
                            if webhook::refresh_wallet_balance(&self.db, &wallet, balance_credits)
                                .await?
                                .is_some()
                            {
                                stats.wallet_balance_refreshes += 1;
                            } else {
                                tracing::debug!(wallet_id = %wallet.id, "Periodic wallet balance refresh deferred");
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                owner_id = %wallet.owner_id,
                                error = %error,
                                "Billing wallet balance refresh from Lago failed"
                            );
                            return Err(error);
                        }
                    }
                    Ok(true)
                })
                .await;
            if completed == Some(false) {
                break;
            }
            // A failed decode still has its raw index key and counts as an attempt.
            *wallet_after = Some(
                raw.get_str("_id")
                    .map_err(|_| {
                        crate::errors::AppError::Internal(
                            "Wallet rotation returned a non-string ID".into(),
                        )
                    })?
                    .to_owned(),
            );
        }
        failures.finish(())
    }
}

async fn wallet_page(
    wallets: &Collection<Document>,
    after: Option<&str>,
) -> AppResult<Vec<Document>> {
    // String bounds keep both ranges in the wallet ID domain.
    let start = after.map_or_else(|| doc! { "$gte": "" }, |id| doc! { "$gt": id });
    let mut rows = read_range(wallets, start, MAX_WALLET_REFRESH_BATCH).await?;
    let remaining = MAX_WALLET_REFRESH_BATCH - rows.len();
    // Bound the wrapped range by the original cursor so a pass cannot visit a row twice.
    if let Some(after) = after
        && remaining > 0
    {
        rows.extend(read_range(wallets, doc! { "$gte": "", "$lte": after }, remaining).await?);
    }
    Ok(rows)
}

async fn read_range(
    wallets: &Collection<Document>,
    bounds: Document,
    limit: usize,
) -> AppResult<Vec<Document>> {
    Ok(wallets
        .find(doc! { "_id": bounds })
        .sort(doc! { "_id": 1 })
        .limit(limit as i64)
        .await?
        .try_collect()
        .await?)
}

#[cfg(test)]
mod rotation_tests;
