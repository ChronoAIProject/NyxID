use std::{process::Output, time::Duration};

use serde_json::{Value, json};
use tokio::process::Command;
use uuid::Uuid;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};

#[path = "whoami_identity/mfa.rs"]
mod mfa;

const ME: &str = "/api/v1/users/me";
const IDENTITY: &str = "/api/v1/users/me?view=identity";

fn identity() -> Value {
    json!({
        "id": "subject", "credential_type": "agent_key", "agent_key_id": "parent",
        "scopes": ["proxy"], "allow_all_services": false,
        "allowed_service_ids": ["granted-service"], "status": "active"
    })
}

fn child_metadata() -> Value {
    json!({
        "api_key": {
            "id": "parent", "name": "Test key", "key_prefix": "fixture",
            "owner_type": "personal", "owner_id": "subject", "owner_name": "Example",
            "scopes": "proxy", "allow_all_services": false, "allow_all_nodes": false,
            "allowed_service_ids": ["granted-service"], "allowed_node_ids": []
        },
        "credential_id": "child", "label": "Fixture profile"
    })
}

struct Fixture {
    home: tempfile::TempDir,
    server: MockServer,
    saved: String,
    alias: String,
    default: String,
    custom: String,
    explicit: String,
}

impl Fixture {
    async fn new() -> Self {
        let fixture = Self {
            home: tempfile::tempdir().unwrap(),
            server: MockServer::start().await,
            saved: Uuid::new_v4().to_string(),
            alias: Uuid::new_v4().to_string(),
            default: format!("nyx_{}", Uuid::new_v4().simple()),
            custom: format!("nyx_{}", Uuid::new_v4().simple()),
            explicit: format!("nyxid_ag_{}", Uuid::new_v4().simple()),
        };
        let dir = fixture.home.path().join(".nyxid/profiles/fixture");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, value) in [
            ("auth_kind", "agent_key".to_string()),
            ("token", fixture.saved.clone()),
            ("agent_key.json", child_metadata().to_string()),
            ("base_url", fixture.server.uri()),
            ("refresh_token", Uuid::new_v4().to_string()),
        ] {
            std::fs::write(dir.join(name), value).unwrap();
        }
        fixture
    }

    fn command(&self, name: &str, output: &str) -> Command {
        let mut command = self.command_with_home(name, output, self.home.path());
        command.args(["--profile", "fixture"]);
        command
    }

    fn command_with_home(&self, name: &str, output: &str, home: &std::path::Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nyxid"));
        command
            .env("HOME", home)
            .env("CI", "1")
            .env("NYXID_NO_UPDATE_CHECK", "1")
            .env("NYXID_SKIP_SKILL_SELF_HEAL", "1")
            .env_remove("NYXID_ACCESS_TOKEN")
            .env_remove("NYXID_API_KEY")
            .env_remove("NYXID_PROFILE")
            .env_remove("NYXID_BASE_URL")
            .env_remove("NYXID_URL")
            .env_remove("NYXID_TELEMETRY_DSN")
            .env_remove("NYXID_SHARE_ANALYTICS")
            .env_remove("NYXID_3654_CUSTOM")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .args(name.split_ascii_whitespace())
            .args(["--base-url", &self.server.uri(), "--output", output]);
        command
    }

    async fn me(&self, credential: &str, status: u16, body: &Value) {
        Mock::given(method("GET"))
            .and(path(ME))
            .and(header("Authorization", format!("Bearer {credential}")))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .expect(1)
            .named("current identity")
            .mount(&self.server)
            .await;
    }

    async fn run(&self, mut command: Command) -> Output {
        tokio::time::timeout(Duration::from_secs(30), command.output())
            .await
            .unwrap()
            .unwrap()
    }

    async fn assert_requests(&self, paths: &[&str]) {
        let requests = self.server.received_requests().await.unwrap();
        assert_eq!(
            requests
                .iter()
                .map(|r| &r.url[url::Position::BeforePath..])
                .collect::<Vec<_>>(),
            paths
        );
        self.server.verify().await;
        self.server.reset().await;
    }

    async fn inventory(&self) {
        for (url, body) in [
            ("/api/v1/keys", json!({"keys": []})),
            ("/api/v1/api-keys", json!({"keys": []})),
            ("/api/v1/nodes", json!({"nodes": []})),
        ] {
            Mock::given(method("GET"))
                .and(path(url))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(1)
                .mount(&self.server)
                .await;
        }
    }
}

#[derive(Clone, Copy)]
enum Source {
    Explicit,
    Default,
    Alias,
    Custom,
    Saved,
    CustomMissing,
}

impl Source {
    fn select(self, f: &Fixture, command: &mut Command) {
        match self {
            Self::Explicit => {
                command
                    .args(["--access-token", &f.explicit])
                    .env("NYXID_3654_CUSTOM", &f.custom)
                    .env("NYXID_ACCESS_TOKEN", &f.default)
                    .env("NYXID_API_KEY", &f.alias);
            }
            Self::Default => {
                command
                    .env("NYXID_ACCESS_TOKEN", &f.default)
                    .env("NYXID_API_KEY", &f.alias);
            }
            Self::Alias => {
                command.env("NYXID_API_KEY", &f.alias);
            }
            Self::Custom => {
                command
                    .args(["--access-token-env", "NYXID_3654_CUSTOM"])
                    .env("NYXID_3654_CUSTOM", &f.custom)
                    .env("NYXID_ACCESS_TOKEN", &f.default)
                    .env("NYXID_API_KEY", &f.alias);
            }
            Self::Saved => {}
            Self::CustomMissing => {
                command
                    .args(["--access-token-env", "NYXID_3654_CUSTOM"])
                    .env("NYXID_ACCESS_TOKEN", &f.default)
                    .env("NYXID_API_KEY", &f.alias);
            }
        }
    }

    fn credential(self, f: &Fixture) -> &str {
        match self {
            Self::Explicit => &f.explicit,
            Self::Default => &f.default,
            Self::Alias => &f.alias,
            Self::Custom => &f.custom,
            Self::Saved | Self::CustomMissing => &f.saved,
        }
    }
}

#[tokio::test]
async fn whoami_agent_key_json_is_minimal() {
    let f = Fixture::new().await;
    for source in [
        Source::Explicit,
        Source::Alias,
        Source::Custom,
        Source::Saved,
    ] {
        let mut body = identity();
        body["email"] = json!("private@example.test");
        body["key"] = json!({"label": "private"});
        f.me(source.credential(&f), 200, &body).await;
        let mut command = f.command("whoami", "json");
        source.select(&f, &mut command);
        let output = f.run(command).await;
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            identity()
        );
        f.assert_requests(&[IDENTITY]).await;
    }
}

#[tokio::test]
async fn whoami_agent_key_table_has_no_account_fields() {
    let f = Fixture::new().await;
    for source in [
        Source::Alias,
        Source::Explicit,
        Source::Custom,
        Source::Saved,
    ] {
        f.me(source.credential(&f), 200, &identity()).await;
        let mut command = f.command("whoami", "table");
        source.select(&f, &mut command);
        assert_agent_key_table(f.run(command).await, "granted-service");
        f.assert_requests(&[IDENTITY]).await;
    }
    for (all, expected) in [
        (false, "None"),
        (true, "All services; execution restrictions still apply"),
    ] {
        let mut body = identity();
        body["allow_all_services"] = json!(all);
        body["allowed_service_ids"] = json!([]);
        f.me(&f.alias, 200, &body).await;
        let mut command = f.command("whoami", "table");
        Source::Alias.select(&f, &mut command);
        assert_agent_key_table(f.run(command).await, expected);
        f.assert_requests(&[IDENTITY]).await;
    }
}

fn assert_agent_key_table(output: Output, services: &str) {
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "Authentication: Agent Key\nSubject ID: subject\nAgent Key ID: parent\nScopes: proxy\nServices: {services}\nStatus: active\n"
        )
    );
}

#[tokio::test]
async fn whoami_environment_agent_key_works_without_a_profile() {
    let f = Fixture::new().await;
    for format in ["json", "table"] {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(home.path().read_dir().unwrap().count(), 0);
        f.me(&f.alias, 200, &identity()).await;
        let mut command = f.command_with_home("whoami", format, home.path());
        Source::Alias.select(&f, &mut command);
        let output = f.run(command).await;
        if format == "table" {
            assert_agent_key_table(output, "granted-service");
        } else {
            assert_eq!(output.status.code(), Some(0));
            assert!(output.stderr.is_empty());
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                identity()
            );
        }
        f.assert_requests(&[IDENTITY]).await;
    }
}

#[tokio::test]
async fn whoami_credential_precedence_is_preserved() {
    let f = Fixture::new().await;
    for source in [
        Source::Explicit,
        Source::Default,
        Source::Alias,
        Source::Custom,
        Source::CustomMissing,
        Source::Saved,
    ] {
        f.me(source.credential(&f), 200, &identity()).await;
        let mut command = f.command("whoami", "json");
        source.select(&f, &mut command);
        assert_eq!(f.run(command).await.status.code(), Some(0));
        f.assert_requests(&[IDENTITY]).await;
    }
}

#[tokio::test]
async fn whoami_rejected_keys_never_refresh_or_switch_identity() {
    let f = Fixture::new().await;
    for source in [
        Source::Explicit,
        Source::Alias,
        Source::Custom,
        Source::Saved,
    ] {
        for (status, action) in [(401, "renew"), (403, "re-grant"), (429, "retry")] {
            for format in ["table", "json"] {
                f.me(
                    source.credential(&f),
                    status,
                    &json!({
                        "error": "refused", "error_code": 1001,
                        "message": "Run nyxid login",
                        "details": {"hint": "Switch to a personal account"}
                    }),
                )
                .await;
                let mut command = f.command("whoami", format);
                source.select(&f, &mut command);
                let output = f.run(command).await;
                let saved_rejection = matches!(source, Source::Saved) && status == 401;
                assert_eq!(
                    output.status.code(),
                    Some(if saved_rejection { 3 } else { 1 })
                );
                assert!(output.stdout.is_empty());
                let error = String::from_utf8(output.stderr).unwrap().to_lowercase();
                assert!(error.contains("agent key") && error.contains("key owner"));
                assert!(error.contains(action));
                assert!(!error.contains("nyxid login"));
                assert!(!error.contains("personal account"));
                if format == "json" {
                    let body: Value = serde_json::from_str(&error).unwrap();
                    if saved_rejection {
                        assert_eq!(body["error"], "agent_key_rejected");
                        assert_eq!(body["action"], "contact_key_owner");
                    } else {
                        assert_eq!(body["status"], status);
                        assert_eq!(body["path"], "/users/me");
                    }
                }
                f.assert_requests(&[IDENTITY]).await;
            }
        }
    }
}

#[tokio::test]
async fn whoami_malformed_agent_identity_fails_closed() {
    let f = Fixture::new().await;
    for field in identity().as_object().unwrap().keys() {
        for replacement in [None, Some(json!({"invalid": true}))] {
            let mut invalid = identity();
            let fields = invalid.as_object_mut().unwrap();
            if let Some(value) = replacement {
                fields.insert(field.clone(), value);
            } else {
                fields.remove(field);
            }
            f.me(&f.alias, 200, &invalid).await;
            let mut command = f.command("whoami", "table");
            Source::Alias.select(&f, &mut command);
            let output = f.run(command).await;
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(error.contains("invalid Agent Key identity"));
            assert!(!error.contains("Subject ID:"));
            f.assert_requests(&[IDENTITY]).await;
        }
    }
}

#[tokio::test]
async fn whoami_human_output_remains_compatible() {
    let f = Fixture::new().await;
    let body = json!({"id": "human", "email": "human@example.test", "is_admin": true});
    for format in ["table", "json"] {
        f.me("fixture-human-bearer", 200, &body).await;
        let mut command = f.command("whoami", format);
        command.args(["--access-token", "fixture-human-bearer"]);
        let output = f.run(command).await;
        assert_eq!(output.status.code(), Some(0));
        if format == "json" {
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                body
            );
            assert!(output.stderr.is_empty());
        } else {
            assert_eq!(
                String::from_utf8(output.stderr).unwrap(),
                "User ID:  human\nEmail:    human@example.test\nName:     -\nRole:     admin\nMFA:      disabled\nVerified: no\n"
            );
            assert!(output.stdout.is_empty());
        }
        f.assert_requests(&[ME]).await;
    }
}

fn profile_denial() -> Value {
    json!({"error": "forbidden", "error_code": 1002, "details": {
        "reason": "credential_type_unsupported", "credential_type": "api_key"
    }})
}

#[tokio::test]
async fn status_saved_agent_key_keeps_account_section_unavailable() {
    let f = Fixture::new().await;
    for format in ["table", "json"] {
        let self_path = "/api/v1/auth/agent-key/self";
        Mock::given(method("GET"))
            .and(path(self_path))
            .respond_with(ResponseTemplate::new(200).set_body_json(child_metadata()))
            .expect(1)
            .mount(&f.server)
            .await;
        f.me(&f.saved, 403, &profile_denial()).await;
        f.inventory().await;
        let output = f.run(f.command("status", format)).await;
        assert_eq!(output.status.code(), Some(0));
        if format == "json" {
            let body = serde_json::from_slice::<Value>(&output.stdout).unwrap();
            assert_eq!(body["user"], Value::Null);
            assert_eq!(body["auth"]["label"], "Fixture profile");
        } else {
            let table = String::from_utf8(output.stderr).unwrap();
            assert!(table.contains("Account: unavailable with this key's scope"));
            assert!(table.contains("Fixture profile"));
        }
        f.assert_requests(&[
            self_path,
            ME,
            "/api/v1/keys",
            "/api/v1/api-keys",
            "/api/v1/nodes",
        ])
        .await;
    }
}

#[tokio::test]
async fn status_refuses_explicit_and_environment_agent_keys() {
    let f = Fixture::new().await;
    for source in [Source::Explicit, Source::Alias] {
        f.me(source.credential(&f), 403, &profile_denial()).await;
        let mut command = f.command("status", "json");
        source.select(&f, &mut command);
        let output = f.run(command).await;
        assert_eq!(output.status.code(), Some(1));
        let error = serde_json::from_slice::<Value>(&output.stderr).unwrap();
        assert_eq!(error["status"], 403);
        assert_eq!(error["path"], "/users/me");
        assert_eq!(
            error["body"]["details"]["reason"],
            "credential_type_unsupported"
        );
        assert_eq!(error["body"]["details"]["credential_type"], "api_key");
        assert!(output.stdout.is_empty());
        f.assert_requests(&[ME]).await;
    }
}

#[tokio::test]
async fn status_human_account_output_is_unchanged() {
    let f = Fixture::new().await;
    let body = json!({"id": "human", "email": "human@example.test", "role": "operator"});
    f.me(&f.explicit, 200, &body).await;
    f.inventory().await;
    let mut command = f.command("status", "json");
    Source::Explicit.select(&f, &mut command);
    let output = f.run(command).await;
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({
            "user": body, "api_keys": [], "services": [], "nodes": []
        })
    );
    f.assert_requests(&[ME, "/api/v1/keys", "/api/v1/api-keys", "/api/v1/nodes"])
        .await;
}
