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
        settled: bool,
        body_failed: bool,
    ) -> Self {
        let disposition = if policy_refusal {
            Disposition::NotSent
        } else if body_failed || !settled {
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

pub(super) fn failure_message(message: &str) {
    let _ = CALL.try_with(|slot| slot.borrow_mut().result.message = Some(message.to_owned()));
}

pub(super) fn authority_changed() {
    let _ = CALL.try_with(|slot| slot.borrow_mut().result.stop_reason = Some(StopReason::Revoked));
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

/// Only the sender's typed pre-dispatch outcome can release a forwarded
/// change. A plain AppError may also come from settlement after a send.
pub(super) async fn execution_result(
    state: &AppState,
    execution: &crate::errors::AppResult<mcp_service::McpToolExecutionOutcome>,
) {
    if !active() {
        return;
    }
    match execution {
        Ok(
            mcp_service::McpToolExecutionOutcome::ProviderUnreachable(_)
            | mcp_service::McpToolExecutionOutcome::ProgramPreDispatchError(_),
        ) => finish(Disposition::NotSent),
        Err(error)
            if CALL
                .with(|slot| matches!(slot.borrow().result.disposition, Disposition::NotSent)) =>
        {
            admission_failure(state, error).await;
        }
        _ => {}
    }
}

/// A metadata lookup has neither the outer operation's timer nor its receipt.
pub(super) async fn helper_read<F: std::future::Future>(read: F) -> F::Output {
    if active() {
        CALL.scope(RefCell::default(), read).await
    } else {
        read.await
    }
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
            if row.execution_proposal.is_some()
                || (row.status == "pending" && row.expires_at > chrono::Utc::now())
            {
                finish(Disposition::Waiting(PendingDecision {
                    reason: "approval_required",
                    id: row.id,
                    expires_at: row.expires_at,
                    owner: match row.execution_proposal.as_ref().map(|e| e.version) {
                        Some(2) => ContinuationOwner::ExecutionProposal,
                        Some(_) => ContinuationOwner::AssistantProposal,
                        None => ContinuationOwner::Caller,
                    },
                }));
            } else {
                CALL.with(|slot| {
                    slot.borrow_mut().result.stop_reason =
                        Some(if matches!(row.status.as_str(), "denied" | "rejected") {
                            StopReason::Denied
                        } else {
                            StopReason::Expired
                        })
                });
            }
        }
        AppError::ApprovalFailed { .. } | AppError::ClientDisconnected => connected_stop(error),
        _ => (),
    }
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
        let auth = caller;
        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(json!(uuid::Uuid::new_v4())),
            method: "tools/call".into(),
            params: Some(json!({"name":"nyx__call_tool","arguments":{
                "tool_name":tool_name,"arguments_json":arguments_json
            }})),
        };

        let call = ProgramCall {
            timer: crate::services::mcp_programs::call_timer(),
            result: refused,
            pending: None,
        };
        CALL.scope(RefCell::new(call), async {
            let _response = box_tool_future(|| {
                handle_tools_call(state, auth, session_id, &request, false, permit)
            })
            .await;
            let ProgramCall {
                mut result,
                pending,
                ..
            } = CALL.with(RefCell::take);
            if matches!(result.disposition, Disposition::NotSent)
                && let Some(mut wait) = pending
            {
                if auth
                    .org_agent_access
                    .as_ref()
                    .is_some_and(|access| access.workspace().is_some())
                {
                    wait.owner = ContinuationOwner::Workspace;
                }
                result.disposition = Disposition::Waiting(wait);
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

    #[tokio::test]
    async fn only_typed_unsent_node_failure_releases_a_forwarded_claim() {
        use crate::errors::AppError;
        use mcp_service::McpToolExecutionOutcome::*;
        let state = crate::test_utils::test_app_state(
            crate::test_utils::connect_transaction_test_database("node_disposition").await,
        );
        CALL.scope(Default::default(), async {
            for failure in [
                Err(AppError::NodeOffline("offline".into())),
                Err(AppError::InsufficientCredits),
                Ok(ProviderOutcomeUnknown(AppError::NodeOffline(
                    "offline".into(),
                ))),
            ] {
                execution_result(&state, &failure).await;
                assert!(matches!(
                    CALL.with(RefCell::take).result.disposition,
                    Disposition::Failed
                ));
            }
            execution_result(
                &state,
                &Ok(ProviderUnreachable(AppError::NodeOffline("offline".into()))),
            )
            .await;
            assert!(matches!(
                CALL.with(RefCell::take).result.disposition,
                Disposition::NotSent
            ));
        })
        .await;
    }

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
        let lost = ServiceToolResult::from_response(vec![], true, false, true, true);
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
