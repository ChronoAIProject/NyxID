use super::adapters::{self, Native, Output, invalid_response};
use crate::{
    errors::AppResult, models::usage_checkpoint::UsageCheckpointProtocol as Protocol,
    services::billing::model_usage::Evidence,
};
use serde_json::{Value, json};

/// Bounded cumulative usage; no addition of repeated provider usage snapshots.
/// Tool arguments are buffered until a complete terminal response so a caller
/// never receives an unusable partial function call or a native identifier.
pub(super) struct Decoder {
    native: Native,
    contract: Option<crate::models::platform_model_tariff::UsageContract>,
    invalid_usage: bool,
    decoder: crate::services::pool_ai_service::EventDecoder,
    body: Value,
    usage: Option<Value>,
    pub terminal: bool,
    sequence: Option<(i64, Value)>,
    claude_final_usage: Option<Box<Evidence>>,
    gemini_final_usage: bool,
    chat_final_usage: bool,
    chat_observations: Vec<Option<adapters::GptOssUsage>>,
}
impl Decoder {
    pub fn new(native: Native) -> Self {
        Self {
            native,
            contract: None,
            invalid_usage: false,
            decoder: Default::default(),
            body: match native {
                Native::Claude => json!({"type":"message","content":[],"stop_reason":null}),
                Native::Gemini => {
                    json!({"candidates":[{"content":{"parts":[]},"finishReason":null}]})
                }
                Native::GptOss => {
                    json!({"choices":[{"message":{"content":"","tool_calls":[]},"finish_reason":null}]})
                }
                Native::Responses => Value::Null,
            },
            usage: None,
            terminal: false,
            sequence: None,
            claude_final_usage: None,
            gemini_final_usage: false,
            chat_final_usage: false,
            chat_observations: Vec::new(),
        }
    }
    pub fn with_contract(
        mut self,
        contract: &crate::models::platform_model_tariff::UsageContract,
    ) -> Self {
        if super::certification::family_contract(contract) {
            self.contract = Some(contract.clone());
        }
        self
    }
    fn evidence(&self) -> AppResult<Evidence> {
        if self.invalid_usage {
            return Err(invalid_response());
        }
        let usage = self.usage.as_ref().ok_or_else(invalid_response)?;
        match &self.contract {
            Some(c) => super::contract_usage::evidence(self.native, usage, c),
            None => adapters::evidence(self.native, usage),
        }
    }
    pub fn partial_evidence(&self) -> Option<Evidence> {
        if self.native == Native::Gemini {
            let usage = self.usage.as_ref()?;
            if self.invalid_usage || !usage.is_object() {
                return None;
            }
            // An interrupted Gemini stream supplies only the counters seen on
            // the wire. Its diagnostic snapshot cannot establish omitted zeros.
            return crate::services::billing::model_usage::parse_usage(self.native.family(), usage)
                .ok();
        }
        self.evidence().ok()
    }
    // GPT-OSS can replace a report in the same read. A rejected report
    // is an explicit withdrawal, distinct from no report at all.
    pub fn take_chat_observations(&mut self) -> Vec<Option<adapters::GptOssUsage>> {
        std::mem::take(&mut self.chat_observations)
    }

    // These protocols have at most one terminal report.
    pub fn checkpoint(&self) -> Option<(Protocol, AppResult<Evidence>)> {
        match self.native {
            Native::Responses if self.terminal => Some((Protocol::Responses, self.evidence())),
            // A later frame cannot replace the validated message_delta.
            Native::Claude => Some((
                Protocol::Messages,
                Ok(self.claude_final_usage.as_deref()?.clone()),
            )),
            // Gemini may send its final counters after finishReason. Without
            // EOF, a received snapshot has no established finality contract.
            _ => None,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> AppResult<Vec<String>> {
        let mut texts = vec![];
        self.chat_observations.clear();
        if self.native == Native::Claude && self.terminal {
            return Ok(texts);
        }
        for &byte in bytes {
            let Some(event) = self.decoder.push_byte(byte) else {
                continue;
            };
            let event = event.inspect_err(|_| self.invalid_usage |= self.contract.is_some())?;
            if event.data == "[DONE]" {
                if self.terminal
                    || self.native != Native::GptOss
                    || self.body["choices"][0]["finish_reason"].is_null()
                {
                    self.invalid_usage |= self.contract.is_some();
                    return Err(invalid_response());
                }
                self.terminal = true;
                continue;
            }
            let mut data: Value = if self.contract.is_some() {
                match super::contract_usage::parse(event.data.as_bytes()) {
                    Ok(value) => value,
                    Err(error) => {
                        self.invalid_usage = true;
                        return Err(error);
                    }
                }
            } else {
                serde_json::from_str(&event.data).map_err(|_| invalid_response())?
            };
            if self.contract.is_some() {
                if self.native == Native::Claude {
                    super::contract_usage::claude_stream_update(&mut data);
                }
                // Inspect every snapshot, including fields on ignored lifecycle
                // events; a later valid snapshot cannot erase an unknown charge.
                let checked = (|| {
                    for body in [&data, &data["response"], &data["message"]] {
                        super::contract_usage::envelope(self.native, body)?;
                        for key in ["usage", "usageMetadata"] {
                            if let Some(u) = body.get(key).filter(|u| !u.is_null()) {
                                super::contract_usage::validate(self.native, u)?;
                            }
                        }
                    }
                    Ok::<(), crate::errors::AppError>(())
                })();
                if checked.is_err() {
                    self.invalid_usage = true;
                }
                checked?;
            }
            if let Some(n) = data.get("sequence_number") {
                let Some(n) = n.as_i64().filter(|n| *n >= 0) else {
                    self.invalid_usage |= self.contract.is_some();
                    return Err(invalid_response());
                };
                if let Some((last, previous)) = &self.sequence {
                    if *last == n && previous == &data {
                        continue;
                    }
                    if n <= *last {
                        self.invalid_usage |= self.contract.is_some();
                        return Err(invalid_response());
                    }
                }
                self.sequence = Some((n, data.clone()));
            }
            if self.terminal
                || data.get("error").is_some()
                || event.event_type.as_deref() == Some("error")
            {
                self.invalid_usage |= self.contract.is_some();
                return Err(invalid_response());
            }
            match self.native {
                Native::Responses => match data["type"].as_str().or(event.event_type.as_deref()) {
                    Some("response.output_text.delta") => {
                        texts.push(data["delta"].as_str().ok_or_else(invalid_response)?.into())
                    }
                    Some("response.completed" | "response.incomplete") => {
                        self.body = data["response"].clone();
                        self.usage = self.body.get("usage").cloned();
                        self.terminal = true;
                    }
                    Some("response.failed" | "response.error") => return Err(invalid_response()),
                    // These events contain private response/item identifiers. No forwarding.
                    Some(
                        "response.created"
                        | "response.in_progress"
                        | "response.output_item.added"
                        | "response.output_item.done"
                        | "response.content_part.added"
                        | "response.content_part.done"
                        | "response.output_text.done"
                        | "response.function_call_arguments.delta"
                        | "response.function_call_arguments.done"
                        | "response.reasoning_summary_part.added"
                        | "response.reasoning_summary_part.done"
                        | "response.reasoning_summary_text.delta"
                        | "response.reasoning_summary_text.done",
                    ) => {}
                    _ => return Err(invalid_response()),
                },
                Native::Claude => match data["type"].as_str() {
                    Some("message_start") => {
                        if self.usage.is_some() {
                            return Err(invalid_response());
                        }
                        self.usage = data["message"].get("usage").cloned();
                    }
                    Some("content_block_start") => {
                        let index = data["index"].as_u64().ok_or_else(invalid_response)? as usize;
                        let parts = self.body["content"]
                            .as_array_mut()
                            .ok_or_else(invalid_response)?;
                        if index != parts.len() || index > 128 {
                            return Err(invalid_response());
                        }
                        let block = &data["content_block"];
                        match block["type"].as_str() {
                            Some("text") => {
                                let t = block["text"].as_str().ok_or_else(invalid_response)?;
                                texts.push(t.into());
                                parts.push(json!({"type":"text","text":t}));
                            }
                            Some("thinking" | "redacted_thinking") if self.contract.is_some() => {
                                parts.push(block.clone());
                            }
                            Some(kind)
                                if self.contract.is_some() && super::claude::server_block(kind) =>
                            {
                                parts.push(json!({"type":kind}));
                            }
                            Some("tool_use") => parts.push(json!({
                                "type":"tool_use","id":block["id"],"name":block["name"],
                                "initial_input":block["input"],"partial":""
                            })),
                            _ => return Err(invalid_response()),
                        }
                    }
                    Some("content_block_delta") => {
                        let index = data["index"].as_u64().ok_or_else(invalid_response)? as usize;
                        let part = self.body["content"]
                            .as_array_mut()
                            .and_then(|p| p.get_mut(index))
                            .ok_or_else(invalid_response)?;
                        match data["delta"]["type"].as_str() {
                            Some("text_delta") if part["type"] == "text" => {
                                let t = data["delta"]["text"]
                                    .as_str()
                                    .ok_or_else(invalid_response)?;
                                let mut s = part["text"]
                                    .as_str()
                                    .ok_or_else(invalid_response)?
                                    .to_owned();
                                s.push_str(t);
                                part["text"] = json!(s);
                                texts.push(t.into());
                            }
                            Some("thinking_delta" | "signature_delta")
                                if self.contract.is_some() && part["type"] == "thinking" =>
                            {
                                let key = if data["delta"]["type"] == "thinking_delta" {
                                    "thinking"
                                } else {
                                    "signature"
                                };
                                let delta =
                                    data["delta"][key].as_str().ok_or_else(invalid_response)?;
                                let value = part
                                    .as_object_mut()
                                    .ok_or_else(invalid_response)?
                                    .entry(key)
                                    .or_insert_with(|| json!(""));
                                let Value::String(value) = value else {
                                    return Err(invalid_response());
                                };
                                value.push_str(delta);
                            }
                            Some("input_json_delta") if part["type"] == "server_tool_use" => {}
                            Some("input_json_delta") if part["type"] == "tool_use" => {
                                let mut s = part["partial"]
                                    .as_str()
                                    .ok_or_else(invalid_response)?
                                    .to_owned();
                                s.push_str(
                                    data["delta"]["partial_json"]
                                        .as_str()
                                        .ok_or_else(invalid_response)?,
                                );
                                part["partial"] = json!(s);
                            }
                            _ => return Err(invalid_response()),
                        }
                    }
                    Some("content_block_stop") => {
                        let index = data["index"].as_u64().ok_or_else(invalid_response)? as usize;
                        let part = self.body["content"]
                            .as_array_mut()
                            .and_then(|p| p.get_mut(index))
                            .ok_or_else(invalid_response)?;
                        if part["type"] == "tool_use" {
                            // Only this block's stop makes its input available for delivery.
                            // Missing input fails output validation independently of usage.
                            let partial = part["partial"].take();
                            let raw = partial.as_str().ok_or_else(invalid_response)?;
                            part["input"] = if raw.is_empty() {
                                part["initial_input"].take()
                            } else if self.contract.is_some() {
                                super::contract_usage::parse(raw.as_bytes()).unwrap_or(Value::Null)
                            } else {
                                serde_json::from_str(raw).map_err(|_| invalid_response())?
                            };
                        }
                    }
                    Some("message_delta") => {
                        if self.claude_final_usage.is_some()
                            || data["usage"]["output_tokens"]
                                .as_i64()
                                .is_none_or(|n| n < 0)
                        {
                            return Err(invalid_response());
                        }
                        super::claude::finish(&data["delta"]["stop_reason"])?;
                        self.body["stop_reason"] = data["delta"]["stop_reason"].clone();
                        let usage = self
                            .usage
                            .as_mut()
                            .and_then(Value::as_object_mut)
                            .ok_or_else(invalid_response)?;
                        for (k, v) in data["usage"].as_object().ok_or_else(invalid_response)? {
                            // A nullable field means no update to the earlier snapshot.
                            if !v.is_null() {
                                usage.insert(k.clone(), v.clone());
                            }
                        }
                        self.claude_final_usage = Some(Box::new(self.evidence()?));
                    }
                    Some("message_stop") => {
                        if self.claude_final_usage.is_none() {
                            return Err(invalid_response());
                        }
                        self.terminal = true;
                        break;
                    }
                    Some("ping") => {}
                    _ => return Err(invalid_response()),
                },
                Native::Gemini => {
                    // After the candidate finishes, only a usage-only frame may
                    // follow. More output makes the earlier counters ambiguous.
                    if !self.body["candidates"][0]["finishReason"].is_null()
                        && data["candidates"].as_array().is_some_and(|v| !v.is_empty())
                    {
                        self.invalid_usage = true;
                        return Err(invalid_response());
                    }
                    if let Some(u) = data.get("usageMetadata") {
                        self.usage = Some(u.clone());
                    }
                    if let Some(candidates) =
                        data["candidates"].as_array().filter(|v| !v.is_empty())
                    {
                        if candidates.len() != 1 {
                            return Err(invalid_response());
                        }
                        let c = &candidates[0];
                        if let Some(parts) = c["content"]["parts"].as_array() {
                            for part in parts {
                                adapters::gemini_call_signature(part, self.contract.is_some())?;
                                if let Some(t) = part["text"].as_str()
                                    && part["thought"] != true
                                {
                                    texts.push(t.into());
                                }
                                self.body["candidates"][0]["content"]["parts"]
                                    .as_array_mut()
                                    .unwrap()
                                    .push(part.clone());
                            }
                        }
                        let reason = &c["finishReason"];
                        if super::contract_usage::gemini_finish(reason, self.contract.is_some())
                            != super::contract_usage::GeminiFinish::InProgress
                        {
                            self.body["candidates"][0]["finishReason"] = reason.clone();
                        }
                    }
                    if !self.body["candidates"][0]["finishReason"].is_null()
                        && data.get("usageMetadata").is_some()
                    {
                        self.gemini_final_usage = true;
                    }
                    // Gemini's final usage may follow finishReason. EOF is its terminal marker.
                }
                Native::GptOss => {
                    let choices = data["choices"].as_array().ok_or_else(invalid_response)?;
                    if choices.len() > 1 {
                        return Err(invalid_response());
                    }
                    if let Some(c) = choices.first() {
                        if c["index"] != 0 {
                            return Err(invalid_response());
                        }
                        if let Some(t) = c["delta"]["content"].as_str() {
                            let mut s = self.body["choices"][0]["message"]["content"]
                                .as_str()
                                .unwrap()
                                .to_owned();
                            s.push_str(t);
                            self.body["choices"][0]["message"]["content"] = json!(s);
                            texts.push(t.into());
                        }
                        if let Some(calls) = c["delta"]["tool_calls"].as_array() {
                            for call in calls {
                                let index = call["index"]
                                    .as_u64()
                                    .filter(|n| *n < 128)
                                    .ok_or_else(invalid_response)?
                                    as usize;
                                let stored = self.body["choices"][0]["message"]["tool_calls"]
                                    .as_array_mut()
                                    .unwrap();
                                if index > stored.len() {
                                    return Err(invalid_response());
                                }
                                if index == stored.len() {
                                    stored.push(json!({"type":"function","function":{"name":"","arguments":""}}));
                                }
                                for key in ["name", "arguments"] {
                                    if let Some(t) = call["function"][key].as_str() {
                                        let mut s = stored[index]["function"][key]
                                            .as_str()
                                            .unwrap()
                                            .to_owned();
                                        s.push_str(t);
                                        stored[index]["function"][key] = json!(s);
                                    }
                                }
                            }
                        }
                        if let Some(reason) = c.get("finish_reason").filter(|r| !r.is_null()) {
                            self.body["choices"][0]["finish_reason"] = reason.clone();
                        }
                    }
                    if let Some(usage) = data.get("usage").filter(|u| !u.is_null()) {
                        self.usage = Some(usage.clone());
                        if !self.body["choices"][0]["finish_reason"].is_null() {
                            self.chat_final_usage = true;
                            self.chat_observations
                                .push(adapters::GptOssUsage::parse(usage).ok());
                        }
                    }
                }
            }
        }
        Ok(texts)
    }
    pub fn finish(
        &mut self,
        clean_eof: bool,
        id: &str,
    ) -> AppResult<(AppResult<Output>, Evidence)> {
        if (self.contract.is_some() || self.native == Native::Gemini)
            && self.decoder.has_incomplete_event()
        {
            self.invalid_usage = true;
        }
        if self.native == Native::Gemini && clean_eof {
            self.terminal = self.gemini_final_usage;
            super::contract_usage::final_response(
                self.native,
                &self.body,
                self.contract.is_some(),
            )?;
        }
        if !self.terminal
            || self.invalid_usage
            || (self.native == Native::GptOss && !self.chat_final_usage)
        {
            return Err(invalid_response());
        }
        let evidence = match &self.claude_final_usage {
            Some(evidence) => evidence.as_ref().clone(),
            None => self.evidence()?,
        };
        Ok((
            match &self.contract {
                Some(c) => adapters::output_contract(self.native, &self.body, id, c),
                None => adapters::output(self.native, &self.body, id, false),
            },
            evidence,
        ))
    }
}
