use super::*;
use crate::{
    models::billing_topup_session::{BillingTopUpSession, COLLECTION_NAME as ORDERS},
    services::billing::{
        purchases::reversals::{apply, claim_dispatch},
        stripe::{Stripe, StripeMode, StripeSettings},
    },
};

async fn order(f: &Fixture) -> BillingTopUpSession {
    let now = bson::DateTime::now();
    let id = Uuid::new_v4().to_string();
    let row = doc! {
        "_id":&id, "owner_id":&f.owner, "lago_wallet_id":"test-wallet",
        "idempotency_key":&id, "amount_credits":10_i64, "status":"checkout_created",
        "created_at":now, "updated_at":now,
        "stripe_purchase":{
            "account_id":"fixture", "customer_id":&f.owner, "currency":"USD",
            "subtotal_minor":1000_i64, "unit_amount_minor":100_i64, "offer_version":"fixture",
            "return_url":"", "checkout_expires_at":now, "credits_available_at":now,
            "reversal_totals_agree":true, "reversal_review_required":true,
            "reversals":[{"provider_id":"re_fixture", "status":"succeeded", "amount_minor":600_i64,
                "decision":{"state":"pending", "decision_id":Uuid::new_v4().to_string(),
                "action":"reverse_credits", "credits":6_i64, "reason":"fixture", "dispatch_started":false}
            }],
        }
    };
    f.db.collection::<Document>(ORDERS)
        .insert_one(&row)
        .await
        .unwrap();
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"stripe_enrollment":{
                "stripe_account_id":"fixture","stripe_customer_id":&f.owner,
                "lago_wallet_id":"test-wallet","lago_subscription_id":"test-subscription",
                "plan_code":&f.provider.plan, "reversal_holds":[&id],
            }}},
        )
        .await
        .unwrap();
    bson::from_document(row).unwrap()
}

async fn dispatch(f: &Fixture, order: &BillingTopUpSession) -> AppResult<()> {
    let stripe = Stripe::with_endpoint(
        StripeSettings {
            mode: StripeMode::Test,
            account_id: "fixture".into(),
            portal_configuration_id: String::new(),
            offer_version: "fixture".into(),
            unit_amount_minor: 100,
            maximum_subtotal_minor: 10_000,
        },
        "https://example.test",
        String::new(),
        String::new(),
        String::new(),
        "https://example.test",
    )?;
    apply(&f.db, f.provider.as_ref(), &stripe, order).await
}

async fn assert_applied(f: &Fixture, order: &BillingTopUpSession, protected: i64) {
    let decision = order.stripe_purchase.as_ref().unwrap().reversals[0]
        .decision
        .as_ref()
        .unwrap();
    assert_eq!(
        *f.provider.reversals.lock().unwrap(),
        [(order.id.clone(), decision.decision_id.clone(), protected)]
    );
    assert_eq!(f.db.collection::<Document>(ORDERS).count_documents(doc! {
        "_id":&order.id, "stripe_purchase.reversal_review_required":false,
        "stripe_purchase.reversals.0.decision.state":"applied",
        "stripe_purchase.reversals.0.decision.lago_void_transaction_id":&decision.decision_id,
    }).await.unwrap(),1);
    assert!(
        wallet(f)
            .await
            .stripe_enrollment
            .unwrap()
            .reversal_holds
            .is_empty()
    );
}

async fn with_refusal(code: &str) -> Fixture {
    let f = charged().await;
    reject(&f, code);
    age(&f, 45).await;
    assert_eq!(push(&f).await, 1);
    assert!(refresh(&f, 10).await);
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::from_whole(1));
    f
}

#[tokio::test]
async fn stripe_refund_releases_the_hold_and_protects_a_pending_closed_period_charge() {
    let f = with_refusal("closed_period").await;
    let purchase = order(&f).await;
    dispatch(&f, &purchase).await.unwrap();
    // One credit at the provider plus one still local.
    assert_applied(&f, &purchase, 200).await;
    let w = wallet(&f).await;
    assert_eq!(w.pending_lago_debits, Credits::from_whole(1));
    assert_eq!(w.available_credits().unwrap(), Credits::from_whole(2));
    assert_eq!(
        f.db.collection::<Document>(USAGE)
            .count_documents(doc! {"lago_acked":false,"raw_refusal":"closed_period"})
            .await
            .unwrap(),
        1
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_refund_protects_a_refused_charge_through_later_delivery() {
    let f = with_refusal(METRIC).await;
    let purchase = order(&f).await;
    dispatch(&f, &purchase).await.unwrap();
    assert_applied(&f, &purchase, 200).await;
    age(&f, 305).await;
    assert_eq!(replay(&f).await, 1);
    webhook::service_refresh_requests(&f.db, f.provider.as_ref())
        .await
        .unwrap();
    let w = wallet(&f).await;
    assert_eq!(w.pending_lago_debits, Credits::ZERO);
    assert_eq!(w.available_credits().unwrap(), Credits::from_whole(2));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_refund_counts_only_positive_local_rows_toward_protection() {
    let f = with_refusal(METRIC).await;
    let mut credit = delivery_row(&wallet(&f).await, METRICS[2]);
    credit.insert(
        "funding",
        doc! {"wallet_charge_credits":Credits::from_whole(-2)},
    );
    f.db.collection::<Document>(USAGE)
        .insert_one(credit)
        .await
        .unwrap();
    assert!(refresh(&f, 10).await);
    assert_eq!(
        wallet(&f).await.pending_lago_debits,
        Credits::from_whole(-1)
    );
    let purchase = order(&f).await;
    dispatch(&f, &purchase).await.unwrap();
    assert_applied(&f, &purchase, 200).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_refund_waits_for_ordinary_pending_even_with_a_resting_charge() {
    let f = with_refusal(METRIC).await;
    let purchase = order(&f).await;
    ordinary(&f).await;
    assert!(matches!(
        dispatch(&f, &purchase).await,
        Err(AppError::Conflict(_))
    ));
    assert!(f.provider.reversals.lock().unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_dispatch_checks_the_pending_amount_and_concurrent_delivery() {
    let f = with_refusal(METRIC).await;
    let purchase = order(&f).await;
    let w = wallet(&f).await;
    let authority = doc! {"provider_id":"re_fixture","decision.state":"pending"};
    let claim = || claim_dispatch(&f.db, &purchase.id, &authority, Some((&w, false)));
    let wallets = f.db.collection::<Document>(WALLETS);
    let set_pending = |amount| {
        wallets.update_one(
            doc! {"_id":&w.id},
            doc! {"$set":{"pending_lago_debits":amount}},
        )
    };
    set_pending(Credits::ZERO).await.unwrap();
    assert!(matches!(claim().await, Err(AppError::Conflict(_))));
    set_pending(w.pending_lago_debits).await.unwrap();
    age(&f, 305).await;
    let (accepted, resume) = pause_acceptance(&f);
    let race = async {
        tokio::time::timeout(std::time::Duration::from_secs(30), accepted)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(claim().await, Err(AppError::Conflict(_))));
        resume.send(()).unwrap();
    };
    let (sent, ()) = tokio::join!(replay(&f), race);
    assert_eq!(sent, 1);
    assert_eq!(
        f.db.collection::<Document>(ORDERS)
            .count_documents(doc! {
                "_id":&purchase.id,"stripe_purchase.reversals.0.decision.dispatch_started":false
            })
            .await
            .unwrap(),
        1
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_retry_after_claim_waits_for_raw_ack_refresh_and_reuses_the_decision() {
    let f = with_refusal(METRIC).await;
    let purchase = order(&f).await;
    let w = wallet(&f).await;
    let authority = doc! {"provider_id":"re_fixture","decision.state":"pending"};
    assert!(
        claim_dispatch(&f.db, &purchase.id, &authority, Some((&w, false)))
            .await
            .unwrap()
    );
    // Stop after the order and wallet commit, before calling the provider.
    age(&f, 305).await;
    assert_eq!(replay(&f).await, 1);
    let reads = f.provider.usage_reads.load(Ordering::SeqCst);
    dispatch(&f, &purchase).await.unwrap();
    assert_eq!(f.provider.usage_reads.load(Ordering::SeqCst), reads);
    assert!(f.provider.reversals.lock().unwrap().is_empty());
    webhook::service_refresh_requests(&f.db, f.provider.as_ref())
        .await
        .unwrap();
    let refreshed = wallet(&f).await;
    assert_eq!(refreshed.pending_lago_debits, Credits::ZERO);
    assert_eq!(
        refreshed.stripe_enrollment.unwrap().reversal_holds,
        std::slice::from_ref(&purchase.id)
    );
    dispatch(&f, &purchase).await.unwrap();
    assert_applied(&f, &purchase, 200).await;
    // The retry claim and the final balance publication each fence the wallet.
    assert_eq!(
        wallet(&f).await.snapshot_generation,
        refreshed.snapshot_generation + 2
    );
    f.db.drop().await.unwrap();
}
