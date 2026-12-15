use super::{Fixture, ME, Source, Value, identity, json};

async fn assert_agent_key_mfa_refused(format: &str) {
    let f = Fixture::new().await;
    f.me(&f.alias, 200, &identity()).await;
    let mut command = f.command("mfa status", format);
    Source::Alias.select(&f, &mut command);
    let output = f.run(command).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    let message = "An Agent Key cannot read the account's MFA status.";
    if format == "json" {
        assert_eq!(
            serde_json::from_str::<Value>(&stderr).unwrap(),
            json!({"error": "cli_error", "message": message})
        );
    } else {
        assert_eq!(stderr, format!("Error: {message}\n"));
    }
    f.assert_requests(&[ME]).await;
}

#[tokio::test]
async fn mfa_status_refuses_agent_key_table() {
    assert_agent_key_mfa_refused("table").await;
}

#[tokio::test]
async fn mfa_status_refuses_agent_key_json() {
    assert_agent_key_mfa_refused("json").await;
}

#[tokio::test]
async fn mfa_status_preserves_human_enabled_and_disabled_output() {
    let f = Fixture::new().await;
    for (enabled, expected_table) in [
        (true, "MFA: enabled\n"),
        (false, "MFA: disabled\n\nEnable with: nyxid mfa setup\n"),
    ] {
        for format in ["table", "json"] {
            let status = json!({"mfa_enabled": enabled});
            f.me(&f.default, 200, &status).await;
            let mut command = f.command("mfa status", format);
            Source::Default.select(&f, &mut command);
            let output = f.run(command).await;
            assert_eq!(output.status.code(), Some(0));
            if format == "json" {
                assert!(output.stderr.is_empty());
                assert_eq!(
                    serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                    status
                );
            } else {
                assert!(output.stdout.is_empty());
                assert_eq!(String::from_utf8(output.stderr).unwrap(), expected_table);
            }
            f.assert_requests(&[ME]).await;
        }
    }
}
