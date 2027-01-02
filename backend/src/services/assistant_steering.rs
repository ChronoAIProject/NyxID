//! Durable, owner/turn-bound receipts for guidance to a running NyxAgent response.
use super::{api_key_mutation_service as transactions, assistant_nyxagent as engine};
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::{
            AssistantConversation, COLLECTION_NAME as CONVERSATIONS, RunningResponse, TurnOrigin,
        },
        assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES, Steering},
    },
};
use chrono::Utc;
use mongodb::{
    Database,
    bson::{self, doc},
};
use uuid::Uuid;

pub const MAX_CHARS: usize = 32_000;

pub(crate) enum OwnerControl<'a> {
    Capabilities,
    Guidance(&'a Steering),
}

tokio::task_local! {
    static CONTROL: (String, &'static str, String);
}

impl OwnerControl<'_> {
    pub(crate) async fn send<F: Future>(self, owner: &str, request: F) -> F::Output {
        let (method, resource) = match self {
            Self::Capabilities => ("GET", "/v1/capabilities".to_owned()),
            Self::Guidance(receipt) => (
                "POST",
                format!("/v1/conversations/{}/steer", receipt.session_id),
            ),
        };
        CONTROL
            .scope((owner.to_owned(), method, resource), request)
            .await
    }
}

pub(crate) fn personal_control(
    actor: &str,
    operation: &super::operation_descriptor::OperationDescriptor,
) -> bool {
    CONTROL
        .try_with(|(owner, method, path)| {
            owner == actor
                && operation.protocol == super::operation_descriptor::Protocol::Http
                && operation.method.as_deref() == Some(*method)
                && operation.resource.as_deref() == Some(path.as_str())
        })
        .unwrap_or(false)
}

pub fn unavailable(row: &AssistantConversation, turn_id: &str) -> Option<&'static str> {
    unavailable_for(row, turn_id, false)
}

/// A private channel is eligible only for an internal requester delivery.
/// The reservation also verifies the saved transport binding and generation.
pub(crate) fn unavailable_for(
    row: &AssistantConversation,
    turn_id: &str,
    requester: bool,
) -> Option<&'static str> {
    if row.guest_turn
        || row.group_id.is_some()
        || row.voice_parent_conversation_id.is_some()
        || (!requester && row.channel.is_some())
    {
        return Some("steer_unsupported");
    }
    let Some(turn) = engine::live_turn(row, Utc::now()).filter(|t| t.turn_id == turn_id) else {
        return Some("no_active_turn");
    };
    if turn.stop_requested {
        return Some("stop_pending");
    }
    if turn.heartbeat_at.is_some_and(|at| {
        at <= Utc::now() - chrono::Duration::seconds(engine::ACTIVE_TURN_HEARTBEAT_STALE_SECS)
    }) {
        return Some("no_active_turn");
    }
    if (!requester && turn.origin == TurnOrigin::Channel) || turn.voice_request_id.is_some() {
        return Some("steer_unsupported");
    }
    match &turn.running_response {
        None => return Some("starting"),
        Some(response) if response.credential_api_key_id != row.credential_api_key_id => {
            return Some("steer_unavailable");
        }
        Some(_) => {}
    }
    None
}

/// Called before each request and immediately at response.created. The turn ID
/// and Stop flag fence late stream frames and continuation gaps on all replicas.
pub(crate) async fn set_running_response_owned(
    db: &Database,
    row: &AssistantConversation,
    response: Option<&RunningResponse>,
    window_key: Option<&str>,
) -> AppResult<bool> {
    if !super::execution_permission_dispatch::proposals::retained_turn(row) {
        return set_running_response(db, row, response).await;
    }
    let context = (db, row, response, window_key);
    super::transaction_service::run_db_only(db, &context, |session, (db, row, response, key)| {
        Box::pin(async move {
            super::assistant_turn_restart::fence_recovery_in_session(db, session, row, *key)
                .await?;
            let mut filter = super::assistant_nyxagent::WorkerFence::matching(
                row,
                doc! {"active_turn.stop_requested": false},
            )?;
            match key {
                Some(key) => {
                    filter.insert("active_turn.restart_admission.window.key", *key);
                }
                None => {
                    filter.insert("active_turn.restart_admission.window", bson::Bson::Null);
                }
            }
            if let Some(response) = response {
                filter.insert("credential_api_key_id", &response.credential_api_key_id);
                if key.is_some() {
                    filter.insert(
                        "active_turn.restart_admission.window.terminal",
                        doc! {"$ne": true},
                    );
                }
            }
            let encoded = bson::to_bson(response).map_err(|_| AppError::AssistantTurnRequired)?;
            let changed = db
                .collection::<AssistantConversation>(CONVERSATIONS)
                .update_one(
                    filter,
                    doc! {"$set": {"active_turn.running_response": encoded}},
                )
                .session(session)
                .await?
                .matched_count
                == 1;
            if !changed {
                return Err(AppError::AssistantTurnRequired);
            }
            Ok(true)
        })
    })
    .await
}

pub async fn set_running_response(
    db: &Database,
    row: &AssistantConversation,
    response: Option<&RunningResponse>,
) -> AppResult<bool> {
    let guild = super::guild::requires_authority(row);
    if guild {
        Box::pin(super::guild::worker::check_turn(db, row)).await?;
    }
    let mut filter = super::assistant_nyxagent::WorkerFence::capture(row)?.filter();
    filter.insert("active_turn.stop_requested", false);
    if let Some(response) = response {
        filter.insert("credential_api_key_id", &response.credential_api_key_id);
    }
    let updated=db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .update_one(
            filter,
            doc! {"$set": {"active_turn.running_response": bson::to_bson(&response).map_err(|_| AppError::Internal("Failed to encode running response".into()))?}},
        )
        .await?
        .matched_count
        == 1;
    if updated && super::guild::execution_thread(row) && response.is_some() {
        super::guild::worker::response_started(db, row).await?;
    }
    Ok(updated)
}

pub enum Admission {
    Dispatch(AssistantMessage),
    Replay(AssistantMessage),
    Refused(&'static str),
}

pub(crate) enum WorkspaceInput {
    Worker(crate::models::guild_turn::Input),
    Return(super::guild::requester::Admission),
}

impl WorkspaceInput {
    pub(crate) fn input(&self) -> &crate::models::guild_turn::Input {
        match self {
            Self::Worker(input) => input,
            Self::Return(admission) => &admission.input,
        }
    }

    pub(crate) fn requester(&self) -> bool {
        matches!(self, Self::Return(a) if a.input.creator.is_some())
    }
}

/// The write before dispatch is also an at-most-once barrier. If this process
/// dies after reserving, retries report uncertainty instead of sending again.
/// This is stricter than upstream's turn-local idempotency and survives restarts.
#[cfg(test)]
pub(crate) async fn reserve(
    db: &Database,
    owner: &str,
    id: &str,
    turn_id: &str,
    client_id: &str,
    text: &str,
) -> AppResult<Admission> {
    reserve_with_desktop(db, owner, id, turn_id, client_id, text, None).await
}

#[cfg(test)]
pub(crate) async fn reserve_with_desktop(
    db: &Database,
    owner: &str,
    id: &str,
    turn_id: &str,
    client_id: &str,
    text: &str,
    desktop: Option<super::machine_desktop_service::handoff::Continuation>,
) -> AppResult<Admission> {
    reserve_input(db, owner, id, turn_id, client_id, text, desktop, None).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn reserve_input(
    db: &Database,
    owner: &str,
    id: &str,
    turn_id: &str,
    client_id: &str,
    text: &str,
    desktop: Option<super::machine_desktop_service::handoff::Continuation>,
    guild: Option<(WorkspaceInput, usize)>,
) -> AppResult<Admission> {
    // The handler sends the original input upstream. Persist only the plain
    // notice for a workspace return, including on an uncertain dispatch.
    let text = match &guild {
        Some((WorkspaceInput::Return(a), _)) => a.notice.text.as_str(),
        _ => text,
    };
    let db = db.clone();
    let (owner, id, turn_id, client_id, text) = (
        owner.to_owned(),
        id.to_owned(),
        turn_id.to_owned(),
        client_id.to_owned(),
        text.to_owned(),
    );
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let operation: AppResult<_> = Box::pin(async {
            let messages = db.collection::<AssistantMessage>(MESSAGES);
            if let Some(saved) = messages.find_one(doc! {"user_id": &owner, "conversation_id": &id, "steering.client_request_id": &client_id}).session(&mut *session).await? {
                return Ok(if saved.text == text && saved.turn_id == turn_id {
                    Admission::Replay(saved)
                } else { Admission::Refused("idempotency_conflict") });
            }
            let conversations = db.collection::<AssistantConversation>(CONVERSATIONS);
            let Some(mut row) = conversations.find_one(doc! {"_id": &id, "user_id": &owner}).session(&mut *session).await? else {
                return Ok(Admission::Refused("not_found"));
            };
            let requester=guild.as_ref().is_some_and(|(source,_)|source.requester());
            if let Some(reason) = unavailable_for(&row, &turn_id,requester) { return Ok(Admission::Refused(reason)); }
            if let Some((source,limit))=&guild {
                let input = source.input();
                if desktop.is_some(){return Err(AppError::AssistantTurnRequired)}
                let turn=row.active_turn.as_ref().ok_or(AppError::AssistantTurnRequired)?;
                if turn.events.iter().filter(|e|e.guild_input.is_some()).count()>=(*limit).min(super::guild::MAX_LIVE_INPUTS) {
                    return Ok(Admission::Refused("steer_limit"))
                }
                if let WorkspaceInput::Return(a) = source {
                    Box::pin(super::guild::requester::steering(&db,session,&mut row,input,a.epoch)).await?;
                }else{
                    if input.creator.is_some() || row.guild_run_id.as_deref()!=Some(&input.source_id){return Err(AppError::AssistantTurnRequired)}
                    super::guild::worker::check_turn(&db,&row).await?;
                }
                let turn=row.active_turn.as_mut().ok_or(AppError::AssistantTurnRequired)?;
                let mut event=super::assistant_team_service::event("message",String::new(),None);
                event.guild_input=Some(Box::new(input.clone()));
                turn.events.push(event);
            } else if super::guild::requires_authority(&row) && !super::guild::execution_thread(&row){
                return Err(AppError::AssistantTurnActive)
            } else if super::guild::requires_authority(&row) {
                return Err(AppError::AssistantTurnRequired)
            }
            if let Some(desktop) = &desktop {
                if super::machine_desktop_service::handoff::source_turn(&row, &desktop.desktop).as_deref() != Some(turn_id.as_str()) {
                    return Err(AppError::AssistantTurnRequired);
                }
                desktop.claim_watch(&db, session).await?;
            }
            let response = row.active_turn.as_ref().unwrap().running_response.as_ref().unwrap();
            let now = Utc::now();
            let message = AssistantMessage {
            supplemental_result_claims: Vec::new(),
            automation_work: None,
                execution_task: None,
                delegated_images: Default::default(),
                media_event_ids: Vec::new(),
                media_queue_notice_id: None,
        media_pending: None,
                media_bound: None,
                platform_delivery_recovery_queued: false,
                platform_reply: None,
                platform_origin: None,
                retry_claimed_by: None,
                activity_count: None,
                author: guild.is_none().then_some(crate::models::assistant_message::MessageAuthor::Owner),
                report_to: None,
                continuation_of: None,
                specialist_id: None,
                steering: Some(Box::new(Steering {
                    finalized: false,
                    client_request_id: client_id.clone(), response_id: response.response_id.clone(), session_id: response.session_id.clone(),
                    outcome: "may_not_have_applied".into(), code: Some("steer_unavailable".into()), http_status: 503,
                })),
                voice: None, execution_pending: false, id: Uuid::new_v4().to_string(),
                conversation_id: id.clone(), user_id: owner.clone(), seq: row.message_count + 1,
                turn_id: turn_id.clone(), role: if guild.is_some(){"event"}else{"user"}.into(), text: text.clone(), status: "completed".into(),
                error_code: None, created_at: now, activities: vec![], activity_total: 0, attachments: vec![], origin: row.active_turn.as_ref().map(|turn| turn.origin), via: None,
                    retry_of: None,
                        upstream_error_code: None,
                        turn_metadata: match &guild {
                            Some((WorkspaceInput::Return(a),_))=>a.notice.metadata(),
                            _=>None,
                        },
                        error_detail: None,
            };
            row.message_count += 1;
            row.updated_at = now;
            conversations.replace_one(doc! {"_id": &id, "user_id": &owner}, &row).session(&mut *session).await?;
            let grants = engine::turn_meta_grants(row.active_turn.as_ref().ok_or(AppError::AssistantTurnRequired)?);
            if grants.is_empty() {
                messages.insert_one(&message).session(&mut *session).await?;
            } else {
                for grant in &grants {
                    super::channel_meta_service::scopes::fence_reference(&db, session, grant, true).await?;
                }
                let mut stored = bson::to_document(&message).map_err(|_| AppError::Internal("Steering receipt unavailable".into()))?;
                stored.insert("meta_grants", bson::to_bson(&grants).map_err(|_| AppError::Internal("Steering receipt unavailable".into()))?);
                db.collection::<bson::Document>(MESSAGES).insert_one(stored).session(&mut *session).await?;
            }
            Ok(Admission::Dispatch(message))
        }).await;
        transactions::transaction_result(operation)
    }).await.map_err(transactions::map_transaction_error)
}

/// A concurrent retry waits for the first request's durable outcome. It never
/// performs a second upstream call, even after the response/turn has changed.
pub async fn replay(db: &Database, mut message: AssistantMessage) -> AppResult<AssistantMessage> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(16);
    while !message
        .steering
        .as_ref()
        .is_some_and(|receipt| receipt.finalized)
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let Some(current) = db
            .collection::<AssistantMessage>(MESSAGES)
            .find_one(doc! {"_id": &message.id, "user_id": &message.user_id})
            .await?
        else {
            break;
        };
        message = current;
    }
    Ok(message)
}

pub(crate) async fn requester_before_dispatch(
    db: &Database,
    message: &AssistantMessage,
) -> AppResult<AssistantConversation> {
    let current = engine::get(db, &message.user_id, &message.conversation_id).await;
    if let Err(error) = &current {
        // No steering request could have left. Release this return for
        // synthesis even if the turn settled immediately after reservation.
        let (code, status) = match error {
            AppError::NotFound(_) => ("no_active_turn", 409),
            _ => ("steer_unavailable", 503),
        };
        settle(db, message, "refused", Some(code), status).await?;
    }
    current
}

pub async fn settle(
    db: &Database,
    message: &AssistantMessage,
    outcome: &str,
    code: Option<&str>,
    status: u16,
) -> AppResult<()> {
    db.collection::<AssistantMessage>(MESSAGES).update_one(
        doc! {"_id": &message.id, "user_id": &message.user_id, "conversation_id": &message.conversation_id},
        doc! {"$set": {"steering.finalized": true, "steering.outcome": outcome, "steering.code": code, "steering.http_status": i32::from(status)}},
    ).await?;
    // Assistant live notifications watch conversation metadata. Wake other
    // tabs even when the response ended before this acknowledgement arrived.
    db.collection::<AssistantConversation>(CONVERSATIONS)
        .update_one(
            doc! {"_id": &message.conversation_id, "user_id": &message.user_id},
            doc! {"$set": {"updated_at": bson::DateTime::from_chrono(Utc::now())}},
        )
        .await?;
    Ok(())
}
