use super::*;
use crate::models::{
    assistant_agent::AgentKind, assistant_agent_credential, assistant_message, nyxbot_channel,
};
use guild_client::contract::runtime::{AgentAccess, AgentOwner, AgentState};

pub(crate) fn report_only(row: &AssistantConversation) -> bool {
    row.active_turn.as_ref().is_some_and(|turn| {
        turn.origin == TurnOrigin::Event
            && turn.events.first().is_some_and(|e| e.guild_input.is_some())
    })
}

pub(super) fn matches(row: &Link, thread: &AssistantConversation) -> bool {
    thread.id == row.conversation_id
        && thread.user_id == row.user_id
        && thread.agent_id.as_deref() == Some(&row.agent_id)
        && thread.credential_api_key_id == row.credential_id
        && !row.credential_id.is_empty()
        && private(thread, row.parent.is_some())
        && thread.guild_run_id.as_ref() == row.parent.as_ref().map(|p| &p.run)
        && thread.channel.as_ref().is_none_or(|c| {
            row.destination.as_ref().is_some_and(|d| {
                d.origin.nyxbot_channel_id == c.nyxbot_channel_id
                    && d.origin.platform == c.platform
                    && d.origin.partition == c.partition
            })
        })
}

pub(super) fn private(thread: &AssistantConversation, worker: bool) -> bool {
    thread.agent_owner_id.is_none()
        && !thread.shared_agent_thread
        && !thread.guest_turn
        && !thread.guest_model_setup
        && !thread.platform_cleanup_pending
        && !thread.invocation_controlled
        && thread.platform_thread.is_none()
        && thread.group_id.is_none()
        && thread.collaboration.is_none()
        && thread.voice_parent_conversation_id.is_none()
        && thread.meta_grant.is_none()
        && thread.automation_thread == worker
        && thread
            .channel
            .as_ref()
            .is_none_or(|c| c.thread.is_none() && c.org_execution.is_none())
}

/// Capture the private transport binding independently of a mutable home
/// chat preference. Topic, bot, partition or ownership changes close it.
pub(super) async fn destination(
    db: &Database,
    owner: &str,
    origin: &assistant_conversation::ChannelOrigin,
) -> AppResult<Destination> {
    if origin.org_execution.is_some() || origin.thread.is_some() {
        return Err(invalid());
    }
    let channel=db.collection::<Document>(nyxbot_channel::COLLECTION_NAME)
        .find_one(doc!{"_id":&origin.nyxbot_channel_id,"user_id":owner,"platform":&origin.platform,"status":"active","bot_owner_id":null})
        .projection(doc!{"binding_id":1,"channel_bot_id":1,"agent_id":1,"follow_binding_generation":1,"route_id":1,"owner_sender_ids":1,"transport":1,"route_api_key_id":1})
        .await?.ok_or_else(invalid)?;
    let binding=db.collection::<Document>(nyxbot_channel::THREADS_COLLECTION_NAME)
        .find_one(doc!{"channel_id":&origin.nyxbot_channel_id,"user_id":owner,"partition":&origin.partition,"owner_chat":true,"kind":"private"})
        .projection(doc!{"platform_chat_id":1,"platform_thread_id":1,"telegram_topic":1,"agent_id":1,"execution_policy_revision":1,"conversation_id":1})
        .await?.ok_or_else(invalid)?;
    let bytes = serde_json::to_string(&(channel, binding)).map_err(|_| invalid())?;
    Ok(Destination {
        origin: origin.clone(),
        binding_hash: digest(&bytes),
    })
}

pub(super) fn share_filter(row: &Link) -> Document {
    doc! {"user_id":&row.user_id,"agent_id":&row.agent_id,"generation":row.generation,"remote_id":&row.remote_id,
    "member_id":&row.member_id,"workspace_id":&row.workspace_id,"runtime_id":&row.runtime_id,
    "desired":true,"status":"active","observed_generation":row.generation,"tools":"read_and_create"}
}

/// Execution threads are private even while the parent is between turns.
/// Recheck the held parent separately from the ordinary chat reader.
pub(super) async fn thread(db: &Database, row: &Link) -> AppResult<AssistantConversation> {
    if let Some(p) = &row.parent {
        return db.collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
            .find_one(doc!{"_id":&row.conversation_id,"user_id":&row.user_id,"guild_run_id":&p.run,"agent_id":&row.agent_id})
            .await?.ok_or_else(invalid);
    }
    chat::get(db, &row.user_id, &row.conversation_id).await
}

pub(super) async fn local(
    db: &Database,
    row: &Link,
    thread: &AssistantConversation,
) -> AppResult<()> {
    ready(db).await?;
    if !matches(row, thread)
        || !registration::enabled(db, &row.user_id).await?
        || registration::agent(db, &row.user_id, &row.agent_id)
            .await?
            .is_none()
        || db
            .collection::<Share>(guild_share::COLLECTION_NAME)
            .find_one(share_filter(row))
            .await?
            .is_none()
    {
        return Err(invalid());
    }
    let key = doc! {"_id":&row.credential_id,"user_id":&row.user_id,"is_active":true,
    "$or":[{"expires_at":null},{"expires_at":{"$gt":DateTime::now()}}]};
    let credential = doc! {"conversation_id":&row.conversation_id,"user_id":&row.user_id,
    "api_key_id":&row.credential_id};
    let mut source = doc! {"conversation_id":&row.conversation_id,"user_id":&row.user_id,
    "turn_id":&row.turn_id,"steering":null};
    if row.parent.is_some() {
        source.insert("role", "event");
    } else {
        source.extend(doc! {"role":"user","author":"owner"});
    }
    for (collection, filter) in [
        (crate::models::api_key::COLLECTION_NAME, key),
        (assistant_agent_credential::COLLECTION_NAME, credential),
        (assistant_message::COLLECTION_NAME, source),
    ] {
        if db
            .collection::<Document>(collection)
            .find_one(filter)
            .projection(doc! {"_id":1})
            .await?
            .is_none()
        {
            return Err(invalid());
        }
    }
    if let Some(d) = &row.destination
        && destination(db, &row.user_id, &d.origin).await?.binding_hash != d.binding_hash
    {
        return Err(invalid());
    }
    if row.parent.is_some() {
        parent(db, row).await?;
    }
    Ok(())
}

pub(super) async fn fence(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    thread: &AssistantConversation,
) -> AppResult<()> {
    local(db, row, thread).await?;
    erasure_admission::fence_in_session(db, &row.user_id, tx).await?;
    crate::services::org_membership_authority::fence_live_member(db, &row.user_id, tx).await?;
    let live_agent = doc! {"_id":&row.agent_id,"user_id":&row.user_id,"destroyed_at":null,
    "kind":{"$in":["nyxbot","specialist"]}};
    if db
        .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(live_agent, doc! {"$inc":{"channel_link_revision":1_i64}})
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(invalid());
    }
    if db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .update_one(share_filter(row), doc! {"$inc":{"work_revision":1_i64}})
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn parent(db: &Database, row: &Link) -> AppResult<Run> {
    let p = row.parent.as_ref().ok_or_else(invalid)?;
    let run=db.collection::<Run>(guild_run::COLLECTION_NAME).find_one(doc!{"_id":&p.run,
        "item":&p.item,"user_id":&row.user_id,"workspace_id":&row.workspace_id,"runtime_id":&row.runtime_id,
        "agent_id":&row.agent_id,"generation":row.generation,"active":true,"reason":null,"revoked":{"$ne":true},
        "conversation_id":&row.conversation_id,"$expr":{"$and":[{"$gt":["$lease_until","$$NOW"]},
        {"$gt":["$remote_until","$$NOW"]},{"$gt":["$deadline","$$NOW"]}]}}).await?.ok_or_else(deferred)?;
    if run.turn_id.as_ref() != Some(&row.turn_id)
        && !run.previous_turns.contains(&row.turn_id)
        && !run.child_turns.contains(&row.turn_id)
    {
        return Err(invalid());
    }
    Ok(run)
}

pub(super) struct Access {
    pub directory: Directory,
    pub client: Client,
    pub workspace: WorkspaceId,
    pub creator: AgentId,
    pub info: guild_client::contract::org::Workspace,
}
impl Access {
    pub async fn load(state: &AppState, row: &Link) -> AppResult<Self> {
        Self::connect(
            state,
            &row.user_id,
            &row.agent_id,
            &row.runtime_id,
            &row.workspace_id,
            &row.remote_id,
            &row.member_id,
        )
        .await
    }

    pub async fn for_share(state: &AppState, share: &Share) -> AppResult<Self> {
        Self::connect(
            state,
            &share.user_id,
            &share.agent_id,
            &share.runtime_id,
            &share.workspace_id,
            share.remote_id.as_deref().ok_or_else(invalid)?,
            &share.member_id,
        )
        .await
    }

    async fn connect(
        state: &AppState,
        owner: &str,
        agent: &str,
        runtime: &str,
        workspace: &str,
        remote: &str,
        member: &str,
    ) -> AppResult<Self> {
        if state
            .guild
            .as_ref()
            .is_none_or(|cfg| cfg.runtime_id != runtime)
        {
            return Err(invalid());
        }
        let directory = Directory::connect(state).await.map_err(|_| deferred())?;
        let workspace = WorkspaceId::try_from(workspace.to_owned()).map_err(|_| invalid())?;
        let creator = AgentId::try_from(remote.to_owned()).map_err(|_| invalid())?;
        let client = directory.client.as_agent(&creator);
        let b = directory
            .binding(workspace.clone(), owner)
            .await
            .map_err(|_| deferred())?
            .filter(|b| b.publish && b.member.as_str() == member)
            .ok_or_else(invalid)?;
        let access = Self {
            directory,
            workspace,
            creator,
            client,
            info: b.info,
        };
        let a = access
            .directory
            .client
            .get_agent(&access.workspace, &access.creator)
            .await
            .map_err(|e| access.error(e))?;
        if a.id != access.creator
            || a.external_id != agent
            || a.runtime_id.as_str() != runtime
            || !a.enabled
            || a.state != AgentState::Active
            || a.owner != AgentOwner::Member(b.member)
            || a.access != AgentAccess::Owner
        {
            return Err(invalid());
        }
        Ok(access)
    }

    pub fn error(&self, e: guild_client::Error) -> AppError {
        self.directory.rejected(&e);
        if worker::denied(&e) {
            invalid()
        } else {
            deferred()
        }
    }
    pub async fn target(&self, row: &Link) -> AppResult<bool> {
        let target = AgentId::try_from(row.target.clone()).map_err(|_| invalid())?;
        let a = self
            .directory
            .client
            .get_agent(&self.workspace, &target)
            .await
            .map_err(|e| self.error(e))?;
        if a.id != target
            || !a.enabled
            || a.state != AgentState::Active
            || !matches!(&a.owner,AgentOwner::Member(m) if m.as_str()==row.member_id)
        {
            return Err(invalid());
        }
        Ok(a.runtime_id.as_str() == row.runtime_id)
    }

    pub fn check(&self, row: &Link, item: &WorkItem) -> AppResult<()> {
        if item.workspace_id != self.workspace
            || item.created_by != Actor::Agent(self.creator.clone())
            || item.creator_ref.as_ref() != Some(&row.creator_ref)
            || item.originator.as_str() != row.member_id
            || row.item.as_ref().is_some_and(|i| i != item.id.as_str())
            || item.parent_id.as_ref().map(|i| i.as_str())
                != row.parent.as_ref().map(|p| p.item.as_str())
            || item.depth != row.parent.as_ref().map_or(0, |p| p.depth + 1)
            || item.root_id.as_str() != row.root.as_deref().unwrap_or(item.id.as_str())
            || item.follows_id.is_some()
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub async fn read(&self, row: &Link) -> AppResult<WorkItem> {
        let w = self
            .client
            .get_work_item(&self.workspace, row.item.as_deref().ok_or_else(invalid)?)
            .await
            .map_err(|e| self.error(e))?;
        self.check(row, &w)?;
        Ok(w)
    }
}

pub(super) async fn creator(
    db: &Database,
    thread: &AssistantConversation,
    requested: Option<&WorkspaceId>,
) -> AppResult<Share> {
    ready(db).await?;
    let id = thread.agent_id.as_deref().ok_or_else(invalid)?;
    let agent = registration::agent(db, &thread.user_id, id)
        .await?
        .ok_or_else(invalid)?;
    let share = if super::super::execution_thread(thread) {
        // Bind before directory or target reads, even for a caller with a
        // second valid consent and identical remote identifiers.
        worker::execution_share(db, thread, requested).await?
    } else {
        if super::super::requires_authority(thread) || thread.guild_continuation.is_some() {
            return Err(invalid());
        }
        let mut filter = doc! {"user_id":&thread.user_id,"agent_id":id,"desired":true};
        if let Some(ws) = requested {
            filter.insert("workspace_id", ws.as_str());
        }
        let mut choices = db
            .collection::<Share>(guild_share::COLLECTION_NAME)
            .find(filter)
            .limit(2)
            .await?;
        use futures::TryStreamExt;
        let selected = choices.try_next().await?.ok_or_else(invalid)?;
        if choices.try_next().await?.is_some() {
            return Err(AppError::BadRequest(
                "Choose which workspace to use.".into(),
            ));
        }
        selected
    };
    if agent.kind == AgentKind::Specialist && share.tools != Tools::ReadAndCreate {
        return Err(invalid());
    }
    Ok(share)
}
