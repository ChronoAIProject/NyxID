//! Messages-specific options and private tool-loop state. Chat flattens text and
//! replaces native call IDs, so the original block order must be reconstructed.
use super::{
    adapters::{Output, invalid_response, unsupported},
    signatures::Signatures,
};
use crate::{
    errors::{AppError, AppResult},
    models::platform_model::ModelRoute,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use zeroize::Zeroizing;

pub(super) const FORCED_TOOL_ERROR: &str =
    "This model does not support forced tool calls. Use tool_choice auto or none.";

/// Only schema-constrained Messages requests can end in schema_enforcement_failed.
/// Inspect the native payload so ordinary function tools still stream text.
pub(super) fn enforces_schema(body: &Value) -> bool {
    body["output_config"]["format"]["type"] == "json_schema"
        || body["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|tool| tool["strict"] == true))
}

pub(super) fn omit_blank_text(content: &mut Value) -> AppResult<()> {
    let parts = content.as_array_mut().ok_or_else(unsupported)?;
    let blank = |part: &Value| {
        part["type"] == "text"
            && part["text"]
                .as_str()
                .is_some_and(|text| text.trim().is_empty())
    };
    if parts.len() > 1 && !parts.iter().all(blank) {
        parts.retain(|part| !blank(part));
    }
    for result in parts
        .iter_mut()
        .filter(|part| part["type"] == "tool_result")
    {
        let empty = match result.get_mut("content") {
            Some(Value::Array(blocks)) => {
                blocks.retain(|block| !blank(block));
                blocks.is_empty()
            }
            Some(Value::String(text)) => text.trim().is_empty(),
            _ => false,
        };
        if empty {
            result
                .as_object_mut()
                .ok_or_else(unsupported)?
                .remove("content");
        }
    }
    Ok(())
}

pub(super) fn prepare_request(native_model: &str, body: &mut Value) -> AppResult<()> {
    let forced_tools = match native_model {
        "claude-opus-5-5" | "claude-opus-5-6" | "claude-sonnet-5-5" | "claude-sonnet-5-6"
        | "claude-fable-5-2" => false,
        "claude-haiku-5-5" => true,
        _ => return Ok(()),
    };
    if !forced_tools && matches!(body["tool_choice"]["type"].as_str(), Some("any" | "tool")) {
        return Err(AppError::BadRequest(FORCED_TOOL_ERROR.into()));
    }
    let fields = body.as_object_mut().ok_or_else(unsupported)?;
    fields.remove("temperature");
    fields.remove("top_p");
    Ok(())
}

pub(super) fn finish(reason: &Value) -> AppResult<&'static str> {
    match reason.as_str() {
        Some("end_turn" | "stop_sequence") => Ok("stop"),
        Some("tool_use") => Ok("tool_calls"),
        Some("max_tokens" | "model_context_window_exceeded" | "pause_turn") => Ok("length"),
        Some("refusal" | "schema_enforcement_failed") => Ok("content_filter"),
        _ => Err(invalid_response()),
    }
}

// A paused server loop has no executable Chat continuation. Only its
// text may be returned, and the separate usage checks still apply.
pub(super) fn server_block(kind: &str) -> bool {
    matches!(
        kind,
        "server_tool_use"
            | "web_search_tool_result"
            | "web_fetch_tool_result"
            | "code_execution_tool_result"
            | "bash_code_execution_tool_result"
            | "text_editor_code_execution_tool_result"
            | "tool_search_tool_result"
    )
}

pub(super) type Prefix = [u8; 32];

fn digest(value: impl Serialize) -> AppResult<Prefix> {
    let mut canonical = serde_json::to_value(value).map_err(|_| unsupported())?;
    canonical.sort_all_objects();
    let bytes = Zeroizing::new(serde_json::to_vec(&canonical).map_err(|_| unsupported())?);
    Ok(Sha256::digest(bytes.as_slice()).into())
}

// Chat exposes the serialized input as a string. Parsing it into a Messages
// object can erase edits such as 1.0 to 1e0. Compare each original token with
// the spelling the Chat adapter emits, only for a candidate replay.
fn same_number_text(input: &Value, raw: &str) -> bool {
    match input {
        Value::Number(n) => raw == n.to_string(),
        Value::Array(items) => serde_json::from_str::<Vec<&RawValue>>(raw).is_ok_and(|values| {
            items.len() == values.len()
                && items
                    .iter()
                    .zip(values)
                    .all(|(item, value)| same_number_text(item, value.get()))
        }),
        Value::Object(fields) => {
            serde_json::from_str::<HashMap<String, &RawValue>>(raw).is_ok_and(|values| {
                fields.iter().all(|(key, item)| {
                    values
                        .get(key)
                        .is_some_and(|value| same_number_text(item, value.get()))
                })
            })
        }
        _ => true,
    }
}

#[derive(Serialize, Deserialize)]
enum Block {
    Thinking(Value),
    Text(usize),
    Tool { public: String, native: String },
}

#[derive(Serialize, Deserialize)]
pub(super) struct Turn {
    blocks: Vec<Block>,
    visible: Prefix,
}

impl Turn {
    pub(super) fn capture(parts: &[Value], out: &Output) -> AppResult<Self> {
        let mut blocks = Vec::with_capacity(parts.len());
        let mut tools = Vec::new();
        for part in parts {
            blocks.push(match part["type"].as_str() {
                Some("thinking")
                    if part["thinking"].is_string()
                        && part["signature"].as_str().is_some_and(|s| !s.is_empty())
                        && part.as_object().is_some_and(|o| o.len() == 3) =>
                {
                    Block::Thinking(part.clone())
                }
                Some("redacted_thinking")
                    if part["data"].as_str().is_some_and(|s| !s.is_empty())
                        && part.as_object().is_some_and(|o| o.len() == 2) =>
                {
                    Block::Thinking(part.clone())
                }
                Some("text") => {
                    let text = part["text"].as_str().ok_or_else(invalid_response)?;
                    if text.is_empty() {
                        continue;
                    }
                    Block::Text(text.len())
                }
                Some("tool_use") => {
                    let public = &out.calls.get(tools.len()).ok_or_else(invalid_response)?["id"];
                    let native = part["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(invalid_response)?;
                    tools.push((public, &part["name"], &part["input"]));
                    Block::Tool {
                        public: public.as_str().ok_or_else(invalid_response)?.to_owned(),
                        native: native.to_owned(),
                    }
                }
                _ => return Err(invalid_response()),
            });
        }
        Ok(Self {
            blocks,
            visible: digest((&out.text, tools))?,
        })
    }

    // One encrypted record per assistant message, even for parallel calls.
    pub(super) fn bind(self, prefix: Prefix, signatures: &mut Signatures) -> AppResult<()> {
        let first = self
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Tool { public, .. } => Some(public),
                _ => None,
            })
            .ok_or_else(invalid_response)?;
        signatures.insert(
            first.clone(),
            serde_json::to_string(&(prefix, &self)).map_err(|_| invalid_response())?,
        );
        Ok(())
    }

    fn replay(
        self,
        content: &mut Value,
        ids: &mut HashMap<String, String>,
        arguments: &HashMap<&str, &str>,
    ) -> AppResult<()> {
        let parts = content.as_array().ok_or_else(unsupported)?;
        let mut text = String::new();
        let mut calls = Vec::new();
        for part in parts {
            match part["type"].as_str() {
                Some("text") => text.push_str(part["text"].as_str().ok_or_else(unsupported)?),
                Some("tool_use") => calls.push((&part["id"], &part["name"], &part["input"])),
                _ => return Err(unsupported()),
            }
        }
        if digest((&text, &calls))? != self.visible
            || calls.iter().any(|(id, _, input)| {
                id.as_str()
                    .and_then(|id| arguments.get(id))
                    .is_none_or(|raw| !same_number_text(input, raw))
            })
        {
            return Ok(());
        }
        let mut calls = calls.into_iter();
        let mut rest = text.as_str();
        let mut restored = Vec::with_capacity(self.blocks.len());
        for block in self.blocks {
            restored.push(match block {
                Block::Thinking(block) => block,
                // Older records may still contain empty text boundaries.
                Block::Text(0) => continue,
                Block::Text(len) => {
                    let (part, tail) = rest.split_at_checked(len).ok_or_else(unsupported)?;
                    rest = tail;
                    json!({"type":"text","text":part})
                }
                Block::Tool { public, native } => {
                    let (_, name, input) = calls.next().ok_or_else(unsupported)?;
                    let block = json!({"type":"tool_use","id":native,"name":name,"input":input});
                    ids.insert(public, native);
                    block
                }
            });
        }
        *content = Value::Array(restored);
        Ok(())
    }
}

// Prefix checks cover instructions, tool declarations and all earlier messages.
// An edited, compacted or expired history must not inherit stale reasoning.
pub(super) fn restore(
    body: &mut Value,
    chat: &Value,
    route: &ModelRoute,
    signatures: &Signatures,
) -> AppResult<Prefix> {
    let mut prefix = digest((
        &route.id,
        &route.credential_service_id,
        &route.target,
        &body["system"],
        &body["tools"],
    ))?;
    let arguments: HashMap<_, _> = chat["messages"]
        .as_array()
        .ok_or_else(unsupported)?
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .filter_map(|call| {
            Some((
                call["id"].as_str()?,
                call["function"]["arguments"].as_str()?,
            ))
        })
        .collect();
    let mut ids = HashMap::<String, String>::new();
    for message in body["messages"].as_array_mut().ok_or_else(unsupported)? {
        let content = &mut message["content"];
        let parts = content.as_array_mut().ok_or_else(unsupported)?;
        for part in parts.iter_mut() {
            if part["type"] == "tool_result"
                && let Some(native) = part["tool_use_id"].as_str().and_then(|id| ids.get(id))
            {
                part["tool_use_id"] = json!(native);
            }
        }
        if let Some(saved) = parts
            .iter()
            .find(|p| p["type"] == "tool_use")
            .and_then(|p| p["id"].as_str())
            .and_then(|id| signatures.get(id))
        {
            let (expected, turn): (Prefix, Turn) =
                serde_json::from_str(saved).map_err(|_| unsupported())?;
            if prefix == expected {
                turn.replay(content, &mut ids, &arguments)?;
            }
        }
        // Replay compares the original visible text. The next prefix covers
        // the blocks actually sent to Claude.
        omit_blank_text(content)?;
        prefix = digest((prefix, message))?;
    }
    Ok(prefix)
}
