//! Group chats (Grok-Bot style): the owner plus several of their agents in
//! one transcript. A user message goes to its picked recipients, else the
//! members it @mentions, else the sender's sticky last recipients, else the
//! lead; members hand work to each other by @mentioning them in replies,
//! bounded per user message. Every member speaks through its own hidden
//! member thread, so it keeps its own key, grants and memory. Starting turns
//! lives in `handlers::assistant_group`; this module owns the durable state.
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, doc},
    options::ReturnDocument,
};
use uuid::Uuid;

/// The owner's sticky recipient selection for later unaddressed messages.
pub async fn persist_last_recipients(
    db: &Database,
    owner: &str,
    group_id: &str,
    ids: &[String],
) -> AppResult<()> {
    db.collection::<AssistantGroup>(GROUPS)
        .update_one(
            doc! {"_id": group_id, "user_id": owner},
            doc! {"$set": {"last_recipient_ids": ids}},
        )
        .await?;
    Ok(())
}

/// An explicit recipient selection from the composer pills: deduplicated in
/// order, 1 to `MAX_MEMBERS` ids, each a live (not destroyed) member.
pub fn explicit_recipients(ids: &[String], live: &[AssistantAgent]) -> AppResult<Vec<String>> {
    let mut selected: Vec<String> = Vec::new();
    for id in ids {
        if !selected.contains(id) {
            selected.push(id.clone());
        }
    }
    if selected.is_empty()
        || selected.len() > MAX_MEMBERS
        || selected
            .iter()
            .any(|id| !live.iter().any(|member| member.id == *id))
    {
        return Err(AppError::ValidationError(format!(
            "Choose 1 to {MAX_MEMBERS} current group members as recipients"
        )));
    }
    Ok(selected)
}

/// The recipients an unaddressed message goes to, as the composer previews
/// them: the sticky selection's live members, else the lead while it is live.
pub fn default_recipients(sticky: &[String], live_ids: &[String], lead: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in sticky {
        if live_ids.contains(id) && !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    if ids.is_empty() && live_ids.iter().any(|id| id == lead) {
        ids.push(lead.to_owned());
    }
    ids
}

pub async fn pending_thread_actions(
    db: &Database,
    thread_ids: &[String],
) -> AppResult<Vec<crate::models::assistant_acknowledgement::AssistantAcknowledgement>> {
    use crate::models::assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME};
    Ok(db.collection::<AssistantAcknowledgement>(COLLECTION_NAME).find(doc! {"conversation_id":{"$in":thread_ids},"kind":"action","status":"pending","decider":"user","expires_at":{"$gt":bson::DateTime::now()}}).await?.try_collect().await?)
}

pub async fn pending_group_approvals(
    db: &Database,
    group_id: &str,
) -> AppResult<Vec<crate::models::approval_request::ApprovalRequest>> {
    Ok(db.collection::<crate::models::approval_request::ApprovalRequest>(crate::models::approval_request::COLLECTION_NAME).find(doc! {"assistant_group.group_id":group_id,"status":"pending","expires_at":{"$gt":bson::DateTime::now()}}).limit(100).await?.try_collect().await?)
}

use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_agent::AssistantAgent,
        assistant_conversation::{AssistantConversation, COLLECTION_NAME as CONVERSATIONS},
        assistant_group::{
            AssistantGroup, COLLECTION_NAME as GROUPS, FOLLOWER_TTL_HOURS, GroupFollower,
            GroupMessage, MAX_FOLLOWERS, MAX_MEMBERS, MAX_NAME_CHARS,
            MESSAGES_COLLECTION_NAME as MESSAGES,
        },
    },
    services::{
        api_key_mutation_service as transactions,
        assistant_nyxagent::{self as engine, excerpt, identifier, live_turn},
        assistant_team_service as team,
    },
};
use mongodb::ClientSession;

/// Transcript budget handed to a member per turn.
const TRANSCRIPT_CHARS: usize = 12_000;
const TRANSCRIPT_MESSAGES: i64 = 60;

/// Shared authority is confined to private chats and the recipient's own
/// single-person crews. This check is also used when minting/revalidating keys.
pub fn check_shared_surface(row: &AssistantConversation) -> AppResult<()> {
    if row.automation_thread
        || row.platform_thread.is_some()
        || row.channel.is_some()
        || row.reply_channel.is_some()
        || row.guest_turn
        || row.group_request_id.is_some()
        || row.voice_parent_conversation_id.is_some()
    {
        return Err(AppError::ValidationError(
            "Shared agents support private chats and personal crews only; organization groups, automation and platform/channel threads are unavailable".into()
        ));
    }
    Ok(())
}

pub(crate) async fn fence_shared_group(
    db: &Database,
    row: &AssistantConversation,
    session: &mut ClientSession,
) -> AppResult<()> {
    let Some(id) = row.group_id.as_deref() else {
        return Ok(());
    };
    let result = db
        .collection::<AssistantGroup>(GROUPS)
        .update_one(
            doc! {"_id": id, "user_id": &row.user_id, "created_by_user_id": null, "collaboration": null,
            "member_agent_ids": row.agent_id.as_deref().unwrap_or_default(),
            "participant_user_ids": {"$not": {"$elemMatch": {"$ne": &row.user_id}}}},
            doc! {"$set": {"updated_at": bson::DateTime::now()}},
        )
        .session(&mut *session)
        .await?;
    if result.matched_count != 1 {
        return Err(AppError::ValidationError(
            "Shared agents require membership in your own personal crew".into(),
        ));
    }
    Ok(())
}

/// Personal crew admission and credential minting serialize with roster edits.
/// Shared crews already use the stricter fence above; this also covers owned
/// and org-owned agents participating in a person's legacy crew.
pub(crate) async fn fence_member_thread(
    db: &Database,
    row: &AssistantConversation,
    session: &mut ClientSession,
) -> AppResult<()> {
    let Some(id) = row.group_id.as_deref() else {
        return Ok(());
    };
    if row.collaboration.is_some() {
        return Ok(());
    }
    let group = db
        .collection::<AssistantGroup>(GROUPS)
        .find_one(doc! {"_id":id})
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    if super::org_group_service::is_org(&group) {
        return Ok(());
    }
    let result = db
        .collection::<AssistantGroup>(GROUPS)
        .update_one(
            doc! {"_id":id,"user_id":&row.user_id,"created_by_user_id":null,"collaboration":null,
            "member_agent_ids":row.agent_id.as_deref().unwrap_or_default()},
            doc! {"$inc":{"member_thread_fence":1_i64}},
        )
        .session(session)
        .await?;
    if result.matched_count != 1 {
        return Err(not_found());
    }
    Ok(())
}

fn not_found() -> AppError {
    AppError::NotFound("Group not found".into())
}

pub fn valid_id(id: &str) -> bool {
    id.strip_prefix("nyxg-")
        .is_some_and(|rest| rest.len() == 32 && rest.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn owner_filter(owner: &str, id: &str) -> AppResult<bson::Document> {
    if !valid_id(id) {
        return Err(not_found());
    }
    Ok(doc! {"_id": id, "user_id": owner, "collaboration": null})
}

/// Resolve and check members: live agents of this owner, unique, bounded.
async fn resolve_members(
    db: &Database,
    owner: &str,
    ids: &[String],
) -> AppResult<Vec<AssistantAgent>> {
    let mut members: Vec<AssistantAgent> = Vec::new();
    for id in ids {
        let id = id.trim();
        if members.iter().any(|member| member.id == id) {
            continue;
        }
        let agent = team::agent(db, owner, id)
            .await
            .map_err(|_| AppError::ValidationError("Unknown agent in member_agent_ids".into()))?;
        super::org_agent_service::require_use(db, owner, &agent).await?;
        if agent.destroyed_at.is_some() {
            return Err(AppError::Conflict(format!(
                "Agent {} was destroyed",
                identifier(&agent.name)
            )));
        }
        members.push(agent);
    }
    if members.is_empty() || members.len() > MAX_MEMBERS {
        return Err(AppError::ValidationError(format!(
            "A group has 1 to {MAX_MEMBERS} agents"
        )));
    }
    Ok(members)
}

fn lead_of(members: &[AssistantAgent]) -> String {
    members
        .iter()
        .find(|member| member.is_nyxbot())
        .unwrap_or(&members[0])
        .id
        .clone()
}

fn valid_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(AppError::ValidationError(format!(
            "A group name has 1 to {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

fn names(members: &[AssistantAgent]) -> String {
    members
        .iter()
        .map(|member| identifier(&member.name))
        .collect::<Vec<_>>()
        .join(", ")
}

pub async fn create(
    db: &Database,
    owner: &str,
    name: &str,
    member_ids: &[String],
    created_by: &'static str,
) -> AppResult<AssistantGroup> {
    let name = valid_name(name)?;
    let members = resolve_members(db, owner, member_ids).await?;
    let now = Utc::now();
    let group = AssistantGroup {
        pending_eligibility_revisions: Default::default(),
        pending_org_use_revisions: Default::default(),
        collaboration: None,
        id: format!("nyxg-{}", Uuid::new_v4().simple()),
        user_id: owner.into(),
        participant_user_ids: Vec::new(),
        created_by_user_id: None,
        name,
        member_agent_ids: members.iter().map(|member| member.id.clone()).collect(),
        lead_agent_id: lead_of(&members),
        last_recipient_ids: Vec::new(),
        last_recipient_ids_by_actor: std::collections::HashMap::new(),
        created_by: created_by.into(),
        message_count: 0,
        pending_agent_ids: Vec::new(),
        hops_remaining: handoff_budget(db, owner).await?,
        followers: Vec::new(),
        pending_checked_at: None,
        last_message_at: None,
        created_at: now,
        updated_at: now,
    };
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .await?;
    let result: AppResult<()> = async {
        super::erasure_admission::fence_in_session(db, owner, &mut session).await?;
        db.collection::<AssistantGroup>(GROUPS)
            .insert_one(&group)
            .session(&mut session)
            .await?;
        Ok(())
    }
    .await;
    super::org_membership_authority::finish(session, result).await?;
    append(
        db,
        owner,
        &group.id,
        "notice",
        None,
        &format!("Group created with {}.", names(&members)),
        Vec::new(),
    )
    .await?;
    get(db, owner, &group.id).await
}

pub async fn get(db: &Database, owner: &str, id: &str) -> AppResult<AssistantGroup> {
    db.collection::<AssistantGroup>(GROUPS)
        .find_one(owner_filter(owner, id)?)
        .await?
        .ok_or_else(not_found)
}

pub(crate) async fn get_for_automation_dispatch(
    db: &Database,
    owner: &str,
    id: &str,
) -> AppResult<AssistantGroup> {
    use super::{assistant_notification_service as notifications, feature_flag_service as flags};
    use crate::models::{feature_flag_override, org_membership};

    if !super::security_readiness_service::turn_restart_enrollment_ready()
        || notifications::has_admission_features(db, owner)
    {
        return get(db, owner, id).await;
    }
    #[derive(serde::Deserialize)]
    struct MembershipRole {
        org_user_id: String,
        role: org_membership::OrgRole,
    }
    #[derive(serde::Deserialize)]
    struct DispatchGroup {
        group: AssistantGroup,
        roles: Vec<MembershipRole>,
        overrides: Vec<feature_flag_override::FeatureFlagOverride>,
    }
    let keys = [notifications::FLAG_KEY, flags::TURN_HANDOFF_FLAG_KEY];
    let target_keys: Vec<_> = [bson::Bson::Null, owner.into()]
        .into_iter()
        .chain(org_membership::OrgRole::ALL.map(|role| role.as_str().into()))
        .collect();
    let found = db
        .collection::<AssistantGroup>(GROUPS)
        .aggregate([
            doc! {"$match": owner_filter(owner, id)?},
            doc! {"$replaceWith": {"group": "$$ROOT"}},
            doc! {"$lookup": {"from": org_membership::COLLECTION_NAME, "pipeline": [
                {"$match": {"member_user_id": owner, "revoked_at": null}},
                {"$project": {"_id": 0, "org_user_id": 1, "role": 1}}
            ], "as": "roles"}},
            doc! {"$lookup": {"from": feature_flag_override::COLLECTION_NAME,
            "let": {"scopes": {"$concatArrays": [[null], "$roles.org_user_id"]}},
            "pipeline": [{"$match": {"flag_key": {"$in": keys.to_vec()}, "definition_id": null,
                "target_key": {"$in": target_keys},
                "$expr": {"$in": [{"$ifNull": ["$org_user_id", null]}, "$$scopes"]}
            }}], "as": "overrides"}},
        ])
        .with_type::<DispatchGroup>()
        .await?
        .try_next()
        .await?
        .ok_or_else(not_found)?;
    let roles: Vec<_> = found
        .roles
        .into_iter()
        .map(|row| (row.org_user_id, row.role))
        .collect();
    let (org, platform): (Vec<_>, Vec<_>) = found
        .overrides
        .into_iter()
        .partition(|row| row.org_user_id.is_some());
    let features = flags::resolve_personal_definitions(
        flags::FEATURE_FLAGS
            .iter()
            .filter(|flag| keys.contains(&flag.key))
            .map(|flag| (flag.key, flag.default_enabled, None)),
        &platform,
        &org,
        &roles,
        owner,
    );
    notifications::cache_features(db, owner, &features);
    Ok(found.group)
}

/// Find a group by ID or (case-insensitive) name, for agent tools.
pub async fn find(db: &Database, owner: &str, reference: &str) -> AppResult<AssistantGroup> {
    let reference = reference.trim();
    if valid_id(reference) {
        return get(db, owner, reference).await;
    }
    list(db, owner)
        .await?
        .into_iter()
        .find(|group| group.name.eq_ignore_ascii_case(reference))
        .ok_or_else(not_found)
}

pub async fn list(db: &Database, owner: &str) -> AppResult<Vec<AssistantGroup>> {
    Ok(db
        .collection::<AssistantGroup>(GROUPS)
        .find(doc! {"user_id": owner, "collaboration": null})
        .sort(doc! {"updated_at": -1})
        .limit(100)
        .await?
        .try_collect()
        .await?)
}

/// A stored member is not execution authority. Keep unavailable members visible
/// so losing a share never silently changes the meaning of an addressed message.
#[derive(Clone)]
pub struct Member {
    pub member_use: crate::models::org_membership::MemberUse,
    pub agent: AssistantAgent,
    pub available: bool,
    /// A specialist owned by another person, even after its share is revoked.
    /// Organization ownership is never personal sharing. This is not authority.
    pub shared: bool,
    pub owner_name: Option<String>,
}

impl std::ops::Deref for Member {
    type Target = AssistantAgent;
    fn deref(&self) -> &Self::Target {
        &self.agent
    }
}

/// Members in group order, including destroyed/revoked members. Only public
/// profile fields may be returned to the caller; `available` is request-local.
pub async fn members(db: &Database, owner: &str, group: &AssistantGroup) -> AppResult<Vec<Member>> {
    super::assistant_group_kind::require_legacy(group)?;
    let agents: Vec<AssistantAgent> = db
        .collection(crate::models::assistant_agent::COLLECTION_NAME)
        .find(doc! {"_id": {"$in": &group.member_agent_ids}})
        .await?
        .try_collect()
        .await?;
    let foreign_owners: Vec<_> = agents
        .iter()
        .filter(|a| a.user_id != owner)
        .map(|a| &a.user_id)
        .collect();
    let people: Vec<crate::models::user::User> = if foreign_owners.is_empty() {
        Vec::new()
    } else {
        // Retain owner type after deactivation: an unavailable organization
        // member must never be mistaken for a revoked personal share.
        db.collection(crate::models::user::COLLECTION_NAME)
            .find(doc! {"_id": {"$in": foreign_owners}})
            .await?
            .try_collect()
            .await?
    };
    let memberships = if people.iter().any(|p| p.user_type.is_org()) {
        super::org_service::list_memberships_for_member(db, owner, false).await?
    } else {
        Vec::new()
    };
    let mut owners = vec![owner.to_owned()];
    owners.extend(
        people
            .iter()
            .filter(|p| {
                p.is_active
                    && p.user_type.is_org()
                    && memberships
                        .iter()
                        .any(|m| m.org_user_id == p.id && m.role.can_proxy())
            })
            .map(|p| p.id.clone()),
    );
    let foreign: Vec<_> = agents
        .iter()
        .filter(|a| {
            people
                .iter()
                .any(|p| p.id == a.user_id && p.user_type.is_person())
        })
        .map(|a| a.id.clone())
        .collect();
    // Owned/org-only groups do not acquire shared-policy reads.
    let shared = if !foreign.is_empty() && !super::org_group_service::is_org(group) {
        super::shared_agent_service::load(db, owner, Some(&foreign))
            .await?
            .agents
    } else {
        Default::default()
    };
    Ok(group
        .member_agent_ids
        .iter()
        .filter_map(|id| agents.iter().find(|agent| &agent.id == id).cloned())
        .map(|agent| {
            let has_shared_access = shared.contains_key(&agent.id);
            let shared_member = agent.user_id != owner
                && people
                    .iter()
                    .any(|p| p.id == agent.user_id && p.user_type.is_person());
            let available = agent.destroyed_at.is_none()
                && (owner == agent.user_id
                    || has_shared_access
                    || (owners.contains(&agent.user_id)
                        && memberships.iter().any(|m| {
                            m.org_user_id == agent.user_id
                                && super::org_agent_service::member_rights(owner, &agent, m.role)
                                    .can_use
                        })))
                && (!super::org_group_service::is_org(group) || agent.user_id == group.user_id);
            let owner_name = people
                .iter()
                .find(|p| has_shared_access && p.id == agent.user_id)
                .and_then(|p| p.display_name.clone());
            Member {
                member_use: agent.member_use(
                    memberships
                        .iter()
                        .find(|m| m.org_user_id == agent.user_id)
                        .map_or(0, |m| m.eligibility_revision),
                ),
                agent,
                available,
                shared: shared_member,
                owner_name,
            }
        })
        .collect())
}

#[cfg(test)]
pub async fn update(
    db: &Database,
    owner: &str,
    id: &str,
    name: Option<&str>,
    member_ids: Option<&[String]>,
) -> AppResult<AssistantGroup> {
    let group = get(db, owner, id).await?;
    update_from_snapshot(db, owner, &group, name, member_ids).await
}

/// Incremental callers must pass the same snapshot they used to build the
/// proposed member list, rather than silently rebasing it over a removal.
#[cfg(test)]
pub(crate) async fn update_from_snapshot(
    db: &Database,
    owner: &str,
    group: &AssistantGroup,
    name: Option<&str>,
    member_ids: Option<&[String]>,
) -> AppResult<AssistantGroup> {
    let (name, members) = prepare_update(db, owner, name, member_ids).await?;
    update_prepared(db, owner, group, name, members, |_| async {}).await
}

pub(crate) async fn prepare_update(
    db: &Database,
    owner: &str,
    name: Option<&str>,
    member_ids: Option<&[String]>,
) -> AppResult<(Option<String>, Option<Vec<AssistantAgent>>)> {
    let name = name.map(valid_name).transpose()?;
    let members = match member_ids {
        Some(ids) => Some(resolve_members(db, owner, ids).await?),
        None => None,
    };
    Ok((name, members))
}

pub(crate) type RetirementWindows =
    std::collections::HashMap<String, crate::models::assistant_conversation::StoppedWindow>;

pub(crate) async fn stop_member_for_retirement<F: Future<Output = ()>>(
    db: &Database,
    row: &AssistantConversation,
    cancel: impl FnOnce(AssistantConversation) -> F,
    attempts: &mut RetirementWindows,
) -> AppResult<()> {
    let stopped = engine::request_stop_row_target(db, row).await?;
    let target = stopped.as_ref().unwrap_or(row);
    if let Some(window) = target
        .active_turn
        .as_ref()
        .and_then(engine::unconfirmed_window)
        .or_else(|| target.stopped_window.clone())
    {
        cancel(target.clone()).await;
        attempts.insert(row.id.clone(), window);
    }
    Ok(())
}

/// Keep the observed roster fixed across transaction retries: a competing edit
/// must conflict rather than replay an old member list over a newer removal.
pub(crate) async fn update_prepared<F: Future<Output = ()>>(
    db: &Database,
    owner: &str,
    before: &AssistantGroup,
    name: Option<String>,
    members: Option<Vec<AssistantAgent>>,
    cancel: impl Fn(AssistantConversation) -> F,
) -> AppResult<AssistantGroup> {
    if super::org_group_service::is_org(before) || before.collaboration.is_some() {
        return Err(AppError::ValidationError(
            "Use the group's membership settings".into(),
        ));
    }
    let ids: Vec<String> = members.as_ref().map_or_else(
        || before.member_agent_ids.clone(),
        |members| members.iter().map(|a| a.id.clone()).collect(),
    );
    let removed: Vec<String> = before
        .member_agent_ids
        .iter()
        .filter(|id| !ids.contains(id))
        .cloned()
        .collect();
    let threads = if removed.is_empty() {
        Vec::new()
    } else {
        member_threads(db, owner, &before.id).await?
    };
    // Settle through the normal Stop path before deleting any authority. The
    // transaction below rejects a replacement turn that raced this preparation.
    let mut attempts = RetirementWindows::new();
    for row in threads
        .iter()
        .filter(|r| r.agent_id.as_ref().is_some_and(|id| removed.contains(id)))
    {
        match stop_member_for_retirement(db, row, &cancel, &mut attempts).await {
            Ok(()) | Err(AppError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        if let Some(turn) = &row.active_turn {
            match engine::force_stop(db, owner, &row.id, &turn.turn_id).await {
                Ok(_) | Err(AppError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
    }
    let previous_members = if members.is_some() {
        self::members(db, owner, before).await?
    } else {
        Vec::new()
    };
    let mut parts = Vec::new();
    if let Some(members) = &members {
        let joined: Vec<_> = members
            .iter()
            .filter(|a| !before.member_agent_ids.contains(&a.id))
            .cloned()
            .collect();
        let left: Vec<_> = previous_members
            .iter()
            .filter(|a| removed.contains(&a.id))
            .map(|a| a.agent.clone())
            .collect();
        if !joined.is_empty() {
            parts.push(format!("{} joined.", names(&joined)));
        }
        if !left.is_empty() {
            parts.push(format!("{} left.", names(&left)));
        }
    }
    let mut session = db.client().start_session().await?;
    let (group, _children, retired) = session.start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .and_run((db.clone(), owner.to_owned(), before.clone(), name, members, ids, removed, attempts), |session, context| {
            let (db, owner, before, name, members, ids, removed, attempts) = &*context;
            Box::pin(async move {
                let result: AppResult<_> = async {
                    let mut filter = owner_filter(owner, &before.id)?;
                    filter.insert("created_by_user_id", bson::Bson::Null);
                    filter.insert("member_agent_ids", bson::to_bson(&before.member_agent_ids).map_err(|e| AppError::Internal(e.to_string()))?);
                    filter.insert("name", &before.name);
                    let mut set = doc! {"updated_at": bson::DateTime::now()};
                    if let Some(name) = name { set.insert("name", name); }
                    if let Some(members) = members {
                        set.insert("member_agent_ids", ids.clone());
                        set.insert("lead_agent_id", lead_of(members));
                    }
                    let group = db.collection::<AssistantGroup>(GROUPS).find_one_and_update(filter,
                        doc! {"$set":set,"$pull":{"pending_agent_ids":{"$nin":ids},"last_recipient_ids":{"$nin":ids}}})
                        .return_document(ReturnDocument::After).session(&mut *session).await?
                        .ok_or_else(|| AppError::Conflict("The crew changed; reload it before saving".into()))?;
                    let mut cursor = db.collection::<AssistantConversation>(CONVERSATIONS)
                        .find(doc! {"user_id":owner,"group_id":&before.id,"agent_id":{"$in":removed}})
                        .session(&mut *session).await?;
                    let rows: Vec<_> = cursor.stream(&mut *session).try_collect().await?;
                    // Admission writes the same parent in its transaction. A new
                    // turn wins before us or is refused after us, never orphaned.
                    if rows.iter().any(|r| r.active_turn.is_some()) {
                        return Err(AppError::AssistantTurnActive);
                    }
                    let mut children = Vec::new();
                    let mut retired = Vec::new();
                    for row in rows {
                        db.collection::<bson::Document>(crate::models::approval_request::COLLECTION_NAME)
                            .update_many(doc! {"$or":[{"assistant_group.conversation_id":&row.id},{"requester_type":"api_key","requester_id":&row.credential_api_key_id}],"status":{"$in":["pending","approved"]}},
                                doc! {"$set":{"status":"expired"}}).session(&mut *session).await?;
                        db.collection::<bson::Document>(crate::models::approval_grant::COLLECTION_NAME)
                            .update_many(doc! {"requester_type":"api_key","requester_id":&row.credential_api_key_id,"org_scoped":{"$ne":true}},
                                super::approval_service::revoke_grant_update(Utc::now())).session(&mut *session).await?;
                        let (_, revoked) = engine::delete_with_retirement_in_session(db, owner, &row.id, Some(attempts), session).await?;
                        children.extend(revoked);
                        retired.push((row.id, row.agent_id));
                    }
                    Ok((group, children, retired))
                }.await;
                transactions::transaction_result(result)
            })
        }).await.map_err(transactions::map_transaction_error)?;
    for (conversation_id, agent_id) in retired {
        let _ = super::audit_service::log_actor_event(
            db.clone(),
            &super::audit_service::AuditActor {
                user_id: owner.into(),
                ip_address: None,
                user_agent: None,
                api_key_id: None,
                api_key_name: None,
            },
            "assistant_crew_member_thread_retired",
            Some(serde_json::json!({
                "group_id":group.id,"conversation_id":conversation_id,"agent_id":agent_id
            })),
        )
        .await;
    }
    if !parts.is_empty() {
        append(
            db,
            owner,
            &group.id,
            "notice",
            None,
            &parts.join(" "),
            Vec::new(),
        )
        .await?;
    }
    get(db, owner, &group.id).await
}

/// Delete a group, its transcript and its members' hidden threads (and their
/// keys). Active member turns are stopped before their rows are removed; a
/// worker that races deletion is fenced by the missing conversation row.
pub async fn delete(db: &Database, owner: &str, id: &str) -> AppResult<()> {
    delete_prepared(db, owner, id, RetirementWindows::new()).await
}

pub(crate) async fn delete_prepared(
    db: &Database,
    owner: &str,
    id: &str,
    attempts: RetirementWindows,
) -> AppResult<()> {
    get(db, owner, id).await?;
    let threads = member_threads(db, owner, id).await?;
    for row in &threads {
        if live_turn(row, Utc::now()).is_some() {
            engine::request_stop(db, owner, &row.id).await?;
        }
    }
    for row in threads {
        match engine::delete_with_retirement(db, owner, &row.id, Some(&attempts)).await {
            Ok(_) | Err(AppError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    // Commit the parent deletion and upload cleanup together. Upload admission
    // writes the same parent, so an in-flight parser cannot leave orphan files.
    let mut session = db.client().start_session().await?;
    session.start_transaction().await?;
    db.collection::<bson::Document>(crate::models::assistant_notification::COLLECTION_NAME)
        .delete_many(doc! {"source.group_id": id})
        .session(&mut session)
        .await?;
    db.collection::<bson::Document>(crate::models::assistant_message_feedback::COLLECTION_NAME)
        .delete_many(doc! {"group_id": id})
        .session(&mut session)
        .await?;
    if let Some(group) = db
        .collection::<AssistantGroup>(GROUPS)
        .find_one_and_delete(owner_filter(owner, id)?)
        .session(&mut session)
        .await?
    {
        if db
            .collection::<bson::Document>(CONVERSATIONS)
            .find_one(doc! {"group_id":id,"user_id":owner})
            .projection(doc! {"_id":1})
            .session(&mut session)
            .await?
            .is_some()
        {
            return Err(AppError::AssistantTurnActive);
        }
        super::assistant_group_task::delete_in_session(db, owner, id, &mut session).await?;
        super::trigger_schedule::group::deleted_in_session(db, &group, &mut session).await?;
    }
    let mut attachment_cursor = db
        .collection::<bson::Document>(crate::models::assistant_attachment::COLLECTION_NAME)
        .find(doc! {"group_id": id, "user_id": owner})
        .projection(doc! {"_id": 1})
        .session(&mut session)
        .await?;
    let attachment_rows: Vec<bson::Document> =
        attachment_cursor.stream(&mut session).try_collect().await?;
    let attachment_ids: Vec<String> = attachment_rows
        .iter()
        .filter_map(|row| row.get_str("_id").ok().map(str::to_owned))
        .collect();
    if !attachment_ids.is_empty() {
        db.collection::<bson::Document>(crate::models::nyxbot_image_delivery::COLLECTION_NAME)
            .delete_many(doc! {"attachment_id": {"$in": &attachment_ids}, "user_id": owner})
            .session(&mut session)
            .await?;
    }
    db.collection::<bson::Document>(crate::models::assistant_attachment::COLLECTION_NAME)
        .delete_many(doc! {"group_id": id, "user_id": owner})
        .session(&mut session)
        .await?;
    db.collection::<bson::Document>(crate::models::assistant_upload_retention::TOMBSTONES)
        .delete_many(doc! {"group_id": id, "user_id": owner})
        .session(&mut session)
        .await?;
    db.collection::<GroupMessage>(MESSAGES)
        .delete_many(doc! {"group_id": id, "user_id": owner})
        .session(&mut session)
        .await?;
    session.commit_transaction().await?;
    Ok(())
}

/// Append a message; its sequence number is allocated atomically.
pub async fn append(
    db: &Database,
    owner: &str,
    group_id: &str,
    role: &str,
    agent: Option<&AssistantAgent>,
    text: &str,
    extra_attachments: Vec<crate::models::assistant_conversation::TurnAttachment>,
) -> AppResult<GroupMessage> {
    append_addressed(
        db,
        owner,
        group_id,
        role,
        agent,
        text,
        &[],
        extra_attachments,
    )
    .await
}

/// Append a message that records the members it was addressed to.
#[allow(clippy::too_many_arguments)]
async fn append_addressed(
    db: &Database,
    owner: &str,
    group_id: &str,
    role: &str,
    agent: Option<&AssistantAgent>,
    text: &str,
    recipients: &[String],
    extra_attachments: Vec<crate::models::assistant_conversation::TurnAttachment>,
) -> AppResult<GroupMessage> {
    append_following(
        db,
        owner,
        group_id,
        role,
        agent,
        text,
        recipients,
        extra_attachments,
        None,
    )
    .await
}

/// Sequence allocation, message insert and follower registration commit
/// together, so every sequence number at or below `message_count` is visible
/// once a follower bound is taken.
#[allow(clippy::too_many_arguments)]
pub async fn append_following(
    db: &Database,
    owner: &str,
    group_id: &str,
    role: &str,
    agent: Option<&AssistantAgent>,
    text: &str,
    recipients: &[String],
    extra_attachments: Vec<crate::models::assistant_conversation::TurnAttachment>,
    follower: Option<&str>,
) -> AppResult<GroupMessage> {
    append_following_bound(
        db,
        owner,
        group_id,
        role,
        agent,
        text,
        recipients,
        extra_attachments,
        follower,
        None,
    )
    .await
}

pub(crate) async fn append_member_reply(
    db: &Database,
    row: &AssistantConversation,
    role: &str,
    agent: &AssistantAgent,
    text: &str,
    attachments: Vec<crate::models::assistant_conversation::TurnAttachment>,
) -> AppResult<GroupMessage> {
    append_following_bound(
        db,
        &row.user_id,
        row.group_id.as_deref().ok_or_else(not_found)?,
        role,
        Some(agent),
        text,
        &[],
        attachments,
        None,
        Some(row),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn append_following_bound(
    db: &Database,
    owner: &str,
    group_id: &str,
    role: &str,
    agent: Option<&AssistantAgent>,
    text: &str,
    recipients: &[String],
    extra_attachments: Vec<crate::models::assistant_conversation::TurnAttachment>,
    follower: Option<&str>,
    source: Option<&AssistantConversation>,
) -> AppResult<GroupMessage> {
    let source_thread = source.map(|row| row.id.clone());
    let member_source = source.and_then(|row| {
        super::org_agent_service::ordinary_member_org(row)
            .map(|org| (org.to_owned(), row.member_use))
    });
    let filter = owner_filter(owner, group_id)?;
    let db = db.clone();
    let owner = owner.to_owned();
    let group_id = group_id.to_owned();
    let role = role.to_owned();
    let agent_id = agent.map(|agent| agent.id.clone());
    let agent_name = agent.map(|agent| agent.name.clone());
    let text = text.to_owned();
    let recipients = recipients.to_vec();
    let follower = follower.map(str::to_owned);
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let result: AppResult<GroupMessage> = Box::pin(async {
                super::erasure_admission::fence_in_session(&db, &owner, session).await?;
                let now = Utc::now();
                let group = db
                    .collection::<AssistantGroup>(GROUPS)
                    .find_one_and_update(
                        filter.clone(),
                        doc! {"$inc": {"message_count": 1},
                        "$set": {"last_message_at": bson::DateTime::from_chrono(now),
                        "updated_at": bson::DateTime::from_chrono(now)}},
                    )
                    .return_document(ReturnDocument::After)
                    .session(&mut *session)
                    .await?
                    .ok_or_else(not_found)?;
                if let Some(thread_id) = &source_thread {
                    if let Some((org, revision)) = &member_source
                        && !super::org_agent_service::use_revision_is_live(&db, session, &owner, org,
                            agent_id.as_deref().ok_or_else(not_found)?, *revision).await? {
                        return Err(not_found());
                    }
                    if agent_id.as_ref().is_none_or(|id| !group.member_agent_ids.contains(id)) {
                        return Err(not_found());
                    }
                    let thread = db.collection::<AssistantConversation>(CONVERSATIONS).update_one(
                        doc! {"_id":thread_id,"user_id":&owner,"group_id":&group_id,"agent_id":&agent_id},
                        doc! {"$inc":{"group_reply_fence":1_i64}},
                    ).session(&mut *session).await?;
                    if thread.matched_count != 1 { return Err(not_found()); }
                }
                let message = GroupMessage {
                    owner_task_source: role == "user" && super::assistant_group_task::proposal::is_owner_post(),
                    task_proposal: None,
                    collaboration: None,
                    activities: Vec::new(),
                    org_group: false,
                    author_user_id: None,
                    author_display_name: None,
                    request_id: None,
                    attachments: extra_attachments.clone(),
                    id: Uuid::new_v4().to_string(),
                    group_id: group_id.clone(),
                    user_id: owner.clone(),
                    seq: group.message_count,
                    role: role.clone(),
                    agent_id: agent_id.clone(),
                    agent_name: agent_name.clone(),
                    text: text.clone(),
                    recipient_agent_ids: recipients.clone(),
                    mentioned_participant_ids: vec![],
                    created_at: now,
                };
                db.collection::<GroupMessage>(MESSAGES)
                    .insert_one(&message)
                    .session(&mut *session)
                    .await?;
                // Member replies and notices, never the owner's or NyxBot's
                // own posts into the group.
                if source_thread.is_some() || role == "notice" {
                    super::assistant_notification_service::record_group_reply_in_session(
                        &db, session, &owner, &group, &message,
                    )
                    .await?;
                }
                if let Some(conversation_id) = follower.as_deref() {
                    follow_in_session(
                        &db,
                        &owner,
                        &group_id,
                        conversation_id,
                        message.seq,
                        now,
                        Some(&group),
                        session,
                    )
                    .await?;
                }
                Ok(message)
            })
            .await;
            transactions::transaction_result(result)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

/// Test helper: an unaddressed message with uploads.
#[cfg(test)]
pub async fn append_with_uploads(
    db: &Database,
    owner: &str,
    group_id: &str,
    role: &str,
    agent: Option<&AssistantAgent>,
    text: &str,
    ids: &[String],
) -> AppResult<GroupMessage> {
    append_with_recipients(db, owner, group_id, role, agent, text, ids, &[]).await
}

/// Append a message with its uploads and the members it was addressed to,
/// all in the one insert.
#[allow(clippy::too_many_arguments)]
pub async fn append_with_recipients(
    db: &Database,
    owner: &str,
    group_id: &str,
    role: &str,
    agent: Option<&AssistantAgent>,
    text: &str,
    ids: &[String],
    recipients: &[String],
) -> AppResult<GroupMessage> {
    if ids.is_empty() {
        return append_addressed(
            db,
            owner,
            group_id,
            role,
            agent,
            text,
            recipients,
            Vec::new(),
        )
        .await;
    }
    if role != "user" {
        return Err(AppError::Forbidden("Only the owner uploads files".into()));
    }
    let mut session = db.client().start_session().await?;
    session.start_transaction().await?;
    let now = Utc::now();
    let group = db
        .collection::<AssistantGroup>(GROUPS)
        .find_one_and_update(
            owner_filter(owner, group_id)?,
            doc! {"$inc": {"message_count": 1},
            "$set": {"last_message_at": bson::DateTime::from_chrono(now),
            "updated_at": bson::DateTime::from_chrono(now)}},
        )
        .return_document(ReturnDocument::After)
        .session(&mut session)
        .await?
        .ok_or_else(not_found)?;
    let message_id = Uuid::new_v4().to_string();
    let attachments = Box::pin(super::assistant_upload_service::bind(
        db,
        owner,
        group_id,
        &message_id,
        ids,
        &mut session,
    ))
    .await?;
    let message = GroupMessage {
        owner_task_source: role == "user" && super::assistant_group_task::proposal::is_owner_post(),
        task_proposal: None,
        collaboration: None,
        activities: Vec::new(),
        org_group: false,
        author_user_id: None,
        author_display_name: None,
        request_id: None,
        attachments,
        id: message_id,
        group_id: group_id.into(),
        user_id: owner.into(),
        seq: group.message_count,
        role: role.into(),
        agent_id: agent.map(|agent| agent.id.clone()),
        agent_name: agent.map(|agent| agent.name.clone()),
        text: text.into(),
        recipient_agent_ids: recipients.to_vec(),
        mentioned_participant_ids: vec![],
        created_at: now,
    };
    db.collection::<GroupMessage>(MESSAGES)
        .insert_one(&message)
        .session(&mut session)
        .await?;
    session.commit_transaction().await?;
    Ok(message)
}

/// A page of the transcript in ascending order, newest page first.
pub async fn messages(
    db: &Database,
    owner: &str,
    group_id: &str,
    limit: i64,
    before_seq: Option<i64>,
) -> AppResult<Vec<GroupMessage>> {
    let mut filter = doc! {"group_id": group_id, "user_id": owner, "collaboration": null};
    if let Some(before) = before_seq {
        filter.insert("seq", doc! {"$lt": before});
    }
    let mut rows: Vec<GroupMessage> = db
        .collection::<GroupMessage>(MESSAGES)
        .find(filter)
        .sort(doc! {"seq": -1})
        .limit(limit)
        .await?
        .try_collect()
        .await?;
    rows.reverse();
    Ok(rows)
}

/// Mention tokens, with the same word-boundary rule as the web composer.
pub(crate) fn mention_tokens(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices('@').filter_map(|(index, _)| {
        if text[..index]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return None;
        }
        let tail = &text[index + 1..];
        let len = tail
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            .count();
        (len > 0).then_some(&tail[..len])
    })
}

pub fn ambiguous_mention(text: &str, members: &[AssistantAgent]) -> bool {
    mention_tokens(text).any(|name| {
        !members.iter().any(|m| m.id.eq_ignore_ascii_case(name))
            && members
                .iter()
                .filter(|m| m.name.eq_ignore_ascii_case(name))
                .count()
                > 1
    })
}

/// Exact IDs always win; ambiguous handles never select an arbitrary member.
pub fn mentions(text: &str, members: &[AssistantAgent]) -> Vec<String> {
    let mut found = Vec::new();
    for name in mention_tokens(text) {
        let exact = members.iter().find(|m| m.id.eq_ignore_ascii_case(name));
        let mut named = members.iter().filter(|m| m.name.eq_ignore_ascii_case(name));
        let first = named.next();
        if let Some(member) = exact.or_else(|| first.filter(|_| named.next().is_none()))
            && !found.contains(&member.id)
        {
            found.push(member.id.clone());
        }
    }
    found
}

/// Address members: they answer once they are free.
pub async fn address(db: &Database, owner: &str, group_id: &str, ids: &[String]) -> AppResult<()> {
    queue_addresses(db, owner, group_id, ids, address_update(owner, ids, &[])).await
}

/// Store the revision taken from the same roster that selected each recipient.
pub(crate) async fn address_members(
    db: &Database,
    owner: &str,
    group_id: &str,
    ids: &[String],
    members: &[Member],
) -> AppResult<()> {
    let update = address_update(owner, ids, members);
    queue_addresses(db, owner, group_id, ids, update).await
}

pub(crate) fn address_update(owner: &str, ids: &[String], members: &[Member]) -> bson::Document {
    let mut revisions = bson::Document::new();
    for member in members
        .iter()
        .filter(|m| m.user_id != owner && !m.shared && ids.contains(&m.id))
    {
        revisions.insert(
            format!("pending_org_use_revisions.{}", member.id),
            member.member_use.org_use_revision,
        );
        revisions.insert(
            format!("pending_eligibility_revisions.{}", member.id),
            member.member_use.eligibility_revision,
        );
    }
    let mut update = doc! {"$addToSet":{"pending_agent_ids":{"$each":ids}}};
    if !revisions.is_empty() {
        update.insert("$set", revisions);
    }
    update
}

async fn queue_addresses(
    db: &Database,
    owner: &str,
    group_id: &str,
    ids: &[String],
    update: bson::Document,
) -> AppResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    db.collection::<AssistantGroup>(GROUPS)
        .update_one(owner_filter(owner, group_id)?, update)
        .await?;
    Ok(())
}

/// Claim an addressed member once across replicas.
pub async fn take_pending(
    db: &Database,
    owner: &str,
    group_id: &str,
    agent_id: &str,
) -> AppResult<bool> {
    let mut filter = owner_filter(owner, group_id)?;
    filter.insert("pending_agent_ids", agent_id);
    Ok(db
        .collection::<AssistantGroup>(GROUPS)
        .update_one(filter, doc! {"$pull": {"pending_agent_ids": agent_id}})
        .await?
        .modified_count
        == 1)
}

/// The owner's hand-offs per message (their NyxBot setting).
async fn handoff_budget(db: &Database, owner: &str) -> AppResult<i32> {
    Ok(super::assistant_settings_service::get(db, owner)
        .await?
        .max_group_handoffs)
}

/// A user message restores the hand-off budget.
pub async fn reset_hops(db: &Database, owner: &str, group_id: &str) -> AppResult<()> {
    let budget = handoff_budget(db, owner).await?;
    db.collection::<AssistantGroup>(GROUPS)
        .update_one(
            owner_filter(owner, group_id)?,
            doc! {"$set": {"hops_remaining": budget}},
        )
        .await?;
    Ok(())
}

/// Test helper for follower semantics on their own: a newer post replaces the
/// thread's follower; replaying the same post (an equal or older sequence
/// number) never renews it. Production registers followers with the post
/// (`append_following`).
#[cfg(test)]
pub async fn follow(
    db: &Database,
    owner: &str,
    group_id: &str,
    conversation_id: &str,
    since_seq: i64,
) -> AppResult<()> {
    let db = db.clone();
    let owner = owner.to_owned();
    let group_id = group_id.to_owned();
    let conversation_id = conversation_id.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .and_run2(async move |session| {
            let result: AppResult<()> = Box::pin(follow_in_session(
                &db,
                &owner,
                &group_id,
                &conversation_id,
                since_seq,
                Utc::now(),
                None,
                session,
            ))
            .await;
            transactions::transaction_result(result)
        })
        .await
        .map_err(transactions::map_transaction_error)
}

#[allow(clippy::too_many_arguments)]
async fn follow_in_session(
    db: &Database,
    owner: &str,
    group_id: &str,
    conversation_id: &str,
    since_seq: i64,
    now: chrono::DateTime<Utc>,
    snapshot: Option<&AssistantGroup>,
    session: &mut ClientSession,
) -> AppResult<()> {
    if let Some(group) = snapshot.filter(|g| g.followers.iter().any(|f| f.automation.is_some())) {
        let mut followers = group.followers.clone();
        if followers.iter().any(|f| {
            f.automation.is_none()
                && f.conversation_id == conversation_id
                && f.since_seq >= since_seq
        }) {
            return Ok(());
        }
        followers.retain(|f| f.automation.is_some() || f.conversation_id != conversation_id);
        if followers.len() >= MAX_FOLLOWERS {
            let Some(index) = followers.iter().position(|f| f.automation.is_none()) else {
                return Err(AppError::Conflict("Group follower capacity reached".into()));
            };
            followers.remove(index);
        }
        followers.push(GroupFollower {
            automation: None,
            conversation_id: conversation_id.into(),
            since_seq,
            created_at: now,
            expires_at: Some(now + chrono::Duration::hours(FOLLOWER_TTL_HOURS)),
        });
        db.collection::<AssistantGroup>(GROUPS).update_one(owner_filter(owner, group_id)?, doc! {"$set": {"followers": bson::to_bson(&followers).map_err(|_| AppError::Internal("Follower encoding failed".into()))?}}).session(session).await?;
        return Ok(());
    }
    let mut filter = owner_filter(owner, group_id)?;
    filter.insert("created_by_user_id", bson::Bson::Null);
    let groups = db.collection::<AssistantGroup>(GROUPS);
    // Only an older follower of this thread is replaced: a replay of the same
    // (or an older) post keeps the existing window and deadline.
    groups
        .update_one(
            filter.clone(),
            doc! {"$pull": {"followers": {"conversation_id": conversation_id,
            "since_seq": {"$lt": since_seq}}}},
        )
        .session(&mut *session)
        .await?;
    let follower = bson::to_bson(&GroupFollower {
        automation: None,
        conversation_id: conversation_id.into(),
        since_seq,
        created_at: now,
        expires_at: Some(now + chrono::Duration::hours(FOLLOWER_TTL_HOURS)),
    })
    .map_err(|_| AppError::Internal("Follower encoding failed".into()))?;
    filter.insert(
        "followers",
        doc! {"$not": {"$elemMatch": {"conversation_id": conversation_id}}},
    );
    groups
        .update_one(
            filter,
            doc! {"$push": {"followers": {"$each": [follower],
            "$slice": -(MAX_FOLLOWERS as i64)}}},
        )
        .session(&mut *session)
        .await?;
    Ok(())
}

/// Expiry is classified at the acknowledged take, not at a clock sampled
/// before the quiet checks' awaits; the result is frozen afterwards.
pub(crate) fn followers_live_at(
    followers: Vec<GroupFollower>,
    at: chrono::DateTime<Utc>,
) -> Vec<GroupFollower> {
    followers
        .into_iter()
        .filter(|follower| follower.expiry() > at)
        .collect()
}

/// The upper bound comes from the same update as the take, so later messages
/// never enter a summary.
pub async fn take_followers_if_quiet(
    db: &Database,
    owner: &str,
    group_id: &str,
) -> AppResult<(Vec<GroupFollower>, i64)> {
    let now = Utc::now();
    let groups = db.collection::<AssistantGroup>(GROUPS);
    // `{"expires_at": null}` matches rows storing null and legacy rows that
    // have no such field.
    let legacy_cutoff = now - chrono::Duration::hours(FOLLOWER_TTL_HOURS);
    for condition in [
        doc! {"automation": null, "expires_at": {"$lte": bson::DateTime::from_chrono(now)}},
        doc! {"automation": null, "expires_at": null,
        "created_at": {"$lte": bson::DateTime::from_chrono(legacy_cutoff)}},
    ] {
        groups
            .update_one(
                owner_filter(owner, group_id)?,
                doc! {"$pull": {"followers": condition}},
            )
            .await?;
    }
    let group = get(db, owner, group_id).await?;
    let bound_count = group
        .followers
        .iter()
        .filter(|f| f.automation.is_some())
        .count();
    let live: Vec<GroupFollower> = group
        .followers
        .into_iter()
        .filter(|follower| follower.automation.is_none() && follower.expiry() > now)
        .collect();
    if live.is_empty()
        || !group.pending_agent_ids.is_empty()
        || !working(db, owner, group_id).await?.is_empty()
    {
        return Ok((Vec::new(), 0));
    }
    // Identity and length, not whole-array equality: legacy rows have no
    // `expires_at` and would never compare equal to a re-serialized document.
    let identities: Vec<bson::Document> = live
        .iter()
        .map(|follower| {
            doc! {"$elemMatch": {"conversation_id": &follower.conversation_id,
            "since_seq": follower.since_seq}}
        })
        .collect();
    let mut filter = owner_filter(owner, group_id)?;
    filter.insert("pending_agent_ids", doc! {"$size": 0});
    filter.insert(
        "$and",
        vec![
            doc! {"followers": {"$size": (live.len() + bound_count) as i64}},
            doc! {"followers": {"$all": identities}},
        ],
    );
    let update = if bound_count == 0 {
        doc! {"$set": {"followers": []}}
    } else {
        doc! {"$pull": {"followers": {"automation": null}}}
    };
    let before = groups
        .find_one_and_update(filter, update)
        .return_document(ReturnDocument::Before)
        .await?;
    // Sampled after the acknowledgement: a follower that expired during the
    // quiet checks is dropped without a summary.
    let taken_at = Utc::now();
    Ok(match before {
        Some(before) => (
            followers_live_at(
                before
                    .followers
                    .into_iter()
                    .filter(|f| f.automation.is_none())
                    .collect(),
                taken_at,
            ),
            before.message_count,
        ),
        None => (Vec::new(), 0),
    })
}

/// What the members said in `(since_seq, upper_seq]`, for a follower's summary.
pub async fn replies_since(
    db: &Database,
    owner: &str,
    group_id: &str,
    since_seq: i64,
    upper_seq: i64,
) -> AppResult<String> {
    let rows: Vec<GroupMessage> = db
        .collection::<GroupMessage>(MESSAGES)
        .find(doc! {"group_id": group_id, "user_id": owner,
        "seq": {"$gt": since_seq, "$lte": upper_seq},
        "role": {"$ne": "user"}})
        .sort(doc! {"seq": -1})
        .limit(12)
        .await?
        .try_collect()
        .await?;
    let mut lines: Vec<String> = rows
        .iter()
        .map(|row| {
            let speaker = row
                .agent_name
                .as_deref()
                .map(identifier)
                .unwrap_or_else(|| "NyxID".into());
            format!(
                "[{speaker}]: {}",
                excerpt(&row.text, 600).replace('\n', "\n    ")
            )
        })
        .collect();
    lines.reverse();
    Ok(lines.join("\n"))
}

/// Spend one agent hand-off; `false` once the budget is used up.
pub async fn spend_hop(db: &Database, owner: &str, group_id: &str) -> AppResult<bool> {
    let mut filter = owner_filter(owner, group_id)?;
    filter.insert("hops_remaining", doc! {"$gt": 0});
    Ok(db
        .collection::<AssistantGroup>(GROUPS)
        .update_one(filter, doc! {"$inc": {"hops_remaining": -1}})
        .await?
        .modified_count
        == 1)
}

pub async fn member_threads(
    db: &Database,
    owner: &str,
    group_id: &str,
) -> AppResult<Vec<AssistantConversation>> {
    Ok(db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find(doc! {"user_id": owner, "group_id": group_id})
        .await?
        .try_collect()
        .await?)
}

pub async fn member_thread(
    db: &Database,
    owner: &str,
    group_id: &str,
    agent_id: &str,
) -> AppResult<Option<AssistantConversation>> {
    Ok(db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find_one(doc! {"user_id": owner, "group_id": group_id, "agent_id": agent_id})
        .await?)
}

/// Members whose group turn is running.
pub async fn working(db: &Database, owner: &str, group_id: &str) -> AppResult<Vec<String>> {
    let now = Utc::now();
    Ok(member_threads(db, owner, group_id)
        .await?
        .into_iter()
        .filter(|row| live_turn(row, now).is_some())
        .filter_map(|row| row.agent_id)
        .collect())
}

/// New transcript lines for a member since `since_seq`, bounded, and the
/// newest sequence number they cover.
pub async fn transcript_since(
    db: &Database,
    owner: &str,
    group_id: &str,
    since_seq: i64,
) -> AppResult<(String, i64)> {
    let mut rows: Vec<GroupMessage> = db
        .collection::<GroupMessage>(MESSAGES)
        .find(doc! {"group_id": group_id, "user_id": owner, "seq": {"$gt": since_seq}})
        .sort(doc! {"seq": -1})
        .limit(TRANSCRIPT_MESSAGES)
        .await?
        .try_collect()
        .await?;
    let newest = rows.first().map_or(since_seq, |row| row.seq);
    let mut lines = Vec::new();
    let mut used = 0;
    for row in &rows {
        let speaker = match row.role.as_str() {
            "user" => "user".to_owned(),
            "agent" => identifier(row.agent_name.as_deref().unwrap_or("agent")),
            _ => "NyxID".to_owned(),
        };
        // Continuation lines are indented, so only a real user message can
        // start a line with "[user]:".
        let line = format!(
            "[{speaker}]: {}",
            excerpt(&row.text, 3000).replace('\n', "\n    ")
        );
        used += line.len();
        if used > TRANSCRIPT_CHARS && !lines.is_empty() {
            break;
        }
        lines.push(line);
    }
    rows.clear();
    lines.reverse();
    Ok((lines.join("\n"), newest))
}

pub async fn set_seen(db: &Database, owner: &str, thread_id: &str, seq: i64) -> AppResult<()> {
    db.collection::<AssistantConversation>(CONVERSATIONS)
        .update_one(
            doc! {"_id": thread_id, "user_id": owner, "group_seen_seq": {"$lt": seq}},
            doc! {"$set": {"group_seen_seq": seq}},
        )
        .await?;
    Ok(())
}

fn pending_request_filter() -> bson::Document {
    doc! {"collaboration":null,"pending_agent_ids.0":{"$exists":true}}
}

fn pending_personal_filter() -> bson::Document {
    doc! {"collaboration":null,"created_by_user_id":null,
    "$or":[{"pending_agent_ids.0":{"$exists":true}},{"followers.0":{"$exists":true}}]}
}

// Create the additional indexes outside startup admission. The selector can
// run while the build is pending, including on a mixed fleet.
pub(crate) async fn index_pending_requests(db: &Database) -> mongodb::error::Result<()> {
    use crate::models::assistant_group::REQUESTS_COLLECTION_NAME;
    use mongodb::{IndexModel, options::IndexOptions};
    for (collection, name, keys, filter) in [
        (
            REQUESTS_COLLECTION_NAME,
            "assistant_legacy_pending_requests",
            doc! {"group_id":1,"created_at":1},
            pending_request_filter(),
        ),
        (
            GROUPS,
            "assistant_personal_pending_wakes",
            doc! {"pending_checked_at":1,"_id":1},
            pending_personal_filter(),
        ),
    ] {
        db.collection::<bson::Document>(collection)
            .create_index(
                IndexModel::builder()
                    .keys(keys)
                    .options(
                        IndexOptions::builder()
                            .name(name.to_owned())
                            .partial_filter_expression(filter)
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    Ok(())
}

/// Personal groups store their queue on the group. Organization groups
/// store it on requests. Deduplicate requests before joining so a busy
/// group cannot consume more than one slot in the oldest-first rotation.
pub async fn with_pending(db: &Database) -> AppResult<Vec<AssistantGroup>> {
    use crate::models::assistant_group::REQUESTS_COLLECTION_NAME;
    let rows: Vec<AssistantGroup> = db
        .collection::<AssistantGroup>(GROUPS)
        .aggregate([
            doc! {"$match":pending_personal_filter()},
            doc! {"$sort":{"pending_checked_at":1}},
            doc! {"$limit":50},
            doc! {"$unionWith":{"coll":REQUESTS_COLLECTION_NAME,"pipeline":[
                {"$match":pending_request_filter()},
                {"$sort":{"group_id":1}},
                {"$group":{"_id":"$group_id"}},
                {"$lookup":{"from":GROUPS,"localField":"_id","foreignField":"_id","as":"group"}},
                {"$unwind":"$group"},
                {"$replaceWith":"$group"},
                {"$match":{"collaboration":null,"created_by_user_id":{"$type":"string"}}}
            ]}},
            doc! {"$sort":{"pending_checked_at":1}},
            doc! {"$limit":50},
        ])
        .with_type::<AssistantGroup>()
        .await?
        .try_collect()
        .await?;
    if rows.is_empty() {
        return Ok(rows);
    }
    let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    db.collection::<AssistantGroup>(GROUPS)
        .update_many(
            doc! {"_id": {"$in": ids}},
            doc! {"$set": {"pending_checked_at": bson::DateTime::now()}},
        )
        .await?;
    Ok(rows)
}

/// Drop a departed agent from the pending queue and every sticky selection
/// (the owner's and, in organization groups, each participant's).
fn pull_recipient(group: &AssistantGroup, agent_id: &str) -> bson::Document {
    let mut pull = doc! {"pending_agent_ids": agent_id, "last_recipient_ids": agent_id};
    for actor in group.last_recipient_ids_by_actor.keys() {
        pull.insert(format!("last_recipient_ids_by_actor.{actor}"), agent_id);
    }
    pull
}

/// A purged agent leaves every group it was in.
pub async fn remove_agent(db: &Database, owner: &str, agent_id: &str) -> AppResult<()> {
    let groups: Vec<AssistantGroup> = db
        .collection::<AssistantGroup>(GROUPS)
        .find(doc! {"user_id": owner, "member_agent_ids": agent_id, "collaboration": null})
        .await?
        .try_collect()
        .await?;
    for group in groups {
        let remaining: Vec<String> = group
            .member_agent_ids
            .iter()
            .filter(|id| id.as_str() != agent_id)
            .cloned()
            .collect();
        let agents = team::agents(db, owner, true).await?;
        let members: Vec<AssistantAgent> = remaining
            .iter()
            .filter_map(|id| agents.iter().find(|agent| &agent.id == id).cloned())
            .collect();
        if members.is_empty() {
            if super::org_group_service::is_org(&group) {
                super::org_group_service::delete_contents(db, &group, None).await?;
            } else {
                delete(db, owner, &group.id).await?;
            }
            continue;
        }
        db.collection::<AssistantGroup>(GROUPS)
            .update_one(
                doc! {"_id": &group.id, "user_id": owner},
                doc! {"$set": {"member_agent_ids": &remaining,
                "lead_agent_id": lead_of(&members)},
                "$pull": pull_recipient(&group, agent_id)},
            )
            .await?;
    }
    Ok(())
}
