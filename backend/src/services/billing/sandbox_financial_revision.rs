use mongodb::{
    ClientSession, Database,
    bson::{Bson, DateTime, Document, doc},
};

use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_wallet::{BillingWallet, COLLECTION_NAME},
        credits::Credits,
        sandbox_usage::ProviderTarget,
    },
    services::billing::sandbox_runtime::eligibility::require_paid_wallet,
};

pub(super) const REVISION_FIELD: &str = "sandbox_financial_revision";

/// Publish locally settled exposure with the same transaction as its ledger
/// entry. The provider snapshot generation also fences an in-flight readback.
pub(super) async fn apply_pending_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner_id: &str,
    target: &ProviderTarget,
    adjustment: Credits,
    prepaid_buffer: Option<Credits>,
) -> AppResult<()> {
    let filter = doc! {
        "_id": &target.wallet_id, "owner_id": owner_id,
        "lago_wallet_id": &target.provider_wallet_id,
        "lago_customer_id": &target.customer_id,
        "lago_subscription_id": &target.subscription_id,
        "active_settlement": Bson::Null,
        "active_topup_expiry": Bson::Null,
        "active_wallet_transfer": Bson::Null,
    };
    let current = db
        .collection::<BillingWallet>(COLLECTION_NAME)
        .find_one(filter.clone())
        .session(&mut *session)
        .await?
        .ok_or_else(|| {
            AppError::Conflict("Sandbox wallet changed during financial application".into())
        })?;
    let pending = pending_after_adjustment(&current, adjustment, prepaid_buffer)?;
    let result = db
        .collection::<Document>(COLLECTION_NAME)
        .update_one(
            filter,
            doc! {
                "$set": {"pending_lago_debits": pending, "updated_at": DateTime::now()},
                "$inc": {REVISION_FIELD: 1_i64, "snapshot_generation": 1_i64},
            },
        )
        .session(session)
        .await?;
    if result.matched_count == 1 {
        Ok(())
    } else {
        Err(AppError::Conflict(
            "Sandbox wallet changed during financial application".into(),
        ))
    }
}

fn pending_after_adjustment(
    current: &BillingWallet,
    adjustment: Credits,
    prepaid_buffer: Option<Credits>,
) -> AppResult<Credits> {
    if adjustment > Credits::ZERO {
        require_paid_wallet(current)?;
        let buffer = prepaid_buffer.ok_or(AppError::InsufficientCredits)?;
        if current.available_credits()?.checked_sub(adjustment)? < buffer.checked_neg()? {
            return Err(AppError::InsufficientCredits);
        }
    }
    Ok(current.pending_lago_debits.checked_add(adjustment)?)
}

/// Preserve the applied wallet exposure until a provider refresh can replace
/// it in full. A dead-lettered raw delivery still owns unsettled exposure.
pub(super) async fn can_publish_provider_balance(
    db: &Database,
    session: &mut ClientSession,
    wallet: &BillingWallet,
    can_clear_existing_pending: bool,
) -> AppResult<bool> {
    let filter = if can_clear_existing_pending {
        doc! {"lago_acked":false}
    } else {
        doc! {"$or": [
            {"lago_acked":false},
            {"updated_at":{"$gte":DateTime::from_chrono(wallet.balance_synced_at)}},
        ]}
    };
    let mut filter = filter;
    filter.insert("wallet_id", wallet.id.as_str());
    filter.insert("operation", super::sandbox_usage::application::RAW_ORIGIN);
    Ok(db
        .collection::<Document>(crate::models::usage_meter::COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .session(session)
        .await?
        .is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepaid_wallet() -> BillingWallet {
        let now = DateTime::now();
        mongodb::bson::from_document(doc! {
            "_id":"local-wallet", "owner_id":"local-owner", "lago_customer_id":"local-customer",
            "lago_wallet_id":"provider-wallet", "lago_subscription_id":"provider-subscription",
            "plan_kind":"prepaid", "collection_state":"good",
            "balance_credits":Credits::from_whole(10),
            "reserved_credits":Credits::from_whole(8),
            "pending_lago_debits":Credits::from_whole(2),
            "overdraft_cap_credits":Credits::from_whole(20),
            "updated_at":now, "created_at":now, "balance_synced_at":now,
        })
        .unwrap()
    }

    #[test]
    fn raw_buffer_applies_to_available_balance_and_cannot_stack_with_overdraft() {
        let wallet = prepaid_wallet();
        let proposed = Credits::from_whole(1);
        let one_pico = Credits::from_pico(1).unwrap();
        assert_eq!(wallet.available_credits().unwrap(), Credits::ZERO);
        assert!(matches!(
            pending_after_adjustment(&wallet, proposed, Some(Credits::ZERO)),
            Err(AppError::InsufficientCredits)
        ));
        assert_eq!(
            pending_after_adjustment(&wallet, proposed, Some(proposed)).unwrap(),
            Credits::from_whole(3)
        );
        assert!(matches!(
            pending_after_adjustment(
                &wallet,
                proposed.checked_add(one_pico).unwrap(),
                Some(proposed)
            ),
            Err(AppError::InsufficientCredits)
        ));
    }

    #[test]
    fn expiry_and_transfers_reduce_capacity_but_a_refund_still_applies() {
        let mut wallet = prepaid_wallet();
        wallet.pending_topup_expiry_credits = Credits::from_whole(1);
        wallet.pending_transfer_out_credits = Credits::from_whole(2);
        let one_pico = Credits::from_pico(1).unwrap();
        assert_eq!(wallet.available_credits().unwrap(), Credits::from_whole(-3));
        assert!(matches!(
            pending_after_adjustment(&wallet, one_pico, Some(Credits::from_whole(3))),
            Err(AppError::InsufficientCredits)
        ));
        wallet.suspended = true;
        assert_eq!(
            pending_after_adjustment(&wallet, Credits::from_whole(-3), None).unwrap(),
            Credits::from_whole(-1)
        );
        assert_eq!(
            pending_after_adjustment(&wallet, Credits::ZERO, None).unwrap(),
            wallet.pending_lago_debits
        );
    }

    #[tokio::test]
    async fn concurrent_raw_debits_cannot_spend_the_same_available_credit() {
        let db =
            crate::test_utils::connect_transaction_test_database("sandbox_net_debit_race").await;
        let mut wallet = prepaid_wallet();
        wallet.reserved_credits = Credits::from_whole(7);
        db.collection::<BillingWallet>(COLLECTION_NAME)
            .insert_one(&wallet)
            .await
            .unwrap();
        let target = ProviderTarget {
            wallet_id: wallet.id.clone(),
            provider_wallet_id: wallet.lago_wallet_id.clone().unwrap(),
            customer_id: wallet.lago_customer_id.clone(),
            subscription_id: wallet.lago_subscription_id.clone().unwrap(),
            plan_code: "test-plan".into(),
        };

        let settle = async || {
            use crate::services::transaction_service::{begin_journaled, finish};

            let mut session = begin_journaled(&db).await?;
            let result = apply_pending_in_session(
                &db,
                &mut session,
                &wallet.owner_id,
                &target,
                Credits::from_whole(1),
                Some(Credits::ZERO),
            )
            .await;
            finish(&mut session, result).await
        };
        let (first, second) = tokio::join!(settle(), settle());
        assert!(first.is_ok() ^ second.is_ok(), "{first:?} {second:?}");
        let fresh = db
            .collection::<BillingWallet>(COLLECTION_NAME)
            .find_one(doc! {"_id":&wallet.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fresh.available_credits().unwrap(), Credits::ZERO);
        assert_eq!(fresh.pending_lago_debits, Credits::from_whole(3));
        db.drop().await.unwrap();
    }
}
