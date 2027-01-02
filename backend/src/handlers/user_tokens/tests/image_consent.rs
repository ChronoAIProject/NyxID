use super::*;
use crate::handlers::credential_record_fixtures::KeySecret;
use wiremock::matchers::{bearer_token, body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SCOPES: &str = "tweet.read users.read tweet.write offline.access media";

struct Fixture {
    app: AppState,
    owner: String,
    provider: String,
    service: String,
    key: UserApiKey,
    server: MockServer,
}

impl Fixture {
    async fn new(legacy: bool) -> Self {
        let db = crate::test_utils::connect_transaction_test_database("image_consent").await;
        let app = test_app_state(db.clone());
        let owner = Uuid::new_v4().to_string();
        let provider = Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        let server = MockServer::start().await;
        let mut config = test_provider_config(&provider);
        config.authorization_url = Some(format!("{}/authorize", server.uri()));
        config.slug = "twitter".into();
        config.supports_pkce = true;
        config.default_scopes = Some(vec!["dm.write".into(), "media.write".into()]);
        config.token_url = Some(format!("{}/token", server.uri()));
        set_provider_client(&app.encryption_keys, &mut config, "client", Some("secret")).await;
        db.collection(PROVIDER_CONFIGS)
            .insert_one(config)
            .await
            .unwrap();
        let (service, id) = insert_failed_oauth_service(&db, &owner, &provider).await;
        let mut key = get_api_key(&db, &id).await;
        key.status = "active".into();
        key.error_message = None;
        key.token_scopes = Some("tweet.read users.read tweet.write offline.access".into());
        let field = "refresh_token_encrypted";
        key.refresh_token_encrypted = Some(
            credential_record_service::encrypt(
                &app.encryption_keys,
                USER_API_KEYS,
                &key.id,
                &owner,
                field,
                b"refresh",
            )
            .await
            .unwrap(),
        );
        credential_record_service::mark_version(
            &mut key.secret_context_versions,
            &app.encryption_keys,
            field,
        );
        if legacy {
            key.connection_id = None;
        }
        KeySecret::AccessToken
            .set(&app.encryption_keys, &mut key, b"original")
            .await;
        db.collection::<UserApiKey>(USER_API_KEYS)
            .replace_one(doc! {"_id": &id}, &key)
            .await
            .unwrap();
        let fixture = Self {
            app,
            owner,
            provider,
            service,
            key,
            server,
        };
        fixture
            .account("original", serde_json::json!({"data":{"id":"42"}}))
            .await;
        fixture
    }

    async fn account(&self, token: &str, body: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path("/2/users/me"))
            .and(bearer_token(token))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.server)
            .await;
    }

    fn image_query(&self, scopes: &str) -> Query<OAuthInitiateQuery> {
        Query(serde_json::from_value(serde_json::json!({
            "flow": "cc", "key_id": self.service, "scope_override": scopes, "allow_images": true,
        })).unwrap())
    }

    async fn start(
        &self,
        query: Query<OAuthInitiateQuery>,
    ) -> AppResult<(HeaderMap, Json<OAuthInitiateResponse>)> {
        initiate_oauth_connect(
            State(self.app.clone()),
            crate::test_utils::test_auth_user(&self.owner),
            Path(self.provider.clone()),
            query,
        )
        .await
    }

    async fn launch(&self) -> (String, HeaderMap) {
        let (headers, Json(response)) = self
            .start(self.image_query(&format!("{SCOPES} media.write media")))
            .await
            .unwrap();
        let url = &response.authorization_url;
        assert_eq!(
            redirect_query_param(url, "code_challenge_method").as_deref(),
            Some("S256")
        );
        let scope = redirect_query_param(url, "scope").unwrap();
        assert_eq!(scope.split_whitespace().count(), 5);
        assert!(
            SCOPES
                .split_whitespace()
                .all(|s| scope.split_whitespace().any(|g| g == s))
        );
        let state = redirect_query_param(url, "state").unwrap();
        assert_eq!(
            user_token_service::chat_attempt_nonce_from_state(&state),
            response.attempt_nonce.as_deref()
        );
        assert!(state.starts_with("2cc_"));
        (state, Self::cookie(headers))
    }

    async fn ordinary_reconnect(&self) -> (String, HeaderMap) {
        let (headers, Json(response)) = self
            .start(Query(OAuthInitiateQuery {
                key_id: Some(self.service.clone()),
                scope_override: self.key.token_scopes.clone(),
                ..Default::default()
            }))
            .await
            .unwrap();
        (
            redirect_query_param(&response.authorization_url, "state").unwrap(),
            Fixture::cookie(headers),
        )
    }

    fn cookie(headers: HeaderMap) -> HeaderMap {
        let mut request = HeaderMap::new();
        let cookie = headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        request.insert(header::COOKIE, cookie.parse().unwrap());
        request
    }

    async fn finish(&self, launch: (String, HeaderMap), deny: bool) -> String {
        redirect_query_param(&self.callback(launch, deny).await, "status").unwrap()
    }

    async fn callback(&self, (state, headers): (String, HeaderMap), deny: bool) -> String {
        let response = generic_oauth_callback_with_headers(
            self.app.clone(),
            Some(crate::test_utils::test_auth_user(&self.owner)),
            GenericOAuthCallbackQuery {
                code: (!deny).then(|| "code".into()),
                state: Some(state),
                error: deny.then(|| "access_denied".into()),
                error_description: None,
            },
            &headers,
        )
        .await;
        redirect_location(response)
    }

    async fn grant(&self, scope: Option<&str>, account: serde_json::Value) {
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token":"replacement", "scope":scope, "expires_in":3600
            })))
            .mount(&self.server)
            .await;
        self.account("replacement", account).await;
    }

    async fn assert_recorded_media(&self, scope: &str) {
        use crate::models::service_change_event::{COLLECTION_NAME, ServiceChangeEvent};
        let event = self
            .app
            .db
            .collection::<ServiceChangeEvent>(COLLECTION_NAME)
            .find_one(doc! {"service_id": &self.service, "changes.field": "token_scopes"})
            .await
            .unwrap()
            .unwrap();
        let change = event
            .changes
            .iter()
            .find(|c| c.field == "token_scopes")
            .unwrap();
        assert!(
            change
                .after
                .as_ref()
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == scope)
        );
    }

    async fn current(&self) -> UserApiKey {
        get_api_key(&self.app.db, &self.key.id).await
    }
}

#[tokio::test]
async fn upgrades_only_one_legacy_key_and_preserves_refresh() {
    let f = Fixture::new(true).await;
    let mut sibling = f.key.clone();
    sibling.id = Uuid::new_v4().to_string();
    sibling.refresh_token_encrypted = None;
    sibling.secret_context_versions.clear();
    KeySecret::AccessToken
        .set(&f.app.encryption_keys, &mut sibling, b"sibling")
        .await;
    f.app
        .db
        .collection::<UserApiKey>(USER_API_KEYS)
        .insert_one(&sibling)
        .await
        .unwrap();
    f.grant(
        Some("tweet.write users.read tweet.read offline.access media.write"),
        serde_json::json!({"data":{"id":"42"}}),
    )
    .await;
    let launched = f.launch().await;
    assert!(f.current().await.connection_id.is_none());
    assert_eq!(f.finish(launched, false).await, "complete");
    let key = f.current().await;
    f.assert_recorded_media("media.write").await;
    assert!(key.connection_id.is_some());
    let requests = f.server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/2/users/me")
            .count(),
        2
    );
    assert_eq!(key.credential_epoch, f.key.credential_epoch + 1);
    assert_ne!(key.access_token_encrypted, f.key.access_token_encrypted);
    assert_eq!(key.refresh_token_encrypted, f.key.refresh_token_encrypted);
    assert_eq!(
        bson::to_document(&get_api_key(&f.app.db, &sibling.id).await).unwrap(),
        bson::to_document(&sibling).unwrap()
    );
    assert_eq!(
        f.app
            .db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn denial_partial_or_unknown_grant_and_wrong_account_preserve_text() {
    for (deny, scope, account) in [
        (true, Some(SCOPES), serde_json::json!({"data":{"id":"42"}})),
        (false, None, serde_json::json!({"data":{"id":"42"}})),
        (
            false,
            Some("tweet.read users.read tweet.write offline.access"),
            serde_json::json!({"data":{"id":"42"}}),
        ),
        (
            false,
            Some("tweet.read users.read tweet.write offline.access media dm.write"),
            serde_json::json!({"data":{"id":"42"}}),
        ),
        (
            false,
            Some("tweet.read tweet.write users.read media"),
            serde_json::json!({"data":{"id":"42"}}),
        ),
        (false, Some(SCOPES), serde_json::json!({"data":{"id":"43"}})),
        (
            false,
            Some(SCOPES),
            serde_json::json!({"data":{"id":"42"},"errors":[{}]}),
        ),
    ] {
        let f = Fixture::new(deny).await;
        f.grant(scope, account).await;
        let launch = f.launch().await;
        assert_eq!(f.finish(launch, deny).await, "error");
        assert_eq!(
            bson::to_document(&f.current().await).unwrap(),
            bson::to_document(&f.key).unwrap()
        );
    }
}

#[tokio::test]
async fn image_consent_requires_the_personal_owner_and_exact_scope_union() {
    let f = Fixture::new(false).await;
    for (user, requested) in [
        (test_auth_user(), SCOPES.to_owned()),
        (
            crate::test_utils::test_auth_user(&f.owner),
            format!("{SCOPES} dm.write"),
        ),
    ] {
        let result = initiate_oauth_connect(
            State(f.app.clone()),
            user,
            Path(f.provider.clone()),
            f.image_query(&requested),
        )
        .await;
        assert!(result.is_err());
        assert!(f.current().await.oauth_attempt_nonce.is_none());
    }
}

#[tokio::test]
async fn only_current_attempt_can_swap_and_old_writer_cannot_install() {
    let f = Fixture::new(false).await;
    f.grant(Some(SCOPES), serde_json::json!({"data":{"id":"42"}}))
        .await;
    let (a, b) = tokio::join!(f.launch(), f.launch());
    let (first, second) = if f.current().await.oauth_attempt_nonce.as_deref() == Some(b.0.as_str())
    {
        (a, b)
    } else {
        (b, a)
    };
    let nonce = user_token_service::chat_attempt_nonce_from_state(&second.0).unwrap();
    assert!(
        !user_api_key_service::write_chat_oauth_tokens_to_key(
            &f.app.db,
            &f.app.encryption_keys,
            f.key.connection_id.as_deref().unwrap(),
            nonce,
            "old-server",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap()
    );
    let (stale, current) = tokio::join!(f.finish(first, false), f.finish(second, false));
    assert_eq!(stale, "error");
    assert_eq!(current, "complete");
    f.assert_recorded_media("media").await;
    let key = f.current().await;
    assert_eq!(key.connection_id, f.key.connection_id);
    assert_eq!(key.credential_epoch, f.key.credential_epoch + 1);
}

#[tokio::test]
async fn changed_service_app_or_credential_rejects_callback() {
    for change in ["credential", "service", "app"] {
        let f = Fixture::new(false).await;
        f.grant(Some(SCOPES), serde_json::json!({"data":{"id":"42"}}))
            .await;
        let launch = f.launch().await;
        match change {
            "service" => {
                f.app
                    .db
                    .collection::<bson::Document>(USER_SERVICES)
                    .update_one(doc! {"_id":&f.service}, doc! {"$unset":{"api_key_id":""}})
                    .await
                    .unwrap();
            }
            "app" => {
                let providers = f.app.db.collection::<ProviderConfig>(PROVIDER_CONFIGS);
                let mut provider = providers
                    .find_one(doc! {"_id":&f.provider})
                    .await
                    .unwrap()
                    .unwrap();
                set_provider_client(
                    &f.app.encryption_keys,
                    &mut provider,
                    "other",
                    Some("secret"),
                )
                .await;
                providers
                    .replace_one(doc! {"_id":&f.provider}, provider)
                    .await
                    .unwrap();
            }
            _ => {
                f.app
                    .db
                    .collection::<UserApiKey>(USER_API_KEYS)
                    .update_one(doc! {"_id":&f.key.id}, doc! {"$inc":{"credential_epoch":1}})
                    .await
                    .unwrap();
            }
        }
        assert_eq!(f.finish(launch, false).await, "error");
        assert_eq!(
            f.current().await.access_token_encrypted,
            f.key.access_token_encrypted
        );
    }
}

#[tokio::test]
async fn chat_reconnect_with_media_and_other_permissions_keeps_legacy_callback() {
    for scopes in [
        "tweet.read users.read tweet.write offline.access media.write",
        "tweet.read users.read tweet.write offline.access media.write like.read",
    ] {
        let f = Fixture::new(false).await;
        let (headers, Json(response)) = f
            .start(Query(OAuthInitiateQuery {
                flow: Some("cc".into()),
                key_id: Some(f.service.clone()),
                scope_override: Some(scopes.into()),
                ..Default::default()
            }))
            .await
            .unwrap();
        let state = redirect_query_param(&response.authorization_url, "state").unwrap();
        assert!(state.starts_with("1cc_"));
        assert_eq!(
            redirect_query_param(&response.authorization_url, "scope").as_deref(),
            Some(scopes)
        );
        assert_eq!(
            f.current().await.oauth_attempt_nonce,
            response.attempt_nonce
        );
        f.app
            .db
            .collection::<bson::Document>(OAUTH_STATES)
            .update_one(doc! {"_id": &state}, doc! {"$unset": {"image_consent": ""}})
            .await
            .unwrap();
        f.grant(Some(scopes), serde_json::json!({})).await;
        assert_eq!(
            f.finish((state, Fixture::cookie(headers)), false).await,
            "complete"
        );
        assert_eq!(f.current().await.token_scopes.as_deref(), Some(scopes));
        assert!(
            f.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.url.path() == "/token")
        );
    }
}

#[tokio::test]
async fn organization_admin_can_reconnect_with_media_without_image_consent() {
    let f = Fixture::new(false).await;
    let admin = Uuid::new_v4().to_string();
    f.app
        .db
        .collection(USERS)
        .replace_one(doc! {"_id": &f.owner}, test_user(&f.owner, UserType::Org))
        .await
        .unwrap();
    f.app
        .db
        .collection(ORG_MEMBERSHIPS)
        .insert_one(test_membership(
            &f.owner,
            &admin,
            crate::models::org_membership::OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
    let (_, Json(response)) = initiate_oauth_connect(
        State(f.app.clone()),
        crate::test_utils::test_auth_user(&admin),
        Path(f.provider.clone()),
        Query(OAuthInitiateQuery {
            flow: Some("cc".into()),
            key_id: Some(f.service.clone()),
            target_org_id: Some(f.owner.clone()),
            scope_override: Some("tweet.read media.write".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    assert!(
        redirect_query_param(&response.authorization_url, "state")
            .unwrap()
            .starts_with("1cc_")
    );
    assert!(f.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn only_existing_text_grants_can_add_media() {
    let f = Fixture::new(false).await;
    for grant in [
        None,
        Some(" "),
        Some("tweet.read users.read"),
        Some("tweet.write users.read"),
        Some("tweet.read tweet.write"),
        Some("tweet.read tweet.write users.read media.write"),
    ] {
        f.app
            .db
            .collection::<UserApiKey>(USER_API_KEYS)
            .update_one(
                doc! {"_id": &f.key.id},
                doc! {"$set":{"token_scopes": grant}},
            )
            .await
            .unwrap();
        let result = f
            .start(f.image_query("tweet.read tweet.write users.read media"))
            .await;
        assert!(
            matches!(result, Err(AppError::BadRequest(reason)) if reason.contains("reconnect"))
        );
        assert!(f.current().await.oauth_attempt_nonce.is_none());
    }
    assert!(f.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn expired_image_connection_refreshes_before_the_only_account_lookup() {
    for legacy in [true, false] {
        let f = Fixture::new(legacy).await;
        let expired = Utc::now() - Duration::hours(1);
        f.app
            .db
            .collection::<UserApiKey>(USER_API_KEYS)
            .update_one(
                doc! {"_id": &f.key.id},
                doc! {"$set": {"expires_at": bson::DateTime::from_chrono(expired)}},
            )
            .await
            .unwrap();
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token":"renewed","expires_in":3600,"refresh_token":"rotated"
            })))
            .mount(&f.server)
            .await;
        f.account("renewed", serde_json::json!({"data":{"id":"42"}}))
            .await;
        let launch = f.launch().await;
        let requests = f.server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].url.path(), "/token");
        assert_eq!(requests[1].headers["authorization"], "Bearer renewed");
        let refreshed = f.current().await;
        assert_eq!(refreshed.connection_id, f.key.connection_id);
        assert_ne!(
            refreshed.refresh_token_encrypted,
            f.key.refresh_token_encrypted
        );
        f.grant(Some(SCOPES), serde_json::json!({"data":{"id":"42"}}))
            .await;
        assert_eq!(f.finish(launch, false).await, "complete");
        let updated = f.current().await;
        assert_eq!(
            updated.refresh_token_encrypted,
            refreshed.refresh_token_encrypted
        );
        assert!(updated.connection_id.is_some());
    }
}

#[tokio::test]
async fn image_launch_limit_is_shared_and_returns_a_retry_time_before_account_lookup() {
    let f = Fixture::new(false).await;
    for _ in 0..10 {
        f.launch().await;
    }
    let result = initiate_oauth_connect(
        State(test_app_state(f.app.db.clone())),
        crate::test_utils::test_auth_user(&f.owner),
        Path(f.provider.clone()),
        f.image_query(SCOPES),
    )
    .await;
    let Err(error) = result else {
        panic!("expected rate limit")
    };
    let response = error.into_response();
    assert_eq!(response.status(), 429);
    let wait = response.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!((1..=3600).contains(&wait));
    assert_eq!(f.server.received_requests().await.unwrap().len(), 10);
}

#[tokio::test]
async fn ordinary_reconnect_and_image_consent_cannot_overwrite_each_other() {
    for image_first in [true, false] {
        let f = Fixture::new(false).await;
        let ordinary = f.ordinary_reconnect().await;
        let image = f.launch().await;
        let scopes = if image_first {
            Some(SCOPES)
        } else {
            f.key.token_scopes.as_deref()
        };
        f.grant(scopes, serde_json::json!({"data":{"id":"42"}}))
            .await;
        let late = if image_first {
            assert_eq!(f.finish(image, false).await, "complete");
            ordinary
        } else {
            assert_eq!(f.finish(ordinary, false).await, "success");
            image
        };
        let before = f.current().await;
        let location = f.callback(late, false).await;
        assert_eq!(
            redirect_query_param(&location, "status").as_deref(),
            Some("error")
        );
        if image_first {
            assert_eq!(
                redirect_query_param(&location, "message").as_deref(),
                Some("Invalid or expired OAuth state")
            );
        }
        assert_eq!(before.token_scopes.as_deref(), scopes);
        assert_eq!(
            bson::to_document(&before).unwrap(),
            bson::to_document(&f.current().await).unwrap()
        );
        assert_eq!(
            f.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.url.path() == "/token")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn image_consent_invalidates_an_already_claimed_reconnect() {
    let f = Fixture::new(false).await;
    let (id, _) = f.ordinary_reconnect().await;
    let claimed = f
        .app
        .db
        .collection::<OAuthState>(OAUTH_STATES)
        .find_one_and_update(doc! {"_id":id}, doc! {"$set":{"consumed":true}})
        .await
        .unwrap()
        .unwrap();
    f.grant(Some(SCOPES), serde_json::json!({"data":{"id":"42"}}))
        .await;
    assert_eq!(f.finish(f.launch().await, false).await, "complete");
    let before = f.current().await;
    f.server.reset().await;
    f.grant(
        f.key.token_scopes.as_deref(),
        serde_json::json!({"data":{"id":"42"}}),
    )
    .await;
    let result = user_token_service::complete_claimed_oauth_callback(
        &f.app.db,
        &f.app.encryption_keys,
        &f.app.config.base_url,
        "code",
        &claimed,
    )
    .await;
    assert!(
        matches!(result, Err(AppError::BadRequest(message)) if message.contains("Invalid or expired"))
    );
    assert_eq!(
        bson::to_document(&before).unwrap(),
        bson::to_document(&f.current().await).unwrap()
    );
}

async fn idle_shared_connections() -> (Fixture, String, String) {
    let f = Fixture::new(true).await;
    let db = &f.app.db;
    let (service, key) = insert_failed_oauth_service(db, &f.owner, &f.provider).await;
    db.collection::<UserApiKey>(USER_API_KEYS)
        .update_one(
            doc! {"_id": &key},
            doc! {"$set": {"connection_id": null, "status":"active"}},
        )
        .await
        .unwrap();
    let mut token = test_provider_token(&Uuid::new_v4().to_string(), &f.owner, &f.provider);
    token.expires_at = Some(Utc::now() - Duration::hours(1));
    token.token_scopes.clone_from(&f.key.token_scopes);
    set_provider_tokens(&f.app.encryption_keys, &mut token, "original", "refresh").await;
    db.collection(USER_PROVIDER_TOKENS)
        .insert_one(token)
        .await
        .unwrap();
    user_api_key_service::sync_refreshed_provider_token_to_api_keys(
        db,
        &f.app.encryption_keys,
        &f.owner,
        &f.provider,
    )
    .await
    .unwrap();
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token":"renewed", "refresh_token":"rotated", "expires_in":3600
        })))
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(serde_json::json!({"error":"invalid_grant"})),
        )
        .mount(&f.server)
        .await;
    f.account("renewed", serde_json::json!({"data":{"id":"42"}}))
        .await;
    (f, service, key)
}

async fn assert_text_access(f: &Fixture, id: &str) {
    let key = get_api_key(&f.app.db, id).await;
    assert_eq!(key.status, "active");
    assert_eq!(key.token_scopes, f.key.token_scopes);
    assert!(key.connection_id.is_none());
    assert!(key.expires_at.unwrap() > Utc::now());
    let record = credential_record_service::CredentialRecord::key(&key);
    let access = record
        .text(
            &f.app.encryption_keys,
            "access_token_encrypted",
            key.access_token_encrypted.as_deref().unwrap(),
        )
        .await
        .unwrap();
    assert!(access.as_str() == "renewed");
    let refresh = record
        .text(
            &f.app.encryption_keys,
            "refresh_token_encrypted",
            key.refresh_token_encrypted.as_deref().unwrap(),
        )
        .await
        .unwrap();
    assert!(refresh.as_str() == "rotated");
}

#[tokio::test]
async fn shared_refresh_keeps_both_idle_connections_usable_after_denial() {
    let (mut f, second_service, second_key) = idle_shared_connections().await;
    assert_eq!(f.finish(f.launch().await, true).await, "error");
    f.service = second_service;
    assert_eq!(f.finish(f.launch().await, true).await, "error");
    assert_text_access(&f, &f.key.id).await;
    assert_text_access(&f, &second_key).await;
    assert_eq!(f.server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn newer_shared_token_is_used_without_replaying_an_old_refresh() {
    let (f, _, second_key) = idle_shared_connections().await;
    user_token_service::get_active_token(
        &f.app.db,
        &f.app.encryption_keys,
        &f.owner,
        &f.provider,
        None,
    )
    .await
    .unwrap();
    assert!(f.current().await.expires_at.unwrap() < Utc::now());
    assert_eq!(f.finish(f.launch().await, true).await, "error");
    assert_text_access(&f, &f.key.id).await;
    assert_text_access(&f, &second_key).await;
    assert_eq!(f.server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn dead_shared_token_points_to_ordinary_reconnect_without_using_the_key_copy() {
    let (f, _, second_key) = idle_shared_connections().await;
    f.app
        .db
        .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
        .update_one(
            doc! {"user_id": &f.owner},
            doc! {"$set": {"status":"refresh_failed"}},
        )
        .await
        .unwrap();
    let result = f.start(f.image_query(SCOPES)).await;
    assert!(
        matches!(result, Err(AppError::BadRequest(reason)) if reason.contains("Choose Reconnect"))
    );
    assert!(f.server.received_requests().await.unwrap().is_empty());
    for id in [&f.key.id, &second_key] {
        assert_eq!(get_api_key(&f.app.db, id).await.status, "refresh_failed");
    }
}

#[tokio::test]
async fn refused_shared_refresh_lets_every_copy_reconnect() {
    let (f, _, second_key) = idle_shared_connections().await;
    f.server.reset().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(serde_json::json!({"error":"invalid_grant"})),
        )
        .mount(&f.server)
        .await;
    let result = f.start(f.image_query(SCOPES)).await;
    assert!(
        matches!(result, Err(AppError::BadRequest(reason)) if reason.contains("Choose Reconnect"))
    );
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    for id in [&f.key.id, &second_key] {
        assert_eq!(get_api_key(&f.app.db, id).await.status, "refresh_failed");
    }
}

#[tokio::test]
async fn shared_upgrade_requires_independent_refresh_and_both_keys_can_renew() {
    let (f, _, sibling) = idle_shared_connections().await;
    let first = f.launch().await;
    f.server.reset().await;
    f.grant(Some(SCOPES), serde_json::json!({"data":{"id":"42"}}))
        .await;
    let location = f.callback(first, false).await;
    assert_eq!(
        redirect_query_param(&location, "code").as_deref(),
        Some("image_refresh_required")
    );
    assert_text_access(&f, &f.key.id).await;
    assert_text_access(&f, &sibling).await;

    f.server.reset().await;
    for access in ["renewed", "replacement"] {
        f.account(access, serde_json::json!({"data":{"id":"42"}}))
            .await;
    }
    Mock::given(method("POST")).and(path("/token")).and(body_string_contains("grant_type=authorization_code"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token":"replacement", "refresh_token":"independent", "scope":SCOPES, "expires_in":3600
        }))).expect(1).mount(&f.server).await;
    assert_eq!(f.finish(f.launch().await, false).await, "complete");
    let db = &f.app.db;
    let keys = &f.app.encryption_keys;
    let expired =
        doc! {"$set":{"expires_at":bson::DateTime::from_chrono(Utc::now()-Duration::hours(1))}};
    db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
        .update_one(doc! {"user_id":&f.owner}, expired.clone())
        .await
        .unwrap();
    db.collection::<UserApiKey>(USER_API_KEYS)
        .update_many(doc! {"user_id":&f.owner}, expired)
        .await
        .unwrap();
    for value in ["independent", "rotated"] {
        Mock::given(method("POST")).and(path("/token")).and(body_string_contains(format!("refresh_token={value}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token":format!("access-{value}"), "refresh_token":format!("next-{value}"), "expires_in":3600
            }))).expect(1).mount(&f.server).await;
    }
    user_token_service::refresh_user_api_key_in_place(db, keys, &f.current().await, None)
        .await
        .unwrap();
    user_token_service::get_active_token(db, keys, &f.owner, &f.provider, None)
        .await
        .unwrap();
    user_api_key_service::sync_refreshed_provider_token_to_api_keys(
        db,
        keys,
        &f.owner,
        &f.provider,
    )
    .await
    .unwrap();
    for (id, expected) in [
        (&f.key.id, Some(SCOPES)),
        (&sibling, f.key.token_scopes.as_deref()),
    ] {
        let key = get_api_key(db, id).await;
        assert_eq!(key.status, "active");
        assert!(key.expires_at.unwrap() > Utc::now());
        assert_eq!(key.token_scopes.as_deref(), expected);
    }
}
