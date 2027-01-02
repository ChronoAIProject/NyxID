//! REST/MCP credential parity on real HTTP requests and node protocol frames.
use super::*;
use crate::services::node_ws_manager::{NodeOutboundMessage, NodeProxyResponse};

async fn legacy_fixture() -> Fixture {
    let f = Box::pin(Fixture::new()).await;
    f.state
        .db
        .collection::<UserService>(crate::models::user_service::COLLECTION_NAME)
        .delete_one(doc! {"_id": &f.service})
        .await
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.key_id},
            doc! {"$set": {"allow_all_services": true}},
        )
        .await
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>("service_endpoints")
        .update_one(
            doc! {"service_id": &f.catalog},
            doc! {"$set": {"request_body_schema": {"type": "object"}}},
        )
        .await
        .unwrap();
    f
}

/// `fallback` mirrors production: only sessions minted from unrestricted
/// first-party access tokens may authenticate without a live bearer, so
/// owner sessions pass `true` and service-account sessions pass `false`.
async fn session_headers(
    f: &Fixture,
    actor: &str,
    service_id: &str,
    fallback: bool,
    mut headers: HeaderMap,
) -> HeaderMap {
    let sid = f
        .state
        .mcp_sessions
        .create_with_proxy_access(actor, true, fallback)
        .await
        .unwrap()
        .unwrap();
    f.state
        .mcp_sessions
        .activate_services(&sid, &[service_id.to_owned()])
        .await
        .unwrap();
    headers.insert("mcp-session-id", sid.parse().unwrap());
    headers
}

fn bearer(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    headers
}

async fn service_account(f: &Fixture, owner: &str) -> (String, HeaderMap) {
    use crate::services::service_account_service as accounts;
    let (sa, secret) = accounts::create_service_account(
        &f.state.db,
        "Parity caller",
        None,
        "proxy",
        &[],
        None,
        owner,
    )
    .await
    .unwrap();
    let token = accounts::authenticate_client_credentials(
        &f.state.db,
        &f.state.config,
        &f.state.jwt_keys,
        &sa.client_id,
        &secret,
        Some("proxy"),
    )
    .await
    .unwrap()
    .access_token;
    let headers = session_headers(f, &sa.id, &f.catalog, false, bearer(&token)).await;
    (sa.id, headers)
}

pub(super) async fn node_responder(f: &Fixture, calls: usize) -> tokio::task::JoinHandle<()> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    register_test_node_connection(&f.state, &f.node, tx).await;
    let captured = f.headers.clone();
    let paths = f.paths.clone();
    let manager = f.state.node_ws_manager.clone();
    let node = f.node.clone();
    tokio::spawn(async move {
        for _ in 0..calls {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let NodeOutboundMessage::Text(text) = frame else {
                panic!("expected proxy frame")
            };
            let value: Value = serde_json::from_str(&text).unwrap();
            let headers = crate::services::identity_service::node_headers(&value);
            captured.lock().unwrap().push(headers);
            let mut path = value["path"].as_str().unwrap().to_string();
            if let Some(query) = value["query"].as_str().filter(|value| !value.is_empty()) {
                path.push('?');
                path.push_str(query);
            }
            paths.lock().unwrap().push(path);
            manager.deliver_proxy_response(
                &node,
                NodeProxyResponse {
                    request_id: value["request_id"].as_str().unwrap().into(),
                    status: 200,
                    headers: vec![],
                    body: br#"{"ok":true}"#.to_vec(),
                },
            );
        }
    })
}

async fn bind_node(f: &Fixture, actor: &str) {
    f.state
        .db
        .collection::<bson::Document>("node_service_bindings")
        .insert_one(doc! {
            "_id": uuid::Uuid::new_v4().to_string(), "user_id": actor,
            "node_id": &f.node, "service_id": &f.catalog, "is_active": true,
            "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
        })
        .await
        .unwrap();
}

pub(super) const AUDIENCE: &str = "urn:example:login";

impl Fixture {
    pub(super) async fn app_headers(&self) -> (String, HeaderMap) {
        use crate::services::{consent_service, oauth_client_service};
        let scope = "openid proxy";
        let (client, _) = oauth_client_service::create_client(
            &self.state.db,
            "Test app",
            &[],
            "public",
            &self.owner,
            "",
            scope,
            crate::models::oauth_client::ScopeProvenance::Explicit,
            false,
            None,
            None,
            &[],
        )
        .await
        .unwrap();
        let consent = consent_service::grant_consent_with_services(
            &self.state.db,
            &self.owner,
            &client.id,
            scope,
            None,
        )
        .await
        .unwrap();
        let reference = consent_service::protected_reference(&consent).unwrap();
        let token = jwt::generate_oauth_access_token_with_consent(
            &self.state.jwt_keys,
            &self.state.config,
            &uuid::Uuid::parse_str(&self.owner).unwrap(),
            scope,
            None,
            None,
            None,
            None,
            None,
            &client.id,
            Some(&reference),
        )
        .unwrap();
        (client.id, bearer(&token))
    }

    pub(super) async fn signed_identity(&self, principal: bool, client: bool) {
        self.state
            .db
            .collection::<UserService>("user_services")
            .update_one(
                doc! {"_id": &self.service},
                doc! {"$set": {"identity_propagation_mode": "jwt", "identity_jwt_audience": AUDIENCE,
                "identity_include_principal": true, "identity_include_client": true}},
            )
            .await
            .unwrap();
        self.state
            .db
            .collection::<DownstreamService>("downstream_services")
            .update_one(
                doc! {"_id": &self.catalog},
                doc! {"$set": {"identity_include_principal": principal, "identity_include_client": client}},
            )
            .await
            .unwrap();
    }

    pub(super) fn assert_legacy_identity(&self, sent: &HeaderMap, claims: &Value, person: bool) {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let caller = if person {
            r#","principal_kind":"person""#
        } else {
            ""
        };
        let expected = format!(
            r#"{{"sub":"{}","iss":"{}","aud":"{AUDIENCE}","exp":{},"iat":{},"jti":{},"nyx_service_id":"{}","roles":[],"groups":[],"permissions":[]{caller}}}"#,
            self.owner,
            self.state.config.jwt_issuer,
            claims["exp"],
            claims["iat"],
            claims["jti"],
            self.catalog,
        );
        let payload = sent["x-nyxid-identity-token"]
            .to_str()
            .unwrap()
            .split('.')
            .nth(1)
            .unwrap();
        assert!(
            payload == URL_SAFE_NO_PAD.encode(expected),
            "signed payload changed"
        );
    }
}

async fn check_app_identity(mcp: bool) {
    let f = Box::pin(Fixture::new()).await;
    let (client, mut headers) = f.app_headers().await;
    if mcp {
        headers = session_headers(&f, &f.owner, &f.service, false, headers).await;
    }
    for (principal, include_client) in [(false, false), (false, true), (true, true), (true, false)]
    {
        f.signed_identity(principal, include_client).await;
        Box::pin(f.call(mcp, false, &headers)).await;
        let sent = f.headers.lock().unwrap().pop().unwrap();
        let claims =
            crate::services::identity_service::verified_assertion(&f.state, &sent, AUDIENCE);
        assert_eq!(claims["sub"], f.owner);
        if principal && include_client {
            assert_eq!(claims["principal_kind"], "person");
            assert_eq!(claims["client_id"], client);
        } else {
            f.assert_legacy_identity(&sent, &claims, principal);
        }
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn rest_identity_names_the_app_only_with_both_settings() {
    check_app_identity(false).await;
}

#[tokio::test]
async fn mcp_identity_names_the_app_only_with_both_settings() {
    check_app_identity(true).await;
}

#[tokio::test]
async fn rest_and_mcp_keep_app_identity_separate_from_owner_session() {
    use crate::models::oauth_client;
    use crate::services::{
        identity_service, oauth_broker_service::caller, oauth_client_service,
        security_readiness_service, token_service,
    };

    let f = Box::pin(Fixture::new()).await;
    let db = &f.state.db;
    security_readiness_service::ready_test_replica(db).await;
    let (mut receiver, _) = oauth_client_service::create_client(
        db,
        "Receiving app",
        &[],
        "confidential",
        &f.owner,
        "",
        caller::SCOPE,
        oauth_client::ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    receiver.client_key_renewal_enabled = true;
    receiver.caller_service_id = Some(f.catalog.clone());
    db.collection::<oauth_client::OauthClient>(oauth_client::COLLECTION_NAME)
        .replace_one(doc! {"_id": &receiver.id}, &receiver)
        .await
        .unwrap();
    caller::enabled(db, &receiver).await.unwrap();

    let (client, app) = f.app_headers().await;
    let login = token_service::create_session_and_issue_tokens(
        db,
        &f.state.config,
        &f.state.jwt_keys,
        &f.owner,
        None,
        None,
    )
    .await
    .unwrap();

    for (headers, through_app) in [(bearer(&login.access_token), false), (app, true)] {
        let headers = session_headers(&f, &f.owner, &f.service, false, headers).await;
        for (principal, include_client) in [(true, true), (true, false), (false, false)] {
            f.signed_identity(principal, include_client).await;
            for mcp in [false, true] {
                Box::pin(f.call(mcp, false, &headers)).await;
                let sent = f.headers.lock().unwrap().pop().unwrap();
                let claims = identity_service::verified_assertion(&f.state, &sent, AUDIENCE);
                if !principal || (through_app && !include_client) {
                    f.assert_legacy_identity(&sent, &claims, principal);
                    continue;
                }
                assert_eq!(claims["principal_kind"], "person");
                assert!(claims.get("owner_turn").is_none());
                if through_app {
                    assert_eq!(claims["client_id"], client);
                    assert!(claims.get("owner_session").is_none());
                } else {
                    assert_eq!(claims["owner_session"].as_str().unwrap().len(), 64);
                    assert!(claims.get("client_id").is_none());
                }
            }
        }
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn login_child_assertions_keep_parent_and_legacy_claim_bytes() {
    use crate::models::api_key_credential::{
        ApiKeyCredential, ApiKeyCredentialKind, COLLECTION_NAME,
    };
    use crate::services::identity_service::verified_assertion;
    let f = Box::pin(Fixture::new()).await;
    let secret = crate::services::api_key_credential_service::generate_secret();
    let child = ApiKeyCredential {
        id: uuid::Uuid::new_v4().to_string(),
        api_key_id: f.key_id.clone(),
        user_id: f.owner.clone(),
        secret_hash: crate::crypto::token::hash_token(&secret),
        secret_prefix: secret[..16].into(),
        kind: ApiKeyCredentialKind::AgentKeyLogin,
        label: "login".into(),
        login_request_id: uuid::Uuid::new_v4().to_string(),
        is_active: true,
        revoked_at: None,
        revoked_reason: None,
        expires_at: Some(chrono::Utc::now() + chrono::Duration::minutes(5)),
        last_used_at: None,
        created_at: chrono::Utc::now(),
    };
    let db = &f.state.db;
    db.collection::<ApiKeyCredential>(COLLECTION_NAME)
        .insert_one(&child)
        .await
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", secret.as_str().parse().unwrap());
    headers.insert("x-nyxid-identity-token", "spoof".parse().unwrap());
    for enabled in [false, true, false] {
        f.signed_identity(enabled, true).await;
        for mcp in [false, true] {
            Box::pin(f.call(mcp, false, &headers)).await;
            let sent = f.headers.lock().unwrap().pop().unwrap();
            let claims = verified_assertion(&f.state, &sent, AUDIENCE);
            assert_eq!(claims["sub"], f.owner);
            if enabled {
                assert_eq!(claims["principal_kind"], "agent");
                assert_eq!(claims["api_key_id"], f.key_id);
                assert_eq!(claims["owner_sub"], f.owner);
                assert!(!claims.to_string().contains(&child.id));
            } else {
                f.assert_legacy_identity(&sent, &claims, false);
            }
        }
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn mcp_proxy_caller_bearer_matches_rest_for_each_auth_type_direct_and_node() {
    let f = Box::pin(legacy_fixture()).await;
    let subject = uuid::Uuid::parse_str(&f.owner).unwrap();
    let access = jwt::generate_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &subject,
        "proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let delegated = jwt::generate_delegated_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &subject,
        "proxy",
        "downstream",
        300,
        None,
    )
    .unwrap();
    let relay = jwt::generate_relay_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &subject,
        "proxy",
        None,
        &jwt::RelayAgentScope {
            api_key_id: f.key_id.clone(),
            api_key_name: "parity".into(),
            allowed_service_ids: vec![],
            allowed_node_ids: vec![f.node.clone()],
            allow_all_services: true,
            allow_all_nodes: false,
        },
    )
    .unwrap();
    f.state
        .db
        .collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.catalog},
            doc! {"$set": {"forward_access_token": true}},
        )
        .await
        .unwrap();
    crate::services::caller_token_approval::bootstrap(
        &f.state.db,
        f.state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    let (sa_id, sa_headers) = Box::pin(service_account(&f, &f.owner)).await;
    // Cookie and MCP sessions authenticate the same person without a bearer.
    let raw_session = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    f.state
        .db
        .collection::<crate::models::session::Session>("sessions")
        .insert_one(crate::models::session::Session {
            purpose: Some(crate::models::session::SessionPurpose::Authenticated),
            mfa_method: None,
            mfa_assured: Some(false),
            mfa_exemption: None,
            federation: None,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: f.owner.clone(),
            token_hash: crate::crypto::token::hash_token(&raw_session),
            ip_address: None,
            user_agent: None,
            revoked: false,
            expires_at: now + chrono::Duration::hours(1),
            created_at: now,
            last_active_at: now,
        })
        .await
        .unwrap();
    let mut cookie = HeaderMap::new();
    cookie.insert(
        "cookie",
        format!("nyx_session={raw_session}").parse().unwrap(),
    );
    let mut key_bearer = f.key_headers();
    key_bearer.extend(bearer(&f.key));
    let mut callers = Vec::new();
    for (name, headers) in [
        ("api-key", f.key_headers()),
        ("api-key-bearer", key_bearer),
        ("access", bearer(&access)),
        ("delegated", bearer(&delegated)),
        ("relay", bearer(&relay)),
        ("session", cookie),
    ] {
        callers.push((
            name,
            session_headers(&f, &f.owner, &f.catalog, true, headers).await,
        ));
    }
    callers.push(("service-account", sa_headers));
    for (_, headers) in &mut callers {
        headers.append("x-nyxid-identity-token", "spoof".parse().unwrap());
        headers.append(
            "X-NyxID-Identity-Token"
                .parse::<axum::http::HeaderName>()
                .unwrap(),
            "second".parse().unwrap(),
        );
        headers.insert("x-nyxid-agent-id", "spoof".parse().unwrap());
    }
    let mut assertions = std::collections::HashSet::new();
    for node in [false, true] {
        let responder = if node {
            bind_node(&f, &f.owner).await;
            bind_node(&f, &sa_id).await;
            // The service account cannot send its bearer through the person's node.
            Some(node_responder(&f, callers.len() * 6 - 3).await)
        } else {
            None
        };
        for enabled in [true, false] {
            f.state
                .db
                .collection::<bson::Document>("downstream_services")
                .update_one(
                    doc! {"_id": &f.catalog},
                    doc! {"$set": {"forward_access_token": enabled,
                    "identity_propagation_mode": "jwt",
                    "identity_jwt_audience": "urn:example:parity",
                    "identity_include_principal": enabled, "identity_include_client": true}},
                )
                .await
                .unwrap();
            for (name, headers) in &callers {
                let expected = headers.get("authorization").filter(|_| enabled);
                for (mcp, universal) in [(false, false), (true, false), (true, true)] {
                    if node && enabled && *name == "service-account" {
                        let response = Box::pin(f.call_service_response(
                            "chrono-sandbox",
                            mcp,
                            universal,
                            headers,
                            json!({"body": {}}),
                        ))
                        .await;
                        if mcp {
                            assert_eq!(response.status(), StatusCode::OK);
                            let body: Value = serde_json::from_slice(
                                &to_bytes(response.into_body(), 32768).await.unwrap(),
                            )
                            .unwrap();
                            assert_eq!(body["result"]["isError"], true);
                            assert!(
                                body["result"]["content"][0]["text"]
                                    .as_str()
                                    .unwrap()
                                    .contains(
                                        "This destination cannot receive the caller's access token"
                                    )
                            );
                        } else {
                            assert_eq!(response.status(), StatusCode::FORBIDDEN);
                        }
                        assert!(f.headers.lock().unwrap().is_empty());
                        continue;
                    }
                    Box::pin(f.call_service(
                        "chrono-sandbox",
                        mcp,
                        universal,
                        headers,
                        json!({"body": {}}),
                    ))
                    .await;
                    let sent = f.headers.lock().unwrap().pop().unwrap();
                    assert!(!sent.contains_key("x-nyxid-agent-id"));
                    if node && *name == "service-account" {
                        // A different subject's node is outside the assertion binding.
                        assert!(!sent.contains_key("x-nyxid-identity-token"));
                    } else {
                        let claims = crate::services::identity_service::verified_assertion(
                            &f.state,
                            &sent,
                            "urn:example:parity",
                        );
                        assert!(assertions.insert(claims["jti"].as_str().unwrap().to_owned()));
                        assert_eq!(claims["nyx_service_id"], f.catalog);
                        let sa = *name == "service-account";
                        assert_eq!(
                            claims["sub"],
                            if sa { sa_id.as_str() } else { f.owner.as_str() }
                        );
                        let key = matches!(*name, "api-key" | "api-key-bearer" | "relay");
                        let kind = match *name {
                            "session" | "access" => "person",
                            "service-account" => "service_account",
                            _ => "agent",
                        };
                        assert_eq!(
                            claims.get("principal_kind"),
                            enabled.then(|| json!(kind)).as_ref(),
                            "{name}, node={node}, mcp={mcp}"
                        );
                        assert_eq!(
                            claims.get("api_key_id"),
                            (enabled && key).then(|| json!(f.key_id)).as_ref()
                        );
                        assert_eq!(
                            claims.get("owner_sub"),
                            (enabled && key).then(|| json!(f.owner)).as_ref()
                        );
                        assert!(claims.get("client_id").is_none(), "{name}");
                        assert!(claims.get("agent_id").is_none());
                        assert!(claims.get("org_id").is_none());
                    }
                    // Never print credential values, even on assertion failure.
                    assert!(
                        sent.get("authorization") == expected,
                        "Authorization parity: {name}, node={node}, flag={enabled}, mcp={mcp}"
                    );
                }
            }
        }
        if let Some(responder) = responder {
            responder.await.unwrap();
        }
    }
    f.state.db.drop().await.unwrap();
}

async fn provider_requirement(f: &Fixture, owner: &str, method: &str, key: &str) -> String {
    let provider = uuid::Uuid::new_v4().to_string();
    f.state
        .db
        .collection::<bson::Document>("provider_configs")
        .insert_one(doc! {
            "_id": &provider, "slug": format!("parity-{method}"), "name": "Parity provider",
            "provider_type": "api_key", "is_active": true, "created_by": &f.owner,
            "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
        })
        .await
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>("service_provider_requirements")
        .insert_one(doc! {
            "_id": uuid::Uuid::new_v4().to_string(), "service_id": &f.catalog,
            "provider_config_id": &provider, "required": true,
            "injection_method": method, "injection_key": key,
            "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
        })
        .await
        .unwrap();
    let credential = uuid::Uuid::new_v4().to_string();
    crate::services::user_token_service::store_api_key(
        &f.state.db,
        &f.state.encryption_keys,
        owner,
        &provider,
        &credential,
        None,
        None,
    )
    .await
    .unwrap();
    credential
}

#[tokio::test]
async fn catalog_headers_follow_the_resolved_connection_destination_for_rest_and_mcp() {
    let f = Box::pin(Fixture::new()).await;
    let db = &f.state.db;
    let endpoints = db.collection::<UserEndpoint>(crate::models::user_endpoint::COLLECTION_NAME);
    let endpoint = endpoints
        .find_one(doc! {"user_id": &f.owner})
        .await
        .unwrap()
        .unwrap();
    let services = db.collection::<UserService>(crate::models::user_service::COLLECTION_NAME);
    db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.catalog},
            doc! {"$set": {"identity_include_principal":true, "default_request_headers": [
                {"name": "X-Catalog", "value": "version"}
            ]}},
        )
        .await
        .unwrap();
    services
        .update_one(
            doc! {"_id": &f.service},
            doc! {"$set": {"identity_propagation_mode":"jwt", "identity_jwt_audience":"urn:example:override",
                "default_request_headers": [
                {"name": "X-Connection", "value": "instance"}
            ]}},
        )
        .await
        .unwrap();

    for via_node in [false, true] {
        let responder = if via_node {
            services
                .update_one(
                    doc! {"_id": &f.service},
                    doc! {"$set": {"node_id": &f.node}},
                )
                .await
                .unwrap();
            Some(node_responder(&f, 6).await)
        } else {
            None
        };
        for (url, catalog_destination) in [
            (endpoint.url.clone(), true),
            (format!("{}/instance", endpoint.url), false),
        ] {
            endpoints
                .update_one(doc! {"_id": &endpoint.id}, doc! {"$set": {"url": url}})
                .await
                .unwrap();
            for (mcp, universal) in [(false, false), (true, false), (true, true)] {
                Box::pin(f.call(mcp, universal, &f.key_headers())).await;
                let headers = f.headers.lock().unwrap().pop().unwrap();
                let claims = crate::services::identity_service::verified_assertion(
                    &f.state,
                    &headers,
                    "urn:example:override",
                );
                assert_eq!(
                    claims.get("api_key_id"),
                    catalog_destination.then(|| json!(f.key_id)).as_ref()
                );
                assert_eq!(headers.contains_key("x-catalog"), catalog_destination);
                assert_eq!(headers.get("x-connection").unwrap(), "instance");
            }
        }
        if let Some(responder) = responder {
            responder.await.unwrap();
        }
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn mcp_proxy_node_provider_path_query_and_headers_match_rest() {
    let f = Box::pin(legacy_fixture()).await;
    let path = Box::pin(provider_requirement(&f, &f.owner, "path", "prefix-")).await;
    let query = Box::pin(provider_requirement(&f, &f.owner, "query", "api_key")).await;
    let header = Box::pin(provider_requirement(
        &f,
        &f.owner,
        "header",
        "X-Provider-Key",
    ))
    .await;
    let bearer = Box::pin(provider_requirement(
        &f,
        &f.owner,
        "bearer",
        "Authorization",
    ))
    .await;
    f.state
        .db
        .collection::<bson::Document>("downstream_services")
        .update_one(
            doc! {"_id": &f.catalog},
            doc! {"$set": {"default_request_headers": [
                {"name": "X-Provider-Key", "value": "overridden-default", "overridable": false},
            ]}},
        )
        .await
        .unwrap();
    bind_node(&f, &f.owner).await;
    let responder = node_responder(&f, 3).await;
    let expected_path = format!("/prefix-{path}/execute?api_key={query}");
    let expected_bearer = format!("Bearer {bearer}");
    let mut rest = None;
    for (mcp, universal) in [(false, false), (true, false), (true, true)] {
        Box::pin(f.call_service(
            "chrono-sandbox",
            mcp,
            universal,
            &f.key_headers(),
            json!({"body": {}}),
        ))
        .await;
        let mut sent = f.headers.lock().unwrap().pop().unwrap();
        let sent_path = f.paths.lock().unwrap().pop().unwrap();
        assert!(
            sent_path == expected_path,
            "delegated path/query substitution"
        );
        assert!(
            sent.get("x-provider-key").unwrap() == header.as_str(),
            "delegated header"
        );
        assert!(
            sent.get("authorization").unwrap() == expected_bearer.as_str(),
            "delegated bearer"
        );
        // REST creates its own ingress correlation ID; it is not credential state.
        sent.remove("x-request-id");
        // Only MCP reads provider usage for this request-priced fixture.
        let encoding = sent.remove("accept-encoding");
        assert_eq!(
            encoding.as_ref().map(|v| v.as_bytes()),
            mcp.then_some(b"identity".as_slice())
        );
        if let Some((path, headers)) = &rest {
            assert!(
                &sent_path == path && &sent == headers,
                "complete REST/MCP node parity"
            );
        } else {
            rest = Some((sent_path, sent));
        }
    }
    responder.await.unwrap();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn mcp_proxy_session_fallback_never_replays_an_invalid_bearer() {
    let f = Box::pin(legacy_fixture()).await;
    let invalid = uuid::Uuid::new_v4().to_string();
    let headers = session_headers(&f, &f.owner, &f.catalog, true, bearer(&invalid)).await;
    let auth = authenticate_mcp(&f.state, &headers, true)
        .await
        .ok()
        .unwrap();
    assert_eq!(auth.auth_method, AuthMethod::Session);
    assert!(mcp_exec_context(&auth).caller_token.is_none());
    let mut valid = f.key_headers();
    valid.extend(bearer(&f.key));
    let auth = authenticate_mcp(&f.state, &valid, false)
        .await
        .ok()
        .unwrap();
    assert!(
        !format!("{auth:?}").contains(&f.key),
        "MCP Debug must redact bearer material"
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn mcp_proxy_legacy_provider_effective_owner_matches_rest() {
    let f = Box::pin(legacy_fixture()).await;
    let (sa_id, headers) = Box::pin(service_account(&f, &f.owner)).await;
    // A decoy credential on the SA catches accidental lookup by subject.
    Box::pin(provider_requirement(&f, &sa_id, "header", "X-Provider-Key")).await;
    let requirement = f
        .state
        .db
        .collection::<bson::Document>("service_provider_requirements")
        .find_one(doc! {"service_id": &f.catalog})
        .await
        .unwrap()
        .unwrap();
    let org = uuid::Uuid::new_v4().to_string();
    crate::test_utils::set_test_approval_preference(&f.state.db, &org, false).await;
    f.state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&org, UserType::Org))
        .await
        .unwrap();
    let personal_credential = uuid::Uuid::new_v4().to_string();
    let org_credential = uuid::Uuid::new_v4().to_string();
    for (owner, credential) in [(&f.owner, &personal_credential), (&org, &org_credential)] {
        crate::services::user_token_service::store_api_key(
            &f.state.db,
            &f.state.encryption_keys,
            owner,
            requirement.get_str("provider_config_id").unwrap(),
            credential,
            None,
            None,
        )
        .await
        .unwrap();
    }
    f.state
        .db
        .collection::<bson::Document>("downstream_services")
        .update_one(
            doc! {"_id": &f.catalog},
            doc! {"$set": {"inject_delegation_token": true, "delegation_token_scope": "proxy"}},
        )
        .await
        .unwrap();
    for (owner, expected) in [
        (Some(f.owner.as_str()), &personal_credential),
        (Some(org.as_str()), &org_credential),
        (None, &personal_credential), // pre-owner rows fall back to created_by
    ] {
        f.state
            .db
            .collection::<bson::Document>("service_accounts")
            .update_one(
                doc! {"_id": &sa_id},
                doc! {"$set": {"owner_user_id": owner}},
            )
            .await
            .unwrap();
        for (mcp, universal) in [(false, false), (true, false), (true, true)] {
            Box::pin(f.call_service(
                "chrono-sandbox",
                mcp,
                universal,
                &headers,
                json!({"body": {}}),
            ))
            .await;
            let sent = f.headers.lock().unwrap().pop().unwrap();
            assert!(
                sent.get("x-provider-key").unwrap() == expected.as_str(),
                "effective-owner credential selection, mcp={mcp}"
            );
            let claims = jwt::verify_token(
                &f.state.jwt_keys,
                &f.state.config,
                sent.get("x-nyxid-delegation-token")
                    .unwrap()
                    .to_str()
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(
                claims.sub, sa_id,
                "the credential owner never replaces the actor"
            );
        }
    }
    // Ordinary callers keep their personal provider connection.
    for mcp in [false, true] {
        Box::pin(f.call_service(
            "chrono-sandbox",
            mcp,
            false,
            &f.key_headers(),
            json!({"body": {}}),
        ))
        .await;
        let sent = f.headers.lock().unwrap().pop().unwrap();
        assert!(sent.get("x-provider-key").unwrap() == personal_credential.as_str());
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn missing_provider_connection_keeps_rest_contract_and_node_fallback() {
    let f = Box::pin(legacy_fixture()).await;
    Box::pin(provider_requirement(
        &f,
        &f.owner,
        "header",
        "X-Provider-Key",
    ))
    .await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::user_provider_token::COLLECTION_NAME)
        .delete_one(doc! {"user_id": &f.owner})
        .await
        .unwrap();
    let response = Box::pin(f.call_service_response(
        "chrono-sandbox",
        false,
        false,
        &f.key_headers(),
        json!({}),
    ))
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["error"], "bad_request");
    assert_eq!(body["error_code"], 1000);
    assert_eq!(
        body["message"],
        "Provider 'Parity provider' is not connected. Connect it before trying again."
    );
    assert!(f.headers.lock().unwrap().is_empty());

    bind_node(&f, &f.owner).await;
    let responder = node_responder(&f, 2).await;
    for mcp in [false, true] {
        Box::pin(f.call_service(
            "chrono-sandbox",
            mcp,
            mcp,
            &f.key_headers(),
            json!({"body":{}}),
        ))
        .await;
        assert!(
            !f.headers
                .lock()
                .unwrap()
                .pop()
                .unwrap()
                .contains_key("x-provider-key")
        );
    }
    responder.await.unwrap();
    f.state.db.drop().await.unwrap();
}
