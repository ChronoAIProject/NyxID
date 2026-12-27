use super::*;
use crate::models::assistant_conversation::{
    InstructionBinding, ReattachWindow, RestartAdmission, RunningResponse, SubscriberCheckpoint,
    WindowRefusal,
};
#[path = "assistant_reattach_window_record.rs"]
pub(crate) mod record;

#[derive(serde::Serialize, serde::Deserialize)]
struct Input {
    body: Value,
    prefix: String,
    binding: InstructionBinding,
    #[serde(default)]
    follow_up: Option<FollowUp>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct FollowUp {
    continuations: super::super::assistant_continuation::Continuations,
    images: images::ToolImages,
    base_text: Option<String>,
    notes: String,
    notes_with_memory: String,
    #[serde(default)]
    user_image_ids: Vec<String>,
    #[serde(default)]
    pdf: Option<crate::services::assistant_upload_service::pdf_vision::Delivery>,
}

impl FollowUp {
    pub(super) fn capture(
        continuations: &super::super::assistant_continuation::Continuations,
        images: &images::ToolImages,
        context: &super::super::assistant_instruction_context::Prepared,
        listing: &str,
        user_image_ids: Vec<String>,
        pdf: crate::services::assistant_upload_service::pdf_vision::Delivery,
    ) -> Self {
        Self {
            continuations: continuations.clone(),
            images: images.clone(),
            base_text: images.fallback.as_ref().map(|result| result.text.clone()),
            notes: context.input_with_memory(listing, "", false),
            notes_with_memory: context.input_with_memory(listing, "", true),
            user_image_ids,
            pdf: Some(pdf),
        }
    }
}

fn continuation_notes(notes: &str, pdf_notice: &str, binding: &InstructionBinding) -> String {
    let close = binding.marker.as_ref().map_or_else(
        || "[/UNTRUSTED_LEGACY_CONTEXT]".to_owned(),
        |marker| format!("[/NYXID_CONTEXT:{marker}]"),
    );
    let mut notes = notes.to_owned();
    // Legacy checkpoints used a static line claiming their initial PDF parts
    // would accompany all requests. Their replay body stays byte-for-byte
    // intact, but any new continuation must not repeat that line.
    if let Some(start) = notes.find("\nPDF page coverage (text_pages are available")
        && let Some(end) = notes[start + 1..].find('\n')
    {
        notes.replace_range(start..start + 1 + end, "");
    }
    if !pdf_notice.is_empty() {
        if let Some(index) = notes.rfind(&close) {
            notes.insert_str(index, &format!("{pdf_notice}\n"));
        } else {
            notes = super::super::assistant_instruction_context::wrap_turn_notes(
                binding, pdf_notice, "",
            );
        }
    }
    notes
}

impl Input {
    async fn open(
        state: &AppState,
        row: &AssistantConversation,
        window: &ReattachWindow,
    ) -> Result<Self, TurnError> {
        let turn = row.active_turn.as_ref().ok_or_else(unknown)?;
        if !super::super::assistant_stream_checkpoint::window_matches_snapshot(row, turn)
            || !super::super::execution_permission_dispatch::proposals::window_identity(
                row,
                turn,
                &window.key,
            )
            .is_ok_and(|expected| expected == window.retained_authority)
        {
            return Err(unknown());
        }
        let bytes = record::Identity::of(row, &window.key)
            .open(&state.encryption_keys, window)
            .await
            .map_err(|_| unknown())?;
        serde_json::from_slice(&bytes).map_err(|_| unknown())
    }

    fn redact(&self, text: &str, credential: &AssistantCredential) -> String {
        let text = text.replace(credential.raw_key.as_str(), "[redacted]");
        match self.binding.marker.as_deref() {
            Some(marker) => text.replace(marker, "[redacted context marker]"),
            None => text,
        }
    }

    fn full_text(&self, safe: &str) -> Result<String, TurnError> {
        if self.prefix.len().saturating_add(safe.len()) > engine::MAX_OUTPUT_BYTES {
            return Err(TurnError::internal("output_too_large", "stream"));
        }
        Ok(format!("{}{safe}", self.prefix))
    }
}

fn window_guard_error(row: &AssistantConversation, error: AppError) -> TurnError {
    if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
        retained_guard_error(error, "reattach")
    } else {
        unknown()
    }
}

fn unknown() -> TurnError {
    TurnError::internal("outcome_unknown", "reattach")
}

fn before_admission(
    value: &Value,
    window: &ReattachWindow,
    row: &AssistantConversation,
    active: &crate::models::assistant_conversation::ActiveTurn,
    version: i32,
) -> bool {
    let now = Utc::now();
    super::super::assistant_stream_checkpoint::window_matches_snapshot(row, active)
        && active.reply.as_ref().is_none_or(|reply| {
            super::super::assistant_stream_checkpoint::matches_snapshot(row, active, reply)
        })
        && !window.accepted
        && !window.terminal
        && active.running_response.is_none()
        && !active
            .reply
            .as_ref()
            .and_then(|reply| reply.upstream.as_ref())
            .is_some_and(|cursor| cursor.window_key == window.key)
        && !(version == 1
            && (active.capacity_accepted_at.is_some()
                || active.activity_total > 0
                || active
                    .reply
                    .as_ref()
                    .is_some_and(|reply| !reply.text.is_empty())))
        && now >= active.started_at
        && window
            .absence_retry_before
            .is_some_and(|cutoff| now < cutoff)
        && [
            "response",
            "response_id",
            "conversation_id",
            "last_sequence_number",
        ]
        .iter()
        .all(|field| value.get(*field).is_some_and(Value::is_null))
}

async fn validate_request(
    state: &AppState,
    row: &AssistantConversation,
    key: &str,
) -> Result<AssistantConversation, TurnError> {
    tokio::time::timeout(
        Duration::from_secs(3),
        super::super::assistant_turn_restart::validate_replay(&state.db, row, Some(key)),
    )
    .await
    .map_err(|_| {
        window_guard_error(
            row,
            AppError::Internal("Retained authority validation timed out".into()),
        )
    })?
    .map_err(|error| window_guard_error(row, error))
}

async fn confirm(
    state: &AppState,
    row: &AssistantConversation,
    key: &str,
) -> Result<(), TurnError> {
    if tokio::time::timeout(
        Duration::from_secs(3),
        super::super::assistant_turn_restart::confirm_window(&state.db, row, key),
    )
    .await
    .map_err(|_| {
        window_guard_error(
            row,
            AppError::Internal("Retained confirmation timed out".into()),
        )
    })?
    .map_err(|error| window_guard_error(row, error))?
    {
        Ok(())
    } else if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
        Err(window_guard_error(row, AppError::AssistantTurnRequired))
    } else {
        Err(TurnError::new("cancelled"))
    }
}

fn lookup_preparation_error(row: &AssistantConversation, error: AppError) -> TurnError {
    if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
        retained_guard_error(error, "lookup_preparation")
    } else {
        // No lookup was dispatched. Ordinary recovery retains its existing
        // bounded retry; this local failure cannot itself order cancellation.
        unknown()
    }
}

#[allow(clippy::too_many_arguments)]
async fn lookup_envelope(
    state: &AppState,
    egress: &dyn contract::NyxAgentEgress,
    authority: &contract::NyxAgentExecutionContext,
    row: &AssistantConversation,
    credential: &AssistantCredential,
    key: &str,
    destination: Option<contract::NyxAgentDestination>,
    policy: Option<BillingRoutePolicy>,
) -> Result<Value, TurnError> {
    let (dispatched, mut dispatch) = tokio::sync::watch::channel(false);
    let lookup = super::LOOKUP_DISPATCH.scope(dispatched, async {
        let response = request(
            state,
            egress,
            authority,
            credential,
            "GET",
            "v1/responses/lookup",
            None,
            Some(key),
            destination,
            policy,
        )
        .await?;
        if !response.status().is_success() {
            return Err(AppError::Internal(
                "Subscriber lookup was not successful".into(),
            ));
        }
        envelope(response)
            .await
            .map_err(|_| AppError::Internal("Subscriber lookup was unreadable".into()))
    });
    #[cfg(test)]
    let lookup = super::LOOKUP_OWNER.scope(row.clone(), lookup);
    tokio::pin!(lookup);
    // Do not conflate local authorization/catalog IO with a dispatched lookup.
    // In particular a local timeout cannot authorize cleanup cancellation.
    let value = tokio::select! {
        result = &mut lookup => result.map_err(|error| {
            if *dispatch.borrow() { unknown() } else { lookup_preparation_error(row,error) }
        })?,
        phase = tokio::time::timeout(Duration::from_secs(3), dispatch.changed()) => {
            if !matches!(phase, Ok(Ok(()))) || !*dispatch.borrow() {
                return Err(lookup_preparation_error(row,AppError::Internal("Subscriber preparation timed out".into())));
            }
            tokio::time::timeout(Duration::from_secs(3), &mut lookup).await
                .map_err(|_| unknown())?.map_err(|_| unknown())?
        }
    };
    Ok(value)
}

pub(super) async fn resolve_budget_window(
    state: &AppState,
    egress: &dyn contract::NyxAgentEgress,
    authority: &contract::NyxAgentExecutionContext,
    row: &AssistantConversation,
    credential: &AssistantCredential,
    policy: Option<BillingRoutePolicy>,
    key: &str,
) -> Result<(), TurnError> {
    let filter = engine::WorkerFence::matching(
        row,
        doc! {
            "active_turn.stop_requested":false, "active_turn.restart_admission.window.key":key,
            "active_turn.restart_admission.credential_ended":{"$ne":true},
        },
    )
    .map_err(|_| unknown())?;
    let retained = super::super::execution_permission_dispatch::proposals::retained_turn(row);
    let current = if retained {
        validate_request(state, row, key).await?
    } else {
        tokio::time::timeout(Duration::from_secs(3), async {
            state
                .db
                .collection::<AssistantConversation>(
                    crate::models::assistant_conversation::COLLECTION_NAME,
                )
                .find_one(filter)
                .await
        })
        .await
        .map_err(|_| unknown())?
        .map_err(|_| unknown())?
        .ok_or_else(unknown)?
    };
    #[cfg(test)]
    super::super::execution_permission_dispatch::proposals::resume_boundary(
        &state.db,
        row,
        "before_budget_lookup",
    )
    .await;
    let current = if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
        validate_request(state, row, key).await?
    } else {
        current
    };
    let active = current.active_turn.as_ref().ok_or_else(unknown)?;
    let admission = active.restart_admission.as_ref().ok_or_else(unknown)?;
    let window = admission.window.as_ref().ok_or_else(unknown)?;
    let deployment = admission.reattach.as_ref().ok_or_else(unknown)?;
    if window.terminal {
        return Ok(());
    }
    let value = lookup_envelope(
        state,
        egress,
        authority,
        row,
        credential,
        key,
        Some(contract::NyxAgentDestination(
            deployment.destination_hash.clone(),
        )),
        policy,
    )
    .await?;
    let absent = value["status"] == "not_found"
        && before_admission(&value, window, &current, active, admission.version);
    let failed_budget = value["status"] == "failed"
        && identity(&value, credential)
            .and_then(|binding| terminal_snapshot(&value, &binding).ok())
            .and_then(|result| result.error)
            .is_some_and(|error| matches!(error.code, "tool_budget_exhausted" | "turn_timeout"));
    if !absent && !failed_budget {
        return Err(unknown());
    }
    #[cfg(test)]
    super::super::execution_permission_dispatch::proposals::resume_boundary(
        &state.db,
        row,
        "before_budget_confirmation",
    )
    .await;
    // Confirm against the original authority, never the refreshed snapshot.
    confirm(state, row, key).await
}

pub(super) async fn save_refusal(
    state: &AppState,
    row: &AssistantConversation,
    key: &str,
    error: &TurnError,
    delay: Option<Duration>,
    capacity_deadline: DateTime<Utc>,
    channel_capacity_retry: bool,
) -> Result<WindowRefusal, TurnError> {
    let refusal = WindowRefusal {
        status: error.http_status.ok_or_else(unknown)?,
        code: error
            .upstream_code
            .as_deref()
            .unwrap_or(error.code)
            .to_owned(),
        retry_at: delay
            .map(|delay| chrono::Duration::from_std(delay).map(|delay| Utc::now() + delay))
            .transpose()
            .map_err(|_| unknown())?,
    };
    let filter = engine::WorkerFence::matching(row, doc! {
        "active_turn.stop_requested":false,"active_turn.restart_admission.credential_ended":{"$ne":true},
        "active_turn.restart_admission.window.key":key,"active_turn.restart_admission.window.accepted":{"$ne":true},
        "active_turn.restart_admission.window.terminal":{"$ne":true},
    }).map_err(|_| unknown())?;
    let encoded = mongodb::bson::to_bson(&refusal).map_err(|_| unknown())?;
    let mut fields = doc! {"active_turn.restart_admission.window.refusal":encoded,"active_turn.restart_admission.window.capacity_deadline":mongodb::bson::DateTime::from_chrono(capacity_deadline)};
    if channel_capacity_retry {
        fields.insert(
            "active_turn.restart_admission.window.channel_capacity_retry",
            true,
        );
    }
    let changed = if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
        let context = (&state.db, row, key, &filter, &fields);
        super::super::transaction_service::run_db_only(
            &state.db,
            &context,
            |session, (db, row, key, filter, fields)| {
                Box::pin(async move {
                    super::super::assistant_turn_restart::fence_recovery_in_session(
                        db,
                        session,
                        row,
                        Some(key),
                    )
                    .await?;
                    Ok(db
                        .collection::<mongodb::bson::Document>(
                            crate::models::assistant_conversation::COLLECTION_NAME,
                        )
                        .update_one((*filter).clone(), doc! {"$set": (*fields).clone()})
                        .session(session)
                        .await?)
                })
            },
        )
        .await
        .map_err(|error| window_guard_error(row, error))?
    } else {
        state
            .db
            .collection::<mongodb::bson::Document>(
                crate::models::assistant_conversation::COLLECTION_NAME,
            )
            .update_one(filter, doc! {"$set":fields})
            .write_concern(mongodb::options::WriteConcern::majority())
            .await
            .map_err(|_| unknown())?
    };
    if changed.matched_count != 1 {
        return Err(window_guard_error(row, AppError::AssistantTurnRequired));
    }
    #[cfg(test)]
    if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
        super::super::execution_permission_dispatch::proposals::resume_boundary(
            &state.db,
            row,
            "after_saved_model_refusal",
        )
        .await;
    }
    Ok(refusal)
}

fn require_request(row: &AssistantConversation, target: &InflightWindow) -> Result<(), TurnError> {
    let active = row.active_turn.as_ref().ok_or_else(unknown)?;
    let window = active
        .restart_admission
        .as_ref()
        .and_then(|source| source.window.as_ref());
    let retained = super::super::execution_permission_dispatch::proposals::retained_turn(row);
    let cursor = active
        .reply
        .as_ref()
        .and_then(|reply| reply.upstream.as_ref())
        .filter(|cursor| retained || cursor.window_key == target.key);
    if window.is_none_or(|window| window.key != target.key)
        || cursor.is_some_and(|cursor| cursor.window_key != target.key)
        || target.response.as_ref().is_some_and(|response| {
            active
                .running_response
                .as_deref()
                .is_some_and(|current| current != response)
                || cursor.is_some_and(|cursor| cursor.response_id != response.response_id)
        })
    {
        return Err(window_guard_error(row, AppError::AssistantTurnRequired));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn reconnect(
    state: &AppState,
    egress: &dyn contract::NyxAgentEgress,
    authority: &contract::NyxAgentExecutionContext,
    row: &AssistantConversation,
    credential: &AssistantCredential,
    policy: Option<BillingRoutePolicy>,
    events: &mut Events,
    block: &str,
    partial: &mut String,
    session_input_chars: &mut Option<u32>,
) -> Result<TurnResult, TurnError> {
    let target = events
        .inflight
        .as_ref()
        .ok_or_else(|| window_guard_error(row, AppError::AssistantTurnRequired))?
        .clone();
    let mut saved = if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
        super::super::assistant_turn_restart::validate_replay(&state.db, row, Some(&target.key))
            .await
            .map_err(|error| window_guard_error(row, error))?
    } else {
        state
            .db
            .collection::<AssistantConversation>(
                crate::models::assistant_conversation::COLLECTION_NAME,
            )
            .find_one(
                engine::WorkerFence::matching(
                    row,
                    doc! {"active_turn.stop_requested":false,
                    "active_turn.restart_admission.window.key": &target.key},
                )
                .map_err(|_| unknown())?,
            )
            .await
            .map_err(|error| window_guard_error(row, error.into()))?
            .ok_or_else(|| window_guard_error(row, AppError::AssistantTurnRequired))?
    };
    if !super::super::execution_permission_dispatch::proposals::retained_identity_matches(
        row, &saved,
    ) {
        return Err(window_guard_error(row, AppError::AssistantTurnRequired));
    }
    require_request(&saved, &target)?;
    if let Some(watch) = &events.checkpoint {
        let latest = watch.borrow().clone();
        let replace = saved.active_turn.as_ref().is_some_and(|turn| {
            latest.upstream.is_some()
                && super::super::assistant_stream_checkpoint::matches_snapshot(
                    &saved, turn, &latest,
                )
                && super::super::assistant_stream_checkpoint::reply_for_snapshot(&saved, turn)
                    .is_none_or(|reply| latest.cursor > reply.cursor)
        });
        if replace && let Some(turn) = saved.active_turn.as_mut() {
            turn.reply = Some(latest);
        }
    }
    let admission = saved
        .active_turn
        .as_ref()
        .and_then(|turn| turn.restart_admission.as_deref())
        .ok_or_else(unknown)?;
    let window = admission.window.as_ref().ok_or_else(unknown)?;
    let mut binding = None;
    let result = recover(
        state,
        egress,
        authority,
        &saved,
        credential,
        policy,
        admission,
        window,
        events,
        block,
        partial,
        &mut binding,
    )
    .await;
    *session_input_chars = binding.and_then(|b| b.session_input_chars);
    result
}

pub(super) async fn seal(
    state: &AppState,
    row: &AssistantConversation,
    key: &str,
    body: &Value,
    prefix: &str,
    binding: &InstructionBinding,
    follow_up: Option<FollowUp>,
) -> Result<record::SealedInput, TurnError> {
    let bytes = zeroize::Zeroizing::new(
        serde_json::to_vec(&Input {
            body: body.clone(),
            prefix: prefix.into(),
            binding: binding.clone(),
            follow_up,
        })
        .map_err(|_| unknown())?,
    );
    record::Identity::of(row, key)
        .seal(&state.encryption_keys, &bytes)
        .await
        .map_err(|_| unknown())
}

fn restarted_window(
    row: &AssistantConversation,
    key: &str,
    input: record::SealedInput,
) -> Result<mongodb::bson::Document, TurnError> {
    let mut set = doc! {
        "active_turn.restart_admission.window.key": key,
        "active_turn.restart_admission.window.terminal": false,
        "active_turn.restart_admission.window.accepted": false,
        "active_turn.running_response": null,
    };
    let mut unset = doc! {
        "active_turn.reply.upstream": "",
        "active_turn.restart_admission.window.next_continuation": "",
    };
    let turn = row.active_turn.as_ref().ok_or_else(unknown)?;
    set.insert(
        "active_turn.restart_admission.window.retained_authority",
        mongodb::bson::to_bson(
            &super::super::execution_permission_dispatch::proposals::window_identity(
                row, turn, key,
            )
            .map_err(|error| window_guard_error(row, error))?,
        )
        .map_err(|_| unknown())?,
    );
    set.insert(record::INPUT, input.ciphertext);
    if let Some(version) = input.version {
        set.insert(record::VERSION, i32::from(version));
    } else {
        unset.insert(record::VERSION, "");
    }
    Ok(doc! {"$set":set,"$unset":unset})
}

pub(super) fn checkpoint(
    key: &str,
    id: &str,
    sequence: u64,
    window_text: &str,
    output: &engine::OutputText,
    unredacted: &str,
) -> SubscriberCheckpoint {
    SubscriberCheckpoint {
        window_key: key.into(),
        response_id: id.into(),
        sequence,
        window_text: window_text.into(),
        part_lengths: (window_text == unredacted).then(|| output.layout()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn publish_snapshot(
    state: &AppState,
    row: &AssistantConversation,
    events: &mut Events,
    block: &str,
    partial: &mut String,
    input: &Input,
    credential: &AssistantCredential,
    output: &engine::OutputText,
    key: &str,
    id: &str,
    sequence: u64,
    force: bool,
) -> Result<(), TurnError> {
    let raw = output.text();
    let safe = input.redact(&raw, credential);
    let held = engine::secret_prefix_suffix(
        &safe,
        &[
            &credential.raw_key,
            input.binding.marker.as_deref().unwrap_or(""),
        ],
    );
    let visible = &safe[..safe.len() - held.len()];
    let full = input.full_text(visible)?;
    // Withhold a possible secret prefix. A correction can still retract text
    // already shown while the replacement's trailing bytes are withheld.
    if (!force && full == *partial) || (!held.is_empty() && full.starts_with(partial.as_str())) {
        return Ok(());
    }
    events
        .publish_text(
            state,
            row,
            "block.completed",
            json!({"block_id":block,"block":{"type":"text","block_id":block,"text":full}}),
            Some(checkpoint(key, id, sequence, visible, output, &raw)),
            Some(id),
        )
        .await?;
    *partial = full;
    Ok(())
}

fn identity(value: &Value, credential: &AssistantCredential) -> Option<RunningResponse> {
    let session = value["conversation_id"]
        .as_str()
        .filter(|id| engine::prefixed_hex(id, "conv_"))?;
    let response = value["response_id"]
        .as_str()
        .filter(|id| engine::prefixed_hex(id, &format!("resp_{}_", &session[5..])))?;
    Some(RunningResponse {
        credential_api_key_id: credential.api_key_id.clone(),
        response_id: response.into(),
        session_id: session.into(),
    })
}

fn snapshot(response: &Value, id: &str) -> Result<TurnResult, TurnError> {
    if response["id"] != id {
        return Err(unknown());
    }
    let status = response["status"].as_str().ok_or_else(unknown)?;
    if !matches!(status, "completed" | "failed" | "cancelled" | "in_progress") {
        return Err(unknown());
    }
    engine::parse_response(response, status)
}

fn terminal_snapshot(value: &Value, binding: &RunningResponse) -> Result<TurnResult, TurnError> {
    let response = &value["response"];
    let status = match value["status"].as_str() {
        Some("lost") if response["error"]["code"] == "executor_lost" => "failed",
        Some(status @ ("completed" | "failed" | "cancelled")) => status,
        _ => return Err(unknown()),
    };
    if response["status"] != status || response["conversation"]["id"] != binding.session_id {
        return Err(unknown());
    }
    snapshot(response, &binding.response_id)
}

async fn envelope(response: axum::response::Response) -> Result<Value, TurnError> {
    let bytes = axum::body::to_bytes(response.into_body(), engine::MAX_STREAM_BYTES)
        .await
        .map_err(|_| unknown())?;
    serde_json::from_slice(&bytes).map_err(|_| unknown())
}

pub(crate) struct ConfirmedCancellation {
    pub terminal: Option<TurnResult>,
}

pub(crate) async fn cancel_background(
    state: &AppState,
    egress: &dyn contract::NyxAgentEgress,
    row: &AssistantConversation,
    credential: &AssistantCredential,
    policy: Option<BillingRoutePolicy>,
    target: &InflightWindow,
) -> Option<ConfirmedCancellation> {
    let original = row;
    let current =
        super::super::assistant_turn_restart::validate_cancel(&state.db, original, &target.key)
            .await
            .ok()?;
    let row = &current;
    let turn = row.active_turn.as_ref()?;
    if !turn.stop_requested
        && !super::super::assistant_stream_checkpoint::window_matches_snapshot(row, turn)
    {
        return None;
    }
    let admission = turn.restart_admission.as_deref()?;
    let window = admission.window.as_ref()?;
    if window.terminal {
        return Some(ConfirmedCancellation { terminal: None });
    }
    let deployment = admission.reattach.as_ref()?;
    if admission.credential_id != credential.api_key_id {
        return None;
    }
    let authority = owner_context(row).ok()?;
    let id = target
        .response
        .as_ref()
        .filter(|binding| {
            binding.credential_api_key_id == credential.api_key_id
                && engine::prefixed_hex(&binding.session_id, "conv_")
                && engine::prefixed_hex(
                    &binding.response_id,
                    &format!("resp_{}_", &binding.session_id[5..]),
                )
        })
        .map(|binding| binding.response_id.as_str());
    // A stopped workspace window retains its admission key even after
    // settlement clears the running response.
    let path = id
        .filter(|_| {
            turn.platform_origin.is_none()
                && turn.guild.as_ref().is_none_or(|g| g.owner_kind.is_person())
        })
        .map_or_else(
            || "v1/responses/cancel".into(),
            |id| format!("v1/responses/{id}/cancel"),
        );
    let mut outcome = "cancel_unconfirmed";
    let mut ordered = false;
    let mut stopped_binding = None;
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        let mut polling = false;
        loop {
            let operation = if polling {
                ("GET", "v1/responses/lookup")
            } else {
                ("POST", path.as_str())
            };
            if super::super::assistant_turn_restart::validate_cancel(
                &state.db,
                original,
                &target.key,
            )
            .await
            .is_err()
            {
                return None;
            }
            if let Ok(response) = request(
                state,
                egress,
                &authority,
                credential,
                operation.0,
                operation.1,
                None,
                Some(&window.key),
                Some(contract::NyxAgentDestination(
                    deployment.destination_hash.clone(),
                )),
                policy,
            )
            .await
                && response.status().is_success()
                && let Ok(value) = envelope(response).await
            {
                match value["status"].as_str() {
                    Some("cancelling") => {
                        polling = true;
                        ordered = true;
                    }
                    Some("cancelled")
                        if id.is_none()
                            && before_admission(&value, window, row, turn, admission.version) =>
                    {
                        outcome = "cancelled";
                        stopped_binding = Some((
                            row.nyxagent_session_id.clone(),
                            row.nyxagent_last_response_id.clone(),
                            row.nyxagent_instruction_binding.clone(),
                        ));
                        return None;
                    }
                    Some("cancelled" | "completed" | "failed" | "lost") => {
                        let binding = identity(&value, credential)?;
                        if id.is_some_and(|id| id != binding.response_id) {
                            return None;
                        }
                        let mut result = terminal_snapshot(&value, &binding).ok()?;
                        if executor_lost(&result) {
                            return None;
                        }
                        outcome = if value["status"] == "cancelled" {
                            "cancelled"
                        } else {
                            "terminal"
                        };
                        let input = Input::open(state, row, window).await.ok()?;
                        result.text = input
                            .full_text(&input.redact(&result.text, credential))
                            .ok()?;
                        if value["status"] == "completed" && result.error.is_none() {
                            let mut prepared = input.binding;
                            prepared.session_id.clone_from(&binding.session_id);
                            stopped_binding = Some((
                                Some(binding.session_id),
                                Some(binding.response_id),
                                Some(prepared),
                            ));
                        }
                        return Some(result);
                    }
                    _ => polling = false,
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .ok()
    .flatten();
    if outcome != "cancel_unconfirmed" {
        super::super::assistant_turn_restart::validate_cancel(&state.db, original, &target.key)
            .await
            .ok()?;
    }
    if !turn.stop_requested && outcome != "cancel_unconfirmed" {
        confirm(state, original, &target.key).await.ok()?;
    }
    if turn.stop_requested && outcome != "cancel_unconfirmed" {
        let mut filter = doc! {
            "_id": &row.id, "user_id": &row.user_id, "active_turn": mongodb::bson::Bson::Null,
            "credential_api_key_id": &admission.credential_id,
            "stopped_window.turn_id": &turn.turn_id,
            "stopped_window.window_key": &window.key,
            "stopped_window.credential_id": &admission.credential_id,
        };
        let mut update = doc! {"$unset": {"stopped_window": ""}};
        if let Some((Some(session), response, prepared)) = stopped_binding {
            filter.insert("context_reset_reason", "stopped");
            filter.insert("nyxagent_session_id", mongodb::bson::Bson::Null);
            filter.insert("model", &row.model);
            let prepared = mongodb::bson::to_bson(&prepared).ok()?;
            update.insert("$set", doc! {
                "nyxagent_session_id":session, "nyxagent_last_response_id": response,
                "nyxagent_instruction_binding":prepared, "context_reset_at":row.context_reset_at.map(mongodb::bson::DateTime::from_chrono),
                "context_reset_reason": &row.context_reset_reason,
            });
        }
        if state
            .db
            .collection::<mongodb::bson::Document>(
                crate::models::assistant_conversation::COLLECTION_NAME,
            )
            .update_one(filter, update)
            .write_concern(mongodb::options::WriteConcern::majority())
            .await
            .is_err()
        {
            tracing::warn!(conversation_id = %row.id, turn_id = %turn.turn_id, "Stopped window confirmation could not be saved");
        }
    }
    crate::services::audit_service::log_async(
        state.db.clone(),
        Some(row.user_id.clone()),
        "assistant_background_cancel".into(),
        Some(
            json!({"conversation_id":row.id,"turn_id":turn.turn_id,"response_id":id,"outcome":outcome,"cancel_ordered":ordered}),
        ),
        None,
        None,
        None,
        None,
    );
    (outcome != "cancel_unconfirmed").then_some(ConfirmedCancellation { terminal: result })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn recover(
    state: &AppState,
    egress: &dyn contract::NyxAgentEgress,
    authority: &contract::NyxAgentExecutionContext,
    row: &AssistantConversation,
    credential: &AssistantCredential,
    policy: Option<BillingRoutePolicy>,
    admission: &RestartAdmission,
    window: &ReattachWindow,
    events: &mut Events,
    block: &str,
    partial: &mut String,
    recovered_binding: &mut Option<InstructionBinding>,
) -> Result<TurnResult, TurnError> {
    let active = row.active_turn.as_ref().ok_or_else(unknown)?;
    let target = events.inflight.clone().unwrap_or_else(|| InflightWindow {
        key: window.key.clone(),
        response: active.running_response.as_deref().cloned(),
    });
    if target.key != window.key {
        return Err(window_guard_error(row, AppError::AssistantTurnRequired));
    }
    require_request(row, &target)?;
    events.inflight = Some(target);
    if !super::super::assistant_stream_checkpoint::window_matches_snapshot(row, active)
        || active.reply.is_some()
            && super::super::assistant_stream_checkpoint::reply_for_snapshot(row, active).is_none()
    {
        // Invalid cursor/text is uncertainty, never proof that a request did
        // not start. Do not silently turn it into a fresh POST opportunity.
        return Err(unknown());
    }
    let mut saved = row.clone();
    let mut window = window.clone();
    let mut post_first = false;
    loop {
        let input = Input::open(state, &saved, &window).await?;
        *recovered_binding = Some(input.binding.clone());
        let mut image_unsupported = false;
        let recovered = recover_window(
            state,
            egress,
            authority,
            &saved,
            credential,
            policy,
            admission,
            &window,
            events,
            block,
            partial,
            &input,
            post_first,
            &mut image_unsupported,
        )
        .await;
        let result = match recovered {
            Ok(recovered) => {
                let current = super::super::assistant_turn_restart::validate_replay(
                    &state.db,
                    &saved,
                    Some(&recovered.key),
                )
                .await
                .map_err(|error| window_guard_error(row, error))?;
                window = current
                    .active_turn
                    .as_ref()
                    .and_then(|turn| turn.restart_admission.as_ref())
                    .and_then(|source| source.window.clone())
                    .ok_or_else(unknown)?;
                Ok(recovered.result)
            }
            Err(error) => Err(error),
        };
        if outcome_failure(&result)
            .is_some_and(|error| error.disposition != engine::TurnFailureDisposition::Ordinary)
        {
            return result;
        }
        let Some(mut plan) = input.follow_up else {
            return result;
        };
        // Only metadata from the persisted request window can confirm or
        // reject page input. In-flight windows written by older workers did
        // not persist page sources.
        let completed = result.as_ref().is_ok_and(|result| result.error.is_none());
        if let Some(pdf) = &mut plan.pdf {
            images::settle_pdf_request(
                state,
                &saved,
                pdf,
                image_unsupported.then_some("image_input_unsupported"),
                completed,
            )
            .await?;
        }
        if image_unsupported {
            for id in plan.user_image_ids.iter().filter(|id| {
                crate::services::assistant_upload_service::pdf_vision::includes_image(
                    &input.body,
                    id,
                )
            }) {
                let _ = images::record_upload_outcome(
                    state,
                    &saved,
                    id,
                    "unavailable",
                    Some("image_input_unsupported"),
                )
                .await;
            }
            plan.images.unsupported(state, &saved).await;
            events.emit("turn.notice",json!({"code":"image_input_unavailable","message":crate::services::assistant_upload_service::MODEL_IMAGE_FALLBACK}));
        }
        plan.user_image_ids.clear();
        let failed = match &result {
            Err(error) => Some(error),
            Ok(result) => result.error.as_ref(),
        };
        if let Some(error) = failed
            && let Some(base) = &plan.base_text
            && allows_fallback(error)
        {
            plan.images.failed(state, &saved).await;
            clear_session(state, &saved, "image_input_unavailable")
                .await
                .map_err(|_| unknown())?;
            *recovered_binding = None;
            *partial = base.clone();
            return Ok(TurnResult {
                text: base.clone(),
                session_id: None,
                response_id: None,
                error: None,
            });
        }
        let mut result = result?;
        let Some(session_id) = result.session_id.as_deref() else {
            return Ok(result);
        };
        let turn = saved.active_turn.as_ref().ok_or_else(unknown)?;
        let (key, text) = if let Some(error) = &result.error {
            if !matches!(error.code, "tool_budget_exhausted" | "turn_timeout")
                || plan.base_text.is_some()
            {
                return Ok(result);
            }
            if let Some(next) = &window.next_continuation {
                plan.continuations = next.clone();
            } else {
                let suffix = result
                    .text
                    .strip_prefix(input.prefix.as_str())
                    .unwrap_or(&result.text);
                match continue_turn(
                    state,
                    &saved,
                    events,
                    &mut plan.continuations,
                    Some(session_id),
                    Some(window.key.as_str()),
                    error,
                    suffix,
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => return Ok(result),
                    Err(error) => {
                        result.error = Some(error);
                        return Ok(result);
                    }
                }
            }
            (
                format!("{}:continuation:{}", turn.turn_id, plan.continuations.count),
                super::super::assistant_continuation::INSTRUCTION.to_owned(),
            )
        } else {
            plan.images.sent(state, &saved).await;
            let prepared = match plan
                .images
                .prepare(
                    state,
                    egress,
                    authority,
                    &saved,
                    credential,
                    policy,
                    Some(window.key.as_str()),
                )
                .await
            {
                Ok(prepared) => prepared,
                Err(error) if error.disposition != engine::TurnFailureDisposition::Ordinary => {
                    return Err(error);
                }
                Err(_) => false,
            };
            if !prepared {
                return Ok(result);
            }
            images::renew(state, &saved, session_id, events, plan.images.rounds).await?;
            plan.images.attempted(state, &saved).await;
            plan.base_text = Some(result.text.clone());
            (
                format!("{}:images:{}", turn.turn_id, plan.images.rounds),
                format!("Continue answering the user.\n\n{}", plan.images.note),
            )
        };
        let notes = if plan.continuations.count == 0 {
            &plan.notes_with_memory
        } else {
            &plan.notes
        };
        let text = text.replace(credential.raw_key.as_str(), "[redacted]");
        let text = input.binding.marker.as_ref().map_or_else(
            || text.clone(),
            |marker| text.replace(marker, "[redacted context marker]"),
        );
        let pdf_notice = plan
            .pdf
            .as_ref()
            .map_or_else(String::new, |pdf| pdf.notice());
        let notes = continuation_notes(notes, &pdf_notice, &input.binding);
        let text = format!("{notes}{text}");
        let mut body = input.body;
        body["conversation"] = json!(session_id);
        body["input"] = if plan.images.parts.is_empty() {
            json!(text)
        } else {
            let mut parts = vec![json!({"type":"input_text","text":text})];
            parts.extend(plan.images.parts.iter().cloned());
            json!([{"role":"user","content":parts}])
        };
        let prefix = if result.text.is_empty() {
            String::new()
        } else {
            format!("{}\n\n", result.text)
        };
        let now = Utc::now();
        let run_cap = (turn.trigger_run_id.is_some() && !turn.trigger_continuation).then(|| {
            now + chrono::Duration::from_std(
                super::super::assistant_engine_policy::AUTOMATION_CAPACITY_CAP,
            )
            .expect("bounded capacity cap")
        });
        let deadline = now
            + chrono::Duration::from_std(engine::capacity_budget(now, run_cap, now))
                .map_err(|_| unknown())?;
        let mut next_binding = input.binding;
        next_binding.session_input_chars =
            super::super::assistant_instruction_context::session_input_chars(
                next_binding.session_input_chars,
                &body,
            );
        let sealed = seal(
            state,
            &saved,
            &key,
            &body,
            &prefix,
            &next_binding,
            Some(plan),
        )
        .await?;
        super::super::assistant_turn_observability::attempt(
            &state.db,
            &saved,
            &key,
            deadline,
            Some(sealed),
            None,
            Some(window.key.as_str()),
        )
        .await
        .map_err(|error| window_guard_error(row, error))?;
        events.inflight = Some(InflightWindow {
            key: key.clone(),
            response: None,
        });
        let filter = engine::WorkerFence::matching(
            &saved,
            doc! {
                "active_turn.stop_requested": false,
                "active_turn.restart_admission.window.key": &key,
            },
        )
        .map_err(|_| unknown())?;
        saved = if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
            // Keep the originally admitted decisions across every successor
            // request; a worker-only reload cannot replace that authority.
            super::super::assistant_turn_restart::validate_replay(&state.db, row, Some(&key))
                .await
                .map_err(|error| window_guard_error(row, error))?
        } else {
            state
                .db
                .collection::<AssistantConversation>(
                    crate::models::assistant_conversation::COLLECTION_NAME,
                )
                .find_one(filter)
                .await
                .map_err(|_| unknown())?
                .ok_or_else(unknown)?
        };
        window = saved
            .active_turn
            .as_ref()
            .and_then(|turn| turn.restart_admission.as_ref()?.window.as_ref())
            .cloned()
            .ok_or_else(unknown)?;
        post_first = true;
    }
}

#[cfg(test)]
pub(super) async fn replace_window_for_test(
    state: &AppState,
    row: &AssistantConversation,
) -> Result<String, TurnError> {
    let current = state
        .db
        .collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME)
        .find_one(
            engine::WorkerFence::capture(row)
                .map_err(|_| unknown())?
                .filter(),
        )
        .await
        .map_err(|_| unknown())?
        .ok_or_else(unknown)?;
    let window = current
        .active_turn
        .as_ref()
        .and_then(|turn| turn.restart_admission.as_ref())
        .and_then(|source| source.window.as_ref())
        .ok_or_else(unknown)?;
    let input = Input::open(state, &current, window).await?;
    let next = Uuid::new_v4().to_string();
    let sealed = seal(
        state,
        &current,
        &next,
        &input.body,
        &input.prefix,
        &input.binding,
        input.follow_up,
    )
    .await?;
    let filter = engine::WorkerFence::matching(
        row,
        doc! {"active_turn.restart_admission.window.key": &window.key},
    )
    .map_err(|_| unknown())?;
    let changed = super::super::assistant_turn_restart::update_window(
        &state.db,
        row,
        &window.key,
        &filter,
        &restarted_window(&current, &next, sealed)?,
    )
    .await
    .map_err(|error| window_guard_error(row, error))?;
    if !changed {
        return Err(TurnError::permission_refusal("reattach"));
    }
    Ok(next)
}

#[cfg(test)]
pub(super) async fn image_base_for_test(
    state: &AppState,
    row: &AssistantConversation,
) -> Result<Option<String>, TurnError> {
    let window = row
        .active_turn
        .as_ref()
        .and_then(|turn| turn.restart_admission.as_ref())
        .and_then(|source| source.window.as_ref())
        .ok_or_else(unknown)?;
    Ok(Input::open(state, row, window)
        .await?
        .follow_up
        .and_then(|plan| plan.base_text))
}

struct RecoveredWindow {
    result: TurnResult,
    key: String,
}

#[allow(clippy::too_many_arguments)]
async fn recover_window(
    state: &AppState,
    egress: &dyn contract::NyxAgentEgress,
    authority: &contract::NyxAgentExecutionContext,
    row: &AssistantConversation,
    credential: &AssistantCredential,
    policy: Option<BillingRoutePolicy>,
    admission: &RestartAdmission,
    window: &ReattachWindow,
    events: &mut Events,
    block: &str,
    partial: &mut String,
    input: &Input,
    post_first: bool,
    image_unsupported: &mut bool,
) -> Result<RecoveredWindow, TurnError> {
    let active = row.active_turn.as_ref().ok_or_else(unknown)?;
    let deployment = admission.reattach.as_ref().ok_or_else(unknown)?;
    if row.credential_api_key_id != admission.credential_id
        || credential.api_key_id != admission.credential_id
    {
        return Err(unknown());
    }
    let mut key = window.key.clone();
    let target = events
        .inflight
        .as_ref()
        .filter(|target| target.key == key)
        .ok_or_else(|| window_guard_error(row, AppError::AssistantTurnRequired))?
        .clone();
    require_request(row, &target)?;
    let mut accepted = window.accepted;
    let redact = |text: &str| input.redact(text, credential);
    let prior = super::super::assistant_stream_checkpoint::reply_for_snapshot(row, active);
    *partial = prior
        .filter(|reply| reply.text.starts_with(&input.prefix))
        .map_or_else(|| input.prefix.clone(), |reply| reply.text.clone());
    let cursor = prior
        .and_then(|reply| reply.upstream.as_ref())
        .filter(|cursor| cursor.window_key == key);
    // Replay through a legacy or redacted cursor to recover its item boundaries
    // before publishing any more text to the existing block.
    let restored = cursor.and_then(engine::OutputText::restore);
    let publish_from = cursor.map_or(0, |cursor| cursor.sequence);
    let mut sequence = cursor
        .filter(|_| restored.is_some())
        .map(|cursor| cursor.sequence);
    let mut output = restored.unwrap_or_default();
    let mut expected = target
        .response
        .as_ref()
        .map(|response| response.response_id.clone())
        .or_else(|| cursor.map(|cursor| cursor.response_id.clone()))
        .or_else(|| {
            active
                .running_response
                .as_ref()
                .map(|running| running.response_id.clone())
        });
    let deadline = tokio::time::Instant::now() + turn_remaining(row);
    let destination = || {
        Some(contract::NyxAgentDestination(
            deployment.destination_hash.clone(),
        ))
    };
    let mut retry = false;
    let mut fresh_post = post_first;
    let mut recovery = engine::Recovery::default();
    let mut refusal = window.refusal.clone();
    let mut capacity_deadline = window.capacity_deadline;
    let mut channel_capacity_retry = window.channel_capacity_retry;
    let mut first_channel_refusal =
        active.engine_attempts == 1 && !accepted && refusal.is_none() && !channel_capacity_retry;
    let channel_guard = || {
        super::super::assistant_turn_observability::channel_retry_guard(
            row,
            input.body["conversation"].as_str(),
        )
    };
    let mut bound = None;
    loop {
        if retry {
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
        retry = true;
        let mut capacity_retry = false;
        if tokio::time::Instant::now() >= deadline {
            return Err(unknown());
        }
        let retrying_refusal = refusal
            .as_ref()
            .is_some_and(|saved| saved.retry_at.is_some());
        if let Some(saved) = refusal.take() {
            *image_unsupported = saved.code == "image_input_unsupported";
            let mut error = post_refusal(saved.status, &saved.code, None);
            if let Some(at) = saved.retry_at {
                state
                    .jobs
                    .capacity
                    .for_turn(active.origin)
                    .backoff(
                        saved.status == 503 && saved.code == "capacity_exceeded",
                        tokio::time::sleep(
                            (at.min(capacity_deadline) - Utc::now())
                                .to_std()
                                .unwrap_or_default(),
                        ),
                    )
                    .await;
                if Utc::now() >= capacity_deadline {
                    error.capacity_exhausted = true;
                    return Err(error);
                }
                let mut filter = engine::WorkerFence::matching(row, doc! {"active_turn.stop_requested":false,
                    "active_turn.restart_admission.credential_ended":{"$ne":true},"active_turn.restart_admission.window.key":&key,
                    "active_turn.restart_admission.window.refusal.retry_at":mongodb::bson::DateTime::from_chrono(at)})
                    .map_err(|_| unknown())?;
                if channel_capacity_retry {
                    filter.extend(channel_guard());
                }
                filter.insert(
                    "active_turn.restart_admission.window.accepted",
                    doc! {"$ne": true},
                );
                filter.insert(
                    "active_turn.restart_admission.window.terminal",
                    doc! {"$ne": true},
                );
                #[cfg(test)]
                super::super::execution_permission_dispatch::proposals::resume_boundary(
                    &state.db,
                    row,
                    "before_recovery_refusal_retry",
                )
                .await;
                let changed = super::super::assistant_turn_restart::update_window(&state.db, row, &key, &filter,
                    &doc! {"$unset":{"active_turn.restart_admission.window.refusal":""},"$inc":{"active_turn.engine_attempts":1}})
                    .await.map_err(|error| window_guard_error(row, error))?;
                if !changed {
                    return Err(unknown());
                }
                fresh_post = true;
                capacity_retry = saved.status == 503 && saved.code == "capacity_exceeded";
            } else if matches!(error.code, "turn_timeout" | "tool_budget_exhausted") {
                let session_id = input.body["conversation"].as_str().map(str::to_owned);
                if session_id.is_some()
                    && input.follow_up.as_ref().is_some_and(|plan| {
                        plan.base_text.is_none()
                            && plan.continuations.count < plan.continuations.maximum
                    })
                {
                    resolve_budget_window(state, egress, authority, row, credential, policy, &key)
                        .await?;
                }
                return Ok(RecoveredWindow {
                    result: TurnResult {
                        text: partial.clone(),
                        session_id,
                        response_id: None,
                        error: Some(error),
                    },
                    key,
                });
            } else {
                return Err(error);
            }
        }
        let posted = fresh_post;
        let mut reader = if fresh_post {
            fresh_post = false;
            let source_expiry = if let Some(
                crate::models::assistant_conversation::ChatRestartSource::PrivateChannel {
                    event_id,
                    ..
                },
            ) = admission.chat_source.as_deref()
            {
                Some(
                    egress
                        .channel_retry_expiry(row, event_id)
                        .await
                        .map_err(|_| TurnError::internal("assistant_unavailable", "prepare"))?,
                )
            } else {
                None
            };
            if Utc::now()
                >= source_expiry.map_or(capacity_deadline, |expiry| capacity_deadline.min(expiry))
            {
                let mut error = TurnError::internal("capacity_exceeded", "capacity");
                error.capacity_exhausted = retrying_refusal;
                return Err(error);
            }
            let bounds = stream_bounds();
            if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
                super::super::assistant_turn_restart::validate_replay(&state.db, row, Some(&key))
                    .await
                    .map_err(|error| window_guard_error(row, error))?;
            }
            let mut first_byte = super::super::assistant_start_retry::FirstByteDeadline::new(
                bounds.first_byte,
                bounds.no_progress,
            );
            let post = request(
                state,
                egress,
                authority,
                credential,
                "POST",
                "v1/responses",
                Some(input.body.clone()),
                Some(&key),
                destination(),
                policy,
            );
            let response = first_byte
                .wait(&state.db, row, CAPACITY_RETRY.scope(capacity_retry, post))
                .await?
                .ok();
            if let Some(rejected) = response.as_ref().filter(|response| {
                !response.status().is_success() && response.status().as_u16() != 410
            }) {
                let status = rejected.status().as_u16();
                let headers = rejected.headers();
                let retry_after = headers
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(engine::retry_after);
                let request_id = headers
                    .get("x-request-id")
                    .and_then(|value| value.to_str().ok())
                    .and_then(sanitize_upstream_request_id);
                let bytes = tokio::time::timeout(
                    crate::services::assistant_engine_policy::ADMISSION_ERROR_BODY_TIMEOUT,
                    axum::body::to_bytes(
                        response.expect("refusal").into_body(),
                        crate::services::assistant_engine_policy::ADMISSION_ERROR_BODY_MAX_BYTES,
                    ),
                )
                .await
                .map_err(|_| TurnError::internal("first_byte_timeout", "first_byte"))?
                .map_err(|_| TurnError::internal("invalid_stream", "upstream_response"))?;
                let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let code = Box::pin(response_refusal_code(
                    state,
                    row,
                    input.body["reasoning"]["effort"].as_str(),
                    status,
                    &value,
                ))
                .await;
                if let Some(expiry) = source_expiry {
                    if first_channel_refusal && status == 503 && code == "capacity_exceeded" {
                        let started = active
                            .engine_request_started_at
                            .unwrap_or(active.started_at);
                        capacity_deadline = started
                            + chrono::Duration::from_std(
                                crate::services::assistant_engine_policy::CHANNEL_CAPACITY_BUDGET,
                            )
                            .expect("bounded channel budget");
                        channel_capacity_retry = true;
                    }
                    capacity_deadline = capacity_deadline.min(expiry);
                    first_channel_refusal = false;
                }
                let error = post_refusal(status, code, request_id);
                let delay = engine::admission_refusal(status, code).then(|| {
                    recovery.retries = recovery.retries.saturating_add(1);
                    engine::capacity_delay(recovery.retries, retry_after, rand::random())
                });
                refusal = Some(
                    save_refusal(
                        state,
                        row,
                        &key,
                        &error,
                        delay,
                        capacity_deadline,
                        channel_capacity_retry,
                    )
                    .await?,
                );
                retry = false;
                continue;
            }
            if response
                .as_ref()
                .is_some_and(|response| response.status().is_success())
            {
                #[cfg(test)]
                super::super::execution_permission_dispatch::proposals::resume_boundary(
                    &state.db,
                    row,
                    "before_retained_acceptance",
                )
                .await;
                super::super::assistant_turn_observability::accepted(&state.db, row, Some(&key))
                    .await
                    .map_err(|error| window_guard_error(row, error))?;
                accepted = true;
            }
            response
        } else {
            None
        };
        if reader.is_none() {
            if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
                super::super::assistant_turn_restart::validate_replay(&state.db, row, Some(&key))
                    .await
                    .map_err(|error| window_guard_error(row, error))?;
            }
            let value = match lookup_envelope(
                state,
                egress,
                authority,
                row,
                credential,
                &key,
                destination(),
                policy,
            )
            .await
            {
                Ok(value) => value,
                Err(error) if error.disposition != engine::TurnFailureDisposition::Ordinary => {
                    return Err(error);
                }
                Err(_) => continue,
            };
            let status = value["status"].as_str().unwrap_or("");
            let binding = identity(&value, credential);
            if expected.as_ref().is_some_and(|expected| {
                binding
                    .as_ref()
                    .is_none_or(|binding| &binding.response_id != expected)
            }) {
                return Err(unknown());
            }
            let absent = !accepted
                && status == "not_found"
                && before_admission(&value, window, row, active, admission.version);
            let not_started = status == "failed"
                && sequence.is_none()
                && cursor.is_none()
                && binding.as_ref().is_some_and(|binding| {
                    value["response"]["id"] == binding.response_id
                        && value["response"]["status"] == "failed"
                        && value["response"]["error"]["code"] == "not_started"
                        && value["response"]["error"]["tool_dispatch"] == "none"
                });
            if absent || not_started {
                let now = Utc::now();
                if window.terminal
                    || (absent && (cursor.is_some() || expected.is_some()))
                    || now >= capacity_deadline
                    || (absent
                        && window
                            .absence_retry_before
                            .is_none_or(|cutoff| now >= cutoff || now < active.started_at))
                {
                    return Err(unknown());
                }
                let next = Uuid::new_v4().to_string();
                let saved = seal(
                    state,
                    row,
                    &next,
                    &input.body,
                    &input.prefix,
                    &input.binding,
                    input.follow_up.clone(),
                )
                .await?;
                let mut filter = engine::WorkerFence::matching(row, doc! {"active_turn.stop_requested":false,"credential_api_key_id":&admission.credential_id,"active_turn.restart_admission.credential_ended":{"$ne":true},"active_turn.restart_admission.window.key":&key}).map_err(|_| unknown())?;
                if channel_capacity_retry {
                    filter.extend(channel_guard());
                }
                if absent {
                    filter.insert(
                        "active_turn.restart_admission.window.absence_retry_before",
                        doc! {"$gt":mongodb::bson::DateTime::now()},
                    );
                }
                if absent {
                    filter.insert(
                        "active_turn.restart_admission.window.accepted",
                        doc! {"$ne": true},
                    );
                    filter.insert("active_turn.running_response", mongodb::bson::Bson::Null);
                } else {
                    // Authenticated not_started/dispatch=none can prove an
                    // acknowledged response never dispatched. Bind that exact
                    // response and the absence of any accepted output cursor.
                    let binding = binding.as_ref().ok_or_else(unknown)?;
                    filter.insert("active_turn.restart_admission.window.accepted", accepted);
                    filter.insert("active_turn.reply.upstream", mongodb::bson::Bson::Null);
                    filter.insert("$and", vec![doc! {"$or": [
                        {"active_turn.running_response": mongodb::bson::Bson::Null},
                        {"active_turn.running_response.response_id": &binding.response_id,
                        "active_turn.running_response.session_id": &binding.session_id,
                        "active_turn.running_response.credential_api_key_id": &binding.credential_api_key_id},
                    ]}]);
                }
                filter.insert(
                    "active_turn.restart_admission.window.terminal",
                    doc! {"$ne": true},
                );
                #[cfg(test)]
                super::super::execution_permission_dispatch::proposals::resume_boundary(
                    &state.db,
                    row,
                    "before_recovery_window_rotation",
                )
                .await;
                let changed = super::super::assistant_turn_restart::update_window(
                    &state.db,
                    row,
                    &key,
                    &filter,
                    &restarted_window(row, &next, saved)?,
                )
                .await
                .map_err(|error| window_guard_error(row, error))?;
                if !changed {
                    return Err(unknown());
                }
                key = next;
                events.inflight = Some(InflightWindow {
                    key: key.clone(),
                    response: None,
                });
                accepted = false;
                expected = None;
                sequence = None;
                output = engine::OutputText::default();
                bound = None;
                fresh_post = true;
                continue;
            }
            if status == "cancelled"
                && binding.is_none()
                && !accepted
                && before_admission(&value, window, row, active, admission.version)
            {
                confirm(state, row, &key).await?;
                return Err(TurnError::new("cancelled"));
            }
            let Some(binding) = binding else {
                return Err(unknown());
            };
            expected = Some(binding.response_id.clone());
            match status {
                "running" => {}
                "completed" | "failed" | "cancelled" | "lost" => {
                    let mut result = terminal_snapshot(&value, &binding)?;
                    *image_unsupported = engine::unsupported_images(&value["response"])
                        || value["response"]["error"]["code"] == "image_input_unsupported";
                    result.text = input.full_text(&redact(&result.text))?;
                    if status == "lost" {
                        result.error = Some(TurnError::new("executor_lost"));
                        if partial.starts_with(&result.text)
                            && !value["response"]["output"].as_array().is_some_and(|items| {
                                items.iter().any(engine::empty_incomplete_message)
                            })
                        {
                            result.text = partial.clone();
                        }
                    }
                    if !executor_lost(&result) {
                        confirm(state, row, &key).await?;
                    }
                    return Ok(RecoveredWindow { result, key });
                }
                _ => return Err(unknown()),
            }
            if bound.as_ref() != Some(&binding.response_id) {
                if let Some(target) = events.inflight.as_mut() {
                    target.response = Some(binding.clone());
                }
                if !crate::services::assistant_steering::set_running_response_owned(
                    &state.db,
                    row,
                    Some(&binding),
                    Some(&key),
                )
                .await
                .map_err(|error| window_guard_error(row, error))?
                {
                    return Err(TurnError::permission_refusal("reattach"));
                }
                bound = Some(binding.response_id.clone());
            }
            let path = format!(
                "v1/responses/{}/events{}",
                binding.response_id,
                sequence
                    .map(|seq| format!("?after={seq}"))
                    .unwrap_or_default()
            );
            if super::super::execution_permission_dispatch::proposals::retained_turn(row) {
                super::super::assistant_turn_restart::validate_replay(&state.db, row, Some(&key))
                    .await
                    .map_err(|error| window_guard_error(row, error))?;
            }
            reader = request(
                state,
                egress,
                authority,
                credential,
                "GET",
                &path,
                None,
                Some(&key),
                destination(),
                policy,
            )
            .await
            .ok();
        }
        let Some(response) = reader else { continue };
        let mut gap = None;
        if response.status().as_u16() == 410 {
            gap = envelope(response).await.ok();
        } else if response.status().as_u16() == 200 {
            let mut body = response.into_body().into_data_stream();
            let mut decoder = ResponseStream::default();
            decoder.replay = true;
            decoder.sequence = sequence;
            decoder.output.clone_from(&output);
            let bounds = stream_bounds();
            let mut last_progress = tokio::time::Instant::now();
            let mut received = false;
            loop {
                let timeout = if received {
                    stream_timeout(bounds, Duration::ZERO, last_progress.elapsed())
                } else {
                    bounds.first_byte
                };
                let Ok(Some(Ok(bytes))) = tokio::time::timeout(timeout, body.next()).await else {
                    break;
                };
                received = true;
                let before = decoder.data_events;
                if decoder.push(&bytes).is_err() {
                    break;
                }
                if decoder.data_events != before {
                    last_progress = tokio::time::Instant::now();
                }
                if let Some(created) = decoder.created.take() {
                    if expected
                        .as_ref()
                        .is_some_and(|id| id != &created.response_id)
                    {
                        return Err(unknown());
                    }
                    expected = Some(created.response_id);
                }
                if let Some(mut result) = decoder.terminal.take() {
                    *image_unsupported = decoder.image_input_unsupported
                        || result.error.as_ref().is_some_and(images::image_rejected);
                    // A cached response to this newly authorized POST may
                    // contain only its terminal frame. Replay readers must
                    // retain their previously authenticated response identity.
                    if expected
                        .as_deref()
                        .is_some_and(|id| result.response_id.as_deref() != Some(id))
                        || (expected.is_none() && !posted)
                    {
                        return Err(unknown());
                    }
                    result.text = input.full_text(&redact(&result.text))?;
                    if !executor_lost(&result) {
                        confirm(state, row, &key).await?;
                    }
                    return Ok(RecoveredWindow { result, key });
                }
                if let (Some(id), Some(seq)) = (&expected, decoder.sequence) {
                    sequence = Some(seq);
                    output.clone_from(&decoder.output);
                    if seq >= publish_from {
                        publish_snapshot(
                            state, row, events, block, partial, input, credential, &output, &key,
                            id, seq, false,
                        )
                        .await?;
                    }
                }
                if let Some(error) = decoder.reader_error.take() {
                    gap = Some(error);
                    break;
                }
            }
        }
        if let Some(gap) = gap.filter(|value| value["error"]["code"] == "events_not_retained")
            && let Some(id) = &expected
        {
            let response = &gap["response"];
            let mut result = snapshot(response, id)?;
            if response["status"] != "in_progress" {
                let safe = redact(&result.text);
                *image_unsupported = engine::unsupported_images(response);
                result.text = input.full_text(&safe)?;
                if !executor_lost(&result) {
                    confirm(state, row, &key).await?;
                }
                return Ok(RecoveredWindow { result, key });
            }
            let next = gap["snapshot_sequence_number"]
                .as_u64()
                .ok_or_else(unknown)?;
            if sequence.is_some_and(|before| before > next) {
                return Err(unknown());
            }
            output = engine::OutputText::from_snapshot(response)?;
            sequence = Some(next);
            if next >= publish_from {
                publish_snapshot(
                    state, row, events, block, partial, input, credential, &output, &key, id, next,
                    true,
                )
                .await?;
            }
        }
    }
}

#[cfg(test)]
#[path = "assistant_reattach_window_tests.rs"]
mod record_tests;
