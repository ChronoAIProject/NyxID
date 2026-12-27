//! Shared Rust code can use the same executor bounds on native and web targets.

use nyxid_client::{
    Accepted, AccessToken, Assertion, Callback, Client, IdToken, InMemory, NyxId, Secret, Service,
    SignInMemory,
};

// Compile both ways. The caller may move an owned handle into a Send + 'static task.
const _: fn(NyxId, Client, SignInMemory, AccessToken, IdToken, Assertion, Service) =
    |nyxid, client, memory, access, id, assertion, service| {
        fn handle<T: Send + Sync + Clone>() {}
        fn send(_: impl Future + Send) {}
        fn spawn(_: impl Future + Send + 'static) {}

        handle::<NyxId>();
        let token = Secret::default();
        send(nyxid.refresh(&client, &token));
        send(nyxid.finish_sign_in(&client, memory, Callback::default()));
        send(nyxid.revoke(&client, &token));
        send(nyxid.check_keys());
        send(nyxid.access_token(&Accepted::default(), ""));
        send(nyxid.profile(&access));
        send(nyxid.confirm(&client, &access));
        send(nyxid.agent_key(&client, &service, ""));
        send(nyxid.check_client(&client));
        send(nyxid.can_sign_in(&client, &[]));
        send(nyxid.memberships(&client, &[]));
        send(nyxid.identity(&[service], ""));
        send(assertion.once(&InMemory::default()));
        send(id.check(""));
        spawn(async move { nyxid.refresh(&client, &token).await });
    };

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod page {
    use std::{
        cell::Cell,
        collections::BTreeMap,
        future::{pending, ready},
        rc::Rc,
        sync::{
            Arc, Mutex, OnceLock,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use futures_util::future::{FutureExt, join};
    use gloo_timers::future::TimeoutFuture;
    use http::{Request, Response};
    use nyxid_client::{
        Accepted, Builder, Client, Error, NoAnswer, NyxId, Refusal, ResponseFuture, SignInRequest,
        Transport, on_page,
    };
    use serde_json::json;
    use tokio::sync::oneshot;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen(module = "/tests/support/sign.cjs")]
    extern "C" {
        fn jwks() -> String;
        fn token(claims: &str) -> String;
    }

    const KEYS: &str = "/.well-known/jwks.json";
    const GRANT: &str = "/oauth/token";

    struct Page<F>(F);

    impl<F: Fn(&str) -> ResponseFuture<'static> + Send + Sync> Transport for Page<F> {
        fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
            Box::pin(async move {
                assert_eq!(limit, 1024 * 1024);
                let path = request.uri().path();
                let mut names: Vec<_> = request.headers().keys().map(|h| h.as_str()).collect();
                names.sort_unstable();
                let expected: &[&str] = match path {
                    KEYS => &[],
                    GRANT | "/oauth/revoke" | "/oauth/introspect" => &["content-type"],
                    "/oauth/userinfo" => &["authorization"],
                    "/oauth/organization-memberships" => &["authorization", "content-type"],
                    _ => panic!("unexpected endpoint"),
                };
                assert_eq!(names, expected, "{path}");
                if matches!(path, GRANT | "/oauth/revoke") {
                    let form: BTreeMap<String, String> =
                        serde_urlencoded::from_bytes(request.body()).unwrap();
                    assert!(!form.contains_key("client_secret"));
                }
                (self.0)(path).await
            })
        }
    }

    fn page(send: impl Fn(&str) -> ResponseFuture<'static> + Send + Sync + 'static) -> Builder {
        NyxId::builder("https://nyxid.test")
            .product("web", "1")
            .transport(Page(send))
    }

    fn reply(status: u16, body: impl ToString) -> ResponseFuture<'static> {
        let answer = Response::builder()
            .status(status)
            .body(body.to_string().into_bytes())
            .unwrap();
        Box::pin(ready(Ok(answer)))
    }

    #[wasm_bindgen_test]
    async fn sign_in_and_each_request_use_only_allowed_headers() {
        let nonce = Arc::new(OnceLock::new());
        let expected = nonce.clone();
        let nyxid = page(move |path| match path {
            KEYS => reply(200, jwks()),
            GRANT => {
                let id =
                    token(&json!({"aud": "app", "nonce": expected.get().unwrap()}).to_string());
                let claims = json!({
                    "aud": "https://nyxid.test", "client_id": "app", "token_type": "access"
                });
                let access = token(&claims.to_string());
                reply(
                    200,
                    json!({
                        "id_token": id, "access_token": access, "refresh_token": "first",
                        "token_type": "Bearer", "expires_in": 60
                    }),
                )
            }
            "/oauth/userinfo" => reply(200, json!({"sub": "person"})),
            "/oauth/introspect" => reply(
                200,
                json!({"active": true, "sub": "person", "token_type": "access"}),
            ),
            "/oauth/organization-memberships" => reply(403, ""),
            "/oauth/revoke" => reply(204, ""),
            _ => unreachable!(),
        })
        .build()
        .unwrap();
        let client = Client::public("app");
        let request = SignInRequest::new("https://app.test/back");
        let start = nyxid.start_sign_in(&client, &request);
        let query: BTreeMap<_, _> = start.address.query_pairs().into_owned().collect();
        assert_eq!(query["code_challenge_method"], "S256");
        assert!(query["code_challenge"].len() == 43);
        assert!(nonce.set(query["nonce"].clone()).is_ok());
        let callback =
            serde_json::from_value(json!({"state": query["state"], "code": "code"})).unwrap();
        let signed = nyxid
            .finish_sign_in(&client, start.memory, callback)
            .await
            .unwrap();
        assert_eq!(signed.person.subject, "person");
        let access = nyxid
            .access_token(&Accepted::clients(["app"]), signed.tokens.access.expose())
            .await
            .unwrap();
        nyxid.profile(&access).await.unwrap();
        nyxid
            .revoke(&client, &signed.tokens.refresh.unwrap())
            .await
            .unwrap();
        // These server calls also go through the same header check.
        nyxid.confirm(&client, &access).await.unwrap();
        nyxid.check_client(&client).await.unwrap();
    }

    #[wasm_bindgen_test]
    async fn refresh_distinguishes_a_refusal_from_no_answer() {
        let client = Client::public("app");
        let nyxid = page(|path| {
            assert_eq!(path, GRANT);
            let tokens = json!({
                "access_token": "new", "refresh_token": "next",
                "token_type": "Bearer", "expires_in": 60
            });
            reply(200, tokens)
        })
        .grant_timeout(None)
        .build()
        .unwrap();
        let (tokens, id) = nyxid.refresh(&client, &"old".into()).await.unwrap();
        assert!(tokens.refresh.unwrap().expose() == "next");
        assert_eq!(id.check("person").await, Ok(None));

        let declined = page(|_| reply(400, json!({"error":"invalid_grant"})))
            .build()
            .unwrap();
        let lost = page(|_| Box::pin(ready(Err(NoAnswer::Lost))))
            .build()
            .unwrap();
        for (nyxid, error) in [
            (declined, Error::Refused(Refusal::Declined)),
            (lost, Error::Unavailable(NoAnswer::Lost)),
        ] {
            assert_eq!(
                nyxid.refresh(&client, &"old".into()).await.unwrap_err(),
                error
            );
        }
    }

    #[wasm_bindgen_test]
    async fn the_page_timer_ends_a_pending_refresh() {
        let limit = Duration::from_millis(30);
        let (sender, waiting) = oneshot::channel();
        let waiting = Mutex::new(Some(waiting));
        let nyxid = page(move |_| {
            let waiting = waiting.lock().unwrap().take().unwrap();
            on_page(async move { waiting.await.unwrap() })
        })
        .grant_timeout(Some(limit))
        .build()
        .unwrap();
        let start = web_time::Instant::now();
        let answer = nyxid.refresh(&Client::public("app"), &"old".into()).await;
        assert_eq!(answer.unwrap_err(), Error::Unavailable(NoAnswer::TooSlow));
        assert!((limit..Duration::from_secs(5)).contains(&start.elapsed()));
        TimeoutFuture::new(0).await;
        assert!(sender.is_closed());
    }

    #[wasm_bindgen_test]
    async fn two_callers_share_one_key_request() {
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let nyxid = page(move |path| {
            assert_eq!(path, KEYS);
            calls.fetch_add(1, Ordering::Relaxed);
            on_page(async {
                TimeoutFuture::new(0).await;
                reply(200, jwks()).await
            })
        })
        .build()
        .unwrap();
        assert_eq!(
            join(nyxid.check_keys(), nyxid.check_keys()).await,
            (Ok(()), Ok(()))
        );
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }

    #[wasm_bindgen_test]
    async fn keys_arrive_after_the_only_caller_leaves() {
        let (started, sending) = oneshot::channel();
        let (answered, done) = oneshot::channel();
        let signals = Mutex::new(Some((started, answered)));
        let nyxid = page(move |_| {
            let (started, answered) = signals.lock().unwrap().take().unwrap();
            on_page(async move {
                started.send(()).unwrap();
                TimeoutFuture::new(0).await;
                answered.send(()).unwrap();
                reply(200, jwks()).await
            })
        })
        .build()
        .unwrap();
        let mut first = Box::pin(nyxid.check_keys());
        assert!(first.as_mut().now_or_never().is_none());
        sending.await.unwrap();
        drop(first);
        done.await.unwrap();
        // Let the key task receive the local result and update the cache.
        TimeoutFuture::new(0).await;
        assert_eq!(nyxid.check_keys().now_or_never(), Some(Ok(())));
    }

    #[wasm_bindgen_test]
    async fn on_page_returns_a_send_future_for_local_work() {
        let body = Rc::new(vec![1, 2, 3]);
        let local = body.clone();
        let answer = on_page(async move {
            TimeoutFuture::new(0).await;
            Ok(Response::new((*local).clone()))
        });
        fn send(_: &(impl Future + Send + 'static)) {}
        send(&answer);
        assert_eq!(answer.await.unwrap().body(), &*body);
        let unsent = on_page(async { Err(NoAnswer::Connection) });
        assert_eq!(unsent.await.unwrap_err(), NoAnswer::Connection);
    }

    #[wasm_bindgen_test]
    async fn dropping_the_answer_drops_pending_work() {
        let (started, running) = oneshot::channel();
        let guard = Rc::new(());
        let observed = Rc::downgrade(&guard);
        let answer = on_page(async move {
            let _guard = guard;
            started.send(()).unwrap();
            pending().await
        });
        running.await.unwrap();
        assert!(observed.upgrade().is_some());
        drop(answer);
        TimeoutFuture::new(0).await;
        assert!(observed.upgrade().is_none());
    }

    #[wasm_bindgen_test]
    async fn cancelling_before_the_first_turn_sends_nothing() {
        let sent = Rc::new(Cell::new(false));
        let started = sent.clone();
        drop(on_page(async move {
            started.set(true);
            Ok(Response::new(vec![]))
        }));
        TimeoutFuture::new(0).await;
        assert!(!sent.get());
    }
}
