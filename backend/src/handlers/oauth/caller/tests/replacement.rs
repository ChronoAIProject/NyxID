//! Exercise caller access before and after a browser consent decision.
use super::*;
use crate::services::{
    oauth_app_consent::cma::{Lookup, Plan},
    oauth_token_authority_service,
};

impl Case {
    async fn unrestricted(&self) -> consent::Consent {
        consent_service::grant_consent_with_services(
            &self.f.db,
            &self.f.user,
            &self.f.client.id,
            caller::SCOPE,
            None,
        )
        .await
        .unwrap()
    }

    async fn consent_headers(&self) -> HeaderMap {
        let f = &self.f;
        let login = token_service::create_session(&f.db, &f.user, None, None)
            .await
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("nyx_session={}", login.session_token)
                .parse()
                .unwrap(),
        );
        let origin = url::Url::parse(&self.state.config.frontend_url)
            .unwrap()
            .origin()
            .ascii_serialization();
        headers.insert(header::ORIGIN, origin.parse().unwrap());
        headers
    }

    async fn prepare_consent(&self, headers: &HeaderMap, names: &[&str]) -> Value {
        read(
            self.send(
                "POST",
                "/api/v1/users/me/app-consent/prepare",
                headers.clone(),
                json!({"client_id":self.f.client.id,"service_ids":names}),
            )
            .await,
            200,
        )
        .await
    }

    async fn choose_connection(&self, headers: &HeaderMap, review: &Value, id: &str) -> Response {
        self.send(
            "POST",
            "/api/v1/users/me/app-consent/allow",
            headers.clone(),
            json!({"review":review["review"],"service_ids":[id]}),
        )
        .await
    }

    async fn replace_all(&self) -> String {
        self.replace_and_notify().await.0
    }

    /// The registered app answers each approval on this machine.
    async fn receiving_app(&self) -> wiremock::MockServer {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let app = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/nyxid-access"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&app)
            .await;
        self.f
            .db
            .collection::<Document>(downstream_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&self.service.id},
                doc! {"$set":{"base_url":app.uri()}},
            )
            .await
            .unwrap();
        app
    }

    async fn replace_and_notify(&self) -> (String, String) {
        let f = &self.f;
        let app = self.receiving_app().await;
        let next = Uuid::new_v4().to_string();
        f.db.collection::<UserService>(USER_SERVICES)
            .insert_one(crate::test_utils::test_user_service(
                &next,
                &f.user,
                "replacement",
                "other",
                None,
                None,
            ))
            .await
            .unwrap();
        let headers = self.consent_headers().await;
        let review = self
            .prepare_consent(&headers, &["demo", "replacement"])
            .await;
        assert_eq!(review["replaces_all"], true);
        let res = self.choose_connection(&headers, &review, &next).await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            res.headers()[crate::handlers::oauth_app_consent::ACCESS_HEADER],
            "ready"
        );
        let requests = app.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let identity = requests[0].headers["x-nyxid-identity-token"]
            .to_str()
            .unwrap();
        (next, identity.to_owned())
    }

    async fn refresh_record(&self, grant: &consent::Consent, bound: bool) -> (String, String) {
        let user = self.f.user.parse().unwrap();
        let (token, jti) =
            jwt::generate_refresh_token(&self.state.jwt_keys, &self.state.config, &user).unwrap();
        let now = Utc::now();
        self.f
            .db
            .collection::<refresh_token::RefreshToken>(refresh_token::COLLECTION_NAME)
            .insert_one(refresh_token::RefreshToken {
                id: Uuid::new_v4().to_string(),
                jti: jti.clone(),
                user_id: self.f.user.clone(),
                client_id: self.f.client.id.clone(),
                protected_consent: bound
                    .then(|| consent_service::protected_reference(grant).unwrap()),
                session_id: None,
                scope: Some("openid".into()),
                resource_uris: vec![],
                allow_all_services: true,
                allowed_service_ids: vec![],
                revoked: false,
                revoked_at: None,
                replaced_by: None,
                created_at: now,
                expires_at: now + chrono::Duration::days(1),
            })
            .await
            .unwrap();
        (token, jti)
    }

    async fn refresh(&self, token: &str) -> AppResult<token_service::IssuedTokens> {
        token_service::refresh_tokens_for_client(
            &self.f.db,
            &self.state.config,
            &self.state.jwt_keys,
            token,
            None,
            None,
            token_service::RefreshClient::Identified(&self.f.client.id, Some(&self.f.secret)),
        )
        .await
    }
}

#[tokio::test]
async fn a_catalog_alias_review_grants_only_the_connection_shown_at_opening() {
    let t = Box::pin(Case::new()).await;
    let f = &t.f;
    t.grant(vec![]).await;
    let binding = t.create().await;
    t.check(&binding, &[]);

    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = "model".into();
    f.db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    let connections = f.db.collection::<UserService>(USER_SERVICES);
    connections
        .update_one(
            doc! {"_id":&f.service},
            doc! {"$set":{"catalog_service_id":&catalog.id}},
        )
        .await
        .unwrap();
    let app = t.receiving_app().await;
    let headers = t.consent_headers().await;
    let review = t.prepare_consent(&headers, &["model"]).await;
    assert_eq!(review["services"].as_array().unwrap().len(), 1);
    assert_eq!(review["services"][0]["id"], f.service);
    assert_eq!(review["services"][0]["slug"], "demo");

    let personal = Uuid::new_v4().to_string();
    connections
        .insert_one(crate::test_utils::test_user_service(
            &personal, &f.user, "model", "other", None, None,
        ))
        .await
        .unwrap();
    let fresh = t.prepare_consent(&headers, &["model"]).await;
    assert_eq!(fresh["services"].as_array().unwrap().len(), 1);
    assert_eq!(fresh["services"][0]["id"], personal);
    assert_eq!(
        t.choose_connection(&headers, &review, &personal)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert!(app.received_requests().await.unwrap().is_empty());
    assert_eq!(
        t.choose_connection(&headers, &review, &f.service)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(app.received_requests().await.unwrap().len(), 1);
    let grant = consent_service::check_consent(&f.db, &f.user, &f.client.id, caller::SCOPE)
        .await
        .unwrap()
        .unwrap();
    assert!(!grant.allow_all_services);
    let approved = std::slice::from_ref(&f.service);
    assert_eq!(grant.allowed_service_ids.as_deref(), Some(approved));

    for (name, covered) in [("demo", true), ("model", false)] {
        let plan = Plan::resolve(
            Lookup::Existing(&f.db, &f.user),
            t.service.id.clone(),
            f.client.id.clone(),
            "deployment",
            &json!({"sandbox_creation_services":[name]}),
        )
        .await
        .unwrap();
        assert_eq!(
            plan.covered(&f.db, &f.user).await.unwrap(),
            covered,
            "{name}"
        );
    }
    let handle = binding["binding_id"].as_str().unwrap();
    let exchanged = read(t.rotate(handle, Some(&t.key)).await, 200).await;
    t.check(&exchanged, approved);
    let plan = t
        .bearer(
            exchanged["access_token"].as_str().unwrap(),
            "/api/v1/api-keys/scope-plan",
            json!({"selected_service_ids":[personal]}),
        )
        .await;
    assert_eq!(plan.status(), StatusCode::FORBIDDEN);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_ends_the_existing_access_token() {
    let t = Box::pin(Case::new()).await;
    let grant = t.unrestricted().await;
    let reference = consent_service::protected_reference(&grant).unwrap();
    let token = jwt::generate_oauth_access_token_with_consent(
        &t.state.jwt_keys,
        &t.state.config,
        &t.f.user.parse().unwrap(),
        caller::SCOPE,
        None,
        None,
        None,
        None,
        None,
        &t.f.client.id,
        Some(&reference),
    )
    .unwrap();
    let claims = jwt::verify_token(&t.state.jwt_keys, &t.state.config, &token).unwrap();
    oauth_token_authority_service::validate_claims(&t.f.db, &claims)
        .await
        .unwrap();
    t.replace_all().await;
    assert!(matches!(
        oauth_token_authority_service::validate_claims(&t.f.db, &claims).await,
        Err(AppError::Unauthorized(_))
    ));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_ends_refresh_bound_to_the_previous_revision() {
    let t = Box::pin(Case::new()).await;
    let grant = t.unrestricted().await;
    let (token, _) = t.refresh_record(&grant, true).await;
    t.replace_all().await;
    assert!(matches!(
        t.refresh(&token).await,
        Err(AppError::Conflict(_))
    ));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_blocks_a_legacy_refresh_that_was_old_enough_to_upgrade_before_the_press() {
    let t = Box::pin(Case::new()).await;
    let grant = t.unrestricted().await;
    // Legacy upgrade requires an issuance time more than 60s after the grant.
    let earlier = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::minutes(5));
    t.f.db
        .collection::<Document>(consent::COLLECTION_NAME)
        .update_one(doc! {"_id":&grant.id}, doc! {"$set":{"granted_at":earlier}})
        .await
        .unwrap();
    let (control, _) = t.refresh_record(&grant, false).await;
    let (token, _) = t.refresh_record(&grant, false).await;
    t.refresh(&control).await.unwrap();
    t.replace_all().await;
    assert!(matches!(
        t.refresh(&token).await,
        Err(AppError::Conflict(_))
    ));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_ends_a_broker_handle_bound_to_the_previous_revision() {
    let t = Box::pin(Case::new()).await;
    let grant = t.unrestricted().await;
    let (token, jti) = t.refresh_record(&grant, true).await;
    let (handle, _) = oauth_broker_service::create_binding(
        &t.f.db,
        &t.state.encryption_keys,
        &t.f.client.id,
        &t.f.user,
        &token,
        &jti,
        &["openid".into()],
        None,
        None,
        false,
    )
    .await
    .unwrap();
    t.replace_all().await;
    let result = oauth_broker_service::exchange_via_binding(
        &t.f.db,
        t.state.encryption_keys.clone(),
        &t.state.http_client,
        &t.state.jwt_keys,
        &t.state.config,
        false,
        &t.f.client.id,
        &handle,
        Some("openid"),
        None,
        None,
    )
    .await;
    assert!(matches!(result, Err(AppError::Conflict(_))));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_ends_an_earlier_caller_handle_and_a_new_exchange_gets_only_the_new_list() {
    let t = Box::pin(Case::new()).await;
    // Caller handles can predate a later broadening to all services.
    let first = t.create().await;
    t.check(&first, std::slice::from_ref(&t.f.service));
    t.unrestricted().await;
    let next = t.replace_all().await;
    let raw = first["binding_id"].as_str().unwrap();
    assert_eq!(
        read(t.rotate(raw, Some(&t.key)).await, 400).await["error"],
        "invalid_grant"
    );
    let fresh = t.create().await;
    assert_eq!(fresh["services"], json!([next]));
    t.check_named(&fresh, &[next], "replacement");
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_keeps_the_apps_existing_key_and_its_original_service() {
    let t = Box::pin(Case::new()).await;
    let first = t.create().await;
    let token = first["access_token"].as_str().unwrap();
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
    let made = read(
        t.bearer(
            token,
            "/api/v1/api-keys",
            json!({
                "name":"Running Sandbox","scopes":"proxy read","allowed_service_ids":[t.f.service],
                "allow_all_services":false,"allow_all_nodes":false,"allowed_node_ids":[],
                "scope_plan_digest":plan["normalized_grant_digest"]
            }),
        )
        .await,
        200,
    )
    .await;
    let secret = made["full_key"].as_str().unwrap();
    let (_, before, _) = key_service::validate_api_key(&t.f.db, secret)
        .await
        .unwrap();
    assert_eq!(before.client_ownership.unwrap().client_id, t.f.client.id);
    t.unrestricted().await;
    let next = t.replace_all().await;
    let (_, after, _) = key_service::validate_api_key(&t.f.db, secret)
        .await
        .unwrap();
    assert_eq!(after.id, before.id);
    assert!(!after.allow_all_services);
    assert_eq!(
        after.allowed_service_ids,
        std::slice::from_ref(&t.f.service)
    );
    assert!(!after.allowed_service_ids.contains(&next));
    key_service::delete_api_key(&t.f.db, &t.f.user, &after.id)
        .await
        .unwrap();
    assert!(
        key_service::validate_api_key(&t.f.db, secret)
            .await
            .is_err()
    );
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn binding_and_exchange_traces_exclude_identity_handle_proof_and_both_tokens() {
    use tracing::instrument::WithSubscriber;
    let t = Box::pin(Case::new()).await;
    t.unrestricted().await;
    let (next, identity) = t.replace_and_notify().await;
    let headers = t.headers(Some(&t.key), "POST", CREATE);
    let proof = headers["dpop"].to_str().unwrap().to_owned();
    let capture = tempfile::NamedTempFile::new().unwrap();
    let writer = capture.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.try_clone().unwrap())
        .finish();
    let (first, second) = async {
        tracing::info!("begin captured exchange");
        let first = read(
            t.send(
                "POST",
                CREATE,
                headers,
                json!({"subject_token_type":IDENTITY,"subject_token":identity}),
            )
            .await,
            201,
        )
        .await;
        assert_eq!(first["services"], json!([next]));
        let handle = first["binding_id"].as_str().unwrap();
        let second = read(t.rotate(handle, Some(&t.key)).await, 200).await;
        let refusal = read(t.post(IDENTITY, &identity).await, 409).await;
        assert_eq!(refusal, json!({"error":"proof_used"}));
        (first, second)
    }
    .with_subscriber(subscriber)
    .await;
    let logs = std::fs::read_to_string(capture.path()).unwrap();
    assert!(logs.contains("begin captured exchange"));
    assert!(!logs.contains(first["binding_id"].as_str().unwrap()));
    for jwt in [
        identity.as_str(),
        proof.as_str(),
        first["access_token"].as_str().unwrap(),
        second["access_token"].as_str().unwrap(),
    ] {
        for part in jwt.split('.') {
            assert!(!logs.contains(part));
        }
    }
    t.f.db.drop().await.unwrap();
}
