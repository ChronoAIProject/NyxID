use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use bson::{Document, doc};
use chrono::{Duration, Utc};
use mongodb::{
    Database,
    event::{EventHandler, command::CommandEvent},
};
use serde_json::{Value, json};
use std::net::SocketAddr;
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    models::user::{COLLECTION_NAME as USERS, UserType},
    services::{
        billing::{TEST_APP_NOW, grants, offers},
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
        Self::with_db(connect_transaction_test_database("billing_offers").await).await
    }

    async fn observed() -> (Self, std::sync::mpsc::Receiver<Document>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let db = crate::test_utils::connect_replica_test_database_with_command_handler(
            "billing_offers",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event
                    && matches!(
                        event.command.values().next().and_then(bson::Bson::as_str),
                        Some("credit_offers" | "credit_grants")
                    )
                {
                    let _ = tx.send(event.command);
                }
            }),
        )
        .await;
        (Self::with_db(db).await, rx)
    }

    async fn with_db(db: Database) -> Self {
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

    async fn response(
        &self,
        method: &str,
        path: &str,
        session: &str,
        body: Value,
    ) -> axum::response::Response {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 5000))))
            .header("content-type", "application/json")
            .header("origin", &self.origin)
            .header("cookie", session)
            .body(Body::from(body.to_string()))
            .unwrap();
        self.app.clone().oneshot(req).await.unwrap()
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        session: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let res = self.response(method, path, session, body).await;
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

    async fn draft(&self, max: i64) -> String {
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
        id.to_owned()
    }

    async fn active(&self, max: i64) -> String {
        let id = self.draft(max).await;
        let active = self
            .ok(
                "PATCH",
                &format!("{ADMIN}/{id}"),
                &self.admin,
                json!({"version":1,"state":"active"}),
            )
            .await;
        assert_eq!(active["version"], 2);
        id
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
        json!({"enabled":true,"refills":true,"items":[]})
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
    let (_, session) = f.person().await;
    assert_eq!(f.claim(&id, &session).await.1["restricted"], false);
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
    let path = format!("{PUBLIC}/{id}");
    assert_eq!(
        f.ok("GET", &path, &session, Value::Null).await["restricted"],
        false
    );
    assert_eq!(f.claim(&id, &session).await.1["restricted"], false);
    let view = f
        .ok(
            "POST",
            &format!("{PUBLIC}/{id}/claim"),
            &f.admin,
            json!({"version":3}),
        )
        .await;
    assert_eq!(view["restricted"], true);
    f.ok(
        "PATCH",
        &format!("{ADMIN}/{id}"),
        &f.admin,
        json!({"version":3,"all_services":true,"service_refs":[],"service_limits":[]}),
    )
    .await;
    assert_eq!(
        f.ok("GET", &path, &f.admin, Value::Null).await["restricted"],
        true
    );
    assert_eq!(f.claim(&id, &f.admin).await.1["restricted"], true);
    let grant =
        f.db.collection::<CreditGrant>("credit_grants")
            .find_one(doc! {"_id":view["receipt"]["id"].as_str().unwrap()})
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

#[tokio::test]
async fn receipt_replays_read_majority_committed_grants_and_offers_from_primary() {
    use mongodb::options::{DatabaseOptions, ReadConcern, ReadPreference, SelectionCriteria};
    let (mut f, commands) = Fixture::observed().await;
    let id = f.active(1).await;
    let receipt = f.claim(&id, &f.admin).await.1["receipt"].clone();
    assert!(receipt["id"].is_string());
    let weak = f.db.client().database_with_options(
        f.db.name(),
        DatabaseOptions::builder()
            .read_concern(ReadConcern::local())
            .selection_criteria(SelectionCriteria::ReadPreference(
                ReadPreference::SecondaryPreferred { options: None },
            ))
            .build(),
    );
    let mut state = test_app_state(weak);
    state.config.billing_allocations_enabled = true;
    f.app = crate::app_router::build(state);
    for (method, suffix) in [("GET", ""), ("POST", "/claim")] {
        commands.try_iter().for_each(drop);
        let replay = f
            .ok(
                method,
                &format!("{PUBLIC}/{id}{suffix}"),
                &f.admin,
                json!({"version":2}),
            )
            .await;
        assert_eq!(replay["receipt"], receipt);
        let reads: Vec<_> = commands
            .try_iter()
            .filter(|c| c.contains_key("find"))
            .collect();
        for collection in ["credit_grants", "credit_offers"] {
            let read = reads
                .iter()
                .find(|c| c.get_str("find") == Ok(collection))
                .unwrap();
            assert_eq!(
                read.get_document("readConcern")
                    .unwrap()
                    .get_str("level")
                    .unwrap(),
                "majority"
            );
            assert!(
                read.get_document("$readPreference")
                    .ok()
                    .is_none_or(|p| p.get_str("mode").ok() == Some("primary"))
            );
        }
    }
}

#[tokio::test]
async fn past_proposed_deadline_leaves_the_offer_unchanged() {
    let f = Fixture::new().await;
    let id = f.active(1).await;
    let offers = f.db.collection::<Document>("credit_offers");
    let past = offers::admin::timestamp(Utc::now() - Duration::hours(1));
    for state in ["active", "paused", "draft"] {
        offers
            .update_one(doc! {"_id":&id}, doc! {"$set":{"state":state}})
            .await
            .unwrap();
        let before = offers.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
        let (status, body) = f
            .request(
                "PATCH",
                &format!("{ADMIN}/{id}"),
                &f.admin,
                json!({"version":2,"ends_at":past}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{state} {body}");
        assert_eq!(body["error"], "validation_error");
        assert_eq!(
            offers.find_one(doc! {"_id":&id}).await.unwrap().unwrap(),
            before
        );
    }
}

#[tokio::test]
async fn reached_deadline_ends_published_offers_but_drafts_can_be_extended() {
    let f = Fixture::new().await;
    let id = f.active(1).await;
    let path = format!("{ADMIN}/{id}");
    let now = crate::services::billing::database_now(&f.db).await.unwrap();
    for state in ["active", "paused", "draft"] {
        f.db.collection::<Document>("credit_offers")
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{"state":state,"ends_at":bson::DateTime::from_chrono(now)}},
            )
            .await
            .unwrap();
        let (status, body) = f
            .request(
                "PATCH",
                &path,
                &f.admin,
                json!({"version":2,"ends_at":offers::admin::timestamp(now)}),
            )
            .await;
        if state == "draft" {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"], "validation_error");
        } else {
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body["details"]["reason"], "ended");
        }
    }
    let future = offers::admin::timestamp(now + Duration::days(1));
    let saved = f
        .ok(
            "PATCH",
            &path,
            &f.admin,
            json!({"version":2,"ends_at":future}),
        )
        .await;
    assert_eq!(saved["ends_at"], future);
}

#[tokio::test]
async fn expired_draft_cannot_activate_at_the_database_deadline() {
    let (f, commands) = Fixture::observed().await;
    let id = f.draft(1).await;
    let path = format!("{ADMIN}/{id}");
    f.db.collection::<Document>("credit_offers")
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"ends_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    let (status, body) = f
        .request(
            "PATCH",
            &path,
            &f.admin,
            json!({"version":1,"state":"active"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["details"]["reason"], "ended");
    assert_eq!(
        f.request("GET", &format!("{PUBLIC}/{id}"), "", Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let end = offers::admin::timestamp(Utc::now() + Duration::days(1));
    f.ok("PATCH", &path, &f.admin, json!({"version":1,"ends_at":end}))
        .await;
    commands.try_iter().for_each(drop);
    f.ok(
        "PATCH",
        &path,
        &f.admin,
        json!({"version":2,"state":"active"}),
    )
    .await;
    let write = commands
        .try_iter()
        .find(|c| c.contains_key("query"))
        .unwrap();
    assert_eq!(
        write
            .get_document("query")
            .unwrap()
            .get_document("$expr")
            .unwrap(),
        &doc! {"$gt":["$ends_at","$$NOW"]}
    );
}

#[tokio::test]
async fn expiry_compares_active_and_paused_offers_to_database_time() {
    let (f, commands) = Fixture::observed().await;
    let active = f.active(1).await;
    let paused = f.active(1).await;
    let future = f.active(1).await;
    let draft = f.draft(1).await;
    f.ok(
        "PATCH",
        &format!("{ADMIN}/{paused}"),
        &f.admin,
        json!({"version":2,"state":"paused"}),
    )
    .await;
    let rows = f.db.collection::<Document>("credit_offers");
    rows.update_many(
        doc! {"_id":{"$ne":&future}},
        doc! {"$set":{"ends_at":bson::DateTime::from_millis(0)}},
    )
    .await
    .unwrap();
    commands.try_iter().for_each(drop);
    offers::end_due(&f.db, true).await.unwrap();
    let update = commands
        .try_iter()
        .find(|c| c.contains_key("updates"))
        .unwrap();
    let filter = update.get_array("updates").unwrap()[0]
        .as_document()
        .unwrap()
        .get_document("q")
        .unwrap();
    assert_eq!(
        filter.get_document("$expr").unwrap(),
        &doc! {"$lte":["$ends_at","$$NOW"]}
    );
    for (id, state) in [
        (active, "ended"),
        (paused, "ended"),
        (future, "active"),
        (draft, "draft"),
    ] {
        assert_eq!(
            rows.count_documents(doc! {"_id":id,"state":state})
                .await
                .unwrap(),
            1
        );
    }
}

#[tokio::test]
async fn skipped_expiry_preserves_failure_until_a_successful_retry() {
    let f = Fixture::new().await;
    let id = f.active(1).await;
    f.db.collection::<Document>("credit_offers")
        .update_one(
            doc! {"_id":id},
            doc! {"$set":{"ends_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    f.db.run_command(doc! {"collMod":"credit_offers","validator":{"state":"active"}})
        .await
        .unwrap();
    let mut config = crate::test_utils::test_app_config();
    config.billing_allocations_enabled = true;
    let reconciler = crate::services::billing::reconcile::BillingReconciler::new(
        f.db.clone(),
        None,
        std::sync::Arc::new(config),
    );
    let failure = async || {
        f.db.collection::<Document>("coordination_leases")
            .find_one(doc! {"_id":"billing:reconcile"})
            .await
            .unwrap()
            .and_then(|r| {
                r.get_document("checkpoint")
                    .ok()?
                    .get_document("failures")
                    .ok()?
                    .get_document("credit_offers")
                    .ok()
                    .cloned()
            })
    };
    reconciler
        .run_once_failing_for_test(&["credit_offers"])
        .await;
    let saved = failure().await.expect("failed expiry");
    f.db.run_command(doc! {"collMod":"credit_offers","validator":{}})
        .await
        .unwrap();
    feature_flag_service::set_platform_override(&f.db, FLAG, &FlagTarget::Global, false, "admin")
        .await
        .unwrap();
    reconciler.run_once().await.unwrap();
    assert_eq!(failure().await, Some(saved));
    f.enable().await;
    reconciler.run_once().await.unwrap();
    assert_eq!(failure().await, None);
}

#[tokio::test]
async fn admin_claims_show_current_profiles_and_keep_erased_claimants() {
    let f = Fixture::new().await;
    let id = f.active(2).await;
    let (live, session) = f.person().await;
    let (erased, other) = f.person().await;
    for cookie in [&session, &other] {
        assert_eq!(f.claim(&id, cookie).await.0, StatusCode::OK);
    }
    let users = f.db.collection::<Document>(USERS);
    users.delete_one(doc! {"_id":&erased}).await.unwrap();
    let profile = test_user(&live, UserType::Person);
    let page = f
        .ok(
            "GET",
            &format!("{ADMIN}/{id}/claims"),
            &f.admin,
            Value::Null,
        )
        .await;
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let present = items.iter().find(|c| c["user_id"] == live).unwrap();
    assert_eq!(present["user_name"], profile.display_name.unwrap());
    assert_eq!(present["user_email"], profile.email);
    let absent = items.iter().find(|c| c["user_id"] == erased).unwrap();
    assert_eq!(absent["user_name"], Value::Null);
    assert_eq!(absent["user_email"], Value::Null);
}

#[tokio::test]
async fn signed_in_ineligible_accounts_keep_offer_state_precedence() {
    let f = Fixture::new().await;
    let id = f.active(1).await;
    let path = format!("{PUBLIC}/{id}");
    let (user, session) = f.person().await;
    for (pending, deleting, kind) in [
        (true, false, "person"),
        (false, true, "person"),
        (false, false, "org"),
    ] {
        f.db.collection::<Document>(USERS)
            .update_one(
                doc! {"_id": &user},
                doc! {"$set":{
                    "platform_personal_retirement_pending": pending,
                    "platform_personal_deleting": deleting,
                    "user_type": kind,
                }},
            )
            .await
            .unwrap();
        assert_eq!(
            f.ok("GET", &path, &session, Value::Null).await["state"],
            "not_eligible"
        );
    }
    for (fields, expected) in [
        (doc! {"count":1_i64}, "all_claimed"),
        (
            doc! {"starts_at":bson::DateTime::from_chrono(Utc::now()+Duration::hours(1))},
            "not_started",
        ),
        (doc! {"state":"paused"}, "paused"),
        (doc! {"state":"ended"}, "ended"),
    ] {
        f.db.collection::<Document>("credit_offers")
            .update_one(doc! {"_id":&id}, doc! {"$set":fields})
            .await
            .unwrap();
        assert_eq!(
            f.ok("GET", &path, &session, Value::Null).await["state"],
            expected
        );
    }
}

#[tokio::test]
async fn expired_claimed_offer_reports_ended_before_locked() {
    let f = Fixture::new().await;
    let id = f.active(2).await;
    assert_eq!(f.claim(&id, &f.admin).await.0, StatusCode::OK);
    let expired =
        f.db.collection::<Document>("credit_offers")
            .update_one(
                doc! {"_id":&id,"state":"active","count":1},
                vec![doc! {"$set":{"ends_at":"$$NOW"}}],
            )
            .await
            .unwrap();
    assert_eq!(expired.modified_count, 1);
    for change in [
        json!({"version":2,"amount":"2"}),
        json!({"version":2,"expiry":{"days":2}}),
    ] {
        let (status, body) = f
            .request("PATCH", &format!("{ADMIN}/{id}"), &f.admin, change)
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["details"]["reason"], "ended");
    }
}

#[tokio::test]
async fn offer_window_and_grant_use_database_time_despite_clock_skew() {
    let f = Fixture::new().await;
    let id = f.active(2).await;
    let path = format!("{PUBLIC}/{id}");
    for days in [-3, 3] {
        let (user, session) = f.person().await;
        let skewed = Utc::now() + Duration::days(days);
        TEST_APP_NOW
            .scope(skewed, async {
                assert_eq!(
                    f.ok("GET", &path, &session, Value::Null).await["state"],
                    "claimable"
                );
                assert_eq!(
                    f.ok("GET", PUBLIC, &session, Value::Null).await["items"][0]["id"],
                    id
                );
                assert_eq!(
                    f.ok("GET", ADMIN, &f.admin, Value::Null).await["items"][0]["state"],
                    "active"
                );
                let (status, body) = f.claim(&id, &session).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                let grant = offers::receipt(&f.db, &id, &user).await.unwrap().unwrap();
                let claim =
                    f.db.collection::<crate::models::credit_offer::CreditOfferClaim>(
                        "credit_offer_claims",
                    )
                    .find_one(doc! {"_id":&grant.id})
                    .await
                    .unwrap()
                    .unwrap();
                let offer = offers::published(&f.db, &id).await.unwrap();
                assert!((offer.starts_at..offer.ends_at).contains(&claim.claimed_at));
                assert_eq!(grant.created_at, claim.claimed_at);
                assert_eq!(grant.expires_at, Some(claim.claimed_at + Duration::days(1)));
            })
            .await;
    }
}

#[tokio::test]
async fn public_offer_unavailability_preserves_codes_and_uses_neutral_messages() {
    use crate::services::billing::exact_migration::{BILLING_MARKER, MIGRATIONS};
    let f = Fixture::new().await;
    f.enable().await;
    let markers = f.db.collection::<Document>(MIGRATIONS);
    let marker = markers
        .find_one_and_delete(doc! {"_id":BILLING_MARKER})
        .await
        .unwrap()
        .unwrap();
    let old = security_readiness_service::overlapping_test_replica(&f.db).await;
    security_readiness_service::remove_test_replica_capability(&f.db, &old, offers::READINESS)
        .await;
    let path = format!("{PUBLIC}/{}", Uuid::new_v4());
    let (_, session) = f.person().await;
    for (status, code, slug) in [
        (
            StatusCode::PAYMENT_REQUIRED,
            11302,
            "billing_provider_unavailable",
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            12900,
            "security_readiness_unavailable",
        ),
    ] {
        if status == StatusCode::SERVICE_UNAVAILABLE {
            markers.insert_one(&marker).await.unwrap();
        }
        for (method, url, cookie) in [
            ("GET", path.clone(), ""),
            ("POST", format!("{path}/claim"), session.as_str()),
        ] {
            let (actual, body) = f.request(method, &url, cookie, json!({"version":1})).await;
            assert_eq!(actual, status, "{body}");
            assert_eq!(body["error_code"], code);
            assert_eq!(body["error"], slug);
            assert_eq!(body["message"], "Credit offers are temporarily unavailable");
        }
    }
}

#[tokio::test]
async fn offer_capacity_must_be_a_safe_positive_integer() {
    let f = Fixture::new().await;
    let id = f.draft(9_007_199_254_740_991).await;
    let path = format!("{ADMIN}/{id}");
    let (status, body) = f
        .request(
            "PATCH",
            &path,
            &f.admin,
            json!({"version":1,"max_claims":9_007_199_254_740_992_i64}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "validation_error");
    let page = f.ok("GET", ADMIN, &f.admin, Value::Null).await;
    assert_eq!(page["items"][0]["max_claims"], 9_007_199_254_740_991_i64);
}

#[tokio::test]
async fn credit_offer_grant_survives_a_fast_reconciler_and_api() {
    let f = Fixture::new().await;
    let id = f.active(1).await;
    let (_, session) = f.person().await;
    feature_flag_service::set_platform_override(
        &f.db,
        feature_flag_service::BILLING_FLAG_KEY,
        &FlagTarget::Global,
        true,
        "admin",
    )
    .await
    .unwrap();
    let (status, claimed) = f.claim(&id, &session).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(claimed["receipt"]["pending"], false);
    let expires = claimed["receipt"]["expires_at"]
        .as_str()
        .unwrap()
        .parse::<chrono::DateTime<Utc>>()
        .unwrap();
    let reconciler = crate::services::billing::reconcile::BillingReconciler::new(
        f.db.clone(),
        None,
        crate::test_utils::test_app_config().into(),
    );
    let fast = expires + Duration::minutes(2);
    for now in [Utc::now(), fast] {
        TEST_APP_NOW
            .scope(now, async {
                for path in ["/api/v1/billing/grants", "/api/v1/billing/benefits"] {
                    let res = f.response("GET", path, &session, Value::Null).await;
                    assert_eq!(res.status(), StatusCode::OK, "{path}");
                    let body: Value =
                        serde_json::from_slice(&to_bytes(res.into_body(), 1 << 20).await.unwrap())
                            .unwrap();
                    assert_eq!(body["grants"][0]["id"], claimed["receipt"]["id"]);
                    assert_eq!(body["grants"][0]["available"], claimed["amount"]);
                    if path.ends_with("benefits") {
                        assert_eq!(body["summary"]["unreserved"], claimed["amount"]);
                    }
                }
            })
            .await;
    }
    let stats = TEST_APP_NOW
        .scope(fast, reconciler.run_once())
        .await
        .unwrap();
    assert_eq!(stats.grants_expired, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detail_overlapping_the_final_claim_returns_the_receipt_even_after_closure() {
    let writer = std::sync::Arc::new(Fixture::new().await);
    for end in [false, true] {
        let id = writer.active(1).await;
        let (user, session) = writer.person().await;
        let claim = (writer.clone(), id.clone(), session.clone());
        let first_read = std::sync::atomic::AtomicBool::new(true);
        let reader = crate::test_utils::connect_replica_test_database_with_command_handler(
            "offer_read",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(e) = event
                    && e.command.get_str("find") == Ok("credit_offers")
                    && first_read.swap(false, std::sync::atomic::Ordering::Relaxed)
                {
                    let (f, id, session) = &claim;
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(async {
                            assert_eq!(f.claim(id, session).await.0, StatusCode::OK);
                            if end {
                                f.ok(
                                    "PATCH",
                                    &format!("{ADMIN}/{id}"),
                                    &f.admin,
                                    json!({"version":2,"state":"ended"}),
                                )
                                .await;
                            }
                        })
                    });
                }
            }),
        )
        .await;
        let f = Fixture::with_db(reader.client().database(writer.db.name())).await;
        let detail = f
            .ok("GET", &format!("{PUBLIC}/{id}"), &session, Value::Null)
            .await;
        let grant = offers::receipt(&writer.db, &id, &user)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail["state"], "claimed");
        assert_eq!(detail["receipt"]["id"], grant.id);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detail_receipt_recheck_shows_the_amount_claimed_after_an_edit() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let writer = std::sync::Arc::new(Fixture::new().await);
    let id = writer.active(1).await;
    let (user, session) = writer.person().await;
    let other_session = cookie(&writer.db, &user).await;
    let claim = (writer.clone(), id.clone());
    let receipts = AtomicUsize::new(0);
    let reader = crate::test_utils::connect_replica_test_database_with_command_handler(
        "offer_recheck",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event
                && e.command.get_str("find") == Ok("credit_grants")
                && receipts.fetch_add(1, Ordering::Relaxed) == 1
            {
                let (f, id) = &claim;
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        let edited = f
                            .ok(
                                "PATCH",
                                &format!("{ADMIN}/{id}"),
                                &f.admin,
                                json!({"version":2,"amount":"2"}),
                            )
                            .await;
                        f.ok(
                            "POST",
                            &format!("{PUBLIC}/{id}/claim"),
                            &other_session,
                            json!({"version":edited["version"]}),
                        )
                        .await;
                    })
                });
            }
        }),
    )
    .await;
    let f = Fixture::with_db(reader.client().database(writer.db.name())).await;
    let detail = f
        .ok("GET", &format!("{PUBLIC}/{id}"), &session, Value::Null)
        .await;
    let grant = offers::receipt(&writer.db, &id, &user)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail["state"], "claimed");
    assert_eq!(detail["receipt"]["id"], grant.id);
    assert_eq!(detail["amount"], grant.amount.to_string());
    assert_eq!(detail["version"], 3);
}

#[tokio::test]
async fn expired_offer_reports_ended_before_stale_without_a_sweep() {
    let f = Fixture::new().await;
    let id = f.active(1).await;
    let path = format!("{ADMIN}/{id}");
    assert_eq!(f.claim(&id, &f.admin).await.0, StatusCode::OK);
    let edit = f
        .ok(
            "PATCH",
            &path,
            &f.admin,
            json!({"version":2,"title":"Updated"}),
        )
        .await;
    assert_eq!(edit["version"], 3);
    let change = json!({"version":2,"amount":"2"});
    let stale = f.request("PATCH", &path, &f.admin, change.clone()).await;
    assert_eq!(stale.1["details"]["reason"], "stale");
    f.db.collection::<Document>("credit_offers")
        .update_one(
            doc! {"_id":id,"state":"active","version":3},
            vec![doc! {"$set":{"ends_at":"$$NOW"}}],
        )
        .await
        .unwrap();
    let (status, body) = f.request("PATCH", &path, &f.admin, change).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["details"]["reason"], "ended");
}

#[tokio::test]
async fn offer_retry_after_uses_the_database_minute_with_a_slow_api_clock() {
    use crate::services::coordination_service::TEST_RATE_WINDOW_NOW;
    let f = Fixture::new().await;
    let id = f.draft(1).await;
    let path = format!("{PUBLIC}/{id}/claim");
    let minute = Utc::now().timestamp_millis().div_euclid(60_000) * 60_000;
    let at = bson::DateTime::from_millis(minute);
    TEST_RATE_WINDOW_NOW
        .scope(std::cell::Cell::new(at), async {
            for _ in 0..5 {
                assert_eq!(f.claim(&id, &f.admin).await.0, StatusCode::NOT_FOUND);
            }
            for (elapsed, seconds) in [(0, "60"), (29_500, "31"), (30_000, "30"), (59_999, "1")] {
                let now = bson::DateTime::from_millis(minute + elapsed);
                TEST_RATE_WINDOW_NOW.with(|clock| clock.set(now));
                let res = TEST_APP_NOW
                    .scope(
                        now.to_chrono() - Duration::minutes(2),
                        f.response("POST", &path, &f.admin, json!({"version":2})),
                    )
                    .await;
                assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
                assert_eq!(res.headers()["retry-after"], seconds);
            }
        })
        .await;
}

#[tokio::test]
async fn offer_label_and_title_count_trimmed_unicode_code_points() {
    let f = Fixture::new().await;
    let path = format!("{ADMIN}/{}", f.draft(1).await);
    let service = crate::test_utils::test_auto_connected_catalog_service();
    let service_id = service.id.clone();
    f.db.collection("downstream_services")
        .insert_one(service)
        .await
        .unwrap();
    let terms = |n| {
        json!({
            "version":1, "title":"🪐".repeat(120),
            "service_limits":[{"service_refs":[service_id],"amount":"0.5","label":format!(" {} ", "🪐".repeat(n))}]
        })
    };
    let (status, body) = f.request("PATCH", &path, &f.admin, terms(121)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "validation_error");
    let saved = f.ok("PATCH", &path, &f.admin, terms(61)).await;
    assert_eq!(saved["service_limits"][0]["label"], "🪐".repeat(61));
    assert_eq!(saved["title"], "🪐".repeat(120));
}

#[path = "credit_refill_tests.rs"]
mod credit_refill_tests;
