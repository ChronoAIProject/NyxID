use super::*;
use crate::handlers::credential_record_fixtures::KeySecret;
use wiremock::matchers::{bearer_token, method, path};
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

    async fn launch(&self) -> (String, HeaderMap) {
        let (headers, Json(response)) = initiate_oauth_connect(
            State(self.app.clone()),
            crate::test_utils::test_auth_user(&self.owner),
            Path(self.provider.clone()),
            Query(OAuthInitiateQuery {
                flow: Some("cc".into()),
                key_id: Some(self.service.clone()),
                scope_override: Some(format!("{SCOPES} media.write media")),
                ..Default::default()
            }),
        )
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
        let mut request = HeaderMap::new();
        let cookie = headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        request.insert(header::COOKIE, cookie.parse().unwrap());
        (state, request)
    }

    async fn finish(&self, (state, headers): (String, HeaderMap), deny: bool) -> String {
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
        redirect_query_param(&redirect_location(response), "status").unwrap()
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
    assert!(key.connection_id.is_some());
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
            Query(OAuthInitiateQuery {
                flow: Some("cc".into()),
                key_id: Some(f.service.clone()),
                scope_override: Some(requested),
                ..Default::default()
            }),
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
