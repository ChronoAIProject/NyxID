//! Holds NyxID to what the Rust client library reads.
//!
//! `crates/nyxid-client/contract/claims.json` has one example of each token and answer. Products build
//! that library from this repository, so a change that breaks an example breaks them.
//! Other tests call [`assert_matches`] with what the real handlers answer.

use serde_json::Value;

/// What a reader decides by. These must be equal, and one that the example lacks must not be there.
const MARKS: [&str; 11] = [
    "active",
    "token_type",
    "principal_kind",
    "api_key_id",
    "agent_id",
    "sa",
    "delegated",
    "act",
    "relay",
    "assistant_forward",
    "cnf",
];
/// Marks whose value is an id, so only their presence counts.
const IDS: [&str; 3] = ["api_key_id", "agent_id", "act"];

/// What NyxID wrote into a token.
pub(crate) fn claims_in(token: &str) -> Value {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    let claims = token.split('.').nth(1).unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap()
}

/// `real` must have everything that the example at `path` has. Other fields do no harm.
pub(crate) fn assert_matches(path: &str, real: &Value) {
    let all: Value = serde_json::from_str(include_str!(
        "../../crates/nyxid-client/contract/claims.json"
    ))
    .unwrap();
    let example = all
        .pointer(path)
        .unwrap_or_else(|| panic!("the contract has no example {path}"));
    if let Err(at) = matches(example, real) {
        panic!(
            "{path}{at} no longer matches the contract of the Rust client library. Read \
             crates/nyxid-client/contract/README.md before you change it. NyxID made {real}"
        );
    }
    for mark in MARKS {
        let (expected, found) = (example.get(mark), real.get(mark));
        let same = if IDS.contains(&mark) {
            expected.is_some() == found.is_some()
        } else {
            expected == found
        };
        assert!(
            same,
            "{path}: the mark {mark} is {found:?}, and the library expects {expected:?}"
        );
    }
}

/// Returns where they differ. A null in the example allows any value.
fn matches(example: &Value, real: &Value) -> Result<(), String> {
    match (example, real) {
        (Value::Null, _) => Ok(()),
        (Value::Object(example), Value::Object(real)) => {
            for (name, value) in example.iter().filter(|(_, value)| !value.is_null()) {
                let found = real.get(name).ok_or_else(|| format!("/{name}"))?;
                matches(value, found).map_err(|at| format!("/{name}{at}"))?;
            }
            Ok(())
        }
        // Each kind of row in the example must be among the real ones.
        (Value::Array(example), Value::Array(real)) => {
            for (at, one) in example.iter().enumerate() {
                if !real.iter().any(|row| matches(one, row).is_ok()) {
                    return Err(format!("/{at}"));
                }
            }
            Ok(())
        }
        (Value::String(_), Value::String(_))
        | (Value::Number(_), Value::Number(_))
        | (Value::Bool(_), Value::Bool(_)) => Ok(()),
        _ => Err(String::new()),
    }
}

#[test]
fn every_token_that_nyxid_signs_matches() {
    use crate::crypto::jwt::{self, IdTokenAuthContext, RelayAgentScope};

    let (keys, _) = jwt::test_rotation_keys();
    let config = crate::test_utils::test_app_config();
    let person = uuid::Uuid::new_v4();
    let claims = |token: &str| {
        let header = jsonwebtoken::decode_header(token).unwrap();
        assert_eq!(header.alg, jsonwebtoken::Algorithm::RS256);
        assert_eq!(header.typ.as_deref(), Some("JWT"));
        assert_eq!(header.kid.as_deref(), Some(keys.kid.as_str()));
        let mut rules = jsonwebtoken::Validation::new(header.alg);
        rules.validate_aud = false;
        jsonwebtoken::decode::<Value>(token, &keys.decoding, &rules)
            .unwrap()
            .claims
    };

    let access = jwt::generate_oauth_access_token(
        &keys,
        &config,
        &person,
        "openid profile",
        None,
        None,
        None,
        None,
        None,
        "app",
    )
    .unwrap();
    assert_matches("/access/person", &claims(&access));

    let (account, _) = jwt::generate_service_account_token(
        &keys,
        &config,
        &uuid::Uuid::new_v4().to_string(),
        "proxy",
        3600,
        0,
    )
    .unwrap();
    assert_matches("/access/service_account", &claims(&account));

    let delegated =
        jwt::generate_delegated_access_token(&keys, &config, &person, "proxy", "app", 300, None)
            .unwrap();
    assert_matches("/access/delegated", &claims(&delegated));

    let relay = RelayAgentScope {
        api_key_id: "key".into(),
        api_key_name: "name".into(),
        allowed_service_ids: vec![],
        allowed_node_ids: vec![],
        allow_all_services: true,
        allow_all_nodes: true,
    };
    let relay =
        jwt::generate_relay_access_token(&keys, &config, &person, "proxy", None, &relay).unwrap();
    assert_matches("/access/relay", &claims(&relay));

    let context = IdTokenAuthContext {
        roles: None,
        groups: None,
        acr: None,
        amr: None,
        auth_time: None,
        sid: None,
    };
    let id = jwt::generate_id_token(
        &keys,
        &config,
        &person,
        Some("person@example.com"),
        Some(true),
        Some("A Person"),
        None,
        "app",
        Some("nonce"),
        Some(&access),
        Some(&context),
    )
    .unwrap();
    assert_matches("/id_token", &claims(&id));
}

#[test]
fn a_change_that_breaks_a_reader_is_noticed() {
    let example = serde_json::json!({ "a": 1, "rows": [{ "role": "x" }, { "role": null }] });
    let good = serde_json::json!({ "a": 2, "b": 3, "rows": [{ "role": null }, { "role": "y" }] });
    assert_eq!(matches(&example, &good), Ok(()));
    for (real, at) in [
        (serde_json::json!({ "rows": [{ "role": "y" }] }), "/a"),
        (
            serde_json::json!({ "a": "2", "rows": [{ "role": "y" }] }),
            "/a",
        ),
        (
            serde_json::json!({ "a": 2, "rows": [{ "role": null }] }),
            "/rows/0",
        ),
        (serde_json::json!([]), ""),
    ] {
        assert_eq!(matches(&example, &real), Err(at.to_string()), "{real}");
    }
}
