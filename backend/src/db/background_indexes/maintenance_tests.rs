use super::*;
use futures::TryStreamExt;
use recovery_indexes::{
    GRANT_LEDGER, GRANT_LOCKS, PERIOD_LOCKS, PUSH, TERMINAL, push_filter, terminal_filter,
};

mod stripe;

fn time(ms: i64) -> bson::DateTime {
    bson::DateTime::from_millis(ms)
}

async fn setup(collection: &str, keys: Document) -> Database {
    let db = crate::test_utils::connect_transaction_test_database("maintenance_query").await;
    db.collection::<Document>(collection)
        .create_index(IndexModel::builder().keys(keys).build())
        .await
        .unwrap();
    db
}

async fn install(db: &Database, index: Index) {
    assert!(index.attempt(db, &Runtime::default()).await.unwrap());
}

async fn ids(
    db: &Database,
    collection: &str,
    filter: Document,
    sort: Document,
    limit: i64,
) -> Vec<String> {
    db.collection::<Document>(collection)
        .find(filter)
        .sort(sort)
        .limit(limit)
        .await
        .unwrap()
        .map_ok(|row| row.get_str("_id").unwrap().to_owned())
        .try_collect()
        .await
        .unwrap()
}

async fn check_work(
    db: &Database,
    collection: &str,
    filter: Document,
    sort: Document,
    limit: i64,
    expected: i32,
) {
    let result = db
        .run_command(doc! {
            "explain":{"find":collection,"filter":filter,"sort":sort,"limit":limit},
            "verbosity":"executionStats"
        })
        .await
        .unwrap();
    let stats = result.get_document("executionStats").unwrap();
    assert_eq!(stats.get_i32("nReturned").unwrap(), expected);
    for key in ["totalKeysExamined", "totalDocsExamined"] {
        assert!(stats.get_i32(key).unwrap() <= expected + 8, "{stats:?}");
    }
}

async fn push_setup() -> Database {
    setup(
        PUSH.collection,
        doc! {"status":1,"lago_acked":1,"updated_at":1},
    )
    .await
}

fn meter(id: &str, updated: i64) -> Document {
    doc! {"_id":id, "updated_at":time(updated), "status":"finalized","released":true,
    "lago_acked":false,"wallet_id":id,"quantity":0_i64}
}

#[tokio::test]
async fn push_keeps_legacy_order_and_sandbox_gate() {
    let db = push_setup().await;
    let collection = PUSH.collection;
    let mut rows = vec![meter("z", 2), meter("a", 2), meter("cutoff", 5)];
    for (i, attrs) in [
        doc! {"quantity":1_i32},
        doc! {"wallet_id":null},
        doc! {"quantity":null},
        doc! {"wallet_id":[null,"a"]},
        doc! {"quantity":"bad"},
        doc! {"released":false},
        doc! {"operation":"raw_usage_v2","metric":"sandbox_cpu_millis_seconds"},
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = meter(&i.to_string(), 1);
        row.extend(attrs);
        rows.push(row);
    }
    for key in ["wallet_id", "quantity", "released", "lago_acked"] {
        let mut row = meter(key, 1);
        row.remove(key);
        rows.push(row);
    }
    db.collection::<Document>(collection)
        .insert_many(rows)
        .await
        .unwrap();
    let sort = doc! {"updated_at":1};
    let mut old = doc! {"status":"finalized","released":true,"lago_acked":false,
    "wallet_id":{"$ne":null},"quantity":{"$ne":null},"updated_at":{"$lt":time(5)}};
    let all = ids(&db, collection, old.clone(), sort.clone(), 100).await;
    old.insert("$nor", vec![doc! {"operation":"raw_usage_v2","metric":{"$in":["sandbox_cpu_millis_seconds","sandbox_memory_mib_seconds","sandbox_disk_gib_seconds"]}}]);
    let gated = ids(&db, collection, old, sort.clone(), 100).await;
    assert_eq!(all, ["0", "4", "6", "z", "a"]);
    assert_eq!(gated, ["0", "4", "z", "a"]);
    install(&db, PUSH).await;
    assert_eq!(
        ids(
            &db,
            collection,
            push_filter(time(5), true),
            sort.clone(),
            100
        )
        .await,
        all
    );
    assert_eq!(
        ids(&db, collection, push_filter(time(5), false), sort, 100).await,
        gated
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn push_skips_walletless_and_acknowledged_history() {
    let db = push_setup().await;
    let rows = db.collection::<Document>(PUSH.collection);
    rows.insert_one(meter("open", 2)).await.unwrap();
    install(&db, PUSH).await;
    for size in [128, 4096] {
        rows.insert_many((0..size).map(|i| {
            let mut row = meter(&format!("old-{size}-{i}"), 1);
            match i % 4 {
                0 => row.remove("wallet_id"),
                1 => row.insert("wallet_id", Bson::Null),
                2 => row.insert("quantity", Bson::Null),
                _ => row.insert("lago_acked", true),
            };
            row
        }))
        .await
        .unwrap();
        for allow_raw in [true, false] {
            check_work(
                &db,
                PUSH.collection,
                push_filter(time(5), allow_raw),
                doc! {"updated_at":1},
                100,
                1,
            )
            .await;
        }
    }
    db.drop().await.unwrap();
}

fn settlement_keys() -> Document {
    doc! {"status":1,"released":1,"settlement_next_retry_at":1,"finalized_at":1}
}

#[tokio::test]
async fn terminal_release_keeps_malformed_and_legacy_rows_in_order() {
    let db = setup(TERMINAL.collection, settlement_keys()).await;
    let rows = db.collection::<Document>(TERMINAL.collection);
    let mut mixed = vec![
        doc! {"_id":"missing"},
        doc! {"_id":"null","funding":null},
        doc! {"_id":"open","funding":{"settled":false}},
        doc! {"_id":"old","funding":{}},
        doc! {"_id":"null-flag","funding":{"settled":null}},
        doc! {"_id":"legacy","funding":{"settled":1}},
        doc! {"_id":"corrupt","funding":"bad"},
        doc! {"_id":"empty","funding":[]},
        doc! {"_id":"true-array","funding":{"settled":[null,true]}},
        doc! {"_id":"null-array","funding":[null,{}]},
        doc! {"_id":"settled","funding":{"settled":true}},
    ];
    for row in &mut mixed {
        row.extend(doc! {"status":"failed","released":true,"updated_at":time(2)});
    }
    mixed.push(doc! {"_id":"abandoned","status":"abandoned","released":true,"funding":{},"updated_at":time(1)});
    mixed.push(doc! {"_id":"held","status":"failed","released":false,"funding":{}});
    rows.insert_many(mixed).await.unwrap();
    let old = doc! {"released":true,"status":{"$in":["failed","abandoned"]},
    "funding":{"$ne":null},"funding.settled":{"$ne":true}};
    let sort = doc! {"updated_at":1};
    let before = ids(&db, TERMINAL.collection, old, sort.clone(), 500).await;
    assert_eq!(before.len(), 7);
    assert_eq!(before[0], "abandoned");
    install(&db, TERMINAL).await;
    assert_eq!(
        ids(&db, TERMINAL.collection, terminal_filter(), sort, 500).await,
        before
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn terminal_release_skips_closed_history() {
    let db = setup(TERMINAL.collection, settlement_keys()).await;
    let rows = db.collection::<Document>(TERMINAL.collection);
    rows.insert_one(doc! {"status":"failed","released":true,"funding":{}})
        .await
        .unwrap();
    install(&db, TERMINAL).await;
    for size in [128, 4096] {
        rows.insert_many((0..size).map(|i| {
            let mut row = doc! {"status":"abandoned","released":true,"updated_at":time(i)};
            match i % 3 {
                0 => row.insert("funding", doc! {"settled":true}),
                1 => row.insert("funding", Bson::Null),
                _ => None,
            };
            row
        }))
        .await
        .unwrap();
        check_work(
            &db,
            TERMINAL.collection,
            terminal_filter(),
            doc! {"updated_at":1},
            500,
            1,
        )
        .await;
    }
    db.drop().await.unwrap();
}

async fn locks_setup(index: Index) -> Database {
    let db = crate::test_utils::connect_transaction_test_database("settlement_locks").await;
    db.collection::<Document>(index.collection)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"active_settlement.updated_at":1})
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await
        .unwrap();
    db
}

#[tokio::test]
async fn active_locks_keep_missing_and_null_times_in_both_collections() {
    for index in [GRANT_LOCKS, PERIOD_LOCKS] {
        let db = locks_setup(index).await;
        db.collection::<Document>(index.collection)
            .insert_many([
                doc! {"_id":"missing"},
                doc! {"_id":"null","active_settlement":null},
                doc! {"_id":"later","active_settlement":{"updated_at":time(2)}},
                doc! {"_id":"old","active_settlement":{"usage_row_id":"old"}},
                doc! {"_id":"null-time","active_settlement":{"updated_at":null}},
                doc! {"_id":"first","active_settlement":{"updated_at":time(1)}},
            ])
            .await
            .unwrap();
        let filter = doc! {"active_settlement":{"$type":"object"}};
        let sort = doc! {"active_settlement.updated_at":1};
        let before = ids(&db, index.collection, filter.clone(), sort.clone(), 500).await;
        assert_eq!(before.len(), 4);
        install(&db, index).await;
        assert_eq!(ids(&db, index.collection, filter, sort, 500).await, before);
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn active_locks_skip_unlocked_history_in_both_collections() {
    for index in [GRANT_LOCKS, PERIOD_LOCKS] {
        let db = locks_setup(index).await;
        let rows = db.collection::<Document>(index.collection);
        rows.insert_one(doc! {"active_settlement":{}})
            .await
            .unwrap();
        install(&db, index).await;
        for size in [128, 4096] {
            rows.insert_many((0..size).map(|i| {
                if i % 2 == 0 {
                    doc! {"active_settlement":null}
                } else {
                    doc! {"status":"expired"}
                }
            }))
            .await
            .unwrap();
            check_work(
                &db,
                index.collection,
                doc! {"active_settlement":{"$type":"object"}},
                doc! {"active_settlement.updated_at":1},
                500,
                1,
            )
            .await;
        }
        db.drop().await.unwrap();
    }
}

async fn grant_setup() -> Database {
    let db = setup(
        GRANT_LEDGER.collection,
        doc! {"issued_ledgered_at":1,"terminal_ledgered_at":1,"created_at":1},
    )
    .await;
    db.collection::<Document>(GRANT_LEDGER.collection)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"status":1,"expires_at":1})
                .build(),
        )
        .await
        .unwrap();
    db
}

#[tokio::test]
async fn grant_journal_keeps_transfer_exclusion_missing_fields_and_id_order() {
    let db = grant_setup().await;
    let name = GRANT_LEDGER.collection;
    db.collection::<Document>(name).insert_many([
        doc! {"_id":"issue","status":"active","created_at":time(1)},
        doc! {"_id":"transfer","transfer_origin":{}},
        doc! {"_id":"both","status":"revoked","issued_ledgered_at":null,"created_at":time(1)},
        doc! {"_id":"transfer-end","transfer_origin":{},"status":"expired","terminal_ledgered_at":null},
        doc! {"_id":"end","status":"expired","issued_ledgered_at":time(0),"created_at":time(2)},
        doc! {"_id":"closed","status":"revoked","issued_ledgered_at":time(0),"terminal_ledgered_at":time(1)},
    ]).await.unwrap();
    let old = doc! {"$or":[
        {"issued_ledgered_at":null,"transfer_origin":null},
        {"status":{"$in":["expired","revoked"]},"$or":[{"terminal_ledgered_at":null},{"terminal_ledgered_at":{"$exists":false}}]},
    ]};
    let sort = doc! {"created_at":1,"_id":1};
    let before = ids(&db, name, old, sort.clone(), 500).await;
    assert_eq!(before, ["transfer-end", "both", "issue", "end"]);
    install(&db, GRANT_LEDGER).await;
    assert_eq!(
        ids(
            &db,
            name,
            recovery_indexes::pending_grant_events(),
            sort,
            500
        )
        .await,
        before
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn grant_journal_skips_ledgered_history() {
    let db = grant_setup().await;
    let rows = db.collection::<Document>(GRANT_LEDGER.collection);
    rows.insert_one(doc! {"status":"expired","issued_ledgered_at":time(1)})
        .await
        .unwrap();
    install(&db, GRANT_LEDGER).await;
    for size in [128, 4096] {
        rows.insert_many((0..size).map(|i|doc! {"status":"expired","issued_ledgered_at":time(i),"terminal_ledgered_at":time(i)})).await.unwrap();
        check_work(
            &db,
            GRANT_LEDGER.collection,
            recovery_indexes::pending_grant_events(),
            doc! {"created_at":1,"_id":1},
            500,
            1,
        )
        .await;
    }
    db.drop().await.unwrap();
}

async fn retry_setup() -> Database {
    let db = setup(TERMINAL.collection, settlement_keys()).await;
    db.collection::<Document>(TERMINAL.collection)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"status":1,"created_at":-1})
                .build(),
        )
        .await
        .unwrap();
    db
}

fn retry_due() -> Document {
    doc! {"$or":[
        {"status":"failed","$or":[
            {"settlement_next_retry_at":{"$lte":time(30005)}},
            {"settlement_next_retry_at":null},
            {"settlement_next_retry_at":{"$exists":false}},
        ]},
        {"status":"finalized","$or":[
            {"finalized_at":{"$lte":time(5)}},
            {"finalized_at":null,"updated_at":{"$lte":time(5)}},
        ]},
    ]}
}

#[tokio::test]
async fn retry_scan_keeps_both_deadlines_and_legacy_order() {
    let db = retry_setup().await;
    let name = TERMINAL.collection;
    let mut rows = vec![
        doc! {"_id":"legacy","status":"finalized","updated_at":time(5)},
        doc! {"_id":"late","status":"finalized","updated_at":time(6)},
        doc! {"_id":"future","status":"failed","settlement_next_retry_at":time(30006)},
        doc! {"_id":"first","status":"failed","settlement_next_retry_at":null,"finalized_at":time(1)},
        doc! {"_id":"ready","status":"failed","settlement_next_retry_at":time(30005)},
        doc! {"_id":"other","status":"reserved"},
        doc! {"_id":"past","status":"finalized","finalized_at":time(5)},
    ];
    for row in &mut rows {
        row.extend(doc! {"released":false,"quantity":1_i32});
    }
    rows.extend([
        doc! {"_id":"missing","released":false,"status":"failed"},
        doc! {"_id":"null","released":false,"status":"failed","quantity":null},
    ]);
    db.collection::<Document>(name)
        .insert_many(rows)
        .await
        .unwrap();
    let mut old = retry_due();
    old.extend(doc! {"released":false,"quantity":{"$ne":null}});
    let sort = doc! {"settlement_next_retry_at":1,"finalized_at":1};
    let expected = ids(&db, name, old, sort.clone(), 100).await;
    assert_eq!(expected, ["legacy", "first", "past", "ready"]);
    let new = crate::services::billing::reservation::settlement_candidates(retry_due());
    assert_eq!(ids(&db, name, new, sort, 100).await, expected);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn retry_scan_skips_released_history() {
    let db = retry_setup().await;
    let name = TERMINAL.collection;
    let rows = db.collection::<Document>(name);
    rows.insert_one(
        doc! {"status":"finalized","finalized_at":time(1),"released":false,"quantity":1},
    )
    .await
    .unwrap();
    for size in [128, 4096] {
        rows.insert_many((0..size).map(|i|doc! {"status":if i%2==0 {"failed"} else {"finalized"},"released":true,"quantity":1,"created_at":time(i),"finalized_at":time(i)})).await.unwrap();
        let new = crate::services::billing::reservation::settlement_candidates(retry_due());
        check_work(
            &db,
            name,
            new,
            doc! {"settlement_next_retry_at":1,"finalized_at":1},
            100,
            1,
        )
        .await;
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn retry_batch_falls_back_when_index_keys_tie() {
    let db = retry_setup().await;
    let name = TERMINAL.collection;
    let rows = db.collection::<Document>(name);
    rows.insert_many((0..8).map(|i| {
        doc! {
            "_id":format!("tie-{i}"), "status":if i % 2 == 0 {"failed"} else {"finalized"},
            "released":false, "quantity":1_i32, "settlement_next_retry_at":time(1),
            "finalized_at":time(2), "updated_at":time(1)
        }
    }))
    .await
    .unwrap();
    let due = retry_due();
    let mut original = due.clone();
    original.extend(doc! {"released":false,"quantity":{"$ne":null}});
    for limit in [1, 3] {
        let expected: Vec<Document> = rows
            .find(original.clone())
            .sort(doc! {"settlement_next_retry_at":1,"finalized_at":1})
            .limit(limit)
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let batch = crate::services::billing::reservation::settlement_batch(&db, &due, limit)
            .await
            .unwrap();
        assert_eq!(batch, expected);
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn ledger_anchor_keeps_latest_sequence_instead_of_insertion_time() {
    let db = setup(
        LEDGER_ANCHOR.collection,
        doc! {"event_type":1,"created_at":-1},
    )
    .await;
    let rows = db.collection::<Document>(LEDGER_ANCHOR.collection);
    let event = crate::services::billing::ledger::HEAD_ANCHOR_EVENT_TYPE;
    rows.insert_many([
        doc! {"_id":"high","seq":20_i64,"event_type":event,"created_at":time(1)},
        doc! {"_id":"low","seq":10_i32,"event_type":event,"created_at":time(2)},
        doc! {"_id":"unsequenced","event_type":event,"created_at":time(3)},
        doc! {"_id":"null","seq":null,"event_type":event,"created_at":time(4)},
        doc! {"_id":"other","seq":30_i64,"event_type":"other"},
    ])
    .await
    .unwrap();
    let filter = doc! {"event_type":event,"seq":{"$exists":true}};
    let before = ids(
        &db,
        LEDGER_ANCHOR.collection,
        filter.clone(),
        doc! {"seq":-1},
        10,
    )
    .await;
    assert_eq!(before, ["high", "low", "null"]);
    install(&db, LEDGER_ANCHOR).await;
    assert_eq!(
        ids(&db, LEDGER_ANCHOR.collection, filter, doc! {"seq":-1}, 10).await,
        before
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn ledger_anchor_skips_earlier_anchors_and_unrelated_history() {
    let db = setup(
        LEDGER_ANCHOR.collection,
        doc! {"event_type":1,"created_at":-1},
    )
    .await;
    let rows = db.collection::<Document>(LEDGER_ANCHOR.collection);
    let event = crate::services::billing::ledger::HEAD_ANCHOR_EVENT_TYPE;
    install(&db, LEDGER_ANCHOR).await;
    for size in [128, 4096] {
        rows.insert_many((size..size * 2).map(
            |i| doc! {"event_type":if i%2==0 {event} else {"other"},"seq":i,"created_at":time(i)},
        ))
        .await
        .unwrap();
        check_work(
            &db,
            LEDGER_ANCHOR.collection,
            doc! {"event_type":event,"seq":{"$exists":true}},
            doc! {"seq":-1},
            1,
            1,
        )
        .await;
    }
    db.drop().await.unwrap();
}
