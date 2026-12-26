//! The client keeps the same rules when the caller sends the requests.

mod support;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use http::{Request, Response};
use nyxid_client::{
    Accepted, Callback, Endpoint, Error, NyxId, ResponseFuture, Settings, SettingsError,
    SignInRequest, Transport, TransportError,
};
use serde_json::json;
use support::*;

fn request() -> SignInRequest<'static> {
    SignInRequest {
        redirect_uri: "https://app.test/back",
        scopes: &[],
    }
}

async fn finish(nyxid: &NyxId) -> Error {
    let start = nyxid.start_sign_in(&client(), &request()).unwrap();
    let (_, state) = start
        .address
        .query_pairs()
        .find(|(name, _)| name == "state")
        .unwrap();
    let callback: Callback =
        serde_json::from_value(json!({"code": "code", "state": state})).unwrap();
    nyxid
        .finish_sign_in(&client(), start.memory, callback)
        .await
        .unwrap_err()
}

#[tokio::test]
async fn all_addresses_and_the_keys_use_the_chosen_transport() {
    let server = StandIn::start().await;
    let nyxid = NyxId::builder(Settings::at(ISSUER))
        .transport(server.clone())
        .endpoint(Endpoint::Authorization, "https://login.test/start")
        .endpoint(Endpoint::Token, "https://oauth.test/grant/")
        .endpoint(Endpoint::PublicKeys, "https://keys.test/public")
        .endpoint(Endpoint::Revocation, "https://oauth.test/end")
        .endpoint(Endpoint::Introspection, "https://api.test/check")
        .endpoint(Endpoint::Memberships, "https://api.test/directory")
        .endpoint(Endpoint::UserInfo, "https://api.test/person")
        .build()
        .unwrap();
    let start = nyxid.start_sign_in(&client(), &request()).unwrap();
    assert!(
        start
            .address
            .as_str()
            .starts_with("https://login.test/start?")
    );
    let claims = changed("/id_token", &json!({"at_hash": null}));
    let grant = changed(
        "/grant/refresh",
        &json!({
            "id_token": Key::first().sign(&claims),
            "jwks_uri": "https://other.test/ignore",
            "revocation_endpoint": "https://other.test/ignore"
        }),
    );
    server.answer("/grant/", 200, grant);
    server.answer(
        "/public",
        200,
        String::from_utf8(Key::first().jwks()).unwrap(),
    );
    server.answer("/end", 204, "");
    server.answer("/check", 200, example("/introspection/access_token"));
    server.answer("/directory", 403, "");
    server.answer("/person", 200, example("/userinfo"));
    let result = nyxid.refresh(&client(), &"old".into()).await.unwrap();
    assert_eq!(result.id_token.unwrap().unwrap().person.subject, PERSON);
    nyxid
        .revoke(&client(), &result.tokens.refresh.unwrap())
        .await
        .unwrap();
    let signed = Key::first().sign(&example("/access/person"));
    let access = nyxid
        .access_token(&Accepted::clients(["app"]), &signed)
        .await
        .unwrap();
    nyxid.confirm(&client(), &access).await.unwrap();
    nyxid.check_client(&client()).await.unwrap();
    nyxid.profile(&access).await.unwrap();
    for (path, address) in [
        ("/grant/", "https://oauth.test/grant/"),
        ("/public", "https://keys.test/public"),
        ("/end", "https://oauth.test/end"),
        ("/check", "https://api.test/check"),
        ("/directory", "https://api.test/directory"),
        ("/person", "https://api.test/person"),
    ] {
        let asked = server.asked(path);
        assert_eq!(asked.len(), 1, "{path}");
        assert_eq!(asked[0].uri, address);
    }
}

#[tokio::test]
async fn overrides_are_checked_before_use() {
    let server = StandIn::start().await;
    let build = |address: &str| {
        NyxId::builder(Settings::at(ISSUER))
            .transport(server.clone())
            .endpoint(Endpoint::Token, address)
            .build()
    };
    for address in [
        "http://api.test/token",
        "https://user@api.test/token",
        "https://api.test/token?x",
        "https://api.test/token#x",
        "/token",
        "http://localhost.test/token",
    ] {
        assert_eq!(build(address).unwrap_err(), SettingsError::Address);
    }
    for address in [
        "http://localhost/token",
        "http://127.0.0.1/token",
        "http://[::1]/token",
    ] {
        assert!(build(address).is_ok());
    }
}

struct Failure(TransportError, Arc<AtomicUsize>);

impl Transport for Failure {
    fn send(&self, _: Request<Vec<u8>>, _: usize) -> ResponseFuture<'_> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::ready(Err(self.0)))
    }
}

#[tokio::test]
async fn both_grants_keep_delivery_uncertainty_and_never_retry() {
    for (failure, error) in [
        (TransportError::NotSent, Error::NotSent),
        (TransportError::Unknown, Error::Unavailable),
    ] {
        let count = Arc::new(AtomicUsize::new(0));
        let nyxid = NyxId::builder(Settings::at(ISSUER))
            .transport(Failure(failure, count.clone()))
            .build()
            .unwrap();
        assert_eq!(finish(&nyxid).await, error);
        assert_eq!(
            nyxid.refresh(&client(), &"old".into()).await.unwrap_err(),
            error
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn only_grants_can_leave_the_deadline_to_the_transport() {
    let server = StandIn::start().await;
    server.answer("/oauth/token", 200, example("/grant/refresh"));
    server.answer("/oauth/revoke", 204, "");
    let slow = Duration::from_secs(9);
    server.slow("/oauth/token", slow);
    server.slow("/oauth/revoke", slow);
    let build = || NyxId::builder(Settings::at(ISSUER)).transport(server.clone());
    for (nyxid, seconds) in [
        (build().build().unwrap(), 5),
        (
            build()
                .grant_timeout(Some(Duration::from_secs(7)))
                .build()
                .unwrap(),
            7,
        ),
    ] {
        let start = tokio::time::Instant::now();
        assert_eq!(
            nyxid.refresh(&client(), &"old".into()).await.unwrap_err(),
            Error::Unavailable
        );
        assert_eq!(finish(&nyxid).await, Error::Unavailable);
        assert_eq!(start.elapsed(), Duration::from_secs(2 * seconds));
    }
    let nyxid = build().grant_timeout(None).build().unwrap();
    let result = nyxid.refresh(&client(), &"old".into()).await.unwrap();
    assert!(result.tokens.refresh.is_some());
    assert_eq!(
        nyxid.revoke(&client(), &"old".into()).await,
        Err(Error::Unavailable)
    );
    assert_eq!(server.asked("/oauth/token").len(), 5);
}

struct Unchecked(u16);

impl Transport for Unchecked {
    fn send(&self, _: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
        assert_eq!(limit, 1024 * 1024);
        Box::pin(async move {
            let mut body = serde_json::to_vec(&example("/grant/refresh")).unwrap();
            if self.0 == 200 {
                body.resize(limit + 1, b' ');
            }
            Ok(Response::builder().status(self.0).body(body).unwrap())
        })
    }
}

#[tokio::test]
async fn the_library_rejects_redirects_and_oversized_answers_itself() {
    for status in [200, 300, 302, 304, 307, 308, 399] {
        let nyxid = NyxId::builder(Settings::at(ISSUER))
            .transport(Unchecked(status))
            .build()
            .unwrap();
        let result = nyxid.refresh(&client(), &"old".into()).await;
        assert_eq!(result.unwrap_err(), Error::Unavailable, "{status}");
    }
}

#[cfg(feature = "reqwest")]
#[tokio::test]
async fn a_dropped_connection_after_sending_has_unknown_delivery() {
    use tokio::io::AsyncReadExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = Settings::at(format!("http://{}", listener.local_addr().unwrap()));
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.read_u8().await.unwrap();
    });
    let nyxid = NyxId::new(settings).unwrap();
    assert_eq!(
        nyxid.refresh(&client(), &"old".into()).await.unwrap_err(),
        Error::Unavailable
    );
    server.await.unwrap();
}

struct NoKeys;

impl Transport for NoKeys {
    fn send(&self, request: Request<Vec<u8>>, _: usize) -> ResponseFuture<'_> {
        Box::pin(async move {
            if request.uri().path() == "/.well-known/jwks.json" {
                return Err(TransportError::NotSent);
            }
            let grant = changed(
                "/grant/refresh",
                &json!({
                    "id_token": Key::first().sign(&example("/id_token")),
                    "refresh_token": "rotated"
                }),
            );
            Ok(Response::new(serde_json::to_vec(&grant).unwrap()))
        })
    }
}

#[tokio::test]
async fn an_unsent_key_request_does_not_make_a_grant_safe_to_repeat() {
    let nyxid = NyxId::builder(Settings::at(ISSUER))
        .transport(NoKeys)
        .build()
        .unwrap();
    assert_eq!(finish(&nyxid).await, Error::Unavailable);
    let result = nyxid.refresh(&client(), &"old".into()).await.unwrap();
    assert_eq!(result.id_token, Err(Error::Unavailable));
    assert!(result.tokens.refresh.unwrap().expose() == "rotated");
}
