//! Personal NyxBot proposes a fixed copy. Only an exact owner action card releases it.
use super::*;
use crate::services::{assistant_acknowledgement_service as acks, mcp_service::McpToolDefinition};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) const TOOL: &str = "nyx__archive_zoho_attachment";

pub(crate) fn available(chat: &acks::ChatAuthority) -> bool {
    chat.is_orchestrator()
        && !chat.guest
        && chat.turn_live
        && !chat.turn_stopped
        && chat.turn_id.is_some()
        && chat.channel_guest.is_none()
        && !chat.collaboration_thread
        && chat.org_agent_access.is_none()
        && chat.execution_permission.is_none()
        && !chat.invocation_controlled
        && !chat.platform_thread
}

pub(crate) fn definition() -> McpToolDefinition {
    let fields = [
        "source_connection_id",
        "account_id",
        "folder_id",
        "message_id",
        "attachment_id",
        "destination_connection_id",
        "destination_folder_token",
    ];
    let properties: serde_json::Map<String, Value> = fields
        .iter()
        .map(|key| (key.to_string(), json!({"type":"string"})))
        .collect();
    McpToolDefinition {
        name: TOOL.into(),
        description: "Archive one Zoho Mail attachment to the exact Lark Drive folder without reading its contents. Use personal service IDs from connected services. The owner reviews the file and folder in a card. After Allow, retry the identical selection with its acknowledgement_id. Returns only status and the destination file token.".into(),
        input_schema: json!({"type":"object","additionalProperties":false,"required":["selection"],"properties":{
            "selection":{"type":"object","additionalProperties":false,"properties":properties,"required":fields},
            "acknowledgement_id":{"type":"string"}
        }}),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    selection: TransferScope,
    acknowledgement_id: Option<Uuid>,
}

pub(crate) enum ResultBody {
    Card(Value),
    Receipt(Receipt),
}

pub(super) async fn require_current_turn(
    db: &Database,
    chat: &acks::ChatAuthority,
) -> AppResult<()> {
    use crate::models::assistant_conversation::{AssistantConversation, COLLECTION_NAME};

    let row = db
        .collection::<AssistantConversation>(COLLECTION_NAME)
        .find_one(doc! {"_id": &chat.conversation_id, "user_id": &chat.user_id})
        .await?
        .ok_or(AppError::AssistantTurnRequired)?;
    if crate::services::assistant_access_policy::same_live_turn(chat, &row, Utc::now()) {
        Ok(())
    } else {
        Err(AppError::AssistantTurnRequired)
    }
}

pub(crate) async fn execute(
    state: &AppState,
    auth: &AuthUser,
    arguments: &Value,
) -> AppResult<ResultBody> {
    require_transfer_actor(auth)?;
    let chat = auth
        .assistant_chat
        .as_deref()
        .filter(|chat| available(chat))
        .ok_or_else(|| {
            AppError::Forbidden("Archive is available in the owner's NyxBot turn".into())
        })?;
    require_current_turn(&state.db, chat).await?;
    let args: Arguments = serde_json::from_value(arguments.clone()).map_err(|_| {
        AppError::BadRequest("Select an exact Zoho attachment and Lark Drive folder".into())
    })?;
    // A limited operation grant must never expand into a whole-connection grant.
    if auth
        .assistant_operation_scopes
        .contains_key(&args.selection.source_connection_id)
        || auth
            .assistant_operation_scopes
            .contains_key(&args.selection.destination_connection_id)
    {
        return Err(AppError::Forbidden(
            "This transfer requires access to both selected connections".into(),
        ));
    }
    let row = Box::pin(review(state, auth, args.selection.clone())).await?;
    if matches!(
        row.state,
        TransferState::Succeeded | TransferState::Uncertain
    ) {
        // This review already proved the exact selection and checked history;
        // no wait or later read has intervened.
        return Ok(ResultBody::Receipt(receipt(&row)?));
    }
    if row.state != TransferState::Reviewed {
        return Ok(ResultBody::Receipt(
            authorized_wait_for_receipt(state, auth, row, &args.selection).await?,
        ));
    }
    let mut binding =
        json!({"transfer_id":row.id,"confirmation":row.confirmation, "selection":row.scope});
    if let Some(id) = args.acknowledgement_id {
        binding["acknowledgement_id"] = json!(id);
    }
    let s = &row.scope;
    let summary = format!(
        "Archive {:?} ({} bytes) from Zoho connection {}, account {}, folder {}, message {}, attachment {} into Lark Drive folder {} on connection {}.",
        row.review.filename,
        row.review.size,
        s.source_connection_id,
        s.account_id,
        s.folder_id,
        s.message_id,
        s.attachment_id,
        s.destination_folder_token,
        s.destination_connection_id
    );
    // This workflow's explicit confirmation floor applies in every access mode.
    let need = acks::ConfirmationNeed {
        org_instruction: acks::OrgInstructionRequirement::None,
        class: acks::OwnerActionClass::Sensitive,
        mode: None,
        webhook: false,
        policy: true,
        delegation: false,
    };
    if let Some(mut refusal) = Box::pin(acks::confirm_action(
        &state.db, chat, TOOL, &binding, &need, &summary,
    ))
    .await?
    {
        if refusal["status"] == "used" && refusal["code"] == "acknowledgement_used" {
            // A direct call and a meta call may race on the same exact card.
            // Its consumer can still be acquiring the MongoDB dispatch claim.
            let db = transaction_service::durable_database(&state.db);
            let mut current = owned(&db, &row.user_id, &row.id).await?;
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
            while current.state == TransferState::Reviewed
                && current.confirmation == row.confirmation
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                current = owned(&db, &row.user_id, &row.id).await?;
            }
            if current.state != TransferState::Reviewed {
                return Ok(ResultBody::Receipt(
                    authorized_wait_for_receipt(state, auth, current, &args.selection).await?,
                ));
            }
        }
        if let Some(object) = refusal.as_object_mut() {
            object.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "status"
                        | "error"
                        | "code"
                        | "acknowledgement_id"
                        | "kind"
                        | "instructions"
                        | "review_path"
                )
            });
        }
        return Ok(ResultBody::Card(refusal));
    }
    let receipt = Box::pin(confirm(state, auth, &row.id, &row.confirmation)).await?;
    Ok(ResultBody::Receipt(receipt))
}
