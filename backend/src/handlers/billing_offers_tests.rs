use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
use mongodb::Database;
use serde_json::{Value, json};
use std::net::SocketAddr;
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    models::user::{COLLECTION_NAME as USERS, UserType},
    services::{
        billing::grants,
        feature_flag_service::{self, FlagTarget},
        role_service, security_readiness_service, token_service,
    },
    test_utils::{connect_transaction_test_database, test_app_state, test_user},
};

const ADMIN: &str = "/api/v1/admin/credits/offers";
const PUBLIC: &str = "/api/v1/billing/offers";
const FLAG: &str = "billing:claims-refills";

struct Fixture {
    app: Router,
    db: Database,
    admin: String,
    origin: String,
}

async fn cookie(db: &Database, id: &str) -> String {
    let session = token_service::create_session(db, id, None, None)
        .await
        .unwrap();
    format!("nyx_session={}", session.session_token)
}

impl Fixture {
    async fn new() -> Self {
        let db = connect_transaction_test_database("billing_offers").await;
        role_service::seed_system_roles(&db).await.unwrap();
        let id = Uuid::new_v4().to_string();
        let mut admin = test_user(&id, UserType::Person);
        admin.role_ids.push(
            role_service::get_platform_role_ids(&db)
                .await
                .unwrap()
                .admin,
        );
        db.collection(USERS).insert_one(admin).await.unwrap();
        let mut state = test_app_state(db.clone());
        state.config.billing_allocations_enabled = true;
        let origin = state.config.frontend_url.trim_end_matches('/').to_owned();
        let app = crate::app_router::build(state);
        Self {
            app,
            admin: cookie(&db, &id).await,
            db,
            origin,
        }
    }

    async fn person(&self) -> (String, String) {
        let id = Uuid::new_v4().to_string();
        self.db
            .collection(USERS)
            .insert_one(test_user(&id, UserType::Person))
            .await
            .unwrap();
        let session = cookie(&self.db, &id).await;
        (id, session)
    }

    async fn enable(&self) {
        security_readiness_service::ready_test_replica(&self.db).await;
        feature_flag_service::set_platform_override(
            &self.db,
            FLAG,
            &FlagTarget::Global,
            true,
            "admin",
        )
        .await
        .unwrap();
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        session: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 5000))))
            .header("content-type", "application/json")
            .header("origin", &self.origin)
            .header("cookie", session)
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        if status == StatusCode::OK {
            let cache = res.headers()["cache-control"].to_str().unwrap();
            assert!(cache.contains("no-store") && cache.contains("private"));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            assert!(res.headers().contains_key("retry-after"));
        }
        let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    async fn ok(&self, method: &str, path: &str, session: &str, body: Value) -> Value {
        let (status, value) = self.request(method, path, session, body).await;
        assert_eq!(status, StatusCode::OK, "{method} {path} {value}");
        value
    }

    async fn active(&self, max: i64) -> String {
        self.enable().await;
        let body = json!({
            "request_id":Uuid::new_v4().to_string(),"title":" Credits ","amount":"1.000000000001",
            "starts_at":(Utc::now()-Duration::days(1)).to_rfc3339_opts(chrono::SecondsFormat::Millis,true),
            "ends_at":(Utc::now()+Duration::days(1)).to_rfc3339_opts(chrono::SecondsFormat::Millis,true),
            "expiry":{"days":1},"audience":"both","max_claims":max,
            "all_services":true,"service_refs":[],"service_limits":[]
        });
        let offer = self.ok("POST", ADMIN, &self.admin, body.clone()).await;
        assert_eq!(
            offer,
            self.ok("POST", ADMIN, &self.admin, body.clone()).await
        );
        let mut changed = body;
        changed["title"] = json!("Changed");
        assert_eq!(
            self.request("POST", ADMIN, &self.admin, changed).await.1["details"]["reason"],
            "key_reused"
        );
        let id = offer["id"].as_str().unwrap();
        assert_eq!(offer["state"], "draft");
        assert_eq!(offer["title"], "Credits");
        let active = self
            .ok(
                "PATCH",
                &format!("{ADMIN}/{id}"),
                &self.admin,
                json!({"version":1,"state":"active"}),
            )
            .await;
        assert_eq!(active["version"], 2);
        id.to_string()
    }

    async fn claim(&self, id: &str, session: &str) -> (StatusCode, Value) {
        self.request(
            "POST",
            &format!("{PUBLIC}/{id}/claim"),
            session,
            json!({"version":2}),
        )
        .await
    }
}

#[tokio::test]
async fn offers_are_closed_until_enabled_and_ready() {
    let f = Fixture::new().await;
    let off = json!({"enabled":false,"refills":false,"items":[]});
    assert_eq!(f.ok("GET", PUBLIC, "", Value::Null).await, off);
    assert!(feature_flag_service::is_global_only(FLAG));
    assert!(
        !feature_flag_service::find_flag(FLAG)
            .unwrap()
            .default_enabled
    );
    let id = Uuid::new_v4();
    let gated = [
        ("GET", format!("{PUBLIC}/{id}")),
        ("POST", format!("{PUBLIC}/{id}/claim")),
        ("GET", ADMIN.into()),
        ("POST", ADMIN.into()),
        ("PATCH", format!("{ADMIN}/{id}")),
        ("GET", format!("{ADMIN}/{id}/claims")),
    ];
    for (method, path) in &gated {
        assert_eq!(
            f.request(method, path, "", json!({})).await.0,
            StatusCode::NOT_FOUND
        );
    }
    assert!(
        security_readiness_service::require_flag_enable(&f.db, FLAG)
            .await
            .is_err()
    );
    let active = f.active(1).await;
    assert_eq!(
        f.ok("GET", PUBLIC, "", Value::Null).await,
        json!({"enabled":true,"refills":false,"items":[]})
    );
    let old = security_readiness_service::overlapping_test_replica(&f.db).await;
    security_readiness_service::remove_test_replica_capability(
        &f.db,
        &old,
        crate::services::billing::offers::READINESS,
    )
    .await;
    assert_eq!(f.ok("GET", PUBLIC, "", Value::Null).await, off);
    for (method, path) in gated {
        let (status, body) = f.request(method, &path, &f.admin, json!({})).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {path}");
        assert_eq!(body["error_code"], 12900);
    }
    let offers = f.db.collection::<Document>("credit_offers");
    offers
        .update_one(
            doc! {"_id":&active},
            doc! {"$set":{"ends_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    crate::services::billing::offers::end_due(&f.db, true)
        .await
        .unwrap();
    assert_eq!(
        offers
            .count_documents(doc! {"_id":active,"state":"active"})
            .await
            .unwrap(),
        1
    );
}

fn fields(value: &Value, expected: &str) {
    let mut keys: Vec<_> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    assert_eq!(keys.join(" "), expected);
}

#[tokio::test]
async fn one_claim_survives_retries_and_end() {
    let f = Fixture::new().await;
    let id = f.active(3).await;
    let (user, session) = f.person().await;
    let path = format!("{PUBLIC}/{id}");
    let edit = format!("{ADMIN}/{id}");
    assert_eq!(
        f.ok("GET", &path, "", Value::Null).await["state"],
        "signed_out"
    );
    let list = f.ok("GET", PUBLIC, &session, Value::Null).await;
    fields(&list, "enabled items refills");
    assert_eq!(list["items"][0]["state"], "claimable");
    let mut owner = crate::test_utils::test_app_state(f.db.clone());
    owner.config.billing_allocations_enabled = true;
    let links = crate::services::billing::offers::owner_links(&owner, &user)
        .await
        .unwrap();
    fields(&links[0], "link title");
    assert!(
        links[0]["link"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/credits/offers/{id}"))
    );
    let rows = f.db.collection::<Document>("credit_grants");
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    let (a, b) = tokio::join!(f.claim(&id, &session), f.claim(&id, &session));
    assert_eq!(a.0, StatusCode::OK, "{a:?}");
    assert_eq!(b.0, StatusCode::OK, "{b:?}");
    fields(
        &a.1,
        "amount ends_at expiry id receipt restricted starts_at state title version",
    );
    fields(&a.1["receipt"], "expires_at id pending");
    assert_eq!(a.1["receipt"]["id"], b.1["receipt"]["id"]);
    assert!(
        crate::services::billing::offers::owner_links(&owner, &user)
            .await
            .unwrap()
            .is_empty()
    );
    let filter = doc! {"offer_id":&id,"recipient_user_id":&user};
    assert_eq!(rows.count_documents(filter).await.unwrap(), 1);
    let claims = f
        .ok("GET", &format!("{edit}/claims"), &f.admin, Value::Null)
        .await;
    fields(&claims, "items next");
    fields(
        &claims["items"][0],
        "claimed_at id user_email user_id user_name",
    );
    assert_eq!(claims["items"][0]["id"], a.1["receipt"]["id"]);
    let offers = f.ok("GET", ADMIN, &f.admin, Value::Null).await;
    fields(&offers, "items next");
    fields(
        &offers["items"][0],
        "all_services amount audience count created_at ends_at expiry id join_at max_claims service_limits service_refs starts_at state title version",
    );
    assert_eq!(offers["items"][0]["count"], 1);
    for change in [
        json!({"version":2,"amount":"2"}),
        json!({"version":2,"expiry":{"days":2}}),
    ] {
        assert_eq!(
            f.request("PATCH", &edit, &f.admin, change).await.1["details"]["reason"],
            "locked"
        );
    }
    f.ok(
        "PATCH",
        &edit,
        &f.admin,
        json!({"version":2,"state":"ended"}),
    )
    .await;
    let replay = f.claim(&id, &session).await;
    assert_eq!(replay.1["state"], "claimed");
    assert_eq!(replay.1["receipt"]["pending"], false);
    assert_eq!(f.claim(&id, &f.admin).await.1["details"]["reason"], "ended");
}

#[tokio::test]
async fn last_place_has_one_winner_and_no_partial_writes() {
    let f = Fixture::new().await;
    let id = f.active(1).await;
    let (_, other) = f.person().await;
    let (a, b) = tokio::join!(f.claim(&id, &other), f.claim(&id, &f.admin));
    let (win, lose) = if a.0 == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(win.1["state"], "claimed");
    assert_eq!(lose.1["details"]["reason"], "all_claimed");
    for name in ["credit_grants", "credit_offer_claims"] {
        assert_eq!(
            f.db.collection::<Document>(name)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
    }
    assert_eq!(
        f.ok("GET", ADMIN, &f.admin, Value::Null).await["items"][0]["count"],
        1
    );
}

#[tokio::test]
async fn shared_address_claims_and_receipts() {
    use std::time::{Duration, Instant};
    let f = Fixture::new().await;
    let count = 300;
    let id = f.active(count + 1).await;
    let sessions = futures::future::join_all((0..count).map(|_| f.person())).await;
    crate::test_utils::ensure_rate_window_headroom(
        Duration::from_secs(60),
        Duration::from_secs(55),
    )
    .await;
    let start = Instant::now();
    let path = format!("{PUBLIC}/{id}");
    let reads = futures::future::join_all(
        sessions
            .iter()
            .map(|(_, session)| f.request("GET", &path, session, Value::Null)),
    )
    .await;
    for read in reads {
        assert_eq!(read.1["state"], "claimable", "{read:?}");
    }
    let claims =
        futures::future::join_all(sessions.iter().map(|(_, session)| f.claim(&id, session))).await;
    for claim in &claims {
        assert_eq!(claim.1["state"], "claimed", "{claim:?}");
    }
    assert!(start.elapsed() < Duration::from_secs(60));
    assert_eq!(
        f.db.collection::<Document>("credit_grants")
            .count_documents(doc! {"offer_id":&id})
            .await
            .unwrap(),
        count as u64
    );
    assert_eq!(
        f.claim(&id, &f.admin).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    let session = &sessions[0].1;
    for _ in 0..6 {
        assert_eq!(
            f.claim(&id, session).await.1["receipt"]["id"],
            claims[0].1["receipt"]["id"]
        );
    }
    assert_eq!(
        f.ok("GET", &path, session, Value::Null).await["state"],
        "claimed"
    );
    assert_eq!(
        f.ok("GET", PUBLIC, &f.admin, Value::Null).await["items"][0]["state"],
        "claimable"
    );
}

#[tokio::test]
async fn claims_require_verified_active_people_and_a_trusted_origin() {
    let f = Fixture::new().await;
    let id = f.active(2).await;
    let (user, session) = f.person().await;
    assert_eq!(f.claim(&id, "").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        f.request("GET", ADMIN, &session, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    for origin in [None, Some("https://unrelated.example")] {
        let mut req = Request::builder()
            .method("POST")
            .uri(format!("{PUBLIC}/{id}/claim"))
            .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 5000))))
            .header("cookie", &session)
            .header("content-type", "application/json");
        if let Some(value) = origin {
            req = req.header("origin", value);
        }
        let response = f
            .app
            .clone()
            .oneshot(req.body(Body::from(r#"{"version":2}"#)).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let users = f.db.collection::<Document>(USERS);
    users
        .update_one(doc! {"_id":&user}, doc! {"$set":{"email_verified":false}})
        .await
        .unwrap();
    assert_eq!(
        f.claim(&id, &session).await.1["details"]["reason"],
        "verify_email"
    );
    users
        .update_one(
            doc! {"_id":&user},
            doc! {"$set":{"email_verified":true,"user_type":"org"}},
        )
        .await
        .unwrap();
    assert_ne!(f.claim(&id, &session).await.0, StatusCode::OK);
    users
        .update_one(
            doc! {"_id":&user},
            doc! {"$set":{"user_type":"person","is_active":false}},
        )
        .await
        .unwrap();
    assert_ne!(f.claim(&id, &session).await.0, StatusCode::OK);
    assert_eq!(
        f.db.collection::<Document>("credit_offer_claims")
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn personal_budget_spans_offers_and_admin_pages_use_exclusive_cursors() {
    let f = Fixture::new().await;
    let first = f.active(2).await;
    let second = f.active(2).await;
    let page = f
        .ok("GET", &format!("{ADMIN}?limit=1"), &f.admin, Value::Null)
        .await;
    let cursor = page["next"].as_str().unwrap();
    assert_eq!(page["items"][0]["id"], cursor);
    let next = f
        .ok(
            "GET",
            &format!("{ADMIN}?after={cursor}"),
            &f.admin,
            Value::Null,
        )
        .await;
    assert_ne!(next["items"][0]["id"], cursor);
    assert!(next["next"].is_null());
    let (_, session) = f.person().await;
    crate::test_utils::ensure_rate_window_headroom(
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(5),
    )
    .await;
    for _ in 0..5 {
        assert_eq!(
            f.request(
                "POST",
                &format!("{PUBLIC}/{first}/claim"),
                &session,
                json!({"version":1})
            )
            .await
            .1["details"]["reason"],
            "stale"
        );
    }
    assert_eq!(
        f.claim(&second, &session).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(f.claim(&second, &f.admin).await.0, StatusCode::OK);
}

#[tokio::test]
async fn edits_racing_the_first_claim_cannot_reprice_it() {
    let f = Fixture::new().await;
    let id = f.active(2).await;
    let path = format!("{ADMIN}/{id}");
    let (claim, edit) = tokio::join!(
        f.claim(&id, &f.admin),
        f.request(
            "PATCH",
            &path,
            &f.admin,
            json!({"version":2,"amount":"2","expiry":{"days":2}})
        )
    );
    if claim.0 == StatusCode::OK {
        assert_eq!(edit.1["details"]["reason"], "locked");
        assert_eq!(claim.1["amount"], "1.000000000001");
        assert_eq!(claim.1["expiry"], json!({"days":1}));
    } else {
        assert_eq!(edit.0, StatusCode::OK, "{edit:?}");
        assert_eq!(claim.1["details"]["reason"], "stale");
        assert_eq!(
            f.db.collection::<Document>("credit_offer_claims")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn draft_is_hidden_and_fixed_expiry_and_audience_survive_edits() {
    let f = Fixture::new().await;
    f.enable().await;
    let start = Utc::now() - Duration::days(1);
    let end = Utc::now() + Duration::days(1);
    let time = crate::services::billing::offers::admin::timestamp;
    let draft = json!({
        "request_id":Uuid::new_v4().to_string(),"title":"Credits","amount":"1",
        "starts_at":time(start),"ends_at":time(end),"expiry":{"at":time(end)},
        "audience":"before","max_claims":1,"all_services":true,"service_refs":[],"service_limits":[]
    });
    let offer = f.ok("POST", ADMIN, &f.admin, draft).await;
    let id = offer["id"].as_str().unwrap();
    let path = format!("{PUBLIC}/{id}");
    let edit = format!("{ADMIN}/{id}");
    let unknown = f
        .request(
            "GET",
            &format!("{PUBLIC}/{}", Uuid::new_v4()),
            "",
            Value::Null,
        )
        .await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    assert_eq!(f.request("GET", &path, "", Value::Null).await, unknown);
    assert_eq!(f.claim(id, &f.admin).await, unknown);
    for invalid in [
        json!({"version":1,"title":"  "}),
        json!({"version":1,"amount":"1.0000000000001"}),
        json!({"version":1,"state":"active","title":"Changed"}),
        json!({"version":1,"count":1}),
        json!({"version":1,"state":"active","amount":null}),
        json!({"version":1,"expiry":{"at":time(end),"days":2}}),
        json!({"version":1,"max_claims":0}),
        json!({"version":1,"all_services":false}),
    ] {
        assert_eq!(
            f.request("PATCH", &edit, &f.admin, invalid).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    f.ok(
        "PATCH",
        &edit,
        &f.admin,
        json!({"version":1,"state":"active"}),
    )
    .await;
    assert_eq!(
        f.claim(id, &f.admin).await.1["details"]["reason"],
        "not_eligible"
    );
    f.ok(
        "PATCH",
        &edit,
        &f.admin,
        json!({"version":2,"audience":"after"}),
    )
    .await;
    let view = f
        .ok(
            "POST",
            &format!("{path}/claim"),
            &f.admin,
            json!({"version":3}),
        )
        .await;
    assert_eq!(view["receipt"]["expires_at"], time(end));
}

#[tokio::test]
async fn unjournaled_claim_is_pending_until_recovered() {
    let f = Fixture::new().await;
    let id = f.active(1).await;
    let (user, session) = f.person().await;
    f.db.run_command(doc! {"create":"billing_ledger","validator":{"_id":{"$exists":false}}})
        .await
        .unwrap();
    let claimed = f.claim(&id, &session).await;
    assert_eq!(claimed.1["receipt"]["pending"], true, "{claimed:?}");
    assert!(
        grants::list_active_for_user(&f.db, &user, Utc::now())
            .await
            .unwrap()
            .is_empty()
    );
    f.db.run_command(doc! {"collMod":"billing_ledger","validator":{}})
        .await
        .unwrap();
    grants::recover_unledgered_events(&f.db, Utc::now())
        .await
        .unwrap();
    assert_eq!(
        grants::list_active_for_user(&f.db, &user, Utc::now())
            .await
            .unwrap()
            .len(),
        1
    );
    let receipt = f.claim(&id, &session).await.1;
    assert_eq!(receipt["receipt"]["pending"], false);
    assert_eq!(receipt["receipt"]["id"], claimed.1["receipt"]["id"]);
}

#[tokio::test]
async fn inactive_gate_stops_automatic_closure_and_claims_stop_at_end_time() {
    let f = Fixture::new().await;
    let id = f.active(2).await;
    let row = f.db.collection::<Document>("credit_offers");
    let filter = doc! {"_id":&id};
    row.update_one(
        filter.clone(),
        doc! {"$set":{"ends_at":bson::DateTime::from_millis(0)}},
    )
    .await
    .unwrap();
    assert_eq!(f.claim(&id, &f.admin).await.1["details"]["reason"], "ended");
    use crate::services::billing::offers;
    offers::end_due(&f.db, false).await.unwrap();
    feature_flag_service::set_platform_override(&f.db, FLAG, &FlagTarget::Global, false, "admin")
        .await
        .unwrap();
    offers::end_due(&f.db, true).await.unwrap();
    assert_eq!(
        row.find_one(filter.clone())
            .await
            .unwrap()
            .unwrap()
            .get_str("state")
            .unwrap(),
        "active"
    );
    assert_eq!(f.claim(&id, &f.admin).await.0, StatusCode::NOT_FOUND);
    f.enable().await;
    let mut config = crate::test_utils::test_app_config();
    config.billing_allocations_enabled = true;
    let reconciler = crate::services::billing::reconcile::BillingReconciler::new(
        f.db.clone(),
        None,
        std::sync::Arc::new(config),
    );
    reconciler.run_once().await.unwrap();
    assert_eq!(
        row.find_one(filter)
            .await
            .unwrap()
            .unwrap()
            .get_str("state")
            .unwrap(),
        "ended"
    );
}

#[tokio::test]
async fn final_counter_failure_rolls_back_the_claim_grant_and_audit() {
    let f = Fixture::new().await;
    let id = f.active(2).await;
    let intents = f.db.collection::<Document>("security_effect_intents");
    let before = intents.count_documents(doc! {}).await.unwrap();
    f.db.run_command(doc! {"collMod":"credit_offers","validator":{"count":0}})
        .await
        .unwrap();
    let result = f.claim(&id, &f.admin).await;
    assert_eq!(result.0, StatusCode::INTERNAL_SERVER_ERROR, "{result:?}");
    assert_eq!(intents.count_documents(doc! {}).await.unwrap(), before);
    for name in ["credit_offer_claims", "credit_grants"] {
        assert_eq!(
            f.db.collection::<Document>(name)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    assert_eq!(
        f.ok("GET", ADMIN, &f.admin, Value::Null).await["items"][0]["count"],
        0
    );
}

#[tokio::test]
async fn claim_freezes_service_limits_and_has_no_schedule_or_transfer_authority() {
    use crate::models::credit_grant::CreditGrant;
    let f = Fixture::new().await;
    let id = f.active(2).await;
    let mut service = crate::test_utils::test_auto_connected_catalog_service();
    service.id = "selected".into();
    service.slug = "selected-service".into();
    service.is_active = true;
    f.db.collection("downstream_services")
        .insert_one(service)
        .await
        .unwrap();
    let edit = json!({
        "version":2, "all_services":false,"service_refs":["selected"],
        "service_limits":[{"service_refs":["selected-service"],"amount":"0.5"}]
    });
    f.ok("PATCH", &format!("{ADMIN}/{id}"), &f.admin, edit)
        .await;
    let view = f
        .ok(
            "POST",
            &format!("{PUBLIC}/{id}/claim"),
            &f.admin,
            json!({"version":3}),
        )
        .await;
    assert_eq!(view["restricted"], true);
    let grant =
        f.db.collection::<CreditGrant>("credit_grants")
            .find_one(doc! {"offer_id":&id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(grant.batch_id, id);
    assert_eq!(grant.reason.as_deref(), Some("Credits"));
    assert!(!grant.allow_org_transfer);
    assert!(grant.schedule_origin.is_none());
    assert_eq!(grant.scope.service_ids, ["selected"]);
    assert_eq!(grant.service_limits[0].limit.to_string(), "0.5");
    assert_eq!(grant.service_limits[0].consumed.to_string(), "0");
    assert_eq!(grant.service_limits[0].reserved.to_string(), "0");
}
