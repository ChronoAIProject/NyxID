//! Transport-only projection: keep receipt text and progress digest independent of refs.
use super::*;
use crate::services::assistant_tool_result_service as retained;

/// Only the exact chat credential participates; narrower bearer/relay authority
/// must not borrow a result issued under its parent key.
pub(super) fn chat(
    auth: &McpAuthContext,
) -> Option<&crate::services::assistant_acknowledgement_service::ChatAuthority> {
    if auth.auth_method != AuthMethod::ApiKey {
        return None;
    }
    auth.chat.as_ref().filter(|chat| {
        auth.api_key_id.as_deref() == Some(chat.api_key_id.as_str())
            && chat.turn_live
            && !chat.turn_stopped
            && (!chat.guest || !chat.is_orchestrator())
    })
}

pub(super) async fn project(
    state: &AppState,
    auth: &McpAuthContext,
    content: Vec<serde_json::Value>,
    is_error: bool,
) -> (Vec<serde_json::Value>, Option<ToolResultDigest>) {
    let (content, digest, _) = project_with_outcome(state, auth, content, is_error, None).await;
    (content, digest)
}

pub(super) async fn project_with_outcome(
    state: &AppState,
    auth: &McpAuthContext,
    content: Vec<serde_json::Value>,
    is_error: bool,
    service_outcome: Option<crate::models::assistant_conversation::ServiceToolOutcome>,
) -> (
    Vec<serde_json::Value>,
    Option<ToolResultDigest>,
    Option<crate::models::assistant_conversation::ServiceToolOutcome>,
) {
    let Some(chat) = chat(auth) else {
        return (content, None, service_outcome);
    };
    if is_error || content.len() != 1 || content[0]["type"] != "text" {
        return (content, None, service_outcome);
    }
    let original = serde_json::json!({"content":content,"isError":false});
    let wire_len = match &service_outcome {
        Some(outcome) => serde_json::json!({
            "content": content,
            "isError": false,
            "structuredContent": {"nyxid_service_outcome": outcome},
        })
        .to_string()
        .len(),
        None => original.to_string().len(),
    };
    if wire_len <= retained::BUDGET {
        return (content, None, service_outcome);
    }
    let digest = result_digest(&original);
    let text = content[0]["text"].as_str().unwrap_or_default();
    let (value, outcome) = match retained::retain_with_outcome(
        &state.db,
        &state.encryption_keys,
        chat,
        &auth.user_id,
        text,
        service_outcome.clone(),
    )
    .await
    {
        Ok(value) => (value, service_outcome),
        Err(error) => {
            tracing::warn!(
                code = error.error_code(),
                "Large tool result retention unavailable"
            );
            let fallback = service_outcome.map(|prev| {
                crate::services::service_tool_outcome::build(
                    crate::services::service_tool_outcome::ServiceToolStage::ResponseBody,
                    prev.downstream_status,
                    Some("result_retention_unavailable"),
                    prev.operation.as_deref(),
                    prev.connection_id,
                )
            });
            (retained::unavailable(), fallback)
        }
    };
    (
        vec![serde_json::json!({"type":"text","text":value.to_string()})],
        Some(digest),
        outcome,
    )
}

pub(super) async fn read(
    state: &AppState,
    auth: &McpAuthContext,
    arguments: &serde_json::Value,
    id: Option<serde_json::Value>,
) -> Response {
    let Some(chat) = chat(auth) else {
        return tool_result(
            id,
            "Tool result continuation requires its original live chat turn",
            true,
        );
    };
    let request: retained::ReadRequest = match serde_json::from_value(arguments.clone()) {
        Ok(value) => value,
        Err(_) => {
            let general = "Use ref and a zero-based nonnegative integer part";
            let message = crate::services::assistant_team_tools::argument_message(
                general,
                arguments,
                &retained::definition().input_schema,
            );
            return tool_result(id, message.as_deref().unwrap_or(general), true);
        }
    };
    match retained::read_with_outcome(
        &state.db,
        &state.encryption_keys,
        chat,
        &auth.user_id,
        &request,
    )
    .await
    {
        Ok((mut value, mut service_outcome)) => {
            if is_guest_chat(auth)
                && let Some(outcome) = service_outcome.as_mut()
            {
                outcome.connection_id = None;
            }
            let mut response = content_result_with_outcome_and_diagnostic(
                id,
                vec![serde_json::json!({ "type": "text", "text": value.to_string() })],
                false,
                service_outcome.as_ref(),
                None,
            );
            // Random refs are transport locators, not business progress.
            value.as_object_mut().expect("part").remove("ref");
            response.extensions_mut().insert(result_digest(&value));
            response
        }
        Err(_) => tool_result(id, &retained::missing().to_string(), true),
    }
}

/// A part locator must not manufacture progress on identical business output.
/// Keep all other tools' legacy name/argument digest exactly as it was.
pub(super) fn progress_params(params: &serde_json::Value) -> serde_json::Value {
    let mut name = params["name"].as_str().unwrap_or_default();
    let mut args = params["arguments"].clone();
    if name == "nyx__call_tool" && args["tool_name"] == retained::TOOL_NAME {
        name = retained::TOOL_NAME;
        args = args["arguments_json"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .or_else(|| args.get("arguments").cloned())
            .unwrap_or_else(|| args.clone());
    }
    if name != retained::TOOL_NAME {
        return params.clone();
    }
    serde_json::json!({"name":name,"arguments":{"part":args["part"]}})
}
