use super::*;
use crate::{
    models::{audit_log, coordination},
    services::identity_service::verified_assertion,
};
use std::{
    collections::HashSet,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const RETRY: &str = "/api/v1/users/me/app-consent/retry";
const PATH: &str = "/api/v1/nyxid-access";
const AUDIENCE: &str = "urn:example:access";

impl Fixture {
    async fn destination(&self, base: &str) {
        self.state
            .db
            .collection::<Document>(downstream_service::COLLECTION_NAME)
            .update_one(
                doc! {"slug":"autoplatform"},
                doc! {"$set":{
                    "base_url":base,"identity_propagation_mode":"jwt",
                    "identity_include_principal":true,"identity_jwt_audience":AUDIENCE
                }},
            )
            .await
            .unwrap();
    }
    async fn hint(&self, route: &str, body: Value, status: StatusCode) -> String {
        let (actual, data, outcome) = self.with_access_header(route, body).await;
        assert_eq!(actual, status);
        assert!(data.is_null());
        outcome.unwrap()
    }
}

#[tokio::test]
async fn refusal_timeout_repeat_and_success_never_log_the_identity_or_downstream_details() {
    use tracing::instrument::WithSubscriber;
    let f = Fixture::new().await;
    let peer = MockServer::start().await;
    f.destination(&peer.uri()).await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path(PATH))
        .respond_with(
            move |_: &wiremock::Request| match calls.fetch_add(1, Ordering::SeqCst) {
                0 => ResponseTemplate::new(403).set_body_string("private-refusal-body"),
                1 => ResponseTemplate::new(204).set_delay(Duration::from_secs(7)),
                _ => ResponseTemplate::new(204),
            },
        )
        .mount(&peer)
        .await;
    let decision = f.decision().await;
    assert!(peer.received_requests().await.unwrap().is_empty());
    let capture = tempfile::NamedTempFile::new().unwrap();
    let writer = capture.reopen().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.try_clone().unwrap())
        .finish();
    async {
        tracing::info!("begin captured requests");
        let id = f
            .hint(ALLOW, decision.clone(), StatusCode::NO_CONTENT)
            .await;
        let grant = f.grant().await.unwrap();
        let second = f
            .hint(RETRY, json!({"retry_id":id}), StatusCode::ACCEPTED)
            .await;
        let retry = json!({"retry_id":second});
        assert_eq!(
            f.hint(RETRY, retry.clone(), StatusCode::NO_CONTENT).await,
            "ready"
        );
        assert_eq!(f.hint(RETRY, retry, StatusCode::ACCEPTED).await, "pending");
        assert_eq!(f.grant().await.unwrap(), grant);
    }
    .with_subscriber(subscriber)
    .await;
    let logs = std::fs::read_to_string(capture.path()).unwrap();
    assert!(logs.contains("begin captured requests"));
    assert!(!logs.contains("private-refusal-body"));
    let requests = peer.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    let mut signatures = HashSet::new();
    for request in requests {
        assert_eq!(request.method.as_str(), "POST");
        assert_eq!(request.url.path(), PATH);
        assert!(request.url.query().is_none() && request.body.is_empty());
        for name in ["cookie", "authorization", "dpop"] {
            assert!(!request.headers.contains_key(name));
        }
        let claims = verified_assertion(&f.state, &request.headers, AUDIENCE);
        assert_eq!(claims["sub"], f.owner);
        assert_eq!(claims["principal_kind"], "person");
        assert_eq!(claims["owner_session"].as_str().unwrap().len(), 64);
        assert!(signatures.insert(claims["jti"].as_str().unwrap().to_owned()));
        let jwt = request.headers["x-nyxid-identity-token"].to_str().unwrap();
        for part in jwt.split('.') {
            assert!(!logs.contains(part));
        }
    }
    assert!(!logs.contains(decision["review"].as_str().unwrap()));
    let audit = f
        .state
        .db
        .collection::<Document>(audit_log::COLLECTION_NAME);
    assert_eq!(
        audit
            .count_documents(doc! {"event_type":"oauth_app_access_requested",
            "user_id":&f.owner,"event_data.client_id":&f.client})
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        audit
            .count_documents(doc! {"event_type":"oauth_app_access_requested",
            "event_data.retry":true,"event_data.result":"ready"})
            .await
            .unwrap(),
        1
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn only_204_succeeds_and_redirects_do_not_escape_the_five_repeat_limit() {
    let f = Fixture::new().await;
    let peer = MockServer::start().await;
    f.destination(&format!("{}/app/", peer.uri())).await;
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/app/api/v1/nyxid-access"))
        .respond_with(
            move |_: &wiremock::Request| match calls.fetch_add(1, Ordering::SeqCst) {
                0 => ResponseTemplate::new(307).insert_header("location", "/redirected"),
                1 => ResponseTemplate::new(200),
                2 => ResponseTemplate::new(201),
                3 => ResponseTemplate::new(202),
                _ => ResponseTemplate::new(404),
            },
        )
        .mount(&peer)
        .await;
    let mut id = f
        .hint(ALLOW, f.decision().await, StatusCode::NO_CONTENT)
        .await;
    for _ in 0..5 {
        let body = json!({"retry_id":id});
        let (a, b) = tokio::join!(
            f.hint(RETRY, body.clone(), StatusCode::ACCEPTED),
            f.hint(RETRY, body, StatusCode::ACCEPTED)
        );
        assert!(a == "pending" || b == "pending");
        id = if a == "pending" { b } else { a };
    }
    assert_eq!(id, "pending");
    assert_eq!(peer.received_requests().await.unwrap().len(), 6);
    assert!(f.grant().await.is_some());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn repeats_require_the_same_live_session_grant_destination_and_original_deadline() {
    let mut f = Fixture::new().await;
    let peer = MockServer::start().await;
    f.destination(&peer.uri()).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&peer)
        .await;
    let decision = f.decision().await;
    let mut invalid = decision.clone();
    invalid["service_ids"] = json!(["unreviewed"]);
    assert!(f.post(ALLOW, invalid).await.0.is_client_error());
    assert!(peer.received_requests().await.unwrap().is_empty());
    let id = f
        .hint(ALLOW, decision.clone(), StatusCode::NO_CONTENT)
        .await;
    let next = json!({"retry_id":id});
    let login = token_service::create_session(&f.state.db, &f.owner, None, None)
        .await
        .unwrap();
    let original = std::mem::replace(&mut f.cookie, login.session_token);
    assert_eq!(
        f.hint(RETRY, next.clone(), StatusCode::ACCEPTED).await,
        "pending"
    );
    f.cookie = original;
    f.destination(&format!("{}/changed", peer.uri())).await;
    assert_eq!(
        f.hint(RETRY, next.clone(), StatusCode::ACCEPTED).await,
        "pending"
    );
    assert_eq!(peer.received_requests().await.unwrap().len(), 1);
    let id = f
        .hint(ALLOW, decision.clone(), StatusCode::NO_CONTENT)
        .await;
    let records = f
        .state
        .db
        .collection::<Document>(coordination::REPLAY_COLLECTION_NAME);
    records
        .update_many(
            doc! {"namespace":"app-access"},
            doc! {"$set":{"expires_at":mongodb::bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    assert_eq!(
        f.hint(RETRY, json!({"retry_id":id}), StatusCode::ACCEPTED)
            .await,
        "pending"
    );
    let id = f.hint(ALLOW, decision, StatusCode::NO_CONTENT).await;
    consent_service::revoke_consent(&f.state.db, &f.owner, &f.client)
        .await
        .unwrap();
    assert_eq!(
        f.hint(RETRY, json!({"retry_id":id}), StatusCode::ACCEPTED)
            .await,
        "pending"
    );
    assert!(f.grant().await.is_none());
    assert_eq!(peer.received_requests().await.unwrap().len(), 3);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn widening_and_unchanged_explicit_approval_each_notify_once() {
    let f = Fixture::new().await;
    let peer = MockServer::start().await;
    f.destination(&peer.uri()).await;
    Mock::given(method("POST"))
        .and(path(PATH))
        .respond_with(ResponseTemplate::new(204))
        .mount(&peer)
        .await;
    consent_service::grant_consent_with_services(
        &f.state.db,
        &f.owner,
        &f.client,
        crate::services::oauth_broker_service::caller::SCOPE,
        Some(vec![]),
    )
    .await
    .unwrap();
    for _ in 0..2 {
        assert_eq!(
            f.hint(ALLOW, f.decision().await, StatusCode::NO_CONTENT)
                .await,
            "ready"
        );
    }
    assert_eq!(peer.received_requests().await.unwrap().len(), 2);
    assert_eq!(
        f.grant().await.unwrap().allowed_service_ids,
        Some(vec![f.service])
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn destination_and_person_limits_apply_without_undoing_approval() {
    let mut f = Fixture::new().await;
    let peer = MockServer::start().await;
    let decision = f.decision().await;
    f.destination(&format!("{}/?untrusted", peer.uri())).await;
    assert_eq!(
        f.hint(ALLOW, decision.clone(), StatusCode::NO_CONTENT)
            .await,
        "pending"
    );
    f.destination(&peer.uri()).await;
    f.state.platform_user_rate_limit =
        crate::mw::rate_limit::PlatformUserRateLimitPolicy::new(1, 0);
    let (public, private) = crate::routes::build_router_with_state(f.state.clone());
    f.app = public.merge(private).with_state(f.state.clone());
    let id = f.hint(ALLOW, decision, StatusCode::NO_CONTENT).await;
    assert!(Uuid::parse_str(&id).is_ok());
    let audit = f
        .state
        .db
        .collection::<Document>(audit_log::COLLECTION_NAME);
    for outcome in ["not_configured", "skipped"] {
        assert_eq!(
            audit
                .count_documents(doc! {"event_type":"oauth_app_access_requested",
                "event_data.result":outcome, "event_data.client_id":&f.client})
                .await
                .unwrap(),
            1
        );
    }
    f.state
        .db
        .collection::<Document>(session::COLLECTION_NAME)
        .update_one(doc! {"_id":&f.sid}, doc! {"$set":{"revoked":true}})
        .await
        .unwrap();
    assert!(
        f.post(RETRY, json!({"retry_id":id}))
            .await
            .0
            .is_client_error()
    );
    assert!(peer.received_requests().await.unwrap().is_empty());
    assert!(f.grant().await.is_some());
    f.state.db.drop().await.unwrap();
}
