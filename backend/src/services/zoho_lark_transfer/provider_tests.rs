use super::*;
use axum::{
    Json, Router,
    extract::{Query, State},
    http::HeaderMap,
    response::IntoResponse,
    routing::{get, post},
};
use base64::Engine as _;
use futures::TryStreamExt as _;
use mongodb::bson::doc;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Write,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tower::ServiceExt;
use tracing::instrument::WithSubscriber as _;
use uuid::Uuid;

use crate::{
    crypto::jwt,
    models::{
        downstream_service::{self, DownstreamService},
        user::{self, UserType},
        user_endpoint::{self, UserEndpoint},
        user_service::{self, UserService},
    },
    services::user_api_key_service,
    test_utils,
};

pub(crate) const ATTACHMENT: &[u8] = b"synthetic-private-record-marker\0\xff\xf0\r\n";
pub(crate) const NAME: &str = "虚构-onboarding.bin";

#[derive(Clone, Default)]
struct TraceOutput(Arc<Mutex<Vec<u8>>>);

impl Write for TraceOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Vendor {
    denied_source: AtomicBool,
    denied_destination: AtomicBool,
    lose_receipt: AtomicBool,
    pub(crate) downloads: AtomicUsize,
    pub(crate) uploads: Mutex<Vec<(String, String, Bytes)>>,
}

pub(crate) async fn mcp_fixture(
    state: &AppState,
    owner: &str,
) -> (TransferScope, Arc<Vendor>, tokio::task::JoinHandle<()>) {
    test_utils::set_test_approval_preference(&state.db, owner, false).await;
    let vendor = Arc::new(Vendor::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mock = vendor_router(vendor.clone());
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let source = fixture_connection(state, owner, Leg::Zoho, format!("{base}/api")).await;
    let destination =
        fixture_connection(state, owner, Leg::Lark, format!("{base}/open-apis")).await;
    (
        TransferScope {
            source_connection_id: source,
            account_id: "1".into(),
            folder_id: "2".into(),
            message_id: "3".into(),
            attachment_id: "4".into(),
            destination_connection_id: destination,
            destination_folder_token: "folder_ok".into(),
        },
        vendor,
        server,
    )
}

async fn fixture_connection(state: &AppState, owner: &str, leg: Leg, base: String) -> String {
    let mut catalog = downstream_service::test_helpers::dummy_service();
    catalog.id = Uuid::new_v4().to_string();
    catalog.slug = leg.catalog_slug().into();
    catalog.base_url = base.clone();
    catalog.service_category = "connection".into();
    catalog.auth_method = "bearer".into();
    catalog.requires_user_credential = true;
    catalog.visibility = "public".into();
    catalog.auth_scheme = matches!(leg, Leg::Zoho).then(|| "Zoho-oauthtoken".into());
    state
        .db
        .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();

    let credential = user_api_key_service::create_api_key(
        &state.db,
        &state.encryption_keys,
        owner,
        user_api_key_service::CreateApiKeyParams {
            label: "Synthetic connection",
            credential_type: "bearer",
            credential: "synthetic-test-credential",
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "active",
            source: Some("user_created"),
            source_id: None,
        },
    )
    .await
    .unwrap();
    let endpoint = Uuid::new_v4().to_string();
    state
        .db
        .collection::<UserEndpoint>(user_endpoint::COLLECTION_NAME)
        .insert_one(test_utils::test_user_endpoint(
            &endpoint,
            owner,
            &catalog.slug,
            &base,
            None,
            Some(&catalog.id),
        ))
        .await
        .unwrap();
    let mut connection = test_utils::test_user_service(
        &Uuid::new_v4().to_string(),
        owner,
        &catalog.slug,
        &endpoint,
        Some(&catalog.id),
        None,
    );
    connection.api_key_id = Some(credential.id);
    connection.auth_method = "bearer".into();
    connection.auth_key_name = "Authorization".into();
    state
        .db
        .collection::<UserService>(user_service::COLLECTION_NAME)
        .insert_one(&connection)
        .await
        .unwrap();
    connection.id
}

fn take_text_field<'a>(form: &'a [u8], next: &str) -> (String, &'a [u8]) {
    let end = form
        .windows(next.len())
        .position(|bytes| bytes == next.as_bytes())
        .unwrap();
    let text = std::str::from_utf8(form[..end].strip_suffix(b"\r\n").unwrap()).unwrap();
    (text.to_owned(), &form[end + next.len()..])
}

fn check_lark_credential(headers: &HeaderMap, folder: &str) {
    let expected = if folder == "folder_node" {
        "Bearer synthetic-node-credential"
    } else {
        "Bearer synthetic-test-credential"
    };
    assert_eq!(headers["authorization"], expected);
}

fn vendor_router(vendor: Arc<Vendor>) -> Router {
    Router::new()
        .route("/api/accounts/1/folders/2/messages/3/attachmentinfo", get(
            |State(vendor): State<Arc<Vendor>>, headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Zoho-oauthtoken synthetic-test-credential");
                if vendor.denied_source.load(Ordering::SeqCst) {
                    return (StatusCode::FORBIDDEN, "synthetic upstream private denial").into_response();
                }
                Json(json!({"status":{"code":200},"data":{"messageId":"3","attachments":[
                    {"attachmentId":"4","attachmentName":NAME,"attachmentSize":ATTACHMENT.len()}
                ]}})).into_response()
            },
        ))
        .route("/api/accounts/1/folders/2/messages/3/attachments/4", get(
            |State(vendor): State<Arc<Vendor>>, headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Zoho-oauthtoken synthetic-test-credential");
                vendor.downloads.fetch_add(1, Ordering::SeqCst);
                ([(header::CONTENT_TYPE, "application/octet-stream")], ATTACHMENT)
            },
        ))
        .route("/open-apis/drive/v1/files", get(
            |Query(query): Query<HashMap<String, String>>, headers: HeaderMap| async move {
                check_lark_credential(&headers, &query["folder_token"]);
                assert!(matches!(query["folder_token"].as_str(), "folder_ok" | "folder_lost" | "folder_denied" | "folder_revoked" | "folder_source_denied" | "folder_node"));
                assert_eq!(query["page_size"], "1");
                Json(json!({"code":0,"data":{"files":[]}}))
            },
        ))
        .route("/open-apis/drive/v1/files/upload_prepare", post(
            |State(vendor): State<Arc<Vendor>>, headers: HeaderMap, Json(body): Json<Value>| async move {
                check_lark_credential(&headers, body["parent_node"].as_str().unwrap());
                assert_eq!(body["parent_type"], "explorer");
                assert_eq!(body["file_name"], NAME);
                assert_eq!(body["size"], ATTACHMENT.len());
                assert!(body.get("file").is_none());
                if vendor.denied_destination.load(Ordering::SeqCst) {
                    return (StatusCode::FORBIDDEN, Json(json!({"code":1061004}))).into_response();
                }
                Json(json!({"code":0,"data":{"upload_id":"999"}})).into_response()
            },
        ))
        .route("/open-apis/drive/v1/files/upload_all", post(
            |State(vendor): State<Arc<Vendor>>, headers: HeaderMap, form: Bytes| async move {
                let boundary = headers["content-type"].to_str().unwrap()
                    .strip_prefix("multipart/form-data; boundary=").unwrap();
                let expected_text = ["file_name", "parent_type", "parent_node", "size"]
                    .map(|field| format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n"));
                let form = form.strip_prefix(expected_text[0].as_bytes()).unwrap();
                let (name, form) = take_text_field(form, &expected_text[1]);
                let (parent_type, form) = take_text_field(form, &expected_text[2]);
                let (folder, form) = take_text_field(form, &expected_text[3]);
                check_lark_credential(&headers, &folder);
                assert_eq!(name, NAME);
                assert_eq!(parent_type, "explorer");
                let file_header = format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{NAME}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                );
                let (size, file) = take_text_field(form, &file_header);
                assert_eq!(size, ATTACHMENT.len().to_string());
                let file = file.strip_suffix(format!("\r\n--{boundary}--\r\n").as_bytes()).unwrap();
                vendor.uploads.lock().unwrap().push((folder, name, Bytes::copy_from_slice(file)));
                if vendor.lose_receipt.load(Ordering::SeqCst) {
                    // The write happened. The response carries no usable identity.
                    return (StatusCode::BAD_GATEWAY, "lost response after writing").into_response();
                }
                Json(json!({"code":0,"data":{"file_token":"synthetic_file_1","url":"private vendor URL"}})).into_response()
            },
        ))
        .with_state(vendor)
}

async fn http_call(router: &Router, bearer: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = Box::pin(router.clone().oneshot(request)).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[test]
fn real_transfer_http_keeps_bytes_inside_proxy_and_fences_lost_receipt() {
    test_utils::run_native_journey_test("zoho-lark-transfer", || async {
        let trace = TraceOutput::default();
        let writer = trace.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::TRACE)
            .finish();
        Box::pin(exercise_provider_routes())
            .with_subscriber(subscriber)
            .await;
        assert_private_bytes_absent(&String::from_utf8_lossy(&trace.0.lock().unwrap()));
    });
}

fn assert_private_bytes_absent(text: &str) {
    assert!(!text.contains("synthetic-private-record-marker"));
    assert!(!text.contains(&base64::engine::general_purpose::STANDARD.encode(ATTACHMENT)));
    assert!(!text.contains("synthetic upstream private denial"));
}

async fn exercise_provider_routes() {
    let db = test_utils::connect_transaction_test_database("zoho_lark_provider").await;
    crate::db::ensure_indexes(&db).await.unwrap();
    let actor = Uuid::new_v4();
    let owner = actor.to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_utils::test_user(&owner, UserType::Person))
        .await
        .unwrap();
    test_utils::set_test_approval_preference(&db, &owner, false).await;
    let state = test_utils::test_app_state(db.clone());
    let token = jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &actor,
        "openid profile proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let (public, private) = crate::routes::build_router_with_state(state.clone());
    let router = public.merge(private).with_state(state.clone());

    let vendor = Arc::new(Vendor::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mock = vendor_router(vendor.clone());
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let source = fixture_connection(&state, &owner, Leg::Zoho, format!("{base}/api")).await;
    let destination =
        fixture_connection(&state, &owner, Leg::Lark, format!("{base}/open-apis")).await;
    for (folder, result) in [
        ("folder_source_denied", "source_denied"),
        ("folder_ok", "succeeded"),
        ("folder_node", "succeeded"),
        ("folder_lost", "uncertain"),
        ("folder_denied", "destination_denied"),
        ("folder_revoked", "connection_revoked"),
    ] {
        let node = if folder == "folder_node" {
            let node = crate::handlers::proxy::proxy_resolution_integration_tests::start_transfer_test_node(
                &state, &owner, &format!("{base}/open-apis"),
            ).await;
            db.collection::<UserService>(user_service::COLLECTION_NAME)
                .update_one(doc! {"_id":&destination}, doc! {"$set":{"node_id":&node.0}})
                .await
                .unwrap();
            Some(node)
        } else {
            None
        };
        let (status, review) = http_call(&router, &token, "/api/v1/zoho-lark-transfers/review", json!({
            "source_connection_id":source, "account_id":"1", "folder_id":"2", "message_id":"3", "attachment_id":"4",
            "destination_connection_id":destination, "destination_folder_token":folder,
        })).await;
        assert_eq!(status, StatusCode::OK, "{review}");
        assert_eq!(review["status"], "confirmation_required");
        assert_eq!(review["filename"], NAME);
        assert_eq!(review["size"], ATTACHMENT.len());
        let downloads_before = vendor.downloads.load(Ordering::SeqCst);
        let uploads_before = vendor.uploads.lock().unwrap().len();
        if result == "source_denied" {
            vendor.denied_source.store(true, Ordering::SeqCst);
        }
        if result == "destination_denied" {
            vendor.denied_destination.store(true, Ordering::SeqCst);
        }
        if result == "connection_revoked" {
            db.collection::<UserService>(user_service::COLLECTION_NAME)
                .update_one(doc! {"_id":&destination}, doc! {"$set":{"is_active":false}})
                .await
                .unwrap();
        }
        vendor
            .lose_receipt
            .store(result == "uncertain", Ordering::SeqCst);
        let path = format!(
            "/api/v1/zoho-lark-transfers/{}/confirm",
            review["id"].as_str().unwrap()
        );
        let confirmation = json!({"confirmation":review["confirmation"]});
        let (status, receipt) = http_call(&router, &token, &path, confirmation.clone()).await;
        if matches!(result, "succeeded" | "uncertain") {
            assert_eq!(status, StatusCode::OK, "{receipt}");
            let expected = if result == "succeeded" {
                json!({"status":"succeeded","file_token":"synthetic_file_1"})
            } else {
                json!({"status":"uncertain"})
            };
            assert_eq!(receipt, expected);
            assert_eq!(
                http_call(&router, &token, &path, confirmation).await,
                (status, expected)
            );
            assert_eq!(
                vendor.downloads.load(Ordering::SeqCst),
                downloads_before + 1
            );
            let uploads = vendor.uploads.lock().unwrap();
            assert_eq!(uploads.len(), uploads_before + 1);
            let (actual_folder, actual_name, bytes) = uploads.last().unwrap();
            assert_eq!(actual_folder, folder);
            assert_eq!(actual_name, NAME);
            assert_eq!(Sha256::digest(bytes), Sha256::digest(ATTACHMENT));
            assert_eq!(bytes.as_ref(), ATTACHMENT);
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN, "{receipt}");
            assert!(
                !receipt
                    .to_string()
                    .contains("synthetic upstream private denial")
            );
            assert_eq!(vendor.uploads.lock().unwrap().len(), uploads_before);
            if result != "destination_denied" {
                assert_eq!(vendor.downloads.load(Ordering::SeqCst), downloads_before);
            }
        }
        vendor.denied_source.store(false, Ordering::SeqCst);
        vendor.denied_destination.store(false, Ordering::SeqCst);
        if let Some((_, executor, server)) = node {
            executor.await.unwrap();
            server.abort();
            db.collection::<UserService>(user_service::COLLECTION_NAME)
                .update_one(doc! {"_id":&destination}, doc! {"$unset":{"node_id":""}})
                .await
                .unwrap();
        }
    }
    assert_eq!(
        db.collection::<mongodb::bson::Document>("assistant_attachments")
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    let audits = db
        .collection::<mongodb::bson::Document>(crate::models::audit_log::COLLECTION_NAME)
        .find(doc! {})
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert!(!audits.is_empty());
    assert_private_bytes_absent(&format!("{audits:?}"));
    server.abort();
    db.drop().await.unwrap();
}
