use super::*;
use crate::services::admin_usage_service::{self as usage, AdminUsageQuery};
use crate::test_utils::connect_test_database;

fn row(at: DateTime<Utc>) -> Document {
    let id = uuid::Uuid::new_v4().to_string();
    doc! {
        "_id": &id, "transaction_id": format!("{id}:platform"), "billing_request_id": &id,
        "actor_user_id": "actor", "billing_owner_id": "owner", "service_id": "service", "service_slug": "service",
        "layer": "platform", "credential_class": "user_owned", "metric": "tokens", "lago_metric_code": "tokens",
        "status": "finalized", "forwarded": true, "quantity": 100_i64,
        "created_at": bson::DateTime::from_chrono(at), "token_breakdown": { "prompt_tokens": 70_i64, "completion_tokens": 30_i64 },
    }
}
async fn read(db: &Database, from: DateTime<Utc>, to: DateTime<Utc>) -> usage::AdminUsageResponse {
    usage::get_usage(
        db,
        AdminUsageQuery {
            from: Some(from.to_rfc3339()),
            to: Some(to.to_rfc3339()),
            ..Default::default()
        }
        .validate(to)
        .unwrap(),
    )
    .await
    .unwrap()
}

fn bootstrap_increment(at: DateTime<Utc>, partitions: usize) -> UsageRollupHourly {
    let mut document = doc! {
        "_id": uuid::Uuid::new_v4().to_string(), "hour": bson::DateTime::from_chrono(at),
        "actor": "actor", "owner": "owner", "service_id": "service", "service_slug": "service",
        "class": "user_owned", "metric": "tokens", "code": "tokens", "layer": "platform",
        "model": null, "billable": true, "exact": false, "last_batch": 987_i64,
        "daily_pending": true, "single_display_key": { "stale": true }, "query_costs": { "stale": true },
    };
    let mut costs = Document::new();
    for n in 0..partitions {
        let key = doc! { "api_key": format!("key-{n:036}"), "acked": true };
        let encoded = hex::encode(bson::to_vec(&key).unwrap());
        let mut cost = doc! { "key": key };
        for field in MEASURES {
            cost.insert(*field, 1_i64);
        }
        costs.insert(encoded, cost);
    }
    for field in MEASURES {
        document.insert(*field, partitions.max(1) as i64);
    }
    document.insert("cost_partitions", costs);
    bson::from_document(document).unwrap()
}

#[tokio::test]
async fn claim_and_watermark_read_the_pending_index() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = seen.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "rollup_pending_scans",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && event.command.get_str("find") == Ok(METERS)
            {
                observed.lock().unwrap().push(event.command);
            }
        }),
    )
    .await;
    ensure_indexes(&db).await.unwrap();
    let now = hour(Utc::now());
    let mut folded = row(now - chrono::Duration::hours(1));
    folded.insert("rollup_pending", false);
    db.collection::<Document>(METERS)
        .insert_one(folded)
        .await
        .unwrap();
    assert_eq!(fold_once(&db, now).await.unwrap(), 0);
    {
        let scans = seen.lock().unwrap();
        assert_eq!(scans.len(), 2);
        for scan in scans.iter() {
            assert_eq!(scan.get_str("hint").unwrap(), PENDING_INDEX);
        }
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn exact_connections_remain_distinct_through_rollup_and_legacy_stays_unknown() {
    let db = connect_test_database("rollup_exact_connection")
        .await
        .unwrap();
    let at = hour(Utc::now());
    let mut rows = vec![row(at), row(at), row(at)];
    rows[0].insert("user_service_id", "connection-a");
    rows[1].insert("user_service_id", "connection-b");
    for row in &mut rows {
        row.insert("wallet_id", "wallet");
    }
    let ids: Vec<_> = rows
        .iter()
        .map(|r| r.get_str("_id").unwrap().to_owned())
        .collect();
    db.collection::<Document>(METERS)
        .insert_many(rows)
        .await
        .unwrap();
    let increments = raw_increments(&db, &ids, 1).await.unwrap();
    assert_eq!(increments.len(), 1);
    let connections: std::collections::HashSet<_> = increments[0]
        .cost_partitions
        .values()
        .map(|p| p.key.get_str("user_service_id").ok())
        .collect();
    assert_eq!(
        connections,
        std::collections::HashSet::from([Some("connection-a"), Some("connection-b"), None])
    );
    let daily = daily_increments(&increments).unwrap();
    assert_eq!(daily.len(), 1);
    let daily_connections: std::collections::HashSet<_> = daily[0]
        .cost_partitions
        .values()
        .map(|p| p.key.get_str("user_service_id").ok())
        .collect();
    assert_eq!(daily_connections, connections);
    // Both replay bucket identities stay identical to legacy-shaped input.
    db.collection::<Document>(METERS)
        .update_many(doc! {}, doc! { "$unset": { "user_service_id": "" } })
        .await
        .unwrap();
    let legacy = raw_increments(&db, &ids, 1).await.unwrap();
    assert_eq!(legacy[0].id, increments[0].id);
    assert_eq!(daily_increments(&legacy).unwrap()[0].id, daily[0].id);
}

#[test]
fn bootstrap_byte_budget_splits_oversized_increments_and_counts_exact_bson_size() {
    let increment = bootstrap_increment(hour(Utc::now()), 64);
    let mut batch = UsageRollupBatch {
        sequence: 1,
        daily: true,
        hourly_sources: true,
        row_ids: Vec::new(),
        increments: Vec::new(),
        claimed_at: Utc::now(),
    };
    let mut bytes = serialized_batch_size(&batch).unwrap();
    let mut batches = 1;
    let mut accepted = 0;
    for _ in 0..BOOTSTRAP_BATCH_SIZE {
        if !append_bootstrap_increment(&mut batch, &mut bytes, increment.clone()).unwrap() {
            assert!(bytes <= MAX_BATCH_BYTES);
            assert_eq!(bytes, serialized_batch_size(&batch).unwrap());
            accepted += batch.row_ids.len();
            batch.row_ids.clear();
            batch.increments.clear();
            bytes = serialized_batch_size(&batch).unwrap();
            batches += 1;
            assert!(append_bootstrap_increment(&mut batch, &mut bytes, increment.clone()).unwrap());
        }
    }
    assert!(bytes <= MAX_BATCH_BYTES);
    assert_eq!(bytes, serialized_batch_size(&batch).unwrap());
    assert_eq!(
        accepted + batch.row_ids.len(),
        BOOTSTRAP_BATCH_SIZE as usize
    );
    assert!(
        batches > 1,
        "count-bounded input must exceed the byte budget"
    );
}

#[tokio::test]
async fn bootstrap_claims_obey_count_and_byte_limits_and_finish_every_source() {
    for partitions in [0, 64] {
        let db = connect_test_database("rollup_bootstrap_size")
            .await
            .unwrap();
        ensure_indexes(&db).await.unwrap();
        initialize(&db).await.unwrap();
        let now = day(Utc::now());
        let count = BOOTSTRAP_BATCH_SIZE + 1;
        let increments: Vec<_> = (1..=count)
            .map(|n| bootstrap_increment(now - chrono::Duration::hours(n), partitions))
            .collect();
        db.collection::<UsageRollupHourly>(ROLLUPS)
            .insert_many(increments)
            .await
            .unwrap();
        let mut claimed = 0;
        let mut batches = 0;
        while let Some(batch) = claim(&db, &required_state(&db).await.unwrap(), cutoff(now))
            .await
            .unwrap()
        {
            assert!(batch.hourly_sources);
            assert!(batch.row_ids.len() <= BOOTSTRAP_BATCH_SIZE as usize);
            assert!(serialized_batch_size(&batch).unwrap() <= MAX_BATCH_BYTES);
            if batches == 0 {
                if partitions == 0 {
                    assert_eq!(batch.row_ids.len(), BOOTSTRAP_BATCH_SIZE as usize);
                } else {
                    assert!(batch.row_ids.len() < BOOTSTRAP_BATCH_SIZE as usize);
                }
            }
            claimed += batch.row_ids.len();
            batches += 1;
            // Replay the persisted size-limited batch after an apply/mark crash.
            apply(&db, &batch, None).await.unwrap();
            assert_eq!(fold_once(&db, now).await.unwrap(), batch.row_ids.len());
        }
        assert_eq!(claimed, count as usize);
        assert!(batches > 1);
        assert!(required_state(&db).await.unwrap().daily_ready);
        assert_eq!(
            db.collection::<Document>(ROLLUPS)
                .count_documents(doc! { "daily_pending": false })
                .await
                .unwrap(),
            count as u64
        );
        let daily: Vec<Document> = db
            .collection::<Document>(DAILY)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(
            daily
                .iter()
                .map(|d| integer(d.get("rows_folded")))
                .sum::<i64>(),
            count * partitions.max(1) as i64
        );
        for document in daily {
            assert!(!document.contains_key("daily_pending"));
            assert!(!document.contains_key("hour"));
            assert!(
                !document
                    .get_document("query_costs")
                    .unwrap()
                    .contains_key("stale")
            );
            assert_ne!(document.get_i64("last_batch").unwrap(), 987);
        }
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn raw_claims_reaggregate_smaller_prefixes_when_increments_exceed_byte_budget() {
    let db = connect_test_database("rollup_raw_size").await.unwrap();
    ensure_indexes(&db).await.unwrap();
    initialize(&db).await.unwrap();
    let now = day(Utc::now());
    let count = 80;
    // Distinct legacy display partitions expand the grouped increments beyond
    // the budget even though the input is far below the 2,000-row count limit.
    let rows: Vec<_> = (0..count)
        .map(|n| {
            let mut source = row(now - chrono::Duration::hours(1));
            source.insert("wallet_id", "wallet");
            source.insert("released", true);
            source.insert("lago_acked", true);
            source.insert("api_key_id", format!("{n}-{}", "k".repeat(32 * 1024)));
            source
        })
        .collect();
    let ids: Vec<_> = rows
        .iter()
        .map(|r| r.get_str("_id").unwrap().to_owned())
        .collect();
    let oversized = UsageRollupBatch {
        sequence: 1,
        daily: true,
        hourly_sources: false,
        row_ids: ids,
        increments: Vec::new(),
        claimed_at: now,
    };
    db.collection::<Document>(METERS)
        .insert_many(rows)
        .await
        .unwrap();
    let oversized = UsageRollupBatch {
        increments: raw_increments(&db, &oversized.row_ids, 1).await.unwrap(),
        ..oversized
    };
    assert!(serialized_batch_size(&oversized).unwrap() > MAX_BATCH_BYTES);
    let mut claimed = 0;
    let mut batches = 0;
    while let Some(batch) = claim(&db, &required_state(&db).await.unwrap(), cutoff(now))
        .await
        .unwrap()
    {
        assert!(!batch.hourly_sources);
        assert!(serialized_batch_size(&batch).unwrap() <= MAX_BATCH_BYTES);
        if batches == 0 {
            assert!(batch.row_ids.len() < count);
        }
        assert_eq!(
            batch
                .increments
                .iter()
                .map(|r| r.measures.rows_folded)
                .sum::<i64>(),
            batch.row_ids.len() as i64
        );
        assert_eq!(
            batch
                .increments
                .iter()
                .map(|r| r.cost_partitions.len())
                .sum::<usize>(),
            batch.row_ids.len()
        );
        claimed += batch.row_ids.len();
        batches += 1;
        apply(&db, &batch, None).await.unwrap();
        fold_once(&db, now).await.unwrap();
    }
    assert_eq!(claimed, count);
    assert!(batches > 1);
    for collection in [ROLLUPS, DAILY] {
        let result = db
            .collection::<Document>(collection)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(integer(result.get("rows_folded")), count as i64);
        assert_eq!(integer(result.get("quantity")), 100 * count as i64);
        assert_eq!(result.get_document("cost_partitions").unwrap().len(), count);
    }
    assert_eq!(
        db.collection::<Document>(METERS)
            .count_documents(doc! { "rollup_pending": false })
            .await
            .unwrap(),
        count as u64
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn crash_after_increment_replays_without_double_count_on_standalone_protocol() {
    let db = connect_test_database("rollup_crash")
        .await
        .expect("MongoDB required");
    ensure_indexes(&db).await.unwrap();
    let now = hour(Utc::now());
    db.collection::<Document>(METERS)
        .insert_many([
            row(now - chrono::Duration::hours(2)),
            row(now - chrono::Duration::hours(1)),
        ])
        .await
        .unwrap();
    initialize(&db).await.unwrap();
    let batch = claim(&db, &state(&db).await.unwrap().unwrap(), now)
        .await
        .unwrap()
        .unwrap();
    apply(&db, &batch, None).await.unwrap();
    // Simulated process death: increments durable, source markers absent. A
    // fresh replica resumes solely from MongoDB, with no in-memory claim state.
    assert_eq!(
        db.collection::<Document>(METERS)
            .count_documents(doc! { "rollup_pending": false })
            .await
            .unwrap(),
        0
    );
    fold_once(&db, now).await.unwrap();
    fold_once(&db, now).await.unwrap();
    let result = read(&db, now - chrono::Duration::days(1), now).await;
    assert_eq!(result.totals.events, 2);
    assert_eq!(result.totals.requests, 2);
    assert_eq!(result.totals.quantities["tokens"], 200);
    assert_eq!(result.freshness.tail_rows, 0);
    // Raw TTL expiry must not erase completed-hour operational history.
    db.collection::<Document>(METERS)
        .delete_many(doc! {})
        .await
        .unwrap();
    assert_eq!(
        read(&db, now - chrono::Duration::days(1), now)
            .await
            .totals
            .events,
        2
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn metering_rows_get_retention_only_when_counted() {
    use crate::handlers::billing::{UsageQuery, get_usage};
    use crate::test_utils::{test_app_state, test_auth_user};
    use axum::extract::{Query, State};

    let db = connect_test_database("rollup_metering_retention")
        .await
        .unwrap();
    ensure_indexes(&db).await.unwrap();
    let now = hour(Utc::now());
    let owner = uuid::Uuid::new_v4().to_string();
    let mut metering = row(now - chrono::Duration::hours(2));
    metering.insert("_id", "metered");
    let mut null_metering = metering.clone();
    null_metering.insert("_id", "metered-null");
    null_metering.insert("wallet_id", Bson::Null);
    null_metering.insert("expires_at", Bson::Null);
    let mut billed = row(now - chrono::Duration::hours(2));
    billed.insert("_id", "billed-retention");
    billed.insert("wallet_id", "wallet");
    billed.insert("released", true);
    billed.insert("lago_acked", true);
    let billed_expiry = now + chrono::Duration::days(7);
    billed.insert("expires_at", bson::DateTime::from_chrono(billed_expiry));
    let mut unacked = billed.clone();
    unacked.insert("_id", "billed-unacked");
    unacked.insert("lago_acked", false);
    unacked.remove("expires_at");
    unacked.insert(
        "funding",
        doc! {"settled": true, "total_charge_micros": 1_i64},
    );
    let mut rows = [metering, null_metering, billed, unacked];
    for row in &mut rows {
        row.insert("billing_owner_id", &owner);
        row.insert("actor_user_id", &owner);
    }
    db.collection::<Document>(METERS)
        .insert_many(rows.clone())
        .await
        .unwrap();
    let app = test_app_state(db.clone());
    let history = || {
        get_usage(
            State(app.clone()),
            test_auth_user(&owner),
            Query(UsageQuery {
                owner_id: None,
                machine_id: None,
                job_id: None,
                period: Some("all".into()),
                bucket: None,
                ..Default::default()
            }),
        )
    };
    assert_eq!(history().await.unwrap().0.totals.events, 4);
    let before = read(&db, now - chrono::Duration::days(1), now).await.totals;
    initialize(&db).await.unwrap();
    let batch = claim(&db, &required_state(&db).await.unwrap(), cutoff(now))
        .await
        .unwrap()
        .unwrap();
    apply(&db, &batch, None).await.unwrap();
    // No retention date until the source-marking write, even after increments.
    for id in ["metered", "metered-null", "billed-unacked"] {
        let saved = db
            .collection::<Document>(METERS)
            .find_one(doc! {"_id": id})
            .await
            .unwrap()
            .unwrap();
        assert!(saved.get("expires_at").is_none_or(|v| v == &Bson::Null));
    }
    let counted_at = now + chrono::Duration::minutes(7);
    finish(&db, &batch, counted_at, None).await.unwrap();
    // Replaying a finished batch cannot extend its retention horizon.
    finish(&db, &batch, counted_at + chrono::Duration::days(1), None)
        .await
        .unwrap();
    for id in ["metered", "metered-null"] {
        let saved = db
            .collection::<Document>(METERS)
            .find_one(doc! {"_id": id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            *saved.get_datetime("expires_at").unwrap(),
            bson::DateTime::from_chrono(
                counted_at + chrono::Duration::days(super::super::reconcile::ACKED_RETENTION_DAYS)
            )
        );
        assert_eq!(saved.get_bool("rollup_pending"), Ok(false));
        assert!(!saved.get_bool("lago_acked").unwrap_or(false));
    }
    for original in &rows[2..] {
        let saved = db
            .collection::<Document>(METERS)
            .find_one(doc! {"_id": original.get_str("_id").unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.get("expires_at"), original.get("expires_at"));
        assert_eq!(saved.get("lago_acked"), original.get("lago_acked"));
    }
    assert_eq!(fold_once(&db, now).await.unwrap(), 0);
    let after = read(&db, now - chrono::Duration::days(1), now).await.totals;
    assert_eq!(
        serde_json::to_value(before).unwrap(),
        serde_json::to_value(&after).unwrap()
    );
    assert_eq!(history().await.unwrap().0.totals.events, 4);
    // Execute the TTL predicate explicitly, avoiding dependence on monitor timing.
    assert_eq!(db.collection::<Document>(METERS).delete_many(doc! {
        "wallet_id": null, "expires_at": {"$lte": bson::DateTime::from_chrono(counted_at + chrono::Duration::days(30))},
    }).await.unwrap().deleted_count, 2);
    assert_eq!(history().await.unwrap().0.totals.events, 2);
    assert_eq!(fold_once(&db, now).await.unwrap(), 0);
    assert_eq!(
        serde_json::to_value(read(&db, now - chrono::Duration::days(1), now).await.totals).unwrap(),
        serde_json::to_value(after).unwrap()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn concurrent_replicas_fold_once_and_handle_edges_live_rows_and_late_settlement() {
    let db = connect_test_database("rollup_edges")
        .await
        .expect("MongoDB required");
    ensure_indexes(&db).await.unwrap();
    let end = hour(Utc::now());
    let start = end - chrono::Duration::hours(3);
    let mut rows = vec![];
    for minutes in [0, 10, 59, 60, 90, 120, 179, 180] {
        rows.push(row(start + chrono::Duration::minutes(minutes)));
    }
    let mut dead = row(start + chrono::Duration::minutes(95));
    dead.insert("status", "dead_letter");
    dead.insert("forwarded", false);
    let dead_id = dead.get_str("_id").unwrap().to_owned();
    rows.push(dead);
    let mut settling = row(start + chrono::Duration::minutes(100));
    settling.insert("wallet_id", "wallet");
    settling.insert("released", false);
    settling.insert("funding", doc! { "settled": false });
    let settling_id = settling.get_str("_id").unwrap().to_owned();
    rows.push(settling);
    db.collection::<Document>(METERS)
        .insert_many(rows)
        .await
        .unwrap();
    let (a, b) = tokio::join!(fold_once(&db, end), fold_once(&db, end));
    a.unwrap();
    b.unwrap();
    let result = read(&db, start + chrono::Duration::minutes(10), end).await;
    assert_eq!(result.totals.events, 7);
    assert_eq!(result.freshness.tail_rows, 2); // unsettled row and last minute remain live
    assert_eq!(
        db.collection::<Document>(METERS)
            .find_one(doc! { "_id": &settling_id })
            .await
            .unwrap()
            .unwrap()
            .get_bool("rollup_pending")
            .ok(),
        None
    );
    db.collection::<Document>(METERS)
        .update_one(
            doc! { "_id": dead_id },
            doc! { "$set": { "forwarded": true } },
        )
        .await
        .unwrap();
    db.collection::<Document>(METERS).update_one(doc! { "_id": settling_id }, doc! { "$set": { "released": true, "lago_acked": true, "funding": {
        "settled": true, "total_charge_micros": 123_i64, "wallet_funded_micros": 100_i64, "grant_funded_micros": 23_i64,
    } } }).await.unwrap();
    fold_once(&db, end).await.unwrap();
    fold_once(&db, end).await.unwrap();
    let result = read(&db, start + chrono::Duration::minutes(10), end).await;
    assert_eq!(result.totals.events, 8);
    assert_eq!(result.totals.gross_cost_micros, Some(123));
    assert_eq!(result.freshness.tail_rows, 1); // last minute is deliberately live
    assert_eq!(
        read(
            &db,
            start + chrono::Duration::minutes(11),
            start + chrono::Duration::minutes(59)
        )
        .await
        .totals
        .events,
        0
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn aborted_transaction_leaves_sources_and_increments_uncommitted() {
    let db = crate::test_utils::connect_transaction_test_database("rollup_transaction_abort").await;
    ensure_indexes(&db).await.unwrap();
    let now = hour(Utc::now());
    db.collection::<Document>(METERS)
        .insert_one(row(now - chrono::Duration::hours(1)))
        .await
        .unwrap();
    initialize(&db).await.unwrap();
    let batch = claim(&db, &state(&db).await.unwrap().unwrap(), now)
        .await
        .unwrap()
        .unwrap();
    let mut session = db.client().start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    apply(&db, &batch, Some(&mut session)).await.unwrap();
    // A reader during the active transaction sees one coherent source: the
    // original live row, never its uncommitted summary as well.
    assert_eq!(
        read(&db, now - chrono::Duration::days(1), now)
            .await
            .totals
            .events,
        1
    );
    session.abort_transaction().await.unwrap();
    assert_eq!(
        db.collection::<Document>(ROLLUPS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        db.collection::<Document>(DAILY)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    fold_once(&db, now).await.unwrap();
    assert_eq!(
        read(&db, now - chrono::Duration::days(1), now)
            .await
            .totals
            .events,
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn missing_and_invalid_state_return_errors_without_panicking() {
    let db = connect_test_database("rollup_invalid_state").await.unwrap();
    assert!(required_state(&db).await.is_err());
    for invalid in [
        doc! { "_id": STATE_ID, "sequence": "invalid" },
        doc! { "_id": STATE_ID, "sequence": i64::MAX, "rolled_up_through": bson::DateTime::now() },
    ] {
        db.collection::<Document>(STATE)
            .delete_many(doc! {})
            .await
            .unwrap();
        db.collection::<Document>(STATE)
            .insert_one(invalid)
            .await
            .unwrap();
        assert!(fold_once(&db, Utc::now()).await.is_err());
    }
    db.drop().await.unwrap();
}

#[test]
fn tick_budget_gives_incomplete_history_more_time() {
    let now = Utc::now();
    assert_eq!(
        tick_budget(DateTime::UNIX_EPOCH, now),
        Duration::from_secs(45)
    );
    assert_eq!(
        tick_budget(now - chrono::Duration::hours(2), now),
        Duration::from_secs(20)
    );
}

#[tokio::test]
async fn current_hour_exact_unacked_folds_while_legacy_and_unforwarded_remain_live() {
    let db = connect_test_database("rollup_current_hour").await.unwrap();
    ensure_indexes(&db).await.unwrap();
    let now = hour(Utc::now()) + chrono::Duration::minutes(17);
    let at = now - chrono::Duration::minutes(2);
    let mut exact = row(at);
    exact.insert("wallet_id", "wallet");
    exact.insert("released", true);
    exact.insert("lago_acked", false);
    exact.insert(
        "funding",
        doc! { "settled": true, "total_charge_micros": 123_i64, "wallet_funded_micros": 123_i64 },
    );
    let mut legacy = row(at);
    legacy.insert("wallet_id", "wallet");
    legacy.insert("released", true);
    legacy.insert("lago_acked", false);
    let mut unforwarded = exact.clone();
    unforwarded.insert("_id", "unforwarded");
    unforwarded.insert("forwarded", false);
    db.collection::<Document>(METERS)
        .insert_many([
            exact.clone(),
            legacy.clone(),
            unforwarded,
            row(now - chrono::Duration::seconds(30)),
        ])
        .await
        .unwrap();
    assert_eq!(fold_once(&db, now).await.unwrap(), 1);
    assert_eq!(fold_once(&db, now).await.unwrap(), 0);
    let current = required_state(&db).await.unwrap();
    assert_eq!(current.folded_before, Some(cutoff(now)));
    // Unstable legacy rows keep the gap-free watermark at their timestamp.
    assert_eq!(current.rolled_up_through, at);
    let result = read(&db, hour(now), now).await;
    assert_eq!(result.totals.events, 4);
    assert_eq!(result.freshness.tail_rows, 3);
    assert!(result.freshness.validated);
    // Lago can dead-letter a finalized row without setting forwarded. Such a
    // row was deliberately not folded, and disappears only from the live tail.
    db.collection::<Document>(METERS)
        .update_one(
            doc! { "_id": "unforwarded" },
            doc! { "$set": { "status": "dead_letter" } },
        )
        .await
        .unwrap();
    assert_eq!(read(&db, hour(now), now).await.totals.events, 3);
    db.collection::<Document>(METERS)
        .update_many(
            doc! { "wallet_id": "wallet", "forwarded": true },
            doc! { "$set": { "lago_acked": true } },
        )
        .await
        .unwrap();
    assert_eq!(fold_once(&db, now).await.unwrap(), 1);
    assert_eq!(fold_once(&db, now).await.unwrap(), 0);
    assert_eq!(
        required_state(&db).await.unwrap().rolled_up_through,
        cutoff(now)
    );
    // An older custom end cuts through a bucket that already contains later
    // folded sources; the raw edge excludes those sources exactly.
    assert_eq!(read(&db, hour(now), at).await.totals.events, 0);
    assert_eq!(read(&db, hour(now), now).await.totals.events, 3);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn daily_crash_between_tiers_and_before_source_mark_replays_once() {
    for after_daily in [false, true] {
        let db = connect_test_database("rollup_daily_crash").await.unwrap();
        ensure_indexes(&db).await.unwrap();
        let now = day(Utc::now());
        db.collection::<Document>(METERS)
            .insert_many([
                row(now - chrono::Duration::hours(2)),
                row(now - chrono::Duration::hours(1)),
            ])
            .await
            .unwrap();
        initialize(&db).await.unwrap();
        let batch = claim(&db, &required_state(&db).await.unwrap(), cutoff(now))
            .await
            .unwrap()
            .unwrap();
        if after_daily {
            apply(&db, &batch, None).await.unwrap();
        } else {
            apply_increments(
                &db,
                ROLLUPS,
                batch.sequence,
                batch
                    .increments
                    .iter()
                    .map(|r| bson::to_document(r).unwrap())
                    .collect(),
                true,
                None,
            )
            .await
            .unwrap();
        }
        // No source mark exists at either crash point. A new worker must
        // resume both tiers from the durable batch, using one sequence fence.
        assert_eq!(
            db.collection::<Document>(METERS)
                .count_documents(doc! { "rollup_pending": false })
                .await
                .unwrap(),
            0
        );
        fold_once(&db, now).await.unwrap();
        fold_once(&db, now).await.unwrap();
        let daily = db
            .collection::<UsageRollupDaily>(DAILY)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(daily.measures.events, 2);
        assert_eq!(daily.measures.rows_folded, 2);
        assert_eq!(daily.last_batch, batch.sequence);
        assert_eq!(daily.day, now - chrono::Duration::days(1));
        // Prove the completed whole-day read really uses the daily tier.
        db.collection::<Document>(METERS)
            .delete_many(doc! {})
            .await
            .unwrap();
        db.collection::<Document>(ROLLUPS)
            .delete_many(doc! {})
            .await
            .unwrap();
        let result = read(&db, now - chrono::Duration::days(1), now).await;
        assert_eq!(result.totals.events, 2);
        assert_eq!(result.totals.quantities["tokens"], 200);
        assert!(result.freshness.validated);
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn pre_tier_hourly_history_bootstraps_after_legacy_batch_recovery_and_raw_expiry() {
    let db = connect_test_database("rollup_daily_bootstrap")
        .await
        .unwrap();
    ensure_indexes(&db).await.unwrap();
    let now = day(Utc::now());
    initialize(&db).await.unwrap();
    // Simulate an older worker with one completed batch and one interrupted
    // hourly-only batch, then raw retention expiry before this deployment.
    for n in [1, 2] {
        db.collection::<Document>(METERS)
            .insert_one(row(now - chrono::Duration::hours(n)))
            .await
            .unwrap();
        let mut batch = claim(&db, &required_state(&db).await.unwrap(), cutoff(now))
            .await
            .unwrap()
            .unwrap();
        batch.daily = false;
        db.collection::<Document>(STATE)
            .update_one(
                doc! { "_id": STATE_ID },
                doc! { "$set": { "batch": bson::to_bson(&batch).unwrap(), "daily_ready": false } },
            )
            .await
            .unwrap();
        apply(&db, &batch, None).await.unwrap();
        if n == 1 {
            finish(&db, &batch, Utc::now(), None).await.unwrap();
        }
        // Avoid bootstrapping until the simulated legacy writes finish.
        if n == 1 {
            db.collection::<Document>(STATE)
                .update_one(
                    doc! { "_id": STATE_ID },
                    doc! { "$set": { "daily_ready": true } },
                )
                .await
                .unwrap();
        }
    }
    db.collection::<Document>(METERS)
        .delete_many(doc! {})
        .await
        .unwrap();
    assert_eq!(
        read(&db, now - chrono::Duration::days(1), now)
            .await
            .totals
            .events,
        2
    );
    fold_once(&db, now).await.unwrap(); // finish old immutable batch first
    let batch = claim(&db, &required_state(&db).await.unwrap(), cutoff(now))
        .await
        .unwrap()
        .unwrap();
    assert!(batch.hourly_sources);
    for increment in daily_increments(&batch.increments).unwrap() {
        let document = bson::to_document(&increment).unwrap();
        for field in ["hour", "daily_pending", "single_display_key", "query_costs"] {
            assert!(!document.contains_key(field));
        }
        assert_eq!(increment.last_batch, 0);
    }
    apply(&db, &batch, None).await.unwrap(); // crash before marking hourly sources
    let daily_documents: Vec<Document> = db
        .collection::<Document>(DAILY)
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    for document in daily_documents {
        assert!(!document.contains_key("daily_pending"));
        assert!(!document.contains_key("hour"));
    }
    assert!(!required_state(&db).await.unwrap().daily_ready);
    assert_eq!(
        read(&db, now - chrono::Duration::days(1), now)
            .await
            .totals
            .events,
        2
    );
    let (a, b) = tokio::join!(fold_once(&db, now), fold_once(&db, now));
    a.unwrap();
    b.unwrap();
    fold_once(&db, now).await.unwrap();
    assert!(required_state(&db).await.unwrap().daily_ready);
    // Later arrivals in a previously copied hour increment both tiers once.
    db.collection::<Document>(METERS)
        .insert_one(row(now - chrono::Duration::hours(1)))
        .await
        .unwrap();
    fold_once(&db, now).await.unwrap();
    let daily = db
        .collection::<UsageRollupDaily>(DAILY)
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(daily.measures.events, 3);
    assert_eq!(daily.measures.rows_folded, 3);
    assert_eq!(
        read(&db, now - chrono::Duration::days(1), now)
            .await
            .totals
            .events,
        3
    );
    db.drop().await.unwrap();
}

/// Only synthetic benchmark history uses direct tier seeding. Real history
/// always uses claim/apply/finish above. Repeating a generated hour preserves
/// cardinality while avoiding a prohibitively expensive 18M-row raw fixture.
pub(crate) async fn seed_benchmark_day(
    db: &Database,
    template: &[Document],
    at: DateTime<Utc>,
    hours: i64,
) {
    let increments: Vec<UsageRollupHourly> = template
        .iter()
        .map(|row| {
            let mut row = row.clone();
            row.insert("hour", bson::DateTime::from_chrono(at));
            // Money is Decimal128 credits now. The old integer-only fixture
            // silently replaced those values with zero; the raw oracle and
            // every benchmark expectation remain unchanged.
            for field in MEASURES {
                if money_measure(field) {
                    let amount = Credits::from_bson(row[*field].clone(), 1_000_000).unwrap();
                    row.insert(*field, amount.checked_mul(hours).unwrap());
                } else {
                    row.insert(*field, integer(row.get(*field)) * hours);
                }
            }
            let partitions = row.get_document_mut("cost_partitions").unwrap();
            for (_, value) in partitions.iter_mut() {
                let part = value.as_document_mut().unwrap();
                for field in MEASURES {
                    if money_measure(field) {
                        let amount = Credits::from_bson(part[*field].clone(), 1_000_000).unwrap();
                        part.insert(*field, amount.checked_mul(hours).unwrap());
                    } else {
                        part.insert(*field, integer(part.get(*field)) * hours);
                    }
                }
            }
            bson::from_document(row).unwrap()
        })
        .collect();
    let sequence = required_state(db).await.unwrap().sequence + 1;
    let daily: Vec<Document> = daily_increments(&increments)
        .unwrap()
        .iter()
        .map(|r| bson::to_document(r).unwrap())
        .collect();
    for chunk in daily.chunks(BATCH_SIZE as usize) {
        apply_increments(db, DAILY, sequence, chunk.to_vec(), false, None)
            .await
            .unwrap();
    }
    db.collection::<Document>(STATE)
        .update_one(
            doc! { "_id": STATE_ID },
            doc! { "$set": { "sequence": sequence } },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn legacy_integer_hourly_and_daily_buckets_accept_exact_increments_once() {
    let db = connect_test_database("exact_legacy_bucket_increment")
        .await
        .unwrap();
    ensure_indexes(&db).await.unwrap();
    let end = hour(Utc::now()) + chrono::Duration::minutes(17);
    let at = end - chrono::Duration::hours(2);
    let make = |amount: Credits| {
        let mut value = row(at);
        value.insert("wallet_id", "wallet");
        value.insert("released", true);
        value.insert("funding", doc! { "settled": true, "total_charge": amount,
            "wallet_funded": amount, "grant_funded": Credits::ZERO, "allowance_funded": Credits::ZERO });
        value
    };
    db.collection::<Document>(METERS)
        .insert_one(make(Credits::from_micros(1)))
        .await
        .unwrap();
    while fold_once(&db, end).await.unwrap() > 0 {}
    // Reproduce the actual old storage scales, including its Decimal128
    // micros query accelerator. New readers must use normalized measures.
    for collection in [ROLLUPS, DAILY] {
        let mut value = db
            .collection::<Document>(collection)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        for field in MEASURES.iter().filter(|field| money_measure(field)) {
            let micros = Credits::from_bson(value[*field].clone(), 1_000_000)
                .unwrap()
                .legacy_micros()
                .unwrap();
            value.remove(*field);
            value.insert(legacy_measure(field), micros);
        }
        let parts = value.get_document_mut("cost_partitions").unwrap();
        let keys = parts.keys().cloned().collect::<Vec<_>>();
        for key in keys {
            let part = parts.get_document_mut(&key).unwrap();
            for field in MEASURES.iter().filter(|field| money_measure(field)) {
                let micros = Credits::from_bson(part[*field].clone(), 1_000_000)
                    .unwrap()
                    .legacy_micros()
                    .unwrap();
                part.remove(*field);
                part.insert(legacy_measure(field), micros);
            }
        }
        let mut mirror = Document::new();
        for field in ["gross_cost", "wallet_cost", "grant_cost", "allowance_cost"] {
            let old = legacy_measure(field);
            let amount = value.get_i64(&old).unwrap().to_string();
            mirror.insert(old, amount.parse::<bson::Decimal128>().unwrap());
        }
        value.insert("query_costs", mirror);
        db.collection::<Document>(collection)
            .replace_one(doc! { "_id": value.get_str("_id").unwrap() }, &value)
            .await
            .unwrap();
    }
    db.collection::<Document>("billing_migrations")
        .delete_one(doc! { "_id": "exact-v2" })
        .await
        .unwrap();
    assert!(
        !crate::services::billing::exact_migration::rollup_ready(&db)
            .await
            .unwrap()
    );
    let before_normalization = read(&db, hour(at), end).await;
    assert_eq!(
        before_normalization.totals.gross_cost.unwrap(),
        Credits::from_micros(1)
    );
    crate::services::billing::exact_migration::run(&db)
        .await
        .unwrap();
    assert!(
        crate::services::billing::exact_migration::rollup_ready(&db)
            .await
            .unwrap()
    );
    // Covered reads must distinguish an absent exact key from an explicit
    // null; otherwise the legacy microcredit amount disappears before folding.
    let legacy = read(&db, hour(at), end).await;
    assert_eq!(legacy.totals.gross_cost.unwrap(), Credits::from_micros(1));
    db.collection::<Document>(METERS)
        .insert_one(make("0.0000008".parse().unwrap()))
        .await
        .unwrap();
    while fold_once(&db, end).await.unwrap() > 0 {}
    assert_eq!(fold_once(&db, end).await.unwrap(), 0);
    for collection in [ROLLUPS, DAILY] {
        let value = db
            .collection::<Document>(collection)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            Credits::from_bson(value["gross_cost"].clone(), 1_000_000)
                .unwrap()
                .to_string(),
            "0.0000018"
        );
    }
    let report = read(&db, hour(at), end).await;
    assert_eq!(report.totals.gross_cost.unwrap().to_string(), "0.0000018");
    assert_eq!(report.totals.gross_cost_micros, Some(1));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn covering_index_upgrade_retires_only_superseded_definitions() {
    let db = connect_test_database("rollup_index_upgrade").await.unwrap();
    for (collection, bucket) in [(ROLLUPS, "hour"), (DAILY, "day")] {
        let summaries = db.collection::<Document>(collection);
        // The actual pre-v2 covering definition, retained as an upgrade fixture.
        let keys = doc! {
            bucket: 1, "single_display_key": 1,
            "quantity": 1, "events": 1, "requests": 1,
            "exact_cost_events": 1, "legacy_cost_events": 1,
            "legacy_quantity": 1, "legacy_allowance_quantity": 1,
            "legacy_grant": 1, "gross_cost_micros": 1, "wallet_cost_micros": 1,
            "grant_cost_micros": 1, "allowance_cost_micros": 1,
            "prompt_tokens": 1, "completion_tokens": 1, "cached_tokens": 1,
            "cache_creation_tokens": 1,
        };
        let nested_keys: Document = keys
            .iter()
            .map(|(field, value)| {
                let name = MEASURES
                    .iter()
                    .find(|measure| money_measure(measure) && legacy_measure(measure) == *field)
                    .map_or_else(|| field.clone(), |measure| format!("query_costs.{measure}"));
                (name, value.clone())
            })
            .collect();
        // The v4 flat-mirror definition predates the audio measures.
        let v4_keys: Document = keys
            .iter()
            .map(|(field, value)| {
                let name = MEASURES
                    .iter()
                    .find(|measure| money_measure(measure) && legacy_measure(measure) == *field)
                    .map_or_else(|| field.clone(), |measure| format!("query_{measure}"));
                (name, value.clone())
            })
            .collect();
        let mut v5_keys = v4_keys.clone();
        v5_keys.insert("audio_input_tokens", 1);
        v5_keys.insert("audio_output_tokens", 1);
        summaries
            .create_index(
                IndexModel::builder()
                    .keys(v5_keys)
                    .options(
                        IndexOptions::builder()
                            .name("usage_rollup_reduce_window_exact_v5".to_string())
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        summaries
            .create_index(
                IndexModel::builder()
                    .keys(v4_keys)
                    .options(
                        IndexOptions::builder()
                            .name("usage_rollup_reduce_window_exact_v4".to_string())
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        summaries
            .create_index(
                IndexModel::builder()
                    .keys(nested_keys)
                    .options(
                        IndexOptions::builder()
                            .name("usage_rollup_reduce_window_exact_v3".to_string())
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        summaries
            .create_index(
                IndexModel::builder()
                    .keys(keys)
                    .options(
                        IndexOptions::builder()
                            .name("usage_rollup_reduce_window".to_string())
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        summaries
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "service_slug": 1 })
                    .options(
                        IndexOptions::builder()
                            .name("custom_service_lookup".to_string())
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
    }
    ensure_indexes(&db).await.unwrap();
    ensure_indexes(&db).await.unwrap();
    for collection in [ROLLUPS, DAILY] {
        let indexes: Vec<_> = db
            .collection::<Document>(collection)
            .list_indexes()
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let names: Vec<_> = indexes
            .iter()
            .filter_map(|i| i.options.as_ref()?.name.as_deref())
            .collect();
        assert!(!names.contains(&"usage_rollup_reduce_window"));
        assert!(!names.contains(&"usage_rollup_reduce_window_exact_v3"));
        assert!(!names.contains(&"usage_rollup_reduce_window_exact_v4"));
        assert!(!names.contains(&"usage_rollup_reduce_window_exact_v5"));
        assert!(names.contains(&"usage_rollup_reduce_window_exact_v6"));
        assert!(names.contains(&"custom_service_lookup"));
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn benchmark_daily_fixture_scales_decimal_money_and_quantities() {
    let db = connect_test_database("benchmark_decimal_fixture")
        .await
        .unwrap();
    ensure_indexes(&db).await.unwrap();
    let end = day(Utc::now());
    let mut value = row(end - chrono::Duration::hours(1));
    let pico = Credits::from_pico(1).unwrap();
    value.insert("wallet_id", "wallet");
    value.insert("released", true);
    value.insert(
        "funding",
        doc! {
            "settled": true, "total_charge": pico, "wallet_funded": pico,
            "grant_funded": Credits::ZERO, "allowance_funded": Credits::ZERO,
        },
    );
    db.collection::<Document>(METERS)
        .insert_one(value)
        .await
        .unwrap();
    while fold_once(&db, end).await.unwrap() > 0 {}
    let template: Vec<Document> = db
        .collection::<Document>(ROLLUPS)
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let at = end - chrono::Duration::days(7);
    seed_benchmark_day(&db, &template, at, 24).await;
    let report = read(&db, at, at + chrono::Duration::days(1)).await;
    assert_eq!(report.totals.events, 24);
    assert_eq!(report.totals.quantities.get("tokens"), Some(&2_400));
    assert_eq!(
        report.totals.gross_cost,
        Some(Credits::from_pico(24).unwrap())
    );
    assert_eq!(
        report.totals.wallet_cost,
        Some(Credits::from_pico(24).unwrap())
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn model_tariff_units_survive_hourly_daily_and_admin_readers_without_duplicate_requests() {
    let db = connect_test_database("model_tariff_rollup_units")
        .await
        .unwrap();
    ensure_indexes(&db).await.unwrap();
    let now = hour(Utc::now());
    let metrics = [
        "reasoning_tokens",
        "image_input_tokens",
        "image_output_tokens",
        "audio_input_tokens",
        "audio_output_tokens",
    ];
    let request = uuid::Uuid::new_v4().to_string();
    let mut rows = vec![];
    for (i, metric) in metrics.iter().enumerate() {
        let mut r = row(now - chrono::Duration::hours(2));
        r.insert("billing_request_id", &request);
        r.insert(
            "transaction_id",
            if i == 0 {
                format!("{request}:platform")
            } else {
                format!("{request}:platform:component:{metric}")
            },
        );
        r.insert("metric", *metric);
        r.insert(
            "lago_metric_code",
            format!("platform_svc_models_pk_mdl_test_t2_{metric}"),
        );
        r.insert("model", "nyxid/gpt-test");
        r.insert("quantity", i64::try_from(i + 1).unwrap());
        if i > 0 {
            r.remove("token_breakdown");
        }
        rows.push(r);
    }
    db.collection::<Document>(METERS)
        .insert_many(rows)
        .await
        .unwrap();
    while fold_once(&db, now).await.unwrap() > 0 {}
    let result = read(&db, now - chrono::Duration::days(1), now).await;
    assert_eq!(result.totals.requests, 1);
    assert_eq!(result.totals.events, 5);
    for (i, metric) in metrics.iter().enumerate() {
        assert_eq!(
            result.totals.quantities[*metric],
            i64::try_from(i + 1).unwrap()
        );
    }
    for collection in [
        crate::models::usage_rollup_hourly::COLLECTION_NAME,
        crate::models::usage_rollup_daily::COLLECTION_NAME,
    ] {
        let rows: Vec<Document> = db
            .collection(collection)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(rows.len(), 5);
        assert!(
            rows.iter()
                .all(|r| r.get_str("model") == Ok("nyxid/gpt-test"))
        );
        assert_eq!(
            rows.iter().map(|r| integer(r.get("requests"))).sum::<i64>(),
            1
        );
    }
    db.collection::<Document>(METERS)
        .delete_many(doc! {})
        .await
        .unwrap();
    let retained = read(&db, now - chrono::Duration::days(1), now).await;
    assert_eq!(retained.totals.quantities, result.totals.quantities);
    db.drop().await.unwrap();
}
