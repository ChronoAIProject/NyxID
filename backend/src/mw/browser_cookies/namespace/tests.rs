use super::*;
use crate::{
    app_router,
    crypto::{password::hash_password, token::generate_random_token},
    models::user::{self, UserType},
    test_utils::{connect_transaction_test_database, test_app_state, test_user},
};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;
use uuid::Uuid;

#[test]
fn round_trip_only_our_auth_cookies_including_split_lines_and_tombstones() {
    for host in ["", "__Host-"] {
        for name in [
            "nyx_session",
            "nyx_access_token",
            "nyx_refresh_token",
            "nyx_mfa_challenge",
            "nyx_social_state",
            "nyx_social_nonce",
            "nyx_social_invite",
            "nyx_social_client",
            "nyx_social_redirect",
            "nyx_social_return_to",
            "nyx_approval_0123",
            "nyx_connector_1234",
            "nyx_browser_sso",
        ] {
            let mut headers = HeaderMap::new();
            let logical = format!("{host}{name}");
            let local = format!("{host}stage_{name}");
            headers.append(
                header::COOKIE,
                format!("{logical}=foreign; theme=dark").parse().unwrap(),
            );
            headers.append(
                header::COOKIE,
                format!("{local}=our=value").parse().unwrap(),
            );
            select_cookies(&mut headers, "stage", SESSION_COOKIE_NAME, None);
            assert_eq!(unique_cookie(&headers, &logical), Some("our=value"));
            assert_eq!(unique_cookie(&headers, "theme"), Some("dark"));
            let attrs = "; Secure; HttpOnly; SameSite=None; Path=/; Max-Age=0";
            headers.append(
                header::SET_COOKIE,
                format!("{logical}={attrs}").parse().unwrap(),
            );
            headers.append(header::SET_COOKIE, "theme=dark".parse().unwrap());
            rename_writes(&mut headers, "stage", SESSION_COOKIE_NAME);
            assert_eq!(
                headers[header::SET_COOKIE].to_str().unwrap(),
                format!("{local}={attrs}")
            );
            assert_eq!(
                headers.get_all(header::SET_COOKIE).iter().nth(1).unwrap(),
                "theme=dark"
            );
        }
    }
}

const SITE: &str = "https://stage.example.test";
const ME: &str = "/api/v1/users/me";
const LOGOUT: &str = "/api/v1/auth/logout";

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    cookies: &str,
    origin: &str,
    body: String,
) -> Response {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo("127.0.0.1:8080".parse::<SocketAddr>().unwrap()))
        .header(header::HOST, "stage.example.test")
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, cookies)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

fn writes(response: &Response) -> Vec<&str> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|h| h.to_str().unwrap())
        .collect()
}

#[tokio::test]
async fn shared_domain_sign_in_and_logout_do_not_touch_the_other_deployment() {
    let db = connect_transaction_test_database("cookie_deploy").await;
    crate::services::role_service::seed_system_roles(&db)
        .await
        .unwrap();
    let mut state = test_app_state(db.clone());
    state.config.frontend_url = SITE.into();
    state.config.base_url = "https://api.example.test".into();
    state.config.cookie_domain = Some(".example.test".into());
    let mut user = test_user(&Uuid::new_v4().to_string(), UserType::Person);
    let password = generate_random_token();
    user.password_hash = Some(hash_password(&password).unwrap());
    db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(&user)
        .await
        .unwrap();
    let login =
        serde_json::json!({"client":"web", "email":user.email, "password":password}).to_string();
    let prod = app_router::build(state.clone());
    let signed = send(
        &prod,
        Method::POST,
        "/api/v1/auth/login",
        "",
        SITE,
        login.clone(),
    )
    .await;
    assert_eq!(signed.status(), StatusCode::OK);
    let original = writes(&signed)
        .into_iter()
        .find(|c| c.starts_with("nyx_session="))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    state.config.browser_sso.cookie_namespace = Some("stage".into());
    let stage = app_router::build(state);
    let signed = send(
        &stage,
        Method::POST,
        "/api/v1/auth/login",
        original,
        SITE,
        login,
    )
    .await;
    assert_eq!(signed.status(), StatusCode::OK);
    let set = writes(&signed);
    assert!(set.iter().all(|c| !c.starts_with("nyx_")));
    for name in ["session", "access_token", "refresh_token"] {
        assert!(
            set.iter()
                .any(|c| c.starts_with(&format!("stage_nyx_{name}="))
                    && c.contains("Domain=.example.test"))
        );
    }
    let local = set
        .iter()
        .find(|c| c.starts_with("stage_nyx_session="))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let both = format!("{original}; {local}");
    for cookie in [&both[..], "stage_nyx_access_token=stale", original] {
        let blocked = send(
            &stage,
            Method::POST,
            LOGOUT,
            cookie,
            "https://elsewhere.example.test",
            String::new(),
        )
        .await;
        assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
        assert!(writes(&blocked).is_empty());
    }
    let signed_out = send(&stage, Method::POST, LOGOUT, &both, SITE, String::new()).await;
    assert_eq!(signed_out.status(), StatusCode::OK);
    let cleared = writes(&signed_out);
    assert!(
        cleared
            .iter()
            .any(|c| c.starts_with("stage_nyx_session=;") && c.contains("Max-Age=0"))
    );
    assert!(cleared.iter().all(|c| !c.starts_with("nyx_")));
    assert!(
        cleared
            .iter()
            .any(|c| c.starts_with("stage_nyx_session_moved=1;"))
    );
    // The original happens to be valid in this database too. Logout must
    // not reveal the older account, nor invalidate the other session.
    let after = format!("{original}; stage_nyx_session_moved=1");
    assert_eq!(
        send(&stage, Method::GET, ME, &after, SITE, String::new())
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&prod, Method::GET, ME, &after, SITE, String::new())
            .await
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn migration_requires_local_authentication_respects_expiry_and_does_not_repeat() {
    for isolated in [false, true] {
        let db = connect_transaction_test_database("cookie_move").await;
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        let mut state = test_app_state(db.clone());
        state.config.frontend_url = SITE.into();
        state.config.base_url = "https://api.example.test".into();
        state.config.browser_sso.cookie_namespace = Some("stage".into());
        state.config.browser_sso.isolated_cookies = isolated;
        if !isolated {
            state.config.domain_aliases.cookie_domains = vec![".example.test".into()];
        }
        let user = test_user(&Uuid::new_v4().to_string(), UserType::Person);
        db.collection::<user::User>(user::COLLECTION_NAME)
            .insert_one(&user)
            .await
            .unwrap();
        let old = token_service::create_browser_session(
            &db, &user.id, None, None, None, true, None, isolated,
        )
        .await
        .unwrap();
        let rows = db.collection::<Document>(super::super::SESSIONS);
        let expiry = DateTime::from_chrono(chrono::Utc::now() + chrono::Duration::minutes(5));
        rows.update_one(
            doc! {"_id": &old.session_id},
            doc! {"$set":{"expires_at": expiry}},
        )
        .await
        .unwrap();
        let app = app_router::build(state);
        let host = if isolated { "__Host-" } else { "" };
        let legacy = format!("{host}nyx_session={}", old.session_token);
        let local = format!("{host}stage_nyx_session");
        for ignored in [
            format!("{host}nyx_session=unknown"),
            format!("{legacy}; {legacy}"),
            format!("{legacy}; {local}=stale"),
            format!("{legacy}; {local}="),
        ] {
            let r = send(&app, Method::GET, ME, &ignored, SITE, String::new()).await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
            assert!(writes(&r).is_empty());
        }
        let foreign = format!("{host}nyx_session=other; nyx_access_token=other");
        let r = send(
            &app,
            Method::POST,
            LOGOUT,
            &foreign,
            "https://untrusted.example.test",
            String::new(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert!(writes(&r).is_empty());
        if isolated {
            let r = send(
                &app,
                Method::GET,
                ME,
                &legacy,
                "https://untrusted.example.test",
                String::new(),
            )
            .await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
            assert!(writes(&r).is_empty());
            let r = send(
                &app,
                Method::POST,
                "/oauth/authorize/decision",
                "__Host-stage_nyx_approval_id=proof",
                "https://untrusted.example.test",
                String::new(),
            )
            .await;
            assert_eq!(r.status(), StatusCode::FORBIDDEN);
        }
        let r = send(&app, Method::GET, ME, &legacy, SITE, String::new()).await;
        assert_eq!(r.status(), StatusCode::OK);
        let pair = format!("{local}={}", old.session_token);
        let set = writes(&r);
        let moved = set.iter().find(|c| c.starts_with(&pair)).unwrap();
        assert!(
            moved.contains("HttpOnly")
                && moved.contains("SameSite=Lax")
                && moved.contains("Secure")
        );
        assert_eq!(moved.contains("Domain=.example.test"), !isolated);
        let age = moved
            .split("Max-Age=")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .parse::<i64>()
            .unwrap();
        assert!((1..=300).contains(&age));
        assert!(
            set.iter()
                .all(|c| !c.starts_with(&format!("{host}nyx_session=")))
        );
        let r = send(
            &app,
            Method::GET,
            ME,
            &format!("{legacy}; {pair}"),
            SITE,
            String::new(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        assert!(writes(&r).is_empty());
        for change in [
            doc! {"purpose": "mfa_pending"},
            doc! {"purpose": "authenticated", "revoked": true},
            doc! {"revoked": false, "expires_at": DateTime::from_millis(0)},
        ] {
            rows.update_one(doc! {"_id": &old.session_id}, doc! {"$set": change})
                .await
                .unwrap();
            let r = send(&app, Method::GET, ME, &legacy, SITE, String::new()).await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
            assert!(writes(&r).is_empty());
        }
    }
}
