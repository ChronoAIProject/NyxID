use super::*;
use crate::{
    crypto::jwt,
    models::{
        api_key, consent,
        downstream_service::{self, DownstreamService},
        oauth_broker_binding as bindings, oauth_client, refresh_token, user,
    },
    services::{
        identity_service::{self, Principal, PrincipalClaims},
        key_service::{self, client_keys as keys},
        security_readiness_service as readiness, token_service,
    },
    test_utils::{test_app_state, test_auto_connected_catalog_service, test_user},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request as HttpRequest,
};
use mongodb::bson::{self, Document};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

mod replacement;

const CREATE: &str = "/oauth/bindings";
const TOKEN: &str = "/oauth/token";
const IDENTITY: &str = "urn:nyxid:params:oauth:token-type:identity-assertion";
const ACCESS: &str = "urn:ietf:params:oauth:token-type:access_token";
type Key = (jsonwebtoken::EncodingKey, jsonwebtoken::jwk::Jwk);

struct Case {
    f: keys::tests::Fixture,
    state: AppState,
    app: Router,
    key: Key,
    service: DownstreamService,
}
impl Case {
    async fn new() -> Self {
        let mut f = keys::tests::Fixture::new().await;
        let db = &f.db;
        readiness::ready_test_replica(db).await;
        let state = test_app_state(db.clone());
        let (public, private) = crate::routes::build_router_with_state(state.clone());
        let mut service = test_auto_connected_catalog_service();
        service.identity_include_principal = true;
        service.identity_propagation_mode = "jwt".into();
        db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
            .insert_one(&service)
            .await
            .unwrap();
        f.client.allowed_scopes = caller::SCOPE.into();
        f.client.caller_service_id = Some(service.id.clone());
        db.collection::<OauthClient>(oauth_client::COLLECTION_NAME)
            .replace_one(doc! {"_id":&f.client.id}, &f.client)
            .await
            .unwrap();
        consent_service::grant_consent_with_services(
            db,
            &f.user,
            &f.client.id,
            caller::SCOPE,
            Some(vec![f.service.clone()]),
        )
        .await
        .unwrap();
        Self {
            f,
            app: public.merge(private).with_state(state.clone()),
            state,
            service,
            key: dpop::test_dpop_keypair(),
        }
    }
    async fn signed_in(&self) -> String {
        let session = token_service::create_session(&self.f.db, &self.f.user, None, None)
            .await
            .unwrap();
        let mut auth = crate::test_utils::test_auth_user(&self.f.user);
        auth.session_id = Some(Uuid::parse_str(&session.session_id).unwrap());
        self.identity(PrincipalClaims::from_auth(&auth)).await
    }
    async fn identity(&self, caller: PrincipalClaims) -> String {
        let person = test_user(&self.f.user, user::UserType::Person);
        identity_service::generate_identity_assertion(
            &self.state.jwt_keys,
            &self.state.config,
            &Principal::from(&person),
            &caller,
            &self.service,
            &self.f.db,
        )
        .await
        .unwrap()
        .to_string()
    }
    fn headers(&self, key: Option<&Key>, method: &str, path: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        let credentials = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", self.f.client.id, self.f.secret));
        h.insert(
            header::AUTHORIZATION,
            format!("Basic {credentials}").parse().unwrap(),
        );
        if let Some((encoding, jwk)) = key {
            let target = dpop::htu_from_base_and_path(&self.state.config.base_url, path).unwrap();
            let proof = dpop::sign_test_proof(
                encoding,
                jwk,
                method,
                &target,
                Utc::now().timestamp(),
                &Uuid::new_v4().to_string(),
            );
            h.insert("dpop", proof.parse().unwrap());
        }
        h
    }
    async fn send(&self, method: &str, path: &str, h: HeaderMap, data: Value) -> Response {
        let mut builder = HttpRequest::builder().method(method).uri(path);
        *builder.headers_mut().unwrap() = h;
        let (content, body) = if matches!(path, TOKEN | "/oauth/introspect" | "/oauth/revoke") {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in data.as_object().unwrap() {
                form.append_pair(k, v.as_str().unwrap());
            }
            ("application/x-www-form-urlencoded", form.finish())
        } else {
            ("application/json", data.to_string())
        };
        let req = builder
            .header(header::CONTENT_TYPE, content)
            .body(Body::from(body))
            .unwrap();
        self.app.clone().oneshot(req).await.unwrap()
    }
    async fn post(&self, kind: &str, subject: &str) -> Response {
        self.send(
            "POST",
            CREATE,
            self.headers(Some(&self.key), "POST", CREATE),
            json!({"subject_token":subject,"subject_token_type":kind}),
        )
        .await
    }
    async fn create(&self) -> Value {
        let assertion = self.signed_in().await;
        read(self.post(IDENTITY, &assertion).await, 201).await
    }
    async fn rotate(&self, id: &str, key: Option<&Key>) -> Response {
        self.send("POST",TOKEN,self.headers(key,"POST",TOKEN),
            json!({"grant_type":"urn:ietf:params:oauth:grant-type:token-exchange","subject_token":id,
                "subject_token_type":oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE})).await
    }
    async fn bearer(&self, token: &str, path: &str, body: Value) -> Response {
        self.authorized(token, "POST", path, body).await
    }
    async fn authorized(&self, token: &str, method: &str, path: &str, body: Value) -> Response {
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        self.send(method, path, h, body).await
    }
    async fn issued_activity(&self) -> Vec<Document> {
        use futures::TryStreamExt;
        self.f
            .db
            .collection::<Document>(crate::models::security_effect_intent::COLLECTION_NAME)
            .find(doc! {"kind":"audit","event.event_type":"oauth_broker_binding_issued"})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap()
    }
    async fn assert_open(&self, raw: &str, open: bool) {
        let path = "/oauth/introspect";
        let result = read(
            self.send(
                "POST",
                path,
                self.headers(None, "POST", path),
                json!({"token":raw}),
            )
            .await,
            200,
        )
        .await;
        assert_eq!(result["active"], open);
        let list = oauth_broker_service::list_user_bindings(&self.f.db, &self.f.user)
            .await
            .unwrap();
        assert_eq!(
            list.iter()
                .any(|b| b.binding_hash == bindings::hash_binding_id(raw)),
            open
        );
        assert_eq!(self.counts().await.0, u64::from(open));
        let mut tx = crate::services::transaction_service::begin_journaled(&self.f.db)
            .await
            .unwrap();
        let usable = caller::fence_key_issue(
            &self.f.db,
            &mut tx,
            &self.f.client,
            &self.f.user,
            &bindings::hash_binding_id(raw),
        )
        .await
        .unwrap();
        tx.abort_transaction().await.unwrap();
        assert_eq!(usable, open);
    }
    async fn counts(&self) -> (u64, u64) {
        let mut tx = crate::services::transaction_service::begin_journaled(&self.f.db)
            .await
            .unwrap();
        let b = caller::live_count(&self.f.db, &mut tx, &self.f.client)
            .await
            .unwrap();
        let k = keys::active_count(&self.f.db, &mut tx, &self.f.client.id)
            .await
            .unwrap();
        tx.abort_transaction().await.unwrap();
        (b, k)
    }
    // The app's own address is always there, each available connection once.
    fn addresses(&self, slugs: &[&str]) -> Vec<String> {
        let mut all: Vec<_> = slugs
            .iter()
            .map(|slug| oauth_resource_service::user_service_resource_uri(&self.state.config, slug))
            .collect();
        all.sort();
        all.dedup();
        all
    }
    fn check(&self, v: &Value, services: &[String]) {
        self.check_named(v, services, "demo");
    }
    fn check_named(&self, v: &Value, services: &[String], slug: &str) {
        assert_eq!(v["token_type"], "Bearer");
        assert_eq!(v["expires_in"], 300);
        assert_eq!(v["scope"], caller::SCOPE);
        assert!(v.get("refresh_token").is_none());
        let t = jwt::verify_token(
            &self.state.jwt_keys,
            &self.state.config,
            v["access_token"].as_str().unwrap(),
        )
        .unwrap();
        assert!(t.cnf.is_none() && t.protected_consent.is_some());
        assert_eq!(t.client_id.as_deref(), Some(self.f.client.id.as_str()));
        assert_eq!(t.exp - t.iat, 300);
        assert_eq!(t.allow_all_services, Some(false));
        assert_eq!(t.allowed_service_ids.as_deref(), Some(services));
        let mut slugs = vec![self.service.slug.as_str()];
        if !services.is_empty() {
            slugs.push(slug);
        }
        assert_eq!(t.resources, Some(self.addresses(&slugs)));
    }
    async fn grant(&self, ids: Vec<String>) {
        consent_service::grant_consent_with_services(
            &self.f.db,
            &self.f.user,
            &self.f.client.id,
            caller::SCOPE,
            Some(ids),
        )
        .await
        .unwrap();
    }
    async fn withdraw(&self) {
        consent_service::revoke_consent(&self.f.db, &self.f.user, &self.f.client.id)
            .await
            .unwrap();
    }
}
async fn read(response: Response, status: u16) -> Value {
    assert_eq!(response.status().as_u16(), status);
    let bytes = to_bytes(response.into_body(), 128 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn one_signed_identity_commits_once_and_parallel_rotations_keep_the_live_grant() {
    let t = Box::pin(Case::new()).await;
    let token = t.signed_in().await;
    let (a, b) = tokio::join!(t.post(IDENTITY, &token), t.post(IDENTITY, &token));
    let (yes, no) = if a.status() == StatusCode::CREATED {
        (a, b)
    } else {
        (b, a)
    };
    let v = read(yes, 201).await;
    assert_eq!(v["limited"], false);
    assert_eq!(v.as_object().unwrap().len(), 7);
    assert_eq!(v["services"], json!([t.f.service]));
    assert_eq!(read(no, 409).await["error"], "proof_used");
    t.check(&v, std::slice::from_ref(&t.f.service));
    let raw = v["binding_id"].as_str().unwrap();
    assert_eq!(t.counts().await, (1, 1));
    let original = caller::find(&t.f.db, raw).await.unwrap().unwrap();
    assert!(original.last_used_at.is_none());
    let stored =
        t.f.db
            .collection::<refresh_token::RefreshToken>(refresh_token::COLLECTION_NAME)
            .find_one(doc! {"jti":&original.refresh_token_jti})
            .await
            .unwrap()
            .unwrap();
    assert!(stored.protected_consent.is_some() && !stored.allow_all_services);
    assert_eq!(
        stored.expires_at - stored.created_at,
        chrono::Duration::hours(1)
    );
    t.grant(vec![]).await;
    let (a, b) = tokio::join!(t.rotate(raw, Some(&t.key)), t.rotate(raw, Some(&t.key)));
    for r in [a, b] {
        t.check(&read(r, 200).await, &[])
    }
    t.grant(vec![t.f.service.clone()]).await;
    t.check(
        &read(t.rotate(raw, Some(&t.key)).await, 200).await,
        std::slice::from_ref(&t.f.service),
    );
    let current = caller::find(&t.f.db, raw).await.unwrap().unwrap();
    assert_eq!(current.cnf, original.cnf);
    assert_eq!(current.rotation_version, 3);
    let row =
        t.f.db
            .collection::<refresh_token::RefreshToken>(refresh_token::COLLECTION_NAME)
            .find_one(doc! {"jti":current.refresh_token_jti})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.expires_at - row.created_at, chrono::Duration::days(7));
    assert!(row.protected_consent.is_some());
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn creation_records_one_redacted_activity_and_refusal_and_exchange_record_none() {
    let t = Box::pin(Case::new()).await;
    let identity = t.signed_in().await;
    t.withdraw().await;
    assert_eq!(
        read(t.post(IDENTITY, &identity).await, 409).await["error"],
        "consent_required"
    );
    assert!(t.issued_activity().await.is_empty());

    t.grant(vec![]).await;
    let first = read(t.post(IDENTITY, &identity).await, 201).await;
    let handle = first["binding_id"].as_str().unwrap();
    assert_eq!(t.issued_activity().await.len(), 1);
    assert_eq!(
        read(t.post(IDENTITY, &identity).await, 409).await["error"],
        "proof_used"
    );
    assert_eq!(
        t.rotate(handle, Some(&t.key)).await.status(),
        StatusCode::OK
    );
    let rows = t.issued_activity().await;
    assert_eq!(rows.len(), 1);
    let event = rows[0].get_document("event").unwrap();
    assert_eq!(event.get_str("user_id").unwrap(), t.f.user);
    assert_eq!(
        serde_json::to_value(event.get_document("event_data").unwrap()).unwrap(),
        json!({
            "client_id":&t.f.client.id,
            "binding_hash":oauth_broker_service::binding_hash_prefix(&bindings::hash_binding_id(handle)),
            "scope":caller::SCOPE,
            "sender_constraint":"dpop",
            "source":"signed_identity",
        })
    );
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn proof_is_required_on_every_exchange_and_return_and_does_not_end_the_binding() {
    let t = Box::pin(Case::new()).await;
    let v = t.create().await;
    let raw = v["binding_id"].as_str().unwrap();
    let path = format!("{CREATE}/{raw}");
    let wrong = dpop::test_dpop_keypair();
    for key in [None, Some(&wrong)] {
        assert_eq!(
            read(t.rotate(raw, key).await, 400).await["error"],
            "invalid_proof"
        );
        let res = t
            .send(
                "DELETE",
                &path,
                t.headers(key, "DELETE", &path),
                Value::Null,
            )
            .await;
        assert_eq!(read(res, 400).await["error"], "invalid_proof");
    }
    let res = t.send("DELETE", &path, HeaderMap::new(), Value::Null).await;
    assert_eq!(read(res, 401).await["error"], "invalid_client");
    assert_eq!(t.rotate(raw, Some(&t.key)).await.status(), StatusCode::OK);
    for _ in 0..2 {
        let res = t
            .send(
                "DELETE",
                &path,
                t.headers(Some(&t.key), "DELETE", &path),
                Value::Null,
            )
            .await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(
        read(t.rotate(raw, Some(&t.key)).await, 400).await["error"],
        "invalid_grant"
    );
    assert_eq!(t.counts().await, (0, 1));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn consent_absent_missing_list_and_empty_list_are_distinct_and_a_refusal_does_not_spend_the_identity()
 {
    let t = Box::pin(Case::new()).await;
    let token = t.signed_in().await;
    t.withdraw().await;
    let answer = read(t.post(IDENTITY, &token).await, 409).await;
    assert_eq!(answer["error"], "consent_required");
    assert!(
        answer["consent_url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("?app={}", t.f.client.id))
    );
    t.grant(vec![]).await;
    let rows = t.f.db.collection::<Document>(consent::COLLECTION_NAME);
    let filter = doc! {"client_id":&t.f.client.id};
    for all in [true, false] {
        rows.update_one(
            filter.clone(),
            doc! {"$unset":{"allowed_service_ids":""},"$set":{"allow_all_services":all}},
        )
        .await
        .unwrap();
        assert_eq!(
            read(t.post(IDENTITY, &token).await, 409).await["error"],
            "consent_required"
        );
    }
    rows.update_one(filter, doc! {"$set":{"allowed_service_ids":[]}})
        .await
        .unwrap();
    let v = read(t.post(IDENTITY, &token).await, 201).await;
    t.check(&v, &[]);
    assert_eq!(v["services"], json!([]));
    t.withdraw().await;
    t.grant(vec![]).await;
    assert_eq!(
        read(
            t.rotate(v["binding_id"].as_str().unwrap(), Some(&t.key))
                .await,
            400
        )
        .await["error"],
        "invalid_grant"
    );
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn client_and_replica_switches_and_subject_errors_are_disjoint() {
    let t = Box::pin(Case::new()).await;
    let token = t.signed_in().await;
    let mut wrong = t.service.clone();
    wrong.id = Uuid::new_v4().to_string();
    let foreign = identity_service::generate_identity_assertion(
        &t.state.jwt_keys,
        &t.state.config,
        &Principal::from(&test_user(&t.f.user, user::UserType::Person)),
        &PrincipalClaims::person(),
        &wrong,
        &t.f.db,
    )
    .await
    .unwrap();
    assert_eq!(
        read(t.post(IDENTITY, &foreign).await, 400).await["error"],
        "invalid_proof"
    );
    assert_eq!(
        read(
            t.send("POST", CREATE, HeaderMap::new(), json!({})).await,
            401
        )
        .await["error"],
        "invalid_client"
    );
    assert_eq!(
        read(
            t.send(
                "POST",
                CREATE,
                t.headers(None, "POST", CREATE),
                json!({"subject_token_type":IDENTITY,"subject_token":token})
            )
            .await,
            400
        )
        .await["error"],
        "invalid_proof"
    );
    for key in [
        t.f.old.full_key.clone(),
        t.identity(PrincipalClaims::key(&t.f.old.id, &t.f.user, None, None))
            .await,
        t.identity(PrincipalClaims::ServiceAccount).await,
    ] {
        let denied = read(t.post(IDENTITY, &key).await, 403).await;
        assert_eq!(denied["error"], "person_required");
        assert!(!denied["consent_url"].as_str().unwrap().contains("key="));
    }
    assert_eq!(
        read(t.post(IDENTITY, "malformed").await, 400).await["error"],
        "invalid_proof"
    );
    let users = t.f.db.collection::<Document>(user::COLLECTION_NAME);
    users
        .update_one(doc! {"_id":&t.f.user}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        read(t.post(IDENTITY, &token).await, 409).await["error"],
        "account_inactive"
    );
    users
        .update_one(doc! {"_id":&t.f.user}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    let clients = t.f.db.collection::<Document>(oauth_client::COLLECTION_NAME);
    for update in [
        doc! {"client_key_renewal_enabled":false},
        doc! {"caller_service_id":null,"client_key_renewal_enabled":true},
    ] {
        clients
            .update_one(doc! {"_id":&t.f.client.id}, doc! {"$set":update})
            .await
            .unwrap();
        assert_eq!(
            read(t.post(IDENTITY, &token).await, 403).await["error"],
            "exchange_not_allowed"
        );
    }
    clients
        .replace_one(
            doc! {"_id":&t.f.client.id},
            bson::to_document(&t.f.client).unwrap(),
        )
        .await
        .unwrap();
    let other = readiness::overlapping_test_replica(&t.f.db).await;
    readiness::remove_test_replica_capability(&t.f.db, &other, readiness::CLIENT_KEY_RENEWAL).await;
    assert_eq!(
        read(t.post(IDENTITY, &token).await, 403).await["error"],
        "exchange_not_allowed"
    );
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn an_empty_request_tells_an_app_whether_the_exchange_is_offered() {
    let t = Box::pin(Case::new()).await;
    let ask = || t.send("POST", CREATE, t.headers(None, "POST", CREATE), json!({}));
    assert_eq!(read(ask().await, 400).await["error"], "invalid_request");
    let clients = t.f.db.collection::<Document>(oauth_client::COLLECTION_NAME);
    for update in [
        doc! {"client_key_renewal_enabled":false},
        doc! {"caller_service_id":null,"client_key_renewal_enabled":true},
    ] {
        clients
            .update_one(doc! {"_id":&t.f.client.id}, doc! {"$set":update})
            .await
            .unwrap();
        assert_eq!(
            read(ask().await, 403).await["error"],
            "exchange_not_allowed"
        );
    }
    clients
        .replace_one(
            doc! {"_id":&t.f.client.id},
            bson::to_document(&t.f.client).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(read(ask().await, 400).await["error"], "invalid_request");
    let other = readiness::overlapping_test_replica(&t.f.db).await;
    readiness::remove_test_replica_capability(&t.f.db, &other, readiness::CALLER_BINDINGS).await;
    assert_eq!(
        read(ask().await, 403).await["error"],
        "exchange_not_allowed"
    );
    assert_eq!(
        t.f.db
            .collection::<Document>(bindings::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_live_sign_in_and_this_clients_token_are_personal_but_another_app_and_derivatives_are_not()
 {
    let t = Box::pin(Case::new()).await;
    let user = Uuid::parse_str(&t.f.user).unwrap();
    let state = &t.state;
    let login = token_service::create_session(&t.f.db, &t.f.user, None, None)
        .await
        .unwrap();
    let sign_in = jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &user,
        caller::SCOPE,
        Some(&jwt::RbacClaimData {
            roles: None,
            groups: None,
            permissions: None,
            sid: Some(login.session_id),
        }),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let first = read(t.post(ACCESS, &sign_in).await, 201).await;
    let token = first["access_token"].as_str().unwrap();
    assert_eq!(
        read(t.post(ACCESS, token).await, 403).await["error"],
        "person_required"
    );
    let grant =
        t.f.db
            .collection::<consent::Consent>(consent::COLLECTION_NAME)
            .find_one(doc! {"client_id":&t.f.client.id})
            .await
            .unwrap()
            .unwrap();
    let reference = consent_service::protected_reference(&grant).unwrap();
    let sign = |client: &str| {
        jwt::generate_oauth_access_token_with_consent(
            &state.jwt_keys,
            &state.config,
            &user,
            caller::SCOPE,
            None,
            None,
            None,
            None,
            None,
            client,
            Some(&reference),
        )
        .unwrap()
    };
    assert_eq!(
        t.post(ACCESS, &sign(&t.f.client.id)).await.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        read(t.post(ACCESS, &sign("other")).await, 400).await["error"],
        "invalid_proof"
    );
    let events = t.issued_activity().await;
    let mut sources = events
        .iter()
        .map(|row| {
            row.get_document("event")
                .unwrap()
                .get_document("event_data")
                .unwrap()
                .get_str("source")
                .unwrap()
        })
        .collect::<Vec<_>>();
    sources.sort_unstable();
    assert_eq!(sources, ["app_token", "sign_in"]);
    let res = crate::services::oauth_token_authority_service::with_unavailable_user_read(
        t.post(ACCESS, &sign_in),
    )
    .await;
    assert_eq!(read(res, 503).await["error"], "temporarily_unavailable");
    for data in [
        json!({"grant_type":"refresh_token","refresh_token":token}),
        json!({"grant_type":"urn:ietf:params:oauth:grant-type:token-exchange","subject_token_type":ACCESS,"subject_token":token}),
    ] {
        let res = t
            .send("POST", TOKEN, t.headers(None, "POST", TOKEN), data)
            .await;
        assert!(res.status().is_client_error());
    }
    let res = t
        .bearer(
            token,
            "/api/v1/developer/oauth-clients",
            json!({"name":"Child","redirect_uris":["https://app.example/cb"]}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn caller_key_preserves_the_plan_callback_and_response_and_both_withdrawal_orders_are_closed()
{
    use crate::models::node::{self, Node, NodeStatus};
    let t = Box::pin(Case::new()).await;
    let route_node = Uuid::new_v4().to_string();
    t.f.db
        .collection::<Node>(node::COLLECTION_NAME)
        .insert_one(crate::services::api_key_scope_service::tests::test_node(
            &route_node,
            &t.f.user,
            NodeStatus::Online,
        ))
        .await
        .unwrap();
    t.f.db
        .collection::<UserService>(USER_SERVICES)
        .update_one(
            doc! {"_id":&t.f.service},
            doc! {"$set":{"node_id":&route_node}},
        )
        .await
        .unwrap();
    let v = t.create().await;
    let token = v["access_token"].as_str().unwrap();
    let route = "/api/v1/api-keys";
    let mut body = json!({"name":"Bot","platform":"generic","callback_url":"https://app.example/callback",
        "scopes":"proxy read","allowed_service_ids":[t.f.service],"allow_all_services":false,
        "allow_all_nodes":false,"allowed_node_ids":[route_node],"scope_plan_digest":"stale"});
    assert!(
        !t.bearer(token, route, body.clone())
            .await
            .status()
            .is_success()
    );
    let plan = read(
        t.bearer(
            token,
            "/api/v1/api-keys/scope-plan",
            json!({"selected_service_ids":[t.f.service]}),
        )
        .await,
        200,
    )
    .await;
    body["scope_plan_digest"] = plan["normalized_grant_digest"].clone();
    assert!(body["scope_plan_digest"].is_string());
    let response = read(t.bearer(token, route, body.clone()).await, 200).await;
    assert_eq!(response["scopes"], "proxy read");
    assert_eq!(response["allowed_node_ids"], json!([route_node]));
    let key =
        t.f.db
            .collection::<api_key::ApiKey>(api_key::COLLECTION_NAME)
            .find_one(doc! {"_id":response["id"].as_str().unwrap()})
            .await
            .unwrap()
            .unwrap();
    let own = key.client_ownership.unwrap();
    assert_eq!(own.client_id, t.f.client.id);
    assert_eq!(own.attempt, 1);
    assert_eq!(
        key.callback_url.as_deref(),
        Some("https://app.example/callback")
    );
    assert_eq!(key.platform.as_deref(), Some("generic"));
    let secret = response["full_key"].as_str().unwrap();
    key_service::validate_api_key(&t.f.db, secret)
        .await
        .unwrap();
    assert_eq!(t.counts().await, (1, 2));
    let auth = AuthUser::personal_key_token(&t.state, token).await.unwrap();
    t.withdraw().await;
    assert!(
        key_service::validate_api_key(&t.f.db, secret)
            .await
            .is_err()
    );
    assert_eq!(t.counts().await, (0, 0));
    let hash = caller::binding_hash(auth.token_jti.as_deref().unwrap()).unwrap();
    let request = serde_json::from_value(body).unwrap();
    assert!(
        Box::pin(keys::issue_caller_key(
            &t.f.db,
            &auth,
            hash,
            &request,
            "proxy read",
            crate::services::api_key_validation::NewKeyExpiry::Default
        ))
        .await
        .is_err()
    );
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn return_and_end_need_only_the_owning_client_and_the_binding_proof() {
    let t = Box::pin(Case::new()).await;
    let v = t.create().await;
    let raw = v["binding_id"].as_str().unwrap();
    let path = format!("{CREATE}/{raw}");
    let mut headers = t.headers(Some(&t.key), "DELETE", &path);
    let wrong =
        base64::engine::general_purpose::STANDARD.encode(format!("{}:wrong", t.f.client.id));
    headers.insert(
        header::AUTHORIZATION,
        format!("Basic {wrong}").parse().unwrap(),
    );
    assert_eq!(
        read(t.send("DELETE", &path, headers, Value::Null).await, 401).await["error"],
        "invalid_client"
    );
    let key_path = format!("/oauth/client-keys/{}", t.f.old.id);
    let deleted = t
        .send(
            "DELETE",
            &key_path,
            t.headers(None, "DELETE", &key_path),
            Value::Null,
        )
        .await;
    assert!(read(deleted, 200).await["ended_at"].is_string());
    assert_eq!(t.counts().await, (1, 0));
    assert!(
        key_service::validate_api_key(&t.f.db, &t.f.old.full_key)
            .await
            .is_err()
    );
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn one_hour_without_exchange_then_idle_and_account_disable_all_end_access() {
    let t = Box::pin(Case::new()).await;
    for exchanged in [false, true] {
        let v = t.create().await;
        let raw = v["binding_id"].as_str().unwrap();
        t.assert_open(raw, true).await;
        let mut change =
            doc! {"created_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::hours(1))};
        if exchanged {
            assert_eq!(t.rotate(raw, Some(&t.key)).await.status(), StatusCode::OK);
            change.insert(
                "last_used_at",
                bson::DateTime::from_chrono(Utc::now() - chrono::Duration::days(7)),
            );
        }
        t.f.db
            .collection::<Document>(bindings::COLLECTION_NAME)
            .update_one(
                doc! {"_id":bindings::hash_binding_id(raw)},
                doc! {"$set":change},
            )
            .await
            .unwrap();
        assert_eq!(
            read(t.rotate(raw, Some(&t.key)).await, 400).await["error"],
            "invalid_grant"
        );
        t.assert_open(raw, false).await;
    }
    let v = t.create().await;
    for active in [false, true] {
        crate::services::admin_user_service::set_user_active(
            &t.f.db,
            &Uuid::new_v4().to_string(),
            &t.f.user,
            active,
        )
        .await
        .unwrap();
    }
    assert_eq!(
        read(
            t.rotate(v["binding_id"].as_str().unwrap(), Some(&t.key))
                .await,
            400
        )
        .await["error"],
        "invalid_grant"
    );
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn admission_failure_has_retry_after() {
    let t = Box::pin(Case::new()).await;
    crate::services::coordination_service::TEST_RATE_WINDOW_NOW
        .scope(std::cell::Cell::new(bson::DateTime::now()), async {
            for _ in 0..60 {
                assert!(
                    limit_client(&t.state, &t.f.client.id, "oauth_caller_bindings")
                        .await
                        .is_ok()
                )
            }
            let response = t.post(IDENTITY, "invalid").await;
            assert!(response.headers().contains_key(header::RETRY_AFTER));
            assert_eq!(read(response, 429).await["error"], "rate_limited");
        })
        .await;
    t.f.db.drop().await.unwrap();
}

impl Case {
    async fn both_key_routes(&self, body: Value) -> [Response; 2] {
        let first = self.create().await;
        let api = self
            .bearer(
                first["access_token"].as_str().unwrap(),
                "/api/v1/api-keys",
                body.clone(),
            )
            .await;
        let mut direct = body;
        let path = "/oauth/client-keys";
        let mut headers = self.headers(None, "POST", path);
        headers.insert(
            "idempotency-key",
            Uuid::new_v4().to_string().parse().unwrap(),
        );
        direct["token"] = json!(
            jwt::generate_access_token(
                &self.state.jwt_keys,
                &self.state.config,
                &Uuid::parse_str(&self.f.user).unwrap(),
                caller::SCOPE,
                None,
                None,
                None,
                None,
                Some(jwt::AccessTokenRestrictions {
                    resources: &[],
                    allowed_service_ids: std::slice::from_ref(&self.f.service),
                    allowed_node_ids: &[],
                    allow_all_nodes: false,
                })
            )
            .unwrap()
        );
        direct["attempt"] = json!(1);
        let oauth = self.send("POST", path, headers, direct).await;
        [api, oauth]
    }
    fn selection(&self) -> Value {
        json!({"name":"Shared rules","scopes":"proxy read","allowed_service_ids":[self.f.service],"allowed_node_ids":[]})
    }
}

macro_rules! refused_on_both {
    ($name:ident,$field:literal,$value:expr) => {
        #[tokio::test]
        async fn $name() {
            let t = Box::pin(Case::new()).await;
            let mut body = t.selection();
            if $field == "allow_all_services" {
                body["allowed_service_ids"] = json!([]);
            }
            body[$field] = json!($value);
            for response in Box::pin(t.both_key_routes(body)).await {
                assert!(response.status().is_client_error(), "{}", response.status());
            }
            assert_eq!(t.counts().await, (1, 1));
            t.f.db.drop().await.unwrap();
        }
    };
}

refused_on_both!(both_refuse_all_services, "allow_all_services", true);
refused_on_both!(
    both_refuse_automatic_services,
    "allow_auto_connected_services",
    true
);
refused_on_both!(both_refuse_all_nodes, "allow_all_nodes", true);
refused_on_both!(both_refuse_unknown_nodes, "allowed_node_ids", ["outside"]);
refused_on_both!(both_refuse_write_scope, "scopes", "proxy read write");
refused_on_both!(both_refuse_nonexpiry, "never_expires", true);
refused_on_both!(
    both_refuse_a_longer_lifetime,
    "expires_at",
    (Utc::now() + chrono::Duration::days(31)).to_rfc3339()
);

#[tokio::test]
async fn both_refuse_a_live_service_outside_consent_instead_of_removing_it() {
    let t = Box::pin(Case::new()).await;
    let extra = Uuid::new_v4().to_string();
    t.f.db
        .collection::<UserService>(USER_SERVICES)
        .insert_one(crate::test_utils::test_user_service(
            &extra, &t.f.user, "second", "other", None, None,
        ))
        .await
        .unwrap();
    let mut body = t.selection();
    body["allowed_service_ids"] = json!([t.f.service, extra]);
    let [api, oauth] = Box::pin(t.both_key_routes(body)).await;
    assert_eq!(api.status(), StatusCode::FORBIDDEN);
    assert_eq!(read(oauth, 409).await["error"], "consent_required");
    assert_eq!(t.counts().await, (1, 1));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn both_issue_the_exact_selection_in_separate_thirty_day_slots() {
    let t = Box::pin(Case::new()).await;
    let [api, oauth] = Box::pin(t.both_key_routes(t.selection())).await;
    let mut slots = std::collections::HashSet::new();
    let first = read(api, 200).await;
    let second = read(oauth, 201).await;
    for id in [&first["id"], &second["key_id"]] {
        let row =
            t.f.db
                .collection::<api_key::ApiKey>(api_key::COLLECTION_NAME)
                .find_one(doc! {"_id":id.as_str().unwrap()})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(row.allowed_service_ids, std::slice::from_ref(&t.f.service));
        assert!(row.allowed_node_ids.is_empty());
        assert!(
            !row.allow_all_nodes && !row.allow_all_services && !row.allow_auto_connected_services
        );
        assert_eq!(row.scopes, "proxy read");
        assert_eq!(
            row.expires_at.unwrap() - row.issued_at(),
            chrono::Duration::days(30)
        );
        let own = row.client_ownership.unwrap();
        assert_eq!(own.client_id, t.f.client.id);
        assert_eq!(own.attempt, 1);
        assert!(slots.insert(own.slot));
    }
    assert_eq!(t.counts().await, (1, 3));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn an_explicit_organization_key_keeps_its_ordinary_owner_and_policy() {
    use crate::models::org_membership::{self, OrgMembership, OrgRole};
    let t = Box::pin(Case::new()).await;
    let org = Uuid::new_v4().to_string();
    t.f.db
        .collection::<User>(USERS)
        .insert_one(test_user(&org, user::UserType::Org))
        .await
        .unwrap();
    t.f.db
        .collection::<OrgMembership>(org_membership::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_membership(
            &org,
            &t.f.user,
            OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
    let first = t.create().await;
    let token = first["access_token"].as_str().unwrap();
    let path = "/api/v1/api-keys";
    let list = format!("{path}?org_id={org}");
    let plan = "/api/v1/api-keys/scope-plan";
    let selection = json!({"target_org_id":org,"selected_service_ids":[]});
    let create = json!({"name":"Organization","target_org_id":org,"scopes":"write","allowed_service_ids":[],"allowed_node_ids":[],"allow_all_services":false,"allow_all_nodes":false});
    read(t.bearer(token, plan, selection.clone()).await, 200).await;
    let response = read(t.bearer(token, path, create.clone()).await, 200).await;
    let row =
        t.f.db
            .collection::<api_key::ApiKey>(api_key::COLLECTION_NAME)
            .find_one(doc! {"_id":response["id"].as_str().unwrap()})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.user_id, org);
    assert!(row.client_ownership.is_none());
    assert_eq!(row.scopes, "write");
    assert_eq!(t.counts().await, (1, 1));
    let detail = format!("{path}/{}", row.id);
    for url in [&list, &detail] {
        read(t.authorized(token, "GET", url, Value::Null).await, 200).await;
    }
    let flags =
        t.f.db
            .collection::<Document>(crate::models::feature_flag_override::COLLECTION_NAME);
    let now = bson::DateTime::now();
    flags.insert_one(doc!{"_id":Uuid::new_v4().to_string(),"flag_key":"auth:app-token-management-v1",
        "target_kind":"global","enabled":true,"updated_by":&t.f.user,"created_at":now,"updated_at":now}).await.unwrap();
    for (method, url, data) in [
        ("POST", path, create),
        ("POST", plan, selection),
        ("GET", &list, Value::Null),
        ("GET", &detail, Value::Null),
        ("DELETE", &detail, Value::Null),
    ] {
        let denied = read(t.authorized(token, method, url, data).await, 403).await;
        assert_eq!(denied["details"]["credential_type"], "oauth_client");
    }
    read(t.authorized(token, "GET", path, Value::Null).await, 200).await;
    flags
        .delete_one(doc! {"flag_key":"auth:app-token-management-v1"})
        .await
        .unwrap();
    read(
        t.authorized(token, "DELETE", &detail, Value::Null).await,
        200,
    )
    .await;
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn signed_person_follows_the_exact_current_sign_in() {
    use crate::models::session;
    let t = Box::pin(Case::new()).await;
    let db = &t.f.db;
    let login = token_service::create_session(db, &t.f.user, None, None)
        .await
        .unwrap();
    let sid = &login.session_id;
    let mut auth = crate::test_utils::test_auth_user(&t.f.user);
    auth.session_id = Some(Uuid::parse_str(sid).unwrap());
    let caller = PrincipalClaims::from_auth(&auth);
    let wire = serde_json::to_value(&caller).unwrap();
    assert_eq!(wire["principal_kind"], "person");
    assert_eq!(wire["owner_session"].as_str().unwrap().len(), 64);
    assert!(!wire.to_string().contains(sid.as_str()));
    let ordinary = identity_service::signed_test_claims(&t.state, &t.f.user, &caller).await;
    assert!(ordinary.get("owner_session").is_none());
    let signed = t.identity(caller).await;
    auth.oauth_client_id = Some("another-app".into());
    auth.auth_method = crate::mw::auth::AuthMethod::AccessToken;
    for principal in [PrincipalClaims::person(), PrincipalClaims::from_auth(&auth)] {
        let proof = t.identity(principal).await;
        assert_eq!(
            read(t.post(IDENTITY, &proof).await, 403).await["error"],
            "person_required"
        );
    }

    let sessions = db.collection::<Document>(session::COLLECTION_NAME);
    let users = db.collection::<Document>(user::COLLECTION_NAME);
    users
        .update_one(doc! {"_id":&t.f.user}, doc! {"$set":{"mfa_enabled":true}})
        .await
        .unwrap();
    let _other = token_service::create_session_with_transaction_and_assurance(
        db, &t.f.user, None, None, None, true,
    )
    .await
    .unwrap();
    for change in [
        doc! {"mfa_assured":false},
        doc! {"mfa_assured":true,"revoked":true},
        doc! {"revoked":false,"expires_at":bson::DateTime::now()},
        doc! {"expires_at":bson::DateTime::from_chrono(Utc::now()+chrono::Duration::hours(1)),"user_id":Uuid::new_v4().to_string()},
    ] {
        sessions
            .update_one(doc! {"_id":sid}, doc! {"$set":change})
            .await
            .unwrap();
        assert_eq!(
            read(t.post(IDENTITY, &signed).await, 403).await["error"],
            "person_required"
        );
    }
    sessions
        .update_one(doc! {"_id":sid}, doc! {"$set":{"user_id":&t.f.user}})
        .await
        .unwrap();
    assert_eq!(
        t.post(IDENTITY, &signed).await.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        read(t.post(IDENTITY, &signed).await, 409).await["error"],
        "proof_used"
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn relay_and_delegated_callers_keep_their_original_kind() {
    let t = Box::pin(Case::new()).await;
    let user = Uuid::parse_str(&t.f.user).unwrap();
    let state = &t.state;
    let delegated = jwt::generate_delegated_access_token(
        &state.jwt_keys,
        &state.config,
        &user,
        "proxy",
        "demo",
        60,
        None,
    )
    .unwrap();
    let relay = jwt::generate_relay_access_token(
        &state.jwt_keys,
        &state.config,
        &user,
        "proxy",
        None,
        &jwt::RelayAgentScope {
            api_key_id: t.f.old.id.clone(),
            api_key_name: "Demo".into(),
            allowed_service_ids: vec![],
            allowed_node_ids: vec![],
            allow_all_services: false,
            allow_all_nodes: false,
        },
    )
    .unwrap();
    for token in [delegated, relay] {
        assert_eq!(
            read(t.post(ACCESS, &token).await, 403).await["error"],
            "person_required"
        );
    }
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn exchanges_track_available_personal_and_organization_connections() {
    use crate::models::{
        org_membership::{self, OrgMembership, OrgRole},
        user_service::{self, UserService},
    };
    use crate::test_utils::{test_membership, test_user_service};
    let t = Box::pin(Case::new()).await;
    let db = &t.f.db;
    let org = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(test_user(&org, user::UserType::Org))
        .await
        .unwrap();
    let members = db.collection::<OrgMembership>(org_membership::COLLECTION_NAME);
    let member = test_membership(&org, &t.f.user, OrgRole::Admin, None);
    members.insert_one(&member).await.unwrap();
    let connections = db.collection::<UserService>(user_service::COLLECTION_NAME);
    let extra = Uuid::new_v4().to_string();
    let team = Uuid::new_v4().to_string();
    connections
        .insert_many([
            test_user_service(&extra, &t.f.user, "extra", "endpoint", None, None),
            test_user_service(&team, &org, "team", "team-endpoint", None, None),
        ])
        .await
        .unwrap();
    let all = vec![t.f.service.clone(), extra.clone(), team.clone()];
    t.grant(all.clone()).await;
    let first = t.create().await;
    let handle = first["binding_id"].as_str().unwrap();
    let mut expected = all.clone();
    expected.sort();
    let mut issued: Vec<String> = serde_json::from_value(first["services"].clone()).unwrap();
    issued.sort();
    assert_eq!(issued, expected);
    connections
        .update_one(
            doc! {"_id":&extra},
            doc! {"$set":{"deleted_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    members.delete_one(doc! {"_id":&member.id}).await.unwrap();
    t.check(
        &read(t.rotate(handle, Some(&t.key)).await, 200).await,
        std::slice::from_ref(&t.f.service),
    );
    connections
        .update_one(
            doc! {"_id":&extra},
            doc! {"$set":{"deleted_at":null,"is_active":false}},
        )
        .await
        .unwrap();
    t.check(
        &read(t.rotate(handle, Some(&t.key)).await, 200).await,
        std::slice::from_ref(&t.f.service),
    );
    connections
        .update_one(
            doc! {"_id":&extra},
            doc! {"$set":{"is_active":true,"node_id":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    t.check(
        &read(t.rotate(handle, Some(&t.key)).await, 200).await,
        std::slice::from_ref(&t.f.service),
    );
    // Both connections now belong to one catalog service. The direct one stays
    // although the other one still names a node that does not exist.
    let mut shared = t.service.clone();
    shared.id = Uuid::new_v4().to_string();
    shared.slug = "shared".to_string();
    db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&shared)
        .await
        .unwrap();
    connections
        .update_many(
            doc! {"_id":{"$in":[&t.f.service, &extra]}},
            doc! {"$set":{"catalog_service_id":&shared.id}},
        )
        .await
        .unwrap();
    let direct = read(t.rotate(handle, Some(&t.key)).await, 200).await;
    t.check(&direct, std::slice::from_ref(&t.f.service));
    let claims = jwt::verify_token(
        &t.state.jwt_keys,
        &t.state.config,
        direct["access_token"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(claims.allow_all_nodes, Some(false));
    assert_eq!(claims.allowed_node_ids, Some(vec![]));
    members.insert_one(&member).await.unwrap();
    connections
        .update_one(doc! {"_id":&extra}, doc! {"$unset":{"node_id":""}})
        .await
        .unwrap();
    let restored = read(t.rotate(handle, Some(&t.key)).await, 200).await;
    let claims = jwt::verify_token(
        &t.state.jwt_keys,
        &t.state.config,
        restored["access_token"].as_str().unwrap(),
    )
    .unwrap();
    let mut ids = claims.allowed_service_ids.unwrap();
    ids.sort();
    assert_eq!(ids, expected);
    assert_eq!(
        claims.resources.unwrap(),
        t.addresses(&[t.service.slug.as_str(), "demo", "extra", "team"])
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_shorter_window_applies_now_and_a_longer_window_starts_at_exchange() {
    let t = Box::pin(Case::new()).await;
    let db = &t.f.db;
    let clients = db.collection::<OauthClient>(oauth_client::COLLECTION_NAME);
    let tokens = db.collection::<refresh_token::RefreshToken>(refresh_token::COLLECTION_NAME);
    let first = t.create().await;
    let raw = first["binding_id"].as_str().unwrap();
    read(t.rotate(raw, Some(&t.key)).await, 200).await;
    let binding = caller::find(db, raw).await.unwrap().unwrap();
    db.collection::<Document>(bindings::COLLECTION_NAME).update_one(doc!{"_id":&binding.id},
        doc!{"$set":{"last_used_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::days(2))}}).await.unwrap();
    t.assert_open(raw, true).await;
    clients
        .update_one(
            doc! {"_id":&t.f.client.id},
            doc! {"$set":{"binding_idle_days":1}},
        )
        .await
        .unwrap();
    t.assert_open(raw, false).await;
    read(t.rotate(raw, Some(&t.key)).await, 400).await;

    // A later increase cannot extend a stored deadline that has passed.
    tokens
        .update_one(
            doc! {"jti":&binding.refresh_token_jti},
            doc! {"$set":{"expires_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    let next = t.create().await;
    let other = next["binding_id"].as_str().unwrap();
    read(t.rotate(other, Some(&t.key)).await, 200).await;
    clients
        .update_one(
            doc! {"_id":&t.f.client.id},
            doc! {"$set":{"binding_idle_days":14}},
        )
        .await
        .unwrap();
    read(t.rotate(raw, Some(&t.key)).await, 400).await;
    t.assert_open(other, true).await;
    read(t.rotate(other, Some(&t.key)).await, 200).await;
    let binding = caller::find(db, other).await.unwrap().unwrap();
    let token = tokens
        .find_one(doc! {"jti":binding.refresh_token_jti})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        token.expires_at - token.created_at,
        chrono::Duration::days(14)
    );
    db.drop().await.unwrap();
}

impl Case {
    async fn save_service(
        &self,
        id: &str,
        scopes: Option<&str>,
    ) -> crate::errors::AppResult<OauthClient> {
        use crate::services::{
            audit_service::required,
            oauth_client_service::{self, AdminSettings, AdminUpdateClient},
        };
        let settings = AdminSettings {
            caller_service_id: Some(id),
            binding_idle_days: None,
            first_party_management: None,
            organization_directory_enabled: None,
            client_key_renewal_enabled: None,
            receiver: None,
            intent: required::intent(None, "admin_oauth_client_updated", None)?,
        };
        oauth_client_service::admin_update_client(
            &self.f.db,
            &self.f.client.id,
            AdminUpdateClient {
                settings: Some(settings),
                allowed_scopes: scopes,
                ..Default::default()
            },
        )
        .await
    }
}

#[tokio::test]
async fn service_changes_end_each_exchanged_binding_and_queue_one_notice() {
    let t = Box::pin(Case::new()).await;
    let db = &t.f.db;
    let mut replacement = test_auto_connected_catalog_service();
    replacement.slug = "replacement".into();
    db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&replacement)
        .await
        .unwrap();
    for id in ["", replacement.id.as_str()] {
        let first = t.create().await;
        let raw = first["binding_id"].as_str().unwrap();
        read(t.rotate(raw, Some(&t.key)).await, 200).await;
        let row = caller::find(db, raw).await.unwrap().unwrap();
        t.save_service(id, None).await.unwrap();
        t.save_service(&t.service.id, None).await.unwrap();
        assert!(caller::find(db, raw).await.unwrap().unwrap().revoked);
        let backing = db
            .collection::<refresh_token::RefreshToken>(refresh_token::COLLECTION_NAME)
            .find_one(doc! {"jti":&row.refresh_token_jti})
            .await
            .unwrap()
            .unwrap();
        assert!(backing.revoked && backing.revoked_at.is_some());
        let notices = db.collection::<Document>(crate::models::security_effect_intent::COLLECTION_NAME)
            .count_documents(doc!{"kind":"cae","binding_id":&row.id,"client_id":&t.f.client.id,"revoke_source":"admin"}).await.unwrap();
        assert_eq!(notices, 1);
        assert_eq!(
            read(t.rotate(raw, Some(&t.key)).await, 400).await["error"],
            "invalid_grant"
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn client_scope_changes_use_the_registered_scope_set() {
    let t = Box::pin(Case::new()).await;
    let first = t.create().await;
    let raw = first["binding_id"].as_str().unwrap();
    let clients =
        t.f.db
            .collection::<OauthClient>(oauth_client::COLLECTION_NAME);
    for omitted in caller::SCOPE.split_whitespace() {
        let partial = caller::SCOPE
            .split_whitespace()
            .filter(|s| *s != omitted)
            .collect::<Vec<_>>()
            .join(" ");
        assert!(matches!(
            t.save_service(&t.service.id, Some(&partial)).await,
            Err(AppError::ValidationError(_))
        ));
        clients
            .update_one(
                doc! {"_id":&t.f.client.id},
                doc! {"$set":{"allowed_scopes":&partial}},
            )
            .await
            .unwrap();
        assert!(matches!(
            t.save_service(&t.service.id, None).await,
            Err(AppError::ValidationError(_))
        ));
        assert_eq!(
            read(t.rotate(raw, Some(&t.key)).await, 403).await["error"],
            "exchange_not_allowed"
        );
        t.save_service(&t.service.id, Some(caller::SCOPE))
            .await
            .unwrap();
    }
    read(t.rotate(raw, Some(&t.key)).await, 200).await;
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_reserved_client_gets_the_standard_client_response() {
    let t = Box::pin(Case::new()).await;
    let mut h = t.headers(None, "POST", CREATE);
    let basic =
        base64::engine::general_purpose::STANDARD.encode("nyxid-workspaces-example:fixture");
    h.insert(
        header::AUTHORIZATION,
        format!("Basic {basic}").parse().unwrap(),
    );
    assert_eq!(
        read(t.send("POST", CREATE, h, json!({})).await, 401).await["error"],
        "invalid_client"
    );
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_proof_is_used_once_and_secret_rotation_keeps_the_binding_and_new_key() {
    let mut t = Box::pin(Case::new()).await;
    let h = t.headers(Some(&t.key), "POST", CREATE);
    let assertion = t.signed_in().await;
    let first = read(
        t.send(
            "POST",
            CREATE,
            h.clone(),
            json!({"subject_token_type":IDENTITY,"subject_token":assertion}),
        )
        .await,
        201,
    )
    .await;
    let raw = first["binding_id"].as_str().unwrap();
    let second = t.signed_in().await;
    assert_eq!(
        read(
            t.send(
                "POST",
                CREATE,
                h,
                json!({"subject_token_type":IDENTITY,"subject_token":second})
            )
            .await,
            400
        )
        .await["error"],
        "invalid_proof"
    );
    let token = first["access_token"].as_str().unwrap();
    let fresh = read(
        t.bearer(token, "/api/v1/api-keys", t.selection()).await,
        200,
    )
    .await;
    let (client, secret) = crate::services::oauth_client_service::rotate_client_secret_for_creator(
        &t.f.db,
        &t.f.client.id,
        &t.f.user,
    )
    .await
    .unwrap();
    assert_eq!(
        read(t.rotate(raw, Some(&t.key)).await, 401).await["error"],
        "invalid_client"
    );
    t.f.secret = secret;
    t.f.client = client;
    read(t.rotate(raw, Some(&t.key)).await, 200).await;
    assert!(
        key_service::validate_api_key(&t.f.db, fresh["full_key"].as_str().unwrap())
            .await
            .is_ok()
    );
    assert_eq!(t.counts().await, (1, 2));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn twenty_people_can_start_access_for_the_same_client_together() {
    let t = Box::pin(Case::new()).await;
    let db = &t.f.db;
    let mut people = Vec::new();
    for _ in 0..20 {
        let id = Uuid::new_v4();
        let user = id.to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user, user::UserType::Person))
            .await
            .unwrap();
        consent_service::grant_consent_with_services(
            db,
            &user,
            &t.f.client.id,
            caller::SCOPE,
            Some(vec![]),
        )
        .await
        .unwrap();
        let session = token_service::create_session(db, &user, None, None)
            .await
            .unwrap();
        let claims = jwt::RbacClaimData {
            roles: None,
            groups: None,
            permissions: None,
            sid: Some(session.session_id),
        };
        people.push(
            jwt::generate_access_token(
                &t.state.jwt_keys,
                &t.state.config,
                &id,
                caller::SCOPE,
                Some(&claims),
                None,
                None,
                None,
                None,
            )
            .unwrap(),
        );
    }
    let responses =
        futures::future::join_all(people.iter().map(|token| t.post(ACCESS, token))).await;
    let mut handles = std::collections::HashSet::new();
    for response in responses {
        let value = read(response, 201).await;
        assert!(handles.insert(value["binding_id"].as_str().unwrap().to_owned()));
    }
    assert_eq!(handles.len(), 20);
    assert_eq!(t.counts().await.0, 20);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn caller_handles_use_the_proof_bound_return_route_with_or_without_a_hint() {
    let t = Box::pin(Case::new()).await;
    let first = t.create().await;
    let raw = first["binding_id"].as_str().unwrap();
    let path = "/oauth/revoke";
    for data in [
        json!({"token":raw}),
        json!({"token":raw,"token_type_hint":oauth_broker_service::BROKER_SUBJECT_TOKEN_TYPE}),
    ] {
        let result = read(
            t.send("POST", path, t.headers(None, "POST", path), data)
                .await,
            400,
        )
        .await;
        assert_eq!(result, json!({"error":"unsupported_token_type"}));
    }
    read(t.rotate(raw, Some(&t.key)).await, 200).await;
    let path = format!("{CREATE}/{raw}");
    let closed = t
        .send(
            "DELETE",
            &path,
            t.headers(Some(&t.key), "DELETE", &path),
            Value::Null,
        )
        .await;
    assert_eq!(closed.status(), StatusCode::NO_CONTENT);
    t.assert_open(raw, false).await;
    t.f.db.drop().await.unwrap();
}
