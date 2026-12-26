use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tempfile::NamedTempFile;

fn settings() -> Value {
    json!({
        "url": "https://guild.example.test/api/",
        "runtime_id": format!("rtm_{}", "1".repeat(26)),
        "service_account_id": format!("sa_{}", "a".repeat(24)),
        "service_account_secret": format!("sas_{}", "b".repeat(64)),
        "signing_secret": format!("whsec_{}", STANDARD.encode([1;32])),
        "previous_signing_secret": format!("whsec_{}", STANDARD.encode([2;24])),
    })
}

fn load(bytes: &[u8]) -> Result<Config, &'static str> {
    let file = NamedTempFile::new().unwrap();
    std::fs::write(file.path(), bytes).unwrap();
    Config::load(file.path())
}

pub(crate) fn service_config(client: String, secret: String, url: url::Url) -> Config {
    let mut config = configured();
    config.url = url;
    config.service_account_id = client;
    config.service_account_secret = Secret(Zeroizing::new(secret));
    config
}

pub(crate) fn configured() -> Config {
    load(settings().to_string().as_bytes()).unwrap()
}

#[test]
fn absent_or_invalid_file_disables_only_guild() {
    assert!(Config::from_path(None).is_none());
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("private-name");
    assert!(Config::from_path(Some(&missing)).is_none());
    assert_eq!(Config::load(&missing).unwrap_err(), PATH);
    assert_eq!(Config::load(dir.path()).unwrap_err(), PATH);
    let input = settings().to_string();
    let duplicate = input.replacen('{', r#"{"url":"private","#, 1);
    let unknown = input.replacen('{', r#"{"private":"private","#, 1);
    for bad in ["", "[]", "{private", &duplicate, &unknown] {
        assert_eq!(load(bad.as_bytes()).unwrap_err(), PATH);
    }
    let mut bytes = input.into_bytes();
    bytes.resize(MAX_CONFIG_BYTES, b' ');
    load(&bytes).unwrap();
    bytes.push(b' ');
    assert_eq!(load(&bytes).unwrap_err(), PATH);
}

#[test]
fn runner_requires_an_explicit_public_client_id() {
    assert!(configured().runner_client_id.is_none());
    let mut input = settings();
    input["runner_client_id"] = json!("computer-app");
    let config = load(input.to_string().as_bytes()).unwrap();
    assert_eq!(config.runner_client_id.as_deref(), Some("computer-app"));
    for value in [
        Value::Null,
        json!(""),
        json!("nyxid-workspaces-page"),
        json!("bad id"),
        input["service_account_secret"].clone(),
    ] {
        input["runner_client_id"] = value;
        assert_eq!(
            load(input.to_string().as_bytes()).unwrap_err(),
            "runner_client_id"
        );
    }
}

#[test]
fn signing_rotation_is_optional_and_debug_is_redacted() {
    let mut valid = settings();
    let config = load(valid.to_string().as_bytes()).unwrap();
    assert_eq!(format!("{config:?}"), "GuildConfig([REDACTED])");
    assert_eq!(format!("{:?}", config.service_account_secret), "[REDACTED]");
    assert_eq!(
        format!("{:?}", config.signing_secrets),
        "[Secret(..), Secret(..)]"
    );
    assert_eq!(config.url.as_str(), valid["url"]);
    assert_eq!(config.runtime_id, valid["runtime_id"]);
    assert_eq!(config.service_account_id, valid["service_account_id"]);
    assert!(config.service_account_secret.expose() == valid["service_account_secret"]);
    valid
        .as_object_mut()
        .unwrap()
        .remove("previous_signing_secret");
    assert_eq!(
        load(valid.to_string().as_bytes())
            .unwrap()
            .signing_secrets
            .len(),
        1
    );
}

#[test]
fn invalid_settings_report_only_the_field_name() {
    let valid = settings();
    for key in valid.as_object().unwrap().keys() {
        let mut input = valid.clone();
        if key != "previous_signing_secret" {
            input.as_object_mut().unwrap().remove(key);
            assert_eq!(load(input.to_string().as_bytes()).unwrap_err(), key);
        }
        for invalid in [Value::Null, json!(12), json!(""), json!("private")] {
            input[key] = invalid;
            assert_eq!(load(input.to_string().as_bytes()).unwrap_err(), key);
        }
    }
    let mut input = valid.clone();
    for url in [
        "http://guild.example.test",
        "https://private@guild.example.test",
        "https://@guild.example.test",
        "https:///host",
        "https://host/?private",
        "https://host/#private",
        "https://host/\n",
    ] {
        input["url"] = json!(url);
        assert_eq!(load(input.to_string().as_bytes()).unwrap_err(), "url");
    }
    for length in [23, 24, 64, 65] {
        let value = format!("whsec_{}", STANDARD.encode(vec![3; length]));
        assert_eq!(
            SigningSecret::parse(&value).is_ok(),
            (24..=64).contains(&length)
        );
    }
    for invalid in ['8', 'i', 'u', 'A'] {
        assert!(!runtime_id(&format!("rtm_{invalid}{}", "0".repeat(25))));
    }
}
