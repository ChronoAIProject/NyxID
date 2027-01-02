//! Server-only entry point. Tool classification and interactive approval
//! happen upstream. No model-supplied creator, run, route or retry identity.
use super::super::assignment::Refusal;
use super::*;
use crate::crypto::aes::RecordContext;
use crate::models::assistant_settings::AccessMode;
use crate::services::{audit_service, security_effect_service};
use access::Access;
use guild_client::contract::common::{Limits, WorkspaceLimits};
use guild_client::contract::error::ErrorCode;
use guild_client::contract::lifecycle::Status;
use guild_client::contract::values::{ExpectedValue, ValueType};
use zeroize::Zeroizing;

pub(crate) const FINAL_ROUND: &str = "This is the last round. You cannot give out more parts or wait for an answer. Finish with the results you have.";
pub(super) const PARTS_FULL: &str = "You cannot give out more parts. The part limit has been reached. Finish with the results you have.";

pub(in crate::services::guild) async fn owner_request_time(
    db: &Database,
    run: &Run,
    item: &WorkItem,
) -> AppResult<Option<chrono::DateTime<Utc>>> {
    let (Actor::Agent(creator), Some(reference)) = (&item.created_by, &item.creator_ref) else {
        return Ok(None);
    };
    if !run.owner_kind.is_person()
        || creator.as_str() != run.remote_id
        || item.id != item.root_id
        || item.parent_id.is_some()
        || item.follows_id.is_some()
    {
        return Ok(None);
    }
    let source = links(db)
        .find_one(doc! {
            "runtime_id": &run.runtime_id, "creator_hash": digest(reference), "creator_ref": reference,
            "workspace_id": &run.workspace_id, "user_id": &run.user_id, "agent_id": &run.agent_id,
            "remote_id": &run.remote_id, "target": &run.remote_id, "generation": {"$lte":run.generation},
            "member_id": item.originator.as_str(),
            "parent": null, "follows_id": null, "communication": null,
            "$or": [
                {"phase":{"$in":["linked","ended"]}, "item":&run.item},
                {"phase":"creating", "dispatched":true, "item":{"$in":[null,&run.item]}},
            ],
        })
        .await?;
    Ok(source
        .filter(|link| link.owner_kind.is_person() && !link.source_event)
        .map(|link| link.created_at.to_chrono()))
}

fn budgets(owner: &str, workspace: &str, root: &str, item: &str) -> [(Document, u32); 2] {
    let tree = doc! {"user_id":owner,"workspace_id":workspace,"root":root,"parent":{"$ne":null},"communication":null};
    let mut direct = tree.clone();
    direct.insert("parent.item", item);
    [
        (direct, limits::CHILDREN_PER_PARENT),
        (tree, limits::DESCENDANTS_PER_ROOT),
    ]
}

// The note is advisory. save rechecks the immutable links after deduplication
// under the owner fence, including reservations made during this turn.
async fn parts_full(db: &Database, run: &Run) -> AppResult<bool> {
    for (filter, max) in budgets(&run.user_id, &run.workspace_id, &run.root, &run.item) {
        if links(db)
            .count_documents(filter)
            .limit(u64::from(max))
            .await?
            >= u64::from(max)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(in crate::services::guild) async fn part_notice(
    db: &Database,
    run: &Run,
    round: i32,
) -> AppResult<Option<&'static str>> {
    Ok(if round >= limits::SYNTHESIS_ROUNDS {
        Some(FINAL_ROUND)
    } else if parts_full(db, run).await? {
        Some(PARTS_FULL)
    } else {
        None
    })
}

pub(crate) struct Request {
    pub workspace: Option<WorkspaceId>,
    pub operation: Uuid,
    pub target: AgentId,
    pub part: Option<part::Part>,
    pub title: String,
    pub goal: String,
    pub reviewer: Option<AgentId>,
    pub max_revisions: Option<u32>,
    pub expected_values: Vec<ExpectedValue>,
    pub criteria: Vec<String>,
    pub coordination: bool,
}

pub(super) async fn check_values(
    db: &Database,
    expected: &[ExpectedValue],
    agent: &guild_client::contract::runtime::Agent,
) -> AppResult<()> {
    if expected.is_empty() {
        return Ok(());
    }
    if !registration::capability_ready(db, super::super::VALUES_READINESS).await? {
        return Err(AppError::ValidationError(
            "Workspace values are not ready yet. Try again later.".into(),
        ));
    }
    if !agent.returns_values() {
        return Err(AppError::ValidationError(Refusal::Values.message().into()));
    }
    Ok(())
}

fn valid_values(entries: &[ExpectedValue]) -> bool {
    let mut seen = std::collections::HashSet::new();
    entries.len() <= 30
        && entries.iter().all(|v| {
            !v.name.is_empty()
                && v.name.len() <= 64
                && v.name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                && seen.insert(&v.name)
                && matches!(
                    v.kind,
                    ValueType::Text | ValueType::Number | ValueType::Boolean | ValueType::Choice
                )
                && (v.kind == ValueType::Choice) != v.choices.is_empty()
                && v.choices.len() <= 50
                && v.choices
                    .iter()
                    .all(|s| !s.trim().is_empty() && s.chars().count() <= 200)
                && v.description.chars().count() <= 500
        })
        && serde_json::to_string(entries)
            .is_ok_and(|s| s.len() <= 64 * 1024 && team::workspace_credential(&s).is_none())
}

pub(super) fn body(request: &Request) -> AppResult<CreateWorkItem> {
    let title = super::super::one_line(&request.title);
    if guild_client::contract::common::name_problem(&title).is_some()
        || title.chars().count() > 200
        || request.goal.trim().is_empty()
        || request.goal.chars().count() > limits::MAX_SUMMARY_CHARS
        || request.reviewer.as_ref() == Some(&request.target)
        || request.max_revisions.is_some_and(|limit| limit > 10)
        || !valid_values(&request.expected_values)
        || request.criteria.len() > 50
        || request
            .criteria
            .iter()
            .any(|s| s.trim().is_empty() || s.chars().count() > 1000)
        || std::iter::once(&title)
            .chain([&request.goal])
            .chain(&request.criteria)
            .any(|s| team::workspace_credential(s).is_some())
    {
        return Err(invalid());
    }
    let part = request.part.as_ref();
    Ok(CreateWorkItem {
        checks_id: part
            .and_then(|p| p.checks.as_ref())
            .map(|item| item.id.clone()),
        blocker_failed: None,
        on_failure: None,
        participants: vec![],
        title,
        goal: request.goal.clone(),
        acceptance_criteria: request.criteria.clone(),
        expected_values: request.expected_values.clone(),
        assignee: Some(Assignee::Agent(request.target.clone())),
        start: true,
        limits: Limits {
            max_revisions: request.max_revisions,
            max_attempts: part.and_then(|p| p.limits.max_attempts),
            max_returns: part.and_then(|p| p.limits.max_returns),
            max_depth: Some(limits::MAX_DEPTH),
            max_children: Some(limits::CHILDREN_PER_PARENT),
            max_descendants: Some(limits::DESCENDANTS_PER_ROOT),
            max_messages: Some(limits::MAX_LINE_MESSAGES),
            ..Default::default()
        },
        priority: Default::default(),
        labels: vec![],
        department_id: part.and_then(|p| p.department.clone()),
        project_id: None,
        parent_id: None,
        blocked_by: part
            .into_iter()
            .flat_map(|p| &p.predecessors)
            .map(|part| part.id.clone())
            .collect(),
        originator_subject: None,
        creator_ref: None,
        follows_id: None,
        review: match &request.reviewer {
            Some(id) => ReviewPolicy::Reviewer {
                reviewer: Party::Agent(id.clone()),
            },
            None => ReviewPolicy::None,
        },
        due_at: part.and_then(|p| p.due_at),
        not_before: part.and_then(|p| p.not_before),
        resources: vec![],
        input: part.and_then(|p| p.input.clone()),
        extensions: Default::default(),
    })
}

async fn part_options_ready(
    db: &Database,
    body: &CreateWorkItem,
    active_predecessor: bool,
) -> AppResult<bool> {
    if active_predecessor
        || body.blocked_by.len() > 1
        || body.input.is_some()
        || body.not_before.is_some()
        || body.due_at.is_some()
        || body.limits.max_attempts.is_some()
        || body.limits.max_returns.is_some()
    {
        return registration::capability_ready(db, super::super::PART_OPTIONS_READINESS).await;
    }
    Ok(true)
}

pub(super) async fn check_part_options(
    db: &Database,
    request: &Request,
    body: &CreateWorkItem,
) -> AppResult<()> {
    if let Some(part) = &request.part
        && !part_options_ready(db, body, part.predecessors.iter().any(|p| p.active)).await?
    {
        return Err(AppError::ValidationError(
            "These workspace part options are not ready yet. Try again later.".into(),
        ));
    }
    Ok(())
}

async fn fingerprint(db: &Database, body: &mut CreateWorkItem) -> AppResult<String> {
    if live(db).await? {
        body.limits.max_follow_ups = Some(limits::FOLLOW_UPS);
    }
    Ok(digest(&serde_json::to_string(body).map_err(|_| invalid())?))
}

// Explain the limit before requesting approval. A repeated tool call can
// still retrieve the last reservation, subject to the checks in save.
pub(super) async fn check_parts(
    db: &Database,
    run: &Run,
    mut body: CreateWorkItem,
) -> AppResult<()> {
    if parts_full(db, run).await? {
        let hash = fingerprint(db, &mut body).await?;
        let same = doc! {"user_id":&run.user_id,"workspace_id":&run.workspace_id,
        "conversation_id":&run.conversation_id,"turn_id":&run.turn_id,
        "communication":null,"digest":hash};
        if links(db).find_one(same).await?.is_none() {
            return Err(AppError::ValidationError(PARTS_FULL.into()));
        }
    }
    Ok(())
}

// The grouping key is local. A retry or approval can have its own
// delivery address while drawing from the same original message.
fn roots(
    thread: &AssistantConversation,
    request_turn: Option<&str>,
    follows: Option<&str>,
) -> AppResult<(Document, u64, &'static str)> {
    let current = &thread.active_turn.as_ref().ok_or_else(invalid)?.turn_id;
    let mut filter = doc! {"user_id":&thread.user_id,"conversation_id":&thread.id,
    "communication":null,"parent":null,"follows_id":follows};
    if let Some(turn) = request_turn {
        filter.insert(
            "$or",
            vec![doc! {"turn_id":turn}, doc! {"request_turn":turn}],
        );
    } else {
        filter.insert("turn_id", current);
    }
    Ok(if follows.is_some() {
        (
            filter,
            1,
            "This update already has a follow-up. Wait for its result.",
        )
    } else {
        (
            filter,
            limits::GOALS_PER_MESSAGE,
            "You have reached the limit of 10 goals for this message. Ask the person to send the remaining tasks in a new message.",
        )
    })
}

// Avoid issuing a card that already cannot be used. Reservation repeats
// the count under the owner fence after checking for a replay.
pub(super) async fn check_roots(
    db: &Database,
    scope: &goals::Scope,
    workspace: &str,
    mut body: CreateWorkItem,
) -> AppResult<()> {
    let follows = scope.prior.as_ref().and_then(|r| r.item.as_deref());
    let (mut filter, max, message) = roots(&scope.thread, scope.request_turn.as_deref(), follows)?;
    if links(db).count_documents(filter.clone()).limit(max).await? >= max {
        filter.insert("workspace_id", workspace);
        filter.insert("digest", fingerprint(db, &mut body).await?);
        if links(db).find_one(filter).await?.is_none() {
            return Err(AppError::ValidationError(message.into()));
        }
    }
    Ok(())
}

// Resolve the reviewed key to an immutable ID. Visibility alone does not
// make another goal's result a valid input to this part.
pub(super) async fn predecessor(access: &Access, run: &Run, key: &str) -> AppResult<part::Sibling> {
    let choose_part = || {
        AppError::ValidationError(
            "Choose an active part of this assignment or a completed part with a result.".into(),
        )
    };
    let item = access
        .client
        .during(&worker::held(run)?)
        .get_work_item(&access.workspace, key)
        .await
        .map_err(|e| {
            if e.status().is_some_and(|s| matches!(s.as_u16(), 403 | 404)) {
                choose_part()
            } else {
                access.error(e)
            }
        })?;
    let eligible = match item.status {
        Status::Completed => item.result.is_some(),
        Status::Queued | Status::Working | Status::Waiting | Status::InReview => !item.is_over(),
        _ => false,
    };
    if item.workspace_id != access.workspace
        || (item.id.as_str() != key && item.key != key)
        || !direct_child(run, &item)
        || !eligible
    {
        return Err(choose_part());
    }
    Ok(part::Sibling {
        id: item.id,
        key: item.key,
        active: item.status != Status::Completed,
    })
}

fn direct_child(run: &Run, item: &WorkItem) -> bool {
    item.workspace_id.as_str() == run.workspace_id
        && item.parent_id.as_ref().map(|id| id.as_str()) == Some(run.item.as_str())
        && item.root_id.as_str() == run.root
        && item.id.as_str() != run.item
        && run.originator_hash.as_ref() == Some(&digest(item.originator.as_str()))
}

pub(super) fn completed_child(run: &Run, item: &WorkItem) -> bool {
    direct_child(run, item) && item.status == Status::Completed && item.result.is_some()
}

pub(super) fn text_fields(item: &WorkItem) -> Vec<&str> {
    let Some(values) = render::result_values(item) else {
        return vec![];
    };
    if !valid_values(&item.expected_values)
        || team::workspace_credential(&values.to_string()).is_some()
    {
        return vec![];
    }
    item.expected_values
        .iter()
        .filter(|field| {
            field.kind == ValueType::Text
                && values[&field.name]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
        })
        .map(|field| field.name.as_str())
        .collect()
}

fn check_limits(requested: &Limits, parent: &Limits) -> AppResult<()> {
    for (field, value, bound) in [
        ("max_attempts", requested.max_attempts, parent.max_attempts),
        ("max_returns", requested.max_returns, parent.max_returns),
    ] {
        if let (Some(value), Some(bound)) = (value, bound)
            && value > bound
        {
            return Err(AppError::ValidationError(format!(
                "Set {field} to {bound} or less to respect this assignment's limit."
            )));
        }
    }
    Ok(())
}

pub(super) async fn ancestry(
    access: &Access,
    run: &Run,
    target: &str,
    originator: Option<&str>,
    requested: Option<&Limits>,
) -> AppResult<WorkItem> {
    let held = worker::held(run)?;
    let client = access.client.during(&held);
    let parent = client
        .get_work_item(&access.workspace, &run.item)
        .await
        .map_err(|e| access.error(e))?;
    if parent.id.as_str() != run.item
        || parent.workspace_id != held.workspace_id
        || parent.root_id.as_str() != run.root
        || originator.is_some_and(|id| id != parent.originator.as_str())
        || run.originator_hash.as_ref() != Some(&digest(parent.originator.as_str()))
        || parent.depth >= limits::MAX_DEPTH
        || parent.status != Status::Working
        || parent.run_id.as_ref() != Some(&held.run_id)
        || parent.fence != Some(held.fence)
        || !matches!(&parent.assignee,Some(Assignee::Agent(a)) if a==&access.creator)
    {
        return Err(invalid());
    }
    let requested = requested.filter(|l| l.max_attempts.is_some() || l.max_returns.is_some());
    if let Some(request) = requested {
        let workspace = &access.info.limits.ceilings;
        let defaults = WorkspaceLimits::DEFAULTS.ceilings;
        check_limits(
            request,
            &Limits {
                max_attempts: workspace.max_attempts.or(defaults.max_attempts),
                max_returns: workspace.max_returns.or(defaults.max_returns),
                ..Default::default()
            },
        )?;
    }
    let mut ancestor;
    let mut w = &parent;
    loop {
        if w.workspace_id != access.workspace
            || w.root_id != parent.root_id
            || w.originator != parent.originator
            || (w.depth == 0) != (w.id == parent.root_id)
            || w.limits
                .max_depth
                .is_some_and(|limit| limit <= parent.depth)
            || matches!(&w.created_by,Actor::Agent(a) if a.as_str()==target)
            || matches!(&w.assignee,Some(Assignee::Agent(a)) if a.as_str()==target)
        {
            return Err(invalid());
        }
        if let Some(request) = requested {
            check_limits(request, &w.limits)?;
            if let Some(id) = &w.department_id {
                let department = client
                    .get_department(&access.workspace, id)
                    .await
                    .map_err(|e| access.error(e))?;
                if department.id != *id {
                    return Err(invalid());
                }
                check_limits(request, &department.limits)?;
            }
        }
        let id = match &w.parent_id {
            None if w.depth == 0 => break,
            Some(p) if w.depth > 0 && p != &w.id && (w.depth == 1) == (p == &parent.root_id) => p,
            _ => return Err(invalid()),
        };
        // Only the runtime may see ancestors held by another agent. A foreign root can be hidden.
        let next = match access
            .directory
            .client
            .get_work_item(&access.workspace, id.as_str())
            .await
        {
            Ok(item) => item,
            Err(e)
                if matches!(&e,guild_client::Error::Refused(r) if r.problem.status==404)
                    || matches!(&e,guild_client::Error::Status{status,..} if status.as_u16()==404) =>
            {
                break;
            }
            Err(e) => return Err(access.error(e)),
        };
        if next.id != *id || next.depth != w.depth - 1 {
            return Err(invalid());
        }
        ancestor = next;
        w = &ancestor;
    }
    Ok(parent)
}

#[cfg(test)]
pub(crate) async fn reserve(
    state: &AppState,
    thread: &AssistantConversation,
    request: Request,
) -> AppResult<String> {
    Ok(reserve_for(state, thread, request, None).await?.0)
}

/// The tool owns the first attempt from the reservation transaction. If the
/// caller disappears, the existing leased consumer recovers the same request.
pub(super) async fn reserve_for(
    state: &AppState,
    thread: &AssistantConversation,
    request: Request,
    selected: Option<(&Share, &goals::Scope)>,
) -> AppResult<(String, Option<Link>)> {
    let db = &state.db;
    let mut body = body(&request)?;
    let hash = fingerprint(db, &mut body).await?;
    let turn = chat::live_turn(thread, Utc::now())
        .filter(|t| !t.stop_requested)
        .ok_or_else(invalid)?;
    let share = access::creator(db, thread, request.workspace.as_ref()).await?;
    // Recheck the selection used for the card before taking the first send.
    let inline = selected.is_some();
    if let Some((expected, _)) = selected
        && (share.id != expected.id
            || share.generation != expected.generation
            || share.remote_id != expected.remote_id
            || share.member_id != expected.member_id
            || share.runtime_id != expected.runtime_id
            || share.tools != Tools::ReadAndCreate)
    {
        return Err(invalid());
    }
    let remote = share.remote_id.as_deref().ok_or_else(invalid)?;
    if !state.encryption_keys.contextual_record_writes()
        || turn.voice_request_id.is_some()
        || turn.channel_adapter_origin.is_some()
        || turn.invocation_id.is_some()
        || turn.automation_work.is_some()
        || turn.report_to.is_some()
        || !turn.also_deliver.is_empty()
        || (request.part.is_some() && turn.guild.is_none())
        || request.coordination != (remote == request.target.as_str())
    {
        return Err(invalid());
    }
    let id = Uuid::new_v4().to_string();
    let mut link:Link=bson::from_document(doc!{"_id":&id,"user_id":&thread.user_id,"agent_id":&share.agent_id,
        "runtime_id":&share.runtime_id,"workspace_id":&share.workspace_id,"remote_id":remote,
        "member_id":&share.member_id,"generation":share.generation,"creator_ref":Uuid::new_v4().to_string(),
        "operation":request.operation.to_string(),"digest":hash,"target":request.target.as_str(),
        "conversation_id":&thread.id,"turn_id":&turn.turn_id,"credential_id":&thread.credential_api_key_id,
        "created_at":DateTime::now(),"phase":"creating"}).map_err(|_|invalid())?;
    link.owner_kind = share.owner_kind();
    if inline {
        link.epoch = 1;
    }
    let access = Access::load(state, &link).await?;
    if let Some(m) = &turn.guild {
        if m.round >= limits::SYNTHESIS_ROUNDS {
            return Err(AppError::ValidationError(FINAL_ROUND.into()));
        }
        if request.coordination || turn.origin != TurnOrigin::Trigger {
            return Err(invalid());
        }
        worker::check_turn(db, thread).await?;
        let run = db
            .collection::<Run>(guild_run::COLLECTION_NAME)
            .find_one(doc! {"_id":&m.run_id,"epoch":m.worker_epoch,
            "workspace_id":&link.workspace_id,"generation":link.generation,"turn_id":&link.turn_id})
            .await?
            .ok_or_else(invalid)?;
        link.child_card = worker::authorization::retrying();
        if !link.child_card && access.mode(db, &link).await? == AccessMode::AskEveryTime {
            return Err(AppError::ApprovalUnsupported);
        }
        let parent = Box::pin(ancestry(
            &access,
            &run,
            &link.target,
            None,
            Some(&body.limits),
        ))
        .await?;
        if body.input.is_some() && body.input != parent.input {
            return Err(invalid());
        }
        link.originator = Some(parent.originator.to_string());
        let origin = links(db)
            .find_one(
                doc! {"workspace_id":&link.workspace_id,"user_id":&link.user_id,"item":&run.root},
            )
            .await?;
        body.parent_id = Some(run.item.clone().try_into().map_err(|_| invalid())?);
        // Tree budgets come from the parent. Only send the reviewed limits.
        body.limits = Limits {
            max_revisions: body.limits.max_revisions,
            max_attempts: body.limits.max_attempts,
            max_returns: body.limits.max_returns,
            ..Default::default()
        };
        link.parent = Some(Parent {
            run: run.id,
            item: run.item,
            round: m.round,
            depth: parent.depth,
            origin_link: origin.map(|l| l.id),
        });
        link.root = Some(run.root);
        let target = Box::pin(access.target(&link)).await?.agent;
        check_values(db, &body.expected_values, &target).await?;
        check_part_options(db, &request, &body).await?;
    } else {
        let target = Box::pin(access.target(&link)).await?.agent;
        check_values(db, &body.expected_values, &target).await?;
        if access.info.coordinator.as_ref().unwrap_or(&access.creator) != &request.target {
            return Err(invalid());
        }
        link.source_event = turn.origin == TurnOrigin::Event;
        let direct;
        let prior = if let Some((_, scope)) = selected {
            link.request_turn.clone_from(&scope.request_turn);
            link.destination.clone_from(&scope.destination);
            scope.prior.as_deref()
        } else if access::cause(thread)?.is_some() {
            direct = Box::pin(access::source(db, thread)).await?;
            Some(&direct)
        } else {
            None
        };
        if let Some(prior) = prior {
            if prior.workspace_id != link.workspace_id
                || prior.generation != link.generation
                || prior.remote_id != link.remote_id
                || prior.runtime_id != link.runtime_id
            {
                return Err(invalid());
            }
            let previous = Box::pin(access.read(prior)).await?;
            link.follows_id = Some(previous.id.to_string());
            body.follows_id = Some(previous.id);
            link.destination.clone_from(&prior.destination);
        }
        match turn.origin {
            TurnOrigin::Event if prior.is_some() || selected.is_some() => {}
            TurnOrigin::User if thread.channel.is_none() || link.destination.is_some() => {}
            TurnOrigin::Channel => {
                link.destination = Some(
                    access::destination(
                        db,
                        &thread.user_id,
                        turn.asked_from.as_ref().ok_or_else(invalid)?,
                    )
                    .await?,
                )
            }
            _ => return Err(invalid()),
        }
    }
    body.creator_ref = Some(link.creator_ref.clone());
    let plain = Zeroizing::new(serde_json::to_vec(&body).map_err(|_| invalid())?);
    let generation = link.generation.to_string();
    let path = super::super::record::path("create", &generation);
    let context = RecordContext::new(guild_link::COLLECTION_NAME, &id, &thread.user_id, &path)?;
    link.sealed = Some(bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: state
            .encryption_keys
            .encrypt_record(&plain, &context)
            .await?,
    });
    // A one-use approval may predate a live return. The server selected
    // its original line before consumption. Fence the current marker too.
    let source_item = match selected {
        Some((_, scope)) => scope.prior.as_ref().and_then(|row| row.item.as_deref()),
        None => thread
            .guild_continuation
            .as_ref()
            .map(|m| m.work_item_id.as_str()),
    };
    let saved = transaction_service::run_db_only(
        db,
        &(db, &link, thread, source_item),
        |tx, (db, row, thread, item)| Box::pin(save(db, tx, row, thread, *item)),
    )
    .await?;
    if let Some(config) = &state.guild {
        let _ = config.wake.send(());
    }
    let first = (inline && saved == link.id).then_some(link);
    Ok((saved, first))
}

async fn save(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    thread: &AssistantConversation,
    source_item: Option<&str>,
) -> AppResult<String> {
    access::fence(db, tx, row, thread).await?;
    let budget = if row.parent.is_none() {
        Some(roots(
            thread,
            row.request_turn.as_deref(),
            row.follows_id.as_deref(),
        )?)
    } else {
        None
    };
    let mut group = match &budget {
        Some((filter, _, _)) => filter.clone(),
        None => doc! {"user_id":&row.user_id,"conversation_id":&row.conversation_id,
        "turn_id":&row.turn_id,"communication":null,"parent":{"$ne":null}},
    };
    // Steering can change the source mid-turn. Check replays across sources
    // before applying the separate allowance for a linked follow-up.
    group.remove("follows_id");
    let identity = doc! {"$and":[group, {"$or":[
        {"operation":&row.operation},
        {"digest":&row.digest,"workspace_id":&row.workspace_id},
    ]}]};
    // An operation key from another workspace must fail even when a
    // separate request in this workspace has the same body.
    let mut matches = links(db).find(identity).limit(2).session(&mut *tx).await?;
    if let Some(old) = matches.next(&mut *tx).await.transpose()? {
        if old.workspace_id != row.workspace_id
            || old.remote_id != row.remote_id
            || old.agent_id != row.agent_id
            || old.credential_id != row.credential_id
            || old.runtime_id != row.runtime_id
            || old.member_id != row.member_id
            || old.destination.as_ref().map(|d| &d.binding_hash)
                != row.destination.as_ref().map(|d| &d.binding_hash)
            || old.follows_id != row.follows_id
            || old.digest != row.digest
            || old.generation != row.generation
            || matches.next(&mut *tx).await.transpose()?.is_some()
        {
            return Err(invalid());
        }
        return Ok(old.id);
    }
    if let Some((filter, max, message)) = budget
        && links(db)
            .count_documents(filter)
            .limit(max)
            .session(&mut *tx)
            .await?
            >= max
    {
        return Err(AppError::ValidationError(message.into()));
    }
    let filter = doc! {"_id":&row.conversation_id,"user_id":&row.user_id,"agent_id":&row.agent_id,
    "credential_api_key_id":&row.credential_id,"active_turn.turn_id":&row.turn_id,"active_turn.stop_requested":false};
    let live = db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one_and_update(filter, doc! {"$inc":{"async_operation_generation":1_i64}})
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
    if row.parent.is_none() {
        access::same_line(thread, &live)?;
        if source_item != row.follows_id.as_deref() {
            return Err(invalid());
        }
    }
    if !access::matches(row, &live) {
        return Err(invalid());
    }
    if let Some(parent) = &row.parent {
        let marker = live
            .active_turn
            .as_ref()
            .and_then(|t| t.guild.as_ref())
            .ok_or_else(invalid)?;
        let mut filter = worker::live(&parent.run, marker.worker_epoch, row.generation);
        filter.extend(doc! {"phase":"running","turn_id":&row.turn_id,"agent_id":&row.agent_id});
        if db
            .collection::<Run>(guild_run::COLLECTION_NAME)
            .update_one(filter, doc! {"$set":{"has_children":true}})
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(invalid());
        }
        for (filter, max) in budgets(
            &row.user_id,
            &row.workspace_id,
            row.root.as_deref().ok_or_else(invalid)?,
            &parent.item,
        ) {
            if links(db).count_documents(filter).session(&mut *tx).await? >= u64::from(max) {
                return Err(AppError::ValidationError(PARTS_FULL.into()));
            }
        }
    }
    let actor = audit_service::AuditActor {
        user_id: row.user_id.clone(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let intent = audit_service::required::intent(
        Some(&actor),
        "assistant.guild.create_reserved",
        Some(json!({
            "agent_id":row.agent_id,"workspace_id":row.workspace_id,"target_agent_id":row.target,
            "owner_kind":row.owner_kind, "automated":row.parent.is_some(),
            "generation":row.generation,"link_id":row.id,"creation_class":"change",
            "decision":if row.child_card{"approved_child_card"}else if row.parent.is_some(){"standing_child_approval"}else{"authorized_root"},
            "parent":row.parent.as_ref().map(|p|&p.item)
        })),
    )?;
    security_effect_service::enqueue_in_session(db, tx, &[intent]).await?;
    let mut saved = bson::to_document(row).map_err(|_| invalid())?;
    saved.insert("creator_hash", digest(&row.creator_ref));
    let mut due = DateTime::now();
    if row.epoch == 1 {
        due = DateTime::from_millis(due.timestamp_millis() + limits::LOCAL_LEASE_MS);
        saved.insert("lease_until", due);
    }
    saved.insert("due_at", due);
    db.collection::<Document>(guild_link::COLLECTION_NAME)
        .insert_one(saved)
        .session(tx)
        .await?;
    Ok(row.id.clone())
}

pub(super) fn refusal(reason: Option<&str>) -> Option<&'static str> {
    Some(match reason? {
        "limit_children" | "limit_descendants" => PARTS_FULL,
        code if let Some(message) = super::super::refusals::message(code) => message,
        "limit_reached" => "This line of workspace work reached its limit. Do not retry.",
        "workspace_stopped" => Refusal::Workspace.message(),
        "owner_refused" => Refusal::Owner.message(),
        "values_required" => Refusal::Values.message(),
        "reviewer_refused" => Refusal::Reviewer.message(),
        "target_stopped" => Refusal::Stopped.message(),
        "giver_refused" => Refusal::Giver.message(),
        "requester_refused" => Refusal::Requester.message(),
        "target_unavailable" => Refusal::Unavailable.message(),
        "not_independent" => {
            "This agent cannot do this part independently. It worked on what it would check, or it is named to review this work or the work above it. Nothing was created. Choose another agent."
        }
        "checks_refused" => {
            "The workspace refused the assignment with checks. Nothing was created. Do not retry without checks."
        }
        "create_refused" => "The workspace refused this assignment.",
        _ => return None,
    })
}

pub(super) fn retry(row: &Link, after: Duration) -> Duration {
    let shift = row.epoch.saturating_sub(1).clamp(0, 8) as u32;
    after.saturating_add(limits::RETURN_RETRY * (1 << shift))
}

pub(super) struct Created {
    pub item: WorkItem,
    pub wait: Option<&'static str>,
}

pub(super) async fn send(
    state: &AppState,
    db: &Database,
    row: &Link,
    inline: bool,
) -> AppResult<(Option<Duration>, Option<Created>)> {
    match Box::pin(attempt(state, db, row, inline)).await {
        Ok((Some(after), _)) => Ok((Some(retry(row, after)), None)),
        Err(AppError::RateLimitedWithRetry { retry_after }) => {
            Ok((Some(retry(row, Duration::from_secs(retry_after))), None))
        }
        other => other,
    }
}

async fn attempt(
    state: &AppState,
    db: &Database,
    row: &Link,
    inline: bool,
) -> AppResult<(Option<Duration>, Option<Created>)> {
    if Utc::now() - row.created_at.to_chrono()
        >= chrono::TimeDelta::days(limits::REPLAY_DAYS) - chrono::TimeDelta::minutes(1)
    {
        store::close(db, row, "create_unknown").await?;
        return Ok((None, None));
    }
    let thread = access::thread(db, row).await?;
    access::local(db, row, &thread).await?;
    let access = Access::load(state, row).await?;
    let target = if row.dispatched {
        None
    } else {
        match Box::pin(access.target(row)).await {
            Ok(t) => Some(t),
            Err(access::TargetError::Retry(after)) => return Ok((Some(after), None)),
            Err(access::TargetError::Refused(r)) => {
                let reason = match r {
                    Refusal::Workspace => "workspace_stopped",
                    Refusal::Owner => "owner_refused",
                    Refusal::Values => "values_required",
                    Refusal::Reviewer => "reviewer_refused",
                    Refusal::Stopped => "target_stopped",
                    Refusal::Giver => "giver_refused",
                    Refusal::Requester => "requester_refused",
                    Refusal::Unavailable => "target_unavailable",
                };
                store::refuse(db, row, reason, inline).await?;
                return Ok((None, None));
            }
        }
    };
    let generation = row.generation.to_string();
    let path = super::super::record::path("create", &generation);
    let context = RecordContext::new(guild_link::COLLECTION_NAME, &row.id, &row.user_id, &path)?;
    let bytes = state
        .encryption_keys
        .decrypt_record(&row.sealed.as_ref().ok_or_else(invalid)?.bytes, &context)
        .await?;
    let body: CreateWorkItem = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    // Replay an uncertain send exactly, even if membership has changed.
    if let (Some(target), Some(id)) = (&target, &body.department_id) {
        match access.department(id, &target.agent.id).await {
            Ok(_) => {}
            Err(access::TargetError::Retry(after)) => return Ok((Some(after), None)),
            Err(access::TargetError::Refused(_)) => {
                store::refuse(db, row, "target_unavailable", inline).await?;
                return Ok((None, None));
            }
        }
    }
    if !body.expected_values.is_empty() {
        if !registration::capability_ready(db, super::super::VALUES_READINESS).await? {
            return Ok((Some(retry(row, Duration::ZERO)), None));
        }
        if target.as_ref().is_some_and(|t| !t.agent.returns_values()) {
            store::refuse(db, row, "values_required", inline).await?;
            return Ok((None, None));
        }
    }
    let wait = target.and_then(|t| t.wait);
    if body.follows_id.as_ref().map(|i| i.as_str()) != row.follows_id.as_deref()
        || (row.follows_id.is_some() && !live(db).await?)
    {
        return Err(invalid());
    }
    let mut client = access.client.clone();
    let mut parent = None;
    if row.parent.is_some() {
        let run = access::parent(db, row).await?;
        if !row.child_card && access.mode(db, row).await? == AccessMode::AskEveryTime {
            return Err(invalid());
        }
        let checked: AppResult<()> = async {
            let parent = Box::pin(ancestry(
                &access,
                &run,
                &row.target,
                row.originator.as_deref(),
                (!row.dispatched).then_some(&body.limits),
            ))
            .await?;
            if !row.dispatched {
                if body.input.is_some() && body.input != parent.input {
                    return Err(invalid());
                }
                let mut active_predecessor = false;
                let check_only = body
                    .checks_id
                    .as_ref()
                    .filter(|id| !body.blocked_by.contains(id));
                for id in body.blocked_by.iter().chain(check_only) {
                    let current = Box::pin(predecessor(&access, &run, id.as_str())).await?;
                    if current.id != *id {
                        return Err(invalid());
                    }
                    active_predecessor |= current.active && body.blocked_by.contains(id);
                }
                if !part_options_ready(db, &body, active_predecessor).await? {
                    return Err(AppError::SecurityReadinessUnavailable);
                }
            }
            Ok(())
        }
        .await;
        match checked {
            Err(error @ AppError::ValidationError(_)) => {
                store::refuse(db, row, "create_refused", inline).await?;
                if inline {
                    return Err(error);
                }
                return Ok((None, None));
            }
            other => other?,
        }
        client = client.during(&worker::held(&run)?);
        parent = Some(run);
    } else if access
        .info
        .coordinator
        .as_ref()
        .unwrap_or(&access.creator)
        .as_str()
        != row.target
    {
        return Err(invalid());
    }
    if thread
        .active_turn
        .as_ref()
        .is_some_and(|t| t.turn_id == row.turn_id && t.stop_requested)
    {
        return Err(invalid());
    }
    store::dispatch(db, row).await?;
    let w = match client
        .create_work_item(&access.workspace, &body, &row.id)
        .await
    {
        Ok(w) => w,
        Err(e) => {
            let retry = access.directory.retry_after(&e);
            if let Some(run) = parent
                && e.ends_run()
            {
                worker::lost(db, &run).await?;
                return Ok((None, None));
            }
            if let Some(wait) = retry {
                return Ok((Some(wait), None));
            }
            let reason = match &e {
                guild_client::Error::Refused(r) if r.problem.code == ErrorCode::NotIndependent => {
                    "not_independent"
                }
                guild_client::Error::Refused(r)
                    if body.checks_id.is_some()
                        && r.problem.code == ErrorCode::InvalidRequest
                        && (r.problem.errors.is_empty()
                            || r.problem.errors.iter().any(|error| {
                                matches!(error.field.as_str(), "/checks_id" | "checks_id")
                            })) =>
                {
                    "checks_refused"
                }
                _ => super::super::refusals::remote(&e).unwrap_or("create_refused"),
            };
            store::refuse(db, row, reason, inline).await?;
            return Ok((None, None));
        }
    };
    access.check(row, &w)?;
    if !matches!(&w.assignee,Some(Assignee::Agent(a)) if a.as_str()==row.target) {
        return Err(invalid());
    }
    // A replayed receipt is authoritative even if the target is now
    // stopped. Its current status can only supply a waiting hint.
    let wait = if row.dispatched {
        Box::pin(access.target(row)).await.ok().and_then(|t| t.wait)
    } else {
        wait
    };
    let result = links(db)
        .update_one(
            owned(row),
            doc! {"$set":{"item":w.id.as_str(),"root":w.root_id.as_str(),"phase":"linked",
            "sealed":null,"due_at":DateTime::now(),"lease_until":null},
            "$pull":{"pending":{"item":{"$ne":w.id.as_str()}}}},
        )
        .await?;
    Ok((
        None,
        (result.matched_count == 1).then_some(Created { item: w, wait }),
    ))
}
