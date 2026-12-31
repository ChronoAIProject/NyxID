//! Only the refresh transaction can pair a settled wallet reading with the
//! effective balance it actually installed. Partial snapshots retain exposure.
use super::super::{grants, lago_client::WalletPair};
use super::{
    crossing::{Baseline, Crossing},
    *,
};
use crate::models::{
    billing_wallet::BillingWallet,
    credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant},
};
use futures::TryStreamExt;

pub(in crate::services::billing) struct Refresh {
    previous: Option<Baseline>,
    had_pair: bool,
    crossing: Option<Crossing>,
}

impl Refresh {
    pub fn read(row: &Document, raw: bool, wallet: &BillingWallet) -> Option<Self> {
        let had_pair = row.contains_key("cma_wallet_pair");
        if !raw
            && !had_pair
            && !row.contains_key("cma_crossing")
            && !row.contains_key("cma_standing")
        {
            return None;
        }
        Some(Self {
            previous: row
                .get("cma_wallet_pair")
                .and_then(|v| bson::from_bson::<Baseline>(v.clone()).ok())
                .and_then(|old| old.valid(wallet)),
            had_pair,
            crossing: row
                .get("cma_crossing")
                .and_then(|v| bson::from_bson(v.clone()).ok()),
        })
    }

    pub async fn apply(
        self,
        db: &Database,
        tx: &mut ClientSession,
        wallet: &BillingWallet,
        pair: Option<&WalletPair>,
        update: &mut Document,
    ) -> AppResult<()> {
        let mut unset = doc! {};
        if self.had_pair {
            unset.insert("cma_wallet_pair", "");
        }
        if let Some(pair) =
            pair.filter(|p| Some(p.wallet_id.as_str()) == wallet.lago_wallet_id.as_deref())
            && let Some(service) = selected_service(db, tx, &wallet.owner_id).await?
        {
            let baseline = Baseline {
                pair: pair.clone(),
                synced_ms: wallet.balance_synced_at.timestamp_millis(),
                balance: wallet.balance_credits,
            };
            let set = update.get_document_mut("$set").map_err(|_| unknown())?;
            set.insert(
                "cma_wallet_pair",
                bson::to_document(&baseline).map_err(|_| unknown())?,
            );
            unset.remove("cma_wallet_pair");
            if let Some(crossing) = self.crossing {
                let at = now();
                let moved = self.previous.is_none_or(|old| old.pair != *pair);
                let elapsed = at.timestamp_millis().saturating_sub(crossing.at_ms);
                if (moved || elapsed >= Duration::minutes(10).num_milliseconds())
                    && recovered(db, tx, &service, wallet, at).await?
                {
                    unset.insert("cma_crossing", "");
                } else {
                    // A positive snapshot with the same pair can be stale usage.
                    // Keep its original time and retry schedule for the next read.
                    unset.insert("cma_crossing.refresh_required", "");
                }
            }
        }
        if !unset.is_empty() {
            update.insert("$unset", unset);
        }
        Ok(())
    }
}

async fn selected_service(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
) -> AppResult<Option<String>> {
    let Some(settings) = db
        .collection::<Document>(SETTINGS)
        .find_one(doc! {"standing_receiver_client_id":{"$type":"string"}})
        .projection(doc! {"_id":1})
        .session(&mut *tx)
        .await?
    else {
        return Ok(None);
    };
    let Ok(service) = settings.get_str("_id") else {
        return Ok(None);
    };
    match sandbox_usage::debit_payer(db, service, Some(tx)).await {
        Ok(payer) if payer == owner => Ok(Some(service.to_owned())),
        Err(Error::Database(error)) => Err(error.into()),
        _ => Ok(None),
    }
}

async fn recovered(
    db: &Database,
    tx: &mut ClientSession,
    service: &str,
    wallet: &BillingWallet,
    at: DateTime<Utc>,
) -> AppResult<bool> {
    let active: Vec<CreditGrant> = db
        .collection::<CreditGrant>(GRANTS)
        .find(grants::active_for_user_filter(&wallet.owner_id, Some(at)))
        .session(&mut *tx)
        .await?
        .stream(&mut *tx)
        .try_collect()
        .await?;
    Ok(!rules::plan_cma(at, service, wallet, &active)?.restricted()?)
}
