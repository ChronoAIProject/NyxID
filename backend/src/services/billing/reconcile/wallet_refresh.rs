use futures::TryStreamExt;
use mongodb::bson::{Document, doc};

use crate::errors::AppResult;
use crate::models::billing_wallet::{BillingWallet, COLLECTION_NAME as BILLING_WALLET};
use crate::services::billing::{lago_client::LagoApi, recovery_batch, webhook};

use super::{BillingReconciler, ReconcileStats, continue_reconcile};

const MAX_WALLET_REFRESH_BATCH: i64 = 100;

impl BillingReconciler {
    /// Pull wallet balances from Lago into the local cache. Webhooks are the
    /// primary balance signal, but deployments Lago cannot reach (or missed
    /// deliveries) would otherwise never converge.
    pub(in crate::services::billing) async fn refresh_wallet_balances(
        &self,
        lago: &dyn LagoApi,
        stats: &mut ReconcileStats,
    ) -> AppResult<()> {
        let wallets: Vec<Document> = self
            .db
            .collection::<Document>(BILLING_WALLET)
            .find(doc! {})
            .sort(doc! { "balance_synced_at": 1 })
            .limit(MAX_WALLET_REFRESH_BATCH)
            .await?
            .try_collect()
            .await?;

        let mut failures = recovery_batch::Failures::default();
        for raw in wallets {
            if !continue_reconcile() {
                break;
            }
            failures
                .unit(async {
                    let wallet: BillingWallet = recovery_batch::decode(&raw)?;
                    match webhook::provider_effective_balance(lago, &wallet).await {
                        Ok(balance_credits) => {
                            // No write has begun; a lost pass can discard this read.
                            if !continue_reconcile() {
                                return Ok(());
                            }
                            if webhook::refresh_wallet_balance(&self.db, &wallet, balance_credits)
                                .await?
                                .is_some()
                            {
                                stats.wallet_balance_refreshes += 1;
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
                    Ok(())
                })
                .await;
        }
        failures.finish(())
    }
}
