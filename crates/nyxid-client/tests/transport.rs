//! The client keeps the same rules when the caller sends the requests.

mod support;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use http::{Request, Response, StatusCode};
use nyxid_client::{
    Accepted, Callback, Endpoint, Error, NoAnswer, NyxId, ResponseFuture, SettingsError,
    SignInRequest, Transport,
};
use serde_json::json;
use support::*;

fn request() -> SignInRequest<'static> {
    SignInRequest::new("https://app.test/back")
}

async fn finish(nyxid: &NyxId) -> Error {
    let start = nyxid.start_sign_in(&client(), &request());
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
    let nyxid = NyxId::builder(ISSUER)
        .transport(server.clone())
        .endpoint(Endpoint::Authorization, "https://login.test/start")
        .endpoint(Endpoint::Token, "https://oauth.test/grant/")
        .endpoint(Endpoint::PublicKeys, "https://keys.test/public")
        .endpoint(Endpoint::Revocation, "https://oauth.test/end")
        .endpoint(Endpoint::Introspection, "https://api.test/check")
        .endpoint(Endpoint::Memberships, "https://api.test/directory")
        .endpoint(Endpoint::UserInfo, "https://api.test/person")
        .product("my-app", "1.0+3")
        .build()
        .unwrap();
    let start = nyxid.start_sign_in(&client(), &request());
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
    let (tokens, id_token) = nyxid.refresh(&client(), &"old".into()).await.unwrap();
    let person = id_token.check(PERSON).await.unwrap().unwrap();
    assert_eq!(person.subject, PERSON);
    nyxid
        .revoke(&client(), &tokens.refresh.unwrap())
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
        assert_eq!(
            asked[0].agent.as_deref(),
            Some(concat!(
                "my-app/1.0+3 nyxid-client/",
                env!("CARGO_PKG_VERSION")
            ))
        );
    }
}

#[tokio::test]
async fn overrides_are_checked_before_use() {
    let server = StandIn::start().await;
    let build = |address: &str| {
        NyxId::builder(ISSUER)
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

/// It gives the keys and nothing else.
struct Failure(NoAnswer, Arc<AtomicUsize>);

impl Transport for Failure {
    fn send(&self, request: Request<Vec<u8>>, _: usize) -> ResponseFuture<'_> {
        let answer = if request.uri().path() == "/.well-known/jwks.json" {
            Ok(Response::new(Key::first().jwks()))
        } else {
            self.1.fetch_add(1, Ordering::SeqCst);
            Err(self.0)
        };
        Box::pin(std::future::ready(answer))
    }
}

/// Only a code or token that certainly never went out may be sent again at any time.
#[tokio::test]
async fn both_grants_say_whether_they_were_sent_and_never_retry() {
    for (failure, never_sent) in [
        (NoAnswer::Name, true),
        (NoAnswer::Connection, true),
        (NoAnswer::Tls, true),
        (NoAnswer::TooSlow, false),
        (NoAnswer::Lost, false),
        (NoAnswer::Status(StatusCode::BAD_GATEWAY), false),
    ] {
        let count = Arc::new(AtomicUsize::new(0));
        let nyxid = NyxId::builder(ISSUER)
            .transport(Failure(failure, count.clone()))
            .build()
            .unwrap();
        let renewed = nyxid.refresh(&client(), &"old".into()).await;
        for error in [finish(&nyxid).await, renewed.unwrap_err()] {
            assert_eq!(error, Error::Unavailable(failure));
            assert_eq!(error.never_sent(), never_sent, "{failure}");
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
    assert!(Error::Busy.never_sent());
    for error in [Error::Misconfigured, Error::Store, useless(200)] {
        assert!(!error.never_sent(), "{error}");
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
    let build = || NyxId::builder(ISSUER).transport(server.clone());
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
            NoAnswer::TooSlow.into()
        );
        assert_eq!(finish(&nyxid).await, NoAnswer::TooSlow.into());
        assert_eq!(start.elapsed(), Duration::from_secs(2 * seconds));
    }
    let nyxid = build().grant_timeout(None).build().unwrap();
    let (tokens, _) = nyxid.refresh(&client(), &"old".into()).await.unwrap();
    assert!(tokens.refresh.is_some());
    assert_eq!(
        nyxid.revoke(&client(), &"old".into()).await,
        Err(NoAnswer::TooSlow.into())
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
        let nyxid = NyxId::builder(ISSUER)
            .transport(Unchecked(status))
            .build()
            .unwrap();
        let result = nyxid.refresh(&client(), &"old".into()).await;
        assert_eq!(result.unwrap_err(), useless(status), "{status}");
    }
}

/// The library looks names up itself, to tell a name without an address from the other outages.
#[cfg(feature = "reqwest")]
#[tokio::test]
async fn a_name_leads_to_its_server_and_port() {
    let server = StandIn::start().await;
    let by_name = server.url.replace("127.0.0.1", "localhost");
    let nyxid = NyxId::new(by_name).unwrap();
    assert_eq!(nyxid.check_keys().await, Ok(()));
    assert_eq!(server.asked("/.well-known/jwks.json").len(), 1);
}

#[cfg(feature = "reqwest")]
#[tokio::test]
async fn each_kind_of_outage_has_its_name() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    let refresh = async |address: &str| {
        let nyxid = NyxId::new(address).unwrap();
        let renewed = nyxid.refresh(&client(), &"old".into()).await;
        renewed.map(|_| ()).unwrap_err()
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let refused = refresh(&format!("http://{address}")).await;
    assert_eq!(refused, NoAnswer::Connection.into());

    // It answers each connection in its own way, once something has come.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for answer in [
            "HTTP/1.1 400 Bad Request\r\n\r\n",
            "",
            "HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\n{",
        ] {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.read_u8().await.unwrap();
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    let plain = refresh(&format!("https://{address}")).await;
    assert_eq!(plain, NoAnswer::Tls.into());
    for part in ["none", "half"] {
        let lost = refresh(&format!("http://{address}")).await;
        assert_eq!(lost, NoAnswer::Lost.into(), "{part} of the answer");
    }
    server.await.unwrap();
}

/// It gives the keys once, and then nobody reaches it any more.
#[derive(Default)]
struct KeysOnce(AtomicUsize);

impl Transport for KeysOnce {
    fn send(&self, request: Request<Vec<u8>>, _: usize) -> ResponseFuture<'_> {
        let keys = request.uri().path() == "/.well-known/jwks.json";
        let answer = if keys && self.0.fetch_add(1, Ordering::SeqCst) > 0 {
            Err(NoAnswer::Connection)
        } else if keys {
            Ok(Response::new(Key::first().jwks()))
        } else {
            let new = json!({
                "id_token": Key::second().sign(&example("/id_token")),
                "refresh_token": "rotated"
            });
            let grant = changed("/grant/refresh", &new);
            Ok(Response::new(serde_json::to_vec(&grant).unwrap()))
        };
        Box::pin(std::future::ready(answer))
    }
}

/// NyxID signs with a new key, and is gone before anybody can ask for it.
#[tokio::test]
async fn an_unsent_key_request_does_not_make_a_grant_safe_to_repeat() {
    let builder = NyxId::builder(ISSUER).transport(KeysOnce::default());
    let nyxid = builder.build().unwrap();
    assert_eq!(nyxid.check_keys().await, Ok(()));
    // After that long, a new name of a key leads to a question.
    tokio::time::sleep(Duration::from_millis(5100)).await;
    let error = finish(&nyxid).await;
    assert_eq!(error, NoAnswer::Lost.into());
    assert!(!error.never_sent());

    let (tokens, id_token) = nyxid.refresh(&client(), &"old".into()).await.unwrap();
    let unchecked = id_token.check(PERSON).await;
    assert_eq!(unchecked, Err(NoAnswer::Connection.into()));
    assert_eq!(tokens.refresh.unwrap().expose(), "rotated");
}

#[tokio::test]
async fn nyxid_hears_which_product_asks() {
    let server = StandIn::start().await;
    let heard = async |builder: nyxid_client::Builder| {
        builder.build().unwrap().check_keys().await.unwrap();
        let asked = server.asked("/.well-known/jwks.json").pop();
        asked.unwrap().agent.unwrap()
    };
    let ours = concat!("nyxid-client/", env!("CARGO_PKG_VERSION"));
    assert_eq!(heard(server.builder()).await, ours);
    assert_eq!(
        heard(server.builder().product("my-app", "1.0")).await,
        format!("my-app/1.0 {ours}")
    );
    for wrong in [
        "",
        "my app",
        "my/app",
        "my-app\r\nx: y",
        "my-app\n",
        "my-app\0",
        "(my-app)",
        "me@app.test",
        "m\u{fc}-app",
    ] {
        for (name, version) in [(wrong, "1.0"), ("my-app", wrong)] {
            let built = server.builder().product(name, version).build();
            assert_eq!(built.unwrap_err(), SettingsError::Product, "{wrong:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_question_deadline_covers_keys_grants_and_other_requests() {
    let server = StandIn::start().await;
    server.answer("/oauth/token", 200, example("/grant/refresh"));
    server.answer("/oauth/revoke", 204, "");
    for path in ["/.well-known/jwks.json", "/oauth/token", "/oauth/revoke"] {
        server.slow(path, Duration::from_secs(6));
    }
    let build = || NyxId::builder(ISSUER).transport(server.clone());
    let default = build().build().unwrap();
    assert_eq!(default.check_keys().await, Err(NoAnswer::TooSlow.into()));
    let longer = build()
        .question_timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    longer.check_keys().await.unwrap();
    let (_, id) = longer.refresh(&client(), &"old".into()).await.unwrap();
    assert_eq!(id.check(PERSON).await, Ok(None));
    longer.revoke(&client(), &"old".into()).await.unwrap();

    let custom = build()
        .grant_timeout(Some(Duration::from_secs(1)))
        .question_timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    custom.check_keys().await.unwrap();
    assert_eq!(
        custom.refresh(&client(), &"old".into()).await.unwrap_err(),
        NoAnswer::TooSlow.into()
    );
}

#[tokio::test]
async fn the_key_lifetime_is_bounded_and_expired_keys_cannot_be_reused() {
    let server = StandIn::start().await;
    let build = |ms| {
        NyxId::builder(ISSUER)
            .transport(server.clone())
            .key_cache_lifetime(Duration::from_millis(ms))
            .build()
    };
    for ms in [0, 4999, 300001] {
        assert_eq!(build(ms).unwrap_err(), SettingsError::KeyCacheLifetime);
    }
    let short = build(5000).unwrap();
    let long = build(300000).unwrap();
    let signed = Key::first().sign(&example("/access/person"));
    let check = async |nyxid: &NyxId| {
        nyxid
            .access_token(&Accepted::clients(["app"]), &signed)
            .await
    };
    for nyxid in [&short, &long] {
        check(nyxid).await.unwrap();
    }
    server.answer("/.well-known/jwks.json", 503, "");
    check(&short).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5100)).await;
    assert_eq!(check(&short).await.unwrap_err(), useless(503));
    check(&long).await.unwrap();
    assert_eq!(server.asked("/.well-known/jwks.json").len(), 3);
}

#[tokio::test]
async fn a_shared_key_fetch_keeps_the_initiators_local_context() {
    tokio::task_local! { static TRACE: u64; }
    struct Traced(StandIn);
    impl Transport for Traced {
        fn key_request_context(&self) -> http::Extensions {
            let mut context = http::Extensions::new();
            context.insert(TRACE.get());
            context
        }

        fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
            assert_eq!(request.extensions().get::<u64>(), Some(&42));
            self.0.send(request, limit)
        }
    }
    let server = StandIn::start().await;
    let client = NyxId::builder(ISSUER)
        .transport(Traced(server))
        .build()
        .unwrap();
    TRACE.scope(42, client.check_keys()).await.unwrap();
}
