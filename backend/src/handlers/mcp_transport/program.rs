use super::*;
pub(super) use crate::services::service_tool_outcome::{
    Disposition, ServiceToolResult, StopReason, program_active as active,
};
use crate::services::{
    billing::route_inventory::BillingEgressPermit,
    service_tool_outcome::{ContinuationOwner, PROGRAM_CALL as CALL, PendingDecision, ProgramCall},
};
use serde_json::{Value, json};
use std::cell::RefCell;

const MAX_BYTES: usize = 1_048_576;

impl ServiceToolResult {
    pub(super) fn from_response(
        content: Vec<Value>,
        is_error: bool,
        policy_refusal: bool,
        status: Option<u16>,
        body_failed: bool,
    ) -> Self {
        let disposition = if policy_refusal {
            Disposition::NotSent
        } else if body_failed
            || !status.is_some_and(|status| {
                crate::services::service_tool_outcome::workspace_response_settled(true, status)
            })
        {
            Disposition::Failed
        } else if is_error {
            Disposition::ToolError
        } else {
            Disposition::Answer
        };
        let message = if is_error && active() {
            content
                .first()
                .and_then(|block| block["text"].as_str())
                .map(str::to_owned)
        } else {
            None
        };
        Self {
            disposition,
            content,
            is_error,
            message,
            effects: None,
            stop_reason: None,
        }
    }

    pub(crate) fn program_answer(&self) -> Option<(usize, Result<Value, Value>)> {
        let blocks = match &self.disposition {
            Disposition::Answer | Disposition::ToolError => &self.content,
            Disposition::Failed => return Some((0, Err(json!({"code":"call_failed"})))),
            Disposition::Waiting(_) | Disposition::NotSent => return None,
        };
        let text = match blocks.as_slice() {
            [block] if block["type"] == "text" => block["text"].as_str(),
            _ => None,
        };
        let bytes = text.map_or_else(
            || serde_json::to_vec(blocks).expect("JSON blocks").len(),
            str::len,
        );
        if bytes > MAX_BYTES {
            return Some((
                bytes,
                Err(json!({"code":"answer_too_large","max_bytes":MAX_BYTES})),
            ));
        }
        let value = match text {
            Some(s) => serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.to_owned())),
            None => Value::Array(blocks.clone()),
        };
        Some((
            bytes,
            if matches!(self.disposition, Disposition::ToolError) {
                Err(json!({"code":"tool_error","value":value}))
            } else {
                Ok(value)
            },
        ))
    }
}

pub(super) fn prepared(call: &mcp_service::PreparedProxyCall) {
    let _ = CALL.try_with(|slot| slot.borrow_mut().result.effects = Some(call.action_facts()));
}

// Once execution starts, a missing result proves nothing about the send.
pub(super) fn dispatching() {
    let _ = CALL.try_with(|slot| slot.borrow_mut().result.disposition = Disposition::Failed);
}

pub(super) fn failure_message(message: &str) {
    let _ = CALL.try_with(|slot| slot.borrow_mut().result.message = Some(message.to_owned()));
}

pub(super) fn connected_stop(error: &crate::errors::AppError) {
    use crate::errors::AppError;
    let _ = CALL.try_with(|slot| {
        let reason = match error {
            AppError::ClientDisconnected => StopReason::Cancelled,
            AppError::Forbidden(reason) | AppError::ApprovalFailed { reason, .. } => {
                match crate::services::service_tool_outcome::approval_failure_code(reason) {
                    "approval_denied" => StopReason::Denied,
                    "approval_expired" | "approval_wait_timed_out" => StopReason::Expired,
                    _ => return,
                }
            }
            _ => return,
        };
        let mut call = slot.borrow_mut();
        call.result.stop_reason = Some(reason);
        call.result.disposition = Disposition::NotSent;
    });
}

fn finish(result: Disposition) {
    CALL.with(|slot| slot.borrow_mut().result.disposition = result);
}

pub(super) fn capture(mut result: ServiceToolResult) {
    CALL.with(|slot| {
        let mut call = slot.borrow_mut();
        result.effects = call.result.effects;
        result.stop_reason = call.result.stop_reason;
        call.result = result;
    });
}

pub(super) async fn admission_failure(state: &AppState, error: &crate::errors::AppError) {
    use crate::errors::AppError;
    if !active() {
        return;
    }
    match error {
        AppError::ApprovalRequired { request_id } => {
            let Ok(row) = approval_service::get_request(&state.db, request_id).await else {
                return finish(Disposition::Failed);
            };
            if row.status == "pending" && row.expires_at > chrono::Utc::now() {
                finish(Disposition::Waiting(PendingDecision {
                    reason: "approval_required",
                    id: row.id,
                    expires_at: row.expires_at,
                    owner: if row.execution_proposal.is_some() {
                        ContinuationOwner::ExecutionProposal
                    } else {
                        ContinuationOwner::Caller
                    },
                }));
            } else {
                finish(Disposition::Failed);
            }
        }
        AppError::ApprovalFailed { .. } => {
            finish(Disposition::Failed);
            connected_stop(error);
        }
        AppError::ServiceConcurrencyLimited
        | AppError::RequiredServiceNotConnected { .. }
        | AppError::InsufficientCredits
        | AppError::WalletSuspended
        | AppError::WalletPaymentReview
        | AppError::PlanEntitlementRequired(_)
        | AppError::CredentialUnavailable(_)
        | AppError::ProviderConnection {
            reason:
                crate::errors::ProviderConnectionFailure::Missing
                | crate::errors::ProviderConnectionFailure::Ended,
            ..
        } => finish(Disposition::NotSent),
        _ => (),
    }
}

pub(super) struct PermissionSource {
    pub key: crate::models::api_key::ApiKey,
    pub approval_mode: Option<HeaderValue>,
}

impl std::fmt::Debug for PermissionSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PermissionSource([REDACTED])")
    }
}

fn inner_auth(caller: &McpAuthContext) -> Option<McpAuthContext> {
    let mut auth = caller.clone();
    if caller.execution_permission.is_some() {
        let source = caller.permission_source.as_ref()?;
        let fresh = crate::services::execution_permission_dispatch::RequestContext::enrolled(
            Some(crate::models::execution_permission::VERSION),
            &caller.user_id,
            &source.key.id,
            auth.chat.as_ref(),
        )?;
        fresh.bind_key(&source.key, caller.api_key_credential_id.as_deref());
        fresh.bind_cancellation(auth.connection_cancellation.clone());
        if let Some(mode) = &source.approval_mode {
            let mut headers = HeaderMap::new();
            headers.insert("x-nyxid-approval-mode", mode.clone());
            fresh.capture_idempotency(&headers);
        }
        if let Some(chat) = &mut auth.chat {
            chat.execution_permission = Some(fresh.clone());
        }
        auth.execution_permission = Some(fresh);
    }
    Some(auth)
}

pub(super) fn call<'a>(
    state: &'a AppState,
    caller: &'a McpAuthContext,
    session_id: Option<&'a str>,
    permit: BillingEgressPermit,
    tool_name: &'a str,
    arguments_json: &'a str,
) -> futures::future::BoxFuture<'a, ServiceToolResult> {
    box_tool_future(|| async move {
        let mut refused = ServiceToolResult {
            disposition: Disposition::NotSent,
            is_error: true,
            ..Default::default()
        };
        if caller.connection_cancellation.is_cancelled() {
            refused.stop_reason = Some(StopReason::Cancelled);
            return refused;
        }
        if tool_name.starts_with("nyx__")
            || tool_name.starts_with("nyxid__")
            || native_activity_names().contains(tool_name)
            || !tool_name.contains("__")
        {
            return refused;
        }
        let Some(auth) = inner_auth(caller) else {
            return refused;
        };
        if crate::mw::rate_limit::check_agent_rate_limit_raw(
            &state.per_agent_limiter,
            auth.api_key_id.as_deref(),
            auth.rate_limit_per_second,
            auth.rate_limit_burst,
        )
        .await
        .is_err()
        {
            return refused;
        }
        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(json!(uuid::Uuid::new_v4())),
            method: "tools/call".into(),
            params: Some(json!({"name":"nyx__call_tool","arguments":{
                "tool_name":tool_name,"arguments_json":arguments_json
            }})),
        };

        let call = ProgramCall {
            result: refused,
            pending: None,
        };
        CALL.scope(RefCell::new(call), async {
            let response = box_tool_future(|| {
                handle_tools_call(state, &auth, session_id, &request, false, permit)
            })
            .await;
            let ProgramCall {
                mut result,
                pending,
            } = CALL.with(RefCell::take);
            if matches!(result.disposition, Disposition::NotSent) {
                if let Some(mut wait) = pending {
                    if auth
                        .org_agent_access
                        .as_ref()
                        .is_some_and(|access| access.workspace().is_some())
                    {
                        wait.owner = ContinuationOwner::Workspace;
                    }
                    result.disposition = Disposition::Waiting(wait);
                } else if let Some(RpcFailureCode(-32603)) =
                    response.extensions().get::<RpcFailureCode>()
                {
                    result.disposition = Disposition::Failed;
                }
            }
            if !matches!(
                result.disposition,
                Disposition::Answer | Disposition::ToolError
            ) {
                result.content.clear();
            }
            if matches!(result.disposition, Disposition::Waiting(_)) {
                result.message = None;
            } else if matches!(
                result.disposition,
                Disposition::NotSent | Disposition::Failed
            ) && let Some(text) = result.message.as_deref()
                && let Ok(Value::Object(host)) = serde_json::from_str(text)
            {
                result.message = host
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            result
        })
        .await
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_deadline_and_disconnect_have_typed_unsent_reasons() {
        use crate::errors::AppError;
        for (error, reason) in [
            (
                AppError::Forbidden("Approval request expired".into()),
                StopReason::Expired,
            ),
            (
                AppError::Forbidden("Approval request timed out".into()),
                StopReason::Expired,
            ),
            (AppError::ClientDisconnected, StopReason::Cancelled),
        ] {
            CALL.sync_scope(Default::default(), || {
                connected_stop(&error);
                let result = CALL.with(RefCell::take).result;
                assert_eq!(result.stop_reason, Some(reason));
                assert!(matches!(result.disposition, Disposition::NotSent));
            });
        }
    }

    #[test]
    fn program_separates_a_lifecycle_receipt_and_does_not_settle_a_lost_body() {
        let receipt = || {
            crate::services::cma_operation::agent_lifecycle_receipt(
                Some("cma"),
                "DELETE",
                "/api/v1/agents/agt_test",
                202,
                "",
            )
        };
        assert!(receipt().is_some());
        CALL.sync_scope(Default::default(), || assert!(receipt().is_none()));
        let lost = ServiceToolResult::from_response(vec![], true, false, Some(200), true);
        assert!(matches!(lost.disposition, Disposition::Failed));
    }

    #[test]
    fn conversion_measures_before_parsing_and_preserves_every_block() {
        for (text, expected) in [
            (" 42 ", json!(42)),
            ("null", Value::Null),
            ("false", json!(false)),
            (r#""null""#, json!("null")),
            ("", json!("")),
            ("  line\r\n", json!("  line\r\n")),
        ] {
            let answer = ServiceToolResult {
                disposition: Disposition::Answer,
                content: vec![json!({"type":"text","text":text})],
                ..Default::default()
            };
            assert_eq!(answer.program_answer(), Some((text.len(), Ok(expected))));
        }
        let mut blocks = vec![
            json!({"type":"text","text":"true"}),
            json!({"type":"image","data":"eA==","mimeType":"image/png"}),
        ];
        let bytes = serde_json::to_vec(&blocks).unwrap().len();
        let mut reply = ServiceToolResult {
            disposition: Disposition::ToolError,
            content: blocks.clone(),
            ..Default::default()
        };
        assert_eq!(
            reply.program_answer(),
            Some((bytes, Err(json!({"code":"tool_error","value":blocks}))))
        );
        blocks[0]["text"] = json!("x".repeat(MAX_BYTES - bytes + 5));
        reply.content = blocks;
        assert_eq!(
            reply.program_answer(),
            Some((
                MAX_BYTES + 1,
                Err(json!({"code":"answer_too_large","max_bytes":MAX_BYTES}))
            ))
        );
    }
}
