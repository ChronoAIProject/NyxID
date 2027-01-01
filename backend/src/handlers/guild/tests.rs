use super::*;

use std::{cell::Cell, sync::Arc};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    response::Response,
};
use chrono::Utc;
use futures::StreamExt;
use guild_client::contract::{
    event::SCHEMA_BASE,
    signing::{ID_HEADER, SIGNATURE_HEADER, Secret, TIMESTAMP_HEADER},
};
use mongodb::{
    Database,
    bson::{DateTime, Document, doc},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{
    models::guild_event::COLLECTION_NAME,
    services::{
        coordination_service::TEST_RATE_WINDOW_NOW, guild, personal_data_registry as registry,
    },
    test_utils::{
        connect_transaction_test_database, test_app_config, test_app_state, test_app_state_no_db,
        test_app_state_with_config,
    },
};

const PATH: &str = "/guild/events";
const CONTENT: &str = "application/cloudevents-batch+json";
const PEER: &str = "192.0.2.1:80";

fn app(mut state: AppState) -> Router {
    state.guild = Some(Arc::new(guild::configured()));
    crate::routes::build_router_with_state(state.clone())
        .1
        .with_state(state)
}

async fn setup() -> (Database, Router) {
    let db = connect_transaction_test_database("guild_events").await;
    guild::ensure_indexes(&db).await.unwrap();
    let router = app(test_app_state(db.clone()));
    (db, router)
}

fn event(n: usize) -> Value {
    let workspace = format!("wsp_{:026}", 1);
    let item = format!("wrk_{n:026}");
    let agent = json!({"type":"agent","id":format!("agt_{:026}", 1)});
    json!({
        "specversion":"1.0","id":format!("evt_{n:026}"),
        "source":format!("/v1/workspaces/{workspace}"),
        "type":"work_item.offered", "subject":item, "time":"2026-12-22T10:00:00.123Z",
        "datacontenttype":"application/json",
        "dataschema":format!("{SCHEMA_BASE}/work_item.offered.json"),
        "workspaceid":workspace, "sequence":format!("{n:019}"), "actortype":"system",
        "data":{"work_item":{
            "id":item,"key":"OPS-42","revision":3,"status":"queued","root_id":item,
            "assignee":agent,"originator":format!("mem_{:026}", 1),"priority":"normal",
            "creator_ref":"must-not-persist"},
            "candidates":[agent],"offer":1}
    })
}

fn post_body(body: Body) -> Request {
    Request::post(PATH)
        .header(header::CONTENT_TYPE, CONTENT)
        .extension(ConnectInfo(PEER.parse::<SocketAddr>().unwrap()))
        .body(body)
        .unwrap()
}

fn signed(bytes: Vec<u8>, delivery: usize, key: usize, offset: i64) -> Request {
    let id = format!("dlv_{delivery:026}");
    let timestamp = Utc::now().timestamp() + offset;
    let tag = guild::configured().signing_secrets[key].sign(&id, timestamp, &bytes);
    let mut req = post_body(Body::from(bytes));
    let headers = req.headers_mut();
    headers.insert(ID_HEADER, id.parse().unwrap());
    headers.insert(TIMESTAMP_HEADER, timestamp.into());
    headers.insert(SIGNATURE_HEADER, tag.parse().unwrap());
    req
}

fn batch(events: &[Value]) -> Request {
    signed(serde_json::to_vec(events).unwrap(), 1, 0, 0)
}

fn unreadable() -> Body {
    Body::from_stream(
        futures::stream::poll_fn::<Result<Bytes, std::io::Error>, _>(|_| {
            panic!("unexpected body read")
        }),
    )
}

async fn send(app: &Router, req: Request) -> Response {
    app.clone().oneshot(req).await.unwrap()
}

async fn check(app: &Router, req: Request, status: StatusCode) {
    let response = send(app, req).await;
    assert_eq!(response.status(), status);
    assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn disabled_route_is_absent_before_body_extraction() {
    let state = test_app_state_no_db().await;
    let app = crate::routes::build_router_with_state(state.clone())
        .1
        .with_state(state);
    for method in ["POST", "GET", "OPTIONS"] {
        let request = |path: &str| {
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::CONTENT_LENGTH, MAX_PUSH_BYTES + 1)
                .body(unreadable())
                .unwrap()
        };
        let missing = send(&app, request("/guild/unknown")).await;
        let actual = send(&app, request(PATH)).await;
        assert_eq!(actual.status(), StatusCode::NOT_FOUND);
        assert_eq!(actual.status(), missing.status());
        assert_eq!(actual.headers(), missing.headers());
        assert_eq!(
            to_bytes(actual.into_body(), 1024).await.unwrap(),
            to_bytes(missing.into_body(), 1024).await.unwrap()
        );
    }
}

#[test]
fn kit_rotation_and_timestamp_match_published_vectors() {
    // Public examples from Guild spec/signing/vectors.json.
    let body = br#"[{"specversion":"1.0","id":"evt_01kd2yq6v8w3x5z7a9b1c2d3e5"}]"#;
    let mut headers = HeaderMap::new();
    headers.insert(ID_HEADER, "dlv_01kd2yq6v8w3x5z7a9b1c2d3e4".parse().unwrap());
    headers.insert(TIMESTAMP_HEADER, "1797940800".parse().unwrap());
    headers.insert(SIGNATURE_HEADER, "v1,vMVhJZQhWtsTCButJgjQHj2GO9V6mCBYRzBK/nKKeio= v1,IEoaAbTFCn05aRTDzRxPvubtfjym6FQRbwO+1Kotzz8=".parse().unwrap());
    for secret in [
        "whsec_Hx4dHBsaGRgXFhUUExIREA8ODQwLCgkIBwYFBAMCAQA=",
        "whsec_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
    ] {
        let keys = [Secret::parse(secret).unwrap()];
        let verify =
            |offset: i64| guild_client::receive(&keys, &headers, body, 1797940800 + offset);
        assert!(verify(300).is_ok());
        assert!(verify(301).is_err());
        assert!(verify(-301).is_err());
    }
}

#[tokio::test]
async fn authenticates_original_bytes_and_rotation_before_decoding() {
    let (db, app) = setup().await;
    let bytes = serde_json::to_vec_pretty(&[event(1)]).unwrap();
    for offset in [-302, 302] {
        check(
            &app,
            signed(bytes.clone(), 1, 0, offset),
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    let mut changed = signed(bytes.clone(), 1, 0, 0);
    *changed.body_mut() = Body::from(serde_json::to_vec(&[event(1)]).unwrap());
    check(&app, changed, StatusCode::UNAUTHORIZED).await;
    for name in [ID_HEADER, TIMESTAMP_HEADER, SIGNATURE_HEADER] {
        let mut req = batch(&[event(1)]);
        req.headers_mut().append(name, "extra".parse().unwrap());
        check(&app, req, StatusCode::UNAUTHORIZED).await;
    }
    check(&app, post_body(Body::from("{")), StatusCode::UNAUTHORIZED).await;
    check(&app, signed(vec![b'{'], 1, 0, 0), StatusCode::BAD_REQUEST).await;
    let rows = db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    check(&app, signed(bytes, 1, 1, 0), StatusCode::ACCEPTED).await;
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 1);
}

#[tokio::test]
async fn bounds_declared_and_streamed_bytes_before_authentication() {
    let (_, app) = setup().await;
    let mut large = post_body(unreadable());
    large
        .headers_mut()
        .insert(header::CONTENT_LENGTH, (MAX_PUSH_BYTES + 1).into());
    check(&app, large, StatusCode::PAYLOAD_TOO_LARGE).await;
    let mut invalid = post_body(unreadable());
    invalid
        .headers_mut()
        .insert(header::CONTENT_LENGTH, "1, 2".parse().unwrap());
    check(&app, invalid, StatusCode::BAD_REQUEST).await;
    let mut wrong = post_body(unreadable());
    wrong
        .headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    check(&app, wrong, StatusCode::UNSUPPORTED_MEDIA_TYPE).await;
    let chunks = futures::stream::iter([
        Bytes::from(vec![0; MAX_PUSH_BYTES]),
        Bytes::from_static(b"x"),
    ])
    .map(Ok::<_, std::io::Error>)
    .chain(futures::stream::poll_fn(|_| panic!("read past limit")));
    check(
        &app,
        post_body(Body::from_stream(chunks)),
        StatusCode::PAYLOAD_TOO_LARGE,
    )
    .await;
    let mut short = batch(&[event(1)]);
    short.headers_mut().insert(header::CONTENT_LENGTH, 1.into());
    check(&app, short, StatusCode::BAD_REQUEST).await;
    let mut exact = serde_json::to_vec(&[event(1)]).unwrap();
    exact.resize(MAX_PUSH_BYTES, b' ');
    let mut req = signed(exact, 1, 0, 0);
    req.headers_mut()
        .insert(header::CONTENT_LENGTH, MAX_PUSH_BYTES.into());
    check(&app, req, StatusCode::ACCEPTED).await;
}

#[tokio::test]
async fn source_limit_ignores_untrusted_forwarding_and_precedes_body_read() {
    let db = connect_transaction_test_database("guild_limit").await;
    let mut cfg = test_app_config();
    cfg.rate_limit_per_ip_per_second = 1;
    cfg.trusted_proxy_ips.clear();
    let app = app(test_app_state_with_config(db, cfg));
    TEST_RATE_WINDOW_NOW
        .scope(Cell::new(DateTime::now()), async {
            check(&app, post_body(Body::empty()), StatusCode::UNAUTHORIZED).await;
            let mut forged = post_body(unreadable());
            forged
                .headers_mut()
                .insert("x-forwarded-for", "192.0.2.2".parse().unwrap());
            check(&app, forged, StatusCode::TOO_MANY_REQUESTS).await;
            let mut other = post_body(Body::empty());
            other
                .extensions_mut()
                .insert(ConnectInfo("192.0.2.2:80".parse::<SocketAddr>().unwrap()));
            check(&app, other, StatusCode::UNAUTHORIZED).await;
        })
        .await;
}

#[tokio::test]
async fn a_comment_naming_an_agent_has_no_work_or_turn_route() {
    let (db, app) = setup().await;
    let mut comment = event(1);
    comment["type"] = json!("comment.created");
    comment["dataschema"] = json!(format!("{SCHEMA_BASE}/comment.created.json"));
    comment["data"] = json!({
        "id":format!("cmt_{:026}",1), "work_item_id":comment["subject"],
        "author":{"type":"member","id":format!("mem_{:026}",1)},
        "mentions":[], "mentioned_agents":[format!("agt_{:026}",1)]
    });
    check(&app, batch(&[comment]), StatusCode::ACCEPTED).await;
    let rows = db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(
        rows.count_documents(doc! {"event_type":"comment.created","route":null})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.collection::<Document>(crate::models::guild_run::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn contract_changes_require_the_contract_subject_and_only_create_a_receipt() {
    let (db, app) = setup().await;
    let mut change = event(1);
    let id = format!("ctr_{:026}", 1);
    change["type"] = json!("contract.changed");
    change["dataschema"] = json!(format!("{SCHEMA_BASE}/contract.changed.json"));
    change["data"] = json!({"id":id,"revision":2,"fields":["approval"],"newest_version":1});
    check(
        &app,
        batch(std::slice::from_ref(&change)),
        StatusCode::BAD_REQUEST,
    )
    .await;
    change["subject"] = json!(id);
    check(&app, batch(&[change]), StatusCode::ACCEPTED).await;
    let rows = db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(
        rows.count_documents(doc! {"event_type":"contract.changed","route":null})
            .await
            .unwrap(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn coordinator_asks_use_the_ask_subject_without_routing_to_work() {
    let (db, app) = setup().await;
    let mut events = vec![event(1)];
    for (n, kind) in ["created", "answered", "escalated", "canceled"]
        .iter()
        .enumerate()
    {
        let mut ask = event(n + 2);
        let id = format!("ask_{:026}", n + 2);
        ask["type"] = json!(format!("ask.{kind}"));
        ask["dataschema"] = json!(format!("{SCHEMA_BASE}/ask.{kind}.json"));
        ask["subject"] = json!(id);
        ask["data"] = json!({"id":id, "revision":1, "kind":"question","state":"open",
            "from":{"type":"member","id":format!("mem_{:026}",1)},
            "to":{"type":"agent","id":format!("agt_{:026}",1)}});
        events.push(ask);
    }
    let mut wrong = events[1].clone();
    wrong["subject"] = events[0]["subject"].clone();
    check(&app, batch(&[wrong]), StatusCode::BAD_REQUEST).await;
    check(&app, batch(&events), StatusCode::ACCEPTED).await;
    let rows = db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(
        rows.count_documents(doc! {"sequence":{"$gt":1}, "route":null})
            .await
            .unwrap(),
        4
    );
}

#[tokio::test]
async fn unknown_actors_with_and_without_ids_preserve_the_offer_in_a_signed_batch() {
    let (db, app) = setup().await;
    let mut events = vec![];
    for i in 1..=2 {
        let mut seen = event(i);
        seen["actortype"] = json!("future");
        if i == 1 {
            seen["actorid"] = json!("future_opaque");
        }
        seen["type"] = json!("work_item.unclaimed");
        seen["dataschema"] = json!(format!("{SCHEMA_BASE}/work_item.unclaimed.json"));
        seen["data"] = json!({"work_item":seen["data"]["work_item"]});
        events.push(seen);
    }
    events.push(event(3));
    check(&app, batch(&events), StatusCode::ACCEPTED).await;
    let rows = db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 3);
    assert_eq!(
        rows.count_documents(doc! {"route":{"$ne":null}})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rows.count_documents(doc! {"event_type":"work_item.offered","route":{"$ne":null}})
            .await
            .unwrap(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn rejects_bad_envelopes_and_malformed_known_events_atomically() {
    let (db, app) = setup().await;
    let mut mixed = event(2);
    mixed["workspaceid"] = json!(format!("wsp_{:026}", 2));
    mixed["source"] = json!(format!("/v1/workspaces/wsp_{:026}", 2));
    let mut duplicate = event(2);
    duplicate["id"] = event(1)["id"].take();
    let mut malformed = event(2);
    malformed["data"] = json!({});
    let mut mismatch = event(2);
    mismatch["subject"] = event(1)["subject"].take();
    let mut schema = event(2);
    schema["dataschema"] = json!(format!("{SCHEMA_BASE}/future.event.json"));
    for invalid in [mixed, duplicate, malformed, mismatch, schema, event(1)] {
        check(&app, batch(&[event(1), invalid]), StatusCode::BAD_REQUEST).await;
    }
    let events: Vec<_> = (1..=101).map(event).collect();
    for invalid in [&events[..0], &events[..], &[event(2), event(1)]] {
        check(&app, batch(invalid), StatusCode::BAD_REQUEST).await;
    }
    let rows = db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    check(&app, batch(&events[..100]), StatusCode::ACCEPTED).await;
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 100);
}

#[tokio::test]
async fn concurrent_replay_and_rebatch_preserve_one_expiring_receipt_per_event() {
    let (db, app) = setup().await;
    let a = batch(&[event(1), event(3)]);
    let b = batch(&[event(1), event(3)]);
    tokio::join!(
        check(&app, a, StatusCode::ACCEPTED),
        check(&app, b, StatusCode::ACCEPTED)
    );
    let rows = db.collection::<Document>(COLLECTION_NAME);
    let filter = doc! {"sequence":3_i64};
    let original = rows.find_one(filter.clone()).await.unwrap().unwrap();
    let mut future = event(5);
    future["type"] = json!("future.event");
    future["dataschema"] = json!(format!("{SCHEMA_BASE}/future.event.json"));
    future["data"] = json!({"free_text":"must-not-persist"});
    let mut repeated = event(3);
    repeated["data"]["work_item"]
        .as_object_mut()
        .unwrap()
        .remove("creator_ref");
    let bytes = serde_json::to_vec(&[repeated, future]).unwrap();
    check(&app, signed(bytes, 2, 0, 0), StatusCode::ACCEPTED).await;
    assert_eq!(rows.find_one(filter).await.unwrap().unwrap(), original);
    assert_eq!(original.get_str("event_type").unwrap(), "work_item.offered");
    assert_eq!(
        original
            .get_datetime("expires_at")
            .unwrap()
            .timestamp_millis()
            - original
                .get_datetime("received_at")
                .unwrap()
                .timestamp_millis(),
        90 * 86400000_i64
    );
    let unknown = rows
        .find_one(doc! {"sequence":5_i64})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unknown.get_str("event_type").unwrap(), "unknown");
    assert_eq!(original.len(), 10);
    assert!(original.get_document("route").unwrap().contains_key("item"));
    assert_eq!(unknown.len(), 9);
    for row in [original, unknown] {
        assert!(uuid::Uuid::parse_str(row.get_str("_id").unwrap()).is_ok());
        assert!(!row.to_string().contains("must-not-persist"));
    }
    let mut changed = event(3);
    changed["time"] = json!("2026-12-23T10:00:00.123Z");
    check(&app, batch(&[event(2), changed]), StatusCode::BAD_REQUEST).await;
    let mut alias = event(4);
    alias["sequence"] = event(3)["sequence"].take();
    check(&app, batch(&[alias]), StatusCode::BAD_REQUEST).await;
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 3);
    let mut indexes = rows.list_indexes().await.unwrap();
    let mut ttl = None;
    while let Some(index) = indexes.next().await {
        let index = index.unwrap();
        if index.keys == doc! {"expires_at":1} {
            ttl = index.options.unwrap().expire_after;
        }
    }
    assert_eq!(ttl, Some(std::time::Duration::ZERO));
    let entry = registry::find(COLLECTION_NAME).unwrap();
    assert_eq!(entry.owner, registry::OwnerSelector::NotPersonal);
    assert!(matches!(entry.erasure, registry::Erasure::NotPersonal(_)));
    assert_eq!(
        entry.export,
        registry::Export::Excluded(registry::ExclusionReason::NotPersonal)
    );
}

#[tokio::test]
async fn failed_commit_is_unavailable_and_retry_stores_the_whole_batch() {
    let db = connect_transaction_test_database("guild_commit").await;
    guild::ensure_indexes(&db).await.unwrap();
    let mut options =
        mongodb::options::ClientOptions::parse(crate::test_utils::selected_test_database_uri())
            .await
            .unwrap();
    options.app_name = Some(db.name().to_owned());
    options.max_pool_size = Some(2);
    let client = mongodb::Client::with_options(options).unwrap();
    let app = app(test_app_state(client.database(db.name())));
    let admin = db.client().database("admin");
    admin
        .run_command(doc! {
            "configureFailPoint":"failCommand", "mode":{"times":1},
            "data":{"failCommands":["commitTransaction"],"appName":db.name(),"errorCode":2}
        })
        .await
        .unwrap();
    let response = send(&app, batch(&[event(1), event(2)])).await;
    admin
        .run_command(doc! {"configureFailPoint":"failCommand","mode":"off"})
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    let rows = db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    check(&app, batch(&[event(1), event(2)]), StatusCode::ACCEPTED).await;
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 2);
}

#[tokio::test]
async fn only_new_signed_directory_events_invalidate_the_runtime_binding() {
    let (db, app) = setup().await;
    let runtime = guild::configured().runtime_id;
    let mut changed = event(1);
    changed["type"] = json!("connection.updated");
    changed["dataschema"] = json!(format!("{SCHEMA_BASE}/connection.updated.json"));
    changed["subject"] = json!(runtime);
    changed["data"] = json!({"runtime_id":runtime,"revision":2,"connected":true,
        "scopes":["work_perform"],"delivery_state":"healthy"});
    let rows = db.collection::<Document>(crate::models::guild_share::COLLECTION_NAME);
    let workspace = changed["workspaceid"].as_str().unwrap();
    rows.insert_one(
        doc! {"agent_id":"one","workspace_id":workspace,"runtime_id":&runtime,
        "desired":true,"status":"active","sync_revision":1_i64},
    )
    .await
    .unwrap();
    rows.insert_one(
        doc! {"agent_id":"two","workspace_id":workspace,"runtime_id":"other",
        "desired":true,"status":"active","sync_revision":1_i64},
    )
    .await
    .unwrap();
    for _ in 0..2 {
        check(
            &app,
            batch(std::slice::from_ref(&changed)),
            StatusCode::ACCEPTED,
        )
        .await;
    }
    let row = rows
        .find_one(doc! {"agent_id":"one"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_str("status"), Ok("pending"));
    assert_eq!(row.get_i64("sync_revision"), Ok(2));
    assert!(row.get_datetime("due_at").is_ok());
    assert_eq!(
        rows.count_documents(doc! {"status":"active"})
            .await
            .unwrap(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn period_limits_in_a_signed_batch_use_the_workspace_or_department_subject() {
    let (db, app) = setup().await;
    let mut workspace = event(1);
    workspace["type"] = json!("limit.reached");
    workspace["dataschema"] = json!(format!("{SCHEMA_BASE}/limit.reached.json"));
    workspace["data"] = json!({"reason":"runs_per_day"});
    workspace["subject"] = workspace["workspaceid"].clone();
    let mut department = event(2);
    department["type"] = workspace["type"].clone();
    department["dataschema"] = workspace["dataschema"].clone();
    department["subject"] = json!(format!("dep_{:026}", 1));
    department["data"] = json!({"reason":"spend_per_period","department_id":department["subject"]});
    for (mut wrong, prefix) in [(workspace.clone(), "wsp"), (department.clone(), "dep")] {
        wrong["subject"] = json!(format!("{prefix}_{:026}", 2));
        check(&app, batch(&[wrong, event(3)]), StatusCode::BAD_REQUEST).await;
    }
    let receipts = db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(receipts.count_documents(doc! {}).await.unwrap(), 0);
    let mut line = event(3);
    line["type"] = workspace["type"].clone();
    line["dataschema"] = workspace["dataschema"].clone();
    line["data"] = json!({"reason":"asks","root_id":format!("wrk_{:026}",1)});
    check(
        &app,
        batch(&[workspace, department, line, event(4)]),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(receipts.count_documents(doc! {}).await.unwrap(), 4);
    assert_eq!(
        receipts
            .count_documents(doc! {"event_type":"limit.reached","route":{"$exists":false}})
            .await
            .unwrap(),
        3
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn unclaimed_and_unrouted_notices_require_the_exact_item_and_never_offer_work() {
    let (db, app) = setup().await;
    for (n, kind) in [(1, "work_item.unclaimed"), (2, "work_item.unrouted")] {
        let mut notice = event(n);
        notice["type"] = json!(kind);
        notice["dataschema"] = json!(format!("{SCHEMA_BASE}/{kind}.json"));
        notice["data"] = json!({"work_item":notice["data"]["work_item"]});
        let mut wrong = notice.clone();
        wrong["subject"] = event(3)["subject"].take();
        check(&app, batch(&[wrong]), StatusCode::BAD_REQUEST).await;
        check(&app, batch(&[notice]), StatusCode::ACCEPTED).await;
        let receipt = db
            .collection::<Document>(COLLECTION_NAME)
            .find_one(doc! {"event_type":kind})
            .await
            .unwrap()
            .unwrap();
        assert!(!receipt.contains_key("route"));
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_signed_archive_notice_checks_only_the_archived_live_agent() {
    let (db, app) = setup().await;
    let runtime = guild::configured().runtime_id;
    let notice = |n: usize, agent: &str, state: &str, field: &str| {
        let mut e = event(n);
        let subject = format!("agt_{:026}", 1);
        e["type"] = json!("agent.updated");
        e["dataschema"] = json!(format!("{SCHEMA_BASE}/agent.updated.json"));
        e["subject"] = json!(subject);
        e["data"] = json!({"id":subject,"revision":n,"fields":[field],"runtime_id":runtime,
            "external_id":agent,"state":state});
        e
    };
    let rows = db.collection::<Document>(crate::models::guild_share::COLLECTION_NAME);
    let workspace = format!("wsp_{:026}", 1);
    for (agent, live) in [("one", true), ("two", true), ("three", false)] {
        rows.insert_one(
            doc! {"agent_id":agent,"workspace_id":&workspace,"runtime_id":&runtime,
            "desired":true,"may_be_live":live,"status":"active","sync_revision":1_i64},
        )
        .await
        .unwrap();
    }
    let quiet = [
        notice(1, "one", "active", "state"),
        notice(2, "one", "archived", "name"),
        notice(3, "three", "archived", "state"),
    ];
    check(&app, batch(&quiet), StatusCode::ACCEPTED).await;
    let pending = || rows.count_documents(doc! {"status":"pending"});
    assert_eq!(pending().await.unwrap(), 0);
    let ended = notice(4, "one", "archived", "state");
    for delivery in [2, 3] {
        let bytes = serde_json::to_vec(std::slice::from_ref(&ended)).unwrap();
        check(&app, signed(bytes, delivery, 0, 0), StatusCode::ACCEPTED).await;
    }
    assert_eq!(pending().await.unwrap(), 1);
    let row = rows
        .find_one(doc! {"agent_id":"one"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.get_str("status"), Ok("pending"));
    assert_eq!(row.get_i64("sync_revision"), Ok(2));
    db.drop().await.unwrap();
}
