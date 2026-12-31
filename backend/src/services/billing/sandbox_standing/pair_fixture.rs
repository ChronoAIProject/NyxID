//! A valid baseline on the wallet before a non-comparison balance change.
use super::{crossing::Baseline, *};
use crate::{
    models::billing_wallet::BillingWallet,
    services::{billing::lago_client::WalletPair, security_readiness_service},
};

pub(crate) async fn seed(db: &Database, owners: &[&str]) {
    security_readiness_service::ready_test_replica(db).await;
    security_readiness_service::stop_test_replica(db).await;
    for &owner in owners {
        let wallet = db
            .collection::<BillingWallet>(WALLETS)
            .find_one(doc! {"owner_id":owner})
            .await
            .unwrap()
            .unwrap();
        let baseline = Baseline {
            synced_ms: wallet.balance_synced_at.timestamp_millis(),
            balance: wallet.balance_credits,
            pair: WalletPair {
                wallet_id: wallet.lago_wallet_id.unwrap(),
                settled: wallet.balance_credits,
                consumed: Credits::ZERO,
            },
        };
        let result = db
            .collection::<Document>(WALLETS)
            .update_one(
                doc! {"_id":wallet.id},
                doc! {"$set":{"cma_wallet_pair":bson::to_document(&baseline).unwrap()}},
            )
            .await
            .unwrap();
        assert_eq!(result.matched_count, 1);
    }
}

pub(crate) async fn assert_removed(db: &Database, owners: &[&str]) {
    for &owner in owners {
        let row = db
            .collection::<Document>(WALLETS)
            .find_one(doc! {"owner_id":owner})
            .await
            .unwrap()
            .unwrap();
        assert!(!row.contains_key("cma_wallet_pair"));
    }
}
