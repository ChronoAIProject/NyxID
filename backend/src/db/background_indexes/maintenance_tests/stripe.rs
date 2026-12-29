use super::*;
use recovery_indexes::{
    STRIPE_PENDING, STRIPE_RECENT, STRIPE_VERIFICATION, pending_capture, pending_purchases,
};

async fn stripe_setup(index: Index) -> Database {
    let db = crate::test_utils::connect_transaction_test_database("stripe_recovery_plans").await;
    let (keys, partial) = if index.collection == STRIPE_VERIFICATION.collection {
        (
            doc! {"stripe_enrollment.stripe_account_id":1,"stripe_enrollment.last_verification_attempt":1,"_id":1},
            doc! {"stripe_enrollment.stripe_account_id":{"$type":"string"}},
        )
    } else {
        (
            doc! {"stripe_purchase.account_id":1,"updated_at":1,"_id":1},
            doc! {"stripe_purchase.account_id":{"$type":"string"}},
        )
    };
    db.collection::<Document>(index.collection)
        .create_index(
            IndexModel::builder()
                .keys(keys)
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(partial)
                        .build(),
                )
                .build(),
        )
        .await
        .unwrap();
    db
}

fn wallet_filter() -> Document {
    doc! {
        "stripe_enrollment.stripe_account_id":"acct",
        "stripe_enrollment.livemode":true,
        "stripe_enrollment.activated_at":{"$type":"date"},
        "$or":[
            {"stripe_enrollment.usage_verified_until":null},
            {"stripe_enrollment.usage_verified_until":{"$lte":time(5)}},
        ]
    }
}

fn wallet(id: &str, attrs: Document) -> Document {
    let mut enrollment = doc! {"stripe_account_id":"acct","livemode":true,"activated_at":time(0)};
    enrollment.extend(attrs);
    doc! {"_id":id,"stripe_enrollment":enrollment}
}

#[tokio::test]
async fn verification_keeps_missing_deadlines_and_attempt_order() {
    let db = stripe_setup(STRIPE_VERIFICATION).await;
    let name = STRIPE_VERIFICATION.collection;
    db.collection::<Document>(name)
        .insert_many([
            wallet("missing", doc! {}),
            wallet(
                "null",
                doc! {"usage_verified_until":null,"last_verification_attempt":time(1)},
            ),
            wallet(
                "due",
                doc! {"usage_verified_until":time(5),"last_verification_attempt":time(1)},
            ),
            wallet("fresh", doc! {"usage_verified_until":time(6)}),
            wallet("off", doc! {"activated_at":null}),
            wallet("test", doc! {"livemode":false}),
        ])
        .await
        .unwrap();
    let sort = doc! {"stripe_enrollment.last_verification_attempt":1,"_id":1};
    let before = ids(&db, name, wallet_filter(), sort.clone(), 20).await;
    assert_eq!(before, ["missing", "due", "null"]);
    install(&db, STRIPE_VERIFICATION).await;
    assert_eq!(ids(&db, name, wallet_filter(), sort, 20).await, before);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn verification_skips_current_wallets() {
    let db = stripe_setup(STRIPE_VERIFICATION).await;
    let name = STRIPE_VERIFICATION.collection;
    let rows = db.collection::<Document>(name);
    rows.insert_one(wallet("due", doc! {})).await.unwrap();
    install(&db, STRIPE_VERIFICATION).await;
    for size in [128, 4096] {
        rows.insert_many((0..size).map(|i| {
            wallet(
                &format!("{size}-{i}"),
                doc! {"usage_verified_until":time(i+6),"last_verification_attempt":time(i)},
            )
        }))
        .await
        .unwrap();
        check_work(
            &db,
            name,
            wallet_filter(),
            doc! {"stripe_enrollment.last_verification_attempt":1,"_id":1},
            20,
            1,
        )
        .await;
    }
    db.drop().await.unwrap();
}

fn purchase(id: &str, paid: i64, attrs: Document) -> Document {
    let mut purchase = doc! {"account_id":"acct","livemode":true,"expired":false,
    "credits_available_at":time(1),"stripe_invoice_id":"paid"};
    purchase.extend(attrs);
    doc! {"_id":id,"updated_at":time(2),"paid_at":time(paid),"stripe_purchase":purchase}
}

fn purchase_filters() -> [(Document, Document); 3] {
    let permitted = doc! {"stripe_purchase.account_id":"acct","stripe_purchase.livemode":true,
    "stripe_purchase.expired":false,"stripe_purchase.async_failed":{"$ne":true}};
    let open = vec![
        doc! {"stripe_purchase.credits_available_at":null},
        doc! {"stripe_purchase.stripe_invoice_id":null,"paid_at":{"$type":"date"}},
        doc! {"stripe_purchase.reversal_review_required":true},
    ];
    let mut pending = permitted.clone();
    pending.insert("$or", open.clone());
    let mut recent = permitted.clone();
    recent.extend(doc! {"$nor":open,"paid_at":{"$gte":time(5)},"updated_at":{"$lte":time(4)}});
    let capture = doc! {"stripe_purchase.account_id":"acct","stripe_purchase.livemode":true,
    "stripe_purchase.credits_available_at":{"$type":"date"},"$or":[
        {"stripe_purchase.customer_resync":"pending","stripe_purchase.profile_capture.state":{"$ne":"pending"}},
        {"stripe_purchase.profile_capture.state":"pending","$or":[
            {"stripe_purchase.profile_capture.next_attempt_at":null},
            {"stripe_purchase.profile_capture.next_attempt_at":{"$lte":time(5)}}
        ]}
    ]};
    [
        (pending, pending_purchases(&permitted)),
        (capture, pending_capture("acct", true, time(5))),
        (recent.clone(), recent),
    ]
}

#[tokio::test]
async fn open_capture_and_recent_keep_backoff_legacy_rows_and_id_order() {
    let db = stripe_setup(STRIPE_PENDING).await;
    let name = STRIPE_PENDING.collection;
    let mut legacy = purchase("legacy", 5, doc! {});
    legacy
        .get_document_mut("stripe_purchase")
        .unwrap()
        .remove("credits_available_at");
    db.collection::<Document>(name).insert_many([
        legacy,
        purchase("open",4,doc! {"credits_available_at":null}),
        purchase("invoice",5,doc! {"stripe_invoice_id":null}),
        purchase("review",6,doc! {"reversal_review_required":true}),
        purchase("wait",4,doc! {"customer_resync":"pending","profile_capture":{"state":"pending","next_attempt_at":time(6)}}),
        purchase("due",3,doc! {"profile_capture":{"state":"pending","next_attempt_at":time(5)}}),
        purchase("retry",2,doc! {"profile_capture":{"state":"pending","next_attempt_at":null}}),
        purchase("sync",2,doc! {"customer_resync":"pending"}),
        purchase("recent",5,doc! {}),
        purchase("also",6,doc! {}),
        purchase("expired",5,doc! {"expired":true}),
        purchase("other",4,doc! {"account_id":"other","credits_available_at":null}),
        purchase("live",6,doc! {"livemode":false,"customer_resync":"pending"}),
    ]).await.unwrap();
    let sort = doc! {"updated_at":1,"_id":1};
    let mut before = Vec::new();
    for (old, _) in purchase_filters() {
        before.push(ids(&db, name, old, sort.clone(), 64).await);
    }
    assert_eq!(before[0], ["invoice", "legacy", "open", "review"]);
    assert_eq!(before[1], ["due", "retry", "sync"]);
    assert_eq!(before[2], ["also", "recent"]);
    install(&db, STRIPE_PENDING).await;
    install(&db, STRIPE_RECENT).await;
    for ((_, new), expected) in purchase_filters().into_iter().zip(before) {
        assert_eq!(ids(&db, name, new, sort.clone(), 64).await, expected);
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn open_capture_and_recent_skip_completed_old_purchases() {
    let db = stripe_setup(STRIPE_PENDING).await;
    let name = STRIPE_PENDING.collection;
    let rows = db.collection::<Document>(name);
    rows.insert_many([
        purchase("open", 1, doc! {"credits_available_at":null}),
        purchase("capture", 1, doc! {"customer_resync":"pending"}),
        purchase("recent", 5, doc! {}),
    ])
    .await
    .unwrap();
    install(&db, STRIPE_PENDING).await;
    install(&db, STRIPE_RECENT).await;
    for size in [128, 4096] {
        rows.insert_many((0..size).map(|i| purchase(&format!("{size}-{i}"), -i, doc! {})))
            .await
            .unwrap();
        for (_, query) in purchase_filters() {
            check_work(&db, name, query, doc! {"updated_at":1,"_id":1}, 64, 1).await;
        }
    }
    db.drop().await.unwrap();
}
