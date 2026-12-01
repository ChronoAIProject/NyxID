use serde_json::{Value, json};
use std::{path::Path, process::Output};
use tokio::process::Command;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, method, path},
};

const POLL_SECRET: &str = "nyx_adc_fixture-poller-only";
const KEY_SECRET: &str =
    "nyxid_ag_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[tokio::test]
async fn plain_login_environment_opt_out_reaches_browser_config_before_any_device_request() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/public/config"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    let output = Command::new(env!("CARGO_BIN_EXE_nyxid"))
        .args(["login", "--base-url", &server.uri()])
        .env("HOME", home.path())
        .env("CI", "1")
        .env("NYXID_LOGIN_NO_DEVICE_FALLBACK", "1")
        .env("NYXID_NO_UPDATE_CHECK", "1")
        .env("NYXID_SKIP_SKILL_SELF_HEAL", "1")
        .env_remove("NYXID_TELEMETRY_DSN")
        .env_remove("NYXID_SHARE_ANALYTICS")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert!(!String::from_utf8_lossy(&output.stderr).contains("Detected CI"));
}

async fn run(home: &Path, args: &[&str]) -> Output {
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Command::new(env!("CARGO_BIN_EXE_nyxid"))
            .args(args)
            .env("HOME", home)
            .env("CI", "1")
            .env("NYXID_NO_UPDATE_CHECK", "1")
            .env("NYXID_SKIP_SKILL_SELF_HEAL", "1")
            .env_remove("NYXID_URL")
            .env_remove("NYXID_PROFILE")
            .env_remove("NYXID_API_KEY")
            .env_remove("NYXID_ACCESS_TOKEN")
            .env_remove("NYXID_TELEMETRY_DSN")
            .env_remove("NYXID_SHARE_ANALYTICS")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("CLI blocked or launched an interactive flow")
    .expect("run CLI")
}

fn output_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "stdout was not JSON: {} / {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[tokio::test]
async fn in_flight_account_request_never_retries_credentials_from_a_replaced_login() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    for same_instance in [false, true] {
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let reads = Arc::new(AtomicUsize::new(0));
        let refreshes = Arc::new(AtomicUsize::new(0));
        let logins = Arc::new(AtomicUsize::new(0));
        let router = axum::Router::new()
            .route(
                "/api/v1/auth/login-code/redeem",
                axum::routing::post({
                    let logins = logins.clone();
                    move |axum::Json(body): axum::Json<Value>| async move {
                        logins.fetch_add(1, Ordering::SeqCst);
                        let token = match body["code"].as_str().unwrap() {
                            "AAAA-BBBB" => "fixture-original-token",
                            "CCCC-DDDD" => "fixture-replacement-token",
                            _ => panic!("unexpected login code"),
                        };
                        axum::Json(json!({"auth_kind":"account_session",
                            "access_token":token,"refresh_token":format!("{token}-refresh")}))
                    }
                }),
            )
            .route(
                "/api/v1/users/me",
                axum::routing::get({
                    let started = started.clone();
                    let release = release.clone();
                    let reads = reads.clone();
                    move || async move {
                        reads.fetch_add(1, Ordering::SeqCst);
                        started.notify_one();
                        // Return the stale 401 only after the replacement login is durable.
                        // A fixed delay races process startup and native CA loading.
                        release.notified().await;
                        axum::http::StatusCode::UNAUTHORIZED
                    }
                }),
            )
            .route(
                "/api/v1/auth/refresh",
                axum::routing::post({
                    let refreshes = refreshes.clone();
                    move || async move {
                        refreshes.fetch_add(1, Ordering::SeqCst);
                        axum::http::StatusCode::UNAUTHORIZED
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let other = MockServer::start().await;
        let second = if same_instance {
            first.clone()
        } else {
            other.uri()
        };
        if !same_instance {
            Mock::given(method("POST"))
                .and(path("/api/v1/auth/login-code/redeem"))
                .and(body_partial_json(json!({"code":"CCCC-DDDD"})))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "auth_kind":"account_session", "access_token":"fixture-replacement-token",
                    "refresh_token":"fixture-replacement-token-refresh"
                })))
                .expect(1)
                .mount(&other)
                .await;
        }
        let home = tempfile::tempdir().unwrap();
        let login = run(
            home.path(),
            &[
                "login",
                "--code",
                "AAAA-BBBB",
                "--base-url",
                &first,
                "--output",
                "json",
            ],
        )
        .await;
        assert!(login.status.success());
        let request = run(home.path(), &["whoami", "--output", "json"]);
        let replace = async {
            tokio::time::timeout(std::time::Duration::from_secs(10), started.notified())
                .await
                .unwrap();
            let login = run(
                home.path(),
                &[
                    "login",
                    "--code",
                    "CCCC-DDDD",
                    "--base-url",
                    &second,
                    "--output",
                    "json",
                ],
            )
            .await;
            assert!(login.status.success());
            release.notify_one();
        };
        let (request, ()) = tokio::join!(request, replace);
        assert!(!request.status.success());
        assert_eq!(refreshes.load(Ordering::SeqCst), 0);
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(
            logins.load(Ordering::SeqCst),
            if same_instance { 2 } else { 1 }
        );
        assert_eq!(
            std::fs::read_to_string(home.path().join(".nyxid/access_token")).unwrap(),
            "fixture-replacement-token"
        );
        server.abort();
    }
}

async fn begin(server: &MockServer, home: &Path, mode: &str) -> String {
    let flow = if mode == "--agent-key" {
        "agent-key"
    } else {
        "device/v2"
    };
    Mock::given(method("POST")).and(path(format!("/api/v1/auth/{flow}/request")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"device_code": POLL_SECRET,
            "user_code": "ABCD-EFGH", "verification_uri": format!("{}/login/{flow}?user_code=must-strip", server.uri()),
            "expires_in": 600, "interval": 5}))).expect(1).mount(server).await;
    let out = run(
        home,
        &[
            "login",
            mode,
            "--no-wait",
            "--output",
            "json",
            "--profile",
            "agent",
            "--base-url",
            &server.uri(),
        ],
    )
    .await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let challenge = output_json(&out);
    assert_eq!(challenge["user_code"], "ABCD-EFGH");
    assert_eq!(
        challenge["verification_uri_complete"],
        challenge["verification_uri"]
    );
    assert!(
        !challenge["verification_uri"]
            .as_str()
            .unwrap()
            .contains('?')
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains(POLL_SECRET));
    assert!(!String::from_utf8_lossy(&out.stderr).contains(POLL_SECRET));
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1,
        "no-wait polled"
    );
    challenge["request_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn logout_never_removes_a_concurrent_replacement_login() {
    for restricted in [false, true] {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        for (code, delivery) in [
            (
                "AAAA-BBBB",
                if restricted {
                    key_delivery()
                } else {
                    json!({"auth_kind":"account_session","access_token":"fixture-original","refresh_token":"fixture-original-refresh"})
                },
            ),
            (
                "CCCC-DDDD",
                json!({"auth_kind":"account_session","access_token":"fixture-new","refresh_token":"fixture-new-refresh"}),
            ),
        ] {
            Mock::given(method("POST"))
                .and(path("/api/v1/auth/login-code/redeem"))
                .and(body_partial_json(json!({"code":code})))
                .respond_with(ResponseTemplate::new(200).set_body_json(delivery))
                .expect(1)
                .mount(&server)
                .await;
        }
        assert!(
            run(
                home.path(),
                &["login", "--code", "AAAA-BBBB", "--base-url", &server.uri()]
            )
            .await
            .status
            .success()
        );
        let logout_path = if restricted {
            "/api/v1/auth/agent-key/self"
        } else {
            "/api/v1/auth/logout"
        };
        Mock::given(method(if restricted { "DELETE" } else { "POST" }))
            .and(path(logout_path))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"ok":true}))
                    .set_delay(std::time::Duration::from_millis(750)),
            )
            .expect(1)
            .mount(&server)
            .await;
        let logout = run(home.path(), &["logout"]);
        let replace = async {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    if server
                        .received_requests()
                        .await
                        .unwrap()
                        .iter()
                        .any(|request| request.url.path() == logout_path)
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(
                run(
                    home.path(),
                    &["login", "--code", "CCCC-DDDD", "--base-url", &server.uri()]
                )
                .await
                .status
                .success()
            );
        };
        let (logout, ()) = tokio::join!(logout, replace);
        assert!(
            logout.status.success(),
            "{}",
            String::from_utf8_lossy(&logout.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(home.path().join(".nyxid/access_token")).unwrap(),
            "fixture-new"
        );
        assert_eq!(
            std::fs::read_to_string(home.path().join(".nyxid/refresh_token")).unwrap(),
            "fixture-new-refresh"
        );
    }
}

#[tokio::test]
async fn logout_rejects_unmatched_destination_without_forwarding_saved_credentials() {
    let server = MockServer::start().await;
    let other = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/login-code/redeem"))
        .respond_with(ResponseTemplate::new(200).set_body_json(key_delivery()))
        .expect(1)
        .mount(&server)
        .await;
    assert!(
        run(
            home.path(),
            &["login", "--code", "AAAA-BBBB", "--base-url", &server.uri()]
        )
        .await
        .status
        .success()
    );
    assert!(
        !run(home.path(), &["logout", "--base-url", &other.uri()])
            .await
            .status
            .success()
    );
    assert!(other.received_requests().await.unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(home.path().join(".nyxid/token")).unwrap(),
        KEY_SECRET
    );
}

fn key_delivery() -> Value {
    json!({"auth_kind": "agent_key", "credential": KEY_SECRET, "credential_id": "child", "credential_expires_at": null,
        "label": "fixture agent", "api_key": {"id": "parent", "name": "Restricted", "key_prefix": "nyxid_ag_fixture",
            "owner_type": "personal", "owner_id": "owner", "owner_name": "Fixture", "scopes": "read proxy",
            "allow_all_services": false, "allow_all_nodes": false, "allowed_service_ids": [], "allowed_node_ids": [],
            "expires_at": null, "rate_limit_per_second": 5, "rate_limit_burst": 10, "platform": null}})
}

#[tokio::test]
async fn no_wait_resume_stores_either_grant_and_repeats_never_poll_twice() {
    for (mode, restricted) in [
        ("--device", false),
        ("--device", true),
        ("--agent-key", true),
    ] {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        let id = begin(&server, home.path(), mode).await;
        let flow = if mode == "--agent-key" {
            "agent-key"
        } else {
            "device/v2"
        };
        Mock::given(method("POST")).and(path(format!("/api/v1/auth/{flow}/poll")))
            .and(body_partial_json(json!({"device_code": POLL_SECRET})))
            .respond_with(ResponseTemplate::new(200).set_body_json(if restricted { key_delivery() } else {
                json!({"auth_kind":"account_session", "access_token":"fixture-account-access", "refresh_token":"fixture-account-refresh"})
            })).expect(1).mount(&server).await;
        let out = run(
            home.path(),
            &["login", "resume", &id, "--once", "--output", "json"],
        )
        .await;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            output_json(&out)["auth"]["auth_kind"],
            if restricted {
                "agent_key"
            } else {
                "account_session"
            }
        );
        for secret in [
            POLL_SECRET,
            KEY_SECRET,
            "fixture-account-access",
            "fixture-account-refresh",
        ] {
            assert!(!String::from_utf8_lossy(&out.stdout).contains(secret));
            assert!(!String::from_utf8_lossy(&out.stderr).contains(secret));
        }
        let profile = home.path().join(".nyxid/profiles/agent");
        if restricted {
            assert_eq!(
                std::fs::read_to_string(profile.join("auth_kind")).unwrap(),
                "agent_key"
            );
            assert_eq!(
                std::fs::read_to_string(profile.join("token")).unwrap(),
                KEY_SECRET
            );
            assert!(!profile.join("refresh_token").exists());
        } else {
            assert_eq!(
                std::fs::read_to_string(profile.join("refresh_token")).unwrap(),
                "fixture-account-refresh"
            );
        }
        let again = run(
            home.path(),
            &["login", "resume", &id, "--once", "--output", "json"],
        )
        .await;
        assert_eq!(again.status.code(), Some(13));
        assert_eq!(
            output_json(&again)["error"]["code"],
            "login_already_delivered"
        );
        assert!(
            !std::fs::read_to_string(home.path().join(format!(".nyxid/pending-logins/{id}.json")))
                .unwrap()
                .contains(POLL_SECRET)
        );
    }
}

#[tokio::test]
async fn resume_states_are_distinct_and_destination_checks_precede_network() {
    for (code, expected_exit, expected_code) in [
        (11202, 10, "login_pending"),
        (11204, 11, "login_denied"),
        (11201, 12, "login_expired"),
        (11205, 13, "login_already_delivered"),
        (11206, 14, "login_rate_limited"),
    ] {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        let id = begin(&server, home.path(), "--device").await;
        let wrong = run(
            home.path(),
            &[
                "login",
                "resume",
                &id,
                "--profile",
                "other",
                "--once",
                "--output",
                "json",
            ],
        )
        .await;
        assert_eq!(wrong.status.code(), Some(17));
        let wrong = run(
            home.path(),
            &[
                "login",
                "resume",
                &id,
                "--base-url",
                "http://127.0.0.1:1",
                "--once",
                "--output",
                "json",
            ],
        )
        .await;
        assert_eq!(wrong.status.code(), Some(17));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/device/v2/poll"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({"error_code": code, "message": POLL_SECRET})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let out = run(
            home.path(),
            &["login", "resume", &id, "--once", "--output", "json"],
        )
        .await;
        assert_eq!(out.status.code(), Some(expected_exit));
        assert_eq!(output_json(&out)["error"]["code"], expected_code);
        assert!(!String::from_utf8_lossy(&out.stdout).contains(POLL_SECRET));
        assert!(!String::from_utf8_lossy(&out.stderr).contains(POLL_SECRET));
    }
}

#[tokio::test]
async fn explicit_restricted_resume_rejects_account_delivery() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let id = begin(&server, home.path(), "--agent-key").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/agent-key/poll"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "unrequested-access", "refresh_token": "unrequested-refresh"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/logout"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let out = run(
        home.path(),
        &["login", "resume", &id, "--once", "--output", "json"],
    )
    .await;
    assert_eq!(out.status.code(), Some(19));
    assert!(!home.path().join(".nyxid/profiles/agent/token").exists());
    assert!(
        !home
            .path()
            .join(".nyxid/profiles/agent/refresh_token")
            .exists()
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains("unrequested"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("unrequested"));
}

#[tokio::test]
async fn pending_response_completion_sets_the_persisted_resume_deadline() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let id = begin(&server, home.path(), "--device").await;
    let received_at = std::sync::Arc::new(std::sync::Mutex::new(None));
    let received = received_at.clone();
    let delay = std::time::Duration::from_millis(350);
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/device/v2/poll"))
        .respond_with(move |_: &wiremock::Request| {
            *received.lock().unwrap() = Some(chrono::Utc::now());
            ResponseTemplate::new(400)
                .set_delay(delay)
                .set_body_json(json!({"error_code": 11202}))
        })
        .expect(1)
        .mount(&server)
        .await;
    let args = ["login", "resume", &id, "--once", "--output", "json"];
    let out = run(home.path(), &args).await;
    assert_eq!(out.status.code(), Some(10));
    let pending_path = home.path().join(format!(".nyxid/pending-logins/{id}.json"));
    let pending: Value = serde_json::from_slice(&std::fs::read(&pending_path).unwrap()).unwrap();
    let next_poll_at =
        chrono::DateTime::parse_from_rfc3339(pending["next_poll_at"].as_str().unwrap()).unwrap();
    let earliest = received_at.lock().unwrap().unwrap()
        + chrono::Duration::from_std(delay).unwrap()
        + chrono::Duration::seconds(5);
    assert!(
        next_poll_at >= earliest,
        "deadline precedes response + interval"
    );
    let out = run(home.path(), &args).await;
    assert_eq!(out.status.code(), Some(10));
    assert_eq!(output_json(&out)["error"]["code"], "login_pending");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(pending_path).unwrap()).unwrap(),
        pending
    );
}

#[tokio::test]
async fn resume_expires_without_a_final_poll_when_interval_exceeds_remaining_lifetime() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let id = begin(&server, home.path(), "--device").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/device/v2/poll"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error_code": 11204})))
        .expect(0)
        .mount(&server)
        .await;
    let pending_path = home.path().join(format!(".nyxid/pending-logins/{id}.json"));
    let mut pending: Value =
        serde_json::from_slice(&std::fs::read(&pending_path).unwrap()).unwrap();
    pending["interval"] = u64::MAX.into();
    pending["expires_at"] = (chrono::Utc::now() + chrono::Duration::milliseconds(750))
        .to_rfc3339()
        .into();
    std::fs::write(&pending_path, serde_json::to_vec(&pending).unwrap()).unwrap();
    let out = run(home.path(), &["login", "resume", &id, "--output", "json"]).await;
    assert_eq!(out.status.code(), Some(12));
    assert_eq!(output_json(&out)["error"]["code"], "login_expired");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let pending: Value = serde_json::from_slice(&std::fs::read(pending_path).unwrap()).unwrap();
    assert_eq!(pending["state"], "login_expired");
    assert_eq!(pending["device_code"], "");
}

#[tokio::test]
async fn resume_persists_server_slowdown_above_sixty_seconds() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let id = begin(&server, home.path(), "--device").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/device/v2/poll"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({
            "error_code": 11203, "interval": 125
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = run(
        home.path(),
        &["login", "resume", &id, "--once", "--output", "json"],
    )
    .await;
    assert_eq!(out.status.code(), Some(10));
    let pending: Value = serde_json::from_slice(
        &std::fs::read(home.path().join(format!(".nyxid/pending-logins/{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(pending["interval"], 125);
    assert_eq!(pending["state"], "pending");
    let out = run(
        home.path(),
        &["login", "resume", &id, "--once", "--output", "json"],
    )
    .await;
    assert_eq!(out.status.code(), Some(10));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn final_resume_record_failure_reports_one_truthful_success() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let id = begin(&server, home.path(), "--device").await;
    let pending_path = home.path().join(format!(".nyxid/pending-logins/{id}.json"));
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/device/v2/poll"))
        .respond_with(move |_: &wiremock::Request| {
            std::fs::remove_file(&pending_path).unwrap();
            std::fs::create_dir(&pending_path).unwrap();
            ResponseTemplate::new(200).set_body_json(
                json!({"access_token":"saved-access", "refresh_token":"saved-refresh"}),
            )
        })
        .expect(1)
        .mount(&server)
        .await;
    let result = run(
        home.path(),
        &["login", "resume", &id, "--once", "--output", "json"],
    )
    .await;
    assert!(result.status.success());
    let status = output_json(&result);
    assert_eq!(status["status"], "authenticated");
    assert_eq!(status["resume_state_saved"], false);
    assert_eq!(
        std::fs::read_to_string(home.path().join(".nyxid/profiles/agent/refresh_token")).unwrap(),
        "saved-refresh"
    );
    assert!(!String::from_utf8_lossy(&result.stdout).contains("saved-access"));
}

#[tokio::test]
async fn resume_directory_and_lock_errors_have_stable_json_storage_error() {
    for blocker in ["pending-logins", "lock"] {
        let home = tempfile::tempdir().unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let nyxid = home.path().join(".nyxid");
        std::fs::create_dir(&nyxid).unwrap();
        if blocker == "pending-logins" {
            std::fs::write(nyxid.join(blocker), "fixture").unwrap();
        } else {
            std::fs::create_dir_all(nyxid.join(format!("pending-logins/{id}.lock"))).unwrap();
        }
        let result = run(
            home.path(),
            &["login", "resume", id, "--once", "--output", "json"],
        )
        .await;
        assert_eq!(result.status.code(), Some(21));
        assert_eq!(
            output_json(&result)["error"]["code"],
            "login_storage_failed"
        );
    }
}

#[tokio::test]
async fn failed_destination_save_clears_partial_credentials_and_revokes_either_grant() {
    for restricted in [false, true] {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        let id = begin(&server, home.path(), "--device").await;
        let profile = home.path().join(".nyxid/profiles/agent");
        std::fs::create_dir_all(profile.join("base_url")).unwrap();
        std::fs::write(profile.join("access_token"), "old-account-token").unwrap();
        std::fs::write(profile.join("token"), "old-agent-token").unwrap();
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/device/v2/poll"))
            .respond_with(ResponseTemplate::new(200).set_body_json(if restricted {
                key_delivery()
            } else {
                json!({"access_token":"new-access", "refresh_token":"new-refresh"})
            }))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method(if restricted { "DELETE" } else { "POST" }))
            .and(path(if restricted {
                "/api/v1/auth/agent-key/self"
            } else {
                "/api/v1/auth/logout"
            }))
            .and(wiremock::matchers::header(
                "authorization",
                if restricted {
                    format!("Bearer {KEY_SECRET}")
                } else {
                    "Bearer new-access".into()
                },
            ))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let output = run(
            home.path(),
            &["login", "resume", &id, "--once", "--output", "json"],
        )
        .await;
        assert_eq!(output.status.code(), Some(21));
        assert_eq!(
            output_json(&output)["error"]["code"],
            "login_storage_failed"
        );
        for name in [
            "token",
            "access_token",
            "refresh_token",
            "auth_kind",
            "agent_key.json",
        ] {
            assert!(
                !profile.join(name).exists(),
                "partial credential remained: {name}"
            );
        }
        for secret in ["new-access", "new-refresh", KEY_SECRET] {
            assert!(!String::from_utf8_lossy(&output.stdout).contains(secret));
            assert!(!String::from_utf8_lossy(&output.stderr).contains(secret));
        }
    }
}

#[tokio::test]
async fn all_cli_login_links_require_manual_code_entry() {
    for mode in [None, Some("--device"), Some("--agent-key")] {
        for json_output in [false, true] {
            let server = MockServer::start().await;
            let home = tempfile::tempdir().unwrap();
            let flow = if mode == Some("--agent-key") {
                "agent-key"
            } else {
                "device/v2"
            };
            let route = if mode == Some("--agent-key") {
                "agent-key"
            } else {
                "device"
            };
            let bare = format!("{}/login/{route}", server.uri());
            Mock::given(method("POST"))
                .and(path(format!("/api/v1/auth/{flow}/request")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "device_code": POLL_SECRET, "user_code": "ABCD-EFGH",
                    "verification_uri": format!("{bare}?user_code=ABCD-EFGH&device_code={POLL_SECRET}#ABCD-EFGH"),
                    "verification_uri_complete": format!("{bare}?user_code=ABCD-EFGH"),
                    "expires_in": 300, "interval": 5
                })))
                .expect(1).mount(&server).await;
            let base = server.uri();
            let mut args = vec!["login", "--base-url", &base, "--no-wait"];
            if let Some(mode) = mode {
                args.push(mode);
            }
            if json_output {
                args.extend(["--output", "json"]);
            }
            let output = run(home.path(), &args).await;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            if json_output {
                let result = output_json(&output);
                assert_eq!(result["user_code"], "ABCD-EFGH");
                assert_eq!(result["verification_uri"], bare);
                assert_eq!(result["verification_uri_complete"], bare);
            } else {
                let printed = String::from_utf8_lossy(&output.stderr);
                assert!(printed.contains("One-time code: ABCD-EFGH"));
                assert!(printed.contains(&format!("Open {bare} and enter the code above")));
                assert!(!printed.contains("user_code="));
            }
            assert!(!String::from_utf8_lossy(&output.stdout).contains(POLL_SECRET));
            assert!(!String::from_utf8_lossy(&output.stderr).contains(POLL_SECRET));
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
        }
    }
}

#[tokio::test]
async fn login_scope_flags_return_code_free_approval_link_without_login_or_polling() {
    for (mode, flow, approval_path) in [
        ("--device", "device/v2", "/login/device"),
        ("--agent-key", "agent-key", "/login/agent-key"),
    ] {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        Mock::given(method("POST"))
            .and(path(format!("/api/v1/auth/{flow}/request")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_code": POLL_SECRET, "user_code": "ABCD-EFGH",
                "verification_uri": format!("{}{approval_path}?unknown=discard#fragment", server.uri()),
                "expires_in": 300, "interval": 5
            })))
            .expect(1)
            .mount(&server).await;
        let output = run(
            home.path(),
            &[
                "login",
                mode,
                "--base-url",
                &server.uri(),
                "--profile",
                "mail-agent",
                "--no-wait",
                "--output",
                "json",
                "--scopes",
                "read,proxy",
                "--service",
                "api-google-gmail",
                "--service",
                "api-github",
                "--service-permission",
                "api-google-gmail::https://www.googleapis.com/auth/gmail.readonly",
                "--service-permission",
                "api-github::repo",
                "--key-source",
                "new",
                "--key-name",
                "Mail + code & tools",
                "--expiry-days",
                "30",
                "--platform",
                "codex",
            ],
        )
        .await;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result = output_json(&output);
        let complete =
            url::Url::parse(result["verification_uri_complete"].as_str().unwrap()).unwrap();
        let pairs: std::collections::HashMap<_, _> = complete.query_pairs().collect();
        assert_eq!(complete.path(), approval_path);
        assert!(complete.fragment().is_none());
        assert!(!pairs.contains_key("user_code"));
        assert!(!pairs.contains_key("device_code"));
        assert!(!complete.as_str().contains("ABCD-EFGH"));
        assert_eq!(result["user_code"], "ABCD-EFGH");
        assert_eq!(pairs["login_type"], "agent");
        assert_eq!(pairs["key_source"], "new");
        assert_eq!(pairs["key_name"], "Mail + code & tools");
        assert_eq!(pairs["permissions"], "read,proxy");
        assert_eq!(pairs["services"], "api-google-gmail,api-github");
        assert_eq!(
            pairs["service_permissions"],
            "api-google-gmail::https://www.googleapis.com/auth/gmail.readonly,api-github::repo"
        );
        assert_eq!(pairs["expiry_days"], "30");
        assert_eq!(pairs["platform"], "codex");
        assert!(!pairs.contains_key("unknown"));
        assert!(!result["verification_uri"].as_str().unwrap().contains('?'));
        assert!(!String::from_utf8_lossy(&output.stdout).contains(POLL_SECRET));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(POLL_SECRET));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        assert!(
            !home
                .path()
                .join(".nyxid/profiles/mail-agent/access_token")
                .exists()
        );
    }
}

#[tokio::test]
async fn hinted_login_never_falls_back_to_account_callback_on_unsupported_backend() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/device/v2/request"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let output = run(
        home.path(),
        &[
            "login",
            "--device",
            "--scopes",
            "read,proxy",
            "--base-url",
            &server.uri(),
        ],
    )
    .await;
    assert_eq!(output.status.code(), Some(20));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn invalid_login_preferences_fail_before_request_creation() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    for extra in [
        vec!["--scopes", "root"],
        vec!["--service", "../users"],
        vec!["--service-permission", "repo"],
        vec!["--agent-key", "--login-type", "full"],
        vec!["--callback", "--scopes", "read"],
        vec![
            "--scopes",
            "read",
            "resume",
            "00000000-0000-0000-0000-000000000000",
        ],
    ] {
        let uri = server.uri();
        let mut args = vec!["login", "--base-url", &uri];
        args.extend(extra);
        let output = run(home.path(), &args).await;
        assert!(!output.status.success());
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!home.path().join(".nyxid/pending-logins").exists());
}

#[tokio::test]
async fn public_catalog_discovery_never_sends_or_refreshes_saved_credentials() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    for (command, endpoint, body) in [
        (
            vec!["list", "--all"],
            "/api/v1/catalog",
            json!({"entries":[{"slug":"gmail", "scope_catalog":[{"scope":"mail.read", "label":"Read mail"}]}]}),
        ),
        (
            vec!["show", "gmail"],
            "/api/v1/catalog/gmail",
            json!({"slug":"gmail", "scope_catalog":[{"scope":"mail.read", "label":"Read mail"}]}),
        ),
        (
            vec!["endpoints", "gmail"],
            "/api/v1/catalog/gmail/endpoints",
            json!({"endpoints":[{"method":"GET", "path":"/messages"}]}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(&body))
            .expect(2)
            .mount(&server)
            .await;
        for saved in [false, true] {
            let dir = home.path().join(".nyxid");
            if saved {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("access_token"), "private-saved-token").unwrap();
                std::fs::write(dir.join("refresh_token"), "private-saved-refresh").unwrap();
            }
            let uri = server.uri();
            let mut args = vec!["catalog"];
            args.extend(command.clone());
            args.extend(["--public", "--base-url", &uri, "--output", "json"]);
            let output = run(home.path(), &args).await;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output_json(&output), body);
            if saved {
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 6);
    for request in requests {
        assert!(request.headers.get("authorization").is_none());
        assert!(request.headers.get("x-api-key").is_none());
        assert!(request.headers.get("cookie").is_none());
        if request.url.path() == "/api/v1/catalog" {
            assert_eq!(request.url.query(), Some("include_all=true"));
        }
    }
}

#[tokio::test]
async fn mcp_discovery_uses_granted_profile_and_preserves_server_scope_and_schemas() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let id = begin(&server, home.path(), "--agent-key").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/agent-key/poll"))
        .respond_with(ResponseTemplate::new(200).set_body_json(key_delivery()))
        .expect(1)
        .mount(&server)
        .await;
    let output = run(
        home.path(),
        &["login", "resume", &id, "--once", "--output", "json"],
    )
    .await;
    assert!(output.status.success());
    let catalog = json!({
        "services": [{"service_id":"allowed", "service_slug":"gmail-personal", "service_name":"Mail", "recommended_skills":["gmail"], "endpoints":[{"endpoint_id":"read", "method":"GET", "path":"/messages", "parameters":{"query":{"type":"string"}}}]}],
        "total_services":1, "total_endpoints":1,
        "diagnostics":{"service_scope_restricted":true, "unavailable_services":0}
    });
    Mock::given(method("GET"))
        .and(path("/api/v1/mcp/config"))
        .and(wiremock::matchers::header(
            "authorization",
            format!("Bearer {KEY_SECRET}"),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(&catalog))
        .expect(1)
        .mount(&server)
        .await;
    let output = run(
        home.path(),
        &["mcp", "discover", "--profile", "agent", "--output", "json"],
    )
    .await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output_json(&output), catalog);
    assert!(!String::from_utf8_lossy(&output.stdout).contains(KEY_SECRET));
    assert!(
        !server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .any(|r| r.url.path().contains("/refresh"))
    );
}

#[tokio::test]
async fn logout_renews_expired_access_only_for_the_saved_login() {
    for refresh_status in [200, 401, 503] {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().unwrap();
        let access = uuid::Uuid::new_v4().to_string();
        let refresh = uuid::Uuid::new_v4().to_string();
        let successor = uuid::Uuid::new_v4().to_string();
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/login-code/redeem"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "auth_kind":"account_session", "access_token":access, "refresh_token":refresh
            })))
            .mount(&server)
            .await;
        assert!(
            run(
                home.path(),
                &["login", "--code", "AAAA-BBBB", "--base-url", &server.uri()]
            )
            .await
            .status
            .success()
        );
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/logout"))
            .and(wiremock::matchers::header(
                "authorization",
                format!("Bearer {access}"),
            ))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST")).and(path("/api/v1/auth/refresh"))
            .and(body_partial_json(json!({"refresh_token":refresh})))
            .respond_with(ResponseTemplate::new(refresh_status).set_body_json(if refresh_status==200 {
                json!({"access_token":successor,"refresh_token":uuid::Uuid::new_v4().to_string()})
            } else {json!({"error":"unauthorized","details":{"reason":"session_revoked"}})}))
            .expect(1).mount(&server).await;
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/logout"))
            .and(wiremock::matchers::header(
                "authorization",
                format!("Bearer {successor}"),
            ))
            .respond_with(ResponseTemplate::new(200))
            .expect(if refresh_status == 200 { 1 } else { 0 })
            .mount(&server)
            .await;
        let output = run(home.path(), &["logout"]).await;
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.contains("could not be confirmed"),
            refresh_status == 503
        );
        assert_eq!(stderr.contains("already invalid"), refresh_status == 401);
        assert_eq!(
            stderr.contains("revoked on the server"),
            refresh_status == 200
        );
        assert!(!home.path().join(".nyxid/access_token").exists());
        assert!(!home.path().join(".nyxid/refresh_token").exists());
        for secret in [&access, &refresh, &successor] {
            assert!(!stderr.contains(secret));
        }
        server.verify().await;
    }
}
