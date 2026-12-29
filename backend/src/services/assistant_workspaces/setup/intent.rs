//! A private tool can only prepare the owner's action. Claim the signed-in
//! decision once, before sending any write outside the transaction.
use super::*;
use crate::{
    models::{
        assistant_acknowledgement as approvals,
        assistant_settings::AccessMode,
        workspace_proposal::{COLLECTION_NAME, Proposal},
    },
    services::{assistant_acknowledgement_service as acks, transaction_service},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::services::assistant_workspaces) enum Kind {
    Role,
    Settings,
    Action,
    Archive,
    Link,
    End,
    Leave,
    Computer,
    AddComputer,
    Template,
}
impl Kind {
    fn tool(self) -> &'static str {
        match self {
            Self::Template => "nyxid__inspect_workspace_setup",
            Self::Link => cma::LINK,
            Self::End => cma::END,
            Self::Role => ROLE,
            Self::Settings => SETTINGS,
            Self::Action | Self::Archive => ACTION,
            Self::Leave => LEAVE,
            Self::Computer => "nyxid__workspace_computer",
            Self::AddComputer => ADD_COMPUTER,
        }
    }
    fn summary(self) -> &'static str {
        match self {
            Self::Template => "Review a workspace template",
            Self::Link => "Review permission for a CMA agent in a workspace",
            Self::End => "Review ending a CMA agent’s workspace permission",
            Self::Action => "Review a workspace change",
            Self::Archive => "Archive a workspace",
            Self::Role => "Change a workspace role",
            Self::Settings => "Change workspace limits",
            Self::Leave => "Review leaving a workspace",
            Self::Computer => "Connect your computer",
            Self::AddComputer => "Add an agent from your computer",
        }
    }
    fn prefix(self) -> &'static str {
        if self == Self::Template {
            "template-"
        } else if matches!(self, Self::Computer | Self::AddComputer) {
            "computer-"
        } else if matches!(self, Self::Action | Self::Archive) {
            "action-"
        } else if self == Self::Role {
            "role-"
        } else if self == Self::Settings {
            "settings-"
        } else if self == Self::Leave {
            "leave-"
        } else {
            "cma-"
        }
    }
    fn card(self, mode: AccessMode) -> bool {
        match self {
            Self::Computer | Self::Template => false,
            Self::Link | Self::AddComputer => true,
            Self::End | Self::Settings | Self::Action | Self::Role => {
                mode == AccessMode::AskEveryTime
            }
            Self::Leave | Self::Archive => {
                acks::owner_confirmation_required(mode, acks::OwnerActionClass::Destructive)
            }
        }
    }
}

// A sealed intent has no creation head. Buttons are replaced within their
// conversation and kind. Cards use the acknowledgement as their proposal ID.
fn standalone(owner: &str) -> Document {
    doc! {"user_id":owner,"phase":"proposal","generation":1_i64,
    "$expr":{"$eq":["$_id","$proposal_id"]},"approved_at":null,"expires_at":{"$gt":bson::DateTime::now()}}
}
fn buttons(owner: &str, conversation: &str, action: Kind) -> Document {
    let mut filter = standalone(owner);
    filter.insert("conversation_id", conversation);
    filter.insert("_id", doc! {"$regex":format!("^{}",action.prefix())});
    filter
}
pub(super) async fn button(
    db: &Database,
    owner: &str,
    conversation: &str,
    action: Kind,
) -> Result<Option<String>> {
    let row = db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(buttons(owner, conversation, action))
        .await?;
    Ok(row.map(|r| r.id))
}

pub(in crate::services::assistant_workspaces) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
    target: &str,
    mode: AccessMode,
    action: Kind,
) -> Result<Value> {
    prepare_with_card(state, chat, args, target, mode, action, None).await
}

pub(in crate::services::assistant_workspaces) async fn prepare_with_card(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
    target: &str,
    mode: AccessMode,
    action: Kind,
    presentation: Option<&approvals::CardPresentation>,
) -> Result<Value> {
    let db = &state.db;
    let card = action.card(mode);
    let mut row = store::initial(chat)?;
    row.phase = "proposal".into();
    row.generation = 1;
    row.expires_at = row.created_at + chrono::Duration::minutes(10);
    let mut payload = json!({"args":args,"deployment":target});
    if matches!(
        action,
        Kind::Leave
            | Kind::Template
            | Kind::Computer
            | Kind::AddComputer
            | Kind::Settings
            | Kind::Role
            | Kind::Action
            | Kind::Archive
    ) {
        payload["tool"] = json!(action.tool());
    }
    // Encrypt outside the retryable transaction. Only the proposal ID depends
    // on deduplication. The immutable record ID binds the ciphertext.
    if !card {
        row.id = format!("{}{}", action.prefix(), row.id);
    }
    row.proposal_id = row.id.clone();
    store::seal(state, &mut row, &payload).await?;
    let actor = Actor::Chat(chat);
    let summary = presentation.map(crate::services::assistant_card_text::summary);
    let inputs = (
        db,
        actor,
        chat,
        &row,
        args,
        card,
        action,
        &payload,
        presentation,
        summary.as_deref(),
    );
    let (id, binding) = transaction_service::run_db_only(
        db,
        &inputs,
        |tx, &(db, actor, chat, row, args, card, action, payload, presentation, summary)| {
            Box::pin(async move {
                store::recheck(tx, db, &row.user_id, actor).await?;
                let rows = db.collection::<Proposal>(COLLECTION_NAME);
                let (id, binding) = if card {
                    let request = acks::Request {
                        kind: "action",
                        service: None,
                        tool: Some(action.tool()),
                        arguments: Some(args),
                        platform: false,
                        summary: summary.unwrap_or_else(|| action.summary()),
                    };
                    let (card, binding) = Box::pin(acks::request_with_presentation_in_session(
                        db,
                        chat,
                        request,
                        None,
                        chat.approval_options(),
                        tx,
                        presentation,
                    ))
                    .await?;
                    if card.status != "pending" {
                        return Err(AppError::AssistantTurnRequired);
                    }
                    let mut search = standalone(&row.user_id);
                    search.remove("$expr");
                    search.insert("proposal_id", &card.id);
                    if rows.find_one(search).session(&mut *tx).await?.is_some() {
                        return Ok((card.id, binding));
                    }
                    (card.id, binding)
                } else {
                    rows.delete_many(buttons(&row.user_id, &row.conversation_id, action))
                        .session(&mut *tx)
                        .await?;
                    (row.id.clone(), None)
                };
                let mut stored = row.clone();
                stored.proposal_id = id.clone();
                store::bind_intent(&mut stored, payload);
                rows.insert_one(&stored).session(&mut *tx).await?;
                store::audit(
                    tx,
                    db,
                    actor,
                    &stored,
                    if action == Kind::Template {
                        "workspace_template_requested"
                    } else if matches!(action, Kind::Computer | Kind::AddComputer) {
                        "workspace_computer_requested"
                    } else if matches!(action, Kind::Action | Kind::Archive) {
                        "workspace_action_requested"
                    } else if action == Kind::Role {
                        "workspace_role_requested"
                    } else if action == Kind::Settings {
                        "workspace_settings_requested"
                    } else if action == Kind::Leave {
                        "workspace_leave_requested"
                    } else {
                        "workspace_cma_requested"
                    },
                )
                .await?;
                Ok((id, binding))
            })
        },
    )
    .await?;
    if let Some(binding) = binding {
        binding.publish_after_commit();
    }
    if action == Kind::Template {
        return Ok(
            json!({"button_id":id,"status":"owner_click_required","instructions":"Review and confirm on the template card. Nothing has changed. End the turn."}),
        );
    }
    if action == Kind::Computer {
        return Ok(json!({"button_id":id,"status":"settings_card",
            "agents":if args["owner_requested_settings"] == true {"all_owned"} else {"never_connected_only"},
            "guide":"https://github.com/ChronoAIProject/chrono-guild/blob/main/docs/runner.md#get-the-runner",
            "instructions":"For Heca, open Settings, Share an agent and pick its key on the card when adding. Keep Heca open. For Claude Code or Codex get the runner, copy guild-runner.toml there, replace the repository path, then run guild-runner sign-in, guild-runner --check and guild-runner. Never guess a file, an ID or a key."}));
    }
    if action == Kind::AddComputer {
        return Ok(json!({"acknowledgement_id":id,"status":"pending",
            "instructions":"Ask the owner to confirm the card. In Heca open Settings and Share an agent, then select its key on the card. Keep Heca open. For Claude Code or Codex use the settings file after adding. Agents on this computer can also give work. Never request a key value or claim completion. End the turn."}));
    }
    if matches!(
        action,
        Kind::Leave | Kind::Settings | Kind::Role | Kind::Action | Kind::Archive
    ) {
        let mut response = if card {
            json!({"acknowledgement_id":id,"status":"pending"})
        } else {
            json!({"button_id":id,"status":"owner_click_required"})
        };
        if action == Kind::Role {
            response["instructions"] = json!(
                "Ask the person to review the role and confirm in chat. Nothing has changed yet. End the turn."
            );
            return Ok(response);
        }
        if matches!(action, Kind::Action | Kind::Archive) {
            return Ok(response);
        }
        if action == Kind::Settings {
            response["instructions"] = json!(
                "Explain the old and proposed limits. The owner or administrator clicks once to apply it. End the turn. Do not claim the change has happened."
            );
            return Ok(response);
        }
        response["instructions"] = json!(
            "Say in one line that clicking Leave workspace ends membership, stops your agents and running work here and disables your triggers. The owner chooses a successor on the card if needed. The last owner can hand over to an eligible member in the same step. End the turn. Do not retry, redirect to a page or claim that you have left."
        );
        return Ok(response);
    }
    Ok(if card {
        json!({"acknowledgement_id":id,"status":"pending","instructions":"Tell the owner to review the approval card. End the turn. Do not retry this tool or claim success."})
    } else {
        json!({"button_id":id,"status":"owner_click_required","instructions":"Tell the owner their action button is in the chat. The signed-in click will contact CMA. Do not report this as done."})
    })
}

pub(in crate::services::assistant_workspaces) struct Intent {
    pub row: Proposal,
    pub payload: Value,
    pub button: bool,
    action: Kind,
}

pub(super) async fn open(
    state: &AppState,
    person: Person,
    id: &str,
    leave: bool,
) -> Result<Intent> {
    open_for(
        state,
        person,
        id,
        if leave { Kind::Leave } else { Kind::End },
    )
    .await
}

pub(in crate::services::assistant_workspaces) async fn open_for(
    state: &AppState,
    person: Person,
    id: &str,
    kind: Kind,
) -> Result<Intent> {
    let actor = Actor::Human(person);
    let prefix = kind.prefix();
    let owner = actor.owner();
    let db = &state.db;
    let button = id.starts_with(prefix);
    if id.len() > 64 || Uuid::parse_str(id.strip_prefix(prefix).unwrap_or(id)).is_err() {
        return Err(Error::Invalid);
    }
    let mut filter = standalone(&owner);
    if !button {
        filter.remove("$expr");
    }
    filter.insert("proposal_id", id);
    let row = db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(filter)
        .await?
        .ok_or(Error::Missing)?;
    let payload = store::open_intent(state, &row).await?;

    let action = match payload["args"].get("action").and_then(Value::as_str) {
        Some("link" | "renew") if kind == Kind::End => Kind::Link,
        Some("stop" | "unlink") if kind == Kind::End => Kind::End,
        None if kind == Kind::Action && payload["tool"] == ACTION => {
            if payload["args"]["operation"] == "archive"
                || payload["args"]["target"]["restore"] == false
            {
                Kind::Archive
            } else {
                Kind::Action
            }
        }
        None if kind == Kind::Template && button && payload["tool"] == kind.tool() => {
            Kind::Template
        }
        None if kind == Kind::Role && payload["tool"] == ROLE => Kind::Role,
        None if kind == Kind::Settings && payload["tool"] == SETTINGS => Kind::Settings,
        None if kind == Kind::Leave && payload["tool"] == LEAVE => Kind::Leave,
        None if kind == Kind::Computer && button && payload["tool"] == Kind::Computer.tool() => {
            Kind::Computer
        }
        None if kind == Kind::Computer && !button && payload["tool"] == ADD_COMPUTER => {
            Kind::AddComputer
        }
        _ => return Err(Error::Missing),
    };
    let expected = acks::arguments_digest(&payload["args"]);
    if button {
        let conversation = db
            .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
            .find_one(
                doc! {"_id":&row.conversation_id,"user_id":&owner,"role":"orchestrator",
                "guest_turn":{"$ne":true},"shared_agent_thread":{"$ne":true},"channel":null,
                "group_id":null,"collaboration":null,"guild_run_id":null},
            )
            .await?
            .ok_or(Error::Refused)?;
        let source = conversation.agent_id.as_deref().ok_or(Error::Refused)?;
        if action.card(acks::effective_mode_for_agent(db, &owner, source).await?) {
            return Err(Error::Changed);
        }
    } else {
        let card = db
            .collection::<approvals::AssistantAcknowledgement>(approvals::COLLECTION_NAME)
            .find_one(doc! {
                "_id":id,"user_id":&owner,"conversation_id":&row.conversation_id,"kind":"action",
                "tool_name":action.tool(),"arguments_digest":&expected,"status":"pending",
                "expires_at":{"$gt":bson::DateTime::now()}
            })
            .await?;
        if card.is_none() {
            return Err(Error::Changed);
        }
    }

    Ok(Intent {
        row,
        payload,
        button,
        action,
    })
}

impl Intent {
    pub(in crate::services::assistant_workspaces) async fn consume(
        &self,
        state: &AppState,
        person: Person,
    ) -> Result<()> {
        let actor = Actor::Human(person);
        let db = &state.db;
        let row = &self.row;
        let expected = acks::arguments_digest(&self.payload["args"]);
        let button = self.button;
        let event = if self.action == Kind::AddComputer {
            "workspace_computer_confirmed"
        } else if matches!(self.action, Kind::Action | Kind::Archive) {
            "workspace_action_confirmed"
        } else if self.action == Kind::Role {
            "workspace_role_confirmed"
        } else if self.action == Kind::Settings {
            "workspace_settings_confirmed"
        } else if self.action == Kind::Leave {
            "workspace_leave_confirmed"
        } else {
            "workspace_cma_confirmed"
        };
        let inputs = (db, actor, row, &expected, button, event);
        transaction_service::run_db_only(
            db,
            &inputs,
            |tx, &(db, actor, row, expected, button, event)| {
                Box::pin(async move {
                    store::recheck(tx, db, &row.user_id, actor).await?;
                    if !button {
                        Box::pin(acks::claim_workspace_card(
                            db,
                            tx,
                            &row.user_id,
                            &row.conversation_id,
                            &row.proposal_id,
                            expected,
                        ))
                        .await?;
                    }
                    let result = db
                        .collection::<Proposal>(COLLECTION_NAME)
                        .update_one(
                            doc! {"_id":&row.id, "user_id":&row.user_id, "digest":&row.digest,
                            "approved_at":null, "expires_at":{"$gt":bson::DateTime::now()}},
                            doc! {"$set":{"approved_at":bson::DateTime::now()}},
                        )
                        .session(&mut *tx)
                        .await?;
                    if result.modified_count != 1 {
                        return Err(AppError::AssistantTurnRequired);
                    }
                    store::audit(tx, db, actor, row, event).await
                })
            },
        )
        .await?;
        Ok(())
    }
}
