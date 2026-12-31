//! Only the refresh transaction can pair a settled wallet reading with the
//! effective balance it actually installed. Partial snapshots retain exposure.
use super::super::{grants, lago_client::WalletPair};
use super::{crossing::Baseline, *};
use crate::models::{
    billing_wallet::BillingWallet,
    credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant},
};
use futures::TryStreamExt;

pub(in crate::services::billing) struct Refresh {
    published: bool,
    had_pair: bool,
    crossing: bool,
}

impl Refresh {
    pub fn read(row: &Document, raw: bool) -> Option<Self> {
        let had_pair = row.contains_key("cma_wallet_pair");
        if !raw
            && !had_pair
            && !row.contains_key("cma_crossing")
            && !row.contains_key("cma_standing")
        {
            return None;
        }
        Some(Self {
            published: row
                .get_document("cma_standing")
                .ok()
                .and_then(|state| state.get("reason"))
                .is_some_and(|value| {
                    bson::from_bson::<Reason>(value.clone()).is_ok_and(Reason::is_restricted)
                }),
            had_pair,
            crossing: row.contains_key("cma_crossing"),
        })
    }

    pub fn has_evidence(&self) -> bool {
        self.had_pair || self.crossing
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
        if let Some(service) = selected_service(db, tx, &wallet.owner_id).await? {
            let pair =
                pair.filter(|p| Some(p.wallet_id.as_str()) == wallet.lago_wallet_id.as_deref());
            if let Some(pair) = pair {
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
            }
            if self.crossing {
                if (!self.published || pair.is_some())
                    && recovered(db, tx, &service, wallet, now()).await?
                {
                    unset.insert("cma_crossing", "");
                } else if pair.is_some() {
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

pub(super) async fn selected_service(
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
    Ok(rules::plan_cma(at, service, wallet, &active)?.current_reason()? == Reason::Ok)
}
