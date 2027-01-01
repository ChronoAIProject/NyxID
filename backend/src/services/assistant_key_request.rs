//! Chat prepares a key request. Only the authenticated browser can issue it.
//! Keep the existing action receipt's unique reservation through lost responses.
use super::{
    assistant_acknowledgement_service as acks,
    assistant_action_receipts::{self as receipts, ReceiptOutcome},
    assistant_agent_credential_service as credentials,
    assistant_links::AssistantPage,
    assistant_nyxagent as engine, assistant_team_service as team, key_service,
};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        agent_operation_scope::OperationScopes,
        api_key::{ApiKey, ApiKeyPurpose},
        assistant_acknowledgement::{COLLECTION_NAME as ACKS, KeyRequestReview, KeyServiceReview},
        assistant_action_receipt::{AssistantActionReceipt, COLLECTION_NAME as RECEIPTS},
        assistant_conversation::{AssistantConversation, TurnOrigin},
        assistant_settings::AccessMode,
        user::{COLLECTION_NAME as USERS, User},
        user_service::{COLLECTION_NAME as SERVICES, UserService},
    },
    services::node_ws_manager::NodeWsManager,
};
use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, Document, doc},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

mod access;
pub(super) use access::inventory;

pub(super) fn validate_choices(args: &Value) -> AppResult<()> {
    access::choices(args).map(|_| ())
}

const ACTION: &str = "nyxbot.key.issue";
const LIFETIME: Duration = Duration::minutes(10);
pub const MAX_SERVICES: usize = 8;

#[derive(Serialize, Deserialize)]
enum Plan {
    Create {
        name: String,
        services: Vec<String>,
        // Preserve the exact serialization of outstanding ten-minute tickets.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access: Option<Selection>,
    },
    Rotate {
        id: String,
        version: i64,
    },
}

#[derive(Serialize, Deserialize)]
struct Selection {
    choices: Vec<access::Choice>,
    digest: String,
}

#[derive(Serialize, Deserialize)]
struct Draft {
    conversation: String,
    credential: String,
    version: i64,
    agent: String,
    card: Option<String>,
    arguments_digest: String,
    plan: Plan,
}

#[derive(Deserialize)]
struct Pending {
    #[serde(flatten)]
    receipt: AssistantActionReceipt,
    key_request: Draft,
}

#[derive(Serialize)]
pub struct Review {
    pub name: String,
    pub predecessor_id: Option<String>,
    pub services: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_access: Option<Vec<KeyServiceReview>>,
    pub request_expires_at: DateTime<Utc>,
}

fn unavailable() -> AppError {
    AppError::NotFound("Key request unavailable".into())
}

fn changed() -> AppError {
    AppError::Conflict("The key request changed or was already used. Check your agent keys.".into())
}

fn private_thread(row: &AssistantConversation, agent: &str, credential: &str) -> bool {
    !row.is_subagent()
        && row.owns_agent(agent)
        && row.credential_api_key_id == credential
        && !row.guest_turn
        && !row.guest_model_setup
        && !row.invocation_controlled
        && row.collaboration.is_none()
        && row.reply_channel.is_none()
        && row.guild_run_id.is_none()
        && super::assistant_invocation_service::require_owner_conversation(row).is_ok()
}

pub fn eligible(chat: &acks::ChatAuthority) -> bool {
    chat.is_orchestrator()
        && !chat.guest
        && chat.guild.is_none()
        && !chat.invocation_controlled
        && chat.invocation_id.is_none()
        && !chat.collaboration_thread
        && chat.execution_group_id.is_none()
        && !chat.execution_unsupported
        && !chat.execution_voice_task
        && chat.voice_parent_conversation_id.is_none()
        && chat.org_agent_access.is_none()
        && !chat.platform_thread
        && chat.channel_adapter_origin.is_none()
        && chat.automation_work.is_none()
}

pub(super) async fn ordinary_key(db: &Database, user: &str, id: &str) -> AppResult<ApiKey> {
    let key = key_service::get_api_key(db, user, id).await?;
    if key.purpose != ApiKeyPurpose::General
        || key.platform.as_deref() == Some(credentials::ASSISTANT_PLATFORM)
        || credentials::is_conversation_key(db, user, id).await?
    {
        return Err(AppError::ValidationError(
            "Choose a personal, ordinary agent key.".into(),
        ));
    }
    Ok(key)
}

impl Plan {
    fn tool(&self) -> &'static str {
        match self {
            Self::Create { .. } => "nyxid__create_key_request",
            Self::Rotate { .. } => "nyxid__request_key_rotation",
        }
    }

    async fn describe(
        &self,
        db: &Database,
        nodes: &NodeWsManager,
        owner: &str,
        expires: DateTime<Utc>,
    ) -> AppResult<(Review, OperationScopes)> {
        match self {
            Self::Create {
                name,
                services,
                access: Some(selection),
            } => {
                let resolved = Box::pin(access::resolve(
                    db,
                    nodes,
                    owner,
                    selection.choices.clone(),
                    false,
                ))
                .await?;
                if resolved.digest != selection.digest || &resolved.ids != services {
                    return Err(changed());
                }
                Ok((
                    Review {
                        name: name.clone(),
                        predecessor_id: None,
                        services: resolved
                            .labels
                            .iter()
                            .filter(|s| s.all_operations || !s.operations.is_empty())
                            .map(|s| s.slug.clone())
                            .collect(),
                        service_access: Some(resolved.labels),
                        request_expires_at: expires,
                    },
                    resolved.scopes,
                ))
            }
            Self::Create {
                name,
                services,
                access: None,
            } => {
                let mut slugs = Vec::new();
                if !services.is_empty() {
                    let rows = super::service_history::collection::<UserService>(db, SERVICES)
                        .find(doc! {"_id":{"$in":services},"user_id":owner,"is_active":true})
                        .await?
                        .try_collect::<Vec<_>>()
                        .await?;
                    if rows.len() != services.len() {
                        return Err(AppError::ValidationError(
                            "Use distinct, active personal service IDs from list_my_services."
                                .into(),
                        ));
                    }
                    slugs.extend(rows.into_iter().map(|s| s.slug));
                    slugs.sort();
                }
                Ok((
                    Review {
                        name: name.clone(),
                        predecessor_id: None,
                        services: slugs,
                        service_access: None,
                        request_expires_at: expires,
                    },
                    OperationScopes::new(),
                ))
            }
            Self::Rotate { id, version } => {
                let key = ordinary_key(db, owner, id).await?;
                if key.state_version != *version || key.expires_at.is_some_and(|t| t <= Utc::now())
                {
                    return Err(changed());
                }
                Ok((
                    Review {
                        name: key.name,
                        predecessor_id: Some(id.clone()),
                        services: Vec::new(),
                        service_access: None,
                        request_expires_at: expires,
                    },
                    OperationScopes::new(),
                ))
            }
        }
    }
}

pub struct Preparation {
    draft: Draft,
    pub summary: String,
    pub arguments: Value,
}

pub(super) fn card(tool: &str, args: &Value) -> Option<KeyRequestReview> {
    if !matches!(
        tool,
        "nyxid__create_key_request" | "nyxid__request_key_rotation"
    ) {
        return None;
    }
    serde_json::from_value(args.get("_key_review")?.clone()).ok()
}

pub async fn prepare(
    db: &Database,
    nodes: &NodeWsManager,
    chat: &acks::ChatAuthority,
    name: &str,
    args: &Value,
    gate: acks::Gate,
) -> AppResult<Option<Preparation>> {
    if !matches!(name, "create_key_request" | "request_key_rotation") {
        return Ok(None);
    }
    if !eligible(chat) {
        return Err(unavailable());
    }
    let row = engine::get(db, &chat.user_id, &chat.conversation_id).await?;
    if !private_thread(&row, &chat.agent_id, &chat.api_key_id)
        || engine::live_turn(&row, Utc::now()).is_none_or(|turn| {
            turn.stop_requested
                || turn.origin != TurnOrigin::User
                || turn.asked_from.is_some()
                || turn.voice_request_id.is_some()
                || Some(&turn.turn_id) != chat.turn_id.as_ref()
        })
    {
        return Err(AppError::ValidationError(
            "Only the owner can request a key in a private NyxBot chat.".into(),
        ));
    }
    // Only server-derived data enters the review. Bind the same data to the
    // existing decision, including endpoint changes between ask and retry.
    let mut arguments = args.clone();
    let (plan, review) = if name == "create_key_request" {
        let name = args["name"].as_str().unwrap_or_default();
        if name.trim().is_empty()
            || name.len() > 200
            || name.contains(char::is_control)
            || team::looks_secret(name)
        {
            return Err(AppError::ValidationError(
                "Use a short key name without credentials.".into(),
            ));
        }
        let choices = access::choices(args)?;
        let resolved = Box::pin(access::resolve(db, nodes, &chat.user_id, choices, true)).await?;
        if let Some(items) = arguments.get_mut("services").and_then(Value::as_array_mut) {
            for (entry, choice) in items.iter_mut().zip(&resolved.choices) {
                if entry.get("endpoint_ids").is_some() {
                    entry["endpoint_ids"] = json!(choice.endpoint_ids);
                }
            }
        }
        arguments["_key_contract"] = json!(resolved.digest);
        (
            Plan::Create {
                name: name.to_owned(),
                services: resolved.ids,
                access: Some(Selection {
                    choices: resolved.choices,
                    digest: resolved.digest,
                }),
            },
            KeyRequestReview {
                name: name.to_owned(),
                services: resolved.labels,
            },
        )
    } else {
        let plan = Plan::Rotate {
            id: args["api_key_id"]
                .as_str()
                .ok_or_else(unavailable)?
                .to_owned(),
            version: args["state_version"].as_i64().ok_or_else(changed)?,
        };
        let (review, _) = plan
            .describe(db, nodes, &chat.user_id, Utc::now() + LIFETIME)
            .await?;
        (
            plan,
            KeyRequestReview {
                name: review.name,
                services: vec![],
            },
        )
    };
    arguments["_key_review"] = json!(review);
    let summary = match &plan {
        Plan::Create { .. } => {
            let services = review
                .services
                .iter()
                .map(|s| {
                    let access = if s.all_operations {
                        "all operations"
                    } else if s.operations.is_empty() {
                        "excluded, no known reads"
                    } else if s.read_only {
                        "read only"
                    } else {
                        "selected operations"
                    };
                    format!(
                        "{} ({access})",
                        super::assistant_card_text::service_label(&s.name)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "Prepare agent key '{}' for 90 days\n{services}\nNo machines. Issue and view it privately.",
                super::assistant_card_text::label(&review.name)
            )
        }
        Plan::Rotate { .. } => format!(
            "Prepare to rotate agent key '{}'. Issuing the replacement disables the old key and keeps its access and expiry.",
            super::assistant_card_text::label(&review.name)
        ),
    };
    let draft = Draft {
        conversation: chat.conversation_id.clone(),
        credential: chat.api_key_id.clone(),
        agent: chat.agent_id.clone(),
        version: chat.key_version,
        arguments_digest: acks::arguments_digest(&arguments),
        card: match gate {
            acks::Gate::Ask(_) | acks::Gate::AutoAllowed(_) => {
                args["acknowledgement_id"].as_str().map(str::to_owned)
            }
            acks::Gate::Proceed => return Err(unavailable()),
        },
        plan,
    };
    Ok(Some(Preparation {
        summary,
        draft,
        arguments,
    }))
}

impl Draft {
    fn fingerprint(&self) -> AppResult<String> {
        receipts::fingerprint_canonical(&(ACTION, self))
    }

    async fn check_decision(&self, db: &Database, owner: &str) -> AppResult<()> {
        if let Some(id) = &self.card {
            if db
                .collection::<Document>(ACKS)
                .find_one(doc! {
                    "_id":id,"user_id":owner,"conversation_id":&self.conversation,
                    "api_key_id":&self.credential,"kind":"action","tool_name":self.plan.tool(),
                    "arguments_digest":&self.arguments_digest,"status":"used","decided_by":"user",
                })
                .projection(doc! {"_id":1})
                .await?
                .is_none()
            {
                return Err(unavailable());
            }
        } else if acks::effective_mode_for_agent(db, owner, &self.agent).await?
            != AccessMode::Autopilot
        {
            return Err(unavailable());
        }
        Ok(())
    }
}

impl Preparation {
    pub async fn reserve(
        &self,
        db: &Database,
        chat: &acks::ChatAuthority,
        frontend: &str,
    ) -> AppResult<Value> {
        self.draft.check_decision(db, &chat.user_id).await?;
        let fingerprint = self.draft.fingerprint()?;
        let source = self
            .draft
            .card
            .as_ref()
            .or(chat.turn_id.as_ref())
            .ok_or_else(unavailable)?;
        let receipt = match receipts::reserve_or_replay(
            db,
            &chat.user_id,
            ACTION,
            &format!("{source}-{fingerprint}"),
            &fingerprint,
            Uuid::new_v4().to_string(),
        )
        .await?
        {
            ReceiptOutcome::Reserved(row) | ReceiptOutcome::InProgress(row) => row,
            ReceiptOutcome::Replay(row) => {
                return Ok(
                    json!({"status":"issued","id":row.resource_id,"note":"This key was issued. Its value cannot be shown again."}),
                );
            }
        };
        let expires = receipt.created_at + LIFETIME;
        if expires <= Utc::now() {
            return Err(unavailable());
        }
        // Exact retries finish an interrupted reservation without extending it.
        let data = bson::to_document(&self.draft).map_err(|_| unavailable())?;
        let write = db.collection::<Document>(RECEIPTS).update_one(
            doc!{"_id":&receipt.id,"status":"pending","request_fingerprint":&fingerprint},
            doc!{"$set":{"key_request":data,"key_request_expires_at":bson::DateTime::from_chrono(expires)}}
        ).await?;
        if write.matched_count != 1 {
            return Err(changed());
        }
        let mut result = json!({"status":"prepared","request_expires_at":expires,
            "url":AssistantPage::KeyRequest {id:&receipt.id}.url(frontend),
            "note":"Give the owner this private link. No key has been issued or replaced yet. Only the owner can finish and see the value once. Never ask for it."});
        if let Some(review) = card(self.draft.plan.tool(), &self.arguments) {
            let excluded: Vec<_> = review
                .services
                .iter()
                .filter(|s| s.read_only && s.operations.is_empty())
                .map(|s| &s.slug)
                .collect();
            if !excluded.is_empty() {
                result["excluded_no_known_reads"] = json!(excluded);
            }
        }
        Ok(result)
    }
}

async fn load(db: &Database, owner: &str, id: &str) -> AppResult<Pending> {
    engine::require_enabled(db, owner).await?;
    let request = db
        .collection::<Pending>(RECEIPTS)
        .find_one(doc! {
            "_id":id,"user_id":owner,"action":ACTION,"status":"pending",
            "key_request_expires_at":{"$gt":bson::DateTime::now()}
        })
        .await?
        .ok_or_else(unavailable)?;
    let draft = &request.key_request;
    if draft.fingerprint()? != request.receipt.request_fingerprint
        || request.receipt.created_at + LIFETIME <= Utc::now()
        || !db
            .collection::<User>(USERS)
            .find_one(doc! {"_id":owner,"is_active":true})
            .await?
            .is_some_and(|u| u.user_type.is_person())
    {
        return Err(unavailable());
    }
    let (row, agent) = Box::pin(acks::bound_thread_for_key(
        db,
        owner,
        &draft.credential,
        draft.version,
        None,
    ))
    .await?
    .ok_or_else(unavailable)?;
    if row.id != draft.conversation
        || !private_thread(&row, &draft.agent, &draft.credential)
        || !agent.is_nyxbot()
        || agent.id != draft.agent
        || agent.user_id != owner
    {
        return Err(unavailable());
    }
    let credential = key_service::get_api_key(db, owner, &draft.credential).await?;
    if credential.expires_at.is_some_and(|t| t <= Utc::now()) {
        return Err(unavailable());
    }
    draft.check_decision(db, owner).await?;
    // After an interrupted completion write even an inactive successor proves
    // issuance. Do not invite the person to issue it again on a later review.
    if db
        .collection::<Document>(crate::models::api_key::COLLECTION_NAME)
        .find_one(doc! {"_id": &request.receipt.resource_id})
        .projection(doc! {"_id": 1})
        .await?
        .is_some()
    {
        return Err(changed());
    }
    Ok(request)
}

pub async fn review(state: &AppState, owner: &str, id: &str) -> AppResult<Review> {
    let pending = load(&state.db, owner, id).await?;
    let (review, _) = pending
        .key_request
        .plan
        .describe(
            &state.db,
            &state.node_ws_manager,
            owner,
            pending.receipt.created_at + LIFETIME,
        )
        .await?;
    Ok(review)
}

pub async fn issue(
    state: &AppState,
    owner: &str,
    id: &str,
) -> AppResult<key_service::CreatedApiKey> {
    let db = &state.db;
    let request = load(db, owner, id).await?;
    let plan = &request.key_request.plan;
    let expires = request.receipt.created_at + LIFETIME;
    let (_, scopes) = plan
        .describe(db, &state.node_ws_manager, owner, expires)
        .await?;
    if expires <= Utc::now() {
        return Err(unavailable());
    }
    let reserved = &request.receipt.resource_id;
    let created = match plan {
        Plan::Create { name, services, .. } => {
            // The reserved primary key selects the sole recipient of the value.
            match Box::pin(key_service::create_api_key_with_security_class_and_id(
                db,
                owner,
                None,
                Some(reserved),
                name,
                "proxy",
                None,
                None,
                Some(services),
                Some(&[]),
                Some(false),
                Some(false),
                Some(false),
                None,
                None,
                None,
                None,
                None,
                ApiKeyPurpose::General,
                false,
                scopes,
                None,
                None,
            ))
            .await
            {
                Err(AppError::DatabaseError(e))
                    if super::assistant_action_execution_service::duplicate_key(&e) =>
                {
                    return Err(changed());
                }
                other => other?,
            }
        }
        Plan::Rotate { id, version } => {
            match Box::pin(key_service::rotate_reserved_personal_key(
                db,
                &state.encryption_keys,
                owner,
                id,
                reserved,
                *version,
            ))
            .await?
            {
                key_service::ApiKeyRotationOutcome::Created(key) => key,
                key_service::ApiKeyRotationOutcome::AlreadyCommitted(_) => return Err(changed()),
            }
        }
    };
    // Losing this bookkeeping write must not discard the one-time response.
    // The committed key identity still excludes a second successful issuer.
    if db
        .collection::<Document>(RECEIPTS)
        .update_one(
            doc! {"_id":id,"user_id":owner,"action":ACTION},
            doc! {"$set":{"status":"completed","completed_at":bson::DateTime::now()},
            "$unset":{"key_request":"","key_request_expires_at":""}},
        )
        .await
        .is_err()
    {
        tracing::warn!("Could not finalize the agent key request receipt");
    }
    Ok(created)
}

#[cfg(test)]
mod tests;
