//! CMA Response GETs contain the entire tool history. Observe their lifecycle
//! under a bounded wire budget without retaining that history in a watch wake.
use crate::errors::{AppError, AppResult};
use crate::models::async_service_operation::{AsyncServiceOperation, CmaOperationKind};
use crate::services::mcp_service::McpToolEndpoint;
use serde_json::{Value, json};

pub(crate) const RESPONSE_BYTES: usize = super::super::assistant_cma_gateway::MAX_RESPONSE_BYTES;

/// Called only after the executor revalidates the trusted submit contract,
/// exact destination and live authority. No ordinary service gets this budget.
pub(crate) fn applies(watch: &AsyncServiceOperation, endpoint: &McpToolEndpoint) -> bool {
    watch.contract.presentation == Some(CmaOperationKind::Response)
        && watch
            .cma
            .as_ref()
            .is_some_and(|cma| cma.kind == CmaOperationKind::Response)
        && endpoint.method == "GET"
        && matches!(
            endpoint.path.as_str(),
            "/api/v1/responses/{response_id}" | "/api/v2/responses/{response_id}"
        )
        && (endpoint.name == watch.contract.status_operation
            || endpoint.name == watch.contract.result_operation)
}

/// Preserve small results byte-for-byte. Oversized wire responses remain above
/// the ordinary limit so the caller settles them as result_too_large.
pub(crate) fn project(text: &str, response: &str, agent: &str) -> AppResult<String> {
    use super::super::async_service_operation::RESULT_BYTES;
    if text.len() <= RESULT_BYTES || text.len() > RESPONSE_BYTES {
        return Ok(text.to_owned());
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|_| AppError::ValidationError("Invalid CMA operation status".into()))?;
    let observed_agent = value["conversation"]["id"]
        .as_str()
        .or_else(|| value["agent_id"].as_str());
    if value["id"].as_str() != Some(response)
        || observed_agent != Some(agent)
        || value
            .get("agent_id")
            .is_some_and(|id| id.as_str() != Some(agent))
        || value
            .get("conversation")
            .is_some_and(|v| v["id"].as_str() != Some(agent))
        || response.len() > 256
        || agent.len() > 256
    {
        return Err(AppError::Forbidden("CMA response binding changed".into()));
    }
    let mut projected = json!({
        "id": response,
        "conversation": {"id": agent},
        "output_omitted": true,
        "full_result_requires_read": true,
    });
    let mut omitted = Vec::new();
    // Bound encoded JSON, including escapes. Unknown output, tool arguments,
    // metadata and input never enter the durable encrypted result.
    for field in [
        "status",
        "phase",
        "callback_url",
        "error",
        "incomplete_details",
    ] {
        if let Some(item) = value.get(field) {
            if item.to_string().len() <= 2048 {
                projected[field] = item.clone();
            } else {
                projected[field] = Value::Null;
                omitted.push(field);
            }
        }
    }
    if !omitted.is_empty() {
        projected["omitted_fields"] = json!(omitted);
    }
    let result = projected.to_string();
    if result.len() > RESULT_BYTES {
        return Err(AppError::ValidationError(
            "Invalid CMA operation projection".into(),
        ));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: &str) -> Value {
        json!({"id":"resp_test","status":status,"conversation":{"id":"agt_test"},
            "callback_url":"https://cma.example/agents/agt_test",
            "output":[{"type":"mcp_call","output":"x".repeat(128 * 1024)}]})
    }

    #[test]
    fn large_history_preserves_lifecycle_and_omits_output() {
        for status in ["in_progress", "completed", "failed", "incomplete"] {
            let mut value = response(status);
            value["incomplete_details"] = json!({"reason":"interrupted"});
            value["error"] = json!({"code":"test_failure","message":"Untrusted failure"});
            let text = project(&value.to_string(), "resp_test", "agt_test").unwrap();
            assert!(text.len() < super::super::super::async_service_operation::RESULT_BYTES);
            let result: Value = serde_json::from_str(&text).unwrap();
            for field in [
                "id",
                "status",
                "conversation",
                "callback_url",
                "error",
                "incomplete_details",
            ] {
                assert_eq!(result[field], value[field]);
            }
            assert_eq!(result["output_omitted"], true);
            assert_eq!(result["full_result_requires_read"], true);
            assert!(result.get("output").is_none());
        }
    }

    #[test]
    fn small_results_and_wire_overflow_keep_their_original_contract() {
        for text in [
            " {\"status\":\"completed\"} ".to_owned(),
            "x".repeat(RESPONSE_BYTES + 1),
        ] {
            assert_eq!(project(&text, "resp_test", "agt_test").unwrap(), text);
        }
    }

    #[test]
    fn mismatched_response_or_agent_is_rejected() {
        for (response, agent) in [("resp_other", "agt_test"), ("resp_test", "agt_other")] {
            assert!(matches!(
                project(&self::response("completed").to_string(), response, agent),
                Err(AppError::Forbidden(_))
            ));
        }
        let mut value = response("completed");
        value["agent_id"] = json!("agt_other");
        assert!(project(&value.to_string(), "resp_test", "agt_test").is_err());
    }

    #[test]
    fn encoded_lifecycle_fields_cannot_exceed_retained_budget() {
        let mut value = response("failed");
        value["error"] = json!({"message":"\u{0001}".repeat(4000)});
        value["callback_url"] = json!("x".repeat(3000));
        let result: Value =
            serde_json::from_str(&project(&value.to_string(), "resp_test", "agt_test").unwrap())
                .unwrap();
        assert_eq!(result["status"], "failed");
        assert!(result["error"].is_null());
        assert!(result["callback_url"].is_null());
        assert_eq!(result["omitted_fields"], json!(["callback_url", "error"]));
    }
}
