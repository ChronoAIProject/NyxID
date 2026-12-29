//! The same stand-in and wire examples run natively and in Node.
#![cfg(feature = "device-sign-in")]

use http::{Request, Response, StatusCode, header};
use nyxid_client::{
    NoAnswer, NyxId, ResponseFuture, Secret, Transport,
    device::{AgentCredential, DeviceError, Grant, Pending, Refusal, Requester, Status},
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    future::ready,
    sync::{Arc, Mutex},
    time::Duration,
};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use tokio::{test as client_test, time::Instant};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use wasm_bindgen_test::wasm_bindgen_test as client_test;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use web_time::Instant;

const _: fn(NyxId, Pending<Grant>, Pending<AgentCredential>) = |client, device, key| {
    fn send(_: impl Future + Send) {}
    fn spawn(_: impl Future + Send + 'static) {}
    let token = Secret::default();
    let requester = Requester::default();
    send(client.request_device(&requester));
    send(client.request_agent_key(&requester));
    send(client.redeem_login_code(&token, &requester));
    send(client.preview(&token, &token));
    send(client.approve(&token, &token));
    send(client.deny(&token, &token));
    send(client.agent_key_self(&token));
    send(client.end_agent_key(&token));
    send(client.refresh_account(&token));
    send(client.logout_account(&token));
    spawn(device.wait());
    spawn(key.wait());
};

const DEVICE: &str = "nyx_adc2_private";
const AGENT: &str = "nyx_akl_private";
const CODE: &str = "7KM2-RQ9D";
const ACCESS: &str = "personal-access";
const REFRESH: &str = "personal-refresh";
const REQUEST: &str = "device/v2/request";
const POLL: &str = "device/v2/poll";
const KEY_REQUEST: &str = "agent-key/request";
const KEY_POLL: &str = "agent-key/poll";
const REDEEM: &str = "login-code/redeem";

fn child() -> String {
    format!("nyxid_ag_{}", "a".repeat(64))
}

fn hidden(value: &impl std::fmt::Debug) {
    let text = format!("{value:?}");
    for secret in [DEVICE, AGENT, CODE, ACCESS, REFRESH, &child()] {
        assert!(!text.contains(secret));
    }
}

fn account() -> Value {
    json!({"auth_kind":"account_session", "access_token":ACCESS, "refresh_token":REFRESH,
        "token_type":"Bearer", "expires_in":900})
}

fn info() -> Value {
    json!({
        "credential_id":"child", "credential_expires_at":null, "label":"computer",
        "api_key":{"id":"key", "name":"Mail", "owner_type":"user", "owner_id":"owner",
            "owner_name":"Owner", "scopes":"read proxy", "allow_all_services":false,
            "allow_auto_connected_services":true, "allow_all_nodes":false,
            "allowed_service_ids":["service"], "allowed_node_ids":[], "expires_at":null,
            "created_now":false, "effective_services":[]}
    })
}

fn agent(tagged: bool) -> Value {
    let mut body = info();
    body["credential"] = child().into();
    if tagged {
        body["auth_kind"] = "agent_key".into();
    }
    body
}

fn challenge(key: bool) -> Value {
    let mut body = json!({
        "user_code": CODE, "interval":1, "expires_in":600,
        "device_code": if key { AGENT } else { DEVICE },
        "verification_uri": if key { "https://id.test/login/agent-key" } else { "https://id.test/login/device" }
    });
    if !key {
        body["verification_uri_complete"] =
            format!("https://id.test/login/device?user_code={CODE}").into();
    }
    body
}

fn problem(number: u32, error: &str) -> Value {
    json!({"error_code":number, "error":error, "message":REFRESH})
}

fn outage(status: u16) -> DeviceError {
    DeviceError::Unavailable(NoAnswer::Status(StatusCode::from_u16(status).unwrap()))
}

type Answer = Result<Response<Vec<u8>>, NoAnswer>;

struct Step {
    route: &'static str,
    method: &'static str,
    bearer: Option<String>,
    body: Option<Value>,
    answer: Answer,
}

impl Step {
    fn post(route: &'static str, body: Value, status: u16, reply: Value) -> Self {
        Self {
            route,
            method: "POST",
            bearer: None,
            body: Some(body),
            answer: Ok(Response::builder()
                .status(status)
                .body(reply.to_string().into_bytes())
                .unwrap()),
        }
    }

    fn bearer(mut self, bearer: &str) -> Self {
        self.bearer = Some(format!("Bearer {bearer}"));
        self
    }

    fn empty(mut self, method: &'static str) -> Self {
        self.method = method;
        self.body = None;
        self
    }

    fn poll(key: bool, status: u16, reply: Value) -> Self {
        Self::post(
            if key { KEY_POLL } else { POLL },
            json!({"device_code": if key { AGENT } else { DEVICE }}),
            status,
            reply,
        )
    }

    fn lost(mut self, why: NoAnswer) -> Self {
        self.answer = Err(why);
        self
    }

    fn retry(mut self, seconds: u64) -> Self {
        self.answer
            .as_mut()
            .unwrap()
            .headers_mut()
            .insert(header::RETRY_AFTER, seconds.into());
        self
    }
}

#[derive(Clone, Default)]
struct StandIn {
    steps: Arc<Mutex<VecDeque<Step>>>,
    times: Arc<Mutex<Vec<Instant>>>,
}

impl StandIn {
    fn client(&self) -> NyxId {
        NyxId::builder("https://api.test/base")
            .transport(self.clone())
            .build()
            .unwrap()
    }

    fn expect(&self, step: Step) {
        self.steps.lock().unwrap().push_back(step);
    }

    fn done(&self) {
        assert!(self.steps.lock().unwrap().is_empty());
    }

    fn start(&self, key: bool) {
        self.expect(Step::post(
            if key { KEY_REQUEST } else { REQUEST },
            json!({}),
            200,
            challenge(key),
        ));
    }
}

impl Transport for StandIn {
    fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        self.times.lock().unwrap().push(Instant::now());
        assert_eq!(limit, 1024 * 1024);
        assert!(
            request.uri() == format!("https://api.test/base/api/v1/auth/{}", step.route).as_str()
        );
        assert_eq!(request.method(), step.method);
        let headers = request.headers();
        let mut count = 0;
        if !cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
            assert_eq!(
                headers[header::USER_AGENT],
                concat!("nyxid-client/", env!("CARGO_PKG_VERSION"))
            );
            count += 1;
        }
        if let Some(bearer) = step.bearer {
            assert!(headers[header::AUTHORIZATION] == bearer);
            assert!(headers[header::AUTHORIZATION].is_sensitive());
            count += 1;
        }
        if let Some(body) = step.body {
            assert_eq!(headers[header::CONTENT_TYPE], "application/json");
            assert!(serde_json::from_slice::<Value>(request.body()).unwrap() == body);
            count += 1;
        } else {
            assert!(request.body().is_empty());
        }
        assert_eq!(headers.len(), count);
        Box::pin(ready(step.answer))
    }
}

fn pause_native_clock() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    tokio::time::pause();
}

#[client_test]
async fn device_wait_observes_delays_and_recovers_from_outages() {
    pause_native_clock();
    let server = StandIn::default();
    server.start(false);
    server.expect(Step::poll(
        false,
        400,
        problem(11202, "auth_device_authorization_pending"),
    ));
    server.expect(Step::poll(
        false,
        503,
        problem(11204, "auth_device_access_denied"),
    ));
    server.expect(Step::poll(false, 200, Value::Null).lost(NoAnswer::Lost));
    server.expect(Step::poll(false, 429, problem(11206, "auth_device_rate_limited")).retry(2));
    server.expect(Step::poll(
        false,
        429,
        problem(11203, "auth_device_slow_down"),
    ));
    server.expect(Step::poll(false, 200, account()));
    let request = server
        .client()
        .request_device(&Requester::default())
        .await
        .unwrap();
    hidden(&request);
    assert!(request.user_code().expose() == CODE);
    assert!(request.verification_uri() == "https://id.test/login/device");
    assert!(
        request.qr_payload().expose() == format!("https://id.test/login/device?user_code={CODE}")
    );
    assert!(request.remaining() <= Duration::from_secs(600));
    let grant = request.wait().await.unwrap();
    hidden(&grant);
    let Grant::Account(session) = grant else {
        panic!()
    };
    assert!(session.access.expose() == ACCESS && session.refresh.expose() == REFRESH);
    assert_eq!(session.expires_in, Duration::from_secs(900));
    server.done();
    let times = server.times.lock().unwrap();
    for (pair, seconds) in times.windows(2).zip([1, 1, 1, 1, 2, 6]) {
        assert!(pair[1] - pair[0] >= Duration::from_secs(seconds));
    }
}

#[client_test]
async fn restricted_delivery_has_two_wire_shapes_and_one_child() {
    pause_native_clock();
    let server = StandIn::default();
    let client = server.client();
    server.start(false);
    server.expect(Step::poll(false, 200, agent(true)));
    let grant = client
        .request_device(&Requester::default())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    hidden(&grant);
    let Grant::AgentKey(key) = grant else {
        panic!()
    };
    assert!(key.credential.expose() == child());
    assert!(key.info.api_key.allow_auto_connected_services);

    server.start(true);
    server.expect(Step::poll(
        true,
        400,
        problem(11902, "agent_key_login_pending"),
    ));
    server.expect(Step::poll(
        true,
        429,
        problem(11903, "agent_key_login_slow_down"),
    ));
    server.expect(Step::poll(true, 200, agent(false)));
    let request = client
        .request_agent_key(&Requester::default())
        .await
        .unwrap();
    hidden(&request);
    assert!(
        request.qr_payload().expose()
            == format!("https://id.test/login/agent-key?user_code={CODE}")
    );
    let result = request.wait().await.unwrap();
    hidden(&result);
    assert!(result.credential.expose() == child());
    assert_eq!(result.info.credential_id, "child");
    assert!(result.info.credential_expires_at.is_none());
    let since = server.times.lock().unwrap()[4];
    assert!(since.elapsed() >= Duration::from_secs(6));

    server.expect(
        Step::post("agent-key/self", Value::Null, 200, info())
            .empty("GET")
            .bearer(&child()),
    );
    let current = client.agent_key_self(&result.credential).await.unwrap();
    assert_eq!(current.api_key.allowed_service_ids, ["service"]);
    server.expect(
        Step::post("agent-key/self", Value::Null, 200, json!({"ok":true}))
            .empty("DELETE")
            .bearer(&child()),
    );
    client.end_agent_key(&result.credential).await.unwrap();
    server.done();
}

#[client_test]
async fn one_time_codes_deliver_either_grant_and_never_retry() {
    let server = StandIn::default();
    let client = server.client();
    let mut requester = Requester::default();
    requester.requested_profile = Some("work");
    requester.client_label = Some("console");
    let step = |status, answer| {
        Step::post(
            REDEEM,
            json!({"code":CODE,"requested_profile":"work","client_label":"console"}),
            status,
            answer,
        )
    };
    let code = Secret::new(CODE);
    server.expect(step(200, account()));
    assert!(matches!(
        client.redeem_login_code(&code, &requester).await,
        Ok(Grant::Account(_))
    ));
    server.expect(step(200, agent(true)));
    assert!(matches!(
        client.redeem_login_code(&code, &requester).await,
        Ok(Grant::AgentKey(_))
    ));
    for (status, number, name, refusal) in [
        (400, 12000, "login_code_invalid", Refusal::InvalidCode),
        (410, 12001, "login_code_expired", Refusal::Expired),
        (403, 12002, "login_code_cancelled", Refusal::Denied),
        (410, 12003, "login_code_redeemed", Refusal::AlreadyDelivered),
        (403, 2003, "mfa_step_up_required", Refusal::MfaRequired),
    ] {
        server.expect(step(status, problem(number, name)));
        let error = client
            .redeem_login_code(&code, &requester)
            .await
            .unwrap_err();
        hidden(&error);
        assert_eq!(error, DeviceError::Refused(refusal));
        assert!(!error.never_sent());
    }
    let mut wrong = account();
    wrong["token_type"] = "Other".into();
    let mut unknown = agent(true);
    unknown["auth_kind"] = "other".into();
    for (status, answer) in [
        (429, problem(12004, "login_code_rate_limited")),
        (200, wrong),
        (200, unknown),
        (200, agent(false)),
        (200, json!({})),
        (502, Value::Null),
    ] {
        server.expect(step(status, answer));
        assert_eq!(
            client
                .redeem_login_code(&code, &requester)
                .await
                .unwrap_err(),
            outage(status)
        );
    }
    for why in [NoAnswer::Connection, NoAnswer::Lost] {
        server.expect(step(200, Value::Null).lost(why));
        let error = client
            .redeem_login_code(&code, &requester)
            .await
            .unwrap_err();
        assert_eq!(error.never_sent(), why == NoAnswer::Connection);
    }
    server.done();
}

#[client_test]
async fn refresh_returns_the_pair_and_only_a_definite_refusal_ends_a_session() {
    let server = StandIn::default();
    let client = server.client();
    let old = Secret::new("previous");
    let step = |status, answer| {
        Step::post(
            "refresh",
            json!({"refresh_token":"previous"}),
            status,
            answer,
        )
    };
    server.expect(step(
        200,
        json!({"access_token":ACCESS,"refresh_token":REFRESH,"expires_in":900,"extra":{}}),
    ));
    let new = client.refresh_account(&old).await.unwrap();
    hidden(&new);
    assert!(new.access.expose() == ACCESS && new.refresh.expose() == REFRESH);
    for (status, number, name) in [
        (401, 1001, "unauthorized"),
        (401, 2001, "token_expired"),
        (409, 1004, "conflict"),
        (401, 2001, "unknown"),
        (403, 1002, "forbidden"),
        (401, 12900, "unavailable"),
        (400, 1001, "unauthorized"),
        (408, 1001, "unauthorized"),
        (425, 1001, "unauthorized"),
        (429, 1001, "unauthorized"),
        (500, 1001, "unauthorized"),
    ] {
        server.expect(step(status, problem(number, name)));
        let error = client.refresh_account(&old).await.unwrap_err();
        hidden(&error);
        if status == 401 && matches!(name, "unauthorized" | "token_expired") {
            assert_eq!(error, DeviceError::Refused(Refusal::Credential));
        } else {
            assert_eq!(error, outage(status));
        }
    }
    for (status, body) in [
        (401, Value::Null),
        (200, json!({"access_token":ACCESS,"expires_in":900})),
        (
            200,
            json!({"access_token":"","refresh_token":"","expires_in":0}),
        ),
    ] {
        server.expect(step(status, body));
        assert_eq!(
            client.refresh_account(&old).await.unwrap_err(),
            outage(status)
        );
    }
    server.expect(step(200, Value::Null).lost(NoAnswer::Lost));
    assert!(!client.refresh_account(&old).await.unwrap_err().never_sent());
    server.expect(
        Step::post(
            "logout",
            Value::Null,
            200,
            json!({"message":"Logged out successfully"}),
        )
        .empty("POST")
        .bearer(ACCESS),
    );
    client.logout_account(&new.access).await.unwrap();
    server.done();
}

#[client_test]
async fn review_never_decides_and_only_an_oauth_denial_opens_nyxid() {
    let server = StandIn::default();
    let client = server.client();
    let access = Secret::new(ACCESS);
    let code = Secret::new(CODE);
    let step = |route, status, body| {
        Step::post(route, json!({"user_code":CODE}), status, body).bearer(ACCESS)
    };
    for (state, expected) in [
        ("pending", Status::Pending),
        ("approved", Status::Approved),
        ("denied", Status::Denied),
        ("expired", Status::Expired),
        ("delivered", Status::Delivered),
    ] {
        server.expect(step("device/preview",200,json!({
            "status":state,"supports_grant_choice":true,"client_label":CODE,"client_ip":"192.0.2.3",
            "client_ip_attribution":"verified","initiating_origin_status":"absent","seconds_remaining":25,
            "initiated_at":"2026-01-01T00:00:00Z","expires_at":"2026-01-01T00:10:00Z"
        })));
        let preview = client.preview(&access, &code).await.unwrap();
        hidden(&preview);
        assert_eq!(preview.status, expected);
        assert!(preview.supports_grant_choice);
        assert_eq!(preview.seconds_remaining, 25);
        server.done();
    }
    server.expect(step("device/approve", 200, json!({"ok":true})));
    client.approve(&access, &code).await.unwrap();
    server.expect(step("device/deny", 200, json!({"ok":true})));
    client.deny(&access, &code).await.unwrap();
    let mut denied = problem(1002, "forbidden");
    for kind in [
        "oauth_client",
        "api_key",
        "service_account",
        "delegated",
        "relay",
    ] {
        denied["details"] = json!({"reason":"credential_type_unsupported","credential_type":kind});
        for route in ["device/approve", "device/deny"] {
            server.expect(step(route, 403, denied.clone()));
            let result = if route == "device/approve" {
                client.approve(&access, &code).await
            } else {
                client.deny(&access, &code).await
            };
            let expected = if kind == "oauth_client" {
                DeviceError::OpenNyxId
            } else {
                DeviceError::Refused(Refusal::Forbidden)
            };
            assert_eq!(result, Err(expected));
        }
    }
    denied["details"] = json!({"reason":"insufficient_scope","credential_type":"oauth_client"});
    server.expect(step("device/approve", 403, denied));
    assert_eq!(
        client.approve(&access, &code).await,
        Err(DeviceError::Refused(Refusal::Forbidden))
    );
    for (status, body, reason) in [
        (
            400,
            problem(11207, "auth_device_user_code_invalid"),
            DeviceError::Refused(Refusal::InvalidCode),
        ),
        (
            403,
            problem(2003, "mfa_step_up_required"),
            DeviceError::Refused(Refusal::MfaRequired),
        ),
        (200, json!({"ok":false}), outage(200)),
        (429, problem(11206, "auth_device_rate_limited"), outage(429)),
        (503, problem(1002, "forbidden"), outage(503)),
    ] {
        server.expect(step("device/approve", status, body));
        assert_eq!(client.approve(&access, &code).await, Err(reason));
    }
    server.done();
}

#[client_test]
async fn terminal_polls_never_restart_or_switch_protocol() {
    pause_native_clock();
    let server = StandIn::default();
    let client = server.client();
    for (status, number, name, reason) in [
        (
            404,
            11200,
            "auth_device_code_not_found",
            Refusal::InvalidCode,
        ),
        (410, 11201, "auth_device_expired_token", Refusal::Expired),
        (403, 11204, "auth_device_access_denied", Refusal::Denied),
        (
            410,
            11205,
            "auth_device_already_delivered",
            Refusal::AlreadyDelivered,
        ),
        (
            404,
            11900,
            "agent_key_login_not_found",
            Refusal::InvalidCode,
        ),
        (410, 11901, "agent_key_login_expired", Refusal::Expired),
        (403, 11904, "agent_key_login_denied", Refusal::Denied),
        (
            410,
            11905,
            "agent_key_login_already_delivered",
            Refusal::AlreadyDelivered,
        ),
        (
            400,
            11908,
            "agent_key_login_key_ineligible",
            Refusal::KeyIneligible,
        ),
        (
            404,
            11909,
            "agent_key_credential_not_found",
            Refusal::Credential,
        ),
    ] {
        let key = number >= 11900;
        server.start(key);
        server.expect(Step::poll(key, status, problem(number, name)));
        let result = if key {
            client
                .request_agent_key(&Requester::default())
                .await
                .unwrap()
                .wait()
                .await
                .unwrap_err()
        } else {
            client
                .request_device(&Requester::default())
                .await
                .unwrap()
                .wait()
                .await
                .unwrap_err()
        };
        assert_eq!(result, DeviceError::Refused(reason));
        server.done();
    }
    server.start(true);
    server.expect(Step::poll(
        true,
        429,
        problem(11906, "agent_key_login_rate_limited"),
    ));
    server.expect(Step::poll(true, 200, account()));
    let key = client
        .request_agent_key(&Requester::default())
        .await
        .unwrap();
    assert_eq!(key.wait().await.unwrap_err(), outage(200));

    server.start(false);
    server.expect(Step::poll(false, 200, agent(false)));
    let request = client.request_device(&Requester::default()).await.unwrap();
    assert_eq!(request.wait().await.unwrap_err(), outage(200));
    server.done();
}

#[client_test]
async fn no_legacy_request_and_no_private_data_in_links() {
    let server = StandIn::default();
    let client = server.client();
    for (field, value) in [
        ("device_code", json!("nyx_adc_legacy")),
        ("user_code", json!(DEVICE)),
        ("interval", json!(0)),
        ("expires_in", json!(0)),
        ("verification_uri", json!("http://example.com/login/device")),
        (
            "verification_uri",
            json!("https://id.test/login/device?device_code=oops"),
        ),
        (
            "verification_uri",
            json!(format!("https://id.test/{DEVICE}/login/device")),
        ),
        (
            "verification_uri",
            json!("https://user@id.test/login/device"),
        ),
    ] {
        let mut body = challenge(false);
        body[field] = value;
        server.expect(Step::post(REQUEST, json!({}), 200, body));
        let error = client
            .request_device(&Requester::default())
            .await
            .unwrap_err();
        assert_eq!(error, outage(200));
        hidden(&error);
    }
    for status in [404, 429, 503] {
        server.expect(Step::post(REQUEST, json!({}), status, Value::Null));
        assert_eq!(
            client
                .request_device(&Requester::default())
                .await
                .unwrap_err(),
            outage(status)
        );
    }
    let mut marked = challenge(false);
    marked["user_code"] = format!("2-{CODE}").into();
    marked["verification_uri_complete"] = format!("https://other.test/?private={DEVICE}").into();
    server.expect(Step::post(
        REQUEST,
        json!({"client_app":"terminal","client_platform":"linux"}),
        200,
        marked,
    ));
    let mut who = Requester::default();
    who.client_app = Some("terminal");
    who.client_platform = Some("linux");
    let request = client.request_device(&who).await.unwrap();
    assert!(
        request.qr_payload().expose() == format!("https://id.test/login/device?user_code=2-{CODE}")
    );
    hidden(&request);
    server.done();
}

#[client_test]
async fn delivery_can_outlast_the_displayed_code() {
    pause_native_clock();
    let server = StandIn::default();
    let mut short = challenge(false);
    short["expires_in"] = 1.into();
    server.expect(Step::post(REQUEST, json!({}), 200, short.clone()));
    server.expect(Step::poll(false, 200, account()));
    let client = server.client();
    let first = client.request_device(&Requester::default()).await.unwrap();
    assert!(matches!(first.wait().await, Ok(Grant::Account(_))));
    server.expect(Step::post(REQUEST, json!({}), 200, short));
    server.expect(Step::poll(
        false,
        400,
        problem(11202, "auth_device_authorization_pending"),
    ));
    let second = client.request_device(&Requester::default()).await.unwrap();
    assert_eq!(
        second.wait().await.unwrap_err(),
        DeviceError::Refused(Refusal::Expired)
    );
    server.done();
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[tokio::test(start_paused = true)]
async fn cooldown_is_cumulative_and_outages_cannot_extend_collection() {
    let server = StandIn::default();
    let mut short = challenge(true);
    short["expires_in"] = 10.into();
    server.expect(Step::post(KEY_REQUEST, json!({}), 200, short));
    for _ in 0..2 {
        server.expect(Step::poll(
            true,
            429,
            problem(11903, "agent_key_login_slow_down"),
        ));
    }
    server.expect(Step::poll(true, 503, Value::Null).retry(500));
    let request = server
        .client()
        .request_agent_key(&Requester::default())
        .await
        .unwrap();
    let start = Instant::now();
    assert_eq!(
        request.wait().await.unwrap_err(),
        DeviceError::Refused(Refusal::Expired)
    );
    assert_eq!(start.elapsed(), Duration::from_secs(70));
    let times = server.times.lock().unwrap();
    assert_eq!(times[3] - times[2], Duration::from_secs(11));
    server.done();
}

#[client_test]
async fn cancelling_a_wait_drops_the_timer_and_the_in_flight_request() {
    use std::task::Poll;
    use tokio::sync::oneshot;

    struct Holding {
        server: StandIn,
        signals: Mutex<Option<(oneshot::Sender<()>, oneshot::Sender<()>)>>,
    }

    impl Transport for Holding {
        fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
            if request.uri().path().ends_with("/poll") {
                let (start, guard) = self.signals.lock().unwrap().take().unwrap();
                return Box::pin(async move {
                    let _guard = guard;
                    start.send(()).unwrap();
                    std::future::pending().await
                });
            }
            self.server.send(request, limit)
        }
    }

    pause_native_clock();
    let server = StandIn::default();
    server.start(false);
    server.start(false);
    let (start, mut sent) = oneshot::channel();
    let (guard, closed) = oneshot::channel();
    let client = NyxId::builder("https://api.test/base")
        .transport(Holding {
            server: server.clone(),
            signals: Mutex::new(Some((start, guard))),
        })
        .build()
        .unwrap();
    let mut first = Box::pin(
        client
            .request_device(&Requester::default())
            .await
            .unwrap()
            .wait(),
    );
    std::future::poll_fn(|cx| {
        assert!(first.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(first);
    let mut next = Box::pin(
        client
            .request_device(&Requester::default())
            .await
            .unwrap()
            .wait(),
    );
    std::future::poll_fn(|cx| {
        assert!(next.as_mut().poll(cx).is_pending());
        std::pin::Pin::new(&mut sent).poll(cx)
    })
    .await
    .unwrap();
    drop(next);
    assert!(closed.await.is_err());
    server.done();
}

#[client_test]
async fn only_the_calling_child_can_read_or_end_its_credential() {
    let server = StandIn::default();
    let client = server.client();
    let token = Secret::new(child());
    for (status, number, name, reason) in [
        (400, 1000, "bad_request", Refusal::Credential),
        (401, 1001, "unauthorized", Refusal::Credential),
        (403, 1002, "forbidden", Refusal::Forbidden),
        (
            404,
            11909,
            "agent_key_credential_not_found",
            Refusal::Credential,
        ),
        (
            400,
            11908,
            "agent_key_login_key_ineligible",
            Refusal::KeyIneligible,
        ),
    ] {
        for method in ["GET", "DELETE"] {
            server.expect(
                Step::post("agent-key/self", Value::Null, status, problem(number, name))
                    .empty(method)
                    .bearer(&child()),
            );
            let error = if method == "GET" {
                client.agent_key_self(&token).await.unwrap_err()
            } else {
                client.end_agent_key(&token).await.unwrap_err()
            };
            assert_eq!(error, DeviceError::Refused(reason));
            hidden(&error);
        }
    }
    for invalid in ["", "one two", "one\ntwo"] {
        let error = client
            .end_agent_key(&Secret::new(invalid))
            .await
            .unwrap_err();
        assert_eq!(error, DeviceError::InvalidRequest);
        assert!(error.never_sent());
    }
    server.done();
}

#[client_test]
async fn no_second_attempt_after_a_lost_decision_or_unreadable_delivery() {
    pause_native_clock();
    let server = StandIn::default();
    let client = server.client();
    let access = Secret::new(ACCESS);
    let code = Secret::new(CODE);
    server.expect(
        Step::post(
            "device/approve",
            json!({"user_code":CODE}),
            200,
            Value::Null,
        )
        .bearer(ACCESS)
        .lost(NoAnswer::Lost),
    );
    assert_eq!(
        client.approve(&access, &code).await,
        Err(DeviceError::Unavailable(NoAnswer::Lost))
    );
    server.expect(
        Step::post("logout", Value::Null, 503, problem(1001, "unauthorized"))
            .empty("POST")
            .bearer(ACCESS),
    );
    assert_eq!(client.logout_account(&access).await, Err(outage(503)));

    let mut bad = agent(true);
    bad["credential"] = ACCESS.into();
    server.expect(Step::post(REDEEM, json!({"code":CODE}), 200, bad));
    assert_eq!(
        client
            .redeem_login_code(&code, &Requester::default())
            .await
            .unwrap_err(),
        outage(200)
    );
    server.start(false);
    server.expect(Step::poll(false, 200, Value::Null).lost(NoAnswer::Status(StatusCode::OK)));
    let request = client.request_device(&Requester::default()).await.unwrap();
    assert_eq!(request.wait().await.unwrap_err(), outage(200));
    server.done();
}
