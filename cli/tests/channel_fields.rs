use serde_json::{Value, json};
use tokio::process::Command;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

async fn run(api: &MockServer, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_nyxid"))
        .arg("channel-bot")
        .args(args)
        .args([
            "--base-url",
            &api.uri(),
            "--access-token",
            "test-account",
            "--output",
            "json",
        ])
        .env("NYXID_LARK_VERIFICATION_TOKEN", "fixture-verification")
        .env("NYXID_LARK_ENCRYPT_KEY", "fixture-encrypt")
        .env("NYXID_NO_UPDATE_CHECK", "1")
        .env("NYXID_SKIP_SKILL_SELF_HEAL", "1")
        .env("TEST_CHANNEL_TOKEN", "fixture-bot")
        .env("CI", "1")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap()
}

#[tokio::test]
async fn registration_environment_is_scoped_to_the_selected_platform() {
    for platform in ["slack", "lark"] {
        let api = MockServer::start().await;
        let reply = json!({"id":"bot","platform":platform});
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(&reply))
            .expect(1)
            .mount(&api)
            .await;
        let output = run(
            &api,
            &[
                "register",
                "--platform",
                platform,
                "--label",
                "demo",
                "--token-env",
                "TEST_CHANNEL_TOKEN",
            ],
        )
        .await;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            reply
        );
        assert!(output.stderr.is_empty());
        let calls = api.received_requests().await.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].url.path(), "/api/v1/channel-bots");
        let mut body = json!({"platform":platform,"label":"demo","bot_token":"fixture-bot"});
        if platform == "lark" {
            body["verification_token"] = json!("fixture-verification");
            body["encrypt_key"] = json!("fixture-encrypt");
        }
        assert_eq!(calls[0].body_json::<Value>().unwrap(), body);
    }
}

#[tokio::test]
async fn update_looks_up_implicit_fields_once_and_preserves_explicit_clear() {
    for platform in ["slack", "whatsapp", "aurinko", "feishu"] {
        let api = MockServer::start().await;
        let reply = json!({"id":"bot","platform":platform});
        for verb in ["GET", "PATCH"] {
            Mock::given(method(verb))
                .respond_with(ResponseTemplate::new(200).set_body_json(&reply))
                .expect(1)
                .mount(&api)
                .await;
        }
        let mut args = vec!["update", "bot", "--label", " demo "];
        if platform == "feishu" {
            args.extend(["--encrypt-key", ""]);
        }
        let output = run(&api, &args).await;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            reply
        );
        let calls = api.received_requests().await.unwrap();
        assert_eq!(calls.len(), 2);
        for (call, verb) in calls.iter().zip(["GET", "PATCH"]) {
            assert_eq!(call.method.as_str(), verb);
            assert_eq!(call.url.path(), "/api/v1/channel-bots/bot");
        }
        let body = if platform == "feishu" {
            json!({"label":"demo","verification_token":"fixture-verification","encrypt_key":""})
        } else {
            json!({"label":"demo"})
        };
        assert_eq!(calls[1].body_json::<Value>().unwrap(), body);
    }
}
