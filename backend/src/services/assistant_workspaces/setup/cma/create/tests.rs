use super::*;
use crate::services::assistant_workspaces::tests::WS;

pub(super) fn form() -> Value {
    json!({"workspace":WS,"parent":{"kind":"workspace","sandbox_id":"box","workspace_id":"tools"},"review":"review",
        "name":"Writer","system_prompt":" Review.\n","preset":"guarded","duration_days":7,"payer":"self","connects":false})
}

#[test]
fn sealed_form_is_exact() {
    let original = form();
    let parsed: Form = serde_json::from_value(original.clone()).unwrap();
    let wire = parsed.wire().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&wire).unwrap(),
        json!({"workspace_id":"tools","name":"Writer","title_mode":"named",
        "profile":{"system_prompt":" Review.\n","permission_mode":"guarded"}})
    );
    let head = store::initial_for("owner", "chat", "turn").unwrap();
    let digest = store::digest(&head, &original);
    for (key, other) in [
        ("payer", json!("organization")),
        ("workspace", json!("another")),
        ("connects", json!(true)),
        ("parent", json!({"kind":"new"})),
        ("duration_days", json!(30)),
        ("name", json!("Different")),
        ("preset", json!("autonomous")),
        ("system_prompt", json!("Review.")),
    ] {
        let mut changed = original.clone();
        changed[key] = other;
        assert_ne!(store::digest(&head, &changed), digest);
    }
    let mut new = original.clone();
    new["parent"] = json!({"kind":"new"});
    let parsed: Form = serde_json::from_value(new).unwrap();
    assert!(!parsed.wire().unwrap().contains("_id"));
    for (key, value) in [
        ("parent", json!({"kind":"sandbox","sandbox_id":"box"})),
        ("duration_days", json!(2)),
        ("system_prompt", json!("  ")),
        ("name", json!("")),
        ("payer", json!("other")),
        ("agent_id", json!("agent")),
    ] {
        let mut invalid = original.clone();
        invalid[key] = value;
        assert!(
            serde_json::from_value::<Form>(invalid)
                .ok()
                .and_then(|f| f.wire().ok())
                .is_none()
        );
    }
}

#[test]
fn creation_names_fit_both_cma_limits() {
    for (name, accepted) in [
        ("a".repeat(64), true),
        ("a".repeat(65), false),
        ("文".repeat(26) + "ab", true),
        ("文".repeat(27), false),
        ("📝".repeat(20), true),
        ("📝".repeat(21), false),
        (" Writer".to_owned(), false),
        ("a\tb".to_owned(), false),
    ] {
        let mut input = form();
        input["name"] = json!(name);
        let parsed: Form = serde_json::from_value(input).unwrap();
        assert_eq!(parsed.wire().is_ok(), accepted, "{name}");
    }
}

#[test]
fn sandbox_quota_never_infers_capacity() {
    assert!(quota(&Value::Null).is_none());
    assert!(quota(&json!({"limit":8,"available":8})).is_none());
    assert_eq!(
        quota(&json!({"limit":8,"used":5,"available":3})),
        Some(json!({"used":5,"limit":8,"free":3}))
    );
    let denied = choice(&json!({}), false, Parent::New {}, "New Sandbox", Some(SLOT));
    assert!(denied["review"].is_null());
    assert_eq!(denied["blocked_by"], json!([SLOT]));
}

mod lifecycle;
