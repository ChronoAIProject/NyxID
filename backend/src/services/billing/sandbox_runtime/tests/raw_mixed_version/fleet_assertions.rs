use crate::models::billing_ledger::COLLECTION_NAME as LEDGER;

use super::{
    APPLICATIONS, BillingService, Document, EVENTS, Fixture, USAGE, WALLETS, application_floor,
    bson, doc, fleet, old_dev_delivery_batch, report, sandbox_usage,
};

pub(super) async fn wallet_document(f: &Fixture) -> Document {
    f.db.collection::<Document>(WALLETS)
        .find_one(doc! {"owner_id": &f.owner})
        .await
        .unwrap()
        .unwrap()
}

pub(super) async fn make_fact_due(f: &Fixture, event_id: &str) {
    let outcome =
        f.db.collection::<Document>(EVENTS)
            .update_one(
                doc! {
                    "event_id": event_id,
                    "validation_status": "validated",
                    "financial_status": {"$in": ["pending", "held"]},
                    "next_application_fact": 0,
                },
                doc! {"$set": {"next_attempt_at": bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
    assert_eq!(
        outcome.matched_count, 1,
        "the financial fact must be queued"
    );
}

pub(super) async fn assert_held(
    f: &Fixture,
    billing: &BillingService,
    event_id: &str,
    initial_wallet: &Document,
    label: &str,
) {
    make_fact_due(f, event_id).await;
    let readiness = report(&f.db, fleet::CAPABILITY).await.unwrap();
    assert!(!(readiness.ready && readiness.activated), "{label}");
    assert!(
        matches!(
            billing.apply_sandbox_usage().await,
            Err(sandbox_usage::Error::Unavailable)
        ),
        "{label}: the queued fact must be held"
    );
    assert!(
        f.db.collection::<Document>(EVENTS)
            .find_one(doc! {
                "event_id": event_id, "validation_status": "validated",
                "financial_status": "held", "next_application_fact": 0,
                "has_applied_facts": false,
            })
            .await
            .unwrap()
            .is_some(),
        "{label}: custody must remain held without advancing application"
    );
    for collection in [APPLICATIONS, USAGE, LEDGER] {
        let rows = f.db.collection::<Document>(collection);
        assert_eq!(
            rows.count_documents(doc! {}).await.unwrap(),
            0,
            "{label}: {collection}"
        );
    }
    assert!(old_dev_delivery_batch(&f.db).await.is_empty(), "{label}");
    assert_eq!(&wallet_document(f).await, initial_wallet, "{label}");
    assert!(application_floor(&f.db).await.is_none(), "{label}");
}
