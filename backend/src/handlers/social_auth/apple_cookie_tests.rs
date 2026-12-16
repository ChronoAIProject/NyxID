//! Full Apple form POST with trusted local TLS, synthetic JWKS and real sessions.
//! Production endpoints, certificate checks and token verification stay intact.
use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
    response::Response,
};
use bson::doc;
use nyxid_service_adapters::test_support::scripted_fixture;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

fn json_response(body: Value) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

async fn send(
    app: &Router,
    method: &str,
    host: &str,
    path: &str,
    cookies: &str,
    body: String,
) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, host)
                .header(header::COOKIE, cookies)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .extension(ConnectInfo(
                    "127.0.0.1:23456".parse::<SocketAddr>().unwrap(),
                ))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn trusted_local_apple_post_creates_only_the_initiating_hosts_session() {
    for (host, trailing) in [
        ("signin.synthetic.test", false),
        ("other.synthetic.test", true),
    ] {
        let db = crate::test_utils::connect_test_database("apple_browser_hosts")
            .await
            .unwrap();
        // Serving startup seeds the RBAC roles required by authenticated /users/me.
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        let mut state = crate::test_utils::test_app_state(db.clone());
        let origin = format!("https://{host}");
        state.config.frontend_url = format!("{origin}{}", if trailing { "/" } else { "" });
        state.config.base_url = "https://api.synthetic.test".into();
        state.config.jwt_issuer = "https://issuer.synthetic.test".into();
        state.config.browser_sso.isolated_cookies = true;
        state.config.apple_client_id = Some("synthetic.apple.client".into());
        state.config.apple_team_id = Some("SYNTHETIC_TEAM".into());
        state.config.apple_key_id = Some("SYNTHETIC_KEY".into());
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let key_file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(key_file.path(), key.serialize_pem()).unwrap();
        state.config.apple_private_key_path = Some(key_file.path().to_str().unwrap().into());
        let user_id = uuid::Uuid::new_v4().to_string();
        let subject = format!("synthetic-apple-{}", uuid::Uuid::new_v4());
        let mut user =
            crate::test_utils::test_user(&user_id, crate::models::user::UserType::Person);
        user.social_provider = Some("apple".into());
        user.social_provider_id = Some(subject.clone());
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(&user)
            .await
            .unwrap();
        let (_, private) = crate::routes::build_router_with_state(state.clone());
        let start_app = private.with_state(state.clone());
        let destination = format!("{origin}/services?from=synthetic-apple");
        let started = send(
            &start_app,
            "GET",
            host,
            &format!(
                "/api/v1/auth/social/apple?return_to={}",
                urlencoding::encode(&destination)
            ),
            "",
            String::new(),
        )
        .await;
        assert!(started.status().is_redirection());
        let authorize =
            url::Url::parse(started.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let query: std::collections::HashMap<_, _> = authorize.query_pairs().into_owned().collect();
        let callback = format!("{origin}/api/v1/auth/social/apple/callback");
        assert_eq!(query["redirect_uri"], callback);
        assert_eq!(query["response_mode"], "form_post");
        let live_cookies: Vec<_> = started
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|c| c.to_str().unwrap())
            .filter(|c| !c.contains("Max-Age=0"))
            .collect();
        for cookie in &live_cookies {
            assert!(cookie.starts_with("__Host-"));
            assert!(
                cookie.contains("Secure")
                    && cookie.contains("HttpOnly")
                    && cookie.contains("Path=/")
            );
            assert!(cookie.contains("SameSite=None") && !cookie.contains("Domain="));
        }
        let cookies = live_cookies
            .iter()
            .map(|c| c.split(';').next().unwrap())
            .collect::<Vec<_>>()
            .join("; ");
        let signing = crate::test_utils::cached_test_jwt_keys();
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some(signing.kid.clone());
        let now = chrono::Utc::now().timestamp();
        let token = jsonwebtoken::encode(&header, &json!({
            "iss":"https://appleid.apple.com", "aud":"synthetic.apple.client", "sub":subject,
            "iat":now, "exp":now+120, "nonce":query["nonce"], "email":user.email, "email_verified":true,
        }), &signing.encoding).unwrap();
        let mut provider = scripted_fixture(
            "appleid.apple.com",
            vec![
                json_response(json!({"id_token":token})),
                json_response(json!({"keys":[crate::test_utils::cached_test_jwk()]})),
            ],
        )
        .await;
        state.http_client = provider
            .builder
            .take()
            .unwrap()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        state.jwks_cache = Arc::new(crate::crypto::jwks::JwksCache::new(
            state.http_client.clone(),
        ));
        let (_, private) = crate::routes::build_router_with_state(state.clone());
        let app = private.with_state(state.clone());
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("state", &query["state"])
            .append_pair("code", "synthetic-once-only-code")
            .finish();
        let path = "/api/v1/auth/social/apple/callback";
        let missing = send(&app, "POST", host, path, "", form.clone()).await;
        assert!(
            !missing
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|c| c.to_str().unwrap().starts_with("__Host-nyx_session="))
        );
        let api_host = send(&app, "POST", "api.synthetic.test", path, "", form.clone()).await;
        assert!(
            !api_host
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|c| c.to_str().unwrap().starts_with("__Host-nyx_session="))
        );
        let sibling = send(
            &app,
            "POST",
            "sibling.synthetic.test",
            path,
            &cookies,
            form.clone(),
        )
        .await;
        assert_eq!(sibling.status(), StatusCode::NOT_FOUND);
        let finished = send(&app, "POST", host, path, &cookies, form).await;
        assert!(finished.status().is_redirection());
        assert_eq!(finished.headers()[header::LOCATION], destination);
        let session_cookie = finished
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|c| c.to_str().unwrap())
            .find(|c| c.starts_with("__Host-nyx_session=") && !c.contains("Max-Age=0"))
            .unwrap();
        assert!(
            session_cookie.contains("Secure")
                && session_cookie.contains("HttpOnly")
                && !session_cookie.contains("Domain=")
        );
        let session_cookie = session_cookie.split(';').next().unwrap();
        let account = send(
            &app,
            "GET",
            host,
            "/api/v1/users/me",
            session_cookie,
            String::new(),
        )
        .await;
        assert_eq!(account.status(), StatusCode::OK);
        let account: Value =
            serde_json::from_slice(&to_bytes(account.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(account["id"], user_id);
        let alien = send(
            &app,
            "GET",
            "api.synthetic.test",
            "/api/v1/users/me",
            session_cookie,
            String::new(),
        )
        .await;
        assert_eq!(alien.status(), StatusCode::UNAUTHORIZED);
        let exchange = String::from_utf8(provider.requests.recv().await.unwrap()).unwrap();
        assert!(exchange.starts_with("POST /auth/token "));
        let (_, body) = exchange.split_once("\r\n\r\n").unwrap();
        let fields: std::collections::HashMap<_, _> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(fields["redirect_uri"], callback);
        assert_eq!(fields["code"], "synthetic-once-only-code");
        assert!(
            String::from_utf8(provider.requests.recv().await.unwrap())
                .unwrap()
                .starts_with("GET /auth/keys ")
        );
        assert_eq!(
            db.collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
                .count_documents(doc! {"user_id": &user_id})
                .await
                .unwrap(),
            1
        );
        db.drop().await.unwrap();
    }
}
