//! Review regressions: observations agree with real MongoDB reservation gates.
use super::*;
use crate::errors::AppError;
use crate::services::model_credit_eligibility::{self as eligibility, Observation, Query, Status};
use std::sync::Arc;

fn query() -> Query {
    serde_json::from_value(serde_json::json!({
        "version":1, "connection_id":uuid::Uuid::new_v4().to_string(),
        "protocol":"openai_chat", "model":"fixture", "maximum_credits":"1",
        "request_body":r#"{"model":"fixture","messages":[{"role":"user","content":"hi"}],"max_tokens":1}"#
    })).unwrap()
}

fn context(q: &Query) -> BillingRouteContext {
    BillingRouteContext::new(
        BillingIngress::Proxy,
        uuid::Uuid::new_v4().to_string(),
        "owner".into(),
        "owner".into(),
        None,
        None,
        Some("service".into()),
        Some("service".into()),
        NodeIntent::Direct,
        "bearer".into(),
        crate::models::usage_meter::CredentialClass::UserOwned,
        crate::models::service_billing::BillingMetric::Tokens,
        None,
        false,
    )
    .with_platform_metering(true)
    .with_llm_request_bound(
        "POST",
        "/v1/chat/completions",
        q.request_body.as_deref().map(str::as_bytes),
        None,
        10 * 1024 * 1024,
    )
}

async fn fixture(name: &str) -> (mongodb::Database, Query, BillingRouteContext) {
    let db = database(name).await;
    let mut wallet = old_wallet(0);
    wallet.insert("balance_credits", Credits::from_whole(1));
    db.collection::<Document>("billing_wallet")
        .insert_one(wallet)
        .await
        .unwrap();
    db.collection::<crate::models::user::User>("users")
        .insert_one(crate::test_utils::test_user(
            "owner",
            crate::models::user::UserType::Person,
        ))
        .await
        .unwrap();
    exact_migration::run(&db).await.unwrap();
    taxes::seed_test_profiles(&db).await;
    db.collection::<Document>("billing_rate_cache")
        .insert_one(doc! {
            "_id":"platform_tokens:*", "lago_metric_code":"platform_tokens",
            "credits_per_unit_micros":0_i64, "credits_per_unit_pico":1_i64,
            "synced_at":bson::DateTime::now(),
        })
        .await
        .unwrap();
    let now = bson::DateTime::now();
    db.collection::<Document>("feature_flag_overrides")
        .insert_one(doc! {
            "_id":uuid::Uuid::new_v4().to_string(), "flag_key":"experimental:billing",
            "target_kind":"global", "enabled":true, "created_at":now, "updated_at":now,
            "updated_by":"owner",
        })
        .await
        .unwrap();
    let mut q = query();
    let ctx = context(&q);
    q.maximum_credits = reservation::estimate_layer_reservations(&db, &ctx, 900)
        .await
        .unwrap()[0]
        .reserved_credits;
    assert!(q.maximum_credits > Credits::from_pico(1).unwrap());
    (db, q, ctx)
}

fn billing(db: &mongodb::Database, country: bool, enabled: bool) -> BillingService {
    let mut cfg = crate::test_utils::test_app_config();
    cfg.billing_enabled = enabled;
    cfg.billing_country_tax.enabled = country;
    BillingService::new_with_lago(db.clone(), Arc::new(cfg), Arc::new(Entitled))
}

async fn snapshot(db: &mongodb::Database) -> Vec<Vec<Document>> {
    let mut rows = Vec::new();
    for name in [
        "billing_wallet",
        "credit_grants",
        "usage_allowances",
        "usage_allowance_periods",
        "usage_meter",
        "billing_ledger",
        "billing_tax_profiles",
        "billing_rate_cache",
        "billing_profiles",
        "billing_country_tax_states",
    ] {
        rows.push(
            db.collection::<Document>(name)
                .find(doc! {})
                .sort(doc! {"_id":1})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap(),
        );
    }
    rows
}

async fn observation(
    db: &mongodb::Database,
    q: &Query,
    ctx: &BillingRouteContext,
    country: bool,
) -> Observation {
    let before = snapshot(db).await;
    let observed = billing(db, country, true)
        .observe_model_credit(ctx, q)
        .await
        .unwrap();
    assert_eq!(
        snapshot(db).await,
        before,
        "observation must not mutate financial state"
    );
    observed
}

async fn gate(
    db: &mongodb::Database,
    ctx: &BillingRouteContext,
    country: bool,
) -> AppResult<Option<reservation::BillingReservation>> {
    reservation::gate_and_reserve_with_country(db, Some(&Entitled), ctx, false, 900, country).await
}

#[tokio::test]
async fn eligibility_review_pending_debits_and_holds_agree_with_real_gate() {
    for funded in [false, true] {
        let (db, q, ctx) = fixture("eligibility_pending").await;
        let required = q.maximum_credits;
        db.collection::<Document>("billing_wallet").update_one(doc! {}, doc! {"$set":{
            "balance_credits":required.checked_add(Credits::from_pico(if funded {7} else {6}).unwrap()).unwrap(),
            "reserved_credits":Credits::from_pico(2).unwrap(),
            "pending_lago_debits":Credits::from_pico(3).unwrap(),
            "pending_topup_expiry_credits":Credits::from_pico(1).unwrap(),
            "pending_transfer_out_credits":Credits::from_pico(1).unwrap(),
        }}).await.unwrap();
        assert_eq!(
            observation(&db, &q, &ctx, false).await.status,
            if funded {
                Status::Eligible
            } else {
                Status::Insufficient
            }
        );
        let admitted = gate(&db, &ctx, false).await;
        if funded {
            assert!(admitted.unwrap().is_some());
        } else {
            assert!(matches!(admitted, Err(AppError::InsufficientCredits)));
        }
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn eligibility_review_service_grant_ceiling_agrees_with_real_gate() {
    for funded in [false, true] {
        let (db, q, ctx) = fixture("eligibility_grant_limit").await;
        db.collection::<Document>("billing_wallet")
            .update_one(doc! {}, doc! {"$set":{"balance_credits":Credits::ZERO}})
            .await
            .unwrap();
        let limit = q
            .maximum_credits
            .checked_sub(Credits::from_pico(if funded { 0 } else { 1 }).unwrap())
            .unwrap();
        let mut grant = old_grant(0);
        grant.insert("amount", Credits::from_whole(1));
        grant.insert("remaining", Credits::from_whole(1));
        grant.insert("reserved", Credits::ZERO);
        grant.insert(
            "service_limits",
            vec![doc! {"key":"limit", "service_ids":["service"],
            "service_slugs":[], "limit":limit, "consumed":Credits::ZERO, "reserved":Credits::ZERO}],
        );
        db.collection::<Document>("credit_grants")
            .insert_one(grant)
            .await
            .unwrap();
        assert_eq!(
            observation(&db, &q, &ctx, false).await.status,
            if funded {
                Status::Eligible
            } else {
                Status::Insufficient
            }
        );
        let admitted = gate(&db, &ctx, false).await;
        if funded {
            assert!(admitted.unwrap().is_some());
        } else {
            assert!(matches!(admitted, Err(AppError::InsufficientCredits)));
        }
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn eligibility_review_exact_tax_boundary_agrees_with_real_gate() {
    for funded in [false, true] {
        let (db, q, ctx) = fixture("eligibility_tax_boundary").await;
        db.collection::<Document>("billing_tax_profiles").update_one(doc! {}, doc! {"$set":{
            "default_taxes":[{"code":"half", "name":"half", "rate_percent":"50".parse::<bson::Decimal128>().unwrap()}]
        }}).await.unwrap();
        let gross = taxes::gross_ceiling(q.maximum_credits, "50".parse().unwrap()).unwrap();
        db.collection::<Document>("billing_wallet").update_one(doc! {}, doc! {"$set":{
            "balance_credits":gross.checked_sub(Credits::from_pico(if funded {0} else {1}).unwrap()).unwrap()
        }}).await.unwrap();
        assert_eq!(
            observation(&db, &q, &ctx, false).await.status,
            if funded {
                Status::Eligible
            } else {
                Status::Insufficient
            }
        );
        let admitted = gate(&db, &ctx, false).await;
        if funded {
            assert!(admitted.unwrap().is_some());
        } else {
            assert!(matches!(admitted, Err(AppError::InsufficientCredits)));
        }
        db.drop().await.unwrap();
    }
}

async fn country_ready(db: &mongodb::Database) {
    let tax = db
        .collection::<Document>("billing_tax_profiles")
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    let now = bson::DateTime::now();
    let profile: crate::models::billing_profile::BillingProfile = bson::from_document(doc! {
        "_id":uuid::Uuid::new_v4().to_string(), "owner_id":"owner", "version":1_i64,
        "customer_type":"individual", "address":{"country":"SG"}, "source":"test",
        "updated_at":now, "lago_sync_status":"synced", "lago_synced_version":1_i64,
        "lago_synced_at":now, "sync_retry_count":0_i64,
        "sync_claim_until":null, "sync_next_retry_at":null,
    })
    .expect("ready fixture must satisfy the persisted profile contract");
    db.collection::<crate::models::billing_profile::BillingProfile>("billing_profiles")
        .insert_one(profile)
        .await
        .unwrap();
    db.collection::<Document>("billing_country_tax_states")
        .insert_one(doc! {
            "_id":uuid::Uuid::new_v4().to_string(), "owner_id":"owner", "status":"ready",
            "reason":"test", "revision":1_i64, "lago_customer_id":"owner",
            "evaluated_profile_version":1_i64, "country":"SG", "verified_country":"SG",
            "effective_tax_fingerprint":tax.get_str("fingerprint").unwrap(), "attempts":0,
            "updated_at":now,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn eligibility_review_country_tax_on_off_and_pending_agree_with_gate() {
    for (enabled, ready) in [(false, false), (true, false), (true, true)] {
        let (db, q, ctx) = fixture("eligibility_country_ready").await;
        if ready {
            country_ready(&db).await;
        }
        let observed = observation(&db, &q, &ctx, enabled).await;
        let admitted = gate(&db, &ctx, enabled).await;
        if !enabled || ready {
            assert_eq!(observed.status, Status::Eligible);
            assert!(admitted.unwrap().is_some());
        } else {
            assert_eq!(
                (observed.status, observed.reason),
                (Status::TemporarilyUnverifiable, "tax_unavailable")
            );
            assert!(admitted.is_err());
        }
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn eligibility_review_suspended_wallet_and_disabled_billing_are_not_retryable() {
    let (db, q, ctx) = fixture("eligibility_fixed_state").await;
    db.collection::<Document>("billing_wallet")
        .update_one(doc! {}, doc! {"$set":{"suspended":true}})
        .await
        .unwrap();
    let observed = observation(&db, &q, &ctx, false).await;
    assert_eq!(
        (observed.status, observed.reason),
        (Status::Insufficient, "wallet_suspended")
    );
    assert!(matches!(
        gate(&db, &ctx, false).await,
        Err(AppError::WalletSuspended)
    ));
    let disabled = billing(&db, false, false)
        .observe_model_credit(&ctx, &q)
        .await
        .unwrap();
    assert_eq!(
        (disabled.status, disabled.reason),
        (Status::Unsupported, "billing_not_required")
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn eligibility_review_request_bound_uses_real_default_and_multiple_choices() {
    for body in [
        r#"{"model":"fixture","messages":[]}"#,
        r#"{"model":"fixture","messages":[],"max_tokens":100,"max_completion_tokens":200,"n":3}"#,
    ] {
        let (db, mut q, _) = fixture("eligibility_request_bound").await;
        q.request_body = Some(body.into());
        let ctx = context(&q);
        let minimum = reservation::estimate_layer_reservations(&db, &ctx, 900)
            .await
            .unwrap()[0]
            .reserved_credits;
        q.maximum_credits = minimum.checked_sub(Credits::from_pico(1).unwrap()).unwrap();
        let observed = observation(&db, &q, &ctx, false).await;
        assert_eq!(
            (observed.status, observed.reason),
            (Status::Unsupported, "ceiling_below_admission_minimum")
        );
        db.collection::<Document>("billing_wallet")
            .update_one(doc! {}, doc! {"$set":{"balance_credits":q.maximum_credits}})
            .await
            .unwrap();
        assert!(matches!(
            gate(&db, &ctx, false).await,
            Err(AppError::InsufficientCredits)
        ));
        q.maximum_credits = minimum;
        db.collection::<Document>("billing_wallet")
            .update_one(doc! {}, doc! {"$set":{"balance_credits":minimum}})
            .await
            .unwrap();
        assert_eq!(
            observation(&db, &q, &ctx, false).await.status,
            Status::Eligible
        );
        let reserved = gate(&db, &ctx, false).await.unwrap().unwrap();
        assert_eq!(reserved.total_reserved_credits, minimum);
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn eligibility_review_provider_error_timeout_and_database_failure_are_unverifiable() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path_regex},
    };
    let (db, q, ctx) = fixture("eligibility_unavailable").await;
    for slow in [false, true] {
        let server = MockServer::start().await;
        let response = if slow {
            ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(20))
        } else {
            ResponseTemplate::new(503)
        };
        Mock::given(method("GET"))
            .and(path_regex(".*entitlements.*"))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let mut cfg = crate::test_utils::test_app_config();
        cfg.billing_enabled = true;
        let lago = LagoClient::new(server.uri(), uuid::Uuid::new_v4().to_string()).unwrap();
        let service = BillingService::new_with_lago(db.clone(), Arc::new(cfg), Arc::new(lago));
        let before = snapshot(&db).await;
        assert_eq!(
            service.observe_model_credit(&ctx, &q).await.unwrap().status,
            Status::TemporarilyUnverifiable
        );
        assert_eq!(snapshot(&db).await, before);
    }
    let options = mongodb::options::ClientOptions::parse(
        "mongodb://127.0.0.1:1/?serverSelectionTimeoutMS=30&connectTimeoutMS=30",
    )
    .await
    .unwrap();
    let dead = mongodb::Client::with_options(options)
        .unwrap()
        .database("eligibility_unavailable");
    let observed =
        eligibility::observe(&dead, &billing(&dead, false, true), "owner", None, None, &q)
            .await
            .unwrap();
    assert_eq!(observed.status, Status::TemporarilyUnverifiable);
    db.drop().await.unwrap();
}

#[test]
fn eligibility_review_parsing_bounds_and_unicode_contract() {
    let base = serde_json::json!({"version":1,"connection_id":uuid::Uuid::new_v4().to_string(),"protocol":"openai_chat","model":"x","maximum_credits":"1"});
    for amount in ["0.000000000001", "1000000", "1.0000000000000", "1e-12"] {
        let mut value = base.clone();
        value["maximum_credits"] = amount.into();
        serde_json::from_value::<Query>(value)
            .unwrap()
            .validate()
            .unwrap();
    }
    for amount in [
        "0",
        "-1",
        "1000000.000000000001",
        "0.0000000000001",
        "NaN",
        "1e9999",
    ] {
        let mut value = base.clone();
        value["maximum_credits"] = amount.into();
        assert!(
            serde_json::from_value::<Query>(value)
                .and_then(|q| q.validate().map_err(serde::de::Error::custom))
                .is_err(),
            "{amount}"
        );
    }
    let mut q = query();
    q.request_body = None;
    q.model = "界".repeat(256);
    q.validate().unwrap();
    q.model.push('界');
    assert!(q.validate().is_err());
    q.model = "control\u{0085}".into();
    assert!(q.validate().is_err());
    q = query();
    q.request_body = Some(r#"{"model":"different"}"#.into());
    assert!(q.validate().is_err());
    q.request_body = Some("[1,2]".into());
    assert!(q.validate().is_err());
}

#[tokio::test]
async fn eligibility_review_authorization_precedes_all_funding_reads() {
    use crate::models::{downstream_service::DownstreamService, user::UserType};
    use mongodb::event::{EventHandler, command::CommandEvent};
    let reads = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let events = reads.clone();
    let db = crate::test_utils::connect_test_database_with_command_handler(
        "eligibility_authority",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && let Some((_, bson::Bson::String(collection))) = event.command.iter().next()
            {
                events.lock().unwrap().push(collection.clone());
            }
        }),
    )
    .await
    .unwrap();
    let actor = uuid::Uuid::new_v4().to_string();
    let other = uuid::Uuid::new_v4().to_string();
    let org = uuid::Uuid::new_v4().to_string();
    for (id, kind) in [
        (&actor, UserType::Person),
        (&other, UserType::Person),
        (&org, UserType::Org),
    ] {
        db.collection::<crate::models::user::User>("users")
            .insert_one(crate::test_utils::test_user(id, kind))
            .await
            .unwrap();
    }
    db.collection::<crate::models::org_membership::OrgMembership>("org_memberships")
        .insert_one(crate::test_utils::test_membership(
            &org,
            &actor,
            crate::models::org_membership::OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
    let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
    catalog.requires_user_credential = false;
    catalog.auth_method = "none".into();
    db.collection::<DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    let service = billing(&db, false, true);
    for owner in [&other, &org, &actor] {
        let mut q = query();
        let endpoint = crate::test_utils::test_user_endpoint(
            &uuid::Uuid::new_v4().to_string(),
            owner,
            "fixture",
            &catalog.base_url,
            None,
            Some(&catalog.id),
        );
        let connection = crate::test_utils::test_user_service(
            &q.connection_id,
            owner,
            &catalog.slug,
            &endpoint.id,
            Some(&catalog.id),
            None,
        );
        db.collection::<crate::models::user_endpoint::UserEndpoint>("user_endpoints")
            .insert_one(endpoint)
            .await
            .unwrap();
        db.collection::<crate::models::user_service::UserService>("user_services")
            .insert_one(connection)
            .await
            .unwrap();
        reads.lock().unwrap().clear();
        let result = eligibility::observe(&db, &service, &actor, Some(&[]), None, &q).await;
        if owner == &other {
            assert!(matches!(result, Err(AppError::NotFound(_))));
        } else if owner == &actor {
            assert_eq!(
                result.unwrap_err().status_code(),
                axum::http::StatusCode::FORBIDDEN
            );
        }
        // The organization case is retried with a granted service scope.
        if owner == &org {
            assert_eq!(
                eligibility::observe(
                    &db,
                    &service,
                    &actor,
                    Some(&[q.connection_id.clone()]),
                    None,
                    &q
                )
                .await
                .unwrap()
                .status,
                Status::Unsupported
            );
        }
        let observed_reads = reads.lock().unwrap().clone();
        assert!(
            !observed_reads
                .iter()
                .any(|name| name.starts_with("billing_")
                    || matches!(
                        name.as_str(),
                        "credit_grants" | "usage_meter" | "usage_allowances"
                    )),
            "unauthorized/unsupported authority must not read funding: {observed_reads:?}"
        );
        if owner == &actor {
            q.request_body = None;
            assert_eq!(
                eligibility::observe(&db, &service, &actor, None, None, &q)
                    .await
                    .unwrap()
                    .reason,
                "request_bound_required"
            );
        }
    }
    let state = crate::test_utils::test_app_state(db.clone());
    let mut auth = crate::test_utils::test_auth_user(&actor);
    auth.auth_method = crate::mw::auth::AuthMethod::Delegated;
    auth.scope = "openid".into();
    reads.lock().unwrap().clear();
    let refused = crate::handlers::model_credit_eligibility::observe(
        axum::extract::State(state),
        auth,
        axum::Json(query()),
    )
    .await;
    assert!(refused.is_err());
    assert!(reads.lock().unwrap().is_empty());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn eligibility_review_mounted_route_limits_body_despite_parent_disable() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let db = crate::test_utils::connect_test_database("eligibility_body_limit")
        .await
        .expect("route limit regression requires MongoDB");
    let actor = uuid::Uuid::new_v4();
    db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_user(
            &actor.to_string(),
            crate::models::user::UserType::Person,
        ))
        .await
        .unwrap();
    let state = crate::test_utils::test_app_state(db.clone());
    let token = crate::crypto::jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &actor,
        "proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let (_, private) = crate::routes::build_router_with_state(state.clone());
    let app = private.with_state(state);
    let value = serde_json::json!({
        "version":1,"connection_id":uuid::Uuid::new_v4().to_string(),
        "protocol":"openai_chat","model":"fixture","maximum_credits":"1",
        "request_body":r#"{"model":"fixture","messages":[]}"#,
    })
    .to_string();
    for (size, status) in [
        (eligibility::MAX_BODY_SIZE, StatusCode::NOT_FOUND),
        (
            eligibility::MAX_BODY_SIZE + 1,
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let body = format!("{value}{}", " ".repeat(size - value.len()));
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/llm/credit-eligibility")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status, "body size {size}");
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn eligibility_review_limits_share_owner_budget_across_credentials() {
    let db = crate::test_utils::connect_test_database("eligibility_limits")
        .await
        .unwrap();
    let minute = Utc::now().timestamp() / 60;
    let mut accepted = 0;
    for _ in 0..13 {
        match eligibility::enforce_observation_limit(&db, "owner", "key").await {
            Ok(()) => accepted += 1,
            Err(AppError::RateLimited) => {}
            Err(e) => panic!("unexpected limiter error: {e:?}"),
        }
    }
    assert!(accepted <= 12);
    if Utc::now().timestamp() / 60 == minute {
        assert_eq!(accepted, 6);
    }
    eligibility::enforce_observation_limit(&db, "owner", "other-key")
        .await
        .unwrap();
    let hour = Utc::now().timestamp() / 3600;
    accepted = 0;
    for i in 0..121 {
        match eligibility::enforce_observation_limit(&db, "rotating-owner", &format!("key-{i}"))
            .await
        {
            Ok(()) => accepted += 1,
            Err(AppError::RateLimited) => {}
            Err(e) => panic!("unexpected limiter error: {e:?}"),
        }
    }
    assert!(accepted <= 120);
    if Utc::now().timestamp() / 3600 == hour {
        assert_eq!(accepted, 60);
    }
    db.drop().await.unwrap();
}
