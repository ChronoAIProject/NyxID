//! An explicit Save and continue joins one generation-zero sharing draft to
//! one publication. The person who asked owns the chat, even for an organization choice. The draft keeps references, never a second prompt.
use super::*;
use crate::{
    models::{
        assistant_message::{self, AssistantMessage},
        guild_share::{self, Share, Status},
        workspace_proposal::{COLLECTION_NAME, Proposal, Reconnect},
    },
    services::{
        guild::{
            registration,
            sharing::{self, Reason},
        },
        transaction_service,
    },
};
use mongodb::{ClientSession, options::ReturnDocument};
use std::collections::BTreeMap;

pub(crate) const READY: &str = "assistant:workspace-reconnect-v1";

pub(crate) async fn issues<'a>(
    state: &AppState,
    chat: &ChatAuthority,
    mut rows: Vec<&'a Share>,
    organizations: Vec<&'a Share>,
) -> Result<Vec<Value>> {
    let actor = Actor::Chat(chat);
    actor.check(state, false).await?;
    let directory = super::super::operations::setup_directory(state, actor, true).await?;
    let places: BTreeMap<_, _> = directory["workspaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| Some((w["id"].as_str()?.to_owned(), w.clone())))
        .collect();
    // An incomplete lookup cannot prove a membership has ended.
    if directory["partial"] == true
        && rows
            .iter()
            .chain(&organizations)
            .any(|s| !places.contains_key(&s.workspace_id))
    {
        return Err(Error::Unavailable);
    }
    // An organization seat can lapse while the runtime still sees the
    // underlying workspace member and an active agent.
    rows.extend(organizations.into_iter().filter(|s| {
        places
            .get(&s.workspace_id)
            .is_none_or(|p| p["entered"] != true || p["state"] != "active" || p["role"] == "viewer")
    }));
    let result = describe(state, &chat.user_id, rows, &places).await;
    actor.check(state, false).await?;
    Ok(result)
}

pub(super) async fn describe(
    state: &AppState,
    actor: &str,
    rows: Vec<&Share>,
    places: &BTreeMap<String, Value>,
) -> Vec<Value> {
    let ready = registration::capability_ready(&state.db, READY)
        .await
        .unwrap_or(false);
    // A specialist inventory can have many agents in one workspace.
    let mut groups = BTreeMap::new();
    for s in rows {
        groups
            .entry((&s.user_id, &s.workspace_id))
            .or_insert_with(Vec::new)
            .push(s);
    }
    let mut groups = groups.into_values().peekable();
    let mut result = vec![];
    while groups.peek().is_some() {
        let checks = groups
            .by_ref()
            .take(4)
            .map(|group| describe_group(state, actor, group, places, ready));
        for issues in futures::future::join_all(checks).await {
            result.extend(issues);
        }
    }
    result
}

async fn describe_group(
    state: &AppState,
    actor: &str,
    group: Vec<&Share>,
    places: &BTreeMap<String, Value>,
    ready: bool,
) -> Vec<Value> {
    let first = group[0];
    let place = places.get(&first.workspace_id).unwrap_or(&Value::Null);
    let checked = if first.organization.is_some()
        && !crate::services::org_service::is_admin(&state.db, actor, &first.user_id)
            .await
            .unwrap_or(false)
    {
        Err(Reason::Administrator)
    } else {
        sharing::check(state, actor, first, place).await
    };
    let name = place["name"]
        .as_str()
        .filter(|name| !crate::services::assistant_team_service::looks_secret(name))
        .map(|name| {
            name.chars()
                .filter(|c| !c.is_control())
                .take(100)
                .collect::<String>()
        });
    let mut result = Vec::new();
    for s in group {
        let reason = match &checked {
            Ok(c) => c.reason(s).unwrap_or(Reason::Unavailable),
            Err(reason) => *reason,
        };
        result.push(json!({
            "agent_id":s.agent_id,"workspace_id":s.workspace_id,"name":name,
            "reason":reason,"message":reason.message(),"reconnect":matches!(reason, Reason::Reconnect | Reason::Confirmation) && ready
        }));
    }
    result
}

fn messages(row: &Proposal) -> Document {
    doc! {"user_id":&row.user_id,"conversation_id":&row.conversation_id,"role":"user"}
}

fn original(row: &Proposal, m: &AssistantMessage) -> bool {
    m.turn_id == row.turn_id
        && m.steering.is_none()
        && m.continuation_of.is_none()
        && m.author == Some(assistant_message::MessageAuthor::Owner)
        && m.origin == Some(TurnOrigin::User)
        && !m.text.is_empty()
}

pub(super) async fn latest(db: &Database, row: &Proposal) -> Result<bool> {
    Ok(db
        .collection::<AssistantMessage>(assistant_message::COLLECTION_NAME)
        .find_one(messages(row))
        .sort(doc! {"seq":-1})
        .await?
        .is_some_and(|m| original(row, &m)))
}

fn identity(row: &Proposal) -> Document {
    doc! {"_id":&row.id,"user_id":&row.user_id,"conversation_id":&row.conversation_id,
    "turn_id":&row.turn_id,"phase":"proposal","generation":0_i64,"digest":&row.digest,
    "expires_at":{"$gt":bson::DateTime::now()}}
}

pub(crate) struct Save {
    person: Person,
    row: Proposal,
}
pub(crate) async fn review(
    state: &AppState,
    person: Person,
    draft: &str,
    share: &Share,
    version: Option<&str>,
) -> AppResult<Save> {
    let actor = Actor::Human(person);
    actor
        .check(state, true)
        .await
        .map_err(|_| super::super::refused())?;
    security_readiness_service::require_serving(&state.db, READY).await?;
    let changed = || AppError::Conflict("This sharing draft is out of date.".into());
    let row = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(
            doc! {"_id":draft,"user_id":actor.owner(),"phase":"proposal","generation":0_i64,
            "expires_at":{"$gt":bson::DateTime::now()},"reconnect":null},
        )
        .await?
        .ok_or_else(changed)?;
    let payload = store::unseal(state, &row).await.map_err(|_| changed())?;
    if !share.desired
        || version.is_some() != share.organization.is_some()
        || version != payload["policy_version"].as_str()
        || payload["organization_id"].as_str()
            != share.organization.as_ref().map(|_| share.user_id.as_str())
        || (version.is_none() && actor.owner() != share.user_id)
        || store::digest(&row, &payload) != row.digest
        || payload["reconnect"] != true
        || payload["agent_id"] != share.agent_id
        || payload["workspace_id"] != share.workspace_id
        || payload["generation"] != share.generation
        || !latest(&state.db, &row).await.map_err(|_| changed())?
    {
        return Err(changed());
    }
    let directory = super::super::operations::setup_directory(state, actor, true)
        .await
        .map_err(|_| changed())?;
    if !directory["workspaces"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|w| {
            w["id"] == share.workspace_id
                && (version.is_none()
                    || (w["owner"]["type"] == "organization" && w["owner"]["id"] == share.user_id))
                && w["entered"] == true
                && w["role"] != "viewer"
                && w["state"] == "active"
        })
    {
        return Err(changed());
    }
    Ok(Save { person, row })
}

impl Save {
    pub(crate) async fn schedule(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        s: &Share,
    ) -> AppResult<()> {
        store::recheck(tx, db, &self.row.user_id, Actor::Human(self.person)).await?;
        let mut filter = identity(&self.row);
        filter.insert("reconnect", bson::Bson::Null);
        let ticket = doc! {"session_id":self.person.sid.to_string(),"share_id":&s.id,
        "generation":s.generation,"due_at":bson::DateTime::now()};
        let saved = db
            .collection::<Proposal>(COLLECTION_NAME)
            .update_one(filter, doc! {"$set":{"reconnect":ticket}})
            .session(&mut *tx)
            .await?;
        if saved.matched_count != 1 {
            return Err(AppError::Conflict("The sharing draft changed.".into()));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Resume {
    row: Proposal,
    share: Document,
    person: Person,
    agent: String,
    organization: Option<(String, String)>,
    request: String,
}
impl Resume {
    pub(crate) fn owner(&self) -> &str {
        &self.row.user_id
    }

    pub(crate) fn start(self) -> assistant_nyxagent::TurnStart {
        let mut start = assistant_nyxagent::TurnStart::from(&assistant_nyxagent::TurnRequest {
            conversation_id: Some(self.row.conversation_id.clone()),
            agent_id: None,
            text: "Continue my workspace request.".into(),
            model: None,
            access_mode: None,
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
        });
        start.execution_enrollment = true;
        start.owner_instruction_source =
            Some(assistant_nyxagent::OwnerInstructionSource::FirstPartyOwner);
        start.note = Some(concat!(
            "The owner saved the workspace sharing card. Continue only the unfinished workspace request below. ",
            "Check current workspace access first. Do not repeat earlier actions. Use ordinary tools and confirmations."
        ).into());
        start.guild = Some(crate::services::guild::Start::Reconnect(Box::new(self)));
        start
    }

    pub(crate) fn input(&self) -> String {
        self.request.clone()
    }

    /// Consume inside admission. A stale reader or an ambiguous commit cannot
    /// start a second turn. The share write serializes against withdrawal.
    pub(crate) async fn admit(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        thread: &AssistantConversation,
    ) -> AppResult<()> {
        let row = &self.row;
        let invalid = || AppError::AssistantTurnRequired;
        if thread.id != row.conversation_id
            || thread.user_id != row.user_id
            || !thread.owns_agent(&self.agent)
            || thread.credential_invocation_id.is_some()
            || thread.is_subagent()
            || thread.guest_turn
            || thread.guest_model_setup
            || thread.automation_thread
            || thread.invocation_controlled
            || thread.channel.is_some()
            || thread.group_id.is_some()
            || thread.platform_thread.is_some()
            || thread.reply_channel.is_some()
            || thread.guild_run_id.is_some()
            || thread.guild_continuation.is_some()
            || thread.voice_parent_conversation_id.is_some()
            || !thread.deliver_also.is_empty()
            || thread.report_to.is_some()
            || thread
                .context_reset_at
                .is_some_and(|at| at > row.created_at)
        {
            return Err(invalid());
        }
        store::recheck(tx, db, &row.user_id, Actor::Human(self.person)).await?;
        let source = db
            .collection::<AssistantMessage>(assistant_message::COLLECTION_NAME)
            .find_one(messages(row))
            .sort(doc! {"seq":-1})
            .session(&mut *tx)
            .await?
            .ok_or_else(invalid)?;
        if !original(row, &source) || source.text != self.request {
            return Err(invalid());
        }
        let link = doc! {"user_id":&row.user_id,"conversation_id":&row.conversation_id,
        "turn_id":&row.turn_id};
        if db
            .collection::<Document>(crate::models::guild_link::COLLECTION_NAME)
            .find_one(link)
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await?
            .is_some()
        {
            return Err(invalid());
        }
        if let Some((organization, agent)) = &self.organization {
            use crate::models::assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS};
            use crate::services::org_agent_service::{self, MemberFence};
            let specialist = db.collection::<AssistantAgent>(AGENTS)
                .find_one(doc!{"_id":agent,"user_id":organization,"kind":"specialist","destroyed_at":null})
                .session(&mut *tx).await?.ok_or_else(invalid)?;
            let rights = org_agent_service::member_rights_in_session(
                db,
                tx,
                &row.user_id,
                &specialist,
                MemberFence::MemberAndOrg,
            )
            .await?;
            if !rights.can_govern {
                return Err(invalid());
            }
        }
        let mut filter = identity(row);
        filter.insert("reconnect.session_id", self.person.sid.to_string());
        if db
            .collection::<Proposal>(COLLECTION_NAME)
            .delete_one(filter)
            .session(&mut *tx)
            .await?
            .deleted_count
            != 1
            || db
                .collection::<Share>(guild_share::COLLECTION_NAME)
                .update_one(self.share.clone(), doc! {"$inc":{"work_revision":1_i64}})
                .session(&mut *tx)
                .await?
                .matched_count
                != 1
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn since(r: &Reconnect, owner: &str) -> Document {
    doc! {"_id":&r.share_id,"user_id":owner,"generation":r.generation,"desired":true}
}

async fn prepare(state: &AppState, row: Proposal) -> Result<Option<Resume>> {
    let r = row.reconnect.as_ref().ok_or(Error::Changed)?;
    let db = &state.db;
    let person = Person {
        user: row.user_id.parse().map_err(|_| Error::Changed)?,
        sid: r.session_id.parse().map_err(|_| Error::Changed)?,
    };
    Actor::Human(person).check(state, true).await?;
    let payload = store::unseal(state, &row).await?;
    if store::digest(&row, &payload) != row.digest || payload["reconnect"] != true {
        return Err(Error::Changed);
    }
    let org = payload["organization_id"].as_str();
    let mut filter = since(r, org.unwrap_or(&row.user_id));
    let share = db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(filter.clone())
        .await?
        .ok_or(Error::Changed)?;
    if matches!(share.status, Status::Pending | Status::Retrying) {
        return Ok(None);
    }
    if share.status != Status::Active
        || share.observed_generation != Some(r.generation)
        || share.remote_id.is_none()
        || !registration::enabled(db, &row.user_id).await?
    {
        return Err(Error::Changed);
    }
    if share.organization.is_some() != org.is_some()
        || payload["agent_id"] != share.agent_id
        || payload["workspace_id"] != share.workspace_id
        || payload["generation"] != r.generation - 1
    {
        return Err(Error::Changed);
    }
    let organization = if let Some(org) = org {
        let (_, policy) = Box::pin(registration::governance::draft(
            db,
            &row.user_id,
            &share.agent_id,
        ))
        .await?
        .ok_or(Error::Changed)?;
        if !policy.can_publish
            || policy.id != org
            || payload["policy_version"] != policy.version
            || !policy.current(&share)
        {
            return Err(Error::Changed);
        }
        filter.extend(doc!{"organization.requires_confirmation":false, "organization.publication_id":share.organization.as_ref().and_then(|o|o.publication_id.as_ref())});
        Some((org.to_owned(), share.agent_id.clone()))
    } else {
        filter.insert("organization", bson::Bson::Null);
        None
    };
    filter.extend(doc!{"status":"active","observed_generation":r.generation,"remote_id":&share.remote_id,
        "agent_id":&share.agent_id,"workspace_id":&share.workspace_id,"member_id":&share.member_id,"runtime_id":&share.runtime_id});
    let agent = payload["source_agent"]
        .as_str()
        .ok_or(Error::Changed)?
        .to_owned();
    let source = db
        .collection::<AssistantMessage>(assistant_message::COLLECTION_NAME)
        .find_one(messages(&row))
        .sort(doc! {"seq":-1})
        .await?
        .ok_or(Error::Changed)?;
    if !original(&row, &source) {
        return Err(Error::Changed);
    }
    let directory =
        super::super::operations::setup_directory(state, Actor::Human(person), true).await?;
    let place = directory["workspaces"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| w["id"] == share.workspace_id)
        .ok_or(Error::Changed)?;
    match sharing::explain(state, &row.user_id, &share, place).await {
        None => (),
        Some(Reason::Unavailable | Reason::Pending | Reason::Stopped) => return Ok(None),
        Some(_) => return Err(Error::Changed),
    }
    Ok(Some(Resume {
        row,
        share: filter,
        organization,
        person,
        agent,
        request: source.text,
    }))
}

#[async_trait::async_trait]
pub(crate) trait Driver: Send + Sync {
    async fn resume(&self, state: &AppState, ticket: Resume) -> AppResult<()>;
}

/// The existing setup sweep is also the recovery path after a restart.
/// due_at prevents duplicate preparation. Only the admission CAS authorizes.
pub(crate) async fn sweep(state: &AppState, driver: &dyn Driver) -> Result<()> {
    let db = transaction_service::durable_database(&state.db);
    let rows = db.collection::<Proposal>(COLLECTION_NAME);
    for _ in 0..8 {
        if state.shutdown.is_draining() {
            break;
        }
        let now = bson::DateTime::now();
        let due = doc! {"reconnect.due_at":{"$lte":now}, "expires_at":{"$gt":now},
        "phase":"proposal","generation":0_i64};
        let next = bson::DateTime::from_chrono(Utc::now() + chrono::Duration::seconds(30));
        let Some(row) = rows
            .find_one_and_update(due, doc! {"$set":{"reconnect.due_at":next}})
            .sort(doc! {"reconnect.due_at":1})
            .return_document(ReturnDocument::After)
            .await?
        else {
            break;
        };
        security_readiness_service::require_serving(&db, READY).await?;
        let filter = identity(&row);
        let stale = match Box::pin(prepare(state, row)).await {
            Ok(Some(ticket)) if !state.shutdown.is_draining() => matches!(
                Box::pin(driver.resume(state, ticket)).await,
                Err(AppError::AssistantTurnRequired)
            ),
            Err(Error::Changed | Error::Refused | Error::Missing) => true,
            _ => false,
        };
        if stale {
            rows.delete_one(filter).await?;
        }
    }
    Ok(())
}
