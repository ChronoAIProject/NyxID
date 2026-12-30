use super::*;

#[test]
fn receipt_only() {
    let mut v = json!({"id":"operation","agent_id":"agent","status":"running","name":"Writer"});
    assert!(receipt(&v, Some("another"), 200).is_err());
    assert_eq!(receipt(&v, Some("operation"), 200).unwrap().1, None);
    v["status"] = json!("ready");
    assert_eq!(receipt(&v, Some("operation"), 200).unwrap().1, None);
    assert_eq!(receipt(&v, None, 200).unwrap().1.as_deref(), Some("agent"));
    v["status"] = json!("succeeded");
    assert!(receipt(&v, None, 200).is_err());
    assert_eq!(
        receipt(&v, Some("operation"), 200).unwrap().1.as_deref(),
        Some("agent")
    );
    let form = serde_json::from_value(super::super::tests::form()).unwrap();
    let a:CmaAgent=serde_json::from_value(json!({"id":"agent","owner_id":"owner","sandbox_id":"box","workspace_id":"tools","name":"Writer","status":"ready"})).unwrap();
    assert!(parent_matches(&form, "owner", "agent", &a));
    assert!(!parent_matches(&form, "owner", "namesake", &a));
    assert!(!parent_matches(&form, "other", "agent", &a));
    let mut swapped = a;
    swapped.workspace_id = Some("changed".into());
    assert!(!parent_matches(&form, "owner", "agent", &swapped));
}

#[test]
fn failures_cannot_supply_a_receipt() {
    assert_eq!(
        receipt(&json!({"code":SIGN_IN}), None, 409),
        Err(failed(SIGN_IN))
    );
    for status in [409, 429] {
        let body = json!({"status":"failed","id":"op","agent_id":"agent","failure":{"code":LIMIT}});
        assert_eq!(receipt(&body, None, status), Err(failed(LIMIT)));
    }
    assert_eq!(
        receipt(
            &json!({"status":"failed","id":"op","agent_id":"agent"}),
            None,
            409
        ),
        Err(failed("cma_creation_failed"))
    );
}

#[test]
fn uncertainty_waits_at_every_stage() {
    use decision::{Decision::*, Observation::*, Stage::*};
    for stage in [Before, Sent, Agent, Permission] {
        for e in [
            Error::Unavailable,
            Error::Busy,
            Error::Invalid,
            Error::Reason(StatusCode::CONFLICT, "partial"),
        ] {
            assert!(matches!(
                decide(stage, Attempt(Err(e)), false, false),
                Retry(_)
            ));
        }
        assert_eq!(
            decide(stage, Attempt(Ok(None)), true, false),
            Fail("expired")
        );
        for status in [429, 500, 502, 503, 504] {
            assert_eq!(
                receipt(&json!({"code":LIMIT}), None, status),
                Err(Error::Unavailable)
            );
        }
    }
    assert!(matches!(
        decide(Sent, Attempt(Err(Error::Changed)), false, false),
        Retry(_)
    ));
    assert!(matches!(
        decide(Permission, Attempt(Err(Error::Changed)), false, true),
        Retry(_)
    ));
    assert_eq!(decide(Permission, Cancel, false, true), Reject);
    assert_eq!(
        decide(Permission, SessionLost, false, true),
        Review("session_review_required")
    );
    let body = json!({"id":"other","status":"failed","failure":{"code":LIMIT}});
    assert_eq!(receipt(&body, Some("op"), 200), Err(Error::Changed));
    assert_eq!(receipt(&body, Some("op"), 503), Err(Error::Unavailable));
}
