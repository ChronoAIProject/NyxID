//! Provider boundary; only server-generated normalized commands cross it.
use super::{grok::Handle, openai};
use super::{
    runtime::{StartInput, Started, start_with_provider},
    transcript::Segment,
};
use crate::errors::{AppError, AppResult};
use crate::{
    AppState,
    errors::voice_start::Stage,
    models::{
        assistant_voice::VoicePreferences, assistant_voice_session::VoiceSession,
        downstream_service::VoiceProtocol,
    },
};
use serde_json::{Value, json};

pub(super) fn local_relay(protocol: Option<VoiceProtocol>) -> bool {
    protocol == Some(VoiceProtocol::XaiRealtime)
}

pub(super) fn unstarted(call: &VoiceSession) -> bool {
    local_relay(call.protocol) && call.reserved_until == 0 && call.control_socket_id.is_none()
}

fn validate_offer(relay: bool, sdp: &str) -> AppResult<()> {
    if relay {
        if !sdp.is_empty() {
            return Err(Stage::Transport.error(AppError::ValidationError(
                "Grok voice does not accept SDP".into(),
            )));
        }
        return Ok(());
    }
    if !sdp.starts_with("v=0")
        || !sdp.lines().any(|line| line.starts_with("m=audio "))
        || sdp.lines().any(|line| line.starts_with("m=video "))
        || sdp.len() > 64 * 1024
    {
        return Err(Stage::Transport.error(AppError::ValidationError(
            "Invalid voice offer or voice selection".into(),
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn prepare(
    state: &AppState,
    user: &str,
    conversation: &str,
    client_request_id: &str,
    mut preferences: VoicePreferences,
    sdp: &str,
    execution_enrolled: bool,
    client_key: Option<super::client_key::ClientKey>,
    resolved: super::credentials::Resolved,
) -> AppResult<Started> {
    let relay = local_relay(Some(resolved.protocol));
    validate_offer(relay, sdp)?;
    if relay {
        return super::grok_runtime::prepare(
            state,
            user,
            conversation,
            client_request_id,
            preferences,
            resolved.identity,
            execution_enrolled,
            client_key,
        )
        .await
        .map_err(|e| Stage::Thread.error(e));
    }
    let concurrency = crate::services::service_concurrency_service::acquire_policy(
        &state.db,
        resolved.concurrency_policy.as_ref(),
        user,
    )
    .await?;
    preferences.voice = Some(resolved.voice);
    let provider = openai::OpenAi::new(resolved.key)
        .map_err(|e| Stage::Transport.error(e))?
        .with_delegation_model(resolved.delegation_model);
    Box::pin(start_with_provider(
        state,
        StartInput {
            execution_enrolled,
            responses_billing: Some(resolved.token_billing),
            user,
            conversation,
            client_request_id,
            preferences,
            sdp,
            client_key,
        },
        resolved.identity,
        resolved.billing,
        provider,
        concurrency,
    ))
    .await
}

pub(super) struct Usage {
    pub seconds: i64,
    pub fields: mongodb::bson::Document,
}
impl Usage {
    pub(super) fn reported(event: &Value, previous: i64) -> AppResult<Self> {
        let raw = event["_nyx_usage_seconds"]
            .as_str()
            .ok_or(AppError::VoiceProviderUnavailable)?;
        let observed = openai::completed_seconds(raw)?.min(1800).max(previous);
        Ok(Self {
            seconds: observed,
            fields: mongodb::bson::doc! {"observed_seconds":observed,"provider_seconds":raw},
        })
    }
    fn measured(milliseconds: i64, previous: i64) -> Self {
        let milliseconds = milliseconds.max(previous).min(1_800_000);
        let observed = milliseconds / 1000;
        Self {
            seconds: observed,
            fields: mongodb::bson::doc! {"measured_ms":milliseconds,"observed_seconds":observed,"usage_source":"server_clock"},
        }
    }
}

pub(super) enum Input {
    Rejected,
    Accepted,
    CheckEcho,
}
pub(super) enum Close {
    Measured(bool, Usage),
    Confirmed,
    Drain,
}

impl Transport {
    pub(super) async fn input(&mut self, segment: &Segment) -> AppResult<Input> {
        let Self::Grok(relay) = self else {
            return Ok(Input::CheckEcho);
        };
        if !relay.accept_input(segment).await? {
            return Ok(Input::Rejected);
        }
        self.send(json!({"type":"nyx.input.accepted","id":segment.id}))
            .await?;
        Ok(Input::Accepted)
    }

    pub(super) fn pending(&mut self) -> Vec<Value> {
        match self {
            Self::Grok(relay) => relay.take_pending(),
            _ => Vec::new(),
        }
    }

    pub(super) fn sample(&self, previous: i64) -> Option<Usage> {
        match self {
            Self::Grok(relay) => Some(Usage::measured(relay.measured_ms(), previous)),
            _ => None,
        }
    }

    pub(super) async fn begin_close(&mut self, call: &VoiceSession) -> AppResult<Close> {
        if let Self::Grok(relay) = self {
            let confirmed = relay.close().await.is_ok();
            return Ok(Close::Measured(
                confirmed,
                Usage::measured(relay.measured_ms(), call.measured_ms),
            ));
        }
        if call.final_usage_confirmed {
            return Ok(Close::Confirmed);
        }
        self.send(json!({"type":"session.close"})).await?;
        Ok(Close::Drain)
    }
}

#[cfg(test)]
#[test]
fn offer_and_usage_contracts() {
    let sdp = "v=0\r\nm=audio 9 RTP/AVP 0";
    assert!(validate_offer(false, sdp).is_ok());
    assert!(validate_offer(false, "").is_err());
    assert!(validate_offer(false, &format!("{sdp}\r\nm=video 9")).is_err());
    assert!(validate_offer(true, sdp).is_err());
    assert!(validate_offer(true, "").is_ok());
    let event = json!({"_nyx_usage_seconds":"12.75"});
    let first = Usage::reported(&event, 0).unwrap();
    assert_eq!(first.seconds, 12);
    assert_eq!(
        Usage::reported(&event, first.seconds).unwrap().fields,
        first.fields
    );
    assert_eq!(Usage::reported(&event, 13).unwrap().seconds, 13);
    assert_eq!(Usage::measured(12999, 13000).seconds, 13);
    assert_eq!(Usage::measured(1800001, 0).seconds, 1800);
}

pub enum Transport {
    Openai(Box<openai::Socket>),
    Grok(Box<Handle>),
    Shared {
        inner: Box<Transport>,
        db: mongodb::Database,
        binding: Box<crate::models::assistant_sharing::SharedExecution>,
    },
}
impl Transport {
    pub async fn send(&mut self, event: Value) -> AppResult<()> {
        match self {
            Self::Shared { inner, db, binding } => {
                // Closing is bounded cleanup, never new model/tool authority.
                if event["type"] != "session.close" {
                    crate::services::shared_agent_transport::revalidate(db, binding).await?;
                }
                Box::pin(inner.send(event)).await
            }
            Self::Openai(socket) => openai::send(socket, event).await,
            Self::Grok(socket) => socket.send(event).await,
        }
    }
    /// Presentation facts are context for natural speech, never an exact read-back.
    pub(super) async fn presentation_context(&mut self, facts: Value) -> AppResult<()> {
        validate_context(&facts)?;
        if self.is_grok() {
            return self
                .send(json!({"type":"nyx.presentation_context","facts":facts}))
                .await;
        }
        // Build the complete sequence before sending any part. Thinking appends
        // supply silent factual context; only the last part requests speech.
        for event in presentation_appends(facts)? {
            self.send(event).await?;
        }
        Ok(())
    }
    pub async fn receive(&mut self) -> AppResult<Option<Value>> {
        match self {
            Self::Shared { inner, .. } => Box::pin(inner.receive()).await,
            Self::Openai(socket) => {
                let event = openai::receive(socket).await?;
                if event
                    .as_ref()
                    .and_then(|v| v["type"].as_str())
                    .is_some_and(|t| t.starts_with("nyx."))
                {
                    return Err(crate::errors::AppError::VoiceProviderUnavailable);
                }
                Ok(event)
            }
            Self::Grok(socket) => socket.receive().await,
        }
    }
    pub fn is_grok(&self) -> bool {
        match self {
            Self::Grok(_) => true,
            Self::Shared { inner, .. } => inner.is_grok(),
            _ => false,
        }
    }
}

fn validate_context(facts: &Value) -> AppResult<()> {
    if !facts.is_object() || facts.to_string().len() > super::speech::CONTEXT_MAX_BYTES {
        return Err(AppError::Internal(
            "Voice presentation context exceeds its bound".into(),
        ));
    }
    Ok(())
}

fn append(kind: &str, content: String) -> Value {
    json!({"type":kind,"event_id":uuid::Uuid::new_v4().to_string(),
        "delegation_id":null,"content":content})
}

fn presentation_appends(facts: Value) -> AppResult<Vec<Value>> {
    validate_context(&facts)?;
    // Live consumes plain spoken context, unlike Responses' typed tool outputs.
    // Serializing a large JSON envelope into that context reproduced spurious
    // caller captions and incomplete/wrong-language speech with silent input.
    let invalid = || AppError::Internal("Invalid voice presentation facts".into());
    let (header, body) = match facts["type"].as_str() {
        Some("task_result") => {
            let state = match facts["state"].as_str() {
                Some(state @ ("completed" | "failed")) => state,
                _ => return Err(invalid()),
            };
            let presentation = match facts["presentation"].as_str() {
                Some(value @ ("original" | "unavailable")) => value,
                _ => return Err(invalid()),
            };
            let error = match &facts["error_code"] {
                Value::Null => "none",
                Value::String(code)
                    if code.len() <= 128
                        && code.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') =>
                {
                    code
                }
                _ => return Err(invalid()),
            };
            let body = match facts.get("answer") {
                Some(Value::String(text)) => text.as_str(),
                None if presentation == "unavailable" => "No findings are supplied.",
                _ => return Err(invalid()),
            };
            (
                format!(
                    "Quoted task result. State: {state}. Presentation: {presentation}. Error: {error}."
                ),
                body,
            )
        }
        Some("owner_review_required")
            if facts["approval_surface"] == "nyxid_owner_card"
                && facts["speech_can_approve"] == false =>
        {
            let body = match facts.get("summary") {
                Some(Value::String(text)) => text.as_str(),
                None => "The action is pending owner review.",
                _ => return Err(invalid()),
            };
            ("Quoted action status: owner review required on the NyxID owner card. Speech cannot approve this action.".to_owned(), body)
        }
        _ => return Err(invalid()),
    };
    // One complete result is sent contiguously before returning to the caller.
    // Reserve the largest possible part numbers before any I/O; split only on
    // UTF-8 boundaries, preserving every character without sentence heuristics.
    let envelope = |part, count| format!("{header}\nPart {part} of {count}.\nQuoted findings:\n");
    let budget = super::runtime::COMMENTARY_MAX_BYTES
        .checked_sub(
            envelope(
                super::speech::CONTEXT_MAX_BYTES,
                super::speech::CONTEXT_MAX_BYTES,
            )
            .len(),
        )
        .filter(|budget| *budget >= 4)
        .ok_or_else(invalid)?;
    let mut chunks = vec![String::new()];
    let mut size = 0;
    for ch in body.chars() {
        if size + ch.len_utf8() > budget {
            chunks.push(String::new());
            size = 0;
        }
        chunks.last_mut().expect("context chunk").push(ch);
        size += ch.len_utf8();
    }
    let count = chunks.len();
    Ok(chunks
        .into_iter()
        .enumerate()
        .map(|(index, chunk)| {
            append(
                if index + 1 == count {
                    "session.commentary.append"
                } else {
                    "session.thinking.append"
                },
                format!("{}{chunk}", envelope(index + 1, count)),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::protocol::Role};

    async fn socket_pair() -> (Transport, openai::Socket) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connect = tokio::net::TcpStream::connect(listener.local_addr().unwrap());
        let (client, server) = tokio::join!(connect, listener.accept());
        let client = WebSocketStream::from_raw_socket(
            MaybeTlsStream::Plain(client.unwrap()),
            Role::Client,
            None,
        )
        .await;
        let server = WebSocketStream::from_raw_socket(
            MaybeTlsStream::Plain(server.unwrap().0),
            Role::Server,
            None,
        )
        .await;
        (Transport::Openai(Box::new(client)), server)
    }

    #[tokio::test]
    async fn long_results_arrive_losslessly_before_the_only_spoken_append() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (mut transport, mut provider) = socket_pair().await;
            let answer =
                "`net.connected=true` 音量95 العربية မြန်မာ 👩🏽‍💻\n\"quoted\"\\path\u{0}".repeat(30);
            let facts = json!({"type":"task_result","state":"completed",
                "presentation":"original","answer":answer,"error_code":null});
            let mut complete = String::new();
            let mut event_ids = std::collections::HashSet::new();
            let read = async {
                let mut index = 0;
                loop {
                    let frame = provider.next().await.unwrap().unwrap();
                    let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                    assert!(event_ids.insert(event["event_id"].as_str().unwrap().to_owned()));
                    assert!(event["delegation_id"].is_null());
                    let content = event["content"].as_str().unwrap();
                    assert!(content.len() <= super::super::runtime::COMMENTARY_MAX_BYTES);
                    index += 1;
                    let (metadata, body) = content.split_once("\nQuoted findings:\n").unwrap();
                    assert!(metadata.starts_with(
                        "Quoted task result. State: completed. Presentation: original. Error: none."
                    ));
                    let numbers: Vec<_> = metadata
                        .lines()
                        .last()
                        .unwrap()
                        .split_whitespace()
                        .collect();
                    assert_eq!(numbers[1].parse::<usize>().unwrap(), index);
                    let count = numbers[3].trim_end_matches('.').parse::<usize>().unwrap();
                    complete.push_str(body);
                    if event["type"] == "session.commentary.append" {
                        assert!(index > 1);
                        assert_eq!(count, index);
                        assert_eq!(complete, answer);
                        break;
                    }
                    assert_eq!(event["type"], "session.thinking.append");
                    assert!(index < count);
                }
            };
            let send = transport.presentation_context(facts.clone());
            let (sent, ()) = tokio::join!(send, read);
            sent.unwrap();
        })
        .await
        .unwrap();
    }

    #[test]
    fn short_context_keeps_one_append_and_oversized_context_is_rejected_whole() {
        let facts = json!({"type":"task_result","state":"failed",
            "presentation":"original","answer":"permission_denied","error_code":"permission_denied"});
        let events = presentation_appends(facts.clone()).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "session.commentary.append");
        let content = events[0]["content"].as_str().unwrap();
        assert!(content.starts_with(
            "Quoted task result. State: failed. Presentation: original. Error: permission_denied."
        ));
        assert!(content.ends_with("\nQuoted findings:\npermission_denied"));
        assert!(
            presentation_appends(
                json!({"answer":"x".repeat(super::super::speech::CONTEXT_MAX_BYTES)})
            )
            .is_err()
        );
        assert!(presentation_appends(json!(["not an object"])).is_err());
        assert!(presentation_appends(json!({"type":"task_result","state":"invented","presentation":"original","answer":"x"})).is_err());
        assert!(presentation_appends(json!({"type":"owner_review_required","approval_surface":"nyxid_owner_card","speech_can_approve":true})).is_err());
    }
}
