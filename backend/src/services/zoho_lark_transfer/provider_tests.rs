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
use tokio::sync::Notify;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber as _;
use uuid::Uuid;

use crate::{
    crypto::jwt,
    handlers::proxy::proxy_resolution_integration_tests::NodeTestHttpClientBuilder,
    models::{
        downstream_service::{self, DownstreamService},
        user::{self, UserType},
        user_endpoint::{self, UserEndpoint},
        user_service::{self, UserService},
    },
    services::user_api_key_service,
    test_utils,
};

tokio::task_local! {
    static BEFORE_UPLOAD_GUARD: std::cell::RefCell<Option<futures::future::BoxFuture<'static, ()>>>;
}

pub(super) async fn before_upload_guard() {
    let action = BEFORE_UPLOAD_GUARD
        .try_with(|slot| slot.borrow_mut().take())
        .ok()
        .flatten();
    if let Some(action) = action {
        action.await;
    }
}

pub(crate) async fn at_upload_guard<F: std::future::Future>(
    action: futures::future::BoxFuture<'static, ()>,
    future: F,
) -> F::Output {
    BEFORE_UPLOAD_GUARD
        .scope(std::cell::RefCell::new(Some(action)), future)
        .await
}

#[tokio::test]
async fn documented_metadata_error_statuses_keep_safe_denial_projection() {
    for (leg, status, body) in [
        (
            Leg::Zoho,
            StatusCode::BAD_REQUEST,
            json!({"status":{"code":400},"data":{"moreInfo":"synthetic upstream private denial"}}),
        ),
        (
            Leg::Lark,
            StatusCode::BAD_REQUEST,
            json!({"code":1061041,"data":{}}),
        ),
        (
            Leg::Lark,
            StatusCode::BAD_REQUEST,
            json!({"code":1061044,"data":{"diagnostic":"synthetic upstream private denial"}}),
        ),
    ] {
        let response = Response::builder()
            .status(status)
            .body(Body::from(body.to_string()))
            .unwrap();
        let error = metadata_body(leg, Ok(response), MAX_METADATA_BYTES)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), leg.denied().to_string());
    }
    let response = Response::builder()
        .status(StatusCode::BAD_REQUEST)
        .body(Body::from(r#"{"code":9999999}"#))
        .unwrap();
    assert_eq!(
        metadata_body(Leg::Lark, Ok(response), MAX_METADATA_BYTES)
            .await
            .unwrap_err()
            .status_code(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn upload_all_permission_denials_never_report_write_receipts() {
    for (code, documented_status) in [
        (1061003, StatusCode::NOT_FOUND),
        (1061004, StatusCode::FORBIDDEN),
        (1061041, StatusCode::BAD_REQUEST),
        (1061044, StatusCode::BAD_REQUEST),
        (1061073, StatusCode::FORBIDDEN),
        (1061500, StatusCode::FORBIDDEN),
    ] {
        for status in [StatusCode::OK, documented_status] {
            for data in [
                Value::Null,
                json!({}),
                json!({"diagnostic":"synthetic private denial"}),
            ] {
                let response = Response::builder()
                    .status(status)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"code":code,"data":data}).to_string()))
                    .unwrap();
                match interpret_upload(Ok(response)).await {
                    UploadOutcome::Rejected(error) => {
                        assert_eq!(error.status_code(), StatusCode::FORBIDDEN);
                        assert_eq!(error.to_string(), Leg::Lark.denied().to_string());
                    }
                    UploadOutcome::Succeeded { .. } => {
                        panic!("permission denial {code} in HTTP {status} reported a write receipt")
                    }
                    UploadOutcome::Uncertain => {
                        panic!(
                            "permission denial {code} in HTTP {status} reported an uncertain receipt"
                        )
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn upload_all_unproven_responses_remain_uncertain() {
    for (status, body) in [
        (StatusCode::OK, "synthetic malformed response"),
        (StatusCode::OK, r#"{"code":9999999}"#),
        (StatusCode::FORBIDDEN, r#"{"code":9999999}"#),
        (StatusCode::OK, r#"{"code":0}"#),
        (StatusCode::OK, r#"{"code":0,"data":{"file_token":""}}"#),
        (StatusCode::OK, r#"{"code":1061044,"data":false}"#),
        (StatusCode::BAD_GATEWAY, r#"{"code":1061004}"#),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"code":1061044,"data":{}}"#,
        ),
        (StatusCode::FORBIDDEN, r#"{"code":1061003}"#),
        (
            StatusCode::OK,
            r#"{"code":1061004,"data":{"file_token":"synthetic_file_1"}}"#,
        ),
        (
            StatusCode::BAD_GATEWAY,
            r#"{"code":0,"data":{"file_token":"synthetic_file_1"}}"#,
        ),
    ] {
        let response = Response::builder()
            .status(status)
            .body(Body::from(body))
            .unwrap();
        assert!(matches!(
            interpret_upload(Ok(response)).await,
            UploadOutcome::Uncertain
        ));
    }
    for error in [AppError::NodeProxyTimeout, Leg::Lark.denied()] {
        assert!(matches!(
            interpret_upload(Err(error)).await,
            UploadOutcome::Uncertain
        ));
    }
}

#[tokio::test]
async fn zoho_metadata_errors_are_projected_before_success_decoding() {
    let scope = metadata_scope();
    for code in [400, 401, 403, 404] {
        let body = json!({
            "status":{"code":code,"description":"synthetic upstream private denial"},
            "data":{"moreInfo":"synthetic upstream private denial"}
        });
        let error = parse_zoho_metadata(&serde_json::to_vec(&body).unwrap(), &scope).unwrap_err();
        assert_eq!(error.to_string(), Leg::Zoho.denied().to_string());
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
        assert_private_bytes_absent(std::str::from_utf8(&bytes).unwrap());
    }
    for body in [
        b"synthetic malformed JSON".as_slice(),
        br#"{"status":{"code":500},"data":{"moreInfo":"synthetic upstream private denial"}}"#,
        br#"{"status":{"code":200},"data":{}}"#,
    ] {
        let error = parse_zoho_metadata(body, &scope).unwrap_err();
        assert_eq!(error.status_code(), StatusCode::BAD_REQUEST);
        assert_private_bytes_absent(&error.to_string());
    }
}

fn metadata_scope() -> TransferScope {
    TransferScope {
        source_connection_id: Uuid::new_v4().to_string(),
        account_id: "1".into(),
        folder_id: "2".into(),
        message_id: "3".into(),
        attachment_id: "4".into(),
        destination_connection_id: Uuid::new_v4().to_string(),
        destination_folder_token: "synthetic_folder".into(),
    }
}

fn zoho_metadata(name: &str, size: usize) -> Value {
    json!({"status":{"code":200},"data":{"messageId":"3","attachments":[
        {"attachmentId":"4","attachmentName":name,"attachmentSize":size}
    ]}})
}

#[test]
fn zoho_metadata_enforces_exact_selection_and_name_byte_limits() {
    let scope = metadata_scope();
    for size in [0, MAX_FILE_BYTES] {
        let name = "界".repeat(250);
        let body = serde_json::to_vec(&zoho_metadata(&name, size)).unwrap();
        assert_eq!(parse_zoho_metadata(&body, &scope).unwrap(), (name, size));
    }
    for (name, size) in [
        ("synthetic.bin".into(), MAX_FILE_BYTES + 1),
        ("x".repeat(251), 1),
        ("".into(), 0),
        (" ".into(), 1),
        ("..".into(), 1),
        ("dir/file".into(), 1),
        ("dir\\file".into(), 1),
        ("line\r\nname".into(), 1),
        ("nul\0name".into(), 1),
    ] {
        let body = serde_json::to_vec(&zoho_metadata(&name, size)).unwrap();
        assert!(matches!(
            parse_zoho_metadata(&body, &scope),
            Err(AppError::BadRequest(_))
        ));
    }
    let good = zoho_metadata("synthetic.bin", 1);
    let mut duplicate = good.clone();
    duplicate["data"]["attachments"]
        .as_array_mut()
        .unwrap()
        .push(good["data"]["attachments"][0].clone());
    let mut wrong_message = good.clone();
    wrong_message["data"]["messageId"] = json!("5");
    let mut missing = good.clone();
    missing["data"]["attachments"] = json!([]);
    for body in [duplicate, wrong_message, missing] {
        assert!(matches!(
            parse_zoho_metadata(&serde_json::to_vec(&body).unwrap(), &scope),
            Err(AppError::Forbidden(_))
        ));
    }
    let mut malformed = good;
    malformed["data"]["attachments"][0]["attachmentSize"] = json!(-1);
    assert!(matches!(
        parse_zoho_metadata(&serde_json::to_vec(&malformed).unwrap(), &scope),
        Err(AppError::BadRequest(_))
    ));
}

#[tokio::test]
async fn transfer_download_requires_exact_bytes_and_handles_empty_files() {
    for (body, declared, valid) in [
        ("", 0, true),
        ("synthetic", 9, true),
        ("synthetic", 8, false),
        ("synthetic", 10, false),
    ] {
        let response = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(body))
            .unwrap();
        let actual = download_bytes(Ok(response), declared).await;
        assert_eq!(actual.is_ok(), valid);
        if valid {
            assert_eq!(actual.unwrap().as_ref(), body.as_bytes());
        }
    }
    let scope = metadata_scope();
    let preview = Preview {
        filename: "synthetic.bin".into(),
        size: 0,
        source_binding: "source".into(),
        destination_binding: "destination".into(),
    };
    let (body, content_type) = multipart(&scope, &preview, &[]).unwrap();
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    assert!(
        std::str::from_utf8(&body)
            .unwrap()
            .contains("name=\"size\"\r\n\r\n0\r\n")
    );
}

#[tokio::test]
async fn human_transfer_rejects_org_connections_before_provider_dispatch() {
    use crate::{
        models::org_membership::{self, OrgMembership, OrgRole},
        mw::auth::AuthMethod,
    };

    // This is a label: the helper adds a unique run ID and sequence to the database name.
    let db = test_utils::connect_transaction_test_database("zoho_lark_personal_only").await;
    crate::db::ensure_zoho_lark_transfer_indexes(&db)
        .await
        .unwrap();
    let owner = Uuid::new_v4().to_string();
    let org = Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_many([
            test_utils::test_user(&owner, UserType::Person),
            test_utils::test_user(&org, UserType::Org),
        ])
        .await
        .unwrap();
    let memberships = db.collection::<OrgMembership>(org_membership::COLLECTION_NAME);
    memberships
        .insert_one(test_utils::test_membership(
            &org,
            &owner,
            OrgRole::Member,
            None,
        ))
        .await
        .unwrap();
    let state = test_utils::test_app_state(db.clone());
    let token = jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &Uuid::parse_str(&owner).unwrap(),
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
    let dispatches = Arc::new(AtomicUsize::new(0));
    let mock = Router::new()
        .fallback(|State(count): State<Arc<AtomicUsize>>| async move {
            count.fetch_add(1, Ordering::SeqCst);
            StatusCode::INTERNAL_SERVER_ERROR
        })
        .with_state(dispatches.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let personal_source =
        fixture_connection(&state, &owner, Leg::Zoho, format!("{base}/api")).await;
    let personal_destination =
        fixture_connection(&state, &owner, Leg::Lark, format!("{base}/open-apis")).await;
    let auth = test_utils::test_auth_user(&owner);
    let source_binding = BoundConnection::resolve(&state, &auth, Leg::Zoho, &personal_source)
        .await
        .unwrap()
        .binding;
    let destination_binding =
        BoundConnection::resolve(&state, &auth, Leg::Lark, &personal_destination)
            .await
            .unwrap()
            .binding;
    for (leg, path) in [(Leg::Zoho, "api"), (Leg::Lark, "open-apis")] {
        let connection = fixture_connection(&state, &org, leg, format!("{base}/{path}")).await;
        for role in [OrgRole::Member, OrgRole::Admin] {
            memberships
                .update_one(
                    doc! {"org_user_id":&org},
                    doc! {"$set":{"role":role.as_str()}},
                )
                .await
                .unwrap();
            let resolved = proxy_service::read_proxy_authority_snapshot_by_user_service_id(
                &db,
                &state.encryption_keys,
                &owner,
                &connection,
                None,
            )
            .await
            .unwrap()
            .expect("ordinary proxy authority permits this org connection");
            assert_eq!(resolved.org_routing.as_ref().unwrap().org_user_id, org);
            for method in [AuthMethod::Session, AuthMethod::AccessToken] {
                let mut auth = test_utils::test_auth_user(&owner);
                auth.auth_method = method;
                assert!(matches!(
                    BoundConnection::resolve(&state, &auth, leg, &connection).await,
                    Err(AppError::Forbidden(_))
                ));
                let scope = TransferScope {
                    source_connection_id: match leg {
                        Leg::Zoho => connection.clone(),
                        Leg::Lark => personal_source.clone(),
                    },
                    account_id: "1".into(),
                    folder_id: "2".into(),
                    message_id: "3".into(),
                    attachment_id: "4".into(),
                    destination_connection_id: match leg {
                        Leg::Zoho => personal_destination.clone(),
                        Leg::Lark => connection.clone(),
                    },
                    destination_folder_token: "synthetic_folder".into(),
                };
                let (status, refusal) = http_call(
                    &router,
                    &token,
                    "/api/v1/zoho-lark-transfers/review",
                    serde_json::to_value(&scope).unwrap(),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{refusal}");
                // A review stored before this guard must also fail at confirmation.
                let binding = connection_binding(leg, &resolved).unwrap();
                let review = super::super::save_review(
                    &db,
                    &owner,
                    scope,
                    Preview {
                        filename: "synthetic.bin".into(),
                        size: 17,
                        source_binding: match leg {
                            Leg::Zoho => binding.clone(),
                            Leg::Lark => source_binding.clone(),
                        },
                        destination_binding: match leg {
                            Leg::Zoho => destination_binding.clone(),
                            Leg::Lark => binding,
                        },
                    },
                )
                .await
                .unwrap();
                let (status, refusal) = http_call(
                    &router,
                    &token,
                    &format!("/api/v1/zoho-lark-transfers/{}/confirm", review.id),
                    json!({"confirmation":review.confirmation}),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{refusal}");
                assert_eq!(dispatches.load(Ordering::SeqCst), 0);
            }
        }
    }
    server.abort();
    db.drop().await.unwrap();
}

#[test]
fn fixed_transfer_refuses_promoted_node_and_discards_fallbacks() {
    let request = ExactRequest {
        leg: Leg::Lark,
        connection: Uuid::new_v4().to_string(),
        binding: "reviewed-binding".into(),
        method: Method::POST,
        path: LARK_UPLOAD.into(),
        query: None,
        source: None,
        dispatch: None,
        node_id: Some("reviewed-node".into()),
    };
    let mut route = NodeRoute {
        node_id: "fallback-node".into(),
        fallback_node_ids: Vec::new(),
    };
    assert!(matches!(
        request.pin_node_route(Some(&mut route)),
        Err(AppError::NodeOffline(_))
    ));
    assert!(matches!(
        request.pin_node_route(None),
        Err(AppError::NodeOffline(_))
    ));
    route.node_id = "reviewed-node".into();
    route.fallback_node_ids.push("fallback-node".into());
    assert!(request.pin_node_route(Some(&mut route)).is_ok());
    assert!(route.fallback_node_ids.is_empty());
}

pub(crate) const ATTACHMENT: &[u8] = b"synthetic-private-record-marker\0\xff\xf0\r\n";
pub(crate) const NAME: &str = "虚构-onboarding.bin";
const LARK_NODE_BASE: &str = "https://open.larksuite.com/open-apis";
const ZOHO_NODE_BASE: &str = "https://mail.zoho.eu/api";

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
    pub(crate) denied_source: AtomicBool,
    denied_destination: AtomicBool,
    lose_receipt: AtomicBool,
    node_dispatches: AtomicUsize,
    source_node: AtomicBool,
    source_node_dispatches: AtomicUsize,
    late_preflight_reached: Notify,
    late_preflight_continue: Notify,
    preflights: AtomicUsize,
    pub(crate) metadata_reads: AtomicUsize,
    pub(crate) folder_reads: Mutex<Vec<String>>,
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

    let credential_id =
        fixture_credential(state, owner, "bearer", "synthetic-test-credential").await;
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
    connection.api_key_id = Some(credential_id);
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

async fn fixture_credential(state: &AppState, owner: &str, kind: &str, secret: &str) -> String {
    user_api_key_service::create_api_key(
        &state.db,
        &state.encryption_keys,
        owner,
        user_api_key_service::CreateApiKeyParams {
            label: "Synthetic connection",
            credential_type: kind,
            credential: secret,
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
    .unwrap()
    .id
}

fn take_text_field<'a>(form: &'a [u8], next: &str) -> (String, &'a [u8]) {
    let end = form
        .windows(next.len())
        .position(|bytes| bytes == next.as_bytes())
        .unwrap();
    let text = std::str::from_utf8(form[..end].strip_suffix(b"\r\n").unwrap()).unwrap();
    (text.to_owned(), &form[end + next.len()..])
}

fn check_lark_credential(vendor: &Vendor, headers: &HeaderMap, folder: &str) {
    let node = matches!(
        folder,
        "folder_node" | "folder_node_disconnected" | "folder_node_final_source_denied"
    );
    let expected = if node {
        "Bearer synthetic-node-credential"
    } else {
        "Bearer synthetic-test-credential"
    };
    assert_eq!(headers["authorization"], expected);
    if node {
        vendor.node_dispatches.fetch_add(1, Ordering::SeqCst);
    }
}

fn check_zoho_credential(vendor: &Vendor, headers: &HeaderMap) {
    let expected = if vendor.source_node.load(Ordering::SeqCst) {
        vendor.source_node_dispatches.fetch_add(1, Ordering::SeqCst);
        "Zoho-oauthtoken synthetic-node-credential"
    } else {
        "Zoho-oauthtoken synthetic-test-credential"
    };
    assert_eq!(headers["authorization"], expected);
}

pub(crate) fn vendor_router(vendor: Arc<Vendor>) -> Router {
    Router::new()
        .route("/api/accounts/1/folders/{folder}/messages/3/attachmentinfo", get(
            |State(vendor): State<Arc<Vendor>>, headers: HeaderMap| async move {
                check_zoho_credential(&vendor, &headers);
                vendor.metadata_reads.fetch_add(1, Ordering::SeqCst);
                if vendor.denied_source.load(Ordering::SeqCst) {
                    return (StatusCode::BAD_REQUEST, Json(json!({"status":{"code":400},"data":{"moreInfo":"synthetic upstream private denial"}}))).into_response();
                }
                Json(json!({"status":{"code":200},"data":{"messageId":"3","attachments":[
                    {"attachmentId":"4","attachmentName":NAME,"attachmentSize":ATTACHMENT.len()}
                ]}})).into_response()
            },
        ))
        .route("/api/accounts/1/folders/{folder}/messages/3/attachments/4", get(
            |State(vendor): State<Arc<Vendor>>, headers: HeaderMap| async move {
                check_zoho_credential(&vendor, &headers);
                vendor.downloads.fetch_add(1, Ordering::SeqCst);
                ([(header::CONTENT_TYPE, "application/octet-stream")], ATTACHMENT)
            },
        ))
        .route("/open-apis/drive/v1/files", get(
            |State(vendor): State<Arc<Vendor>>, Query(query): Query<HashMap<String, String>>, headers: HeaderMap| async move {
                check_lark_credential(&vendor, &headers, &query["folder_token"]);
                vendor.folder_reads.lock().unwrap().push(query["folder_token"].clone());
                assert!(matches!(query["folder_token"].as_str(), "folder_ok" | "folder_keyed_ask" | "folder_lost" | "folder_denied" | "folder_upload_denied" | "folder_revoked" | "folder_source_denied" | "folder_node" | "folder_source_node" | "folder_late_revocation" | "folder_final_source_denied" | "folder_final_destination_denied" | "folder_node_final_source_denied" | "folder_final_turn_denied" | "folder_conflicting_status" | "folder_conflicting_token" | "folder_disconnected" | "folder_node_disconnected"));
                assert_eq!(query["page_size"], "1");
                Json(json!({"code":0,"data":{"files":[]}}))
            },
        ))
        .route("/open-apis/drive/v1/files/upload_prepare", post(
            |State(vendor): State<Arc<Vendor>>, headers: HeaderMap, Json(body): Json<Value>| async move {
                let folder = body["parent_node"].as_str().unwrap();
                check_lark_credential(&vendor, &headers, folder);
                vendor.preflights.fetch_add(1, Ordering::SeqCst);
                assert_eq!(body["parent_type"], "explorer");
                assert_eq!(body["file_name"], NAME);
                assert_eq!(body["size"], ATTACHMENT.len());
                assert!(body.get("file").is_none());
                if vendor.denied_destination.load(Ordering::SeqCst) {
                    return (StatusCode::BAD_REQUEST, Json(json!({"code":1061044,"data":{}}))).into_response();
                }
                if folder == "folder_late_revocation" {
                    vendor.late_preflight_reached.notify_one();
                    vendor.late_preflight_continue.notified().await;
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
                check_lark_credential(&vendor, &headers, &folder);
                if folder == "folder_upload_denied" {
                    return Json(json!({"code":1061044,"data":{}})).into_response();
                }
                assert_eq!(name, NAME);
                assert_eq!(parent_type, "explorer");
                let file_header = format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{NAME}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                );
                let (size, file) = take_text_field(form, &file_header);
                assert_eq!(size, ATTACHMENT.len().to_string());
                let file = file.strip_suffix(format!("\r\n--{boundary}--\r\n").as_bytes()).unwrap();
                let disconnected = matches!(folder.as_str(), "folder_disconnected" | "folder_node_disconnected");
                let conflicting_status = folder == "folder_conflicting_status";
                let conflicting_token = folder == "folder_conflicting_token";
                vendor.uploads.lock().unwrap().push((folder, name, Bytes::copy_from_slice(file)));
                if disconnected {
                    // The complete multipart body was received and stored. An
                    // aborted response stream closes the actual HTTP socket.
                    return Response::new(Body::from_stream(futures::stream::once(async {
                        Err::<Bytes, _>(std::io::Error::other("synthetic lost acknowledgement"))
                    })));
                }
                if conflicting_status {
                    return (StatusCode::BAD_GATEWAY, Json(json!({"code":1061004,"data":{}}))).into_response();
                }
                if conflicting_token {
                    return Json(json!({"code":1061004,"data":{"file_token":"synthetic_file_1"}})).into_response();
                }
                if vendor.lose_receipt.load(Ordering::SeqCst) {
                    // The write happened. The response carries no usable identity.
                    return (StatusCode::BAD_GATEWAY, "lost response after writing").into_response();
                }
                Json(json!({"code":0,"data":{"file_token":"synthetic_file_1","url":"private vendor URL"}})).into_response()
            },
        ))
        .with_state(vendor)
}

async fn signed_node_vendor(
    router: Router,
    host: &str,
) -> (NodeTestHttpClientBuilder, tokio::task::JoinHandle<()>) {
    use tokio_rustls::rustls;

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let host = host.to_owned();
    let key = rcgen::generate_simple_self_signed(vec![host.clone()]).unwrap();
    let certificate = reqwest::Certificate::from_der(key.cert.der()).unwrap();
    let provider = rustls::crypto::CryptoProvider::get_default().unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![key.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client_builder: NodeTestHttpClientBuilder = Arc::new(move || {
        reqwest::Client::builder()
            .no_proxy()
            .resolve(&host, address)
            .add_root_certificate(certificate.clone())
    });
    let server = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            let router = router.clone();
            tokio::spawn(async move {
                let stream = acceptor.accept(stream).await.unwrap();
                let service = hyper::service::service_fn(
                    move |request: hyper::Request<hyper::body::Incoming>| {
                        router.clone().oneshot(request.map(Body::new))
                    },
                );
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (client_builder, server)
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

#[tokio::test]
async fn real_transfer_http_keeps_bytes_inside_proxy_and_fences_lost_receipt() {
    let _budget_guard = byte_budget::test_guard().await;
    let trace = TraceOutput::default();
    let writer = trace.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    boxed_provider_routes().with_subscriber(subscriber).await;
    assert_private_bytes_absent(&String::from_utf8_lossy(&trace.0.lock().unwrap()));
}

fn boxed_provider_routes() -> futures::future::BoxFuture<'static, ()> {
    Box::pin(exercise_provider_routes())
}

fn assert_private_bytes_absent(text: &str) {
    assert!(!text.contains("synthetic-private-record-marker"));
    assert!(!text.contains(&base64::engine::general_purpose::STANDARD.encode(ATTACHMENT)));
    assert!(!text.contains("synthetic upstream private denial"));
}

async fn exercise_provider_routes() {
    let db = test_utils::connect_transaction_test_database("zoho_lark_provider").await;
    Box::pin(crate::db::ensure_indexes(&db)).await.unwrap();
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
    Box::pin(assert_offline_transfer_nodes(
        &state,
        &router,
        &owner,
        &token,
        &source,
        &destination,
    ))
    .await;
    let services = db.collection::<UserService>(user_service::COLLECTION_NAME);
    let destination_service = services
        .find_one(doc! {"_id":&destination})
        .await
        .unwrap()
        .unwrap();
    let server_key = destination_service.api_key_id.unwrap();
    let endpoint_id = destination_service.endpoint_id;
    let source_service = services
        .find_one(doc! {"_id":&source})
        .await
        .unwrap()
        .unwrap();
    let source_server_key = source_service.api_key_id.unwrap();
    let source_endpoint_id = source_service.endpoint_id;
    let endpoints = db.collection::<UserEndpoint>(user_endpoint::COLLECTION_NAME);
    for (folder, result) in [
        ("folder_source_denied", "source_denied"),
        ("folder_ok", "succeeded"),
        ("folder_node", "succeeded"),
        ("folder_node_disconnected", "uncertain"),
        ("folder_source_node", "succeeded"),
        ("folder_lost", "uncertain"),
        ("folder_denied", "destination_denied"),
        ("folder_upload_denied", "upload_denied"),
        ("folder_conflicting_status", "uncertain"),
        ("folder_conflicting_token", "uncertain"),
        ("folder_final_source_denied", "final_source_denied"),
        (
            "folder_final_destination_denied",
            "final_destination_denied",
        ),
        ("folder_node_final_source_denied", "final_source_denied"),
        ("folder_late_revocation", "source_revoked_after_download"),
        ("folder_revoked", "connection_revoked"),
    ] {
        let node_dispatches_before = vendor.node_dispatches.load(Ordering::SeqCst);
        let node = if matches!(
            folder,
            "folder_node" | "folder_node_disconnected" | "folder_node_final_source_denied"
        ) {
            let (client_builder, tls_server) =
                signed_node_vendor(vendor_router(vendor.clone()), "open.larksuite.com").await;
            let node = if matches!(folder, "folder_node" | "folder_node_disconnected") {
                crate::handlers::proxy::proxy_resolution_integration_tests::start_transfer_test_node(
                    &state, &owner, LARK_NODE_BASE, client_builder,
                ).await
            } else {
                let credentials = nyxid_node_proxy_test::bearer_credentials(
                    "api-lark",
                    LARK_NODE_BASE,
                    "synthetic-node-credential",
                )
                .unwrap();
                crate::handlers::proxy::proxy_resolution_integration_tests::start_transfer_test_node_with_credentials(
                    &state, &owner, credentials, 3, client_builder,
                ).await
            };
            let node_key = fixture_credential(&state, &owner, "node_managed", "").await;
            endpoints
                .update_one(
                    doc! {"_id":&endpoint_id},
                    doc! {"$set":{"url":LARK_NODE_BASE}},
                )
                .await
                .unwrap();
            services
                .update_one(
                    doc! {"_id":&destination},
                    doc! {"$set":{"node_id":&node.0,"api_key_id":node_key}},
                )
                .await
                .unwrap();
            Some((node, tls_server))
        } else {
            None
        };
        let source_node = if folder == "folder_source_node" {
            let (client_builder, tls_server) =
                signed_node_vendor(vendor_router(vendor.clone()), "mail.zoho.eu").await;
            let credentials = nyxid_node_proxy_test::header_credentials(
                "api-zoho-mail",
                ZOHO_NODE_BASE,
                "Authorization",
                "Zoho-oauthtoken synthetic-node-credential",
            )
            .unwrap();
            let node = crate::handlers::proxy::proxy_resolution_integration_tests::start_transfer_test_node_with_credentials(
                &state, &owner, credentials, 5, client_builder,
            ).await;
            let key = fixture_credential(&state, &owner, "node_managed", "").await;
            endpoints
                .update_one(
                    doc! {"_id":&source_endpoint_id},
                    doc! {"$set":{"url":ZOHO_NODE_BASE}},
                )
                .await
                .unwrap();
            services
                .update_one(
                    doc! {"_id":&source},
                    doc! {"$set":{"node_id":&node.0,"api_key_id":key}},
                )
                .await
                .unwrap();
            vendor.source_node.store(true, Ordering::SeqCst);
            Some((node, tls_server))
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
        let final_guard_reached = Arc::new(AtomicBool::new(false));
        let call = http_call(&router, &token, &path, confirmation.clone());
        let (status, receipt) = if result == "source_revoked_after_download" {
            let revoke = async {
                tokio::time::timeout(
                    Duration::from_secs(10),
                    vendor.late_preflight_reached.notified(),
                )
                .await
                .expect("Lark write preflight must start after download");
                assert_eq!(
                    vendor.downloads.load(Ordering::SeqCst),
                    downloads_before + 1
                );
                db.collection::<UserService>(user_service::COLLECTION_NAME)
                    .update_one(doc! {"_id":&source}, doc! {"$set":{"is_active":false}})
                    .await
                    .unwrap();
                vendor.late_preflight_continue.notify_one();
            };
            let (response, ()) = tokio::join!(call, revoke);
            db.collection::<UserService>(user_service::COLLECTION_NAME)
                .update_one(doc! {"_id":&source}, doc! {"$set":{"is_active":true}})
                .await
                .unwrap();
            response
        } else if matches!(result, "final_source_denied" | "final_destination_denied") {
            let db = db.clone();
            let reached = final_guard_reached.clone();
            let connection = if result == "final_source_denied" {
                source.clone()
            } else {
                destination.clone()
            };
            at_upload_guard(
                Box::pin(async move {
                    db.collection::<UserService>(user_service::COLLECTION_NAME)
                        .update_one(doc! {"_id":connection}, doc! {"$set":{"is_active":false}})
                        .await
                        .unwrap();
                    reached.store(true, Ordering::SeqCst);
                }),
                call,
            )
            .await
        } else {
            call.await
        };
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
            let downloaded = usize::from(matches!(
                result,
                "destination_denied"
                    | "upload_denied"
                    | "source_revoked_after_download"
                    | "final_source_denied"
                    | "final_destination_denied"
            ));
            assert_eq!(
                vendor.downloads.load(Ordering::SeqCst),
                downloads_before + downloaded
            );
            if result == "upload_denied" {
                let row = super::super::owned(&db, &owner, review["id"].as_str().unwrap())
                    .await
                    .unwrap();
                assert_eq!(
                    row.state,
                    crate::models::zoho_lark_transfer::TransferState::Reviewed
                );
                assert!(row.file_token.is_none());
                assert_eq!(
                    serde_json::to_value(super::super::receipt(&row).unwrap()).unwrap(),
                    json!({"status":"confirmation_required"})
                );
            }
            if matches!(result, "final_source_denied" | "final_destination_denied") {
                assert!(final_guard_reached.load(Ordering::SeqCst));
                let connection = if result == "final_source_denied" {
                    &source
                } else {
                    &destination
                };
                services
                    .update_one(doc! {"_id":connection}, doc! {"$set":{"is_active":true}})
                    .await
                    .unwrap();
                let row = super::super::owned(&db, &owner, review["id"].as_str().unwrap())
                    .await
                    .unwrap();
                assert_eq!(
                    row.state,
                    crate::models::zoho_lark_transfer::TransferState::Reviewed
                );
                assert!(row.file_token.is_none());
            }
        }
        vendor.denied_source.store(false, Ordering::SeqCst);
        vendor.denied_destination.store(false, Ordering::SeqCst);
        if matches!(result, "final_source_denied" | "final_destination_denied") {
            if let Some(((node_id, _, _), _)) = &node {
                let connection = services
                    .find_one(doc! {"_id":&destination})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(connection.node_id.as_deref(), Some(node_id.as_str()));
                assert_eq!(
                    vendor.node_dispatches.load(Ordering::SeqCst) - node_dispatches_before,
                    2
                );
            }
            let (status, fresh) = http_call(&router, &token, "/api/v1/zoho-lark-transfers/review", json!({
                "source_connection_id":source, "account_id":"1", "folder_id":"2", "message_id":"3", "attachment_id":"4",
                "destination_connection_id":destination, "destination_folder_token":folder,
            })).await;
            assert_eq!(status, StatusCode::OK, "{fresh}");
            assert_eq!(fresh["status"], "confirmation_required");
            assert_ne!(fresh["confirmation"], review["confirmation"]);
            assert_eq!(vendor.uploads.lock().unwrap().len(), uploads_before);
        }
        if let Some(((_, executor, server), tls_server)) = node {
            executor.await.unwrap();
            assert_eq!(
                vendor.node_dispatches.load(Ordering::SeqCst) - node_dispatches_before,
                if matches!(result, "succeeded" | "uncertain") {
                    4
                } else {
                    3
                }
            );
            server.abort();
            tls_server.abort();
            endpoints
                .update_one(
                    doc! {"_id":&endpoint_id},
                    doc! {"$set":{"url":format!("{base}/open-apis")}},
                )
                .await
                .unwrap();
            services
                .update_one(
                    doc! {"_id":&destination},
                    doc! {"$unset":{"node_id":""},"$set":{"api_key_id":&server_key}},
                )
                .await
                .unwrap();
        }
        if let Some(((_, executor, server), tls_server)) = source_node {
            executor.await.unwrap();
            assert_eq!(vendor.source_node_dispatches.load(Ordering::SeqCst), 5);
            server.abort();
            tls_server.abort();
            endpoints
                .update_one(
                    doc! {"_id":&source_endpoint_id},
                    doc! {"$set":{"url":format!("{base}/api")}},
                )
                .await
                .unwrap();
            services
                .update_one(
                    doc! {"_id":&source},
                    doc! {"$unset":{"node_id":""},"$set":{"api_key_id":&source_server_key}},
                )
                .await
                .unwrap();
            vendor.source_node.store(false, Ordering::SeqCst);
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

async fn assert_offline_transfer_nodes(
    state: &AppState,
    router: &Router,
    owner: &str,
    token: &str,
    source: &str,
    destination: &str,
) {
    use crate::handlers::proxy::proxy_resolution_integration_tests::insert_online_node;
    use crate::services::{
        node_routing_service, node_service, node_ws_manager::NodeCapabilitiesMsg,
    };

    let selected = insert_online_node(state, owner, "Reviewed but disconnected").await;
    let alternative = insert_online_node(state, owner, "Connected alternative").await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    test_utils::register_test_node_connection(state, &alternative.id, tx).await;
    state.node_ws_manager.record_capabilities(
        &alternative.id,
        &NodeCapabilitiesMsg {
            http_signature_v2: true,
            ..Default::default()
        },
    );
    let auth = test_utils::test_auth_user(owner);
    let services = state
        .db
        .collection::<UserService>(user_service::COLLECTION_NAME);
    for (connection, folder) in [
        (source, "folder_source_node_offline"),
        (destination, "folder_drive_node_offline"),
    ] {
        let service = services
            .find_one(doc! {"_id":connection})
            .await
            .unwrap()
            .unwrap();
        let catalog_id = service.catalog_service_id.unwrap();
        node_service::create_binding(&state.db, owner, &alternative.id, &catalog_id)
            .await
            .unwrap();
        assert_eq!(
            node_routing_service::list_dispatchable_binding_node_ids(
                &state.db,
                owner,
                &catalog_id,
                &state.node_ws_manager,
            )
            .await
            .unwrap(),
            [alternative.id.as_str()],
        );
        // Retain the normal server key on this fixture to prove that neither
        // its credential nor the dispatchable alternative gets used.
        services
            .update_one(
                doc! {"_id":connection},
                doc! {"$set":{"node_id":&selected.id}},
            )
            .await
            .unwrap();
        let scope = TransferScope {
            source_connection_id: source.into(),
            account_id: "1".into(),
            folder_id: "2".into(),
            message_id: "3".into(),
            attachment_id: "4".into(),
            destination_connection_id: destination.into(),
            destination_folder_token: folder.into(),
        };
        // Seed a previous review of the exact configuration without bringing
        // its node online, then confirm through the actual HTTP route.
        let source_binding = BoundConnection::resolve(state, &auth, Leg::Zoho, source)
            .await
            .unwrap()
            .binding;
        let destination_binding = BoundConnection::resolve(state, &auth, Leg::Lark, destination)
            .await
            .unwrap()
            .binding;
        let review = super::super::save_review(
            &state.db,
            owner,
            scope,
            Preview {
                filename: NAME.into(),
                size: ATTACHMENT.len(),
                source_binding,
                destination_binding,
            },
        )
        .await
        .unwrap();
        let (status, receipt) = http_call(
            router,
            token,
            &format!("/api/v1/zoho-lark-transfers/{}/confirm", review.id),
            json!({"confirmation":review.confirmation}),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{receipt}");
        assert_eq!(receipt["error"], "node_offline");
        assert!(rx.try_recv().is_err());
        services
            .update_one(doc! {"_id":connection}, doc! {"$unset":{"node_id":""}})
            .await
            .unwrap();
    }
}

#[test]
fn absolute_folder_identity_refuses_relative_root_alias() {
    let mut scope = metadata_scope();
    for relative in ["root", "ROOT", "Root"] {
        scope.destination_folder_token = relative.into();
        assert!(validate_scope(&scope).is_err());
    }
    scope.destination_folder_token = "fldcnSyntheticAbsolute".into();
    assert!(validate_scope(&scope).is_ok());
}

async fn alias_connection(state: &AppState, id: &str) -> String {
    let services = state
        .db
        .collection::<UserService>(user_service::COLLECTION_NAME);
    let mut alias = services.find_one(doc! {"_id":id}).await.unwrap().unwrap();
    alias.id = Uuid::new_v4().to_string();
    alias.slug = format!("{}-{}", alias.slug, Uuid::new_v4());
    services.insert_one(&alias).await.unwrap();
    alias.id
}

#[tokio::test]
async fn resource_replay_requires_live_metadata_across_aliases_rotation_and_mailbox_move() {
    let _budget = byte_budget::test_guard().await;
    let db = test_utils::connect_transaction_test_database("zoho_lark_resource_replay").await;
    crate::db::ensure_zoho_lark_transfer_indexes(&db)
        .await
        .unwrap();
    let owner = Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_utils::test_user(&owner, UserType::Person))
        .await
        .unwrap();
    let state = test_utils::test_app_state(db.clone());
    let auth = test_utils::test_auth_user(&owner);
    let (pair, vendor, server) = mcp_fixture(&state, &owner).await;
    let source_alias = alias_connection(&state, &pair.source_connection_id).await;
    let destination_alias = alias_connection(&state, &pair.destination_connection_id).await;
    for uncertain in [false, true] {
        let mut selected = pair.clone();
        selected.destination_folder_token = if uncertain {
            "folder_lost"
        } else {
            "folder_ok"
        }
        .into();
        vendor.lose_receipt.store(uncertain, Ordering::SeqCst);
        let reviewed = super::super::review(&state, &auth, selected.clone())
            .await
            .unwrap();
        let first = super::super::confirm(&state, &auth, &reviewed.id, &reviewed.confirmation)
            .await
            .unwrap();
        assert_eq!(
            first.status,
            if uncertain { "uncertain" } else { "succeeded" }
        );
        let writes = vendor.uploads.lock().unwrap().len();
        let downloads = vendor.downloads.load(Ordering::SeqCst);
        // Both aliases share the same saved personal credentials. Rotate each
        // credential epoch without changing the proved provider resource.
        for id in [&pair.source_connection_id, &pair.destination_connection_id] {
            let connection = db
                .collection::<UserService>(user_service::COLLECTION_NAME)
                .find_one(doc! {"_id":id})
                .await
                .unwrap()
                .unwrap();
            db.collection::<mongodb::bson::Document>(crate::models::user_api_key::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":connection.api_key_id.unwrap()},
                    doc! {"$inc":{"credential_epoch":1}},
                )
                .await
                .unwrap();
        }
        for (source, destination, folder) in [
            (&source_alias, &selected.destination_connection_id, "2"),
            (&selected.source_connection_id, &destination_alias, "5"),
            (&source_alias, &destination_alias, "5"),
        ] {
            let alias = TransferScope {
                source_connection_id: source.clone(),
                destination_connection_id: destination.clone(),
                folder_id: folder.into(),
                ..selected.clone()
            };
            let replay = super::super::review(&state, &auth, alias.clone())
                .await
                .unwrap();
            assert_eq!(replay.id, reviewed.id);
            assert_eq!(super::super::receipt(&replay).unwrap().status, first.status);
            assert_eq!(replay.file_token.as_deref(), first.file_token.as_deref());
            // Provider denial cannot hand out a stored receipt/uncertainty.
            vendor.denied_source.store(true, Ordering::SeqCst);
            assert!(
                super::super::review(&state, &auth, alias.clone())
                    .await
                    .is_err()
            );
            vendor.denied_source.store(false, Ordering::SeqCst);
            let services = db.collection::<mongodb::bson::Document>(user_service::COLLECTION_NAME);
            services
                .update_one(doc! {"_id":destination}, doc! {"$set":{"is_active":false}})
                .await
                .unwrap();
            assert!(super::super::review(&state, &auth, alias).await.is_err());
            services
                .update_one(doc! {"_id":destination}, doc! {"$set":{"is_active":true}})
                .await
                .unwrap();
        }
        assert_eq!(vendor.uploads.lock().unwrap().len(), writes);
        assert_eq!(vendor.downloads.load(Ordering::SeqCst), downloads);
    }
    // Remove and re-add both personal connections. Historical UUIDs are not a
    // substitute for fresh resource proof on the two newly selected aliases.
    db.collection::<UserService>(user_service::COLLECTION_NAME)
        .delete_many(
            doc! {"_id":{"$in":[&pair.source_connection_id,&pair.destination_connection_id]}},
        )
        .await
        .unwrap();
    let readded = TransferScope {
        source_connection_id: alias_connection(&state, &source_alias).await,
        destination_connection_id: alias_connection(&state, &destination_alias).await,
        ..pair
    };
    let readded_uncertain = TransferScope {
        destination_folder_token: "folder_lost".into(),
        ..readded.clone()
    };
    assert_eq!(
        super::super::receipt(
            &super::super::review(&state, &auth, readded_uncertain)
                .await
                .unwrap()
        )
        .unwrap()
        .status,
        "uncertain"
    );
    assert_eq!(
        super::super::receipt(&super::super::review(&state, &auth, readded).await.unwrap())
            .unwrap()
            .status,
        "succeeded"
    );
    assert_eq!(vendor.uploads.lock().unwrap().len(), 2);
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn approval_admission_renews_without_spending_the_actual_wire_lease() {
    let db = test_utils::connect_transaction_test_database("zoho_lark_admission_lease").await;
    crate::db::ensure_zoho_lark_transfer_indexes(&db)
        .await
        .unwrap();
    let owner = Uuid::new_v4().to_string();
    let state = test_utils::test_app_state(db.clone());
    let auth = test_utils::test_auth_user(&owner);
    let row = super::super::save_review(
        &db,
        &owner,
        metadata_scope(),
        Preview {
            filename: NAME.into(),
            size: ATTACHMENT.len(),
            source_binding: "s".into(),
            destination_binding: "d".into(),
        },
    )
    .await
    .unwrap();
    let attempt = super::super::claim(&db, &row).await.unwrap().unwrap();
    db.collection::<mongodb::bson::Document>(super::super::COLLECTION_NAME)
        .update_one(doc! {"_id":&row.id},doc! {"$set":{
            "updated_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::minutes(4)),
            "deadline_at":bson::DateTime::from_chrono(chrono::Utc::now()+chrono::Duration::seconds(20))}}).await.unwrap();
    super::super::renew_admission(&state, &auth, &attempt)
        .await
        .unwrap();
    let renewed = super::super::owned(&db, &owner, &row.id).await.unwrap();
    assert_eq!(
        renewed.state,
        crate::models::zoho_lark_transfer::TransferState::Preparing
    );
    assert!(renewed.deadline_at > chrono::Utc::now() + chrono::Duration::minutes(2));
    super::super::begin_dispatch(&state, &owner, &row.id, attempt.attempt.as_deref().unwrap())
        .await
        .unwrap();
    let wired = super::super::owned(&db, &owner, &row.id).await.unwrap();
    assert_eq!(
        wired.state,
        crate::models::zoho_lark_transfer::TransferState::Dispatching
    );
    assert!(wired.deadline_at >= renewed.deadline_at);
    assert!(
        super::super::renew_admission(&state, &auth, &attempt)
            .await
            .is_err()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn legacy_readiness_is_resource_local_and_never_discloses_ambiguous_receipts() {
    use crate::models::zoho_lark_transfer::{COLLECTION_NAME, TransferState};
    let db = test_utils::connect_transaction_test_database("zoho_lark_legacy_readiness").await;
    crate::db::ensure_zoho_lark_transfer_indexes(&db)
        .await
        .unwrap();
    let owner = Uuid::new_v4().to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_utils::test_user(&owner, UserType::Person))
        .await
        .unwrap();
    let state = test_utils::test_app_state(db.clone());
    let auth = test_utils::test_auth_user(&owner);
    let (pair, vendor, server) = mcp_fixture(&state, &owner).await;
    let mut drained = state.clone();
    drained.config.zoho_lark_transfer_prerelease_drained = true;
    for (folder, terminal) in [
        ("folder_ok", TransferState::Succeeded),
        ("folder_lost", TransferState::Uncertain),
        ("folder_upload_denied", TransferState::Dispatching),
    ] {
        let selected = TransferScope {
            destination_folder_token: folder.into(),
            ..pair.clone()
        };
        let mut old = super::super::review(&state, &auth, selected.clone())
            .await
            .unwrap();
        old.resource_key = None;
        old.resource_identity = None;
        old.scope_key =
            crate::services::internal_auth::sha256_hex(&serde_json::to_vec(&old.scope).unwrap());
        old.state = terminal;
        old.attempt = Some(Uuid::new_v4().to_string());
        old.deadline_at = chrono::Utc::now() - chrono::Duration::minutes(1);
        old.file_token =
            (terminal == TransferState::Succeeded).then(|| "synthetic-historic-file".into());
        db.collection::<Transfer>(COLLECTION_NAME)
            .replace_one(doc! {"_id":&old.id}, &old)
            .await
            .unwrap();
        let reads = vendor.metadata_reads.load(Ordering::SeqCst);
        assert!(matches!(
            super::super::review(&state, &auth, selected.clone()).await,
            Err(AppError::Conflict(_))
        ));
        assert_eq!(
            vendor.metadata_reads.load(Ordering::SeqCst),
            reads,
            "matching old history refuses before provider access"
        );
        // Unrelated modern resource still works without a first-install flag.
        let unrelated = TransferScope {
            destination_folder_token: "folder_source_node".into(),
            ..pair.clone()
        };
        assert!(super::super::review(&state, &auth, unrelated).await.is_ok());
        let alias = TransferScope {
            source_connection_id: alias_connection(&state, &selected.source_connection_id).await,
            ..selected.clone()
        };
        assert!(
            super::super::review(&drained, &auth, alias.clone())
                .await
                .is_err(),
            "drain does not prove an old alias"
        );
        let adopted = super::super::review(&drained, &auth, selected.clone())
            .await
            .unwrap();
        assert_eq!(adopted.id, old.id);
        assert_eq!(adopted.state, terminal);
        assert!(adopted.resource_identity.is_some());
        let mut duplicate = old.clone();
        duplicate.id = Uuid::new_v4().to_string();
        duplicate.scope = alias;
        duplicate.scope_key = crate::services::internal_auth::sha256_hex(
            &serde_json::to_vec(&duplicate.scope).unwrap(),
        );
        duplicate.file_token = Some("other-draft-token-must-not-escape".into());
        db.collection::<Transfer>(COLLECTION_NAME)
            .insert_one(duplicate)
            .await
            .unwrap();
        assert!(
            super::super::review(&drained, &auth, selected)
                .await
                .is_err()
        );
        assert!(
            super::super::confirm(&drained, &auth, &adopted.id, &adopted.confirmation)
                .await
                .is_err()
        );
    }
    assert!(vendor.uploads.lock().unwrap().is_empty());
    assert_eq!(vendor.downloads.load(Ordering::SeqCst), 0);
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn upload_send_evidence_distinguishes_local_refusal_from_possible_write() {
    for possible_send in [false, true] {
        let evidence = SendEvidence(Arc::new(AtomicBool::new(possible_send)));
        for response in [
            Err(AppError::Forbidden("synthetic local refusal".into())),
            Err(AppError::NodeCredentialDestinationMismatch),
            Ok(Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .body(Body::from("synthetic malformed response"))
                .unwrap()),
        ] {
            let outcome = finish_upload(response, &evidence).await;
            if possible_send {
                assert!(matches!(outcome, UploadOutcome::Uncertain));
            } else {
                assert!(matches!(outcome, UploadOutcome::Rejected(_)));
            }
        }
    }
}

#[tokio::test]
async fn concurrent_authorized_alias_confirms_receive_one_vendor_upload_and_fence_old_review() {
    let _budget = byte_budget::test_guard().await;
    let db = test_utils::connect_transaction_test_database("zoho_lark_alias_wire_race").await;
    crate::db::ensure_zoho_lark_transfer_indexes(&db)
        .await
        .unwrap();
    let actor = Uuid::new_v4();
    let owner = actor.to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_utils::test_user(&owner, UserType::Person))
        .await
        .unwrap();
    let state = test_utils::test_app_state(db.clone());
    let (pair, vendor, server) = mcp_fixture(&state, &owner).await;
    let alias = TransferScope {
        source_connection_id: alias_connection(&state, &pair.source_connection_id).await,
        destination_connection_id: alias_connection(&state, &pair.destination_connection_id).await,
        ..pair.clone()
    };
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
    let (status, first) = http_call(
        &router,
        &token,
        "/api/v1/zoho-lark-transfers/review",
        serde_json::to_value(&pair).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, second) = http_call(
        &router,
        &token,
        "/api/v1/zoho-lark-transfers/review",
        serde_json::to_value(&alias).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["id"], second["id"]);
    assert_ne!(first["confirmation"], second["confirmation"]);
    let path = format!(
        "/api/v1/zoho-lark-transfers/{}/confirm",
        first["id"].as_str().unwrap()
    );
    let (obsolete, current) = tokio::join!(
        http_call(
            &router,
            &token,
            &path,
            json!({"confirmation":first["confirmation"]})
        ),
        http_call(
            &router,
            &token,
            &path,
            json!({"confirmation":second["confirmation"]})
        )
    );
    assert_eq!(obsolete.0, StatusCode::CONFLICT);
    assert_eq!(current.0, StatusCode::OK);
    assert_eq!(
        current.1,
        json!({"status":"succeeded","file_token":"synthetic_file_1"})
    );
    assert_eq!(vendor.uploads.lock().unwrap().len(), 1);
    assert_eq!(vendor.downloads.load(Ordering::SeqCst), 1);
    assert_eq!(
        http_call(
            &router,
            &token,
            &path,
            json!({"confirmation":second["confirmation"]})
        )
        .await,
        current
    );
    assert_eq!(
        http_call(
            &router,
            &token,
            &path,
            json!({"confirmation":first["confirmation"]})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    for selected in [pair, alias] {
        let replay = http_call(
            &router,
            &token,
            "/api/v1/zoho-lark-transfers/review",
            serde_json::to_value(selected).unwrap(),
        )
        .await;
        assert_eq!(replay, current);
    }
    assert_eq!(vendor.uploads.lock().unwrap().len(), 1);
    assert_eq!(vendor.downloads.load(Ordering::SeqCst), 1);
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn direct_upload_connect_refusal_recovers_but_post_body_disconnect_stays_uncertain() {
    let _budget = byte_budget::test_guard().await;
    let db = test_utils::connect_transaction_test_database("zoho_lark_connect_refusal").await;
    crate::db::ensure_zoho_lark_transfer_indexes(&db)
        .await
        .unwrap();
    let actor = Uuid::new_v4();
    let owner = actor.to_string();
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(test_utils::test_user(&owner, UserType::Person))
        .await
        .unwrap();
    let state = test_utils::test_app_state(db.clone());
    let (selection, vendor, server) = mcp_fixture(&state, &owner).await;
    let service = db
        .collection::<UserService>(user_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&selection.destination_connection_id})
        .await
        .unwrap()
        .unwrap();
    let endpoint = db
        .collection::<UserEndpoint>(user_endpoint::COLLECTION_NAME)
        .find_one(doc! {"_id":&service.endpoint_id})
        .await
        .unwrap()
        .unwrap();
    let url = url::Url::parse(&endpoint.url).unwrap();
    let address = ("127.0.0.1", url.port().unwrap());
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
    let (status, review) = http_call(
        &router,
        &token,
        "/api/v1/zoho-lark-transfers/review",
        serde_json::to_value(&selection).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let path = format!(
        "/api/v1/zoho-lark-transfers/{}/confirm",
        review["id"].as_str().unwrap()
    );
    let checked = vendor.clone();
    let reached = Arc::new(AtomicBool::new(false));
    let reached_guard = reached.clone();
    let (status, refusal) = tokio::time::timeout(
        Duration::from_secs(15),
        at_upload_guard(
            Box::pin(async move {
                // Successful source metadata/download and upload_prepare precede
                // the final Upload All guard. Refuse only its new origin connection.
                assert_eq!(checked.preflights.load(Ordering::SeqCst), 1);
                assert_eq!(checked.downloads.load(Ordering::SeqCst), 1);
                assert!(checked.uploads.lock().unwrap().is_empty());
                server.abort();
                assert!(server.await.unwrap_err().is_cancelled());
                reached_guard.store(true, Ordering::SeqCst);
            }),
            http_call(
                &router,
                &token,
                &path,
                json!({"confirmation":review["confirmation"]}),
            ),
        ),
    )
    .await
    .unwrap();
    assert!(reached.load(Ordering::SeqCst));
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        refusal,
        json!({
            "error":"lark_transfer_unavailable",
            "error_code":13500,
            "message":"Lark Drive is temporarily unavailable. No file was uploaded. Review the transfer again before retrying."
        })
    );
    assert!(vendor.uploads.lock().unwrap().is_empty());
    let unsent = super::super::owned(&db, &owner, review["id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(
        unsent.state,
        crate::models::zoho_lark_transfer::TransferState::Reviewed
    );
    assert!(unsent.attempt.is_none() && unsent.file_token.is_none());
    assert_ne!(
        unsent.confirmation,
        review["confirmation"].as_str().unwrap()
    );
    // Restore the same authorized origin; the owner gets a fresh confirmation.
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    let mock = vendor_router(vendor.clone());
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let (status, fresh) = http_call(
        &router,
        &token,
        "/api/v1/zoho-lark-transfers/review",
        serde_json::to_value(&selection).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fresh["status"], "confirmation_required");
    assert_ne!(fresh["confirmation"], review["confirmation"]);
    assert!(vendor.uploads.lock().unwrap().is_empty());
    let (status, succeeded) = http_call(
        &router,
        &token,
        &path,
        json!({"confirmation":fresh["confirmation"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(succeeded["status"], "succeeded");
    assert_eq!(vendor.uploads.lock().unwrap().len(), 1);

    let disconnected = TransferScope {
        destination_folder_token: "folder_disconnected".into(),
        ..selection
    };
    let (status, review) = http_call(
        &router,
        &token,
        "/api/v1/zoho-lark-transfers/review",
        serde_json::to_value(&disconnected).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let path = format!(
        "/api/v1/zoho-lark-transfers/{}/confirm",
        review["id"].as_str().unwrap()
    );
    let writes = vendor.uploads.lock().unwrap().len();
    let downloads = vendor.downloads.load(Ordering::SeqCst);
    let (status, uncertain) = tokio::time::timeout(
        Duration::from_secs(15),
        http_call(
            &router,
            &token,
            &path,
            json!({"confirmation":review["confirmation"]}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(uncertain, json!({"status":"uncertain"}));
    assert_eq!(vendor.uploads.lock().unwrap().len(), writes + 1);
    assert_eq!(
        http_call(
            &router,
            &token,
            &path,
            json!({"confirmation":review["confirmation"]})
        )
        .await,
        (status, uncertain)
    );
    assert_eq!(vendor.uploads.lock().unwrap().len(), writes + 1);
    assert_eq!(vendor.downloads.load(Ordering::SeqCst), downloads + 1);
    server.abort();
    db.drop().await.unwrap();
}
