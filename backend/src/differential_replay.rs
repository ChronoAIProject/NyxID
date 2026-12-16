//! Test-only, isolated replay. See docs/BACKEND_TESTING.md.
use axum::{
    Router,
    extract::{Query, State},
    routing::get,
};
use bson::{Bson, Document, doc};
use futures::TryStreamExt;
use mongodb::{
    Database,
    event::{EventHandler, command::CommandEvent},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use crate::{
    handlers::channel_relay::{ListMessagesQuery, list_agent_conversations},
    models::{api_key, channel_conversation, provider_config, user_provider_token},
    mw::auth::AuthMethod,
    services::{credential_record_service as records, oauth_flow},
    test_utils::{
        connect_test_database_with_command_handler, test_app_state, test_auth_user,
        test_encryption_keys,
    },
};

const OWNER: &str = "00000000-0000-4000-8000-000000000001";
const KEY: &str = "00000000-0000-4000-8000-000000000002";
const TOKEN: &str = "00000000-0000-4000-8000-000000000003";
const PROVIDER: &str = "00000000-0000-4000-8000-000000000004";
const FIXED: bson::DateTime = bson::DateTime::from_millis(1_700_000_000_000);

fn difference(left: &Value, right: &Value, path: &str) -> Option<String> {
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            for key in a.keys().chain(b.keys().filter(|k| !a.contains_key(*k))) {
                let next = format!("{path}/{key}");
                match (a.get(key), b.get(key)) {
                    (Some(x), Some(y)) => {
                        if let Some(diff) = difference(x, y, &next) {
                            return Some(diff);
                        }
                    }
                    _ => return Some(next),
                }
            }
            None
        }
        (Value::Array(a), Value::Array(b)) => a
            .iter()
            .zip(b)
            .enumerate()
            .find_map(|(i, (x, y))| difference(x, y, &format!("{path}/{i}")))
            .or_else(|| (a.len() != b.len()).then(|| format!("{path}/length"))),
        _ => (left != right).then(|| path.to_owned()),
    }
}

pub(crate) fn compare(name: &str, first: Value, second: Value) {
    let check = |expected: &Value, label: &str| {
        if let Some(path) = difference(expected, &second, "") {
            panic!("{name} differs from {label} at {path}");
        }
    };
    check(&first, "repeat");
    if let Some(dir) = std::env::var_os("NYXID_REPLAY_BASELINE") {
        let file = PathBuf::from(dir).join(format!("{name}.json"));
        check(
            &serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap(),
            "baseline",
        );
    }
    if let Some(dir) = std::env::var_os("NYXID_REPLAY_OUTPUT") {
        let file = PathBuf::from(dir).join(format!("{name}.json"));
        let writer = std::fs::File::create_new(file).unwrap();
        serde_json::to_writer_pretty(writer, &second).unwrap();
    }
}

// These fixtures issue sequential operations. WireMock records receipt on the
// same timeline as command starts, before the caller can observe its reply.
#[derive(Clone, Default)]
struct Trace(Arc<Mutex<Vec<Document>>>);
impl Trace {
    async fn database(&self) -> Database {
        let events = self.clone();
        connect_test_database_with_command_handler(
            "diff_replay",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(start) = event {
                    let mut cmd = start.command;
                    for key in [
                        "$db",
                        "$clusterTime",
                        "lsid",
                        "txnNumber",
                        "$readPreference",
                    ] {
                        cmd.remove(key);
                    }
                    events.push(doc! {"mongo":start.command_name,"command":cmd});
                }
            }),
        )
        .await
        .expect("disposable MongoDB replica set")
    }
    fn push(&self, doc: Document) {
        self.0.lock().unwrap().push(doc);
    }
    fn take(&self) -> Vec<Document> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

async fn snapshot(db: &Database) -> Document {
    let mut result = Document::new();
    for name in [
        api_key::COLLECTION_NAME,
        channel_conversation::COLLECTION_NAME,
        provider_config::COLLECTION_NAME,
        user_provider_token::COLLECTION_NAME,
        "personal_erasure_effects",
        "personal_owner_write_fences",
    ] {
        let rows: Vec<Document> = db
            .collection(name)
            .find(doc! {})
            .sort(doc! {"_id":1})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        result.insert(name, rows);
    }
    result
}

async fn conversations(active: bool) -> Value {
    let trace = Trace::default();
    let db = trace.database().await;
    db.collection::<Document>(api_key::COLLECTION_NAME)
        .insert_one(doc! {
            "_id":KEY,"user_id":OWNER,"name":"agent","key_prefix":"nyxid_ag",
            "key_hash":"deadbeef".repeat(8),"scopes":"read","is_active":active,"created_at":FIXED,
            "state_version":1_i64,"allowed_service_ids":[],"allowed_node_ids":[],
            "allow_all_services":true,"allow_all_nodes":true,
        })
        .await
        .unwrap();
    db.collection::<Document>(channel_conversation::COLLECTION_NAME).insert_one(doc!{
        "_id":"00000000-0000-4000-8000-000000000005","user_id":OWNER,
        "platform":"telegram","platform_conversation_type":"private","platform_conversation_id":"chat_123",
        "agent_api_key_id":KEY,"default_agent":false,"allow_agent_initiated":true,
        "is_active":true,"created_at":FIXED,"updated_at":FIXED,"last_message_at":FIXED,
    }).await.unwrap();
    let mut auth = test_auth_user(OWNER);
    auth.auth_method = AuthMethod::ApiKey;
    auth.api_key_id = Some(KEY.to_owned());
    let state = test_app_state(db.clone());
    let path = "/api/v1/channel-relay/conversations";
    let app = Router::new().route(
        path,
        get(move |query: Query<ListMessagesQuery>| {
            list_agent_conversations(State(state), auth, query)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let input = format!("{path}?page=1&per_page=50");
    let before = snapshot(&db).await;
    trace.take();
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{addr}{input}"))
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body: Value = response.json().await.unwrap();
    let events = trace.take();
    task.abort();
    let after = snapshot(&db).await;
    db.drop().await.unwrap();
    assert_eq!(before, after);
    if active {
        assert_eq!(status, 200);
        assert_eq!(body["total"], 1);
        assert!(body["conversations"][0]["capabilities"].is_object());
    } else {
        assert_eq!(status, 401);
    }
    assert!(!events.is_empty());
    json!({"input":input,"initial":before,"response":{"status":status,"body":body},"events":events,"final":after})
}

#[tokio::test]
async fn channel_discovery() {
    for (name, active) in [("discovery", true), ("inactive", false)] {
        compare(
            name,
            conversations(active).await,
            conversations(active).await,
        );
    }
}

// Keep fixture ciphertext equality (including repeated references in CAS
// predicates) without exporting key material. Only the known seeded values
// may appear in this rejected refresh.
fn normalize(value: &mut Bson, secrets: &[(Bson, &str)], url: &str, attempt: &str) {
    if let Some((_, label)) = secrets.iter().find(|(v, _)| v == value) {
        *value = Bson::String(label.to_string());
        return;
    }
    match value {
        Bson::Array(items) => {
            for item in items {
                normalize(item, secrets, url, attempt)
            }
        }
        Bson::Document(doc) => {
            for (key, v) in doc.iter_mut() {
                if key.ends_with("_encrypted")
                    && !matches!(v, Bson::Null | Bson::Document(_) | Bson::Int32(_))
                {
                    assert!(secrets.iter().any(|(x, _)| x == v), "unexpected credential");
                }
                normalize(v, secrets, url, attempt)
            }
        }
        Bson::String(s) if s == url => *s = "<token-url>".into(),
        Bson::String(s) if s == attempt => *s = "<attempt>".into(),
        Bson::DateTime(t) if *t != FIXED => *value = Bson::String("<clock>".into()),
        _ => {}
    }
}

async fn refresh() -> Value {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let trace = Trace::default();
    let db = trace.database().await;
    let server = MockServer::start().await;
    let url = format!("{}/token", server.uri());
    let observer = trace.clone();
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(move |req: &wiremock::Request| {
            let body = String::from_utf8(req.body.clone()).unwrap();
            observer.push(doc! {"upstream":"POST /token","body":body,
            "content_type":req.headers["content-type"].to_str().unwrap(),
            "authorization":req.headers.contains_key("authorization")});
            ResponseTemplate::new(400).set_body_json(json!({"error":"invalid_grant"}))
        })
        .expect(1)
        .mount(&server)
        .await;
    let keys = test_encryption_keys();
    let providers = provider_config::COLLECTION_NAME;
    let tokens = user_provider_token::COLLECTION_NAME;
    let mut provider = doc! {
        "_id":PROVIDER,"name":"Replay","slug":"replay","provider_type":"oauth2",
        "supports_pkce":true,"created_by":"system","is_active":true,"credential_mode":"admin",
        "token_url":&url,"token_endpoint_auth_method":"client_secret_post",
        "created_at":FIXED,"updated_at":FIXED,
    };
    let mut token = doc! {
        "_id":TOKEN,"provider_config_id":PROVIDER,"user_id":OWNER,"token_type":"oauth2",
        "status":"active","state_version":1_i64,"created_at":FIXED,"updated_at":FIXED,
    };
    let mut secrets = Vec::new();
    for (row, collection, id, owner, fields) in [
        (
            &mut provider,
            providers,
            PROVIDER,
            records::PLATFORM_OWNER,
            [
                ("client_id_encrypted", "fixture-id"),
                ("client_secret_encrypted", "fixture-secret"),
            ],
        ),
        (
            &mut token,
            tokens,
            TOKEN,
            OWNER,
            [
                ("access_token_encrypted", "fixture-access"),
                ("refresh_token_encrypted", "fixture-refresh"),
            ],
        ),
    ] {
        let mut versions = Default::default();
        for (field, plain) in fields {
            let bytes = records::encrypt(&keys, collection, id, owner, field, plain.as_bytes())
                .await
                .unwrap();
            records::mark_version(&mut versions, &keys, field);
            let binary = Bson::Binary(bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes,
            });
            secrets.push((binary.clone(), field));
            row.insert(field, binary);
        }
        row.insert(records::VERSIONS, bson::to_bson(&versions).unwrap());
        db.collection::<Document>(collection)
            .insert_one(&*row)
            .await
            .unwrap();
    }
    let stored = bson::from_document(token).unwrap();
    let before = snapshot(&db).await;
    trace.take();
    let result = oauth_flow::refresh_oauth_token(&db, &keys, &stored).await;
    let events = trace.take();
    let after = snapshot(&db).await;
    db.drop().await.unwrap();
    server.verify().await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert!(!request.headers.contains_key("authorization"));
    let mut form: Vec<_> = url::form_urlencoded::parse(&request.body).collect();
    form.sort();
    assert!(form.iter().map(|(k, v)| (k.as_ref(), v.as_ref())).eq([
        ("client_id", "fixture-id"),
        ("client_secret", "fixture-secret"),
        ("grant_type", "refresh_token"),
        ("refresh_token", "fixture-refresh")
    ]));
    let Err(crate::errors::AppError::Internal(reason)) = result else {
        panic!("expected rejected refresh")
    };
    assert!(reason.contains("400"));
    let row = after.get_array(tokens).unwrap()[0].as_document().unwrap();
    assert_eq!(row.get_str("status").unwrap(), "refresh_failed");
    for field in ["access_token_encrypted", "refresh_token_encrypted"] {
        assert!(
            row.get(field)
                == before.get_array(tokens).unwrap()[0]
                    .as_document()
                    .unwrap()
                    .get(field)
        );
    }
    let attempt = events
        .iter()
        .filter_map(|e| e.get_document("command").ok())
        .filter_map(|cmd| cmd.get_array("documents").ok())
        .flatten()
        .filter_map(Bson::as_document)
        .find(|d| d.get_str("kind") == Ok("oauth_issuance"))
        .unwrap()
        .get_str("_id")
        .unwrap()
        .to_owned();
    let mut record = Bson::Document(
        doc! {"input":TOKEN,"initial":before,"response":reason,"events":events,"final":after},
    );
    normalize(&mut record, &secrets, &url, &attempt);
    serde_json::to_value(record).unwrap()
}

#[tokio::test]
async fn rejected_refresh() {
    compare("refresh", refresh().await, refresh().await);
}

#[test]
fn identifies_regressions() {
    let expected = json!({"response":{"status":200},"events":[{"upstream":"POST /token"},{"command":{"updates":[{"status":"active"}]}}]});
    for path in [
        "/response/status",
        "/events/0/upstream",
        "/events/1/command/updates/0/status",
    ] {
        let mut changed = expected.clone();
        *changed.pointer_mut(path).unwrap() = Value::Null;
        assert_eq!(difference(&expected, &changed, "").as_deref(), Some(path));
    }
}
