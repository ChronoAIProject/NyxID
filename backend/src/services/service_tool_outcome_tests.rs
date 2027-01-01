use super::*;
use crate::errors::AppError;
use serde_json::json;

#[test]
fn required_provider_connection_outcomes_are_typed_and_pre_dispatch() {
    use crate::errors::ProviderConnectionFailure::*;
    use ServiceToolStage::*;
    for (reason, stage, code) in [
        (
            Missing,
            ConnectionUnavailable,
            "provider_connection_required",
        ),
        (Ended, ConnectionUnavailable, "provider_connection_ended"),
        (
            Temporary,
            TransportUnreachable,
            "provider_temporarily_unavailable",
        ),
        (
            Unknown,
            TransportUnreachable,
            "provider_connection_check_failed",
        ),
    ] {
        let error = AppError::from(reason);
        let named = AppError::ProviderConnection {
            reason,
            provider: Some("Example".into()),
        };
        assert_eq!(classify_app_error(&named), (stage, code));
        assert_eq!(classify_app_error(&error), (stage, code));
        assert_eq!(
            build(stage, Some(503), Some(code), None, None).downstream_status,
            None
        );
        assert_eq!(
            classify_app_error(&AppError::BadRequest(error.public_message())),
            (InvalidRequest, "invalid_tool_arguments")
        );
    }
}

#[test]
fn only_a_program_before_forwarding_clears_a_watch_limit_refusal() {
    use ServiceToolStage::*;
    let error = AppError::Conflict("Async operation watch limit reached".into());
    assert_eq!(
        classify_call_error(&error),
        (TransportUnknown, "execution_failed")
    );
    let mut call = ProgramCall::default();
    call.result.disposition = Disposition::NotSent;
    PROGRAM_CALL.sync_scope(call.into(), || {
        let (stage, code) = classify_call_error(&error);
        assert_eq!((stage, code), (InvalidRequest, "conflict"));
        assert!(workspace_action_settled(
            false,
            Some(&build(stage, None, Some(code), None, None))
        ));
        let stopped = "The originating invocation turn was stopped or replaced";
        assert_eq!(
            classify_policy_refusal_response(stopped),
            (PolicyRefusal, "turn_stopped")
        );
        crate::services::mcp_programs::dispatching();
        assert_eq!(
            classify_call_error(&error),
            (TransportUnknown, "execution_failed")
        );
        assert_eq!(
            classify_policy_refusal_response(stopped),
            (TurnStopped, "turn_stopped")
        );
    });
}

#[test]
fn proven_program_refusal_clears_only_its_own_workspace_change() {
    use ServiceToolStage::*;
    for (error, stage, code) in [
        (
            AppError::ChannelPlatformError("private".into()),
            ConnectionUnavailable,
            "channel_platform_error",
        ),
        (
            AppError::Conflict("private".into()),
            InvalidRequest,
            "conflict",
        ),
        (
            AppError::AssistantModelAuthorityChanged,
            PolicyRefusal,
            "authority_changed",
        ),
        (AppError::MachineTurnStopped, PolicyRefusal, "turn_stopped"),
        (
            AppError::Internal("private".into()),
            TransportUnreachable,
            "execution_failed",
        ),
        (
            AppError::NodeProxyTimeout,
            TransportUnreachable,
            "node_proxy_timeout",
        ),
        (
            AppError::PoolAttemptTransport(PoolAttemptTransportKind::Timeout),
            TransportUnreachable,
            "execution_failed",
        ),
    ] {
        let (ordinary, _) = classify_app_error(&error);
        assert!(!workspace_action_settled(
            false,
            Some(&build(ordinary, None, None, None, None))
        ));
        assert_eq!(classify_program_pre_dispatch(&error), (stage, code));
        let outcome = build(stage, None, Some(code), None, None);
        assert!(workspace_action_settled(false, Some(&outcome)));
    }
}

#[test]
fn workspace_action_needs_a_confirmed_result_or_an_unsent_request() {
    use ServiceToolStage::*;
    assert!(workspace_action_settled(true, None));
    assert!(!workspace_action_settled(false, None));
    for stage in [
        PolicyRefusal,
        InvalidRequest,
        ConnectionUnavailable,
        TransportUnreachable,
    ] {
        let outcome = build(stage, None, None, None, None);
        assert!(workspace_action_settled(false, Some(&outcome)), "{stage:?}");
    }
    for status in 400..=499 {
        let outcome = build(Downstream, Some(status), None, None, None);
        assert_eq!(
            workspace_action_settled(false, Some(&outcome)),
            status != 408,
            "{status}"
        );
    }
    for (stage, status, code) in [
        (TransportUnknown, None, "provider_outcome_unknown"),
        (ResponseBody, Some(409), "response_body_read_failed"),
        (Downstream, Some(408), "request_timeout"),
        (Downstream, Some(502), "bad_gateway"),
        (TurnStopped, None, "turn_stopped"),
        (ResponseBody, Some(200), "response_validation_failed"),
        (ResponseBody, Some(502), "response_body_read_failed"),
        (Downstream, Some(504), "gateway_timeout"),
    ] {
        let outcome = build(stage, status, Some(code), None, None);
        for ok in [false, true] {
            assert!(!workspace_action_settled(ok, Some(&outcome)), "{stage:?}");
        }
    }
    let mut downstream = build(Downstream, Some(200), None, None, None);
    assert!(workspace_action_settled(true, Some(&downstream)));
    assert!(!workspace_action_settled(false, Some(&downstream)));
    downstream.stage = "unrecognized".into();
    assert!(!workspace_action_settled(true, Some(&downstream)));
}

#[test]
fn build_clears_downstream_status_for_non_wire_stages() {
    for stage in [
        ServiceToolStage::PolicyRefusal,
        ServiceToolStage::InvalidRequest,
        ServiceToolStage::ConnectionUnavailable,
        ServiceToolStage::TransportUnreachable,
        ServiceToolStage::TransportUnknown,
        ServiceToolStage::TurnStopped,
    ] {
        let outcome = build(
            stage,
            Some(401),
            Some("policy_refusal"),
            Some("get_api_v1_agents"),
            Some("conn-1".into()),
        );
        assert_eq!(outcome.stage, stage.as_str());
        assert_eq!(outcome.downstream_status, None);
    }

    let downstream = build(
        ServiceToolStage::Downstream,
        Some(200),
        None,
        Some("get_api_v1_agents"),
        Some("conn-1".into()),
    );
    assert_eq!(downstream.downstream_status, Some(200));

    let body = build(
        ServiceToolStage::ResponseBody,
        Some(502),
        Some("response_body_read_failed"),
        Some("get_api_v1_agents"),
        Some("conn-1".into()),
    );
    assert_eq!(body.downstream_status, Some(502));
}

#[test]
fn safe_downstream_error_code_enforces_allowlist_status_html_and_size() {
    assert_eq!(
        safe_downstream_error_code(200, false, br#"{"code":"not_authenticated"}"#),
        None
    );
    assert_eq!(
        safe_downstream_error_code(401, false, br#"{"code":"NOT_AUTHENTICATED"}"#),
        Some("not_authenticated")
    );
    assert_eq!(
        safe_downstream_error_code(
            503,
            false,
            br#"{"error":{"code":"temporarily_unavailable","detail":"secret"}}"#
        ),
        Some("temporarily_unavailable")
    );
    assert_eq!(
        safe_downstream_error_code(
            409,
            false,
            br#"{"error":"sandbox_credential_setup_required"}"#
        ),
        Some("sandbox_credential_setup_required")
    );
    // Unknown provider codes never enter the allowlist.
    assert_eq!(
        safe_downstream_error_code(401, false, br#"{"code":"account_alice_secret_42"}"#),
        None
    );
    // HTML error pages are ignored even if html_error_page wasn't flagged by Content-Type.
    assert_eq!(
        safe_downstream_error_code(502, true, br#"{"code":"bad_gateway"}"#),
        None
    );
    assert_eq!(
        safe_downstream_error_code(502, false, b"<!DOCTYPE html><html><body>502</body></html>"),
        None
    );
    assert_eq!(
        safe_downstream_error_code(502, false, b"\xef\xbb\xbf  <html><body>502</body></html>"),
        None
    );
    assert!(looks_like_html(
        b"\xef\xbb\xbf  <!doctype html><html></html>"
    ));
    // Bodies over 64 KiB are not parsed.
    let mut huge = br#"{"code":"temporarily_unavailable","pad":""#.to_vec();
    huge.resize(MAX_DOWNSTREAM_ERROR_BODY_BYTES + 10, b'a');
    huge.extend_from_slice(br#""}"#);
    assert_eq!(safe_downstream_error_code(503, false, &huge), None);
}

#[test]
fn sanitize_operation_redacts_credential_shaped_and_caps_length() {
    assert_eq!(
        sanitize_operation(Some("get_api_v1_agents")).as_deref(),
        Some("get_api_v1_agents")
    );
    assert_eq!(sanitize_operation(Some("  ")), None);
    assert_eq!(sanitize_operation(Some("line\nbreak")), None);
    assert_eq!(
        sanitize_operation(Some("ghp_1234567890abcdef1234567890abcdef1234")),
        None
    );
    let long = "a".repeat(MAX_ACTIVITY_LABEL_CHARS + 50);
    let capped = sanitize_operation(Some(&long)).unwrap();
    assert_eq!(capped.chars().count(), MAX_ACTIVITY_LABEL_CHARS);
}

#[test]
fn policy_refusal_classification_handles_json_and_stopped_turn() {
    assert_eq!(
        classify_policy_refusal_response(
            &json!({"error":"cma_turn_authentication_refused","message":"stop"}).to_string()
        ),
        (
            ServiceToolStage::PolicyRefusal,
            "cma_turn_authentication_refused"
        )
    );
    assert_eq!(
        classify_policy_refusal_response(
            &json!({"error":"unknown_custom_text_from_future"}).to_string()
        ),
        (ServiceToolStage::PolicyRefusal, "policy_refusal")
    );
    assert_eq!(
        classify_policy_refusal_response("The originating invocation turn was stopped or replaced"),
        (ServiceToolStage::TurnStopped, "turn_stopped")
    );
}

#[test]
fn classify_app_error_distinguishes_stages() {
    assert_eq!(
        classify_app_error(&AppError::AssistantTurnRequired),
        (ServiceToolStage::TurnStopped, "turn_stopped")
    );
    assert_eq!(
        classify_app_error(&AppError::AssistantModelAuthorityChanged),
        (ServiceToolStage::TurnStopped, "authority_changed")
    );
    assert_eq!(
        classify_app_error(&AppError::CredentialUnavailable("expired".into())),
        (
            ServiceToolStage::ConnectionUnavailable,
            "credential_unavailable"
        )
    );
    assert_eq!(
        classify_app_error(&AppError::OAuthAuthorityUnavailable),
        (
            ServiceToolStage::ConnectionUnavailable,
            "oauth_authority_unavailable"
        )
    );
    assert_eq!(
        classify_app_error(&AppError::NodeOffline("offline".into())),
        (ServiceToolStage::TransportUnreachable, "node_offline")
    );
    assert_eq!(
        classify_app_error(&AppError::NodeProxyTimeout),
        (ServiceToolStage::TransportUnknown, "node_proxy_timeout")
    );
    assert_eq!(
        classify_app_error(&AppError::ServiceConcurrencyLimited),
        (
            ServiceToolStage::PolicyRefusal,
            "service_concurrency_limited"
        )
    );
    assert_eq!(
        classify_app_error(&AppError::ToolOperationNotPublished),
        (
            ServiceToolStage::InvalidRequest,
            "tool_operation_not_published"
        )
    );
}
