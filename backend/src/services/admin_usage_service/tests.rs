use super::*;
use crate::models::user::UserType;
use crate::test_utils::{test_app_state, test_auth_user, test_user};

async fn connect_test_database(prefix: &str) -> Option<mongodb::Database> {
    let db = crate::test_utils::connect_test_database(prefix).await?;
    crate::services::billing::usage_rollup::ensure_indexes(&db)
        .await
        .unwrap();
    Some(db)
}
use axum::response::IntoResponse;

fn query() -> AdminUsageQuery {
    AdminUsageQuery::default()
}

#[test]
fn validates_windows_filters_and_pagination() {
    let now = Utc::now();
    let default = query().validate(now).unwrap();
    assert_eq!(
        default.window.from,
        crate::services::billing::usage_rollup::hour(now - chrono::Duration::hours(24))
    );
    for (from, to, valid) in [
        ("2026-01-01T00:00:00Z", "2026-02-01T00:00:00Z", true),
        ("2026-01-01T00:00:00Z", "2026-02-01T00:00:01Z", false),
        ("2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z", false),
        ("2026-02-01T00:00:00Z", "2026-01-01T00:00:00Z", false),
        ("bad", "2026-02-01T00:00:00Z", false),
    ] {
        assert_eq!(
            AdminUsageQuery {
                from: Some(from.into()),
                to: Some(to.into()),
                ..query()
            }
            .validate(now)
            .is_ok(),
            valid
        );
    }
    for invalid in [
        AdminUsageQuery {
            from: Some(now.to_rfc3339()),
            ..query()
        },
        AdminUsageQuery {
            period: Some("all".into()),
            ..query()
        },
        AdminUsageQuery {
            user: Some(".*".into()),
            ..query()
        },
        AdminUsageQuery {
            sort: Some("$where".into()),
            ..query()
        },
        AdminUsageQuery {
            metric: Some("$where".into()),
            ..query()
        },
        AdminUsageQuery {
            page: Some(0),
            ..query()
        },
        AdminUsageQuery {
            page: Some(u64::MAX),
            ..query()
        },
        AdminUsageQuery {
            per_page: Some(101),
            ..query()
        },
    ] {
        assert!(invalid.validate(now).is_err());
    }
}

fn meter(actor: &str, owner: &str, service: &str, quantity: i64) -> Document {
    let request = uuid::Uuid::new_v4().to_string();
    doc! {
        "_id": uuid::Uuid::new_v4().to_string(), "billing_request_id": &request,
        "transaction_id": format!("{request}:platform"), "layer": "platform",
        "actor_user_id": actor, "billing_owner_id": owner,
        "service_id": service, "service_slug": service,
        "metric": "tokens", "lago_metric_code": "tokens", "credential_class": "user_owned",
        "quantity": quantity, "status": "finalized", "forwarded": true,
        "created_at": bson::DateTime::from_chrono(Utc::now() - chrono::Duration::minutes(1)),
    }
}

async fn insert(db: &mongodb::Database, row: Document) {
    db.collection::<Document>(COLLECTION_NAME)
        .insert_one(row)
        .await
        .unwrap();
}
async fn read(db: &mongodb::Database, query: AdminUsageQuery) -> AdminUsageResponse {
    get_usage(db, query.validate(Utc::now()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn identities_without_display_names_use_email() {
    let db = connect_test_database("admin_usage_identity_email")
        .await
        .expect("MongoDB required");
    for display_name in [
        Bson::Null,
        Bson::String(String::new()),
        Bson::String("  ".into()),
    ] {
        let actor = uuid::Uuid::new_v4().to_string();
        let email = format!("{actor}@example.test");
        db.collection::<Document>("users")
            .insert_one(doc! { "_id": &actor, "display_name": display_name, "email": &email })
            .await
            .unwrap();
        insert(&db, meter(&actor, &actor, "example", 1)).await;
        let result = read(
            &db,
            AdminUsageQuery {
                user: Some(actor),
                ..query()
            },
        )
        .await;
        assert_eq!(result.ranking[0].user.display_name, email);
        assert_eq!(result.selected_user.unwrap().display_name, email);
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn service_account_names_resolve_in_lists_and_analytics() {
    use super::analytics::{AnalyticsQuery, get_analytics};
    use crate::services::billing::usage_rollup::{fold_once, hour};

    let db = connect_test_database("usage_service_account")
        .await
        .unwrap();
    let actor = uuid::Uuid::new_v4().to_string();
    let owner = uuid::Uuid::new_v4().to_string();
    let now = hour(Utc::now());
    db.collection::<Document>(crate::models::service_account::COLLECTION_NAME)
        .insert_many([
            doc! { "_id": &actor, "name": "Heca production worker", "is_active": true },
            doc! { "_id": &owner, "name": "Heca retired billing account", "is_active": false },
        ])
        .await
        .unwrap();
    let mut row = meter(&actor, &owner, "example", 42);
    row.insert(
        "created_at",
        bson::DateTime::from_chrono(now - chrono::Duration::hours(2)),
    );
    insert(&db, row).await;

    for folded in [false, true] {
        if folded {
            fold_once(&db, now).await.unwrap();
        }
        let list = read(
            &db,
            AdminUsageQuery {
                user: Some(actor.clone()),
                ..query()
            },
        )
        .await;
        assert_eq!(list.ranking[0].user.display_name, "Heca production worker");
        assert_eq!(list.ranking[0].user.user_type, "service_account");
        assert!(list.ranking[0].user.email.is_none());
        assert_eq!(
            list.selected_user.unwrap().display_name,
            "Heca production worker"
        );
        assert_eq!(
            list.ranking[0].billing_owner.as_ref().unwrap().display_name,
            "Heca retired billing account"
        );
        for (breakdown, expected) in [
            ("user", "Heca production worker"),
            ("owner", "Heca retired billing account"),
        ] {
            let chart = get_analytics(
                &db,
                AnalyticsQuery {
                    breakdown: Some(breakdown.into()),
                    measure: Some("requests".into()),
                    top: Some(5),
                    actors: Some(actor.clone()),
                    owners: Some(owner.clone()),
                    ..Default::default()
                }
                .validate(Utc::now())
                .unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(chart.slices[0].label, expected);
            assert_eq!(chart.series[0].label, expected);
            assert_eq!(chart.total, Some(1));
        }
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn deduplicates_components_and_resale_and_attributes_org_usage() {
    let db = connect_test_database("admin_usage_dedupe")
        .await
        .expect("MongoDB required");
    let alice = uuid::Uuid::new_v4().to_string();
    let org = uuid::Uuid::new_v4().to_string();
    let bob = uuid::Uuid::new_v4().to_string();
    for (id, name, kind) in [(&alice, "Alice", "person"), (&org, "Team", "org")] {
        db.collection::<Document>("users").insert_one(doc! { "_id": id, "display_name": name, "email": format!("{name}@example.test"), "user_type": kind }).await.unwrap();
    }
    db.collection::<Document>("downstream_services")
        .insert_one(doc! { "_id": "llm", "slug": "llm", "name": "Language model" })
        .await
        .unwrap();
    let mut primary = meter(&alice, &org, "llm", 100);
    primary.insert("metric", "input_tokens");
    primary.insert("wallet_id", "wallet");
    primary.insert("token_breakdown", doc! { "prompt_tokens": 100, "completion_tokens": 20, "cached_tokens": 25, "cache_creation_tokens": 5 });
    primary.insert(
        "image_tokens",
        doc! { "input_tokens": 70, "output_tokens": 10 },
    );
    primary.insert("funding", doc! { "total_charge_micros": 100, "wallet_funded_micros": 30, "grant_funded_micros": 20, "allowance_funded_micros": 50 });
    insert(&db, primary.clone()).await;
    for (suffix, layer, metric, quantity) in [
        (":component:output", "platform", "output_tokens", 20),
        (":resale", "resale", "tokens", 120),
    ] {
        let mut row = primary.clone();
        row.insert("_id", uuid::Uuid::new_v4().to_string());
        row.insert(
            "transaction_id",
            format!("{}{suffix}", primary.get_str("transaction_id").unwrap()),
        );
        row.insert("layer", layer);
        row.insert("metric", metric);
        row.insert("quantity", quantity);
        // Historical rows deliberately duplicate the provider breakdown.
        insert(&db, row).await;
    }
    let mut free = meter(&bob, &bob, "images", 2);
    free.insert("metric", "images");
    free.insert("credential_class", "nyxid_managed_master");
    insert(&db, free).await;
    for (status, forwarded, quantity) in [
        ("dead_letter", false, Some(900)),
        ("forwarded", true, Some(900)),
        ("finalized", true, None),
    ] {
        let mut excluded = meter(&alice, &org, "excluded", 900);
        excluded.insert("status", status);
        excluded.insert("forwarded", forwarded);
        excluded.insert("quantity", bson::to_bson(&quantity).unwrap());
        insert(&db, excluded).await;
    }
    let mut forwarded = meter(&bob, &bob, "images", 1);
    forwarded.insert("status", "dead_letter");
    forwarded.insert("metric", "images");
    insert(&db, forwarded).await;
    let mut outside = meter(&alice, &org, "excluded", 900);
    outside.insert(
        "created_at",
        bson::DateTime::from_chrono(Utc::now() - chrono::Duration::days(2)),
    );
    insert(&db, outside).await;
    let result = read(&db, query()).await;
    assert_eq!((result.totals.requests, result.totals.events), (3, 5));
    assert_eq!(
        (result.totals.unique_users, result.totals.unique_services),
        (2, 2)
    );
    assert_eq!(result.totals.quantities["input_tokens"], 100);
    assert_eq!(result.totals.quantities["output_tokens"], 20);
    assert_eq!(result.totals.quantities["images"], 3);
    assert_eq!(result.totals.total_tokens, 120);
    assert_eq!(result.totals.image_input_tokens, 70);
    assert_eq!(result.totals.image_output_tokens, 10);
    assert_eq!(result.totals.total_tokens, 120);
    assert_eq!(result.totals.cached_tokens, 25);
    assert_eq!(result.totals.cache_creation_tokens, 5);
    assert_eq!(result.totals.gross_cost_micros, Some(300));
    assert_eq!(result.totals.wallet_cost_micros, Some(90));
    assert_eq!(result.totals.grant_cost_micros, Some(60));
    assert_eq!(result.totals.allowance_cost_micros, Some(150));
    let alice_row = result
        .ranking
        .iter()
        .find(|row| row.user.id == alice)
        .unwrap();
    assert_eq!(alice_row.user.display_name, "Alice");
    assert_eq!(
        alice_row.billing_owner.as_ref().unwrap().display_name,
        "Team"
    );
    assert_eq!(alice_row.service.service_name, "Language model");
    assert_eq!(
        result
            .ranking
            .iter()
            .find(|row| row.user.id == bob)
            .unwrap()
            .user
            .display_name,
        "Unknown user"
    );
    for user in [&alice, &org] {
        let filtered = read(
            &db,
            AdminUsageQuery {
                user: Some(user.clone()),
                ..query()
            },
        )
        .await;
        assert_eq!(filtered.totals.requests, 1);
        assert_eq!(filtered.totals.events, 3);
        assert_eq!(filtered.selected_user.unwrap().id, *user);
    }
    let filtered = read(
        &db,
        AdminUsageQuery {
            service: Some("images".into()),
            ..query()
        },
    )
    .await;
    assert_eq!(filtered.by_service.len(), 1);
    assert_eq!(
        filtered.services.len(),
        2,
        "service options survive selecting a service"
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn exact_and_legacy_costs_use_model_rates_and_preserve_unknowns() {
    let db = connect_test_database("admin_usage_costs")
        .await
        .expect("MongoDB required");
    let actor = uuid::Uuid::new_v4().to_string();
    for (id, micros, pico) in [
        ("tokens:*", 99, None),
        ("tokens:model", 0, Some(250_001_i64)),
    ] {
        db.collection::<Document>("billing_rate_cache").insert_one(doc! { "_id": id, "credits_per_unit_micros": micros, "credits_per_unit_pico": pico }).await.unwrap();
    }
    for _ in 0..2 {
        let mut row = meter(&actor, &actor, "precise", 2);
        row.insert("model", "model");
        row.insert("wallet_id", "wallet");
        insert(&db, row).await;
    }
    let mut funded = meter(&actor, &actor, "funded", 10);
    funded.insert("wallet_id", "wallet");
    funded.insert("funding", doc! { "grant_consumptions": [{ "amount_micros": 100 }], "allowance_consumptions": [{ "quantity": 2 }] });
    insert(&db, funded).await;
    // Exact and legacy in the same billing group: a missing legacy rate leaves
    // the exact subtotal available and still reports the unpriced event.
    for exact in [false, true] {
        let mut unknown = meter(&actor, &actor, "unknown", 10);
        unknown.insert("lago_metric_code", "missing");
        unknown.insert("wallet_id", "wallet");
        if exact {
            unknown.insert(
                "funding",
                doc! { "total_charge_micros": 500, "wallet_funded_micros": 470, "grant_funded_micros": 30 },
            );
        }
        insert(&db, unknown).await;
    }
    let result = read(&db, query()).await;
    let precise = result
        .by_service
        .iter()
        .find(|s| s.service.service_slug.as_deref() == Some("precise"))
        .unwrap();
    assert_eq!(
        precise.usage.gross_cost_micros,
        Some(1),
        "truncate after group multiplication"
    );
    let funded = result
        .by_service
        .iter()
        .find(|s| s.service.service_slug.as_deref() == Some("funded"))
        .unwrap();
    assert_eq!(funded.usage.gross_cost_micros, Some(990));
    assert_eq!(funded.usage.wallet_cost_micros, Some(692));
    assert_eq!(funded.usage.allowance_cost_micros, Some(198));
    let unknown = result
        .by_service
        .iter()
        .find(|s| s.service.service_slug.as_deref() == Some("unknown"))
        .unwrap();
    assert_eq!(unknown.usage.gross_cost_micros, Some(500));
    assert_eq!(unknown.usage.wallet_cost_micros, Some(470));
    assert_eq!(unknown.usage.grant_cost_micros, Some(30));
    assert_eq!(unknown.usage.allowance_cost_micros, Some(0));
    assert_eq!(unknown.usage.unknown_cost_events, 1);
    assert_eq!(
        result.totals.gross_cost_micros,
        Some(1491),
        "retain known subtotals within partially unpriced groups"
    );
    assert_eq!(result.totals.unknown_cost_events, 1);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn ranking_is_paged_in_mongo_and_all_metrics_and_lanes_remain_visible() {
    let db = connect_test_database("admin_usage_rank")
        .await
        .expect("MongoDB required");
    let alice = uuid::Uuid::new_v4().to_string();
    let bob = uuid::Uuid::new_v4().to_string();
    for (i, metric) in BillingMetric::ALL.iter().enumerate() {
        let mut row = meter(&alice, &alice, "all", (i + 1) as i64);
        row.insert("metric", metric.as_str());
        row.insert(
            "credential_class",
            [
                "user_owned",
                "nyxid_managed_master",
                "agent_override_user_owned",
                "node_managed",
                "no_auth",
                "nyxid_platform_oauth_app",
            ][i % 6],
        );
        insert(&db, row).await;
    }
    insert(&db, meter(&bob, &bob, "bob", 50)).await;
    let page1 = read(
        &db,
        AdminUsageQuery {
            sort: Some("quantity".into()),
            per_page: Some(1),
            ..query()
        },
    )
    .await;
    assert_eq!(page1.ranking[0].user.id, bob);
    assert_eq!(page1.ranking_total, 2);
    assert_eq!(page1.totals.quantities.len(), BillingMetric::ALL.len());
    assert_eq!(page1.by_credential_class.len(), 6);
    let page2 = read(
        &db,
        AdminUsageQuery {
            sort: Some("quantity".into()),
            page: Some(2),
            per_page: Some(1),
            ..query()
        },
    )
    .await;
    assert_eq!(page2.ranking[0].user.id, alice);
    let empty = read(
        &db,
        AdminUsageQuery {
            page: Some(3),
            per_page: Some(1),
            ..query()
        },
    )
    .await;
    assert!(empty.ranking.is_empty());
    assert_eq!(empty.ranking_total, 2);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn handler_allows_admin_operator_and_usage_viewer_and_rejects_regular_users() {
    let db = connect_test_database("admin_usage_auth")
        .await
        .expect("MongoDB required");
    crate::services::role_service::seed_system_roles(&db)
        .await
        .unwrap();
    let state = test_app_state(db.clone());
    let usage_viewer = db
        .collection::<crate::models::role::Role>(crate::models::role::COLLECTION_NAME)
        .find_one(doc! { "slug": crate::models::role::USAGE_VIEWER_ROLE_SLUG })
        .await
        .unwrap()
        .expect("seeded Usage Viewer role")
        .id;
    for (admin, operator, viewer) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let uid = uuid::Uuid::new_v4().to_string();
        let mut user = test_user(&uid, UserType::Person);
        user.is_admin = admin;
        user.is_operator = operator;
        let roles = crate::services::role_service::get_platform_role_ids(&db)
            .await
            .unwrap();
        if admin {
            user.role_ids.push(roles.admin);
        } else if operator {
            user.role_ids.push(roles.operator);
        } else if viewer {
            user.role_ids.push(usage_viewer.clone());
        }
        db.collection::<crate::models::user::User>("users")
            .insert_one(user)
            .await
            .unwrap();
        let result = crate::handlers::admin_usage::get_usage(
            axum::extract::State(state.clone()),
            test_auth_user(&uid),
            crate::telemetry::TelemetryContext::default(),
            axum::extract::Query(query()),
        )
        .await;
        let nyxbot_result = crate::handlers::admin_assistant::model_usage(
            axum::extract::State(state.clone()),
            test_auth_user(&uid),
            axum::extract::Query(query()),
        )
        .await;
        if admin || operator || viewer {
            assert_eq!(nyxbot_result.unwrap().0.totals.requests, 0);
        } else {
            assert!(matches!(nyxbot_result, Err(AppError::Forbidden(_))));
        }
        if admin || operator || viewer {
            assert_eq!(result.unwrap().0.totals.requests, 0);
        } else {
            assert!(matches!(result, Err(AppError::Forbidden(_))));
        }
    }
    assert_eq!(
        AppError::AdminUsageQueryTimeout.into_response().status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    let schema = <crate::api_docs::ApiDoc as utoipa::OpenApi>::openapi();
    assert!(schema.paths.paths.contains_key("/api/v1/admin/usage"));
    assert!(
        schema
            .paths
            .paths
            .contains_key("/api/v1/admin/usage/analytics")
    );
    assert!(
        schema
            .paths
            .paths
            .contains_key("/api/v1/admin/usage/analytics/batch")
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn platform_cost_totals_saturate_without_float_rounding() {
    let db = connect_test_database("admin_usage_money_max")
        .await
        .expect("MongoDB required");
    let actor = uuid::Uuid::new_v4().to_string();
    for _ in 0..2 {
        let mut row = meter(&actor, &actor, "large", 1);
        row.insert("wallet_id", "wallet");
        row.insert(
            "funding",
            doc! { "total_charge_micros": i64::MAX, "wallet_funded_micros": i64::MAX },
        );
        insert(&db, row).await;
    }
    let result = read(&db, query()).await;
    assert_eq!(result.totals.gross_cost_micros, Some(i64::MAX));
    assert_eq!(result.totals.wallet_cost_micros, Some(i64::MAX));
    db.drop().await.unwrap();
}

/// Reproducible performance evidence against a disposable database only.
/// Run with the same NYXID_TEST_DATABASE_URL as the full backend suite:
/// cargo test -p nyxid --bin nyxid-server admin_query_execution_stats -- --ignored --nocapture
#[tokio::test]
#[ignore = "seeds 200k meters and 500k audit entries; writes explain evidence"]
async fn admin_query_execution_stats() {
    use crate::services::admin_audit_service::{self as audit, AdminAuditLogListParams};
    use mongodb::{IndexModel, options::IndexOptions};
    use serde_json::json;
    use std::time::Instant;
    let db = connect_test_database("admin_query_explain")
        .await
        .expect("MongoDB required");
    let now = Utc::now();
    let audit_collection = db.collection::<Document>("audit_log");
    let usage_collection = db.collection::<Document>(COLLECTION_NAME);
    // Main 0.27.0 index baseline, limited to the measured collections. The
    // production ensure_indexes call below must preserve EVERY baseline index.
    for keys in [
        doc! { "user_id": 1, "created_at": -1 },
        doc! { "event_type": 1, "created_at": -1 },
        doc! { "api_key_id": 1, "created_at": -1 },
    ] {
        audit_collection
            .create_index(IndexModel::builder().keys(keys).build())
            .await
            .unwrap();
    }
    audit_collection
        .create_index(
            IndexModel::builder()
                .keys(doc! { "seq": 1 })
                .options(
                    IndexOptions::builder()
                        .name("audit_log_seq_unique".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! { "seq": { "$exists": true } })
                        .build(),
                )
                .build(),
        )
        .await
        .unwrap();
    for key in [
        "event_type",
        "api_key_name",
        "api_key_id",
        "user_id",
        "ip_address",
        "user_agent",
        "event_data.response_status",
        "created_at",
    ] {
        let keys = if key == "created_at" {
            doc! { "created_at": 1, "_id": 1 }
        } else {
            doc! { key: 1, "created_at": 1, "_id": 1 }
        };
        audit_collection
            .create_index(
                IndexModel::builder()
                    .keys(keys)
                    .options(
                        IndexOptions::builder()
                            .name(format!("audit_log_sort_{}", key.replace('.', "_")))
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
    }
    for keys in [
        doc! { "billing_owner_id": 1, "created_at": -1 },
        doc! { "status": 1, "lago_acked": 1, "updated_at": 1 },
        doc! { "status": 1, "released": 1, "settlement_next_retry_at": 1, "finalized_at": 1 },
    ] {
        usage_collection
            .create_index(IndexModel::builder().keys(keys).build())
            .await
            .unwrap();
    }
    usage_collection
        .create_index(
            IndexModel::builder()
                .keys(doc! { "transaction_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await
        .unwrap();
    usage_collection
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pending_resale_quantity": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await
        .unwrap();
    usage_collection
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        )
        .await
        .unwrap();
    let baseline_audit: Vec<_> = audit_collection
        .list_indexes()
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let baseline_usage: Vec<_> = usage_collection
        .list_indexes()
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    for batch in 0..40 {
        let rows = (batch * 5000..(batch + 1) * 5000).map(|i| {
            let actor = uuid::Uuid::from_u128((i % 100 + 1) as u128).to_string();
            let mut row = meter(&actor, &actor, &format!("service-{}", (i / 100) % 25), (i % 500 + 1) as i64);
            row.insert("created_at", bson::DateTime::from_chrono(now - chrono::Duration::seconds((i as i64 * 39) % (90 * 86400))));
            row.insert("status", match i % 10 { 0 => "forwarded", 1 | 2 => "dead_letter", _ => "finalized" });
            row.insert("forwarded", i % 10 != 2);
            row.insert("metric", BillingMetric::ALL[(i / 2500) % BillingMetric::ALL.len()].as_str());
            row.insert("token_breakdown", doc! { "prompt_tokens": 100, "completion_tokens": 20, "cached_tokens": 30, "cache_creation_tokens": 5 });
            if i % 5 == 0 {
                row.insert("transaction_id", format!("{}:component:output", row.get_str("transaction_id").unwrap()));
            }
            row
        }).collect::<Vec<_>>();
        usage_collection.insert_many(rows).await.unwrap();
    }
    for batch in 0..100 {
        let rows = (batch * 5000..(batch + 1) * 5000).map(|i| doc! {
            "_id": format!("audit-{i:08}"), "event_type": format!("event-{:03}", i % 120),
            "user_id": format!("user-{}", i % 100), "api_key_id": format!("key-{}", i % 50),
            "api_key_name": format!("Agent {}", i % 50), "ip_address": format!("192.0.2.{}", i % 250),
            "user_agent": if i % 211 == 0 { "benchmark-needle" } else { "benchmark-browser" },
            "event_data": { "response_status": if i % 10 == 0 { 500 } else { 200 } },
            "created_at": bson::DateTime::from_chrono(now - chrono::Duration::seconds((i as i64 * 17) % (90 * 86400))),
        }).collect::<Vec<_>>();
        audit_collection.insert_many(rows).await.unwrap();
    }
    let mut evidence = json!({ "dataset": { "usage_rows": 200000, "usage_users": 100, "usage_services": 25, "audit_rows": 500000 }, "measurements": [] });
    async fn explain(db: &mongodb::Database, command: Document) -> serde_json::Value {
        let document = db
            .run_command(doc! { "explain": command, "verbosity": "executionStats" })
            .await
            .unwrap();
        let json = serde_json::to_value(document).unwrap();
        let cursor = json
            .get("stages")
            .and_then(|stages| stages.get(0))
            .and_then(|stage| stage.get("$cursor"))
            .unwrap_or(&json);
        let stats = &cursor["executionStats"];
        serde_json::json!({ "docs_examined": stats["totalDocsExamined"], "keys_examined": stats["totalKeysExamined"], "execution_ms": stats["executionTimeMillis"], "winning_plan": cursor["queryPlanner"]["winningPlan"], "explain": json })
    }
    fn record(evidence: &mut serde_json::Value, phase: &str, name: &str, value: serde_json::Value) {
        println!(
            "{phase} {name}: docs={} keys={} ms={}",
            value["docs_examined"], value["keys_examined"], value["execution_ms"]
        );
        evidence["measurements"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({ "phase": phase, "query": name, "stats": value }));
    }
    let from = (now - chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let to = now.format("%Y-%m-%d").to_string();
    for phase in ["before", "after"] {
        if phase == "after" {
            crate::db::ensure_indexes(&db).await.unwrap();
            let audit_after: Vec<_> = audit_collection
                .list_indexes()
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            let usage_after: Vec<_> = usage_collection
                .list_indexes()
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(
                serde_json::to_value(&baseline_audit).unwrap(),
                serde_json::to_value(&audit_after).unwrap(),
                "audit indexes unchanged"
            );
            for old in &baseline_usage {
                assert!(
                    usage_after
                        .iter()
                        .any(|new| serde_json::to_value(new).unwrap()
                            == serde_json::to_value(old).unwrap())
                );
            }
        }
        for name in [
            "default",
            "event_type",
            "search",
            "date",
            "search_date",
            "status",
        ] {
            let params = AdminAuditLogListParams {
                include_total: true,
                page: 1,
                per_page: 50,
                search: matches!(name, "search" | "search_date").then_some("benchmark-needle"),
                search_filters: None,
                custom_filters: None,
                event_type: (name == "event_type").then_some("event-007"),
                status: (name == "status").then_some("5xx"),
                actor: None,
                user_id: None,
                api_key_id: None,
                turn_id: None,
                created_dates: None,
                created_from: matches!(name, "date" | "search_date").then_some(from.as_str()),
                created_to: matches!(name, "date" | "search_date").then_some(to.as_str()),
                sort: "-created_at",
            };
            let filter = audit::admin_audit_filter(&params).unwrap();
            let count_pipeline = vec![
                doc! { "$match": filter.clone() },
                doc! { "$group": { "_id": 1, "n": { "$sum": 1 } } },
            ];
            let mut count =
                doc! { "aggregate": "audit_log", "pipeline": count_pipeline, "cursor": {} };
            if phase == "after" && filter.is_empty() {
                // estimated_document_count issues a count command without a
                // query, allowing MongoDB's RECORD_STORE_FAST_COUNT plan.
                count = doc! { "count": "audit_log" };
            }
            if phase == "after"
                && let Some(hint) = audit::admin_count_hint(&params, &filter)
            {
                count.insert("hint", bson::to_bson(&hint).unwrap());
            }
            record(
                &mut evidence,
                phase,
                &format!("audit.{name}.count"),
                explain(&db, count).await,
            );
            let mut find = doc! { "find": "audit_log", "filter": filter.clone(), "sort": audit::admin_audit_sort(params.sort).unwrap(), "limit": 50 };
            if phase == "after"
                && let Some(hint) = audit::admin_page_hint(&params, &filter)
            {
                find.insert("hint", bson::to_bson(&hint).unwrap());
            }
            record(
                &mut evidence,
                phase,
                &format!("audit.{name}.find"),
                explain(&db, find).await,
            );
            // Exercise the production path and compare its exact count/order
            // against the original queries, beyond inspecting explain plans.
            if phase == "after" {
                let expected_count = audit_collection
                    .count_documents(filter.clone())
                    .await
                    .unwrap();
                let expected_rows: Vec<Document> = audit_collection
                    .find(filter)
                    .sort(audit::admin_audit_sort(params.sort).unwrap())
                    .limit(50)
                    .await
                    .unwrap()
                    .try_collect()
                    .await
                    .unwrap();
                let result = audit::list_entries(&db, params).await.unwrap();
                let actual_rows = result.entries;
                assert_eq!(result.total, Some(expected_count));
                assert_eq!(
                    actual_rows
                        .iter()
                        .map(|row| row.id.as_str())
                        .collect::<Vec<_>>(),
                    expected_rows
                        .iter()
                        .map(|row| row.get_str("_id").unwrap())
                        .collect::<Vec<_>>()
                );
            }
        }
        let params = query().validate(now).unwrap();
        for (name, pipeline) in [
            ("summary", summary_pipeline(&params)),
            ("ranking", ranking_pipeline(&params)),
        ] {
            let value = explain(&db, doc! { "aggregate": COLLECTION_NAME, "pipeline": pipeline, "cursor": {}, "allowDiskUse": true }).await;
            if phase == "after" {
                assert!(value["docs_examined"].as_i64().unwrap() < 5000);
                assert!(value["winning_plan"].to_string().contains("IXSCAN"));
                assert!(!value["winning_plan"].to_string().contains("COLLSCAN"));
            }
            record(&mut evidence, phase, &format!("usage.{name}"), value);
        }
    }
    for sort in audit::ADMIN_SORT_OPTIONS {
        let value = explain(&db, doc! { "find": "audit_log", "filter": {}, "sort": audit::admin_audit_sort(sort).unwrap(), "limit": 50 }).await;
        assert_eq!(value["docs_examined"].as_i64(), Some(50));
        assert!(value["winning_plan"].to_string().contains("IXSCAN"));
        record(&mut evidence, "sort_coverage", sort, value);
    }
    for (label, q) in [
        (
            "30d",
            AdminUsageQuery {
                period: Some("30d".into()),
                ..query()
            },
        ),
        (
            "actor",
            AdminUsageQuery {
                user: Some(uuid::Uuid::from_u128(3).to_string()),
                ..query()
            },
        ),
        (
            "service",
            AdminUsageQuery {
                service: Some("service-3".into()),
                ..query()
            },
        ),
    ] {
        let value = explain(&db, doc! { "aggregate": COLLECTION_NAME, "pipeline": summary_pipeline(&q.validate(now).unwrap()), "cursor": {} }).await;
        assert!(value["winning_plan"].to_string().contains("IXSCAN"));
        record(&mut evidence, "window_filters", label, value);
    }
    // Add a competing date-only candidate on the disposable database and force
    // each candidate for an apples-to-apples comparison. Production keeps only
    // the status/date index; no existing index is dropped here or in production.
    usage_collection
        .create_index(
            IndexModel::builder()
                .keys(doc! { "created_at": -1 })
                .options(
                    IndexOptions::builder()
                        .name("benchmark_date_candidate".to_string())
                        .build(),
                )
                .build(),
        )
        .await
        .unwrap();
    for hint in ["benchmark_date_candidate", "usage_meter_admin_window"] {
        record(&mut evidence, "candidate", hint, explain(&db, doc! { "aggregate": COLLECTION_NAME, "pipeline": summary_pipeline(&query().validate(now).unwrap()), "cursor": {}, "hint": hint }).await);
    }
    let cache = audit::EventTypeCache::default();
    let start = Instant::now();
    let cold = cache.get(&db).await.unwrap();
    let cold_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    let warm = cache.get(&db).await.unwrap();
    let warm_ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cold, warm);
    evidence["event_type_cache"] =
        json!({ "cold_ms": cold_ms, "warm_ms": warm_ms, "types": cold.len(), "ttl_seconds": 30 });
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join(".claude-brief/admin-query-explain.json");
    std::fs::write(path, serde_json::to_string_pretty(&evidence).unwrap()).unwrap();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn hourly_cost_partitions_preserve_legacy_rounding_and_unknown_masking() {
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("rollup_cost_partitions")
        .await
        .expect("MongoDB required");
    let end = hour(Utc::now()) + chrono::Duration::minutes(17);
    db.collection::<Document>("billing_rate_cache")
        .insert_one(doc! { "_id": "tokens:*", "credits_per_unit_pico": 600_001_i64 })
        .await
        .unwrap();
    for (key, ack, exact, code) in [
        ("a", false, false, "tokens"),
        ("b", false, false, "tokens"),
        ("a", true, false, "tokens"),
        ("c", true, false, "missing"),
        ("d", true, true, "missing"),
    ] {
        let mut row = meter("actor", "owner", "service", 1);
        row.insert(
            "created_at",
            bson::DateTime::from_chrono(end - chrono::Duration::hours(2)),
        );
        row.insert("api_key_id", key);
        row.insert("lago_acked", ack);
        if !ack {
            row.insert("status", "dead_letter");
        }
        row.insert("wallet_id", "wallet");
        row.insert("released", true);
        row.insert("lago_metric_code", code);
        if exact {
            row.insert(
                "funding",
                doc! { "settled": true, "total_charge_micros": 17_i64 },
            );
        }
        insert(&db, row).await;
    }
    // This row stays in the current-hour raw tail. Its display group must
    // combine with the folded "a" / unacked group before truncation: two
    // 0.600001-microcredit quantities yield one microcredit, not two zeros.
    let mut tail = meter("actor", "owner", "service", 1);
    tail.insert(
        "created_at",
        bson::DateTime::from_chrono(end - chrono::Duration::seconds(1)),
    );
    tail.insert("api_key_id", "a");
    tail.insert("lago_acked", false);
    tail.insert("status", "dead_letter");
    tail.insert("wallet_id", "wallet");
    tail.insert("released", true);
    insert(&db, tail).await;
    let params = query().validate(end).unwrap();
    let oracle = aggregate(&db, summary_pipeline(&params)).await.unwrap();
    let expected = stats(&documents(&oracle[0], "totals").unwrap()[0]).unwrap();
    // #1672: retain fractions across display groups; the former 18-micro
    // expectation discarded two 0.600001-micro groups before aggregation.
    assert_eq!(expected.gross_cost_micros, Some(19));
    assert_eq!(expected.gross_cost.unwrap().to_string(), "0.000019400004");
    let before = get_usage(&db, query().validate(end).unwrap())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&before.totals).unwrap(),
        serde_json::to_value(&expected).unwrap()
    );
    while fold_once(&db, end).await.unwrap() > 0 {}
    let after = get_usage(&db, query().validate(end).unwrap())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&after.totals).unwrap(),
        serde_json::to_value(&expected).unwrap()
    );
    db.drop().await.unwrap();
}

/// Production-density seed: 31 days of summaries, with 72h17m of raw rows. Use a disposable
/// replica-set DB via NYXID_TEST_DATABASE_URL. No production data is touched.
#[tokio::test]
#[ignore = "seeds 31 days of summaries and 1.8M raw meters; checks oracle and latency budgets"]
async fn hourly_rollup_production_density_benchmark() {
    use crate::services::billing::usage_rollup::{self, fold_once, hour};
    use serde_json::json;
    use std::time::Instant;
    // Keep a failed benchmark's synthetic data for diagnosis. An explicit
    // nyxid_benchmark_* database in the existing test URI resumes that seed;
    // successful runs always drop it. Other database names are rejected.
    let uri = std::env::var("NYXID_TEST_DATABASE_URL").expect("replica-set test URI required");
    let options = mongodb::options::ClientOptions::parse(uri).await.unwrap();
    let name = options
        .default_database
        .clone()
        .unwrap_or_else(|| format!("nyxid_benchmark_{}", uuid::Uuid::new_v4().simple()));
    assert!(
        name.starts_with("nyxid_benchmark_"),
        "benchmark requires a disposable database name"
    );
    let client = mongodb::Client::with_options(options).unwrap();
    let db = client.database(&name);
    assert!(usage_rollup::supports_transactions(&db).await.unwrap());
    println!("benchmark database: {}", db.name());
    crate::db::ensure_indexes(&db).await.unwrap();
    let metadata = db.collection::<Document>("benchmark_metadata");
    let previous = metadata.find_one(doc! { "_id": "seed" }).await.unwrap();
    let end = previous
        .as_ref()
        .map(|s| s.get_datetime("end").unwrap().to_chrono())
        .unwrap_or_else(|| {
            // Pin comparison runs to one UTC phase: midnight otherwise changes
            // the daily/hourly edge mix independently of the reduction code.
            std::env::var("NYXID_BENCHMARK_ANCHOR")
                .map(|value| {
                    DateTime::parse_from_rfc3339(&value)
                        .unwrap()
                        .with_timezone(&Utc)
                })
                .unwrap_or_else(|_| hour(Utc::now()) + chrono::Duration::minutes(17))
        });
    let first = hour(end) - chrono::Duration::hours(72);
    let actors: Vec<String> = previous
        .as_ref()
        .map(|s| {
            s.get_array("actors")
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_else(|| (0..15).map(|_| uuid::Uuid::new_v4().to_string()).collect());
    if previous.is_none() {
        assert_eq!(
            db.collection::<Document>(COLLECTION_NAME)
                .estimated_document_count()
                .await
                .unwrap(),
            0,
            "partial seed: drop this disposable database before restarting"
        );
        let classes = [
            "user_owned",
            "agent_override_user_owned",
            "nyxid_managed_master",
            "nyxid_platform_oauth_app",
            "node_managed",
            "no_auth",
        ];
        let metrics = [
            "tokens",
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "images",
        ];
        for metric in metrics {
            db.collection::<Document>("billing_rate_cache")
                .insert_one(
                    doc! { "_id": format!("{metric}:*"), "credits_per_unit_pico": 600_001_i64 },
                )
                .await
                .unwrap();
        }
        let seeded = Instant::now();
        for bucket in 0..73 {
            for chunk in 0..5 {
                let mut rows = Vec::with_capacity(5_000);
                for n in 0..5_000 {
                    let i = chunk * 5_000 + n;
                    let at = first
                        + chrono::Duration::hours(bucket)
                        + chrono::Duration::milliseconds(i as i64 * 144);
                    if at >= end {
                        break;
                    }
                    let service = format!("service-{:02}", i % 17);
                    let actor = &actors[i % 15];
                    let mut row = meter(
                        actor,
                        if i % 11 == 0 {
                            &actors[(i + 1) % 15]
                        } else {
                            actor
                        },
                        &service,
                        (i % 90 + 1) as i64,
                    );
                    row.insert("created_at", bson::DateTime::from_chrono(at));
                    row.insert("credential_class", classes[i % 6]);
                    row.insert("metric", metrics[i % 5]);
                    row.insert("lago_metric_code", metrics[i % 5]);
                    row.insert("rollup_pending", true);
                    row.insert("released", true);
                    row.insert("lago_acked", true);
                    row.insert("api_key_id", format!("agent-{}", i % 3));
                    row.insert("token_breakdown", doc! { "prompt_tokens": 23_i64, "completion_tokens": 7_i64, "cached_tokens": 3_i64, "cache_creation_tokens": 1_i64 });
                    if i % 5 == 0 {
                        row.insert(
                            "transaction_id",
                            format!(
                                "{}:component:output",
                                row.get_str("transaction_id").unwrap()
                            ),
                        );
                    }
                    if i % 7 == 0 {
                        row.insert("layer", "resale");
                        row.insert(
                            "transaction_id",
                            format!("{}:resale", row.get_str("billing_request_id").unwrap()),
                        );
                    }
                    if i % 6 != 5 {
                        row.insert("wallet_id", "wallet");
                        if i % 4 != 0 {
                            row.insert("funding", doc! { "settled": true, "total_charge_micros": 123_i64, "wallet_funded_micros": 100_i64, "grant_funded_micros": 13_i64, "allowance_funded_micros": 10_i64 });
                            row.insert("lago_acked", false);
                        }
                    }
                    rows.push(row);
                }
                if !rows.is_empty() {
                    db.collection::<Document>(COLLECTION_NAME)
                        .insert_many(rows)
                        .await
                        .unwrap();
                }
            }
            if bucket % 12 == 11 {
                println!(
                    "seeded {} hours ({:.1}s)",
                    bucket + 1,
                    seeded.elapsed().as_secs_f64()
                );
            }
        }
        for i in 0..125 {
            let mut row = meter(&actors[i % 15], &actors[i % 15], "service-00", 7);
            row.insert(
                "created_at",
                bson::DateTime::from_chrono(end - chrono::Duration::seconds(1)),
            );
            row.insert("rollup_pending", true);
            insert(&db, row).await;
        }
        metadata
            .insert_one(
                doc! { "_id": "seed", "end": bson::DateTime::from_chrono(end), "actors": &actors },
            )
            .await
            .unwrap();
    }
    let fold_explain = db.run_command(doc! { "explain": { "find": COLLECTION_NAME, "filter": usage_rollup::pending_filter(usage_rollup::cutoff(end)), "sort": { "created_at": -1 }, "limit": usage_rollup::BATCH_SIZE }, "verbosity": "executionStats" }).await.unwrap();
    assert!(
        serde_json::to_string(&fold_explain)
            .unwrap()
            .contains("IXSCAN")
    );
    let start = Instant::now();
    let mut folded = db
        .collection::<Document>(COLLECTION_NAME)
        .count_documents(doc! { "rollup_pending": false })
        .await
        .unwrap() as usize;
    loop {
        let count = fold_once(&db, end).await.unwrap();
        if count == 0 {
            break;
        }
        folded += count;
        if folded.is_multiple_of(200_000) {
            println!(
                "folded {folded} rows ({:.1}s)",
                start.elapsed().as_secs_f64()
            );
        }
    }
    let tail = db
        .collection::<Document>(COLLECTION_NAME)
        .count_documents(doc! { "rollup_pending": true })
        .await
        .unwrap() as usize;
    assert_eq!(folded + tail, 1_807_209);
    assert!(
        tail < 1_000,
        "only one minute of production traffic plus 125 live rows stays raw"
    );
    let fold_seconds = previous
        .as_ref()
        .and_then(|s| s.get_f64("fold_seconds").ok())
        .unwrap_or_else(|| start.elapsed().as_secs_f64());
    metadata
        .update_one(
            doc! { "_id": "seed" },
            doc! { "$set": { "fold_seconds": fold_seconds } },
        )
        .await
        .unwrap();
    // Every generated hour repeats the same dimensions and quantities. Copy a
    // completely folded hour for days 4–31; no raw sources are needed there.
    // The oracle below independently groups a raw hour and scales additive
    // measures BEFORE pricing/rounding, never using these summaries as truth.
    let rollups = db.collection::<Document>(crate::models::usage_rollup_hourly::COLLECTION_NAME);
    let template: Vec<Document> = rollups
        .find(doc! { "hour": bson::DateTime::from_chrono(first) })
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let summaries_per_hour = template.len();
    if !previous
        .as_ref()
        .is_some_and(|s| s.get_bool("history_seeded").unwrap_or(false))
    {
        let history_started = Instant::now();
        let mut daily_hours = BTreeMap::<DateTime<Utc>, i64>::new();
        for n in 1..=28 * 24 {
            let at = first - chrono::Duration::hours(n);
            *daily_hours.entry(usage_rollup::day(at)).or_default() += 1;
            let rows: Vec<Document> = template
                .iter()
                .map(|r| {
                    let mut r = r.clone();
                    r.insert("_id", format!("history-{n}-{}", r.get_str("_id").unwrap()));
                    r.insert("hour", bson::DateTime::from_chrono(at));
                    r
                })
                .collect();
            rollups.insert_many(rows).await.unwrap();
            if n % 168 == 0 {
                println!(
                    "seeded {n} historical hours ({:.1}s)",
                    history_started.elapsed().as_secs_f64()
                );
            }
        }
        for (day, hours) in daily_hours {
            usage_rollup::tests::seed_benchmark_day(&db, &template, day, hours).await;
        }
        metadata
            .update_one(
                doc! { "_id": "seed" },
                doc! { "$set": { "history_seeded": true } },
            )
            .await
            .unwrap();
    }
    let hourly_documents = rollups.count_documents(doc! {}).await.unwrap();
    let daily_documents = db
        .collection::<Document>(crate::models::usage_rollup_daily::COLLECTION_NAME)
        .count_documents(doc! {})
        .await
        .unwrap();
    assert_eq!(rollups.count_documents(doc! { "hour": { "$gte": bson::DateTime::from_chrono(hour(end) - chrono::Duration::days(31)), "$lt": bson::DateTime::from_chrono(hour(end)) } }).await.unwrap(), 31 * 24 * summaries_per_hour as u64);
    println!(
        "31-day population: {summaries_per_hour} summaries/full hour; production observed 38 actor×service rows across 14 users/17 services in 2h (~3 metrics, 2 classes, a few models)"
    );
    // The fixture is fully folded into exact mirror fields before timing. Mark
    // the derived data ready so the production benchmark exercises the same
    // plain covered paths used after rollup normalization.
    db.collection::<Document>("billing_migrations")
        .update_one(
            doc! { "_id": crate::services::billing::exact_migration::ROLLUP_MARKER },
            doc! { "$set": { "completed_at": bson::DateTime::now() } },
        )
        .upsert(true)
        .await
        .unwrap();
    let mut measurements = Vec::new();
    let mut failures = Vec::new();
    for (days, budget_ms) in [(1, 500.0), (7, 1_000.0), (31, 2_000.0)] {
        for filter in ["none", "user", "service", "both"] {
            let make_query = || AdminUsageQuery {
                period: (days != 31).then(|| if days == 1 { "24h".into() } else { "7d".into() }),
                from: (days == 31).then(|| (hour(end) - chrono::Duration::days(days)).to_rfc3339()),
                to: (days == 31).then(|| hour(end).to_rfc3339()),
                user: matches!(filter, "user" | "both").then(|| actors[0].clone()),
                service: matches!(filter, "service" | "both").then(|| "service-00".into()),
                ..Default::default()
            };
            let params = make_query().validate(end).unwrap();
            // The oracle intentionally has a generous bound: this is exactly
            // the slow raw scan being replaced, not an endpoint SLA assertion.
            let mut oracle_pipeline = summary_pipeline(&params);
            let old_hours = (first - params.window.from).num_hours().max(0);
            if old_hours > 0 {
                let mut template_filter = meter_filter(&params, true);
                template_filter.insert("created_at", doc! { "$gte": bson::DateTime::from_chrono(first), "$lt": bson::DateTime::from_chrono(first + chrono::Duration::hours(1)) });
                let mut scale = doc! { "_id": 1 };
                let mut combine = doc! { "_id": "$_id" };
                for field in usage_rollup::MEASURES
                    .iter()
                    .filter(|f| **f != "rows_folded")
                {
                    scale.insert(
                        *field,
                        doc! { "$multiply": [format!("${field}"), old_hours] },
                    );
                    combine.insert(*field, doc! { "$sum": format!("${field}") });
                }
                oracle_pipeline.splice(3..3, [
                    doc! { "$unionWith": { "coll": COLLECTION_NAME, "pipeline": [
                        { "$match": template_filter }, meter_flags(), { "$group": meter_group(true) }, { "$project": scale },
                    ] } },
                    doc! { "$group": combine },
                ]);
            }
            let oracle: Vec<Document> = db
                .collection::<Document>(COLLECTION_NAME)
                .aggregate(oracle_pipeline)
                .max_time(Duration::from_secs(180))
                .allow_disk_use(true)
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            let expected = documents(&oracle[0], "totals")
                .unwrap()
                .first()
                .map(stats)
                .transpose()
                .unwrap()
                .unwrap_or_default();
            let mut ms = Vec::new();
            for _ in 0..5 {
                let started = Instant::now();
                let actual = get_usage(&db, make_query().validate(end).unwrap())
                    .await
                    .unwrap();
                ms.push(started.elapsed().as_secs_f64() * 1_000.0);
                assert_eq!(
                    serde_json::to_value(&actual.totals).unwrap(),
                    serde_json::to_value(&expected).unwrap(),
                    "{days} days / {filter}"
                );
            }
            ms.sort_by(f64::total_cmp);
            let state = usage_rollup::state(&db).await.unwrap();
            let pipeline = fast_pipeline(
                &params,
                cached_rates(&db).await.unwrap(),
                Document::new(),
                state.as_ref().and_then(|s| s.folded_before),
                state.as_ref().is_some_and(|s| s.daily_ready),
                crate::services::billing::exact_migration::rollup_ready(&db)
                    .await
                    .unwrap(),
            );
            let explain = db
                .run_command(doc! {
                    "explain": {
                        "aggregate": COLLECTION_NAME, "pipeline": pipeline, "cursor": {},
                        "hint": usage_rollup::PENDING_INDEX,
                    },
                    "verbosity": "executionStats",
                })
                .await
                .unwrap();
            let mut docs = 0_i64;
            let mut keys = 0_i64;
            fn examined(value: &Bson, docs: &mut i64, keys: &mut i64) {
                match value {
                    Bson::Document(d) => {
                        if let Some(v) = d.get("totalDocsExamined") {
                            *docs += match v {
                                Bson::Int32(n) => i64::from(*n),
                                Bson::Int64(n) => *n,
                                _ => 0,
                            };
                        }
                        if let Some(v) = d.get("totalKeysExamined") {
                            *keys += match v {
                                Bson::Int32(n) => i64::from(*n),
                                Bson::Int64(n) => *n,
                                _ => 0,
                            };
                        }
                        // SBE repeats these totals in nested execution stages.
                        // Count each cursor's executionStats once, not its
                        // child-stage copies as additional collection reads.
                        if d.contains_key("totalDocsExamined") {
                            return;
                        }
                        for (_, value) in d {
                            examined(value, docs, keys);
                        }
                    }
                    Bson::Array(a) => {
                        for value in a {
                            examined(value, docs, keys);
                        }
                    }
                    _ => (),
                }
            }
            examined(&Bson::Document(explain.clone()), &mut docs, &mut keys);
            println!(
                "{days}d {filter}: p50 {:.1}ms, max {:.1}ms, docs {docs}, keys {keys}",
                ms[2], ms[4]
            );
            measurements.push(json!({ "days": days, "filter": filter, "from": params.window.from, "to": params.window.to, "p50_ms": ms[2], "max_ms": ms[4], "docs_examined": docs, "keys_examined": keys, "oracle_equal": true, "explain": explain }));
            // Save evidence before asserting, so failed performance runs remain
            // inspectable and can guide optimization.
            let evidence = json!({ "population_days": 31, "hourly_documents": hourly_documents, "daily_documents": daily_documents, "summaries_per_full_hour": summaries_per_hour, "direct_history_hours": 28 * 24, "production_observed": "38 actor×service rows across 14 users and 17 services in 2h; ~3 metrics, 2 classes, a few models (not an upper bound)", "rows": folded + tail, "tail_rows": tail, "effective_backfill_rows_per_second": folded as f64 / fold_seconds * 0.75, "users": 15, "services": 17, "credential_classes": 6, "metrics": 5, "fold_seconds": fold_seconds, "fold_rows_per_second": folded as f64 / fold_seconds, "fold_explain": fold_explain, "measurements": measurements });
            std::fs::write(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .unwrap()
                    .join(".claude-brief/allowance-bundles-usage-benchmark.json"),
                serde_json::to_string_pretty(&evidence).unwrap(),
            )
            .unwrap();
            // The generator has one display partition per summary. Neither
            // tier should fetch documents, including Mongo's natural actor/owner
            // OR plan (forcing one index for that OR would disable coverage).
            assert_eq!(
                docs,
                if days == 31 { 0 } else { tail as i64 },
                "summary reductions must be covered: {days}d {filter}"
            );
            if days == 1 {
                assert!(
                    docs < 5_000,
                    "24h must examine tail-scale documents, got {docs}"
                );
            }
            if ms[2] >= budget_ms {
                failures.push(format!(
                    "{days}d {filter}: {:.1}ms exceeds {budget_ms}ms",
                    ms[2]
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "latency budgets exceeded: {failures:?}"
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn persistently_active_standalone_batch_returns_unvalidated_success_within_bound() {
    use crate::models::usage_rollup_state::{COLLECTION_NAME as STATE, STATE_ID};
    use crate::services::billing::usage_rollup;
    let db = connect_test_database("usage_active_standalone")
        .await
        .unwrap();
    usage_rollup::ensure_indexes(&db).await.unwrap();
    let now = usage_rollup::hour(Utc::now()) + chrono::Duration::minutes(17);
    let mut row = meter("actor", "owner", "service", 10);
    row.insert(
        "created_at",
        bson::DateTime::from_chrono(now - chrono::Duration::minutes(2)),
    );
    insert(&db, row).await;
    usage_rollup::fold_once(&db, now).await.unwrap();
    let increment = db
        .collection::<Document>(crate::models::usage_rollup_hourly::COLLECTION_NAME)
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    db.collection::<Document>(STATE).update_one(doc! { "_id": STATE_ID }, doc! { "$set": { "batch": {
        "sequence": 2_i64, "row_ids": ["in-flight"], "increments": [increment], "claimed_at": bson::DateTime::from_chrono(now),
    } } }).await.unwrap();
    let params = query().validate(now).unwrap();
    let (result, freshness) = tokio::time::timeout(
        Duration::from_secs(2),
        fast_aggregate_with_mode(&db, &params, false),
    )
    .await
    .expect("bounded retries must finish well before the request guard")
    .unwrap();
    assert!(!freshness.validated);
    assert_eq!(
        stats(&documents(&result, "totals").unwrap()[0])
            .unwrap()
            .events,
        1
    );
    if !usage_rollup::supports_transactions(&db).await.unwrap() {
        // The same regression is also run against a real standalone mongod:
        // exercise authorization, the production topology decision, enrichment,
        // and the actual HTTP handler instead of only the aggregation helper.
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        let uid = uuid::Uuid::new_v4().to_string();
        let mut user = test_user(&uid, UserType::Person);
        user.is_admin = true;
        user.role_ids.push(
            crate::services::role_service::get_platform_role_ids(&db)
                .await
                .unwrap()
                .admin,
        );
        db.collection::<crate::models::user::User>("users")
            .insert_one(user)
            .await
            .unwrap();
        let response = tokio::time::timeout(
            Duration::from_secs(2),
            crate::handlers::admin_usage::get_usage(
                axum::extract::State(test_app_state(db.clone())),
                test_auth_user(&uid),
                crate::telemetry::TelemetryContext::default(),
                axum::extract::Query(query()),
            ),
        )
        .await
        .expect("standalone HTTP read must be bounded")
        .unwrap();
        assert!(!response.0.freshness.validated);
        assert_eq!(
            response.into_response().status(),
            axum::http::StatusCode::OK
        );
    }
    assert!(
        usage_rollup::state(&db)
            .await
            .unwrap()
            .unwrap()
            .batch
            .is_some()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn hourly_integer_cost_reduction_is_exact_below_saturation_and_clamps_overflow() {
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("usage_hourly_integer_costs")
        .await
        .unwrap();
    let now = hour(Utc::now()) + chrono::Duration::minutes(17);
    for (service, first, second, expected) in [
        ("above-double-precision", 1_i64 << 53, 1, (1_i64 << 53) + 1),
        ("near-max", i64::MAX - 17, 7, i64::MAX - 10),
        ("overflow", i64::MAX - 17, 30, i64::MAX),
    ] {
        for (hours, amount) in [(2, first), (1, second)] {
            let mut row = meter("actor", "owner", service, 1);
            row.insert(
                "created_at",
                bson::DateTime::from_chrono(now - chrono::Duration::hours(hours)),
            );
            row.insert("wallet_id", "wallet");
            row.insert("released", true);
            row.insert("lago_acked", false);
            row.insert(
                "funding",
                doc! { "settled": true, "total_charge_micros": amount, "wallet_funded_micros": amount },
            );
            insert(&db, row).await;
        }
        let oracle = aggregate(&db, summary_pipeline(&query().validate(now).unwrap()))
            .await
            .unwrap();
        while fold_once(&db, now).await.unwrap() > 0 {}
        let actual = get_usage(&db, query().validate(now).unwrap())
            .await
            .unwrap();
        let service_row = actual
            .by_service
            .iter()
            .find(|row| row.service.service_slug.as_deref() == Some(service))
            .unwrap();
        assert_eq!(service_row.usage.gross_cost_micros, Some(expected));
        assert_eq!(service_row.usage.wallet_cost_micros, Some(expected));
        assert_eq!(
            serde_json::to_value(&actual.totals).unwrap(),
            serde_json::to_value(stats(&documents(&oracle[0], "totals").unwrap()[0]).unwrap())
                .unwrap()
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn daily_hourly_edges_and_tail_match_raw_summary_and_ranking() {
    use crate::services::billing::usage_rollup::{self, day, fold_once};
    let db = connect_test_database("usage_daily_parity").await.unwrap();
    usage_rollup::ensure_indexes(&db).await.unwrap();
    let end = day(Utc::now()) + chrono::Duration::hours(17) + chrono::Duration::minutes(17);
    let first = day(end) - chrono::Duration::days(8);
    let actors = [
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    ];
    db.collection::<Document>("billing_rate_cache")
        .insert_one(doc! { "_id": "tokens:*", "credits_per_unit_pico": 600_001_i64 })
        .await
        .unwrap();
    let mut rows = vec![];
    for day in 0..9 {
        for hour in [0, 1, 6, 12, 23] {
            let at = first + chrono::Duration::days(day) + chrono::Duration::hours(hour);
            if at >= end {
                continue;
            }
            for n in 0..12 {
                let mut row = meter(
                    &actors[n % 2],
                    &actors[(n / 2) % 2],
                    if n % 3 == 0 { "other" } else { "service" },
                    1,
                );
                row.insert(
                    "created_at",
                    bson::DateTime::from_chrono(at + chrono::Duration::minutes(n as i64)),
                );
                row.insert("api_key_id", format!("key-{}", n % 3));
                row.insert("wallet_id", "wallet");
                row.insert("released", true);
                row.insert("lago_acked", n % 4 != 0);
                if n % 4 == 0 {
                    row.insert("status", "dead_letter");
                }
                if n % 3 == 0 {
                    row.insert("funding", doc! { "settled": true, "total_charge_micros": 17_i64, "wallet_funded_micros": 9_i64, "grant_funded_micros": 5_i64, "allowance_funded_micros": 3_i64 });
                }
                if n % 5 == 0 {
                    row.insert("lago_metric_code", "missing");
                }
                if n % 7 == 0 {
                    row.insert("layer", "resale");
                }
                rows.push(row);
            }
        }
    }
    let mut live = meter(&actors[0], &actors[1], "service", 7);
    live.insert(
        "created_at",
        bson::DateTime::from_chrono(end - chrono::Duration::seconds(1)),
    );
    rows.push(live);
    db.collection::<Document>(COLLECTION_NAME)
        .insert_many(rows)
        .await
        .unwrap();
    while fold_once(&db, end).await.unwrap() > 0 {}
    assert!(usage_rollup::state(&db).await.unwrap().unwrap().daily_ready);
    // Compare the complete raw reductions (not just totals), including cost
    // partitions crossing daily/hourly/live sources, custom edges and paging.
    let canonical = |rows: Vec<Document>| -> BTreeMap<String, serde_json::Value> {
        rows.into_iter()
            .map(|r| {
                (
                    serde_json::to_string(id(&r).unwrap()).unwrap(),
                    serde_json::to_value(stats(&r).unwrap()).unwrap(),
                )
            })
            .collect()
    };
    for (from, to) in [
        (first, end),
        (first + chrono::Duration::hours(6), end),
        (
            first + chrono::Duration::minutes(5),
            end - chrono::Duration::hours(25),
        ),
        (first, first + chrono::Duration::days(1)),
        (
            first + chrono::Duration::minutes(2),
            first + chrono::Duration::minutes(9),
        ),
    ] {
        for user in [None, Some(actors[0].clone())] {
            for service in [None, Some("service".to_owned())] {
                let params = AdminUsageQuery {
                    from: Some(from.to_rfc3339()),
                    to: Some(to.to_rfc3339()),
                    user: user.clone(),
                    service,
                    sort: Some("cost".into()),
                    per_page: Some(2),
                    ..Default::default()
                }
                .validate(end)
                .unwrap();
                let raw = aggregate(&db, summary_pipeline(&params)).await.unwrap();
                let (fast, freshness) = fast_aggregate(&db, &params).await.unwrap();
                assert!(freshness.validated);
                for field in ["totals", "services", "classes", "service_classes"] {
                    assert_eq!(
                        canonical(documents(&fast, field).unwrap()),
                        canonical(documents(&raw[0], field).unwrap()),
                        "{field} {from}..{to}"
                    );
                }
                let raw_rank = aggregate(&db, ranking_pipeline(&params)).await.unwrap();
                assert_eq!(
                    documents(&fast, "ranking")
                        .unwrap()
                        .iter()
                        .map(|r| id(r).unwrap())
                        .collect::<Vec<_>>(),
                    documents(&raw_rank[0], "ranking")
                        .unwrap()
                        .iter()
                        .map(|r| id(r).unwrap())
                        .collect::<Vec<_>>()
                );
                assert_eq!(
                    canonical(documents(&fast, "ranking").unwrap()),
                    canonical(documents(&raw_rank[0], "ranking").unwrap())
                );
                assert_eq!(
                    documents(&fast, "total").unwrap(),
                    documents(&raw_rank[0], "total").unwrap()
                );
            }
        }
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn hourly_and_daily_reductions_have_covering_indexes() {
    use crate::services::billing::usage_rollup::{self, day, fold_once};
    let db = connect_test_database("usage_daily_covering").await.unwrap();
    usage_rollup::ensure_indexes(&db).await.unwrap();
    let end = day(Utc::now());
    let mut row = meter("actor", "owner", "service", 1);
    row.insert(
        "created_at",
        bson::DateTime::from_chrono(end - chrono::Duration::hours(2)),
    );
    insert(&db, row).await;
    fold_once(&db, end).await.unwrap();
    for (collection, bucket) in [
        (crate::models::usage_rollup_hourly::COLLECTION_NAME, "hour"),
        (crate::models::usage_rollup_daily::COLLECTION_NAME, "day"),
    ] {
        // Flat Decimal128 mirrors use covered index slots after normalization.
        for index in [
            "usage_rollup_reduce_window_exact_v6",
            "usage_rollup_reduce_actor_exact_v6",
            "usage_rollup_reduce_owner_exact_v6",
        ] {
            let mut group = doc! { "_id": "$single_display_key" };
            for field in usage_rollup::MEASURES
                .iter()
                .filter(|f| **f != "rows_folded")
            {
                let amount = if COST_FIELDS.contains(field) || *field == "legacy_grant_cost" {
                    rollup_credit_expr(field, true)
                } else {
                    Bson::String(format!("${field}"))
                };
                group.insert(*field, doc! { "$sum": amount });
            }
            let mut filter = doc! { bucket: { "$gte": bson::DateTime::from_chrono(end - chrono::Duration::days(1)), "$lt": bson::DateTime::from_chrono(end) }, "single_display_key": { "$ne": null } };
            match index {
                "usage_rollup_reduce_actor_exact_v6" => {
                    filter.insert("actor", "actor");
                }
                "usage_rollup_reduce_owner_exact_v6" => {
                    filter.insert("owner", "owner");
                }
                _ => (),
            }
            let explain = db.run_command(doc! { "explain": { "aggregate": collection, "pipeline": [{ "$match": filter }, { "$group": group }], "hint": index, "cursor": {} }, "verbosity": "executionStats" }).await.unwrap();
            fn covered(value: &Bson) -> bool {
                match value {
                    Bson::Document(d) if d.contains_key("totalDocsExamined") => {
                        d.get_i32("totalDocsExamined")
                            .ok()
                            .map(i64::from)
                            .or_else(|| d.get_i64("totalDocsExamined").ok())
                            == Some(0)
                    }
                    Bson::Document(d) => d.values().any(covered),
                    Bson::Array(a) => a.iter().any(covered),
                    _ => false,
                }
            }
            assert!(
                covered(&explain.clone().into()),
                "{collection} / {index}: {explain}"
            );
            assert!(serde_json::to_string(&explain).unwrap().contains("IXSCAN"));
            assert!(
                !serde_json::to_string(&explain)
                    .unwrap()
                    .contains("traverseP"),
                "flat cost mirrors must use index slots without object traversal"
            );
        }
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn analytics_conserves_top_other_and_buckets_before_and_after_folding() {
    use super::analytics::{AnalyticsQuery, get_analytics};
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("usage_analytics_fold").await.unwrap();
    let now = hour(Utc::now());
    let actor = uuid::Uuid::new_v4().to_string();
    let owner = uuid::Uuid::new_v4().to_string();
    db.collection::<Document>("downstream_services")
        .insert_many([
            doc! { "_id": "svc-12", "slug": "svc-12", "name": "Shared name" },
            doc! { "_id": "svc-11", "slug": "svc-11", "name": "Shared name" },
            doc! { "_id": "svc-10", "slug": "svc-10", "name": "Other" },
        ])
        .await
        .unwrap();
    for i in 1..=12 {
        let mut row = meter(&actor, &owner, &format!("svc-{i:02}"), i * 10);
        row.insert(
            "created_at",
            bson::DateTime::from_chrono(now - chrono::Duration::hours(i)),
        );
        row.insert("wallet_id", "wallet");
        row.insert("funding", doc! { "total_charge_micros": i * 100, "wallet_funded_micros": i * 100, "grant_funded_micros": 0_i64, "allowance_funded_micros": 0_i64 });
        insert(&db, row).await;
    }
    let q = || AnalyticsQuery {
        from: Some((now - chrono::Duration::hours(24)).to_rfc3339()),
        to: Some(now.to_rfc3339()),
        actors: Some(actor.clone()),
        owners: Some(owner.clone()),
        top: Some(5),
        ..Default::default()
    };
    for folded in [false, true] {
        if folded {
            fold_once(&db, now).await.unwrap();
        }
        let result = get_analytics(&db, q().validate(now).unwrap())
            .await
            .unwrap();
        assert_eq!(result.total, Some(7800));
        assert_eq!(result.points.len(), 24);
        assert_eq!(
            result.points.iter().map(|p| p.value.unwrap()).sum::<i64>(),
            7800
        );
        assert_eq!(result.slices.len(), 6);
        assert_eq!(result.series.len(), 6);
        assert_eq!(result.slices[0].label, "Shared name (svc-12)");
        assert_eq!(result.slices[1].label, "Shared name (svc-11)");
        assert_eq!(result.slices[2].label, "Other (svc-10)");
        assert_eq!(
            result.slices.iter().map(|s| &s.label).collect::<Vec<_>>(),
            result.series.iter().map(|s| &s.label).collect::<Vec<_>>()
        );
        assert_eq!(
            result
                .series
                .iter()
                .flat_map(|s| &s.points)
                .map(|p| p.value.unwrap())
                .sum::<i64>(),
            7800
        );
        for (index, total) in result.points.iter().enumerate() {
            assert_eq!(
                result
                    .series
                    .iter()
                    .map(|s| s.points[index].value.unwrap())
                    .sum::<i64>(),
                total.value.unwrap()
            );
        }
        assert_eq!(
            result.slices.iter().map(|p| p.value.unwrap()).sum::<i64>(),
            7800
        );
        assert!(result.slices.last().unwrap().is_other);
        assert_eq!(result.slices.last().unwrap().value, Some(2800));
        for (actors, owners, expected) in [
            (actor.clone(), owner.clone(), 2300),
            (owner.clone(), owner.clone(), 0),
            (actor.clone(), actor.clone(), 0),
        ] {
            let chart = get_analytics(
                &db,
                AnalyticsQuery {
                    services: Some("svc-11,svc-12".into()),
                    actors: Some(actors.clone()),
                    owners: Some(owners.clone()),
                    ..q()
                }
                .validate(now)
                .unwrap(),
            )
            .await
            .unwrap();
            let list = get_usage(
                &db,
                AdminUsageQuery {
                    from: q().from,
                    to: q().to,
                    services: Some("svc-11,svc-12".into()),
                    actors: Some(actors),
                    owners: Some(owners),
                    ..Default::default()
                }
                .validate(now)
                .unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(chart.total, Some(expected));
            assert_eq!(
                serde_json::to_value(chart.totals).unwrap(),
                serde_json::to_value(list.totals).unwrap()
            );
        }
        let empty = AnalyticsQuery {
            actors: Some(owner.clone()),
            ..q()
        };
        assert_eq!(
            get_analytics(&db, empty.validate(now).unwrap())
                .await
                .unwrap()
                .totals
                .requests,
            0
        );
        let one = AnalyticsQuery {
            services: Some("svc-12".into()),
            ..q()
        };
        assert_eq!(
            get_analytics(&db, one.validate(now).unwrap())
                .await
                .unwrap()
                .total,
            Some(1200)
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn analytics_preserves_unknown_cost_gaps_and_aggregate_population() {
    use super::analytics::{AnalyticsQuery, get_analytics};
    let db = connect_test_database("usage_analytics_unknown")
        .await
        .unwrap();
    let actor = uuid::Uuid::new_v4().to_string();
    let mut row = meter(&actor, &actor, "unknown", 500);
    row.insert("wallet_id", "missing-rate");
    insert(&db, row).await;
    let result = get_analytics(
        &db,
        AnalyticsQuery {
            top: Some(0),
            ..Default::default()
        }
        .validate(Utc::now())
        .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(result.total, None);
    assert_eq!(result.slices.len(), 1);
    assert_eq!(result.slices[0].label, "All usage");
    assert_eq!(result.slices[0].value, None);
    assert_eq!(
        result.points.iter().filter(|p| p.value.is_none()).count(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn analytics_daily_and_hourly_series_match_across_rollup_sources() {
    use super::analytics::{AnalyticsQuery, get_analytics};
    use crate::services::billing::usage_rollup::{day, fold_once};
    let db = connect_test_database("usage_analytics_daily")
        .await
        .unwrap();
    let now = day(Utc::now()) + chrono::Duration::hours(17);
    let actor = uuid::Uuid::new_v4().to_string();
    for hours in [1, 4, 18, 26, 31, 50, 57, 72, 80] {
        let mut row = meter(&actor, &actor, "daily-service", 10);
        row.insert(
            "created_at",
            bson::DateTime::from_chrono(now - chrono::Duration::hours(hours)),
        );
        row.insert("wallet_id", "wallet");
        row.insert("funding", doc! { "total_charge_micros": hours * 10, "wallet_funded_micros": hours * 10, "grant_funded_micros": 0_i64, "allowance_funded_micros": 0_i64 });
        insert(&db, row).await;
    }
    let mut before = Vec::new();
    for hours in [24, 96] {
        let query = || AnalyticsQuery {
            from: Some(
                (now - chrono::Duration::hours(hours) + chrono::Duration::minutes(12)).to_rfc3339(),
            ),
            to: Some(now.to_rfc3339()),
            ..Default::default()
        };
        let response = get_analytics(&db, query().validate(now).unwrap())
            .await
            .unwrap();
        before.push((
            hours,
            serde_json::to_value(&response.series).unwrap(),
            response.total,
        ));
    }
    while fold_once(&db, now).await.unwrap() > 0 {}
    for (hours, expected, total) in before {
        let params = AnalyticsQuery {
            from: Some(
                (now - chrono::Duration::hours(hours) + chrono::Duration::minutes(12)).to_rfc3339(),
            ),
            to: Some(now.to_rfc3339()),
            ..Default::default()
        }
        .validate(now)
        .unwrap();
        let response = get_analytics(&db, params).await.unwrap();
        assert_eq!(serde_json::to_value(&response.series).unwrap(), expected);
        assert_eq!(response.total, total);
        assert_eq!(
            response
                .points
                .iter()
                .map(|p| p.value.unwrap())
                .sum::<i64>(),
            total.unwrap()
        );
    }
    db.drop().await.unwrap();
}

#[test]
fn analytics_rejects_unbounded_and_malformed_queries() {
    use super::analytics::AnalyticsQuery;
    assert_eq!(
        AnalyticsQuery {
            top: Some(20),
            ..Default::default()
        }
        .validate(Utc::now())
        .unwrap()
        .analytics
        .unwrap()
        .top,
        20
    );
    for query in [
        AnalyticsQuery {
            interval: Some("minute".into()),
            ..Default::default()
        },
        AnalyticsQuery {
            top: Some(100),
            ..Default::default()
        },
        AnalyticsQuery {
            actors: Some("not-an-id".into()),
            ..Default::default()
        },
        AnalyticsQuery {
            owners: Some("".into()),
            ..Default::default()
        },
        AnalyticsQuery {
            services: Some(vec!["service"; 21].join(",")),
            ..Default::default()
        },
        AnalyticsQuery {
            measure: Some("$where".into()),
            ..Default::default()
        },
        AnalyticsQuery {
            breakdown: Some("password".into()),
            ..Default::default()
        },
    ] {
        assert!(query.validate(Utc::now()).is_err());
    }
}

#[tokio::test]
async fn analytics_calendar_intervals_and_token_measures_conserve_folded_usage() {
    use super::analytics::{AnalyticsQuery, get_analytics};
    use crate::services::billing::usage_rollup::fold_once;
    use chrono::{Datelike, Timelike};
    let db = connect_test_database("usage_calendar").await.unwrap();
    let parse = |date: &str| {
        DateTime::parse_from_rfc3339(date)
            .unwrap()
            .with_timezone(&Utc)
    };
    let now = parse("2024-03-02T01:00:00Z");
    let actor = uuid::Uuid::new_v4().to_string();
    for (index, date) in [
        "2024-02-25T23:30:00Z",
        "2024-02-29T23:30:00Z",
        "2024-03-01T00:30:00Z",
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = meter(&actor, &actor, "calendar-service", 100);
        row.insert("created_at", bson::DateTime::from_chrono(parse(date)));
        row.insert(
            "credential_class",
            if index == 0 {
                "nyxid_managed_master"
            } else {
                "user_owned"
            },
        );
        row.insert("token_breakdown", doc! { "prompt_tokens": 80_i64, "completion_tokens": 20_i64, "cached_tokens": 30_i64, "cache_creation_tokens": 5_i64 });
        row.insert(
            "image_tokens",
            doc! { "input_tokens": 50_i64, "output_tokens": 10_i64 },
        );
        row.insert("wallet_id", "wallet");
        row.insert("funding", doc! { "total_charge_micros": 100_i64, "wallet_funded_micros": 100_i64, "grant_funded_micros": 0_i64, "allowance_funded_micros": 0_i64 });
        insert(&db, row).await;
    }
    for folded in [false, true] {
        if folded {
            while fold_once(&db, now).await.unwrap() > 0 {}
        }
        for interval in ["hour", "day", "week", "month"] {
            for (measure, expected) in [
                ("cost", 300),
                ("requests", 3),
                ("events", 3),
                ("exact_cost_events", 3),
                ("legacy_cost_events", 0),
                ("unknown_cost_events", 0),
                ("prompt_tokens", 240),
                ("completion_tokens", 60),
                ("total_tokens", 300),
                ("cached_tokens", 90),
                ("cache_creation_tokens", 15),
                ("image_input_tokens", 150),
                ("image_output_tokens", 30),
            ] {
                let response = get_analytics(
                    &db,
                    AnalyticsQuery {
                        from: Some("2024-02-25T23:15:00Z".into()),
                        to: Some(now.to_rfc3339()),
                        measure: Some(measure.into()),
                        interval: Some(interval.into()),
                        breakdown: Some("credential_class".into()),
                        ..Default::default()
                    }
                    .validate(now)
                    .unwrap(),
                )
                .await
                .unwrap();
                assert_eq!(
                    response.total,
                    Some(expected),
                    "{interval}/{measure}/{folded}"
                );
                assert_eq!(
                    response
                        .points
                        .iter()
                        .map(|p| p.value.unwrap())
                        .sum::<i64>(),
                    expected
                );
                assert_eq!(
                    response
                        .slices
                        .iter()
                        .map(|s| s.value.unwrap())
                        .sum::<i64>(),
                    expected
                );
                assert!(response.slices.iter().all(|s| {
                    ["User's own key (BYOK)", "NyxID platform key"].contains(&s.label.as_str())
                }));
                for (i, point) in response.points.iter().enumerate() {
                    assert_eq!(
                        point.value,
                        Some(
                            response
                                .series
                                .iter()
                                .map(|s| s.points[i].value.unwrap())
                                .sum()
                        )
                    );
                    assert!(point.bucket < now);
                    if interval == "week" {
                        assert_eq!(point.bucket.weekday().num_days_from_monday(), 0);
                    }
                    if interval == "month" {
                        assert_eq!(point.bucket.day(), 1);
                    }
                    if interval != "hour" {
                        assert_eq!(point.bucket.hour(), 0);
                    }
                }
            }
        }
    }
    let feb = get_analytics(
        &db,
        AnalyticsQuery {
            from: Some("2024-02-01T00:00:00Z".into()),
            to: Some("2024-03-01T00:00:00Z".into()),
            interval: Some("month".into()),
            ..Default::default()
        }
        .validate(now)
        .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(feb.points.len(), 1);
    assert_eq!(feb.total, Some(200));
    assert_eq!(feb.points[0].bucket, parse("2024-02-01T00:00:00Z"));
    let three_months = get_analytics(
        &db,
        AnalyticsQuery {
            from: Some("2024-01-31T01:00:00Z".into()),
            to: Some(now.to_rfc3339()),
            interval: Some("month".into()),
            ..Default::default()
        }
        .validate(now)
        .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(three_months.total, Some(300));
    assert_eq!(
        three_months
            .points
            .iter()
            .map(|p| (p.bucket, p.value))
            .collect::<Vec<_>>(),
        vec![
            (parse("2024-01-01T00:00:00Z"), Some(0)),
            (parse("2024-02-01T00:00:00Z"), Some(200)),
            (parse("2024-03-01T00:00:00Z"), Some(100)),
        ]
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn pico_costs_retain_472_micros_across_raw_rollup_api_and_analytics() {
    use crate::models::credits::Credits;
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("exact_472_micro_rollup")
        .await
        .unwrap();
    let end = hour(Utc::now()) + chrono::Duration::minutes(17);
    let actor = uuid::Uuid::new_v4().to_string();
    let mut rows = Vec::new();
    for index in 0..590 {
        let quantity = if index == 589 { 202_051 } else { 200_881 };
        let amount = Credits::from_pico(800_000)
            .unwrap()
            .checked_mul(quantity)
            .unwrap();
        let mut row = meter(&actor, &actor, "exact-cache", quantity);
        row.insert(
            "created_at",
            bson::DateTime::from_chrono(end - chrono::Duration::hours(2)),
        );
        row.insert("wallet_id", "wallet");
        row.insert("released", true);
        // Exact credits belong under unit-free keys; the former fixture used
        // the unreleased Decimal128-credits-under-micros format. Keep the oracle.
        row.insert(
            "funding",
            doc! { "settled": true, "total_charge": amount, "grant_funded": amount,
            "wallet_funded": Credits::ZERO, "allowance_funded": Credits::ZERO },
        );
        rows.push(row);
    }
    db.collection::<Document>(COLLECTION_NAME)
        .insert_many(rows)
        .await
        .unwrap();
    let expected: Credits = "94.816768".parse().unwrap();
    for folded in [false, true] {
        if folded {
            while fold_once(&db, end).await.unwrap() > 0 {}
            // Exercise the normalized covering reduction as well as raw costs.
            crate::services::billing::exact_migration::run(&db)
                .await
                .unwrap();
        }
        let report = get_usage(&db, query().validate(end).unwrap())
            .await
            .unwrap();
        assert_eq!(report.totals.gross_cost, Some(expected));
        assert_eq!(report.totals.gross_cost_micros, Some(94_816_768));
        let params = analytics::AnalyticsQuery {
            measure: Some("cost".into()),
            ..Default::default()
        }
        .validate(end)
        .unwrap();
        let report = analytics::get_analytics(&db, params).await.unwrap();
        assert_eq!(report.exact_total, Some(expected));
    }
    let response = crate::handlers::billing::get_usage(
        axum::extract::State(test_app_state(db.clone())),
        test_auth_user(&actor),
        axum::extract::Query(crate::handlers::billing::UsageQuery {
            owner_id: None,
            machine_id: None,
            job_id: None,
            period: None,
            bucket: None,
            ..Default::default()
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(response.totals.estimated_credits, Some(expected));
    assert_eq!(response.totals.estimated_credits_micros, Some(94_816_768));
    // Before #1672, truncating each of these 590 rows dropped 472 microcredits.
    assert_eq!(expected.legacy_micros().unwrap() - 94_816_296, 472);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn exact_cost_ranking_orders_decimal_values_before_and_after_folding() {
    use crate::models::credits::Credits;
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("exact_cost_ranking").await.unwrap();
    let end = hour(Utc::now()) + chrono::Duration::minutes(17);
    let actor = uuid::Uuid::new_v4().to_string();
    for (service, cost) in [
        ("a-nine", "9"),
        ("z-nine-plus-pico", "9.000000000001"),
        ("ten", "10"),
        ("one", "1"),
    ] {
        let mut row = meter(&actor, &actor, service, 1);
        let amount: Credits = cost.parse().unwrap();
        row.insert(
            "created_at",
            bson::DateTime::from_chrono(end - chrono::Duration::hours(2)),
        );
        row.insert("wallet_id", "wallet");
        row.insert("released", true);
        row.insert(
            "funding",
            doc! {
                "settled": true, "total_charge": amount, "wallet_funded": amount,
                "grant_funded": Credits::ZERO, "allowance_funded": Credits::ZERO,
            },
        );
        insert(&db, row).await;
    }
    for folded in [false, true] {
        if folded {
            while fold_once(&db, end).await.unwrap() > 0 {}
        }
        let params = AdminUsageQuery {
            sort: Some("cost".into()),
            ..query()
        }
        .validate(end)
        .unwrap();
        let report = get_usage(&db, params).await.unwrap();
        assert_eq!(
            report
                .ranking
                .iter()
                .map(|row| row.service.service_slug.as_deref().unwrap())
                .collect::<Vec<_>>(),
            ["ten", "z-nine-plus-pico", "a-nine", "one"]
        );
        assert_eq!(
            report.totals.gross_cost.unwrap().to_string(),
            "29.000000000001"
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_credit_mirrors_preserve_legacy_scale_and_explicit_null() {
    use crate::models::credits::Credits;
    use crate::services::billing::usage_rollup;
    let db = connect_test_database("covered_credit_presence")
        .await
        .unwrap();
    usage_rollup::ensure_indexes(&db).await.unwrap();
    let collection = db.collection::<Document>(crate::models::usage_rollup_hourly::COLLECTION_NAME);
    let at = usage_rollup::hour(Utc::now());
    let old = "99".parse::<bson::Decimal128>().unwrap();
    for (name, costs) in [
        ("legacy", doc! { "gross_cost_micros": old }),
        (
            "null",
            doc! { "gross_cost": Bson::Null, "gross_cost_micros": old },
        ),
        (
            "exact",
            doc! { "gross_cost": Credits::from_pico(1).unwrap(), "gross_cost_micros": old },
        ),
    ] {
        collection
            .insert_one(doc! {
                "_id": name, "hour": bson::DateTime::from_chrono(at),
                "single_display_key": { "name": name }, "query_costs": costs,
            })
            .await
            .unwrap();
    }
    for (name, root) in [
        (
            "root-exact",
            doc! { "gross_cost": Credits::from_whole(2), "gross_cost_micros": 99_i64 },
        ),
        ("root-legacy", doc! { "gross_cost_micros": 99_i64 }),
        (
            "root-null",
            doc! { "gross_cost": Bson::Null, "gross_cost_micros": 99_i64 },
        ),
    ] {
        let mut row = doc! {
            "_id": name, "hour": bson::DateTime::from_chrono(at),
            "single_display_key": { "name": name },
        };
        row.extend(root);
        collection.insert_one(row).await.unwrap();
    }
    db.collection::<Document>("billing_migrations")
        .delete_one(doc! { "_id": "exact-v2" })
        .await
        .unwrap();
    db.collection::<Document>("billing_migrations")
        .delete_one(doc! { "_id": "exact-v2-rollups" })
        .await
        .unwrap();
    let normalized = crate::services::billing::exact_migration::rollup_ready(&db)
        .await
        .unwrap();
    assert!(!normalized);
    let pre_marker_pipeline = vec![
        doc! { "$match": { "hour": bson::DateTime::from_chrono(at), "single_display_key": { "$ne": null } } },
        doc! { "$group": { "_id": "$single_display_key", "amount": { "$sum": rollup_credit_expr("gross_cost", normalized) } } },
    ];
    let pre_marker_rows: Vec<Document> = collection
        .aggregate(pre_marker_pipeline)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(pre_marker_rows.len(), 6);
    for row in &pre_marker_rows {
        let name = row.get_document("_id").unwrap().get_str("name").unwrap();
        let actual =
            Credits::from_bson(row["amount"].clone(), crate::models::credits::SCALE).unwrap();
        let expected = match name {
            "legacy" | "root-legacy" => Credits::from_micros(99),
            "exact" => Credits::from_pico(1).unwrap(),
            "null" | "root-null" => Credits::ZERO,
            "root-exact" => Credits::from_whole(2),
            _ => panic!("unexpected group"),
        };
        assert_eq!(actual, expected, "pre-marker {name}");
    }
    crate::services::billing::exact_migration::run(&db)
        .await
        .unwrap();
    let normalized = crate::services::billing::exact_migration::rollup_ready(&db)
        .await
        .unwrap();
    assert!(normalized);
    let pipeline = vec![
        doc! { "$match": { "hour": bson::DateTime::from_chrono(at), "single_display_key": { "$ne": null } } },
        doc! { "$group": { "_id": "$single_display_key", "amount": { "$sum": rollup_credit_expr("gross_cost", normalized) } } },
    ];
    let rows: Vec<Document> = collection
        .aggregate(pipeline.clone())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    for row in rows {
        let name = row.get_document("_id").unwrap().get_str("name").unwrap();
        let actual =
            Credits::from_bson(row["amount"].clone(), crate::models::credits::SCALE).unwrap();
        let expected = match name {
            "legacy" | "root-legacy" => Credits::from_micros(99),
            "exact" => Credits::from_pico(1).unwrap(),
            "null" | "root-null" => Credits::ZERO,
            "root-exact" => Credits::from_whole(2),
            _ => panic!("unexpected group"),
        };
        assert_eq!(actual, expected, "{name}");
    }
    let explain = db
        .run_command(doc! {
            "explain": { "aggregate": collection.name(), "pipeline": pipeline, "cursor": {},
                "hint": "usage_rollup_reduce_window_exact_v6" },
            "verbosity": "executionStats",
        })
        .await
        .unwrap();
    let stats = explain
        .get_document("executionStats")
        .ok()
        .or_else(|| {
            explain
                .get_array("stages")
                .ok()?
                .first()?
                .as_document()?
                .get_document("$cursor")
                .ok()?
                .get_document("executionStats")
                .ok()
        })
        .unwrap();
    assert_eq!(stats.get_i32("totalDocsExamined").unwrap(), 0);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn covered_money_reduction_matches_decimal_or_fails_closed_on_overflow() {
    use crate::models::credits::{Credits, SCALE};
    use crate::services::billing::{exact_migration, usage_rollup};
    let end = usage_rollup::hour(Utc::now());
    let costs = [
        "gross_cost",
        "wallet_cost",
        "grant_cost",
        "allowance_cost",
        "legacy_grant_cost",
    ];
    let lost_picos = Credits::from_pico(800_000).unwrap();
    let cases = [
        (
            "submicro",
            vec![Credits::from_pico(1).unwrap(), lost_picos, lost_picos],
            false,
        ),
        (
            "472micros",
            (0..590)
                .map(|n| {
                    lost_picos
                        .checked_mul(if n == 589 { 202_051 } else { 200_881 })
                        .unwrap()
                })
                .collect(),
            false,
        ),
        (
            "sum_overflow",
            vec![
                Credits::from_micros(i64::MAX),
                Credits::from_micros(i64::MAX),
            ],
            true,
        ),
        (
            "row_overflow",
            vec![
                Credits::from_micros(i64::MAX)
                    .checked_add(Credits::from_whole(1))
                    .unwrap(),
            ],
            true,
        ),
    ];
    for (name, amounts, may_fail_closed) in cases {
        let db = connect_test_database(&format!("covered_exact_{name}"))
            .await
            .unwrap();
        usage_rollup::ensure_indexes(&db).await.unwrap();
        let collection =
            db.collection::<Document>(crate::models::usage_rollup_hourly::COLLECTION_NAME);
        let rows: Vec<_> = amounts.iter().enumerate().map(|(i, amount)| {
            let mut row = doc! { "_id": i.to_string(), "hour": bson::DateTime::from_chrono(end - chrono::Duration::hours(2)), "single_display_key": { "service": "same" } };
            for field in costs { row.insert(field, *amount); }
            row
        }).collect();
        collection.insert_many(rows).await.unwrap();
        // Exercise the production atomic normalization before its covered path.
        db.collection::<Document>("billing_migrations")
            .delete_many(doc! {})
            .await
            .unwrap();
        exact_migration::run(&db).await.unwrap();
        assert!(exact_migration::rollup_ready(&db).await.unwrap());
        let pipeline = fast_pipeline(
            &query().validate(end).unwrap(),
            Document::new(),
            Document::new(),
            Some(end),
            false,
            true,
        );
        let covered: Vec<Document> = pipeline
            .iter()
            .filter_map(|stage| stage.get_document("$unionWith").ok())
            .find(|union| union.get_str("coll").ok() == Some(collection.name()))
            .unwrap()
            .get_array("pipeline")
            .unwrap()
            .iter()
            .map(|v| v.as_document().unwrap().clone())
            .collect();
        let mut oracle = doc! { "_id": Bson::Null };
        for field in costs {
            oracle.insert(field, doc! { "$sum": format!("${field}") });
        }
        let expected: Vec<Document> = collection
            .aggregate(vec![doc! { "$group": oracle }])
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        if name == "472micros" {
            assert_eq!(
                Credits::from_bson(expected[0]["gross_cost"].clone(), SCALE)
                    .unwrap()
                    .to_string(),
                "94.816768"
            );
        }
        let result = match collection.aggregate(covered).await {
            Ok(cursor) => cursor.try_collect::<Vec<Document>>().await,
            Err(error) => Err(error),
        };
        match result {
            Ok(actual) => {
                assert_eq!(actual.len(), 1, "{name}");
                for field in costs {
                    assert_eq!(
                        Credits::from_bson(actual[0][field].clone(), SCALE).unwrap(),
                        Credits::from_bson(expected[0][field].clone(), SCALE).unwrap(),
                        "{name}/{field}"
                    );
                }
            }
            Err(error) => {
                assert!(
                    may_fail_closed
                        && error
                            .to_string()
                            .contains("Int64 credit reduction overflow"),
                    "{name}: {error}"
                );
            }
        }
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn operation_usage_is_reported_per_service_before_and_after_folding() {
    use crate::services::billing::usage_rollup::fold_once;
    let db = connect_test_database("admin_usage_operations")
        .await
        .expect("MongoDB required");
    let actor = uuid::Uuid::new_v4().to_string();
    // Lago codes carry the normalized key; the configured price restores the
    // exact key, and a removed price falls back to the normalized key.
    db.collection::<Document>("downstream_services")
        .insert_one(doc! {
            "_id": "x", "slug": "x", "name": "X",
            "billing": { "byok_pricing": { "metric": "requests", "credits_per_unit": "1",
                "operations": [{ "operation": "searchTweets", "credits_per_unit": "3",
                    "lago_metric_code": "platform_svc_x_byok_op_searchtweets" }] } },
        })
        .await
        .unwrap();
    let created = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::minutes(10));
    for (code, operation) in [
        ("platform_svc_x_byok_op_searchtweets", Some("searchTweets")),
        ("platform_svc_x_byok_op_searchtweets", Some("searchTweets")),
        ("platform_svc_x_pk_op_retired_op", Some("retired_op")),
        ("platform_svc_x_byok", None),
    ] {
        let mut row = meter(&actor, &actor, "x", 1);
        row.insert("metric", "requests");
        row.insert("lago_metric_code", code);
        row.insert("created_at", created);
        if let Some(operation) = operation {
            row.insert("operation", operation);
        }
        insert(&db, row).await;
    }
    for folded in [false, true] {
        if folded {
            while fold_once(&db, Utc::now()).await.unwrap() > 0 {}
        }
        let response = read(&db, query()).await;
        assert_eq!(response.by_service.len(), 1);
        let service = &response.by_service[0];
        assert_eq!(service.usage.requests, 4);
        assert_eq!(
            service
                .by_operation
                .iter()
                .map(|row| (row.operation.as_str(), row.usage.requests))
                .collect::<Vec<_>>(),
            [("retired_op", 1), ("searchTweets", 2)],
            "folded: {folded}"
        );
    }
}

fn nyx_meter(
    actor: &str,
    owner: &str,
    model: Option<&str>,
    cost: Option<&str>,
    at: DateTime<Utc>,
) -> Document {
    let mut row = meter(actor, owner, "provider", 1);
    row.insert("assistant_source", "model");
    row.insert("metric", "requests");
    row.insert("model", model.map(Bson::from).unwrap_or(Bson::Null));
    row.insert("created_at", bson::DateTime::from_chrono(at));
    row.insert("token_breakdown", doc! { "prompt_tokens": 100_i64, "completion_tokens": 20_i64, "cached_tokens": 30_i64, "cache_creation_tokens": 5_i64 });
    row.insert(
        "audio_tokens",
        doc! { "input_tokens": 4_i64, "output_tokens": 2_i64 },
    );
    row.insert(
        "image_tokens",
        doc! { "input_tokens": 8_i64, "output_tokens": 1_i64 },
    );
    if let Some(cost) = cost {
        let amount: crate::models::credits::Credits = cost.parse().unwrap();
        row.insert("wallet_id", "wallet");
        row.insert("released", true);
        row.insert("funding", doc! { "settled": true, "total_charge": amount, "wallet_funded": amount, "grant_funded": crate::models::credits::Credits::ZERO, "allowance_funded": crate::models::credits::Credits::ZERO });
    } else {
        row.insert("wallet_id", "unknown-price-wallet");
        row.insert("lago_acked", true);
        row.insert("released", true);
    }
    row
}
async fn nyx_read(
    db: &mongodb::Database,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    model: Option<&str>,
    unknown: bool,
) -> nyxbot::Response {
    nyxbot::get(
        db,
        AdminUsageQuery {
            from: Some(from.to_rfc3339()),
            to: Some(to.to_rfc3339()),
            model: model.map(str::to_owned),
            unknown_model: Some(unknown),
            ..Default::default()
        }
        .validate(to)
        .unwrap(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn nyxbot_models_exact_primary_scope_filters_and_rollup_daily_parity() {
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("nyx_models")
        .await
        .expect("real MongoDB required");
    let end = hour(Utc::now());
    let from = end - chrono::Duration::days(3);
    let actor = uuid::Uuid::new_v4().to_string();
    let owner = uuid::Uuid::new_v4().to_string();
    let at = end - chrono::Duration::hours(30);
    let first = nyx_meter(
        &actor,
        &owner,
        Some(" model-a "),
        Some("0.000000000001"),
        at,
    );
    let request = first.get_str("billing_request_id").unwrap().to_owned();
    insert(&db, first.clone()).await;
    for (layer, suffix) in [("platform", "platform:output"), ("resale", "resale")] {
        let mut component = first.clone();
        component.insert("_id", uuid::Uuid::new_v4().to_string());
        component.insert("layer", layer);
        component.insert("transaction_id", format!("{request}:{suffix}"));
        insert(&db, component).await;
    }
    insert(
        &db,
        nyx_meter(
            &actor,
            &actor,
            Some("model-b"),
            Some("2"),
            at + chrono::Duration::days(1),
        ),
    )
    .await;
    insert(&db, nyx_meter(&actor, &actor, Some("   "), None, at)).await;
    insert(
        &db,
        nyx_meter(&actor, &actor, Some("__unknown__"), Some("0"), at),
    )
    .await;
    for source in ["other", "orchestration", "tool"] {
        let mut excluded = nyx_meter(&actor, &actor, Some("model-b"), Some("100"), at);
        excluded.insert("assistant_source", source);
        insert(&db, excluded).await;
    }
    let mut legacy_spoof = nyx_meter(&actor, &actor, Some("model-b"), Some("100"), at);
    legacy_spoof.remove("assistant_source");
    legacy_spoof.insert("api_key_id", "spoofed");
    db.collection::<Document>("api_keys")
        .insert_one(doc! { "_id": "spoofed", "user_id": &actor, "platform": "nyxid-assistant" })
        .await
        .unwrap();
    insert(&db, legacy_spoof).await;
    let mut before = None;
    for folded in [false, true] {
        if folded {
            while fold_once(&db, end).await.unwrap() > 0 {}
        }
        let report = nyx_read(&db, from, end, None, false).await;
        assert_eq!(report.totals.requests, 4);
        assert_eq!(report.totals.events, 6);
        assert_eq!(report.totals.total_tokens, 480);
        assert_eq!(report.totals.cached_tokens, 120);
        assert_eq!(report.totals.image_input_tokens, 32);
        assert_eq!(
            report.totals.gross_cost.unwrap().to_string(),
            "2.000000000003"
        );
        assert_eq!(report.totals.unknown_cost_events, 1);
        assert_eq!(report.accounts.len(), 2);
        assert!(report.daily.len() >= 4);
        let encoded = serde_json::to_value((
            &report.totals,
            &report.models,
            &report.accounts,
            &report.daily,
        ))
        .unwrap();
        if let Some(expected) = &before {
            assert_eq!(&encoded, expected);
        } else {
            before = Some(encoded);
        }
        let filtered = nyx_read(&db, from, end, Some("model-a"), false).await;
        assert_eq!(filtered.totals.requests, 1);
        assert_eq!(filtered.accounts.len(), 1);
        assert_eq!(filtered.daily.len(), 1);
        assert_eq!(
            nyx_read(&db, from, end, None, true).await.totals.requests,
            1
        );
        assert_eq!(
            nyx_read(&db, from, end, Some("__unknown__"), false)
                .await
                .totals
                .requests,
            1
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn nyxbot_reported_model_fills_a_missing_pricing_model_live_and_folded() {
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("nyx_reported_model")
        .await
        .expect("real MongoDB required");
    let end = hour(Utc::now());
    let from = end - chrono::Duration::days(2);
    let actor = uuid::Uuid::new_v4().to_string();
    let at = end - chrono::Duration::hours(5);
    let mut reported = nyx_meter(&actor, &actor, None, Some("1"), at);
    reported.insert("reported_model", "gpt-5.5");
    insert(&db, reported).await;
    // A recorded pricing model keeps its identity over the reported one.
    let mut priced = nyx_meter(&actor, &actor, Some("alias-x"), Some("1"), at);
    priced.insert("reported_model", "gpt-5.5-2026-09-01");
    insert(&db, priced).await;
    insert(&db, nyx_meter(&actor, &actor, None, Some("1"), at)).await;
    // Legacy-cost rows estimate from a model-keyed cached rate; a reported
    // model must not change that lookup, so they stay unknown.
    let mut legacy = nyx_meter(&actor, &actor, None, None, at);
    legacy.insert("reported_model", "gpt-5.5");
    insert(&db, legacy).await;
    for folded in [false, true] {
        if folded {
            while fold_once(&db, end).await.unwrap() > 0 {}
        }
        let report = nyx_read(&db, from, end, None, false).await;
        let mut models: Vec<_> = report
            .models
            .iter()
            .map(|row| (row.model.clone(), row.usage.requests))
            .collect();
        models.sort();
        assert_eq!(
            models,
            vec![
                (None, 2),
                (Some("alias-x".to_owned()), 1),
                (Some("gpt-5.5".to_owned()), 1),
            ],
            "folded={folded}"
        );
        // Every model execution also reports its inference service, so the
        // service breakdown covers unknown-model history too.
        let services: Vec<_> = report
            .services
            .iter()
            .map(|row| {
                (
                    row.is_other,
                    row.service.as_ref().and_then(|s| s.service_slug.clone()),
                    row.usage.requests,
                )
            })
            .collect();
        assert_eq!(services, vec![(false, Some("provider".to_owned()), 4)]);
        assert_eq!(
            nyx_read(&db, from, end, Some("gpt-5.5"), false)
                .await
                .totals
                .requests,
            1
        );
        assert_eq!(
            nyx_read(&db, from, end, None, true).await.totals.requests,
            2
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn nyxbot_top_accounts_and_unknown_only_other_models_are_honest() {
    let db = connect_test_database("nyx_other")
        .await
        .expect("real MongoDB required");
    let end = Utc::now();
    let from = end - chrono::Duration::days(2);
    let actor = uuid::Uuid::new_v4().to_string();
    let owner = uuid::Uuid::new_v4().to_string();
    let at = end - chrono::Duration::hours(3);
    for index in 0..23 {
        insert(
            &db,
            nyx_meter(
                &actor,
                &owner,
                Some(&format!("m{index:02}")),
                (index < 20).then_some("0.000000000001"),
                at,
            ),
        )
        .await;
    }
    for index in 0..14 {
        let account = uuid::Uuid::new_v4().to_string();
        insert(
            &db,
            nyx_meter(
                &actor,
                &account,
                Some("free-or-unknown"),
                (index < 7).then_some("0"),
                at,
            ),
        )
        .await;
    }
    let report = nyx_read(&db, from, end, None, false).await;
    assert_eq!(report.accounts.len(), 10);
    assert!(report.accounts.iter().all(|a| !a.models.is_empty()));
    let account = report
        .accounts
        .iter()
        .find(|a| a.account.id == owner)
        .unwrap();
    assert_eq!(account.other_model_count, 3);
    let other = account.models.iter().find(|m| m.is_other).unwrap();
    assert_eq!(other.usage.requests, 3);
    assert_eq!(other.usage.total_tokens, 360);
    assert_eq!(other.usage.gross_cost, None);
    assert_eq!(other.usage.unknown_cost_events, 3);
    assert_eq!(
        account.usage.gross_cost.unwrap().to_string(),
        "0.00000000002"
    );
    let other_accounts = report.other_accounts.unwrap();
    assert_eq!(other_accounts.groups, 5);
    assert_eq!(other_accounts.usage.requests, 5);
    assert_eq!(other_accounts.usage.gross_cost, None);
    let total_daily: i64 = report.daily.iter().map(|d| d.model.usage.requests).sum();
    assert_eq!(total_daily, report.totals.requests);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn nyxbot_recovers_historical_predecessor_from_current_successor_only() {
    let db = connect_test_database("nyx_lineage")
        .await
        .expect("real MongoDB required");
    db.collection::<Document>("downstream_services")
        .insert_one(doc! { "_id": "provider", "inference": { "protocol": "openai" } })
        .await
        .unwrap();
    let actor = uuid::Uuid::new_v4().to_string();
    db.collection::<Document>("api_keys").insert_many([
        doc! { "_id": "old", "user_id": &actor, "is_active": false },
        doc! { "_id": "new", "user_id": &actor, "rotation_predecessor_id": "old", "is_active": true },
    ]).await.unwrap();
    db.collection::<Document>("assistant_agent_credentials")
        .insert_one(doc! { "_id": "credential", "user_id": &actor, "api_key_id": "new" })
        .await
        .unwrap();
    let end = Utc::now();
    let mut row = nyx_meter(
        &actor,
        &actor,
        Some("historical"),
        Some("1"),
        end - chrono::Duration::hours(2),
    );
    row.remove("assistant_source");
    row.insert("api_key_id", "old");
    insert(&db, row).await;
    let report = nyx_read(&db, end - chrono::Duration::days(1), end, None, false).await;
    assert_eq!(report.totals.requests, 1);
    db.collection::<Document>("assistant_agent_credentials")
        .delete_many(doc! {})
        .await
        .unwrap();
    assert_eq!(
        nyx_read(&db, end - chrono::Duration::days(1), end, None, false)
            .await
            .totals
            .requests,
        0
    );
    // A durable meter snapshot needs none of these mutable links.
    db.collection::<Document>(COLLECTION_NAME)
        .update_many(doc! {}, doc! { "$set": { "assistant_source": "model" } })
        .await
        .unwrap();
    assert_eq!(
        nyx_read(&db, end - chrono::Duration::days(1), end, None, false)
            .await
            .totals
            .requests,
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn nyxbot_legacy_free_residual_survives_same_root_and_daily_promotion() {
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("nyx_free_residual")
        .await
        .expect("real MongoDB required");
    let end = hour(Utc::now());
    let at = end - chrono::Duration::hours(50);
    let actor = uuid::Uuid::new_v4().to_string();
    let mut old = nyx_meter(&actor, &actor, Some("free"), Some("0"), at);
    old.remove("assistant_source");
    old.remove("wallet_id");
    old.remove("funding");
    insert(&db, old.clone()).await;
    while fold_once(&db, end).await.unwrap() > 0 {}
    let root = db
        .collection::<Document>("usage_rollup_hourly")
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    let root_id = root.get_str("_id").unwrap().to_owned();
    assert!(root.get_document("cost_partitions").unwrap().is_empty());
    let mut modern = old.clone();
    let request = uuid::Uuid::new_v4().to_string();
    modern.insert("_id", uuid::Uuid::new_v4().to_string());
    modern.insert("billing_request_id", &request);
    modern.insert("transaction_id", format!("{request}:platform"));
    modern.insert("assistant_source", "model");
    modern.remove("rollup_pending");
    insert(&db, modern).await;
    while fold_once(&db, end).await.unwrap() > 0 {}
    let root = db
        .collection::<Document>("usage_rollup_hourly")
        .find_one(doc! { "_id": root_id })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root.get_i64("requests").unwrap(), 2);
    assert_eq!(
        db.collection::<Document>("usage_rollup_hourly")
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    for end in [end, end + chrono::Duration::days(2)] {
        while fold_once(&db, end).await.unwrap() > 0 {}
        let from = end - chrono::Duration::days(7);
        // Simulate an old replica rebuilding its count<=1 shortcut from the
        // only new partition, even though the root includes legacy residual.
        let mut misleading = Document::new();
        for field in crate::services::billing::usage_rollup::DIMENSIONS {
            misleading.insert(*field, root.get(*field).cloned().unwrap_or(Bson::Null));
        }
        misleading.insert("assistant_source", "model");
        misleading.insert("api_key", Bson::Null);
        misleading.insert("acked", false);
        for collection in ["usage_rollup_hourly", "usage_rollup_daily"] {
            db.collection::<Document>(collection)
                .update_many(
                    doc! {},
                    doc! { "$set": { "single_display_key": misleading.clone() } },
                )
                .await
                .unwrap();
        }
        let report = nyx_read(&db, from, end, None, false).await;
        assert_eq!(report.totals.requests, 1);
        assert_eq!(
            report
                .excluded
                .iter()
                .find(|e| e.population == "unattributable_legacy")
                .unwrap()
                .usage
                .requests,
            1
        );
        let generic = read(
            &db,
            AdminUsageQuery {
                from: Some(from.to_rfc3339()),
                to: Some(end.to_rfc3339()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(generic.totals.requests, 2);
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn nyxbot_mixed_exact_unknown_same_group_preserves_known_subtotal() {
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("nyx_mixed_price")
        .await
        .expect("real MongoDB required");
    let end = hour(Utc::now());
    let from = end - chrono::Duration::days(3);
    let actor = uuid::Uuid::new_v4().to_string();
    let at = end - chrono::Duration::hours(30);
    for cost in [Some("0.000000000001"), None] {
        let mut row = nyx_meter(&actor, &actor, Some("mixed"), cost, at);
        row.insert("api_key_id", "same");
        row.insert("lago_acked", true);
        insert(&db, row).await;
    }
    for folded in [false, true] {
        if folded {
            while fold_once(&db, end).await.unwrap() > 0 {}
        }
        let report = nyx_read(&db, from, end, None, false).await;
        assert_eq!(
            report.totals.gross_cost.unwrap().to_string(),
            "0.000000000001"
        );
        assert_eq!(report.totals.unknown_cost_events, 1);
        assert_eq!(
            report.daily[0].model.usage.gross_cost,
            report.totals.gross_cost
        );
        let generic = read(
            &db,
            AdminUsageQuery {
                from: Some(from.to_rfc3339()),
                to: Some(end.to_rfc3339()),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(generic.totals.gross_cost, report.totals.gross_cost);
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn nyxbot_lineage_recovery_uses_partial_index_with_unrelated_key_volume() {
    let db = connect_test_database("nyx_lineage_index")
        .await
        .expect("real MongoDB required");
    let mut keys = (0..10_000)
        .map(|n| doc! { "_id": format!("unrelated-{n}"), "user_id": "unrelated" })
        .collect::<Vec<_>>();
    for n in 0..32 {
        let mut key = doc! { "_id": format!("lineage-{n}"), "user_id": "owner" };
        if n > 0 {
            key.insert("rotation_predecessor_id", format!("lineage-{}", n - 1));
        }
        keys.push(key);
    }
    db.collection::<Document>("api_keys")
        .insert_many(keys)
        .await
        .unwrap();
    let explanation = db.run_command(doc! { "explain": { "find": "api_keys", "filter": { "rotation_predecessor_id": { "$in": ["lineage-0"], "$type": "string" } }, "projection": { "_id": 1, "user_id": 1, "rotation_predecessor_id": 1, "assistant_usage": 1 } }, "verbosity": "executionStats" }).await.unwrap();
    let stats = explanation.get_document("executionStats").unwrap();
    assert!(
        number_for_test(stats, "totalDocsExamined") <= 2,
        "{explanation:?}"
    );
    assert!(format!("{explanation:?}").contains("api_keys_rotation_predecessor_unique"));
    let stages = nyxbot::attribution_stages();
    let graph = stages
        .iter()
        .filter_map(|s| s.get_document("$graphLookup").ok())
        .find(|s| s.get_str("as").ok() == Some("descendants"))
        .unwrap();
    assert!(
        graph
            .get_document("restrictSearchWithMatch")
            .unwrap()
            .contains_key("rotation_predecessor_id")
    );
    let start = std::time::Instant::now();
    let result = db
        .collection::<Document>("api_keys")
        .aggregate(vec![
            doc! { "$match": { "_id": "lineage-0" } },
            doc! { "$set": { "recovery_key": ["lineage-0"] } },
            doc! { "$graphLookup": graph.clone() },
        ])
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(result[0].get_array("descendants").unwrap().len(), 31);
    eprintln!(
        "indexed descendant walk through 10,032 keys: {:?}",
        start.elapsed()
    );
    db.drop().await.unwrap();
}
fn number_for_test(doc: &Document, field: &str) -> i64 {
    doc.get_i64(field)
        .ok()
        .or_else(|| doc.get_i32(field).ok().map(i64::from))
        .unwrap_or(-1)
}

#[tokio::test]
async fn nyxbot_historical_audit_proof_is_event_and_actor_bound() {
    let db = connect_test_database("nyx_audit_proof")
        .await
        .expect("real MongoDB required");
    let actor = uuid::Uuid::new_v4().to_string();
    let other = uuid::Uuid::new_v4().to_string();
    let end = Utc::now();
    let at = end - chrono::Duration::hours(2);
    db.collection::<Document>("downstream_services")
        .insert_one(doc! { "_id": "provider", "inference": {} })
        .await
        .unwrap();
    for (key, proof_actor, event) in [
        (
            "valid",
            actor.as_str(),
            "assistant_agent_credential_provisioned",
        ),
        (
            "wrong-actor",
            other.as_str(),
            "assistant_agent_credential_provisioned",
        ),
        ("wrong-event", actor.as_str(), "api_key_created"),
    ] {
        db.collection::<Document>("api_keys")
            .insert_one(doc! { "_id": key, "user_id": &actor, "is_active": false })
            .await
            .unwrap();
        // Duplicate evidence is bounded by each lookup's projection + limit1.
        db.collection::<Document>("audit_log").insert_many((0..10).map(|_| doc! { "_id": uuid::Uuid::new_v4().to_string(), "api_key_id": key, "user_id": proof_actor, "event_type": event })).await.unwrap();
        let mut row = nyx_meter(&actor, &actor, Some("historical"), Some("1"), at);
        row.remove("assistant_source");
        row.insert("api_key_id", key);
        insert(&db, row).await;
    }
    let report = nyx_read(&db, end - chrono::Duration::days(1), end, None, false).await;
    assert_eq!(report.totals.requests, 1);
    assert_eq!(
        report
            .excluded
            .iter()
            .find(|e| e.population == "unattributable_legacy")
            .unwrap()
            .usage
            .requests,
        2
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn nyxbot_daily_top_membership_matches_exact_period_order_at_zero_null_ties() {
    let db = connect_test_database("nyx_daily_rank")
        .await
        .expect("real MongoDB required");
    let actor = uuid::Uuid::new_v4().to_string();
    let end = Utc::now();
    let at = end - chrono::Duration::hours(3);
    for n in 0..19 {
        insert(
            &db,
            nyx_meter(
                &actor,
                &actor,
                Some(&format!("paid-{n:02}")),
                Some("0.000000000001"),
                at,
            ),
        )
        .await;
    }
    insert(&db, nyx_meter(&actor, &actor, None, Some("0"), at)).await;
    insert(
        &db,
        nyx_meter(&actor, &actor, Some("__unknown__"), Some("0"), at),
    )
    .await;
    for _ in 0..9 {
        insert(&db, nyx_meter(&actor, &actor, Some("unpriced"), None, at)).await;
    }
    let report = nyx_read(&db, end - chrono::Duration::days(1), end, None, false).await;
    let chosen = report
        .models
        .iter()
        .filter(|m| !m.is_other)
        .map(|m| m.model.clone())
        .collect::<Vec<_>>();
    assert_eq!(chosen.len(), 20);
    assert_eq!(chosen.last(), Some(&None));
    assert!(!chosen.contains(&Some("__unknown__".into())));
    for row in &report.daily {
        if !row.model.is_other {
            assert!(chosen.contains(&row.model.model));
        }
    }
    let other = report.daily.iter().find(|d| d.model.is_other).unwrap();
    assert_eq!(other.model.usage.requests, 10);
    assert_eq!(other.model.usage.unknown_cost_events, 9);
    assert_eq!(
        other.model.usage.gross_cost,
        Some(crate::models::credits::Credits::ZERO)
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn analytics_models_preserve_unattributed_usage_and_shared_filters_after_folding() {
    use super::analytics::{AnalyticsQuery, get_analytics};
    use crate::services::billing::usage_rollup::{fold_once, hour};
    let db = connect_test_database("usage_models").await.unwrap();
    let now = hour(Utc::now());
    let actor = uuid::Uuid::new_v4().to_string();
    let owner = uuid::Uuid::new_v4().to_string();
    for (model, tokens, age, person, service) in [
        (Some("model-a"), 100, 2, actor.as_str(), "chrono-llm-public"),
        (Some("model-b"), 60, 3, actor.as_str(), "chrono-llm-public"),
        (None, 20, 4, actor.as_str(), "chrono-llm-public"),
        (Some("model-a"), 999, 2, owner.as_str(), "chrono-llm-public"),
        (Some("model-a"), 999, 2, actor.as_str(), "deepseek"),
        (
            Some("model-a"),
            999,
            30,
            actor.as_str(),
            "chrono-llm-public",
        ),
    ] {
        let mut row = meter(person, &owner, service, tokens);
        row.insert("model", model);
        if model == Some("model-b") {
            // Generic inference reports model identity separately from pricing.
            row.insert("model", Bson::Null);
            row.insert("reported_model", "model-b");
        }
        row.insert(
            "created_at",
            bson::DateTime::from_chrono(now - chrono::Duration::hours(age)),
        );
        row.insert(
            "token_breakdown",
            doc! { "prompt_tokens": tokens, "completion_tokens": 0_i64 },
        );
        insert(&db, row).await;
    }
    for folded in [false, true] {
        if folded {
            fold_once(&db, now).await.unwrap();
        }
        let result = get_analytics(
            &db,
            AnalyticsQuery {
                from: Some((now - chrono::Duration::hours(24)).to_rfc3339()),
                to: Some(now.to_rfc3339()),
                actors: Some(actor.clone()),
                owners: Some(owner.clone()),
                services: Some("chrono-llm-public".into()),
                measure: Some("total_tokens".into()),
                breakdown: Some("model".into()),
                ..Default::default()
            }
            .validate(now)
            .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(result.total, Some(180));
        assert_eq!(result.totals.requests, 3);
        assert_eq!(
            result
                .slices
                .iter()
                .map(|s| (s.label.as_str(), s.value))
                .collect::<Vec<_>>(),
            vec![
                ("model-a", Some(100)),
                ("model-b", Some(60)),
                ("Unattributed", Some(20))
            ]
        );
        assert_eq!(
            result
                .series
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec!["model-a", "model-b", "Unattributed"]
        );
        assert_eq!(
            result
                .series
                .iter()
                .flat_map(|s| &s.points)
                .map(|p| p.value.unwrap())
                .sum::<i64>(),
            180
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn analytics_groups_models_across_services_with_shared_filters_before_and_after_folding() {
    use super::analytics::{AnalyticsQuery, get_analytics};
    use crate::services::billing::usage_rollup::{fold_once, hour};

    let db = connect_test_database("usage_models_across_services")
        .await
        .unwrap();
    let end = hour(Utc::now());
    let actor = uuid::Uuid::new_v4().to_string();
    let owner = uuid::Uuid::new_v4().to_string();
    let other = uuid::Uuid::new_v4().to_string();
    for (service, model, tokens, who, account, hours) in [
        (
            "chrono-llm-public",
            Some("deepseek-chat"),
            100,
            &actor,
            &owner,
            2,
        ),
        ("deepseek", Some("deepseek-chat"), 200, &actor, &owner, 3),
        (
            "chrono-llm-public",
            Some("another-model"),
            50,
            &actor,
            &owner,
            2,
        ),
        ("deepseek", None, 10, &actor, &owner, 2),
        ("deepseek", Some("deepseek-chat"), 900, &other, &owner, 2),
        ("deepseek", Some("deepseek-chat"), 900, &actor, &other, 2),
        ("deepseek", Some("deepseek-chat"), 900, &actor, &owner, 26),
    ] {
        let mut row = meter(who, account, service, tokens);
        row.insert("model", model.map(Bson::from).unwrap_or(Bson::Null));
        row.insert(
            "created_at",
            bson::DateTime::from_chrono(end - chrono::Duration::hours(hours)),
        );
        row.insert(
            "token_breakdown",
            doc! { "prompt_tokens": tokens, "completion_tokens": 0_i64 },
        );
        insert(&db, row).await;
    }
    let query = || AnalyticsQuery {
        from: Some((end - chrono::Duration::hours(24)).to_rfc3339()),
        to: Some(end.to_rfc3339()),
        actors: Some(actor.clone()),
        owners: Some(owner.clone()),
        measure: Some("total_tokens".into()),
        breakdown: Some("model".into()),
        ..Default::default()
    };
    for folded in [false, true] {
        if folded {
            while fold_once(&db, end).await.unwrap() > 0 {}
        }
        let result = get_analytics(&db, query().validate(end).unwrap())
            .await
            .unwrap();
        assert_eq!(result.total, Some(360));
        assert_eq!(result.slices.len(), 3);
        assert_eq!(result.slices[0].label, "deepseek-chat");
        assert_eq!(result.slices[0].value, Some(300));
        assert_eq!(result.slices[1].label, "another-model");
        assert_eq!(result.slices[2].label, "Unattributed");
        assert_eq!(
            result.slices.iter().map(|s| &s.label).collect::<Vec<_>>(),
            result.series.iter().map(|s| &s.label).collect::<Vec<_>>()
        );
        assert_eq!(
            result.points.iter().map(|p| p.value.unwrap()).sum::<i64>(),
            360
        );
        let model_series = result
            .series
            .iter()
            .find(|s| s.label == "deepseek-chat")
            .unwrap();
        assert_eq!(
            model_series
                .points
                .iter()
                .map(|p| p.value.unwrap())
                .sum::<i64>(),
            300
        );
        let mut service_query = query();
        service_query.services = Some("deepseek".into());
        let direct = get_analytics(&db, service_query.validate(end).unwrap())
            .await
            .unwrap();
        assert_eq!(direct.total, Some(210));
        assert_eq!(direct.slices[0].value, Some(200));
    }
    db.drop().await.unwrap();
}

#[test]
fn analytics_batch_validation_rejects_malformed_empty_over_cap_and_wide_windows() {
    use super::analytics::{AnalyticsBatchQuery, MAX_BATCH_PANELS};

    let now = Utc::now();
    let valid_one = "cost:tokens:service:5";
    let at_cap = [valid_one; MAX_BATCH_PANELS].join(",");
    let validated = AnalyticsBatchQuery {
        period: Some("7d".into()),
        panels: Some(at_cap),
        ..Default::default()
    }
    .validate(now)
    .expect("at-cap batch must validate");
    assert_eq!(validated.panels.len(), MAX_BATCH_PANELS);
    assert_eq!(validated.panels[0].granularity, "day");

    // 24h auto resolves to hour; explicit interval overrides auto.
    let mixed = AnalyticsBatchQuery {
        period: Some("24h".into()),
        panels: Some(
            "cost:tokens:service:0,requests:requests:model:5:day,quantity:images:owner:10:week,total_tokens:tokens:user:20:month,wallet_cost:tokens:credential_class:5:auto"
                .into(),
        ),
        ..Default::default()
    }
    .validate(now)
    .expect("mixed batch must validate");
    assert_eq!(
        mixed
            .panels
            .iter()
            .map(|p| (p.granularity, p.top))
            .collect::<Vec<_>>(),
        vec![
            ("hour", 0),
            ("day", 5),
            ("week", 10),
            ("month", 20),
            ("hour", 5)
        ]
    );

    let over_cap = [valid_one; MAX_BATCH_PANELS + 1].join(",");
    for bad in [
        // Missing or empty panels
        AnalyticsBatchQuery::default(),
        AnalyticsBatchQuery {
            panels: Some(String::new()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            panels: Some("   ".into()),
            ..Default::default()
        },
        // Trailing or empty entry
        AnalyticsBatchQuery {
            panels: Some("cost:tokens:service:5,".into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            panels: Some("cost:tokens:service:5,,requests:tokens:service:5".into()),
            ..Default::default()
        },
        // Over cap
        AnalyticsBatchQuery {
            panels: Some(over_cap),
            ..Default::default()
        },
        // Malformed arity / empty trailing interval
        AnalyticsBatchQuery {
            panels: Some("cost:tokens:service".into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            panels: Some("cost:tokens:service:5:day:extra".into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            panels: Some("cost:tokens:service:5:".into()),
            ..Default::default()
        },
        // Invalid fields
        AnalyticsBatchQuery {
            panels: Some("latency:tokens:service:5".into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            panels: Some("quantity:bogus_metric:service:5".into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            panels: Some("cost:tokens:route:5".into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            panels: Some("cost:tokens:service:15".into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            panels: Some("cost:tokens:service:+5".into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            panels: Some("cost:tokens:service:5:quarter".into()),
            ..Default::default()
        },
        // Window over 31 days or malformed window / filter
        AnalyticsBatchQuery {
            from: Some("2026-01-01T00:00:00Z".into()),
            to: Some("2026-02-02T00:00:00Z".into()),
            panels: Some(valid_one.into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            period: Some("7d".into()),
            from: Some("2026-01-01T00:00:00Z".into()),
            to: Some("2026-01-02T00:00:00Z".into()),
            panels: Some(valid_one.into()),
            ..Default::default()
        },
        AnalyticsBatchQuery {
            actors: Some("not-a-uuid".into()),
            panels: Some(valid_one.into()),
            ..Default::default()
        },
    ] {
        assert!(
            matches!(bad.validate(now), Err(AppError::ValidationError(_))),
            "expected validation error"
        );
    }

    // Unknown query parameters are rejected by serde_urlencoded.
    assert!(
        serde_urlencoded::from_str::<AnalyticsBatchQuery>(
            "period=7d&panels=cost:tokens:service:5&measure=cost"
        )
        .is_err()
    );
}

#[test]
fn analytics_batch_worst_case_facet_document_stays_under_bson_limit() {
    use super::analytics::MAX_BATCH_PANELS;
    use crate::models::credits::Credits;

    // 31-day hourly window has at most 745 hourly buckets (partial first + 744 full).
    const BUCKETS: usize = 745;
    const TOP: usize = 20;
    let base = Utc::now();
    let long_key = "m".repeat(128);
    let decimal_cost: Bson = Bson::Decimal128(
        Credits::from_pico(9_999_999_999_999_999_999)
            .unwrap()
            .decimal(),
    );
    let quantities: Document = BillingMetric::ALL
        .iter()
        .map(|m| (m.as_str().to_owned(), Bson::Int64(1_000_000)))
        .collect();
    let stats_doc = |id: Document| {
        let mut doc = doc! {
            "_id": id,
            "quantities": quantities.clone(),
            "total_tokens": 1_000_000_i64,
            "unique_users": 500_i64,
            "unique_services": 20_i64,
        };
        for field in COUNT_FIELDS.iter().chain(TOKEN_FIELDS) {
            doc.insert(*field, 1_000_000_i64);
        }
        for field in COST_FIELDS {
            doc.insert(*field, decimal_cost.clone());
        }
        doc
    };
    let trend: Vec<Bson> = (0..BUCKETS)
        .map(|h| {
            Bson::Document(stats_doc(doc! {
                "bucket": bson::DateTime::from_chrono(base + chrono::Duration::hours(h as i64))
            }))
        })
        .collect();
    let points: Vec<Bson> = (0..BUCKETS)
        .map(|h| {
            Bson::Document(doc! {
                "b": bson::DateTime::from_chrono(base + chrono::Duration::hours(h as i64)),
                "v": decimal_cost.clone(),
                "r": 100_i64,
                "u": 0_i64,
            })
        })
        .collect();

    let mut facet_result = doc! {
        "totals": [stats_doc(doc! {})],
        "trend": trend,
        "freshness": [{ "_id": Bson::Null, "tail_rows": 0_i64 }],
    };
    for p in 0..MAX_BATCH_PANELS {
        let mut rows: Vec<Bson> = Vec::with_capacity(TOP + BUCKETS);
        for i in 0..TOP {
            rows.push(Bson::Document(doc! {
                "_id": { "t": (i + 1) as i32 },
                "e": { "model": format!("{long_key}-{i}") },
                "v": decimal_cost.clone(),
                "u": 0_i64,
                "p": points.clone(),
            }));
        }
        for h in 0..BUCKETS {
            rows.push(Bson::Document(doc! {
                "_id": { "o": bson::DateTime::from_chrono(base + chrono::Duration::hours(h as i64)) },
                "v": decimal_cost.clone(),
                "k": 1_i64,
                "r": 100_i64,
                "u": 0_i64,
            }));
        }
        facet_result.insert(format!("p{p}"), rows);
    }
    let bytes = bson::to_vec(&facet_result).expect("serialize worst-case facet document");
    // Must stay comfortably below MongoDB's 16 MiB (16,777,216-byte) BSON limit.
    assert!(
        bytes.len() < 13 * 1024 * 1024,
        "worst-case {MAX_BATCH_PANELS}-panel top=20 31d hourly $facet output was {} bytes",
        bytes.len()
    );
}

#[tokio::test]
async fn analytics_batch_matches_single_route_across_intervals_tiers_filters_breakdowns_and_tops() {
    use super::analytics::{
        AnalyticsBatchQuery, AnalyticsQuery, get_analytics, get_analytics_batch,
    };
    use crate::services::billing::usage_rollup::{day, fold_once};

    let db = connect_test_database("usage_analytics_batch_equiv")
        .await
        .unwrap();
    // Choose a window spanning 3+ days with partial leading and trailing hours so
    // the query combines: raw leading edge, folded hourly, folded daily,
    // pending tail, and raw trailing edge simultaneously.
    let anchor = day(Utc::now()) + chrono::Duration::hours(17);
    let from = anchor - chrono::Duration::hours(96) + chrono::Duration::minutes(17);
    let to = anchor + chrono::Duration::minutes(23);

    let actors: Vec<String> = (0..3).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let owners: Vec<String> = (0..3).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    for (idx, uid) in actors.iter().enumerate() {
        let mut user = crate::test_utils::test_user(uid, crate::models::user::UserType::Person);
        user.display_name = Some(format!("Actor {idx}"));
        db.collection::<crate::models::user::User>("users")
            .insert_one(user)
            .await
            .unwrap();
    }
    for (idx, uid) in owners.iter().enumerate() {
        let mut org = crate::test_utils::test_user(uid, crate::models::user::UserType::Org);
        org.display_name = Some(format!("Owner {idx}"));
        db.collection::<crate::models::user::User>("users")
            .insert_one(org)
            .await
            .unwrap();
    }
    // Insert 22 services so top=5/10/20 all exercise Other, and svc-22 + svc-13
    // share the same display name to verify per-panel disambiguation isolation.
    let services: Vec<Document> = (1..=22)
        .map(|i| {
            let name = match i {
                22 | 13 => "Shared name".to_string(),
                21 => "Other".to_string(),
                _ => format!("Service {i:02}"),
            };
            doc! { "_id": format!("svc-{i:02}"), "slug": format!("svc-{i:02}"), "name": name }
        })
        .collect();
    db.collection::<Document>("downstream_services")
        .insert_many(services)
        .await
        .unwrap();

    let classes = [
        "user_owned",
        "nyxid_managed_master",
        "node_managed",
        "no_auth",
    ];
    let models = [Some("gpt-5"), Some("claude-4"), Some("Other"), None];
    let make_row = |idx: usize, at: DateTime<Utc>, pending: bool| {
        let svc_num = (idx % 22) + 1;
        let actor = &actors[idx % actors.len()];
        let owner = &owners[(idx / 2) % owners.len()];
        let mut row = meter(
            actor,
            owner,
            &format!("svc-{svc_num:02}"),
            (svc_num as i64) * 10,
        );
        row.insert("created_at", bson::DateTime::from_chrono(at));
        row.insert("credential_class", classes[idx % classes.len()]);
        row.insert(
            "model",
            models[idx % models.len()]
                .map(Bson::from)
                .unwrap_or(Bson::Null),
        );
        if idx.is_multiple_of(7) {
            row.insert("metric", "images");
            row.insert("lago_metric_code", "images");
        }
        row.insert(
            "token_breakdown",
            doc! {
                "prompt_tokens": (svc_num as i64) * 20,
                "completion_tokens": (svc_num as i64) * 5,
                "cached_tokens": (svc_num as i64) * 3,
                "cache_creation_tokens": 2_i64,
            },
        );
        row.insert(
            "audio_tokens",
            doc! { "input_tokens": (svc_num as i64), "output_tokens": (svc_num as i64) * 2 },
        );
        if idx.is_multiple_of(19) {
            // Unpriced legacy billable row -> unknown_cost_events > 0.
            row.insert("wallet_id", "missing-rate");
        } else {
            row.insert("wallet_id", "wallet");
            let charge = (svc_num as i64) * 100;
            row.insert(
                "funding",
                doc! {
                    "total_charge_micros": charge,
                    "wallet_funded_micros": charge / 2,
                    "grant_funded_micros": charge - charge / 2,
                    "allowance_funded_micros": 0_i64,
                },
            );
        }
        row.insert("rollup_pending", pending);
        row
    };

    // 1) Older rows spanning > 3 days to fold into hourly + daily rollups.
    for i in 0..66 {
        let offset_hours = 3 + ((i * 5) % 90) as i64;
        let at = anchor - chrono::Duration::hours(offset_hours) + chrono::Duration::minutes(10);
        insert(&db, make_row(i, at, true)).await;
    }
    // Fold everything up to `anchor - 2h` so daily rollups + hourly rollups are populated.
    let fold_cutoff = anchor - chrono::Duration::hours(2);
    while fold_once(&db, fold_cutoff).await.unwrap() > 0 {}

    // 2) Raw leading boundary row (inside partial first hour `[from, ceil(from))`).
    insert(
        &db,
        make_row(70, from + chrono::Duration::minutes(5), false),
    )
    .await;
    // 3) Pending tail rows inside the interior range (`rollup_pending = true`).
    insert(
        &db,
        make_row(
            71,
            anchor - chrono::Duration::hours(1) + chrono::Duration::minutes(15),
            true,
        ),
    )
    .await;
    insert(
        &db,
        make_row(
            72,
            anchor - chrono::Duration::hours(25) + chrono::Duration::minutes(40),
            true,
        ),
    )
    .await;
    // 4) Raw trailing boundary row (inside partial last hour `[floor(to), to)`).
    insert(
        &db,
        make_row(73, anchor + chrono::Duration::minutes(10), true),
    )
    .await;

    #[derive(Clone)]
    struct PanelCase {
        measure: &'static str,
        metric: &'static str,
        breakdown: &'static str,
        top: u32,
        interval: Option<&'static str>,
    }
    impl PanelCase {
        fn encode(&self) -> String {
            match self.interval {
                Some(interval) => format!(
                    "{}:{}:{}:{}:{interval}",
                    self.measure, self.metric, self.breakdown, self.top
                ),
                None => format!(
                    "{}:{}:{}:{}",
                    self.measure, self.metric, self.breakdown, self.top
                ),
            }
        }
    }

    // Batch 1: mixes hourly + daily + week + month + auto, every breakdown,
    // top 0/5/10/20, duplicate spec, and different quantity metrics.
    let mixed_panels = vec![
        PanelCase {
            measure: "cost",
            metric: "tokens",
            breakdown: "service",
            top: 5,
            interval: None,
        },
        PanelCase {
            measure: "cost",
            metric: "tokens",
            breakdown: "service",
            top: 10,
            interval: Some("day"),
        },
        PanelCase {
            measure: "cost",
            metric: "tokens",
            breakdown: "service",
            top: 20,
            interval: Some("hour"),
        },
        PanelCase {
            measure: "requests",
            metric: "tokens",
            breakdown: "service",
            top: 0,
            interval: Some("hour"),
        },
        PanelCase {
            measure: "total_tokens",
            metric: "tokens",
            breakdown: "model",
            top: 5,
            interval: Some("day"),
        },
        PanelCase {
            measure: "requests",
            metric: "tokens",
            breakdown: "user",
            top: 5,
            interval: Some("hour"),
        },
        PanelCase {
            measure: "wallet_cost",
            metric: "tokens",
            breakdown: "owner",
            top: 10,
            interval: Some("week"),
        },
        PanelCase {
            measure: "grant_cost",
            metric: "tokens",
            breakdown: "credential_class",
            top: 5,
            interval: Some("month"),
        },
        PanelCase {
            measure: "quantity",
            metric: "images",
            breakdown: "service",
            top: 5,
            interval: Some("day"),
        },
        PanelCase {
            measure: "quantity",
            metric: "tokens",
            breakdown: "service",
            top: 5,
            interval: Some("day"),
        },
        // Duplicate of index 0 to verify dedup preserves order and values.
        PanelCase {
            measure: "cost",
            metric: "tokens",
            breakdown: "service",
            top: 5,
            interval: None,
        },
        PanelCase {
            measure: "audio_output_tokens",
            metric: "tokens",
            breakdown: "service",
            top: 5,
            interval: Some("auto"),
        },
    ];

    let check_equivalence = |services: Option<String>,
                             actors_f: Option<String>,
                             owners_f: Option<String>,
                             cases: Vec<PanelCase>| {
        let db = db.clone();
        async move {
            let encoded = cases
                .iter()
                .map(PanelCase::encode)
                .collect::<Vec<_>>()
                .join(",");
            let batch_query = AnalyticsBatchQuery {
                from: Some(from.to_rfc3339()),
                to: Some(to.to_rfc3339()),
                services: services.clone(),
                actors: actors_f.clone(),
                owners: owners_f.clone(),
                panels: Some(encoded),
                ..Default::default()
            };
            let batch = get_analytics_batch(&db, batch_query.validate(to).unwrap())
                .await
                .unwrap();
            assert_eq!(batch.results.len(), cases.len());
            assert_eq!(batch.window.from, from);
            assert_eq!(batch.window.to, to);

            for (idx, (case, got)) in cases.iter().zip(&batch.results).enumerate() {
                let single_query = AnalyticsQuery {
                    from: Some(from.to_rfc3339()),
                    to: Some(to.to_rfc3339()),
                    services: services.clone(),
                    actors: actors_f.clone(),
                    owners: owners_f.clone(),
                    measure: Some(case.measure.into()),
                    metric: Some(case.metric.into()),
                    breakdown: Some(case.breakdown.into()),
                    top: Some(case.top),
                    interval: case.interval.map(str::to_owned),
                    ..Default::default()
                };
                let expected = get_analytics(&db, single_query.validate(to).unwrap())
                    .await
                    .unwrap();
                assert_eq!(
                    serde_json::to_value(got).unwrap(),
                    serde_json::to_value(&expected).unwrap(),
                    "panel {idx} ({}) differed between batch and single",
                    case.encode()
                );
            }
            batch
        }
    };

    // Unfiltered full mixed batch (12 panels, 4 intervals, all breakdowns, all tops).
    let unfiltered = check_equivalence(None, None, None, mixed_panels.clone()).await;
    // Confirm per-panel disambiguation isolation: svc-22 is top-1 ("Shared name")
    // while svc-13 is outside top=5 and inside top=10, so top=5 must NOT
    // disambiguate svc-22, whereas top=10 MUST.
    let top5_first = &unfiltered.results[0].slices[0].label;
    let top10_first = &unfiltered.results[1].slices[0].label;
    assert_eq!(top5_first, "Shared name");
    assert_eq!(top10_first, "Shared name (svc-22)");

    // Filtered by service + actor + owner (both hourly and daily).
    let filtered_panels = vec![
        PanelCase {
            measure: "cost",
            metric: "tokens",
            breakdown: "service",
            top: 5,
            interval: Some("hour"),
        },
        PanelCase {
            measure: "requests",
            metric: "tokens",
            breakdown: "model",
            top: 10,
            interval: Some("day"),
        },
        PanelCase {
            measure: "prompt_tokens",
            metric: "tokens",
            breakdown: "user",
            top: 0,
            interval: Some("day"),
        },
        PanelCase {
            measure: "events",
            metric: "tokens",
            breakdown: "owner",
            top: 20,
            interval: Some("hour"),
        },
        PanelCase {
            measure: "unknown_cost_events",
            metric: "tokens",
            breakdown: "credential_class",
            top: 5,
            interval: Some("day"),
        },
    ];
    check_equivalence(
        Some("svc-22,svc-13,svc-07".into()),
        Some(actors[0].clone()),
        Some(owners[0].clone()),
        filtered_panels,
    )
    .await;

    db.drop().await.unwrap();
}

#[tokio::test]
async fn analytics_batch_http_route_enforces_same_authorization_and_denies_delegated_reads() {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let db = connect_test_database("usage_analytics_batch_http_auth")
        .await
        .unwrap();
    crate::services::role_service::seed_system_roles(&db)
        .await
        .unwrap();
    crate::services::billing::usage_rollup::ensure_indexes(&db)
        .await
        .unwrap();
    let roles = crate::services::role_service::get_platform_role_ids(&db)
        .await
        .unwrap();
    let usage_viewer = db
        .collection::<crate::models::role::Role>(crate::models::role::COLLECTION_NAME)
        .find_one(doc! { "slug": crate::models::role::USAGE_VIEWER_ROLE_SLUG })
        .await
        .unwrap()
        .expect("usage_viewer role");
    let group_id = uuid::Uuid::new_v4().to_string();
    db.collection::<crate::models::group::Group>(crate::models::group::COLLECTION_NAME)
        .insert_one(crate::models::group::Group {
            id: group_id.clone(),
            name: "Usage Viewers".into(),
            slug: "usage-viewers-batch-test".into(),
            description: None,
            role_ids: vec![usage_viewer.id.clone()],
            parent_group_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .await
        .unwrap();

    let state = crate::test_utils::test_app_state(db.clone());
    let call = |uri: &str, bearer: Option<&str>| {
        let state = state.clone();
        let uri = uri.to_owned();
        let bearer = bearer.map(str::to_owned);
        async move {
            let (public, private) = crate::routes::build_router_with_state(state.clone());
            let app = public.merge(private).with_state(state);
            let mut builder = Request::builder().method("GET").uri(&uri);
            if let Some(token) = bearer {
                builder = builder.header("authorization", format!("Bearer {token}"));
            }
            let response = app
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
            (status, bytes)
        }
    };

    let valid_uri = "/api/v1/admin/usage/analytics/batch?period=7d&panels=cost:tokens:service:5,requests:tokens:model:5";

    // Unauthenticated -> 401
    assert_eq!(call(valid_uri, None).await.0, StatusCode::UNAUTHORIZED);

    for (role, expected_status) in [
        ("admin", StatusCode::OK),
        ("operator", StatusCode::OK),
        ("usage_viewer", StatusCode::OK),
        ("group_usage_viewer", StatusCode::OK),
        ("user", StatusCode::FORBIDDEN),
    ] {
        let uid = uuid::Uuid::new_v4();
        let uid_str = uid.to_string();
        let mut user =
            crate::test_utils::test_user(&uid_str, crate::models::user::UserType::Person);
        user.is_admin = role == "admin";
        user.is_operator = role == "operator";
        match role {
            "admin" => user.role_ids.push(roles.admin.clone()),
            "operator" => user.role_ids.push(roles.operator.clone()),
            "usage_viewer" => user.role_ids.push(usage_viewer.id.clone()),
            "group_usage_viewer" => user.group_ids.push(group_id.clone()),
            _ => {}
        }
        db.collection::<crate::models::user::User>("users")
            .insert_one(user)
            .await
            .unwrap();

        let token = crate::crypto::jwt::generate_access_token(
            &state.jwt_keys,
            &state.config,
            &uid,
            "openid profile",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let (status, bytes) = call(valid_uri, Some(&token)).await;
        assert_eq!(status, expected_status, "{role} on batch route");
        if expected_status == StatusCode::OK {
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["results"].as_array().unwrap().len(), 2);
            assert!(body["window"]["from"].is_string());
            assert!(body["freshness"]["validated"].is_boolean());
        }

        if role == "admin" {
            // Validation errors return 400 on the mounted route.
            assert_eq!(
                call(
                    "/api/v1/admin/usage/analytics/batch?period=7d",
                    Some(&token)
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
            assert_eq!(
                call(
                    "/api/v1/admin/usage/analytics/batch?period=7d&panels=cost:tokens:service:5&unknown=1",
                    Some(&token),
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
            // Delegated token (even for an admin with account:read) is denied with 403
            // on both /admin/usage/analytics and /admin/usage/analytics/batch.
            let delegated = crate::crypto::jwt::generate_delegated_access_token(
                &state.jwt_keys,
                &state.config,
                &uid,
                "account:read",
                "analytics-batch-test-service",
                300,
                None,
            )
            .unwrap();
            assert_eq!(
                call(
                    "/api/v1/admin/usage/analytics?period=7d&measure=cost",
                    Some(&delegated)
                )
                .await
                .0,
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                call(valid_uri, Some(&delegated)).await.0,
                StatusCode::FORBIDDEN
            );
        }
    }

    db.drop().await.unwrap();
}
