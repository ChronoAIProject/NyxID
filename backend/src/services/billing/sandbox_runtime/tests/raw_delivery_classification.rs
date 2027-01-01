use super::*;
use crate::{
    models::usage_meter::UsageMeterRow,
    services::{
        billing::{sandbox_financial_revision::REVISION_FIELD, sandbox_usage::delivery, webhook},
        security_readiness_service::ready_test_replica,
    },
};

pub(super) fn delivery_row(wallet: &BillingWallet, metric: BillingMetric) -> Document {
    let id = Uuid::new_v4().to_string();
    let at = bson::DateTime::from_chrono(Utc::now() - Duration::minutes(2));
    doc! {
        "_id": &id, "transaction_id": &id, "billing_request_id": &id,
        "layer": "platform", "billing_owner_id": &wallet.owner_id, "wallet_id": &wallet.id,
        "actor_user_id": &wallet.owner_id, "credential_class": "user_owned",
        "metric": metric.as_str(), "lago_metric_code": format!("fixture_{}", metric.as_str()),
        "operation": delivery::RAW_ORIGIN, "quantity": 1_i64, "status": "finalized",
        "forwarded": true, "released": true, "lago_acked": false, "attempt": 0_i32,
        "created_at": at, "updated_at": at, "finalized_at": at,
    }
}

#[tokio::test]
async fn raw_debit_off_delivers_requests_with_the_same_operation() {
    let f = fixture("raw_delivery_same_operation").await;
    let wallet = wallet(&f).await;
    let rows = f.db.collection::<Document>(USAGE);
    let requests = delivery_row(&wallet, BillingMetric::Requests);
    let raw = METRICS.map(|metric| delivery_row(&wallet, metric));
    rows.insert_many(std::iter::once(requests.clone()).chain(raw.iter().cloned()))
        .await
        .unwrap();

    let stats = f
        .billing
        .reconciler()
        .run_once_failing_for_test(&["wallet_balances"])
        .await;
    assert_eq!(stats.pushed, 1);
    let transaction = requests.get_str("transaction_id").unwrap();
    assert!(f.provider.events.lock().unwrap().contains_key(transaction));
    assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        rows.count_documents(doc! {"lago_acked":true})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rows.count_documents(doc! {"lago_acked":false})
            .await
            .unwrap(),
        3
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn paused_debit_excludes_only_raw_sandbox_usage_from_maintenance_delivery() {
    let f = fixture("raw_delivery_paused").await;
    let (_, billing) = super::raw_finance::setup_authority(&f).await;
    // No policy has been published yet.
    billing.prepare_sandbox_usage_debit().await.unwrap();
    assert!(billing.sandbox_debit_retry.lock().unwrap().is_some());
    let wallet = wallet(&f).await;
    let rows = f.db.collection::<Document>(USAGE);
    let request = delivery_row(&wallet, BillingMetric::Requests);
    let raw = delivery_row(&wallet, METRICS[0]);
    rows.insert_many([request.clone(), raw.clone()])
        .await
        .unwrap();

    let stats = billing.reconciler().push_usage_for_test().await.unwrap();
    assert_eq!(stats.pushed, 1);
    assert!(
        f.provider
            .events
            .lock()
            .unwrap()
            .contains_key(request.get_str("transaction_id").unwrap())
    );
    assert_eq!(
        rows.find_one(doc! {"_id":raw.get_str("_id").unwrap()})
            .await
            .unwrap(),
        Some(raw)
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_delivery_rust_and_mongo_predicates_classify_the_same_rows() {
    let db = crate::test_utils::connect_transaction_test_database("raw_delivery_predicates").await;
    let wallet: BillingWallet = bson::from_document(doc! {
        "_id":"wallet", "owner_id":"owner", "lago_customer_id":"owner", "plan_kind":"prepaid",
        "balance_credits":0, "reserved_credits":0, "overdraft_cap_credits":0,
        "has_payment_instrument":false, "suspended":false, "collection_state":"good",
        "created_at":bson::DateTime::now(), "updated_at":bson::DateTime::now(),
        "balance_synced_at":bson::DateTime::now(),
    })
    .unwrap();
    let rows = db.collection::<Document>(USAGE);
    for metric in METRICS.into_iter().chain([BillingMetric::Requests]) {
        for operation in [Some(delivery::RAW_ORIGIN), Some("other"), None] {
            let mut row = delivery_row(&wallet, metric);
            if let Some(operation) = operation {
                row.insert("operation", operation);
            } else {
                row.remove("operation");
            }
            let expected =
                metric != BillingMetric::Requests && operation == Some(delivery::RAW_ORIGIN);
            assert_eq!(
                delivery::is_raw_origin(
                    &bson::from_document::<UsageMeterRow>(row.clone()).unwrap()
                ),
                expected
            );
            let mut query = delivery::raw_usage_filter();
            query.insert("_id", row.get_str("_id").unwrap());
            rows.insert_one(row).await.unwrap();
            assert_eq!(rows.find_one(query).await.unwrap().is_some(), expected);
        }
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_balance_publication_preserves_exposure_without_blocking_ordinary_requests() {
    let f = fixture("raw_balance_same_operation").await;
    ready_test_replica(&f.db).await;
    let initial = wallet(&f).await;
    let pending = Credits::from_whole(2);
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"_id":&initial.id},
            doc! {"$set":{
                REVISION_FIELD:1_i64, "pending_lago_debits":pending,
            }},
        )
        .await
        .unwrap();

    let rows = f.db.collection::<Document>(USAGE);
    let mut requests = delivery_row(&initial, BillingMetric::Requests);
    requests.insert("updated_at", bson::DateTime::now());
    rows.insert_one(requests.clone()).await.unwrap();

    let balance = Credits::from_whole(9);
    let refresh = |snapshot: BillingWallet| {
        let db = f.db.clone();
        async move {
            webhook::refresh_wallet_balance(&db, &snapshot, balance)
                .await
                .unwrap()
        }
    };
    assert!(refresh(wallet(&f).await).await.is_some());
    assert_eq!(wallet(&f).await.pending_lago_debits, pending);

    let mut second = delivery_row(&initial, METRICS[1]);
    second.insert("funding", doc! {"wallet_charge_credits":pending});
    second.insert("raw_attempt", "open");
    let id = second.get_str("_id").unwrap();
    rows.insert_one(&second).await.unwrap();
    assert!(refresh(wallet(&f).await).await.is_none());
    rows.update_one(doc! {"_id":id}, doc! {"$unset":{"raw_attempt":""}})
        .await
        .unwrap();
    assert!(refresh(wallet(&f).await).await.is_some());
    super::super::super::reconcile::mark_lago_acked(&f.db, id)
        .await
        .unwrap();
    // Only a full refresh can remove the acknowledgement from local pending.
    rows.update_one(
        doc! {"_id":id},
        doc! {"$set":{"updated_at":bson::DateTime::from_millis(0)}},
    )
    .await
    .unwrap();
    assert!(refresh(wallet(&f).await).await.is_none());
    assert_eq!(wallet(&f).await.pending_lago_debits, pending);

    // The ordinary check now permits a clear. A true raw row still blocks
    // publication independently, even outside the ordinary finalized query.
    rows.update_one(
        doc! {"_id":requests.get_str("_id").unwrap()},
        doc! {"$set":{"lago_acked":true}},
    )
    .await
    .unwrap();
    rows.update_one(
        doc! {"_id":id},
        doc! {"$set":{
            "lago_acked":false, "status":"dead_letter", "last_error":"fixture rejection",
        }},
    )
    .await
    .unwrap();
    assert!(refresh(wallet(&f).await).await.is_none());
    assert_eq!(wallet(&f).await.pending_lago_debits, pending);
    rows.update_one(doc! {"_id":id}, doc! {"$set":{"lago_acked":true}})
        .await
        .unwrap();
    assert!(refresh(wallet(&f).await).await.is_some());
    assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
    // A later timestamp alone cannot restore the mark after a full refresh.
    rows.update_one(
        doc! {"_id":id},
        doc! {"$set":{"updated_at":bson::DateTime::now()}},
    )
    .await
    .unwrap();
    rows.insert_one(delivery_row(&initial, BillingMetric::Requests))
        .await
        .unwrap();
    assert!(refresh(wallet(&f).await).await.is_some());
    f.db.drop().await.unwrap();
}
