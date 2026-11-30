use super::*;
use crate::models::{
    invite_code::{self, InviteCode},
    user::{self, User},
};
use bson::doc;
use nyxid_service_adapters::test_support::{ScriptedFixture, scripted_fixture};
use serde_json::{Value, json};

fn json_response(body: Value) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn app() -> AppState {
    let db = crate::test_utils::connect_transaction_test_database("social_invite").await;
    let mut state = crate::test_utils::test_app_state(db);
    state.config.google_client_id = Some("fixture".into());
    state.config.google_client_secret = Some("fixture".into());
    state.config.github_client_id = Some("fixture".into());
    state.config.github_client_secret = Some("fixture".into());
    state
}

// Exercise the production token, /user, /user/emails and userinfo requests on loopback.
async fn mock_provider(
    state: &mut AppState,
    provider: &str,
    profile: Value,
    emails: Value,
) -> [ScriptedFixture; 2] {
    let (token_host, profile_host, responses) = match provider {
        "github" => (
            "github.com",
            "api.github.com",
            vec![json_response(profile), json_response(emails)],
        ),
        "google" => (
            "oauth2.googleapis.com",
            "www.googleapis.com",
            vec![json_response(profile)],
        ),
        _ => unreachable!(),
    };
    let token = scripted_fixture(
        token_host,
        vec![json_response(json!({"access_token":"fixture"}))],
    )
    .await;
    let user = scripted_fixture(profile_host, responses).await;
    state.http_client = reqwest::Client::builder()
        .no_proxy()
        .resolve(token_host, token.address)
        .resolve(profile_host, user.address)
        .add_root_certificate(token.certificate.clone())
        .add_root_certificate(user.certificate.clone())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    [token, user]
}

struct Attempt {
    state: String,
    cookies: HeaderMap,
}

async fn start(state: &AppState, provider: &str, code: Option<&str>) -> Attempt {
    let (headers, url) = if let Some(code) = code {
        use axum::{
            body::{Body, to_bytes},
            http::Request,
        };
        use tower::ServiceExt;
        let (_, private) = crate::routes::build_router_with_state(state.clone());
        let response = private
            .with_state(state.clone())
            .oneshot(
                Request::post(format!("/api/v1/auth/social/{provider}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"invite_code":code}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let (parts, body) = response.into_parts();
        let body: Value = serde_json::from_slice(&to_bytes(body, 8192).await.unwrap()).unwrap();
        let url = body["authorization_url"].as_str().unwrap();
        assert!(!url.contains(code));
        assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
        assert!(
            parts
                .headers
                .get_all(header::SET_COOKIE)
                .iter()
                .all(|v| !v.to_str().unwrap().contains(code))
        );
        (parts.headers, url.to_owned())
    } else {
        let (_, headers, _) = authorize(
            State(state.clone()),
            None,
            Path(provider.into()),
            Query(AuthorizeQuery::default()),
            HeaderMap::new(),
        )
        .await
        .unwrap();
        let url = headers[header::LOCATION].to_str().unwrap().to_owned();
        (headers, url)
    };
    let url = url::Url::parse(&url).unwrap();
    let state = url
        .query_pairs()
        .find(|(key, _)| key == "state")
        .unwrap()
        .1
        .into_owned();
    // HTTP/2 may split cookie fields. The new reader only needs the state cookie.
    let mut cookies = HeaderMap::new();
    cookies.append(header::COOKIE, "theme=dark".parse().unwrap());
    let state_cookie = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|c| c.to_str().ok()?.split(';').next())
        .find(|c| c.starts_with("nyx_social_state="))
        .unwrap();
    cookies.append(header::COOKIE, state_cookie.parse().unwrap());
    Attempt { state, cookies }
}

async fn finish(state: &AppState, provider: &str, attempt: &Attempt) -> (bool, String, bool) {
    let result = callback(
        State(state.clone()),
        None,
        ConnectInfo("127.0.0.1:12345".parse().unwrap()),
        Path(provider.into()),
        Query(CallbackQuery {
            code: Some("fixture".into()),
            state: Some(attempt.state.clone()),
            error: None,
        }),
        attempt.cookies.clone(),
    )
    .await;
    let success = result.is_ok();
    let (_, headers, _) = result.unwrap_or_else(|redirect| redirect);
    let session = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .any(|h| h.to_str().unwrap().starts_with("nyx_session="));
    (
        success,
        headers[header::LOCATION].to_str().unwrap().to_owned(),
        session,
    )
}

fn github_profile(id: u64) -> Value {
    json!({"id": id, "login": "fixture", "email": null})
}

fn verified(email: &str) -> Value {
    json!([{"email": email, "primary": true, "verified": true}])
}

async fn stored(state: &AppState, id: &str) -> InviteCode {
    state
        .db
        .collection::<InviteCode>(invite_code::COLLECTION_NAME)
        .find_one(doc! {"_id": id})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn github_and_google_invite_registration_creates_a_session_and_redeems_once() {
    let mut state = app().await;
    let users = state.db.collection::<User>(user::COLLECTION_NAME);
    for (provider, profile) in [
        ("github", github_profile(42)),
        (
            "google",
            json!({"sub":"fixture","email":"Google@example.test","email_verified":true}),
        ),
    ] {
        let invite = invite_code_service::create_invite_code(&state.db, "admin", 2, None)
            .await
            .unwrap();
        let _peers = mock_provider(
            &mut state,
            provider,
            profile,
            verified("GitHub@example.test"),
        )
        .await;
        let attempt = start(&state, provider, Some(&invite.code)).await;
        if provider == "github" {
            let (_, url, _) = finish(&state, "google", &attempt).await;
            assert!(url.ends_with("error=social_auth_csrf"));
        }
        let (success, url, session) = finish(&state, provider, &attempt).await;
        assert!(success && session, "{url}");
        assert!(url.contains("/register?confirm_name="));
        let user = users
            .find_one(doc! {"email": format!("{provider}@example.test")})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user.invite_code_id.as_deref(), Some(invite.id.as_str()));
        assert_eq!(user.social_provider.as_deref(), Some(provider));
        let (_, url, session) = finish(&state, provider, &attempt).await;
        assert!(!session && url.ends_with("error=social_auth_csrf"));
        let row = stored(&state, &invite.id).await;
        assert_eq!(row.used_count, 1);
        assert_eq!(row.usages.len(), 1);
        assert_eq!(row.usages[0].user_id, user.id);
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn github_rejects_missing_unverified_and_unusable_email_before_redemption() {
    let mut state = app().await;
    let invite = invite_code_service::create_invite_code(&state.db, "admin", 1, None)
        .await
        .unwrap();
    for emails in [
        json!([]),
        json!([{"email":"unverified@example.test","primary":true,"verified":false}]),
        verified(" "),
        json!([{"primary":true,"verified":true}]),
    ] {
        let _peers = mock_provider(&mut state, "github", github_profile(1), emails).await;
        let attempt = start(&state, "github", Some(&invite.code)).await;
        let (success, url, session) = finish(&state, "github", &attempt).await;
        assert!(
            !success && !session && url.ends_with("error=social_auth_no_email"),
            "{url}"
        );
    }
    assert_eq!(stored(&state, &invite.id).await.used_count, 0);
    assert_eq!(
        state
            .db
            .collection::<User>(user::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn social_invite_distinguishes_invalid_exhausted_and_missing_codes_and_links_existing_email()
{
    let mut state = app().await;
    let invite = invite_code_service::create_invite_code(&state.db, "admin", 1, None)
        .await
        .unwrap();
    let _peers = mock_provider(
        &mut state,
        "google",
        json!({"sub":"first","email":"first@example.test","email_verified":true}),
        Value::Null,
    )
    .await;
    let first = start(&state, "google", Some(&invite.code)).await;
    assert!(finish(&state, "google", &first).await.0);
    for (code, expected) in [
        (Some("unknown"), "invite_code_invalid"),
        (Some(invite.code.as_str()), "invite_code_exhausted"),
        (None, "social_auth_registration_closed"),
    ] {
        let _peers = mock_provider(
            &mut state,
            "github",
            github_profile(2),
            verified("other@example.test"),
        )
        .await;
        let attempt = start(&state, "github", code).await;
        let (success, url, session) = finish(&state, "github", &attempt).await;
        assert!(!success && !session && url.ends_with(expected), "{url}");
    }
    let _peers = mock_provider(
        &mut state,
        "github",
        github_profile(3),
        json!([
            {"email":"unknown@example.test", "verified":false, "primary":true},
            {"email":"First@Example.Test", "verified":true, "primary":false}
        ]),
    )
    .await;
    let link = start(&state, "github", Some(&invite.code)).await;
    let (success, url, session) = finish(&state, "github", &link).await;
    assert!(success && session, "{url}");
    let users = state.db.collection::<User>(user::COLLECTION_NAME);
    assert_eq!(users.count_documents(doc! {}).await.unwrap(), 1);
    assert!(users.find_one(doc! {"email":"first@example.test","social_provider":"github", "social_provider_id":"3"}).await.unwrap().is_some());
    assert_eq!(stored(&state, &invite.id).await.used_count, 1);
    state.db.drop().await.unwrap();
}
