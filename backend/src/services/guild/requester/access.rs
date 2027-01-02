use super::super::assignment::{self, Refusal};
use super::*;
use crate::models::{
    assistant_agent::AgentKind, assistant_agent_credential, assistant_message, nyxbot_channel,
};
use guild_client::contract::runtime::{Agent, AgentOwner, AgentState, StartFor};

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

pub(in crate::services::guild) fn private(thread: &AssistantConversation, worker: bool) -> bool {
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

fn channel_fields() -> Document {
    doc! {"binding_id":1,"channel_bot_id":1,"agent_id":1,"follow_binding_generation":1,
    "route_id":1,"owner_sender_ids":1,"transport":1,"route_api_key_id":1}
}

fn chat_fields() -> Document {
    doc! {"platform_chat_id":1,"platform_thread_id":1,"telegram_topic":1,
    "agent_id":1,"execution_policy_revision":1,"conversation_id":1}
}

fn route_hash(channel: Document, chat: Document) -> AppResult<String> {
    let bytes = serde_json::to_string(&(channel, chat)).map_err(|_| invalid())?;
    Ok(digest(&bytes))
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
        .projection(channel_fields())
        .await?.ok_or_else(invalid)?;
    let binding=db.collection::<Document>(nyxbot_channel::THREADS_COLLECTION_NAME)
        .find_one(doc!{"channel_id":&origin.nyxbot_channel_id,"user_id":owner,"partition":&origin.partition,"owner_chat":true,"kind":"private"})
        .projection(chat_fields())
        .await?.ok_or_else(invalid)?;
    Ok(Destination {
        origin: origin.clone(),
        binding_hash: route_hash(channel, binding)?,
    })
}

pub(crate) async fn scheduled_destination(
    db: &Database,
    owner: &str,
    chat_id: &str,
) -> AppResult<String> {
    let mut fields = chat_fields();
    fields.extend(doc! {"channel_id":1,"partition":1});
    let chat = db
        .collection::<Document>(nyxbot_channel::THREADS_COLLECTION_NAME)
        .find_one(doc! {
            "_id":chat_id, "user_id":owner, "owner_chat":true, "kind":"private",
            "record_scope":{"$ne":"platform_thread"}
        })
        .projection(fields)
        .await?
        .ok_or_else(invalid)?;
    let channel_id = chat.get_str("channel_id").map_err(|_| invalid())?;
    let mut fields = channel_fields();
    fields.insert("platform", 1);
    let channel = db
        .collection::<Document>(nyxbot_channel::COLLECTION_NAME)
        .find_one(doc! {
            "_id":channel_id, "user_id":owner, "status":"active",
            "bot_owner_id":null, "org_specialist":null
        })
        .projection(fields)
        .await?
        .ok_or_else(invalid)?;
    route_hash(channel, chat)
}

pub(super) fn share_filter(row: &Link) -> Document {
    let mut filter = doc! {"user_id":&row.user_id,"agent_id":&row.agent_id,"generation":row.generation,"remote_id":&row.remote_id,
    "member_id":&row.member_id,"workspace_id":&row.workspace_id,"runtime_id":&row.runtime_id,
    "desired":true,"status":"active","observed_generation":row.generation,"tools":"read_and_create"};
    super::super::organization::select(row.owner_kind, &mut filter);
    filter
}

// Read publication state and the binding together. A refresh may finish
// between two reads, and is never authority to deliver the pending content.
async fn current(db: &Database, row: &Link, usage: Usage) -> AppResult<Share> {
    let mut filter = share_filter(row);
    filter.remove("observed_generation");
    filter.insert(
        "status",
        doc! {"$in":["active","pending","retrying","disabled"]},
    );
    filter.insert("ended_generation", doc! {"$ne":row.generation});
    let share = db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(filter)
        .await?
        .ok_or_else(invalid)?;
    if share.status != guild_share::Status::Active
        && !(usage == Usage::Notice
            && share.status == guild_share::Status::Disabled
            && share.may_be_live)
    {
        return Err(deferred());
    }
    if share.observed_generation != Some(row.generation) {
        return Err(invalid());
    }
    Ok(share)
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

// A switch stops generation. It does not withdraw the person's access
// to an already linked result. Never use this exception for held work.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Usage {
    Act,
    Notice,
}

impl Usage {
    pub(super) fn delivery(row: &Link) -> Self {
        if row.parent.is_none() && row.owner_kind.is_person() && row.phase == "linked" {
            Self::Notice
        } else {
            Self::Act
        }
    }
}

pub(super) async fn local(
    db: &Database,
    row: &Link,
    thread: &AssistantConversation,
) -> AppResult<()> {
    local_for(db, row, thread, Usage::Act).await
}

pub(super) async fn local_for(
    db: &Database,
    row: &Link,
    thread: &AssistantConversation,
    usage: Usage,
) -> AppResult<()> {
    ready(db).await?;
    if !matches(row, thread)
        || (!row.owner_kind.is_person()
            && (row.parent.is_none()
                || row.destination.is_some()
                // Child work inherits an originator. A message uses its held edge.
                || (row.communication.is_none() && row.originator.is_none())))
    {
        return Err(invalid());
    }
    let share = current(db, row, usage).await?;
    if !super::super::organization::eligible(db, &share).await? {
        return Err(invalid());
    }
    let key = doc! {"_id":&row.credential_id,"user_id":&row.user_id,"is_active":true,
    "$or":[{"expires_at":null},{"expires_at":{"$gt":DateTime::now()}}]};
    let credential = doc! {"conversation_id":&row.conversation_id,"user_id":&row.user_id,
    "api_key_id":&row.credential_id};
    let mut source = doc! {"conversation_id":&row.conversation_id,"user_id":&row.user_id,
    "turn_id":&row.turn_id,"steering":null};
    if row.parent.is_some() || row.source_event {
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
    fence_for(db, tx, row, thread, Usage::Act).await
}

pub(super) async fn fence_for(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    thread: &AssistantConversation,
    usage: Usage,
) -> AppResult<()> {
    local_for(db, row, thread, usage).await?;
    erasure_admission::fence_in_session(db, &row.user_id, tx).await?;
    if row.owner_kind.is_person() {
        crate::services::org_membership_authority::fence_live_member(db, &row.user_id, tx).await?;
    } else {
        crate::services::org_membership_authority::fence_org(db, &row.user_id, tx).await?;
    }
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
    let mut filter = share_filter(row);
    if usage == Usage::Notice {
        filter.insert("status", doc! {"$in":["active","disabled"]});
        filter.insert("may_be_live", true);
        filter.insert("ended_generation", doc! {"$ne":row.generation});
    }
    if db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .update_one(filter, doc! {"$inc":{"work_revision":1_i64}})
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
        {"$gt":["$remote_until","$$NOW"]},worker::before_deadline()]}}).await?.ok_or_else(deferred)?;
    if run.owner_kind != row.owner_kind {
        return Err(invalid());
    }
    if run.turn_id.as_ref() != Some(&row.turn_id)
        && !run.previous_turns.contains(&row.turn_id)
        && !run.child_turns.contains(&row.turn_id)
    {
        return Err(invalid());
    }
    Ok(run)
}

pub(super) struct Target {
    pub agent: Agent,
    pub wait: Option<&'static str>,
}

pub(super) enum TargetError {
    Refused(Refusal),
    Retry(Duration),
}

impl From<TargetError> for AppError {
    fn from(e: TargetError) -> Self {
        match e {
            TargetError::Refused(r) => AppError::ValidationError(r.message().into()),
            TargetError::Retry(_) => AppError::ValidationError(
                "Could not check whether this agent can take the work. Try again later.".into(),
            ),
        }
    }
}

fn directory_error(e: super::super::directory::DirectoryError) -> AppError {
    use super::super::directory::DirectoryError;
    match e {
        DirectoryError::Retry(after) if !after.is_zero() => AppError::RateLimitedWithRetry {
            retry_after: after.as_secs(),
        },
        // A failed directory read says nothing about the owner's membership.
        // Only an authoritative binding result can establish disconnection.
        _ => deferred(),
    }
}

pub(super) struct Access {
    pub share: Share,
    pub notice_only: bool,
    pub directory: Directory,
    pub client: Client,
    pub workspace: WorkspaceId,
    pub creator: AgentId,
    pub giver: AgentOwner,
    pub shared_targets: bool,
    pub names: super::super::owners::Names,
    pub profiles: std::sync::Mutex<std::collections::HashMap<String, contacts::Label>>,
    mode: Option<crate::models::assistant_settings::AccessMode>,
    pub info: guild_client::contract::org::Workspace,
}
pub(in crate::services::guild) fn department_member(
    d: &guild_client::contract::org::Department,
    agent: &AgentId,
) -> bool {
    d.state == guild_client::contract::org::Lifecycle::Active
        && (d.leader.as_ref().and_then(|l| l.agent()) == Some(agent)
            || d.members
                .iter()
                .any(|p| matches!(p, Party::Agent(id) if id == agent)))
}

impl Access {
    pub async fn load(state: &AppState, row: &Link) -> AppResult<Self> {
        Self::read_link(state, row, false, Usage::Act).await
    }

    pub async fn delivery(state: &AppState, row: &Link, labels: bool) -> AppResult<Self> {
        Self::read_link(state, row, labels, Usage::delivery(row)).await
    }

    async fn read_link(
        state: &AppState,
        row: &Link,
        labels: bool,
        usage: Usage,
    ) -> AppResult<Self> {
        let share = current(&state.db, row, usage).await?;
        Self::resolve_for(
            state,
            &share,
            labels,
            usage,
            row.parent.is_some() && matches!(row.phase.as_str(), "linked" | "ended"),
        )
        .await
    }

    pub async fn for_share(state: &AppState, share: &Share) -> AppResult<Self> {
        Self::resolve(state, share, false).await
    }

    pub async fn resolve(state: &AppState, share: &Share, labels: bool) -> AppResult<Self> {
        Self::resolve_for(state, share, labels, Usage::Act, false).await
    }

    async fn resolve_for(
        state: &AppState,
        share: &Share,
        labels: bool,
        usage: Usage,
        child_return: bool,
    ) -> AppResult<Self> {
        if share.organization.is_some()
            && !super::super::organization::eligible(&state.db, share).await?
        {
            return Err(invalid());
        }
        let owner = &share.user_id;
        let remote = share.remote_id.as_deref().ok_or_else(invalid)?;
        let runtime = share.runtime_id.as_str();
        let workspace = share.workspace_id.as_str();
        let shared_targets = registration::assignment_ready(&state.db).await?;
        if state
            .guild
            .as_ref()
            .is_none_or(|cfg| cfg.runtime_id != runtime)
        {
            return Err(invalid());
        }
        let directory = Directory::connect(state).await.map_err(directory_error)?;
        let workspace = WorkspaceId::try_from(workspace.to_owned()).map_err(|_| invalid())?;
        let creator = AgentId::try_from(remote.to_owned()).map_err(|_| invalid())?;
        let client = directory.client.as_agent(&creator);
        let mut b = directory
            .lookup(workspace.clone(), owner, share.owner_kind(), labels)
            .await
            .map_err(directory_error)?
            .filter(|b| b.publish && b.matches(share))
            .ok_or_else(invalid)?;
        if labels {
            if share.organization.is_some() {
                b.names.own_organization(&state.db, owner).await;
            } else {
                b.names.organization(&state.db, owner, &b.info.owner).await;
            }
        }
        let mut access = Self {
            share: share.clone(),
            notice_only: false,
            names: b.names,
            profiles: Default::default(),
            directory,
            workspace,
            creator,
            client,
            info: b.info,
            giver: b.owner.clone(),
            shared_targets,
            mode: share.organization.as_ref().map(|consent| consent.mode),
        };
        if !access.creator_active().await? {
            if child_return {
                // The held parent keeps the receipt until it can resume.
                return Err(AppError::RateLimitedWithRetry {
                    retry_after: limits::SYNC_SWEEP.as_secs(),
                });
            }
            if usage != Usage::Notice {
                return Err(invalid());
            }
            access.notice_only = true;
        } else if share.status == guild_share::Status::Disabled {
            // Wait for publication of the newly enabled agent.
            return Err(deferred());
        }
        Ok(access)
    }

    pub async fn creator_active(&self) -> AppResult<bool> {
        let a = self
            .directory
            .client
            .get_agent(&self.workspace, &self.creator, &Default::default())
            .await
            .map_err(|e| self.error(e))?;
        if a.id != self.creator
            || a.external_id != self.share.agent_id
            || a.runtime_id.as_str() != self.share.runtime_id
            || !matches!(a.state, AgentState::Active | AgentState::Paused)
            || a.owner != self.giver
            || a.access != assignment::remote(self.share.access)
        {
            return Err(invalid());
        }
        Ok(a.enabled && a.state == AgentState::Active)
    }

    pub async fn mode(
        &self,
        db: &Database,
        row: &Link,
    ) -> AppResult<crate::models::assistant_settings::AccessMode> {
        match self.mode {
            Some(mode) => Ok(mode),
            None => {
                crate::services::assistant_acknowledgement_service::effective_mode_for_agent(
                    db,
                    &row.user_id,
                    &row.agent_id,
                )
                .await
            }
        }
    }

    pub fn error(&self, e: guild_client::Error) -> AppError {
        let error = self.directory.rejected(&e);
        if worker::denied(&e) {
            invalid()
        } else {
            directory_error(error)
        }
    }
    pub fn label(
        &self,
        owner: &AgentOwner,
        prefix: &str,
        name: &str,
    ) -> Option<crate::models::assistant_message::WorkspaceAgentLabel> {
        super::super::owners::reference(&self.workspace, &self.giver, owner, prefix, name)
    }

    pub fn allowed(&self, target: &Agent) -> Result<(), Refusal> {
        if !self.shared_targets && target.owner != self.giver {
            return Err(Refusal::Unavailable);
        }
        assignment::check(target)
    }

    fn target_error(&self, e: guild_client::Error) -> TargetError {
        if let Some(delay) = self.directory.retry_after(&e) {
            TargetError::Retry(delay)
        } else if matches!(&e, guild_client::Error::Refused(r) if matches!(r.problem.status, 403 | 404))
        {
            // Only a definite refusal from the service settles the target.
            TargetError::Refused(Refusal::Unavailable)
        } else {
            TargetError::Retry(Duration::ZERO)
        }
    }

    pub async fn department(
        &self,
        id: &guild_client::contract::ids::DepartmentId,
        agent: &AgentId,
    ) -> Result<String, TargetError> {
        let d = self
            .client
            .get_department(&self.workspace, id)
            .await
            .map_err(|e| self.target_error(e))?;
        if d.id != *id || !department_member(&d, agent) {
            return Err(TargetError::Refused(Refusal::Unavailable));
        }
        Ok(goals::facts::text(&d.name, 100))
    }

    pub async fn eligible_target(
        &self,
        target: &AgentId,
        work: StartFor,
    ) -> Result<Target, TargetError> {
        let agent = Box::pin(assignment::target(
            &self.client,
            &self.workspace,
            work,
            target,
        ))
        .await
        .map_err(|e| self.target_error(e))?
        .ok_or(TargetError::Retry(Duration::ZERO))?;
        self.allowed(&agent).map_err(TargetError::Refused)?;
        Ok(Target {
            wait: assignment::wait(&agent),
            agent,
        })
    }

    pub async fn target(&self, row: &Link) -> Result<Target, TargetError> {
        let target = AgentId::try_from(row.target.clone())
            .map_err(|_| TargetError::Refused(Refusal::Unavailable))?;
        let work = match &row.parent {
            Some(p) => StartFor::WorkItem(
                p.item
                    .clone()
                    .try_into()
                    .map_err(|_| TargetError::Refused(Refusal::Unavailable))?,
            ),
            None => StartFor::New,
        };
        Box::pin(self.eligible_target(&target, work)).await
    }

    /// A caller cannot select a different beneficiary by changing the work id.
    pub async fn start_for(
        &self,
        db: &Database,
        share: &Share,
        authority: Option<&super::super::Authority>,
    ) -> AppResult<StartFor> {
        match authority {
            None | Some(super::super::Authority::Report) => Ok(StartFor::New),
            Some(super::super::Authority::Worker(m)) => {
                let mut filter = worker::live(&m.run_id, m.worker_epoch, m.share_generation);
                filter.extend(doc!{"workspace_id":&share.workspace_id,"user_id":&share.user_id,"agent_id":&share.agent_id});
                let run = db
                    .collection::<Run>(guild_run::COLLECTION_NAME)
                    .find_one(filter)
                    .await?
                    .ok_or_else(invalid)?;
                Ok(StartFor::WorkItem(
                    run.item.try_into().map_err(|_| invalid())?,
                ))
            }
        }
    }

    pub fn check(&self, row: &Link, item: &WorkItem) -> AppResult<()> {
        if item.workspace_id != self.workspace
            || item.created_by != Actor::Agent(self.creator.clone())
        {
            return Err(invalid());
        }
        check_item(row, item)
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

pub(super) fn check_item(row: &Link, item: &WorkItem) -> AppResult<()> {
    if item.workspace_id.as_str() != row.workspace_id
        || !matches!(&item.created_by,Actor::Agent(agent) if agent.as_str()==row.remote_id)
        || item.creator_ref.as_ref() != Some(&row.creator_ref)
        || item.originator.as_str() != row.originator.as_deref().unwrap_or(&row.member_id)
        || row.item.as_ref().is_some_and(|i| i != item.id.as_str())
        || item.parent_id.as_ref().map(|i| i.as_str())
            != row.parent.as_ref().map(|p| p.item.as_str())
        || item.depth != row.parent.as_ref().map_or(0, |p| p.depth + 1)
        || item.root_id.as_str() != row.root.as_deref().unwrap_or(item.id.as_str())
        || item.follows_id.as_ref().map(|w| w.as_str()) != row.follows_id.as_deref()
    {
        return Err(invalid());
    }
    Ok(())
}

/// W20. A steering receipt belongs to this turn too. Never let a model
/// choose between two causes or pick a different workspace for a follow-up.
pub(super) fn cause(thread: &AssistantConversation) -> AppResult<Option<&Input>> {
    let turn = thread.active_turn.as_ref().ok_or_else(invalid)?;
    let Some(mark) = thread.guild_continuation.as_ref() else {
        if turn.events.iter().any(|e| e.guild_input.is_some()) || turn.origin == TurnOrigin::Event {
            return Err(invalid());
        }
        return Ok(None);
    };
    let mut inputs = turn.events.iter().filter_map(|e| e.guild_input.as_deref());
    let last = inputs.next_back().ok_or_else(invalid)?;
    if last.work_item_id.is_empty()
        || last.work_item_id != mark.work_item_id
        || last.receipt_id != mark.receipt_id
        || inputs.any(|i| i.work_item_id != last.work_item_id || i.source_id != last.source_id)
    {
        return Err(invalid());
    }
    Ok(Some(last))
}

/// Recheck the line under the same conversation fence as the reservation.
/// Steering between preparation and the write must not change the cause.
pub(super) fn same_line(
    expected: &AssistantConversation,
    live: &AssistantConversation,
) -> AppResult<()> {
    if expected.guild_continuation != live.guild_continuation {
        return Err(invalid());
    }
    if live
        .active_turn
        .as_ref()
        .is_some_and(|t| t.events.iter().any(|e| e.guild_input.is_some()))
    {
        cause(live)?;
    }
    Ok(())
}

pub(super) async fn source(db: &Database, thread: &AssistantConversation) -> AppResult<Link> {
    let i = cause(thread)?.ok_or_else(invalid)?;
    if !live(db).await? {
        return Err(invalid());
    }
    check_turn(db, thread).await?;
    let row = links(db)
        .find_one(
            doc! {"_id":&i.source_id,"user_id":&thread.user_id,"parent":null,
            "item":&i.work_item_id,"communication":null},
        )
        .await?
        .ok_or_else(invalid)?;
    if !matches(&row, thread)
        || !i.creator.as_ref().is_some_and(|c| {
            c.creator_ref == row.creator_ref
                && c.conversation_id == thread.id
                && c.turn_id == row.turn_id
        })
    {
        return Err(invalid());
    }
    Ok(row)
}

pub(super) async fn creator(
    db: &Database,
    thread: &AssistantConversation,
    requested: Option<&WorkspaceId>,
) -> AppResult<Share> {
    ready(db).await?;
    let id = thread.agent_id.as_deref().ok_or_else(invalid)?;
    let share = if super::super::execution_thread(thread) {
        // Bind before directory or target reads, even for a caller with a
        // second valid consent and identical remote identifiers.
        worker::execution_share(db, thread, requested).await?
    } else {
        if super::super::requires_authority(thread) && cause(thread)?.is_none() {
            return Err(invalid());
        }
        let mut filter =
            doc! {"user_id":&thread.user_id,"agent_id":id,"desired":true,"organization":null};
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
    let specialist = if share.organization.is_some() {
        true
    } else {
        registration::agent(db, &thread.user_id, id)
            .await?
            .ok_or_else(invalid)?
            .kind
            == AgentKind::Specialist
    };
    if specialist && share.tools != Tools::ReadAndCreate {
        return Err(invalid());
    }
    Ok(share)
}
