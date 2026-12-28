//! Project only server-owned evidence. Never inspect MCP content or provider error text.
use super::{
    JsonRpcRequest, Response, RpcFailureCode, ToolOutcome, retry_identity, tool_succeeded,
};
use crate::{
    models::assistant_conversation::ServiceToolOutcome,
    services::{assistant_workspaces, guild, service_tool_outcome},
    turn_trace::{
        FailureKind as Kind, Operation, Outcome, ToolFamily, ToolOutcome as ResultKind, ToolResult,
    },
};

fn family(request: &JsonRpcRequest, service: bool) -> ToolFamily {
    let Some(params) = request.params.as_ref() else {
        return ToolFamily::Other;
    };
    match params["name"].as_str() {
        Some("nyx__search_tools") => return ToolFamily::ToolSearch,
        Some("nyx__discover_services" | "nyx__list_connected_services") => {
            return ToolFamily::ServiceDiscovery;
        }
        _ => {}
    }
    if let Some(name) = retry_identity::business_name(params)
        && (guild::requester::goals::native(name)
            || name
                .strip_prefix("nyxid__")
                .is_some_and(|n| assistant_workspaces::setup::TOOLS.contains(&n)))
    {
        return ToolFamily::Workspace;
    }
    if service {
        ToolFamily::ServiceExecution
    } else {
        ToolFamily::Other
    }
}

#[derive(Clone, Copy)]
struct Policy(&'static str);

/// Native gates still have the trusted JSON decision before text serialization.
pub(super) fn native_result(
    id: Option<serde_json::Value>,
    value: &serde_json::Value,
    error: bool,
) -> Response {
    let mut response = super::tool_result(id, &value.to_string(), error);
    if error && let Some(code) = service_tool_outcome::policy_error_code_from_json(value) {
        response.extensions_mut().insert(Policy(code));
    }
    response
}

fn classify(
    response: &Response,
    service: Option<&ServiceToolOutcome>,
) -> (ResultKind, Option<Kind>) {
    if response.extensions().get::<ToolOutcome>().is_none() {
        return (ResultKind::Unknown, Some(Kind::Unknown));
    }
    if tool_succeeded(response) {
        return (ResultKind::Success, None);
    }
    let ext = response.extensions();
    let policy = match service {
        Some(s) if s.stage == "policy_refusal" => s.error_code.as_deref(),
        None => ext.get::<Policy>().map(|p| p.0),
        _ => None,
    };
    match policy {
        Some("acknowledgement_denied" | "approval_denied" | "access_request_denied") => {
            return (ResultKind::Rejected, Some(Kind::Denied));
        }
        Some("acknowledgement_invalid" | "acknowledgement_stale" | "approval_expired") => {
            return (ResultKind::Rejected, Some(Kind::InvalidAcknowledgement));
        }
        Some("full_access_required" | "execution_permission_denied") => {
            return (ResultKind::Rejected, Some(Kind::PermissionMode));
        }
        Some("acknowledgement_required" | "approval_required") => {
            return (ResultKind::Waiting, None);
        }
        _ => {}
    }
    if matches!(
        ext.get::<ToolOutcome>(),
        Some(ToolOutcome::DecisionRequired)
    ) {
        return (ResultKind::Waiting, None);
    }
    let failure = match service.map(|s| (s.stage.as_str(), s.error_code.as_deref())) {
        Some(("downstream" | "response_body", _)) => Kind::Downstream,
        Some(("connection_unavailable", _)) => Kind::ConnectionUnavailable,
        Some(("invalid_request", Some("invalid_tool_arguments"))) => Kind::InvalidArguments,
        Some((
            "transport_unreachable",
            Some("provider_temporarily_unavailable" | "provider_connection_check_failed"),
        )) => Kind::ProviderResolution,
        Some(("transport_unreachable" | "transport_unknown", _)) => Kind::Transport,
        Some(("turn_stopped", _)) => Kind::Stopped,
        Some(("policy_refusal", _)) => return (ResultKind::Rejected, Some(Kind::Policy)),
        None if policy.is_some() => return (ResultKind::Rejected, Some(Kind::Policy)),
        None if matches!(ext.get::<RpcFailureCode>(), Some(RpcFailureCode(-32602))) => {
            Kind::InvalidArguments
        }
        _ => Kind::Unknown,
    };
    (ResultKind::Failed, Some(failure))
}

pub(super) fn finish(operation: &mut Operation, request: &JsonRpcRequest, response: &Response) {
    if operation.context().is_none() {
        return;
    }
    let service = response.extensions().get::<ServiceToolOutcome>();
    let (outcome, failure) = classify(response, service);
    let tool = ToolResult {
        family: family(request, service.is_some()),
        outcome,
        failure,
    };
    let summary = match outcome {
        ResultKind::Success => Outcome::Completed,
        ResultKind::Waiting | ResultKind::Rejected => Outcome::Rejected,
        ResultKind::Failed => Outcome::Failed,
        ResultKind::Unknown => Outcome::Unknown,
    };
    operation.finish_with_tool(summary, Some(response.status().as_u16()), None, Some(tool));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turn_trace::{self, Stage, TurnContext};
    use serde_json::json;

    #[test]
    fn provider_evidence_is_scoped_to_its_stage() {
        use service_tool_outcome::ServiceToolStage::*;
        for (stage, code, expected) in [
            (
                ConnectionUnavailable,
                "provider_connection_required",
                "connection_unavailable",
            ),
            (
                ConnectionUnavailable,
                "provider_connection_ended",
                "connection_unavailable",
            ),
            (
                TransportUnreachable,
                "provider_temporarily_unavailable",
                "provider_resolution",
            ),
            (
                TransportUnreachable,
                "provider_connection_check_failed",
                "provider_resolution",
            ),
            (
                InvalidRequest,
                "invalid_tool_arguments",
                "invalid_arguments",
            ),
            (Downstream, "provider_connection_required", "downstream"),
        ] {
            let response = super::super::tool_result(None, "private-canary", true);
            let outcome = service_tool_outcome::build(stage, None, Some(code), None, None);
            assert_eq!(
                json!(classify(&response, Some(&outcome))),
                json!(["failed", expected])
            );
        }
    }

    #[tokio::test]
    async fn classification_is_closed_and_does_not_inspect_tool_text() {
        let turn = uuid::Uuid::new_v4().to_string();
        let context = TurnContext::for_turn(&turn);
        for (name, family) in [
            ("nyx__search_tools", "tool_search"),
            ("nyx__discover_services", "service_discovery"),
            ("nyx__list_connected_services", "service_discovery"),
            ("nyxid__guild_create_work", "workspace"),
            ("nyxid__workspace_action", "workspace"),
            ("private-canary", "other"),
        ] {
            let request = JsonRpcRequest {
                jsonrpc: "2.0".into(),
                method: "tools/call".into(),
                id: None,
                params: Some(if family == "workspace" {
                    json!({"name":"nyx__call_tool","arguments":{"tool_name":name,"arguments_json":"private-canary"}})
                } else {
                    json!({"name":name})
                }),
            };
            let (_, rows) = turn_trace::capture(async {
                for (code, expected) in [
                    ("acknowledgement_required", ("waiting", None)),
                    ("acknowledgement_denied", ("rejected", Some("denied"))),
                    (
                        "acknowledgement_invalid",
                        ("rejected", Some("invalid_acknowledgement")),
                    ),
                    (
                        "full_access_required",
                        ("rejected", Some("permission_mode")),
                    ),
                    ("orchestrator_only", ("rejected", Some("policy"))),
                    ("owner_only", ("rejected", Some("policy"))),
                    ("private-canary", ("failed", Some("unknown"))),
                ] {
                    let mut operation = Operation::start(context, Stage::Mcp);
                    let result = native_result(None, &json!({"error":code}), true);
                    finish(&mut operation, &request, &result);
                    let (outcome, failure) = classify(&result, None);
                    assert_eq!(json!([outcome, failure]), json!(expected));
                }
                let mut provider =
                    super::super::tool_result(None, r#"{"error":"acknowledgement_denied"}"#, true);
                provider
                    .extensions_mut()
                    .insert(service_tool_outcome::build(
                        service_tool_outcome::ServiceToolStage::Downstream,
                        Some(503),
                        Some("approval_denied"),
                        Some("private-canary"),
                        None,
                    ));
                finish(
                    &mut Operation::start(context, Stage::Mcp),
                    &request,
                    &provider,
                );
            })
            .await;
            assert_eq!(rows[1]["tool_family"], family);
            assert_eq!(rows.last().unwrap()["failure_kind"], "downstream");
            assert!(!json!(rows).to_string().contains("private-canary"));
        }
    }
}
