// Included in oauth::tests to exercise the real initial/incremental OAuth handlers.
struct MachineConsentFixture {
    state: AppState,
    user: String,
    client: String,
    node: String,
    params: AuthorizeQuery,
}
impl MachineConsentFixture {
    async fn new() -> Self {
        let db = crate::test_utils::connect_transaction_test_database("machine_oauth").await;
        crate::services::machine_external_grant_service::create_indexes(&db)
            .await
            .unwrap();
        db.collection::<Consent>(crate::models::consent::COLLECTION_NAME)
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! {"user_id":1,"client_id":1})
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .unique(true)
                            .build(),
                    )
                    .build(),
            )
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let user = Uuid::new_v4().to_string();
        let client = Uuid::new_v4().to_string();
        let node = Uuid::new_v4().to_string();
        insert_person_user(&db, &user).await;
        insert_public_client(&db, &client, "openid proxy machine offline_access").await;
        let profile = nyxid_machine::MachineProfile {
            version: nyxid_machine::PROTOCOL_VERSION,
            runtime_id: Uuid::new_v4().to_string(),
            shell: true,
            files: true,
            roots: vec!["/workspace".into()],
            ..Default::default()
        };
        db.collection::<mongodb::bson::Document>("nodes").insert_one(doc! {
            "_id": &node, "user_id": &user, "name": "Machine test", "status": "online",
            "auth_token_hash":"test-only", "is_active":true,
            "machine": mongodb::bson::to_bson(&profile).unwrap(),
            "created_at":mongodb::bson::DateTime::now(), "updated_at":mongodb::bson::DateTime::now(),
        }).await.unwrap();
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(b"machine-test-verifier"));
        let params = serde_json::from_value(serde_json::json!({
            "response_type":"code","client_id":client,"redirect_uri":"https://app.example/callback",
            "scope":"openid proxy machine offline_access", "code_challenge":challenge,
            "code_challenge_method":"S256","prompt":"consent"
        }))
        .unwrap();
        Self {
            state,
            user,
            client,
            node,
            params,
        }
    }
    fn selection(&self) -> crate::services::machine_external_grant_service::GrantSelection {
        serde_json::from_value(serde_json::json!({"separation":"shared_legacy","legacy_warning_acknowledged":true,"assignments":{self.node.clone():{
            "capabilities":{"shell":true,"files":true},"file_roots":["/workspace"],"service_ids":[]
        }}}))
        .unwrap()
    }
    async fn prepare(&self) -> String {
        self.prepare_params(&self.params).await
    }
    async fn prepare_params(&self, params: &AuthorizeQuery) -> String {
        // Match the production review URL's signed revocation generation.
        let mut params = params.clone();
        params.consent_request_fence = Some(
            consent_service::consent_request_fence(&self.state.db, &self.user, &self.client)
                .await
                .unwrap(),
        );
        let signed = sign_consent_request(
            &self.state,
            &self.user,
            &params,
            params.scope.as_deref().unwrap(),
        )
        .unwrap();
        prepare_machine_consent(
            State(self.state.clone()),
            crate::test_utils::test_auth_user(&self.user),
            Json(PrepareMachineConsentRequest {
                consent_request: signed,
                selection: self.selection(),
            }),
        )
        .await
        .unwrap()
        .0
        .token
    }
    async fn unselected(&self, params: &AuthorizeQuery) -> String {
        let mut params = params.clone();
        params.consent_request_fence = Some(
            consent_service::consent_request_fence(&self.state.db, &self.user, &self.client)
                .await
                .unwrap(),
        );
        sign_consent_request(
            &self.state,
            &self.user,
            &params,
            params.scope.as_deref().unwrap(),
        )
        .unwrap()
    }
    async fn token_response(&self, code: &str) -> TokenResponse {
        token_inner(None,&self.state, &TelemetryContext::default(), &HeaderMap::new(),
            serde_json::from_value(serde_json::json!({
                "grant_type": "authorization_code", "code": code, "client_id": self.client,
                "redirect_uri": "https://app.example/callback", "code_verifier": "machine-test-verifier"
            })).unwrap(),
        ).await.unwrap().0
    }
    async fn decide(&self, token: &str) -> AppResult<Response> {
        let form = serde_json::from_value(serde_json::json!({
            "response_type":"code","client_id":"forged-client","redirect_uri":"https://evil.invalid",
            "scope":"proxy", "decision":"allow","consent_request":token,
            "allow_all_services":false,"allowed_service_ids":[]
        })).unwrap();
        authorize_decision(
            State(self.state.clone()),
            OptionalAuthUser(Some(crate::test_utils::test_auth_user(&self.user))),
            TelemetryContext::default(),
            Form(form),
        )
        .await
    }
    async fn code(&self, token: &str) -> String {
        let response = self.decide(token).await.unwrap();
        let url = url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        assert_eq!(url.host_str(), Some("app.example"));
        url.query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned()
    }
    async fn exchange(&self, code: &str) -> oauth_service::ExchangedTokens {
        oauth_service::exchange_authorization_code(
            &self.state.db,
            &self.state.config,
            &self.state.jwt_keys,
            oauth_service::CodeBrokerRequirements::known(false, false),
            std::future::pending(),
            code,
            &self.client,
            "https://app.example/callback",
            Some("machine-test-verifier"),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn machine_oauth_management_status_follows_signed_client_journey() {
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::Request,
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn request(
        app: &Router,
        auth: &str,
        method: &str,
        uri: &str,
        content_type: &str,
        body: String,
    ) -> Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                        [127, 0, 0, 1],
                        0,
                    ))))
                    .header(header::AUTHORIZATION, format!("Bearer {auth}"))
                    .header(header::CONTENT_TYPE, content_type)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn read(app: &Router, token: &str, path: &str) -> Value {
        let response = request(app, token, "GET", path, "application/json", String::new()).await;
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(response.into_body(), 256 * 1024).await.unwrap()).unwrap()
    }

    fn redirect(response: Response) -> url::Url {
        assert_eq!(response.status(), StatusCode::FOUND);
        url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap()
    }

    let f = MachineConsentFixture::new().await;
    let outsider = Uuid::new_v4().to_string();
    insert_person_user(&f.state.db, &outsider).await;
    let token = |user: &str| {
        jwt::generate_access_token(
            &f.state.jwt_keys,
            &f.state.config,
            &Uuid::parse_str(user).unwrap(),
            "read write",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    };
    let owner = token(&f.user);
    let other_owner = token(&outsider);
    let (public, private) = crate::routes::build_router_with_state(f.state.clone());
    let app = public.merge(private).with_state(f.state.clone());
    let path = format!("/api/v1/users/me/consents/{}/machine-grant", f.client);
    let control_client = Uuid::new_v4().to_string();
    insert_public_client(&f.state.db, &control_client, "openid proxy").await;
    let control_service = Uuid::new_v4().to_string();
    let control = consent_service::grant_consent_with_services(
        &f.state.db,
        &f.user,
        &control_client,
        "openid proxy",
        Some(vec![control_service]),
    )
    .await
    .unwrap();
    let clients = f
        .state
        .db
        .collection::<mongodb::bson::Document>("oauth_clients");
    let consents = f.state.db.collection::<Consent>("consents");
    let control = consents
        .find_one(doc! {"_id": &control.id})
        .await
        .unwrap()
        .unwrap();

    let mut authorize = url::form_urlencoded::Serializer::new(String::new());
    authorize.extend_pairs([
        ("response_type", "code"),
        ("client_id", &f.client),
        ("redirect_uri", "https://app.example/callback"),
        ("scope", "openid proxy machine offline_access"),
        (
            "code_challenge",
            f.params.code_challenge.as_deref().unwrap(),
        ),
        ("code_challenge_method", "S256"),
        ("prompt", "consent"),
        ("state", "fixture-client-state"),
    ]);
    let authorize_path = format!("/oauth/authorize?{}", authorize.finish());
    let authorize = async || {
        redirect(
            request(
                &app,
                &owner,
                "GET",
                &authorize_path,
                "text/html",
                String::new(),
            )
            .await,
        )
        .query_pairs()
        .find(|(key, _)| key == "consent_request")
        .unwrap()
        .1
        .into_owned()
    };
    let prepare = async |signed: &str| {
        let response = request(
            &app,
            &owner,
            "POST",
            "/api/v1/users/me/oauth-machine-consent-requests",
            "application/json",
            json!({"consent_request": signed, "selection": f.selection()}).to_string(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 256 * 1024).await.unwrap())
                .unwrap();
        response["token"].as_str().unwrap().to_owned()
    };
    let decide = async |decision: &str, signed: &str| {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.extend_pairs([
            ("response_type", "code"),
            ("client_id", &f.client),
            ("redirect_uri", "https://app.example/callback"),
            ("decision", decision),
            ("consent_request", signed),
        ]);
        let form = form.finish();
        redirect(
            request(
                &app,
                &owner,
                "POST",
                "/oauth/authorize/decision",
                "application/x-www-form-urlencoded",
                form,
            )
            .await,
        )
    };

    let inventory_authorization = async |client: &str| {
        let list = read(&app, &owner, "/api/v1/users/me/consents").await;
        list["consents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["client_id"] == client)
            .unwrap()["authorization"]
            .clone()
    };
    let base_callback = decide("allow", &authorize().await).await;
    let base_code = base_callback
        .query_pairs()
        .find(|(key, _)| key == "code")
        .unwrap()
        .1;
    let base = f.token_response(&base_code).await;
    assert_eq!(base.scope.as_deref(), Some("openid proxy offline_access"));
    let before = read(&app, &owner, &path).await;
    assert_eq!(
        before["oauth_machine_status"],
        "consent_machine_scope_missing"
    );
    let reconnect = json!({"kind": "reauthorize", "start": "from_application"});
    assert_eq!(
        before["authorization"],
        json!({
            "status": "partially_authorized",
            "machine_reason": "consent_machine_scope_missing",
            "required_action": reconnect
        })
    );
    assert_eq!(
        inventory_authorization(&f.client).await,
        before["authorization"]
    );
    assert_eq!(
        inventory_authorization(&control_client).await,
        json!({
            "status": "machine_unavailable", "machine_reason": "client_machine_scope_missing", "required_action": null
        })
    );
    let refused = request(
        &app,
        &owner,
        "PUT",
        &path,
        "application/json",
        json!({
            "expected_revision": 1, "expected_grant_id": "absent", "selection": f.selection()
        })
        .to_string(),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(read(&app, &owner, &path).await, before);
    assert_eq!(before["source_validity_reason"], "ineligible");
    assert_eq!(before["grant_validity_reason"], "missing");

    // Old client registration and old consent records remain distinct.
    clients
        .update_one(
            doc! {"_id": &f.client},
            doc! {"$set": {"allowed_scopes": "openid proxy offline_access"}},
        )
        .await
        .unwrap();
    assert_eq!(
        read(&app, &owner, &path).await["oauth_machine_status"],
        "client_machine_scope_missing"
    );
    let foreign = read(&app, &other_owner, &path).await;
    let absent_path = format!("/api/v1/users/me/consents/{}/machine-grant", Uuid::new_v4());
    let absent = read(&app, &other_owner, &absent_path).await;
    assert_eq!(foreign["source_validity_reason"], "ineligible");
    assert_eq!(absent["source_validity_reason"], "missing");
    for result in [foreign, absent] {
        assert!(result.get("authorization").is_none());
        assert!(result.get("oauth_machine_status").is_none());
        assert!(result.get("oauth_machine_services").is_none());
        assert!(result["grant"].is_null());
        assert_eq!(result["source_and_grant_valid"], false);
    }
    clients
        .update_one(
            doc! {"_id": &f.client},
            doc! {"$set": {"allowed_scopes": "openid proxy machine offline_access"}},
        )
        .await
        .unwrap();
    let saved = consents
        .find_one(doc! {"user_id": &f.user, "client_id": &f.client})
        .await
        .unwrap()
        .unwrap();
    consents
        .update_one(doc! {"_id": &saved.id}, doc! {"$unset": {"revision": ""}})
        .await
        .unwrap();
    assert_eq!(
        read(&app, &owner, &path).await["oauth_machine_status"],
        "consent_revision_missing"
    );
    consents
        .replace_one(doc! {"_id": &saved.id}, &saved)
        .await
        .unwrap();

    let abandoned = prepare(&authorize().await).await;
    assert_eq!(read(&app, &owner, &path).await, before);
    drop(abandoned);
    let denied = decide("deny", &prepare(&authorize().await).await).await;
    assert_eq!(denied.host_str(), Some("app.example"));
    assert!(
        denied
            .query_pairs()
            .any(|(key, value)| key == "error" && value == "access_denied")
    );
    assert!(
        denied
            .query_pairs()
            .any(|(key, value)| key == "state" && value == "fixture-client-state")
    );
    assert!(!denied.query_pairs().any(|(key, _)| key == "code"));
    assert_eq!(read(&app, &owner, &path).await, before);
    assert_eq!(
        consents.find_one(doc! {"_id": &saved.id}).await.unwrap(),
        Some(saved)
    );

    let allowed = decide("allow", &prepare(&authorize().await).await).await;
    assert_eq!(allowed.host_str(), Some("app.example"));
    assert!(
        allowed
            .query_pairs()
            .any(|(key, value)| key == "state" && value == "fixture-client-state")
    );
    let code = allowed
        .query_pairs()
        .find(|(key, _)| key == "code")
        .unwrap()
        .1;
    let selected = f.token_response(&code).await;
    assert!(
        selected
            .scope
            .as_deref()
            .unwrap()
            .split_whitespace()
            .any(|scope| scope == "machine")
    );
    let after = read(&app, &owner, &path).await;
    assert_eq!(
        after["authorization"],
        json!({
            "status": "authorized", "machine_reason": "valid", "required_action": null
        })
    );
    assert_eq!(
        inventory_authorization(&f.client).await,
        after["authorization"]
    );
    assert_eq!(after["oauth_machine_status"], "valid");
    assert_eq!(after["source_and_grant_valid"], true);
    assert!(after["grant"]["id"].is_string());
    let foreign = read(&app, &other_owner, &path).await;
    assert!(foreign.get("oauth_machine_status").is_none());
    assert!(foreign.get("oauth_machine_services").is_none());
    assert!(foreign["grant"].is_null());
    assert_eq!(
        consents.find_one(doc! {"_id": &control.id}).await.unwrap(),
        Some(control)
    );

    // The older consent revision fails authentication before management access
    // is checked. The current OAuth token authenticates but lacks owner access.
    for (token, usable, management_status) in [
        (base.access_token, false, StatusCode::UNAUTHORIZED),
        (selected.access_token, true, StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            crate::handlers::mcp_transport::external_machine_oauth_source_for_test(
                &f.state, &token
            )
            .await
            .is_ok(),
            usable
        );
        assert_eq!(
            request(
                &app,
                &token,
                "GET",
                &path,
                "application/json",
                String::new()
            )
            .await
            .status(),
            management_status
        );
    }
}

#[tokio::test]
async fn machine_oauth_signed_selection_is_one_time_and_atomic_under_race() {
    let f = MachineConsentFixture::new().await;
    let signed = f.prepare().await;
    let (a, b) = tokio::join!(f.decide(&signed), f.decide(&signed));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let live = consent_service::check_consent(&f.state.db, &f.user, &f.client, "machine")
        .await
        .unwrap()
        .unwrap();
    let grant = f
        .state
        .db
        .collection::<mongodb::bson::Document>("machine_external_grants")
        .find_one(doc! {"user_id":&f.user,"status":"active"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        grant
            .get_document("binding")
            .unwrap()
            .get_str("consent_revision")
            .unwrap(),
        live.revision.as_deref().unwrap()
    );
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("machine_external_grants")
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    assert!(f.decide(&signed).await.is_err());
}

#[tokio::test]
async fn machine_oauth_code_access_refresh_keep_exact_version_and_never_upgrade() {
    let f = MachineConsentFixture::new().await;
    let signed = f.prepare().await;
    let code = f.code(&signed).await;
    let stored = f
        .state
        .db
        .collection::<AuthorizationCode>(AUTH_CODES)
        .find_one(doc! {"code_hash":crate::crypto::token::hash_token(&code)})
        .await
        .unwrap()
        .unwrap();
    let reference = stored.protected_consent.unwrap();
    let issued = f.exchange(&code).await;
    let access =
        jwt::verify_token(&f.state.jwt_keys, &f.state.config, &issued.access_token).unwrap();
    assert_eq!(access.protected_consent, Some(reference.clone()));
    let row = f
        .state
        .db
        .collection::<RefreshToken>(REFRESH_TOKENS)
        .find_one(doc! {"jti":&issued.refresh_token_jti})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.protected_consent, Some(reference.clone()));
    let refreshed = crate::services::token_service::refresh_tokens_for_client(
        &f.state.db,
        &f.state.config,
        &f.state.jwt_keys,
        &issued.refresh_token,
        None,
        None,
        crate::services::token_service::RefreshClient::Identified(&f.client, None),
    )
    .await
    .unwrap();
    assert_eq!(
        jwt::verify_token(&f.state.jwt_keys, &f.state.config, &refreshed.access_token)
            .unwrap()
            .protected_consent,
        Some(reference.clone())
    );
    let old_grant = f
        .state
        .db
        .collection::<mongodb::bson::Document>("machine_external_grants")
        .find_one(doc! {"status":"active"})
        .await
        .unwrap()
        .unwrap();
    let again = f.prepare().await;
    f.code(&again).await;
    assert!(
        crate::services::token_service::refresh_tokens_for_client(
            &f.state.db,
            &f.state.config,
            &f.state.jwt_keys,
            &refreshed.refresh_token,
            None,
            None,
            crate::services::token_service::RefreshClient::Identified(&f.client, None),
        )
        .await
        .is_err()
    );
    assert!(
        consent_service::validate_protected_reference(
            &f.state.db,
            &f.user,
            &f.client,
            "machine",
            Some(&reference)
        )
        .await
        .is_err()
    );
    let active = f
        .state
        .db
        .collection::<mongodb::bson::Document>("machine_external_grants")
        .find_one(doc! {"status":"active"})
        .await
        .unwrap()
        .unwrap();
    assert_ne!(
        old_grant.get_str("_id").unwrap(),
        active.get_str("_id").unwrap()
    );
    // Every issuance entrypoint rejects missing and stale protected versions.
    for reference in [None, Some(&reference)] {
        assert!(
            oauth_service::issue_oauth_refresh_token(
                &f.state.db,
                &f.state.config,
                &f.state.jwt_keys,
                &f.client,
                &f.user,
                "machine proxy",
                &[],
                &[],
                false,
                reference,
            )
            .await
            .is_err()
        );
    }
    // A historical unbound row must be inserted as historical storage, not
    // minted through the current guarded issuance API (which rejects it).
    let (legacy_token, legacy_jti) = jwt::generate_refresh_token(
        &f.state.jwt_keys,
        &f.state.config,
        &Uuid::parse_str(&f.user).unwrap(),
    )
    .unwrap();
    f.state
        .db
        .collection::<RefreshToken>(REFRESH_TOKENS)
        .insert_one(RefreshToken {
            id: Uuid::new_v4().to_string(),
            jti: legacy_jti,
            client_id: f.client.clone(),
            user_id: f.user.clone(),
            session_id: None,
            scope: Some("machine proxy".into()),
            protected_consent: None,
            expires_at: Utc::now() + Duration::days(7),
            revoked: false,
            replaced_by: None,
            revoked_at: None,
            resource_uris: Vec::new(),
            allowed_service_ids: Vec::new(),
            allow_all_services: false,
            created_at: Utc::now(),
        })
        .await
        .unwrap();
    assert!(
        crate::services::token_service::refresh_tokens_for_client(
            &f.state.db,
            &f.state.config,
            &f.state.jwt_keys,
            &legacy_token,
            None,
            None,
            crate::services::token_service::RefreshClient::Identified(&f.client, None),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn machine_oauth_rejects_unsigned_or_wrong_owner_selection_and_rolls_back_stale_approval() {
    let f = MachineConsentFixture::new().await;
    let signed = f.prepare().await;
    let other = Uuid::new_v4().to_string();
    assert!(verify_consent_request(&f.state, &signed, &other).is_err());
    let mut altered = signed.clone().into_bytes();
    altered[10] = if altered[10] == b'a' { b'b' } else { b'a' };
    assert!(
        verify_consent_request(&f.state, std::str::from_utf8(&altered).unwrap(), &f.user).is_err()
    );
    let mut forged = f.selection();
    forged.assignments.values_mut().next().unwrap().file_roots = vec!["/etc".into()];
    assert!(
        crate::services::machine_external_grant_service::validate_selection(
            &f.state.db,
            &f.user,
            &forged
        )
        .await
        .is_err()
    );
    let replacement = consent_service::grant_consent_with_services(
        &f.state.db,
        &f.user,
        &f.client,
        "proxy",
        Some(vec![]),
    )
    .await
    .unwrap();
    assert!(f.decide(&signed).await.is_err());
    let current = consent_service::check_consent(&f.state.db, &f.user, &f.client, "")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.revision, replacement.revision);
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("machine_external_grants")
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    let request = f
        .state
        .db
        .collection::<mongodb::bson::Document>("machine_oauth_consent_requests")
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        request.get("consumed_at"),
        Some(mongodb::bson::Bson::Null)
    ));
}

#[tokio::test]
async fn machine_oauth_incremental_approval_binds_new_version_and_service_edit_revokes() {
    let f = MachineConsentFixture::new().await;
    let first = f.prepare().await;
    f.code(&first).await;
    let old = consent_service::check_consent(&f.state.db, &f.user, &f.client, "machine")
        .await
        .unwrap()
        .unwrap();
    let mut params = f.params.clone();
    params.service_access_mode = Some(ServiceAccessMode::Incremental);
    params.incremental_consent = Some(
        incremental_consent_service::prepare(
            &f.state.db,
            &f.user,
            &f.client,
            "test",
            Some("machine proxy"),
            &[],
            &[],
            None,
        )
        .await
        .unwrap(),
    );
    let request = f.prepare_params(&params).await;
    let code = f.code(&request).await;
    let issued = f.exchange(&code).await;
    assert_ne!(
        issued.protected_consent.unwrap().consent_revision,
        old.revision.unwrap()
    );
    consent_service::grant_consent_with_services(
        &f.state.db,
        &f.user,
        &f.client,
        "machine proxy",
        Some(vec![]),
    )
    .await
    .unwrap();
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("machine_external_grants")
            .count_documents(doc! {"status":"active"})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn machine_oauth_client_security_mutation_fences_but_label_edit_does_not() {
    let f = MachineConsentFixture::new().await;
    let signed = f.prepare().await;
    f.code(&signed).await;
    oauth_client_service::admin_update_client(
        &f.state.db,
        &f.client,
        oauth_client_service::AdminUpdateClient {
            client_name: Some("Renamed only"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("machine_external_grants")
            .count_documents(doc! {"status":"active"})
            .await
            .unwrap(),
        1
    );
    oauth_client_service::admin_update_client(
        &f.state.db,
        &f.client,
        oauth_client_service::AdminUpdateClient {
            is_active: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    oauth_client_service::admin_update_client(
        &f.state.db,
        &f.client,
        oauth_client_service::AdminUpdateClient {
            is_active: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = f
        .state
        .db
        .collection::<mongodb::bson::Document>(OAUTH_CLIENTS)
        .find_one(doc! {"_id":&f.client})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        client
            .get_i64("machine_external_security_revision")
            .unwrap(),
        2
    );
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("machine_external_grants")
            .count_documents(doc! {"status":"active"})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("machine_external_grants")
            .count_documents(doc! {"status":"revoked"})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn machine_oauth_consent_revoke_reconsent_never_adopts_old_tokens() {
    let f = MachineConsentFixture::new().await;
    let signed = f.prepare().await;
    let code = f.code(&signed).await;
    let original = f.exchange(&code).await;
    let old_reference = original.protected_consent.unwrap();
    let result = consent_service::revoke_consent(&f.state.db, &f.user, &f.client)
        .await
        .unwrap();
    assert_eq!(result.revoked_refresh_tokens, 1);
    let request = f.prepare().await;
    let code = f.code(&request).await;
    let current = f.exchange(&code).await;
    let new_reference = current.protected_consent.unwrap();
    assert_ne!(old_reference.consent_id, new_reference.consent_id);
    assert!(
        consent_service::validate_protected_reference(
            &f.state.db,
            &f.user,
            &f.client,
            "machine proxy",
            Some(&old_reference)
        )
        .await
        .is_err()
    );
    assert!(
        crate::services::token_service::refresh_tokens_for_client(
            &f.state.db,
            &f.state.config,
            &f.state.jwt_keys,
            &original.refresh_token,
            None,
            None,
            crate::services::token_service::RefreshClient::Identified(&f.client, None),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn machine_oauth_pending_initial_request_cannot_survive_consent_revoke_aba() {
    let f = MachineConsentFixture::new().await;
    // Both selections observed no Consent. Deleting the Consent created by A
    // must not make the older pending B authoritative again.
    let selected_a = f.prepare().await;
    let selected_b = f.prepare().await;
    assert_ne!(selected_a, selected_b);
    f.code(&selected_a).await;
    consent_service::revoke_consent(&f.state.db, &f.user, &f.client)
        .await
        .unwrap();
    assert!(f.decide(&selected_b).await.is_err());
    assert!(
        consent_service::check_consent(&f.state.db, &f.user, &f.client, "")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("machine_external_grants")
            .count_documents(doc! {"status":"active"})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("machine_oauth_consent_requests")
            .count_documents(doc! {"consumed_at":mongodb::bson::Bson::Null})
            .await
            .unwrap(),
        0
    );
    // A new owner selection is still usable after revocation.
    f.code(&f.prepare().await).await;
}

#[tokio::test]
async fn machine_oauth_pending_selection_cannot_cross_source_disable_reenable() {
    for change_client in [true, false] {
        let f = MachineConsentFixture::new().await;
        let selected = f.prepare().await;
        for active in [false, true] {
            if change_client {
                oauth_client_service::admin_update_client(
                    &f.state.db,
                    &f.client,
                    oauth_client_service::AdminUpdateClient {
                        is_active: Some(active),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            } else {
                // Exercise the explicit integration contract: source mutation
                // and its monotonic Machine epoch belong to one transaction.
                let mut session = f.state.db.client().start_session().await.unwrap();
                session.start_transaction().await.unwrap();
                f.state
                    .db
                    .collection::<mongodb::bson::Document>("users")
                    .update_one(doc! {"_id":&f.user}, doc! {"$set":{"is_active":active}})
                    .session(&mut session)
                    .await
                    .unwrap();
                crate::services::machine_external_grant_service::user_security_changed_in_session(
                    &f.state.db,
                    &f.user,
                    "test_source_security_change",
                    &mut session,
                )
                .await
                .unwrap();
                session.commit_transaction().await.unwrap();
            }
        }
        assert!(f.decide(&selected).await.is_err());
        assert!(
            consent_service::check_consent(&f.state.db, &f.user, &f.client, "")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            f.state
                .db
                .collection::<mongodb::bson::Document>("machine_external_grants")
                .count_documents(doc! {"status":"active"})
                .await
                .unwrap(),
            0
        );
        f.code(&f.prepare().await).await;
    }
}

#[tokio::test]
async fn machine_oauth_saved_selection_requires_human_and_rejects_expired_request() {
    let f = MachineConsentFixture::new().await;
    let signed = sign_consent_request(
        &f.state,
        &f.user,
        &f.params,
        "openid proxy machine offline_access",
    )
    .unwrap();
    let mut caller = crate::test_utils::test_auth_user(&f.user);
    caller.oauth_client_id = Some(f.client.clone());
    assert!(
        prepare_machine_consent(
            State(f.state.clone()),
            caller,
            Json(PrepareMachineConsentRequest {
                consent_request: signed.clone(),
                selection: f.selection()
            })
        )
        .await
        .is_err()
    );
    let mut ordinary = f.params.clone();
    ordinary.scope = Some("proxy".into());
    let ordinary = sign_consent_request(&f.state, &f.user, &ordinary, "proxy").unwrap();
    assert!(
        prepare_machine_consent(
            State(f.state.clone()),
            crate::test_utils::test_auth_user(&f.user),
            Json(PrepareMachineConsentRequest {
                consent_request: ordinary,
                selection: f.selection()
            })
        )
        .await
        .is_err()
    );
    let selected = f.prepare().await;
    f.state.db.collection::<mongodb::bson::Document>("machine_oauth_consent_requests")
        .update_many(doc! {},doc! {"$set":{"expires_at":mongodb::bson::DateTime::from_chrono(Utc::now()-Duration::seconds(1))}}).await.unwrap();
    assert!(f.decide(&selected).await.is_err());
    assert!(
        consent_service::check_consent(&f.state.db, &f.user, &f.client, "")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn machine_oauth_silent_authorization_does_not_launder_other_credentials() {
    let f = MachineConsentFixture::new().await;
    f.code(&f.prepare().await).await;
    let mut params = f.params.clone();
    params.prompt = Some("none".into());
    let before = f
        .state
        .db
        .collection::<AuthorizationCode>(AUTH_CODES)
        .count_documents(doc! {})
        .await
        .unwrap();
    for is_browser in [true, false] {
        let mut key = crate::test_utils::test_auth_user(&f.user);
        key.auth_method = AuthMethod::ApiKey;
        key.api_key_id = Some(Uuid::new_v4().to_string());
        assert!(
            authorize_inner(
                &f.state,
                OptionalAuthUser(Some(key)),
                &params,
                is_browser,
                None
            )
            .await
            .is_err()
        );
        let mut oauth = crate::test_utils::test_auth_user(&f.user);
        oauth.oauth_client_id = Some(Uuid::new_v4().to_string());
        assert!(
            authorize_inner(
                &f.state,
                OptionalAuthUser(Some(oauth)),
                &params,
                is_browser,
                None
            )
            .await
            .is_err()
        );
    }
    assert_eq!(
        f.state
            .db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .count_documents(doc! {})
            .await
            .unwrap(),
        before
    );
    // Existing human consent can still use the standard silent browser flow.
    let response = authorize_inner(
        &f.state,
        OptionalAuthUser(Some(crate::test_utils::test_auth_user(&f.user))),
        &params,
        true,
        None,
    )
    .await
    .unwrap();
    let url = url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    assert!(url.query_pairs().any(|(name, _)| name == "code"));
}

#[tokio::test]
async fn machine_oauth_ordinary_broker_token_retains_client_and_cannot_approve() {
    use axum::extract::FromRequestParts;
    let f = MachineConsentFixture::new().await;
    let original = f.prepare().await;
    f.code(&original).await;
    let consent = consent_service::check_consent(&f.state.db, &f.user, &f.client, "openid proxy")
        .await
        .unwrap()
        .unwrap();
    let reference = consent_service::ensure_issuance_reference(&f.state.db, &consent)
        .await
        .unwrap();
    let issued = oauth_service::issue_oauth_refresh_token(
        &f.state.db,
        &f.state.config,
        &f.state.jwt_keys,
        &f.client,
        &f.user,
        "openid proxy",
        &[],
        &[],
        false,
        Some(&reference),
    )
    .await
    .unwrap();
    let (binding, _) = oauth_broker_service::create_binding(
        &f.state.db,
        &f.state.encryption_keys,
        &f.client,
        &f.user,
        &issued.refresh_token,
        &issued.refresh_token_jti,
        &["openid".into(), "proxy".into()],
        None,
        None,
        false,
    )
    .await
    .unwrap();
    let exchanged = oauth_broker_service::exchange_via_binding(
        &f.state.db,
        f.state.encryption_keys.clone(),
        &f.state.http_client,
        &f.state.jwt_keys,
        &f.state.config,
        false,
        &f.client,
        &binding,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let claims =
        jwt::verify_token(&f.state.jwt_keys, &f.state.config, &exchanged.access_token).unwrap();
    assert_eq!(claims.client_id.as_deref(), Some(f.client.as_str()));
    assert_eq!(claims.protected_consent, Some(reference));
    assert!(
        !claims
            .scope
            .split_whitespace()
            .any(|scope| scope == "machine")
    );
    let request = axum::http::Request::builder()
        .uri("/oauth/authorize")
        .header(
            header::AUTHORIZATION,
            format!("Bearer {}", exchanged.access_token),
        )
        .body(())
        .unwrap();
    let (mut parts, _) = request.into_parts();
    let caller = AuthUser::from_request_parts(&mut parts, &f.state)
        .await
        .unwrap();
    assert_eq!(caller.oauth_client_id.as_deref(), Some(f.client.as_str()));
    assert!(
        prepare_machine_consent(
            State(f.state.clone()),
            caller,
            Json(PrepareMachineConsentRequest {
                consent_request: original,
                selection: f.selection(),
            }),
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn machine_oauth_pending_source_invalidation_forces_reconsent_review() {
    let f = MachineConsentFixture::new().await;
    let signed = f.prepare().await;
    f.code(&signed).await;
    let consent = consent_service::check_consent(&f.state.db, &f.user, &f.client, "machine")
        .await
        .unwrap()
        .unwrap();
    assert!(
        !crate::services::machine_oauth_consent_service::needs_review(
            &f.state.db,
            &f.user,
            &f.client,
            "machine proxy",
            Some(&consent)
        )
        .await
        .unwrap()
    );
    // Simulate a durable source fence with a later grant outside the first
    // bounded invalidation batch. The row remains active but is no authority.
    f.state
        .db
        .collection::<mongodb::bson::Document>(OAUTH_CLIENTS)
        .update_one(
            doc! {"_id":&f.client},
            doc! {"$inc":{"machine_external_security_revision":1_i64}},
        )
        .await
        .unwrap();
    assert!(
        crate::services::machine_oauth_consent_service::needs_review(
            &f.state.db,
            &f.user,
            &f.client,
            "machine proxy",
            Some(&consent)
        )
        .await
        .unwrap()
    );
    assert!(
        !crate::services::machine_oauth_consent_service::needs_review(
            &f.state.db,
            &f.user,
            &f.client,
            "proxy",
            Some(&consent)
        )
        .await
        .unwrap()
    );
}

// Exercise the protected consent handler and token endpoint, not a client-side
// interpretation of the requested scopes. Inventory is irrelevant to opting out.
#[tokio::test]
async fn machine_oauth_optional_without_selection_narrows_tokens_and_keeps_mcp() {
    use axum::extract::FromRequestParts;
    use tower::ServiceExt;
    for has_inventory in [false, true] {
        let f = MachineConsentFixture::new().await;
        if !has_inventory {
            f.state
                .db
                .collection::<mongodb::bson::Document>("nodes")
                .delete_many(doc! {})
                .await
                .unwrap();
        } else {
            // Saving then clearing the UI selection submits the original ticket.
            // A pending selection alone must never authorize Machine access.
            let _unused_prepared_ticket = f.prepare().await;
        }
        let code = f.code(&f.unselected(&f.params).await).await;
        let stored = f
            .state
            .db
            .collection::<AuthorizationCode>(AUTH_CODES)
            .find_one(doc! {"code_hash": crate::crypto::token::hash_token(&code)})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.scope, "openid proxy offline_access");
        let issued = f.token_response(&code).await;
        assert_eq!(issued.scope.as_deref(), Some("openid proxy offline_access"));
        let claims =
            jwt::verify_token(&f.state.jwt_keys, &f.state.config, &issued.access_token).unwrap();
        assert_eq!(claims.scope, "openid proxy offline_access");
        assert!(crate::mw::auth::scope_allows_rest_proxy(&claims.scope));
        let (mut parts, _) = axum::http::Request::builder()
            .uri("/api/v1/proxy/test")
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", issued.access_token),
            )
            .body(())
            .unwrap()
            .into_parts();
        let auth = AuthUser::from_request_parts(&mut parts, &f.state)
            .await
            .unwrap();
        assert_eq!(auth.oauth_client_id.as_deref(), Some(f.client.as_str()));
        assert!(crate::services::machine_external_grant_service::VerifiedExternalSource::from_verified_oauth(&claims).is_err());
        assert!(
            crate::handlers::mcp_transport::external_machine_oauth_source_for_test(
                &f.state,
                &issued.access_token
            )
            .await
            .is_err()
        );
        assert_eq!(
            f.state
                .db
                .collection::<mongodb::bson::Document>("machine_external_grants")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        let consent = consent_service::check_consent(&f.state.db, &f.user, &f.client, "proxy")
            .await
            .unwrap()
            .unwrap();
        assert!(!consent.scopes.split_whitespace().any(|s| s == "machine"));
        assert!(
            consent_service::validate_protected_reference(
                &f.state.db,
                &f.user,
                &f.client,
                "machine",
                claims.protected_consent.as_ref()
            )
            .await
            .is_err()
        );
        let app = axum::Router::new()
            .route(
                "/mcp",
                axum::routing::post(crate::handlers::mcp_transport::mcp_post),
            )
            .layer(axum::Extension(
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Mcp,
                ),
            ))
            .with_state(f.state.clone());
        let mut session_id: Option<axum::http::HeaderValue> = None;
        for (method, params) in [
            (
                "initialize",
                serde_json::json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"optional-machines-test","version":"1"}}),
            ),
            ("tools/list", serde_json::json!({})),
            (
                "tools/call",
                serde_json::json!({"name":"nyx__machine_exec","arguments":{"machine": f.node,"command":"true"}}),
            ),
        ] {
            let mut request = axum::http::Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", issued.access_token),
                );
            if let Some(id) = &session_id {
                request = request.header("mcp-session-id", id);
            }
            let response = app.clone().oneshot(request
                .body(axum::body::Body::from(serde_json::json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string())).unwrap()
            ).await.unwrap();
            if method == "initialize" {
                session_id = Some(
                    response
                        .headers()
                        .get("mcp-session-id")
                        .expect("OAuth initialize creates a session")
                        .clone(),
                );
            }
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            if method == "initialize" {
                assert!(body["result"]["protocolVersion"].is_string());
            } else if method == "tools/list" {
                assert!(
                    body["result"]["tools"].as_array().is_some(),
                    "MCP discovery failed: {}",
                    body["error"]
                );
            } else {
                assert_eq!(body["result"]["isError"], true);
                assert!(
                    body["result"]["content"][0]["text"]
                        .as_str()
                        .unwrap()
                        .contains("No Machine access granted")
                );
            }
        }
        let refresh = issued.refresh_token.unwrap();
        let refreshed = crate::services::token_service::refresh_tokens_for_client(
            &f.state.db,
            &f.state.config,
            &f.state.jwt_keys,
            &refresh,
            None,
            None,
            crate::services::token_service::RefreshClient::Identified(&f.client, None),
        )
        .await
        .unwrap();
        assert_eq!(
            jwt::verify_token(&f.state.jwt_keys, &f.state.config, &refreshed.access_token)
                .unwrap()
                .scope,
            claims.scope
        );
        assert_eq!(
            f.state
                .db
                .collection::<mongodb::bson::Document>("machine_jobs")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn machine_oauth_optional_reconsent_can_add_machine_without_widening_old_tokens() {
    let f = MachineConsentFixture::new().await;
    let old = f
        .token_response(&f.code(&f.unselected(&f.params).await).await)
        .await;
    let old_claims =
        jwt::verify_token(&f.state.jwt_keys, &f.state.config, &old.access_token).unwrap();
    let selected = f.token_response(&f.code(&f.prepare().await).await).await;
    let new_claims =
        jwt::verify_token(&f.state.jwt_keys, &f.state.config, &selected.access_token).unwrap();
    assert!(new_claims.scope.split_whitespace().any(|s| s == "machine"));
    assert_ne!(old_claims.protected_consent, new_claims.protected_consent);
    assert!(
        crate::handlers::mcp_transport::external_machine_oauth_source_for_test(
            &f.state,
            &selected.access_token
        )
        .await
        .is_ok()
    );
    assert!(
        crate::handlers::mcp_transport::external_machine_oauth_source_for_test(
            &f.state,
            &old.access_token
        )
        .await
        .is_err()
    );
    // A later session can opt out without revoking the existing Machine grant.
    let declined = f
        .token_response(&f.code(&f.unselected(&f.params).await).await)
        .await;
    assert_eq!(
        declined.scope.as_deref(),
        Some("openid proxy offline_access")
    );
    assert!(
        crate::handlers::mcp_transport::external_machine_oauth_source_for_test(
            &f.state,
            &declined.access_token
        )
        .await
        .is_err()
    );
    assert!(
        crate::handlers::mcp_transport::external_machine_oauth_source_for_test(
            &f.state,
            &selected.access_token
        )
        .await
        .is_ok()
    );
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>("machine_external_grants")
            .count_documents(doc! {"status":"active"})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn machine_oauth_optional_incremental_consent_narrows_code_and_preserves_union() {
    for existing_machine in [false, true] {
        let f = MachineConsentFixture::new().await;
        let first = if existing_machine {
            f.prepare().await
        } else {
            f.unselected(&f.params).await
        };
        f.code(&first).await;
        let original = consent_service::check_consent(&f.state.db, &f.user, &f.client, "")
            .await
            .unwrap()
            .unwrap();
        let mut params = f.params.clone();
        params.service_access_mode = Some(ServiceAccessMode::Incremental);
        params.incremental_consent = Some(
            incremental_consent_service::prepare(
                &f.state.db,
                &f.user,
                &f.client,
                "test",
                Some("machine proxy"),
                &[],
                &[],
                None,
            )
            .await
            .unwrap(),
        );
        let issued = f
            .token_response(&f.code(&f.unselected(&params).await).await)
            .await;
        assert!(
            !issued
                .scope
                .unwrap()
                .split_whitespace()
                .any(|s| s == "machine")
        );
        assert!(
            crate::handlers::mcp_transport::external_machine_oauth_source_for_test(
                &f.state,
                &issued.access_token
            )
            .await
            .is_err()
        );
        let unchanged = consent_service::check_consent(&f.state.db, &f.user, &f.client, "")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.scopes, original.scopes);
        assert_eq!(unchanged.revision, original.revision);
        assert_eq!(
            f.state
                .db
                .collection::<mongodb::bson::Document>("machine_external_grants")
                .count_documents(doc! {"status":"active"})
                .await
                .unwrap(),
            u64::from(existing_machine)
        );
    }
}
