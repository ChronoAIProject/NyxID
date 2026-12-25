use super::*;
use crate::{
    models::{
        assistant_settings::AccessMode,
        service_endpoint::{CostClass, EndpointRisk},
        user::UserType,
    },
    services::{
        assistant_everyday as tools, assistant_settings_service as settings,
        feature_flag_service as flags, token_service,
    },
    test_utils::{
        init_test_audit_chain_hmac_key, test_auto_connected_catalog_service, test_service_endpoint,
        test_user,
    },
};
use bson::Document;
use chrono::{Duration, Utc};
use uuid::Uuid;

async fn owner(name: &str) -> Fixture {
    init_test_audit_chain_hmac_key();
    orchestrator_fixture(name).await
}

async fn read(f: &Fixture, auth: &McpAuthContext, what: &str) -> Value {
    result(
        call(f, auth, "nyxid__read_my_account", json!({"what":what})).await,
        false,
    )
    .await
}

async fn seed_grant(f: &Fixture) -> String {
    let id = Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    f.state.db.collection::<Document>("service_approval_configs").insert_one(doc!{
        "_id":Uuid::new_v4().to_string(),"user_id":&f.owner,"service_id":&id,"service_name":"Orders",
        "approval_required":true,"approval_mode":"grant","created_at":now,"updated_at":now
    }).await.unwrap();
    f.state.db.collection::<Document>("approval_grants").insert_one(doc!{
        "_id":Uuid::new_v4().to_string(),"user_id":&f.owner,"service_id":&id,"service_name":"Orders",
        "requester_type":"api_key","requester_id":"private-requester","approval_request_id":Uuid::new_v4().to_string(),
        "scope":"v1:http:get:read:/private-path","granted_at":now,"expires_at":bson::DateTime::from_chrono(Utc::now()+Duration::days(1)),"revoked":false
    }).await.unwrap();
    let result = tools::read(&f.state.db, &f.owner, &json!({"what":"permissions"}))
        .await
        .unwrap();
    assert!(!result.to_string().contains("private-requester"));
    assert!(!result.to_string().contains("private-path"));
    assert_eq!(result["standing"][0]["scope"]["verbs"], "read");
    result["standing"][0]["grant_ref"].as_str().unwrap().into()
}

async fn change(
    f: &Fixture,
    auth: &McpAuthContext,
    tool: &str,
    mut args: Value,
    ask: bool,
) -> Value {
    let response = Box::pin(call(f, auth, tool, args.clone())).await;
    if !ask {
        return result(response, false).await;
    }
    let refusal = result(response, true).await;
    assert_eq!(refusal["error"], "acknowledgement_required");
    let id = refusal["acknowledgement_id"].as_str().unwrap();
    acks::decide(&f.state.db, &f.owner, &f.row.id, id, true)
        .await
        .unwrap();
    args["acknowledgement_id"] = json!(id);
    result(Box::pin(call(f, auth, tool, args)).await, false).await
}

async fn check_mode(mode: AccessMode) {
    let f = owner("everyday_mode").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(mode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let auth = authenticate(&f).await;
    let ask = mode == AccessMode::AskEveryTime;
    let destructive = mode != AccessMode::Autopilot;
    let profile = Box::pin(change(
        &f,
        &auth,
        "nyxid__change_display_name",
        json!({"display_name":"River"}),
        ask,
    ))
    .await;
    assert_eq!(profile["display_name"], "River");
    assert_eq!(read(&f, &auth, "profile").await, profile);
    let prefs = Box::pin(change(
        &f,
        &auth,
        "nyxid__update_notifications",
        json!({"push_enabled":false,"group_mentions_enabled":false}),
        ask,
    ))
    .await;
    assert_eq!(prefs["group_mentions_enabled"], false);
    assert_eq!(
        read(&f, &auth, "notifications").await["email_switch_available"],
        false
    );
    let grant = Box::pin(seed_grant(&f)).await;
    let args = json!({"grant_ref":grant});
    assert_eq!(
        Box::pin(change(
            &f,
            &auth,
            "nyxid__revoke_permission",
            args.clone(),
            destructive
        ))
        .await["revoked"],
        true
    );
    assert!(
        tools::prepare(&f.state.db, &f.owner, "revoke_permission", &args)
            .await
            .is_err()
    );
    let current = token_service::create_session(
        &f.state.db,
        &f.owner,
        Some("192.0.2.1"),
        Some("Mozilla/5.0 (Macintosh) Chrome/123.0 private-detail"),
    )
    .await
    .unwrap();
    let list = read(&f, &auth, "sessions").await;
    for hidden in ["192.0.2.1", "private-detail", &current.session_id] {
        assert!(!list.to_string().contains(hidden));
    }
    assert!(
        list["instructions"]
            .as_str()
            .unwrap()
            .contains("this device")
    );
    let end = json!({"session_ref":list["sessions"][0]["session_ref"]});
    assert_eq!(
        Box::pin(change(&f, &auth, "nyxid__end_session", end, destructive)).await["signed_out"],
        true
    );
    assert_eq!(read(&f, &auth, "sessions").await["sessions"], json!([]));
}

#[tokio::test]
async fn auto_asks_only_for_session_and_grant() {
    Box::pin(check_mode(AccessMode::Nyxmode)).await;
}
#[tokio::test]
async fn full_access_applies_all_four_without_asking() {
    Box::pin(check_mode(AccessMode::Autopilot)).await;
}
#[tokio::test]
async fn ask_every_time_confirms_all_four() {
    Box::pin(check_mode(AccessMode::AskEveryTime)).await;
}

#[tokio::test]
async fn everyday_guidance_only_for_a_private_owner_message_to_personal_nyxbot() {
    use crate::models::{assistant_agent::AgentKind, assistant_conversation::TurnOrigin};
    let f = owner("everyday_guidance").await;
    let agent =
        crate::services::assistant_team_service::agent(&f.state.db, &f.owner, &f.chat.agent_id)
            .await
            .unwrap();
    assert!(tools::private_owner_message(&f.row, Some(&agent)));
    assert!(!tools::private_owner_message(&f.row, None));
    for i in 0..4 {
        let mut other = agent.clone();
        match i {
            0 => other.kind = AgentKind::Specialist,
            1 => other.id = "other".into(),
            2 => other.user_id = "other".into(),
            _ => other.destroyed_at = Some(Utc::now()),
        }
        assert!(!tools::private_owner_message(&f.row, Some(&other)));
    }
    for i in 0..13 {
        let mut row = f.row.clone();
        match i {
            0 => row.guest_turn = true,
            1 => row.shared_agent_thread = true,
            2 => row.agent_owner_id = Some("other".into()),
            3 => row.group_id = Some("group".into()),
            4 => row.automation_thread = true,
            5 => row.invocation_controlled = true,
            6 => row.active_turn.as_mut().unwrap().origin = TurnOrigin::Trigger,
            7 => row.active_turn.as_mut().unwrap().origin = TurnOrigin::Channel,
            8 => row.active_turn.as_mut().unwrap().trigger_run_id = Some("run".into()),
            9 => row.active_turn.as_mut().unwrap().trigger_continuation = true,
            10 => row.active_turn.as_mut().unwrap().invocation_id = Some("call".into()),
            11 => row.active_turn.as_mut().unwrap().stop_requested = true,
            _ => row.active_turn = None,
        }
        assert!(
            !tools::private_owner_message(&row, Some(&agent)),
            "case {i}"
        );
    }
}

#[tokio::test]
async fn reads_and_retries_are_private_live_owner_only() {
    let f = owner("everyday_private").await;
    let db = &f.state.db;
    let other = Uuid::new_v4().to_string();
    db.collection("users")
        .insert_one(test_user(&other, UserType::Person))
        .await
        .unwrap();
    token_service::create_session(db, &other, None, None)
        .await
        .unwrap();
    let foreign = tools::read(db, &other, &json!({"what":"sessions"}))
        .await
        .unwrap();
    assert!(
        tools::prepare(
            db,
            &f.owner,
            "end_session",
            &json!({"session_ref":foreign["sessions"][0]["session_ref"]})
        )
        .await
        .is_err()
    );
    let grant = seed_grant(&f).await;
    assert!(
        tools::prepare(db, &other, "revoke_permission", &json!({"grant_ref":grant}))
            .await
            .is_err()
    );
    assert_eq!(
        tools::read(db, &other, &json!({"what":"permissions"}))
            .await
            .unwrap()["standing"],
        json!([])
    );
    for patch in [
        json!({"push_enabled":true}),
        json!({"telegram_enabled":true}),
    ] {
        assert!(
            tools::prepare(db, &f.owner, "update_notifications", &patch)
                .await
                .is_err()
        );
    }
    for i in 0..8 {
        let mut c = f.chat.clone();
        match i {
            0 => c.guest = true,
            1 => c.invocation_controlled = true,
            2 => c.collaboration_thread = true,
            3 => c.execution_voice_task = true,
            4 => c.platform_thread = true,
            5 => c.turn_stopped = true,
            6 => c.execution_unsupported = true,
            _ => c.guild = Some(crate::services::guild::Authority::Report),
        }
        assert!(!tools::visible(db, &c).await.unwrap());
    }
    let sub = boxed_chat_fixture("everyday_sub").await;
    sub.allow_account().await;
    assert!(!tools::visible(&sub.state.db, &sub.chat).await.unwrap());
    let a = authenticate(&sub).await;
    result(
        call(
            &sub,
            &a,
            "nyxid__read_my_account",
            json!({"what":"profile"}),
        )
        .await,
        true,
    )
    .await;
    let a = authenticate(&f).await;
    db.collection::<Document>("users")
        .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(!tools::visible(db, &f.chat).await.unwrap());
    result(
        call(&f, &a, "nyxid__read_my_account", json!({"what":"profile"})).await,
        true,
    )
    .await;
}

#[tokio::test]
async fn membership_and_billing_follow_live_page_access() {
    let f = owner("everyday_org").await;
    let db = &f.state.db;
    let org = Uuid::new_v4().to_string();
    db.collection("users")
        .insert_one(test_user(&org, UserType::Org))
        .await
        .unwrap();
    let membership = doc! {"_id":Uuid::new_v4().to_string(),"org_user_id":&org,"member_user_id":&f.owner,"role":"member","created_at":bson::DateTime::now()};
    db.collection::<Document>("org_memberships")
        .insert_one(membership)
        .await
        .unwrap();
    let a = authenticate(&f).await;
    assert_eq!(
        read(&f, &a, "organizations").await["items"][0]["your_role"],
        "member"
    );
    let members = json!({"what":"organizations","org_id":org});
    assert_eq!(
        tools::read(db, &f.owner, &members).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    flags::set_platform_override(
        db,
        flags::BILLING_FLAG_KEY,
        &flags::FlagTarget::User(f.owner.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let now = Utc::now();
    for (id, owner, cost) in [
        ("a", &f.owner, 1250000),
        ("b", &f.owner, 1000000),
        ("other", &org, 4000000),
    ] {
        db.collection::<Document>("usage_meter").insert_one(doc! {
            "_id":id, "wallet_id":"hidden", "billing_owner_id":owner, "service_slug":"reports",
            "operation":id, "status":"finalized", "created_at":bson::DateTime::from_chrono(now),
            "quantity":1, "funding":{"settled":true,"total_charge_micros":cost,"wallet_funded_micros":cost},
        }).await.unwrap();
    }
    db.collection::<Document>("billing_topup_sessions").insert_one(doc! {
        "owner_id":&f.owner, "amount_credits":8_i64, "paid_at":bson::DateTime::from_chrono(now),
        "credits_expire_at":bson::DateTime::from_chrono(now+Duration::days(10)), "payment_url":"hidden"
    }).await.unwrap();
    let wallet = read(&f, &a, "spending").await;
    assert_eq!(wallet["usage"]["by_service"][0]["service"], "reports");
    assert_eq!(
        wallet["usage"]["by_service"][0]["estimated_credits"],
        "2.25"
    );
    assert_eq!(wallet["dated_purchases"][0]["purchased_credits"], 8);
    assert!(!wallet.to_string().contains("hidden"));
    assert!(wallet["wallet"].is_null());
    assert_eq!(wallet["usage"]["period"], "30d");
    let spending = json!({"what":"spending","org_id":org});
    let view = crate::handlers::billing::account_spending(&f.state, &f.auth, &spending).await;
    let v = view.unwrap();
    assert!(v.get("wallet").is_none() && v.get("usage").is_none());
    db.collection::<Document>("org_memberships")
        .update_one(doc! {"org_user_id":&org}, doc! {"$set":{"role":"admin"}})
        .await
        .unwrap();
    let admin = crate::handlers::billing::account_spending(&f.state, &f.auth, &spending)
        .await
        .unwrap();
    assert_eq!(admin["usage"]["by_service"][0]["estimated_credits"], "4");
    assert_eq!(admin["dated_purchases"], json!([]));
    db.collection::<Document>("org_memberships")
        .update_one(
            doc! {"org_user_id":&org},
            doc! {"$set":{"revoked_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert!(tools::read(db, &f.owner, &members).await.is_err());
    assert!(
        crate::handlers::billing::account_spending(&f.state, &f.auth, &spending)
            .await
            .is_err()
    );
    assert_eq!(read(&f, &a, "organizations").await["items"], json!([]));
}

#[test]
fn schemas_reject_broad_targets_unknown_views_and_extra_fields() {
    for (name, args) in [
        (
            "read_my_account",
            json!({"what":"profile","org_id":"someone"}),
        ),
        ("read_my_account", json!({"what":"sessions","page":0})),
        (
            "read_my_account",
            json!({"what":"spending","period":"tomorrow"}),
        ),
        ("update_notifications", json!({"email_enabled":true})),
        ("update_notifications", json!({"approval_required":false})),
        ("update_notifications", json!({})),
        ("check_my_services", json!({"operation":"status"})),
        ("check_my_services", json!({"service_ids":["a","a"]})),
        (
            "check_my_services",
            json!({"service_ids":["1","2","3","4","5","6","7","8","9"]}),
        ),
        ("end_session", json!({"all":true})),
        (
            "change_display_name",
            json!({"display_name":"test","user_id":"other"}),
        ),
    ] {
        assert!(tools::validate(name, &args).is_err(), "{name}");
    }
}

#[tokio::test]
async fn search_and_initial_tool_list() {
    let f = owner("everyday_search").await;
    let a = authenticate(&f).await;
    let request = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: "tools/list".into(),
        params: None,
    };
    let first = Box::pin(handle_tools_list(
        &f.state,
        &a,
        Some("empty-activation-set"),
        &request,
    ))
    .await;
    let first: Value = serde_json::from_slice(
        &axum::body::to_bytes(first.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let initial = first["result"]["tools"].as_array().unwrap();
    let everyday = |tool: &Value| {
        tool["name"]
            .as_str()
            .and_then(|name| name.strip_prefix("nyxid__"))
            .and_then(tools::class)
            .is_some()
    };
    assert!(!initial.iter().any(everyday));
    eprintln!(
        "Everyday tools/list (first session) {} tools / {} bytes",
        initial.len(),
        json!(initial).to_string().len()
    );
    let body = Box::pin(handle_tools_list(&f.state, &a, None, &request))
        .await
        .into_body();
    let bytes = axum::body::to_bytes(body, 2 * 1024 * 1024).await.unwrap();
    let wire: Value = serde_json::from_slice(&bytes).unwrap();
    let list = wire["result"]["tools"].as_array().unwrap();
    let old = list.iter().filter(|t| !everyday(t)).collect::<Vec<_>>();
    eprintln!(
        "Everyday tools/list (stateless) {} tools / {} bytes to {} / {} bytes, guidance {} bytes",
        old.len(),
        json!(old).to_string().len(),
        list.len(),
        json!(list).to_string().len(),
        tools::GUIDANCE.len()
    );
    for name in tools::NAMES {
        let exact = format!("nyxid__{name}");
        assert!(list.iter().any(|t| t["name"] == exact));
        assert!(acks::known_action_class(&exact, &json!({})).is_some());
    }
    for query in [
        "organizations",
        "spending",
        "sessions",
        "permissions",
        "notifications",
        "profile",
    ] {
        let found = result(
            Box::pin(handle_meta_search(
                &f.state,
                &a,
                None,
                &json!({"query":query}),
                None,
                false,
            ))
            .await,
            false,
        )
        .await;
        assert!(
            found["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["name"] == "nyxid__read_my_account"),
            "No account read for {query}"
        );
    }
}

#[tokio::test]
async fn recent_dispatched_status_is_exact_fresh_and_private() {
    use tools::checks;
    let f = owner("everyday_recent").await;
    let db = &f.state.db;
    let now = Utc::now();
    let old = now - Duration::days(1);
    for (actor, id, outcome, age, code) in [
        (f.owner.as_str(), "one", "failed", 30, 401),
        (&f.owner, "two", "response_received", 10, 200),
        ("else", "one", "response_received", 2, 200),
        (&f.owner, "one", "denied", 1, 403),
        (&f.owner, "old", "response_received", 500, 200),
    ] {
        db.collection::<Document>("audit_log").insert_one(doc!{
            "_id":Uuid::new_v4().to_string(),"event_type":"service_request","user_id":actor,
            "event_data":{"owner_user_id":&f.owner,"user_service_id":id,"outcome":outcome,"response_status":code,"body":"never echo"},
            "created_at":bson::DateTime::from_chrono(now-Duration::seconds(age))
        }).await.unwrap();
    }
    let one = checks::recent(db, &f.owner, "one", old)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(one["status"], "sign_in_again");
    assert!(one["age_seconds"].as_i64().unwrap() >= 30);
    assert!(!one.to_string().contains("never echo"));
    assert!(
        checks::recent(db, &f.owner, "one", now)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        checks::recent(db, &f.owner, "old", old)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        checks::recent(db, &f.owner, "two", old)
            .await
            .unwrap()
            .unwrap()["status"],
        "works"
    );
}

async fn connection(
    f: &Fixture,
    slug: &str,
    url: &str,
    catalog: &str,
    mount: Option<&str>,
) -> String {
    let db = &f.state.db;
    let endpoint = Uuid::new_v4().to_string();
    let id = Uuid::new_v4().to_string();
    db.collection("user_endpoints")
        .insert_one(crate::test_utils::test_user_endpoint(
            &endpoint,
            &f.owner,
            slug,
            url,
            mount,
            Some(catalog),
        ))
        .await
        .unwrap();
    db.collection("user_services")
        .insert_one(crate::test_utils::test_user_service(
            &id,
            &f.owner,
            slug,
            &endpoint,
            Some(catalog),
            None,
        ))
        .await
        .unwrap();
    id
}

async fn mounted_catalog(f: &Fixture, slug: &str, url: &str) -> String {
    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = slug.into();
    catalog.base_url = url.into();
    f.state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    crate::services::catalog_spec_sync::sync_seeded_service_endpoints(&f.state.db)
        .await
        .unwrap();
    catalog.id
}

async fn check_connection(f: &Fixture, id: &str) -> Value {
    let auth = authenticate(f).await;
    let res = Box::pin(call(
        f,
        &auth,
        "nyxid__check_my_services",
        json!({"service_ids":[id]}),
    ))
    .await;
    let data = result(res, false).await;
    assert!(!data.to_string().contains("private response"));
    assert_eq!(data["services"][0]["service_id"], id);
    data["services"][0]["result"].clone()
}

#[tokio::test]
async fn mounted_hosted_github_checks_the_live_operation_by_status() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let f = owner("everyday_github").await;
    set_access_mode(&f, AccessMode::Nyxmode).await;
    let server = MockServer::start().await;
    let url = server.uri();
    let catalog = mounted_catalog(&f, "api-github", &url).await;
    for (status, expected) in [(200, "works"), (401, "sign_in_again")] {
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(status).set_body_string("private response"))
            .mount(&server)
            .await;
        let id = connection(
            &f,
            &format!("personal-{status}"),
            &url,
            &catalog,
            Some("https://api.example.com/api/v1/catalog-specs/github/openapi.json"),
        )
        .await;
        let auth = authenticate(&f).await;
        let published = Box::pin(crate::services::mcp_service::load_operation_catalog(
            &f.state.db,
            f.state.node_ws_manager.as_ref(),
            &f.owner,
            mcp_node_scope(&auth),
            mcp_service_scope(&auth),
        ))
        .await
        .unwrap();
        let service = published
            .services
            .iter()
            .find(|s| s.service_id == id)
            .unwrap();
        let op = service
            .endpoints
            .iter()
            .find(|op| op.path == "/user" && op.method == "GET")
            .unwrap();
        assert_eq!(
            service.durable_endpoint_metadata[&op.endpoint_id].operation_generation,
            0
        );
        let result = Box::pin(check_connection(&f, &id)).await;
        assert_eq!(result["status"], expected, "{result}");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn mounted_operation_can_only_narrow_the_stored_read() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let _spec_cache = crate::services::api_docs_service::SpecCacheTestGuard::acquire();
    let f = owner("everyday_mounted").await;
    set_access_mode(&f, AccessMode::Nyxmode).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let url = server.uri();
    let catalog = mounted_catalog(&f, "api-github", &url).await;
    for (i, mut operation) in [
        json!({"x-aevatar-tool":{"readOnly":false}}),
        json!({"x-aevatar-tool":{"destructive":true}}),
        json!({"x-nyxid-changes-existing":true}),
        json!({"parameters":[{"name":"filter","in":"query","required":true,"schema":{"type":"string"}}]}),
        json!({}),
    ].into_iter().enumerate() {
        let mount = format!("https://mounted.example.com/everyday-{i}.json");
        operation["operationId"] = json!("my_identity");
        crate::services::api_docs_service::cache_test_spec(&mount, Some(&f.owner), json!({
            "openapi":"3.1.0","info":{"title":"Test","version":"1"},"paths":{"/user":{"get":operation}}
        }));
        let id = connection(&f, &format!("mine-{i}"), &url, &catalog, Some(&mount)).await;
        let result = Box::pin(check_connection(&f, &id)).await;
        assert_eq!(result["status"], if i == 4 { "works" } else { "not_checked" }, "case {i}: {result}");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn mounted_slack_uses_one_item_and_a_free_read_takes_priority() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param},
    };
    let f = owner("everyday_slack").await;
    set_access_mode(&f, AccessMode::Nyxmode).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users.list"))
        .and(query_param("limit", "1"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let url = server.uri();
    let catalog = mounted_catalog(&f, "api-slack", &url).await;
    let mount = "https://api.example.com/api/v1/catalog-specs/slack/openapi.json";
    let id = connection(&f, "mine", &url, &catalog, Some(mount)).await;
    let checked = Box::pin(check_connection(&f, &id)).await;
    assert_eq!(checked["status"], "works", "{checked}");
    f.state
        .db
        .collection::<Document>("service_endpoints")
        .update_one(
            doc! {"service_id":&catalog, "name":"conversations_list"},
            doc! {"$set":{"cost_class":"free"}},
        )
        .await
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/conversations.list"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let id = connection(&f, "another", &url, &catalog, Some(mount)).await;
    let checked = Box::pin(check_connection(&f, &id)).await;
    assert_eq!(checked["status"], "sign_in_again", "{checked}");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

async fn service(
    f: &Fixture,
    slug: &str,
    url: &str,
    read: bool,
    cost: Option<CostClass>,
) -> String {
    let db = &f.state.db;
    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = format!("{slug}-catalog");
    catalog.base_url = url.into();
    if slug == "asks" {
        let now = bson::DateTime::now();
        f.state.db.collection::<Document>("service_approval_configs").insert_one(doc!{
                "_id":Uuid::new_v4().to_string(),"user_id":&f.owner,"service_id":&catalog.id,"service_name":"Review",
                "approval_required":true,"approval_mode":"per_request","created_at":now,"updated_at":now
            }).await.unwrap();
    }

    if slug == "priced" {
        catalog.billing = Some(crate::models::service_billing::ServiceBilling {
            platform_billable: true,
            ..Default::default()
        });
    }
    db.collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    let id = connection(f, slug, url, &catalog.id, None).await;
    let mut op = test_service_endpoint(&catalog.id, "read_one", "GET", &format!("/{slug}"));
    op.risk = read.then_some(EndpointRisk::Read);
    op.cost_class = cost;
    db.collection("service_endpoints")
        .insert_one(op)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn server_selected_reads_stop_at_approval_cost_and_timeout() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let f = owner("everyday_service").await;
    set_access_mode(&f, AccessMode::Nyxmode).await;
    let server = MockServer::start().await;
    let url = server.uri();
    let mut ids = Vec::new();
    for (slug, known, cost) in [
        ("safe", true, Some(CostClass::Free)),
        ("paid", true, Some(CostClass::Metered)),
        ("unclear", true, None),
        ("unknown", false, Some(CostClass::Free)),
        ("asks", true, Some(CostClass::Free)),
        ("slow", true, Some(CostClass::Free)),
        ("expired", true, Some(CostClass::Free)),
        ("priced", true, Some(CostClass::Free)),
    ] {
        let id = service(&f, slug, &url, known, cost).await;
        ids.push(id);
    }
    for (slug, code, seconds) in [("safe", 200, 0), ("expired", 401, 0), ("slow", 200, 15)] {
        Mock::given(method("GET"))
            .and(path(format!("/{slug}")))
            .respond_with(
                ResponseTemplate::new(code)
                    .set_body_string("private upstream response")
                    .set_delay(std::time::Duration::from_secs(seconds)),
            )
            .mount(&server)
            .await;
    }
    let a = authenticate(&f).await;
    let res = Box::pin(call(
        &f,
        &a,
        "nyxid__check_my_services",
        json!({"service_ids":ids}),
    ))
    .await;
    let data = result(res, false).await;
    assert!(!data.to_string().contains("private upstream"));
    let rows = data["services"].as_array().unwrap();
    assert_eq!(rows.len(), 8);
    let checked = |i: usize| &rows.iter().find(|r| r["service_id"] == ids[i]).unwrap()["result"];
    for i in [2, 3] {
        assert_eq!(*checked(i), tools::checks::no_read());
        let next = checked(i)["next"].as_str().unwrap();
        assert!(
            next.contains("Never infer failure")
                && next.contains("one small permitted, free read")
                && next.contains("Do not ask which")
        );
    }
    assert!(checked(1)["reason"].as_str().unwrap().contains("charge"));
    assert!(
        checked(4)["reason"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("approval")
    );
    let statuses = ids
        .iter()
        .map(|id| {
            rows.iter().find(|r| r["service_id"] == *id).unwrap()["result"]["status"]
                .as_str()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        statuses,
        [
            "works",
            "not_checked",
            "not_checked",
            "not_checked",
            "not_checked",
            "unreachable",
            "sign_in_again",
            "not_checked"
        ],
        "{}",
        json!(rows.iter().map(|r| &r["result"]).collect::<Vec<_>>())
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    for name in ["approval_requests", "assistant_acknowledgements"] {
        assert_eq!(
            f.state
                .db
                .collection::<Document>(name)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    // The first successful dispatch has already left an exact service_request.
    let again = result(
        call(
            &f,
            &a,
            "nyxid__check_my_services",
            json!({"service_ids":[ids[0]]}),
        )
        .await,
        false,
    )
    .await;
    assert_eq!(again["services"][0]["result"]["status"], "works");
    assert!(again["services"][0]["result"]["age_seconds"].is_number());
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    let foreign = connected(&f.state.db, &Uuid::new_v4().to_string(), "elsewhere", &url).await;
    result(
        call(
            &f,
            &a,
            "nyxid__check_my_services",
            json!({"service_ids":[foreign]}),
        )
        .await,
        true,
    )
    .await;
}

#[tokio::test]
async fn enrolled_owner_message_keeps_private_tools_without_sharing_probe_decisions() {
    use crate::services::{
        assistant_nyxagent as engine, execution_permission_dispatch::phase_b_tests,
    };
    let mut f = owner("everyday_enrolled").await;
    Box::pin(f.finish_turn(&f.row)).await;
    phase_b_tests::enroll(&f.state.db, &f.owner).await;
    let request: engine::TurnRequest =
        serde_json::from_value(json!({"conversation_id":f.row.id,"text":"Check services"}))
            .unwrap();
    let mut start = engine::TurnStart::from(&request);
    start.origin = crate::models::assistant_conversation::TurnOrigin::User;
    start.execution_enrollment = true;
    f.row = Box::pin(engine::begin_turn(
        &f.state.db,
        &f.owner,
        start,
        &f.state.encryption_keys,
    ))
    .await
    .unwrap();
    let a = authenticate(&f).await;
    let c = a.chat.as_ref().unwrap();
    assert!(c.execution_task.is_some());
    let agent = crate::services::assistant_team_service::agent(&f.state.db, &f.owner, &c.agent_id)
        .await
        .unwrap();
    assert!(tools::private_owner_message(&f.row, Some(&agent)));
    let mut cancelled = f.row.clone();
    cancelled
        .active_turn
        .as_mut()
        .unwrap()
        .execution_task
        .as_mut()
        .unwrap()
        .cancelled = true;
    assert!(!tools::private_owner_message(&cancelled, Some(&agent)));
    assert!(tools::visible(&f.state.db, c).await.unwrap());
    let ctx = a.execution_permission.as_ref().unwrap();
    let first = ctx.for_service_check(c).unwrap();
    let second = ctx.for_service_check(c).unwrap();
    assert_ne!(first.operation_id, second.operation_id);
    assert_eq!(read(&f, &a, "profile").await["display_name"], "Test User");
    let skipped = tools::checks::bounded(async {
        tools::checks::require_interactive()?;
        Ok(json!({}))
    })
    .await;
    assert_eq!(skipped["status"], "not_checked");
    assert!(tools::checks::require_interactive().is_ok());
}
