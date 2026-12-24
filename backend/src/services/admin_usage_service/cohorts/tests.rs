use super::*;
use crate::test_utils::connect_transaction_test_database;
use chrono::TimeZone;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap()
}

// The test database keeps no snapshot history, which the report reads from.
async fn report_with_history(db: &Database) -> AppResult<Response> {
    let mut result = None;
    crate::services::encrypted_record_census::tests::with_history(db, 120, async {
        result = Some(report(db, now()).await);
    })
    .await;
    result.expect("the report ran")
}

#[test]
fn fixed_week_and_complete_follow_up_stay_within_raw_retention() {
    let (start, end) = window(now());
    assert_eq!(start.to_rfc3339(), "2026-11-30T00:00:00+00:00");
    assert_eq!(end.to_rfc3339(), "2026-12-07T00:00:00+00:00");
    assert_eq!(window(now() + Duration::days(3)), (start, end));
    assert_eq!(
        window(now() + Duration::days(4)),
        (end, end + Duration::days(7))
    );
    assert!(now() - start < Duration::days(30));
    assert!(serde_json::from_value::<Query>(serde_json::json!({"owners":"forbidden"})).is_err());
}

#[tokio::test]
async fn usage_and_purchase_cohorts_are_disjoint_bounded_and_privacy_suppressed() {
    let db = connect_transaction_test_database("admin_usage_cohorts").await;
    let (start, _) = window(now());
    let date = |days| bson::DateTime::from_chrono(start + Duration::days(days));
    let mut users = Vec::new();
    let mut usage = Vec::new();
    let mut ledger = Vec::new();
    let mut orders = Vec::new();
    // Each group has enough verified distinct owners except the rare and
    // inactive scenarios. Each owner's repeated rows must count only once.
    for (kind, count) in [
        ("grant", 12),
        ("stripe", 10),
        ("mixed_payment", 10),
        ("partial_funding", 10),
        ("partial_dispute", 10),
        ("ambiguous_reversal", 10),
        ("warning_closed", 10),
        ("lago", 10),
        ("unknown", 10),
        ("reversed", 10),
        ("pending", 10),
        ("org", 10),
        ("rare", 9),
        ("inactive", 10),
        ("admin", 10),
        ("operator", 10),
        ("deleting", 10),
        ("guest", 10),
        ("incomplete_pool", 10),
    ] {
        for i in 0..count {
            let owner = format!("{kind}-{i}");
            let other_actor = format!("member-{i}");
            let mut user = doc! {
                "_id": &owner, "user_type": if kind == "org" {"org"} else {"person"},
                "created_at": date(0), "is_active": kind != "inactive",
            };
            if kind == "grant" {
                user.remove("user_type");
            }
            match kind {
                "admin" => {
                    user.insert("is_admin", true);
                }
                "operator" => {
                    user.insert("is_operator", true);
                }
                "deleting" => {
                    user.insert("platform_personal_deleting", true);
                }
                _ => {}
            }
            users.push(user);
            let mut first = doc! {
                "billing_owner_id": &owner, "actor_user_id": if kind == "org" {&other_actor} else {&owner},
                "created_at": date(1), "finalized_at": date(1), "status":"finalized",
                "layer":"platform","forwarded":true,"quantity":4,"metric":"requests",
            };
            if kind == "guest" {
                first.insert(
                    "org_channel_guest",
                    bson::to_document(&crate::models::org_channel::GuestUsage {
                        channel_id: format!("channel-{i}"),
                        sender_hash: format!("guest-{i}"),
                    })
                    .unwrap(),
                );
            }
            if kind == "incomplete_pool" {
                first.insert(
                    "pool_attempt",
                    bson::to_document(&usage_meter::PoolAttemptAccounting {
                        pool_id: format!("pool-{i}"),
                        member_id: format!("pool-member-{i}"),
                        attempt: 1,
                        lease_until: start + Duration::days(1),
                        outcome: Some(usage_meter::PoolAttemptOutcome::Reported),
                        completion_cause: Some(usage_meter::PoolCompletionCause::UpstreamTimeout),
                    })
                    .unwrap(),
                );
            }
            if matches!(
                kind,
                "stripe" | "mixed_payment" | "partial_funding" | "warning_closed"
            ) {
                first.insert("funding", doc! {"settled":true,"wallet_funded_micros":25});
            } else if kind != "unknown" && kind != "rare" {
                first.insert("funding", doc! {"settled":true,"grant_funded_micros":25});
            }
            let mut second = first.clone();
            second.insert(
                "created_at",
                date(
                    if matches!(
                        kind,
                        "stripe" | "mixed_payment" | "partial_funding" | "warning_closed"
                    ) {
                        8
                    } else {
                        14
                    },
                ),
            );
            second.insert(
                "finalized_at",
                date(
                    if matches!(
                        kind,
                        "stripe" | "mixed_payment" | "partial_funding" | "warning_closed"
                    ) {
                        8
                    } else {
                        14
                    },
                ),
            );
            if kind == "partial_funding" {
                second.remove("funding");
            }
            usage.extend([first, second]);
            let id = format!("{owner}-order");
            match kind {
                "stripe" | "mixed_payment" | "reversed" | "pending" | "unknown"
                | "warning_closed" | "partial_dispute" | "ambiguous_reversal" => {
                    if kind == "mixed_payment" || kind == "warning_closed" {
                        ledger.push(doc! {"owner_id":&owner,"event_type":"wallet_credited","created_at":date(0)});
                    }
                    ledger.push(doc! {"owner_id":&owner,"event_type":"accounting_v2","movement":"stripe_purchase",
                        "reference_id":&id,"created_at":date(3)});
                    let reversals = match kind {
                        "warning_closed" => {
                            vec![doc! {"status":"warning_closed","amount_minor":200}]
                        }
                        "partial_dispute" => vec![doc! {"status":"lost","amount_minor":80}],
                        "ambiguous_reversal" => {
                            vec![doc! {"status":"charge_refunded","amount_minor":100}]
                        }
                        _ => Vec::new(),
                    };
                    orders.push(doc! {"_id":&id,"owner_id":&owner,"stripe_purchase":{
                        "livemode":kind != "unknown", "credits_available_at":date(3),
                        "reversal_review_required":kind=="pending", "reversal_totals_agree":true,
                        "total_minor":200, "refunded_minor":match kind {"reversed" => 200, "ambiguous_reversal" => 100, _ => 0},
                        "reversals":reversals,
                    }});
                }
                "lago" | "org" | "rare" => {
                    for (event_type, movement) in [
                        ("wallet_credited", ""),
                        ("accounting_v2", "wallet_credited"),
                    ] {
                        ledger.push(doc! {"owner_id":&owner,"event_type":event_type,"movement":movement,"created_at":date(2)});
                    }
                }
                _ => {
                    for event_type in [
                        "topup_created",
                        "grant_consumed",
                        "opening_balance",
                        "usage_settled",
                    ] {
                        ledger.push(
                            doc! {"owner_id":&owner,"event_type":event_type,"created_at":date(2)},
                        );
                    }
                }
            }
        }
    }
    for (name, rows) in [
        (user::COLLECTION_NAME, users),
        (usage_meter::COLLECTION_NAME, usage),
        (billing_ledger::COLLECTION_NAME, ledger),
        (billing_topup_session::COLLECTION_NAME, orders),
    ] {
        db.collection::<Document>(name)
            .insert_many(rows)
            .await
            .unwrap();
    }
    // Same owner/date index already shipped by db/schema.rs. Verify the
    // correlated lookup uses it instead of scanning unrelated settlement rows.
    let ledger_rows = db.collection::<Document>(billing_ledger::COLLECTION_NAME);
    let related_ledger_rows = ledger_rows.count_documents(doc! {}).await.unwrap();
    db.collection::<Document>(usage_meter::COLLECTION_NAME)
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"billing_owner_id":1,"created_at":-1})
                .build(),
        )
        .await
        .unwrap();
    ledger_rows
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"owner_id":1,"created_at":-1})
                .build(),
        )
        .await
        .unwrap();
    ledger_rows
        .insert_many((0..1_000).map(|i| {
            doc! {
                "owner_id":format!("unrelated-{i}"), "event_type":"accounting_v2",
                "movement":"usage_settled", "created_at":date(3),
            }
        }))
        .await
        .unwrap();
    let (_, end) = window(now());
    let explanation = db.run_command(doc! {
        "explain":{"aggregate":user::COLLECTION_NAME,"pipeline":pipeline(start,end),"cursor":{}},
        "verbosity":"executionStats",
    }).await.unwrap();
    let ledger_lookup = explanation
        .get_array("stages")
        .unwrap()
        .iter()
        .filter_map(bson::Bson::as_document)
        .find(|stage| {
            stage
                .get_document("$lookup")
                .and_then(|lookup| lookup.get_str("from"))
                .is_ok_and(|from| from == billing_ledger::COLLECTION_NAME)
        })
        .expect("ledger lookup execution stage");
    let usage_lookup = explanation
        .get_array("stages")
        .unwrap()
        .iter()
        .filter_map(bson::Bson::as_document)
        .find(|stage| {
            stage
                .get_document("$lookup")
                .and_then(|lookup| lookup.get_str("from"))
                .is_ok_and(|from| from == usage_meter::COLLECTION_NAME)
        })
        .expect("usage lookup execution stage");
    assert!(
        usage_lookup
            .get_array("indexesUsed")
            .unwrap()
            .contains(&bson::Bson::String(
                "billing_owner_id_1_created_at_-1".into()
            ))
    );
    assert!(
        ledger_lookup
            .get_array("indexesUsed")
            .unwrap()
            .contains(&bson::Bson::String("owner_id_1_created_at_-1".into()))
    );
    let scanned = ledger_lookup.get_i64("totalDocsExamined").unwrap();
    assert!(
        scanned <= i64::try_from(related_ledger_rows).unwrap(),
        "ledger lookups must not scan unrelated settlements: {scanned}"
    );
    println!("cohort explain used owner_id_1_created_at_-1, ledger documents examined={scanned}");
    let _serial = COHORT_TESTS.lock().await;
    let result = report_with_history(&db).await.unwrap();
    assert_eq!(result.cells.len(), 10);
    assert!(result.cells.iter().all(|cell| cell.owners >= MIN_CELL_SIZE));
    let find = |kind: &str, funding: &str, purchase: &str| {
        result
            .cells
            .iter()
            .find(|cell| {
                cell.account_kind == kind && cell.funding == funding && cell.purchase == purchase
            })
            .unwrap()
    };
    assert_eq!(
        find("person", "wallet_funded", "stripe_live_net_paid").activity,
        "observed_by_day7_and_returned_by_day14"
    );
    let stripe_conversions: Vec<_> = result
        .cells
        .iter()
        .filter(|cell| cell.purchase == "stripe_live_net_paid")
        .map(|cell| cell.conversion.as_str())
        .collect();
    assert_eq!(
        stripe_conversions,
        [
            "early_usage_then_purchase_by_day14",
            "purchase_before_or_at_first_usage"
        ]
    );
    assert_eq!(
        find("person", "free_funded", "no_observed_purchase").activity,
        "observed_by_day7_only"
    );
    assert_eq!(
        find("person", "free_funded", "no_observed_purchase").owners,
        10
    );
    assert_eq!(
        find("person", "no_observed_core_usage", "no_observed_purchase").owners,
        20
    );
    find("person", "free_funded", "stripe_reversed");
    find("person", "free_funded", "stripe_pending_or_unverified");
    find("person", "unknown", "no_observed_purchase");
    assert_eq!(
        find(
            "person",
            "wallet_funded_with_unknown",
            "no_observed_purchase"
        )
        .owners,
        10
    );
    assert_eq!(
        find("person", "free_funded", "stripe_pending_or_unverified").owners,
        30
    );
    assert_eq!(
        result
            .cells
            .iter()
            .find(|cell| cell.purchase == "stripe_live_net_paid"
                && cell.conversion == "purchase_before_or_at_first_usage")
            .unwrap()
            .owners,
        20
    );

    find("person", "free_funded", "lago_provider_reported");
    find("org", "free_funded", "lago_provider_reported");
    let json = serde_json::to_string(&result).unwrap();
    for excluded in ["total", "reference_id", "rare-", "stripe-0", "member-"] {
        assert!(!json.contains(excluded));
    }
}

#[tokio::test]
async fn cohort_report_rejects_more_than_the_owner_limit() {
    let db = connect_transaction_test_database("admin_usage_cohort_owner_limit").await;
    let (start, _) = window(now());
    let users = db.collection::<Document>(user::COLLECTION_NAME);
    users
        .insert_many((0..=MAX_OWNERS).map(|index| {
            doc! {
                "_id": format!("owner-{index}"), "user_type": "person", "is_active": true,
                "created_at": bson::DateTime::from_chrono(start),
            }
        }))
        .await
        .unwrap();
    let _serial = COHORT_TESTS.lock().await;
    // The refusal comes from a count, so it needs no snapshot and reads no usage.
    let refused = report(&db, now()).await.err();
    assert!(
        matches!(refused, Some(AppError::Conflict(_))),
        "{refused:?}"
    );
}
