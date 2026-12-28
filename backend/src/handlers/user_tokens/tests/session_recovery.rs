use super::*;
use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use std::net::SocketAddr;
use tower::ServiceExt;

#[tokio::test]
async fn foreign_cookie_stages_despite_launch_proof_then_only_initiator_can_finish_once() {
    let db = crate::test_utils::connect_transaction_test_database("lost_session").await;
    let mut state = test_app_state(db.clone());
    state.config.browser_sso.cookie_namespace = Some("stage".into());
    let owner = Uuid::new_v4().to_string();
    let wrong = Uuid::new_v4().to_string();
    let provider_id = Uuid::new_v4().to_string();
    let state_id = Uuid::new_v4().to_string();
    let key_id = Uuid::new_v4().to_string();
    let (token_url, server) = spawn_oauth_token_server().await;
    let mut provider = test_provider_config(&provider_id);
    provider.token_url = Some(token_url);
    set_provider_client(
        &state.encryption_keys,
        &mut provider,
        "client",
        Some("secret"),
    )
    .await;
    db.collection(PROVIDER_CONFIGS)
        .insert_one(provider)
        .await
        .unwrap();
    db.collection(USERS)
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    db.collection(USER_API_KEYS)
        .insert_one(test_pending_oauth_api_key(&key_id, &owner, &provider_id))
        .await
        .unwrap();
    let rows = db.collection::<OAuthState>(OAUTH_STATES);
    rows.insert_one(test_oauth_state(&state_id, &owner, &provider_id))
        .await
        .unwrap();
    let launch = connector_launch_service::cookie_name(&state_id);
    let request = Request::get(format!(
        "/api/v1/providers/callback?state={state_id}&code=provider-code"
    ))
    .extension(ConnectInfo("127.0.0.1:1234".parse::<SocketAddr>().unwrap()))
    .header(
        header::COOKIE,
        format!("nyx_session=foreign; stage_{launch}=test-launch-proof"),
    )
    .body(Body::empty())
    .unwrap();
    let app = crate::app_router::build(state.clone());
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(
        response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .starts_with(&format!("stage_{launch}=;"))
    );
    let location = redirect_location(response);
    let id = location
        .strip_prefix("http://localhost:3000/connector-continuation/")
        .and_then(|value| value.strip_suffix("?recover=1"))
        .unwrap();
    assert!(Uuid::parse_str(id).is_ok());
    let saved = rows
        .find_one(doc! {"_id": &state_id})
        .await
        .unwrap()
        .unwrap();
    assert!(!saved.consumed);
    let pending = saved.pending_callback.unwrap();
    assert_eq!(pending.id, id);
    assert_ne!(pending.encrypted_code, "provider-code");
    assert_eq!(get_api_key(&db, &key_id).await.status, "pending_auth");
    let preview = |user: &str| {
        preview_connector_continuation(
            State(state.clone()),
            crate::test_utils::test_auth_user(user),
            Path(id.to_string()),
        )
    };
    assert!(matches!(preview(&wrong).await, Err(AppError::NotFound(_))));
    assert_eq!(preview(&owner).await.unwrap().0.provider, "GitHub");
    let confirm = |cookie: &str, site: &str| {
        let request = Request::post(format!(
            "/api/v1/providers/callback/continuation/{id}/confirm"
        ))
        .extension(ConnectInfo("127.0.0.1:1234".parse::<SocketAddr>().unwrap()))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, "null")
        .header("sec-fetch-site", site)
        .header("sec-fetch-mode", "navigate")
        .header("sec-fetch-dest", "document")
        .body(Body::from("confirm=true"))
        .unwrap();
        app.clone().oneshot(request)
    };
    // Session lost between preview and submit. No code exchange or consumption.
    let expired = confirm("stage_nyx_session=expired", "same-origin")
        .await
        .unwrap();
    assert_eq!(expired.headers()[header::REFERRER_POLICY], "no-referrer");
    assert_eq!(redirect_location(expired), location);
    db.collection(USERS)
        .insert_one(test_user(&wrong, UserType::Person))
        .await
        .unwrap();
    let mut cookie = String::new();
    for user in [&wrong, &owner] {
        let issued = crate::services::token_service::create_browser_session(
            &db, user, None, None, None, true, None, false,
        )
        .await
        .unwrap();
        cookie = format!(
            "nyx_session=foreign; stage_nyx_session={}",
            issued.session_token
        );
        if user == &wrong {
            assert!(
                redirect_location(confirm(&cookie, "same-origin").await.unwrap())
                    .ends_with("/unavailable?recover=1")
            );
        }
    }
    assert_eq!(
        confirm(&cookie, "same-site").await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(get_api_key(&db, &key_id).await.status, "pending_auth");
    let result = confirm(&cookie, "same-origin").await.unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(result.headers()[header::CACHE_CONTROL], "no-store");
    let html = axum::body::to_bytes(result.into_body(), 16384)
        .await
        .unwrap();
    assert!(
        std::str::from_utf8(&html)
            .unwrap()
            .contains("/providers/callback?status=success")
    );
    assert_eq!(get_api_key(&db, &key_id).await.status, "active");
    assert!(
        redirect_location(confirm(&cookie, "same-origin").await.unwrap())
            .ends_with("/unavailable?recover=1")
    );
    server.abort();
}

#[tokio::test]
async fn post_with_proof_waits_for_lax_session_and_expired_web_state_offers_restart() {
    let db = crate::test_utils::connect_transaction_test_database("lost_post").await;
    let mut state = test_app_state(db.clone());
    state.config.browser_sso.cookie_namespace = Some("stage".into());
    let owner = Uuid::new_v4().to_string();
    let rows = db.collection::<OAuthState>(OAUTH_STATES);
    for expired in [false, true] {
        let id = Uuid::new_v4().to_string();
        let mut oauth = test_oauth_state(&id, &owner, &Uuid::new_v4().to_string());
        if expired {
            oauth.expires_at = Utc::now() - Duration::minutes(1);
        }
        rows.insert_one(oauth).await.unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!(
                "{}=test-launch-proof",
                connector_launch_service::cookie_name(&id)
            )
            .parse()
            .unwrap(),
        );
        let response = connector_callback_response(
            state.clone(),
            None,
            GenericOAuthCallbackQuery {
                code: Some("provider-code".into()),
                state: Some(id.clone()),
                error: None,
                error_description: None,
            },
            &headers,
            true,
        )
        .await;
        if expired {
            assert!(
                redirect_location(response)
                    .ends_with("/connector-continuation/unavailable?recover=1")
            );
            continue;
        }
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let location = redirect_location(response);
        assert!(location.ends_with("/resume"));
        let pending = location.rsplit('/').nth(1).unwrap();
        let result = resume_connector_continuation(
            State(state.clone()),
            OptionalAuthUser(None),
            Path(pending.to_owned()),
            headers,
        )
        .await
        .unwrap();
        assert!(
            redirect_location(result)
                .ends_with(&format!("/connector-continuation/{pending}?recover=1"))
        );
        assert!(
            connector_launch_service::preview(&db, pending, &owner)
                .await
                .is_ok()
        );
    }
}
