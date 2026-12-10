//! Human-only control and bounded PCM relay. Never accepts transcripts or provider frames.
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES},
        assistant_voice::{REQUESTS, VoiceRequest},
        assistant_voice_session::VoiceSession,
    },
    mw::auth::AuthUser,
};
use axum::{
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::HeaderMap,
    response::Response,
};
use futures::{StreamExt, TryStreamExt};
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};
use serde_json::json;

enum Authority {
    Human(String),
    Key,
}

/// Dedicated bounded wire projection; persisted model fields are never serialized directly.
#[derive(Serialize)]
struct FragmentResponse {
    text: String,
    start_ms: i64,
    end_ms: i64,
}
fn fragments_response(
    voice: Option<&crate::models::assistant_message::VoiceTranscript>,
) -> Vec<FragmentResponse> {
    let Some(voice) = voice else {
        return Vec::new();
    };
    let mut bytes = 0usize;
    voice
        .fragments
        .iter()
        .take(crate::services::voice::transcript::MAX_FRAGMENTS)
        .take_while(|f| {
            bytes = bytes.saturating_add(f.text.len());
            bytes <= crate::services::voice::transcript::MAX_TEXT_BYTES
                && f.start_ms >= 0
                && f.end_ms >= f.start_ms
                && f.end_ms <= 1_830_000
        })
        .map(|f| FragmentResponse {
            text: f.text.clone(),
            start_ms: f.start_ms,
            end_ms: f.end_ms,
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum ClientEvent {
    PttBegin,
    PttCommit,
    Heartbeat {
        generation: i64,
        playback_ms: i64,
        playback_audible: bool,
        revision: i64,
    },
}

fn send_to_relay(
    relay: &tokio::sync::mpsc::Sender<crate::services::voice::grok::ClientInput>,
    input: crate::services::voice::grok::ClientInput,
) -> AppResult<()> {
    use tokio::sync::mpsc::error::TrySendError;
    match relay.try_send(input) {
        // The provider relay may stop before the authoritative session state
        // arrives. Keep the control stream alive to deliver that snapshot.
        Ok(()) | Err(TrySendError::Closed(_)) => Ok(()),
        Err(TrySendError::Full(_)) => Err(AppError::ClientDisconnected),
    }
}

pub async fn stream(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, sid)): Path<(String, String)>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> AppResult<Response> {
    super::super::login_client_context::require_first_party_human(&auth)?;
    open(state, auth, id, sid, headers, upgrade).await
}

pub(super) async fn open(
    state: AppState,
    auth: AuthUser,
    id: String,
    sid: String,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> AppResult<Response> {
    use crate::errors::voice_start::Stage;
    let prepared = async {
        super::client_key::origin(&state, &auth, &headers).map_err(|e| Stage::Origin.error(e))?;
        let authority = if auth.auth_method == crate::mw::auth::AuthMethod::ApiKey {
            Authority::Key
        } else {
            super::super::login_client_context::require_first_party_human(&auth)
                .map_err(|e| Stage::Origin.error(e))?;
            Authority::Human(
                auth.session_id
                    .ok_or_else(|| {
                        Stage::Origin.error(AppError::Forbidden(
                            "An active browser session is required".into(),
                        ))
                    })?
                    .to_string(),
            )
        };
        let call =
            crate::services::voice::session::get(&state.db, &auth.user_id.to_string(), &id, &sid)
                .await
                .map_err(|e| Stage::Thread.error(e))?;
        crate::services::voice::client_key::access_call(
            &state.db,
            &auth,
            &call,
            "GET",
            &format!("/voice/sessions/{sid}/stream"),
            true,
        )
        .await?;
        if call.dictation {
            return Err(AppError::Forbidden(
                "Dictation has a dedicated audio-only stream".into(),
            ));
        }
        let socket_id = uuid::Uuid::new_v4().to_string();
        crate::services::voice::session::claim_stream(&state.db, &call, &socket_id).await?;
        Ok((authority, call, socket_id))
    }
    .await;
    let (authority, call, socket_id) = crate::services::voice::diagnostics::finish(
        &state.db,
        &auth.user_id.to_string(),
        prepared,
        Stage::Transport,
    )
    .await?;
    let failed_state = state.clone();
    let failed_user = auth.user_id.to_string();
    Ok(upgrade
        .max_message_size(4096)
        .max_frame_size(4096)
        .on_failed_upgrade(move |_| {
            crate::services::shutdown::process().spawn(async move {
                let _ = crate::services::voice::diagnostics::finish::<()>(
                    &failed_state.db,
                    &failed_user,
                    Err(AppError::VoiceProviderUnavailable),
                    Stage::Transport,
                )
                .await;
            });
        })
        .on_upgrade(state.shutdown.clone().upgrade_callback(move |socket| {
            Box::pin(async move {
                let (input, output) = if call.protocol
                    == Some(crate::models::downstream_service::VoiceProtocol::XaiRealtime)
                {
                    let (tx, rx) = tokio::sync::mpsc::channel(64);
                    let (out, stream) = tokio::sync::mpsc::channel(64);
                    crate::services::shutdown::process().spawn(Box::pin(
                        crate::services::voice::grok_runtime::serve(
                            state.clone(),
                            call.clone(),
                            socket_id.clone(),
                            rx,
                            out,
                        ),
                    ));
                    (Some(tx), Some(stream))
                } else {
                    (None, None)
                };
                let _ = serve(
                    &state,
                    call.clone(),
                    socket,
                    &authority,
                    &socket_id,
                    input,
                    output,
                )
                .await;
                let _ =
                    crate::services::voice::session::release_stream(&state.db, &call, &socket_id)
                        .await;
            })
        })))
}

async fn serve(
    state: &AppState,
    mut call: VoiceSession,
    mut socket: WebSocket,
    authority: &Authority,
    socket_id: &str,
    input: Option<tokio::sync::mpsc::Sender<crate::services::voice::grok::ClientInput>>,
    mut output: Option<tokio::sync::mpsc::Receiver<crate::services::voice::grok::Output>>,
) -> AppResult<()> {
    use crate::services::voice::grok::{ClientInput, Output};
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut frame_window = tokio::time::Instant::now();
    let mut frames = 0;
    let mut startup_reported = false;
    let result = async { loop {
        tokio::select! {
            () = state.shutdown.interrupted() => return Ok(()),
            frame=socket.next()=>{
                if frame_window.elapsed()>=std::time::Duration::from_secs(1) {frame_window=tokio::time::Instant::now();frames=0;}
                frames+=1;if frames>if input.is_some() {80} else {20} {return Err(AppError::RateLimited);}
                let text = match frame {
                    Some(Ok(Message::Binary(bytes))) if input.is_some() && call.state == crate::models::assistant_voice_session::SessionState::Active => {
                        if bytes.is_empty() || bytes.len()>1920 || bytes.len()%2!=0 {return Err(AppError::ValidationError("Invalid voice audio frame".into()));}
                        send_to_relay(input.as_ref().expect("checked relay"), ClientInput::Pcm(bytes.to_vec()))?;
                        continue;
                    }
                    Some(Ok(Message::Binary(_))) if input.is_some() && call.end_requested => continue,
                    Some(Ok(Message::Text(text)))=>text,
                    _=>return Ok(()),
                };
                let event:ClientEvent=serde_json::from_str(&text).map_err(|_|AppError::ValidationError("Invalid voice control frame".into()))?;
                match event {
                    ClientEvent::PttBegin | ClientEvent::PttCommit => {
                        let tx=input.as_ref().ok_or_else(||AppError::ValidationError("Unexpected voice media control".into()))?;
                        send_to_relay(tx, if matches!(event,ClientEvent::PttBegin) {ClientInput::Begin} else {ClientInput::Commit})?;
                    }
                    ClientEvent::Heartbeat{generation,playback_ms,playback_audible,revision}=> {
                        crate::services::voice::session::heartbeat(&state.db,&call,generation,playback_ms,playback_audible,revision).await?;
                        if let Some(tx)=&input {send_to_relay(tx,ClientInput::Playback{ms:playback_ms,audible:playback_audible})?;}
                    }
                }
            },
            audio=async {match &mut output {Some(rx)=>rx.recv().await,None=>std::future::pending().await}}=>{
                let Some(audio)=audio else {
                    output=None;
                    tick.reset_immediately();
                    continue;
                };
                let result=tokio::time::timeout(std::time::Duration::from_secs(2),async {
                    match audio {
                        Output::Ready => {
                            // Wake the authenticated snapshot path as soon as setup commits.
                            tick.reset_immediately();
                            Ok(())
                        },
                        Output::StartFailed(error) => {
                            startup_reported = true; // Grok startup boundary already audited it.
                            socket.send(Message::Text(json!({"type":"start_failed","error":error}).to_string().into())).await
                        },
                        Output::Audio{bytes,end_ms}=>{
                            socket.send(Message::Text(json!({"type":"audio","generation":call.generation,"end_ms":end_ms}).to_string().into())).await?;
                            socket.send(Message::Binary(bytes.into())).await
                        }
                        Output::Flush=>socket.send(Message::Text(json!({"type":"audio_flush","generation":call.generation}).to_string().into())).await,
                    }
                }).await;
                result.map_err(|_|AppError::ClientDisconnected)?.map_err(|_|AppError::ClientDisconnected)?;
            },
            _=tick.tick()=>{
                crate::services::voice::session::refresh_stream(&state.db,&call,socket_id).await?;
                match authority {
                    Authority::Human(human_session) => {
                        if state.db.collection::<mongodb::bson::Document>(crate::models::session::COLLECTION_NAME)
                            .find_one(doc! {"_id":human_session,"user_id":&call.user_id,"revoked":false,"expires_at":{"$gt":mongodb::bson::DateTime::now()}})
                            .await?.is_none() { return Err(AppError::Unauthorized("Voice session expired".into())); }
                    }
                    Authority::Key => {
                        if let Err(error) = Box::pin(crate::services::voice::client_key::revalidate(&state.db,&call)).await {
                            if crate::services::voice::client_key::permanent_authority_failure(&error) {
                                crate::services::voice::client_key::end(&state.db,&call).await?;
                            }
                            return Err(error);
                        }
                    }
                }
                crate::services::assistant_voice::require_enabled(&state.db,&call.user_id).await.map_err(|e|crate::errors::voice_start::Stage::Flag.error(e))?;
                call=crate::services::voice::session::get(&state.db,&call.user_id,&call.conversation_id,&call.id).await?;
                let captions=crate::services::voice::transcript::snapshot_captions(&state.db,&call).await?;
                let tasks:Vec<VoiceRequest>=state.db.collection(REQUESTS).find(doc!{"user_id":&call.user_id,
                    "conversation_id":&call.conversation_id,"session_id":&call.id}).sort(doc!{"message_seq":-1}).limit(64).await?.try_collect().await?;
                let source_ids:Vec<_>=tasks.iter().map(|r|r.message_id.clone()).collect();
                let sources:Vec<AssistantMessage>=state.db.collection(MESSAGES).find(doc!{"_id":{"$in":&source_ids},"user_id":&call.user_id}).await?.try_collect().await?;
                let source_titles:std::collections::HashMap<_,_>=sources.into_iter().map(|m|(m.id,m.text.chars().take(120).collect::<String>())).collect();
                let notices:Vec<crate::services::voice::announcements::Announcement>=state.db.collection(crate::services::voice::announcements::COLLECTION)
                    .find(doc!{"session_id":&call.id,"user_id":&call.user_id}).sort(doc!{"created_at":-1}).limit(8).await?.try_collect().await?;
                let notice_states:Vec<_>=notices.iter().map(|n|json!({"request_id":n.request_id,
                    "state":if n.state=="queued" && n.not_after.timestamp_millis()<chrono::Utc::now().timestamp_millis(){"expired"}else{n.state.as_str()}})).collect();
                let value=json!({"type":"snapshot","session":super::SessionResponse::from(call.clone()),"announcements":notice_states,
                    "captions":captions.into_iter().map(|m|json!({"id":m.id,"speaker":m.role,"text":m.text,
                        "start_ms":m.voice.as_ref().map(|v|v.start_ms),"end_ms":m.voice.as_ref().map(|v|v.end_ms),
                        "fragments":fragments_response(m.voice.as_ref()),
                        "sealed":m.voice.as_ref().is_some_and(|v|v.sealed),"complete":m.voice.as_ref().is_some_and(|v|v.complete)})).collect::<Vec<_>>(),
                    "tasks":tasks.into_iter().rev().map(|r|json!({"id":r.id,"state":r.state,"outcome":crate::services::assistant_voice::request_outcome(&r),"turn_id":r.turn_id,
                        "progress":r.progress.as_ref().map(|p|json!({"stage":p.stage,"detail":p.detail,"last_completed_step":p.last_completed_step,"completed_steps":p.completed_steps,"updated_at":p.updated_at})),
                        "pending_acknowledgement_ids":r.pending_acknowledgement_ids,
                        "title":source_titles.get(&r.message_id),"result_message_id":r.result_message_id})).collect::<Vec<_>>()});
                tokio::time::timeout(std::time::Duration::from_secs(2),socket.send(Message::Text(value.to_string().into())))
                    .await.map_err(|_|AppError::ClientDisconnected)?.map_err(|_|AppError::ClientDisconnected)?;
                startup_reported |= call.state == crate::models::assistant_voice_session::SessionState::Active;
                if !call.live_slot || (input.is_some() && output.is_none()) {return Ok(());}
            }
        }
    }}.await;
    if !startup_reported && let Err(error) = result {
        let error = crate::services::voice::diagnostics::finish::<()>(
            &state.db,
            &call.user_id,
            Err(error),
            crate::errors::voice_start::Stage::Transport,
        )
        .await
        .unwrap_err();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            socket.send(Message::Text(
                json!({"type":"start_failed", "error":error.response_body()})
                    .to_string()
                    .into(),
            )),
        )
        .await;
        return Err(error);
    }
    result
}
