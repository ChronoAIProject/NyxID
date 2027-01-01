//! Only a signed-in person sends these actions. Chat seals the source
//! revision and any proposed edits. Repeats read the original work again.
use super::*;
use crate::services::{
    assistant_acknowledgement_service::{self as acks, ChatAuthority},
    assistant_workspaces::setup::{
        Actor as SetupActor,
        intent::{self, Intent, Kind},
    },
};
use guild_client::contract::work::{ReviewPolicy, WorkItem};

const SOURCE: &str = "nyxid.ai/started_from";

#[derive(Deserialize, Serialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Archive,
    Restore,
    Repeat,
    EditWork,
}

#[derive(Deserialize, Serialize)]
struct Choice {
    operation: Operation,
    workspace_id: WorkspaceId,
    member_id: MemberId,
    revision: Revision,
    item: Option<(WorkItemId, Revision)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edit: Option<EditWork>,
}

fn authorize(
    operation: Operation,
    role: Option<Role>,
    state: Lifecycle,
    stopped: bool,
) -> Result<()> {
    let minimum = if matches!(operation, Operation::Repeat | Operation::EditWork) {
        Role::Member
    } else {
        Role::Owner
    };
    if role < Some(minimum) {
        return Err(Error::Refused);
    }
    let expected = if operation == Operation::Restore {
        Lifecycle::Archived
    } else {
        Lifecycle::Active
    };
    if state != expected || stopped {
        return Err(Error::Changed);
    }
    Ok(())
}

// An older server must never interpret removing one agent as archiving a workspace.
// Seal a separate shape without the workspace operation discriminant.
#[derive(Serialize, Deserialize)]
pub(super) struct AgentChoice {
    pub agent: AgentId,
    pub revision: Revision,
    pub restore: bool,
}

#[derive(Serialize, Deserialize)]
struct AgentIntent {
    workspace_id: WorkspaceId,
    member_id: MemberId,
    revision: Revision,
    target: AgentChoice,
}

pub(super) async fn agent_changes(state: &AppState, owner: &str) -> Result<bool> {
    Ok(needs::enabled(state, owner).await? && contract::changes(state).await)
}

fn authorize_agent(
    restore: bool,
    role: Option<Role>,
    member: &MemberId,
    owner: &AgentOwner,
    removed: bool,
) -> Result<()> {
    if !matches!(role, Some(Role::Admin | Role::Owner))
        && (restore || role != Some(Role::Member) || owner != &AgentOwner::Member(member.clone()))
    {
        return Err(Error::Refused);
    }
    if restore != removed {
        return Err(Error::Changed);
    }
    Ok(())
}

pub(super) async fn find_agent(
    facts: &delegated::WorkspaceFacts<'_>,
    id: &AgentId,
) -> Result<guild_client::contract::runtime::Agent> {
    let mut query = guild_client::contract::runtime::AgentQuery {
        limit: Some(200),
        ..Default::default()
    };
    let mut seen = std::collections::HashSet::new();
    for _ in 0..6 {
        let page = facts.agents(&query).await?;
        if let Some(agent) = page.items.into_iter().find(|agent| &agent.id == id) {
            return Ok(agent);
        }
        let Some(cursor) = page.next_cursor else {
            return Err(Error::Missing);
        };
        if cursor.is_empty() || cursor.len() > 512 || !seen.insert(cursor.clone()) {
            return Err(Error::Unavailable);
        }
        query.cursor = Some(cursor);
    }
    Err(Error::Unavailable)
}

async fn prepare_agent(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
    restore: bool,
) -> Result<Value> {
    if args.get("item").is_some() || !agent_changes(state, &chat.user_id).await? {
        return Err(Error::Refused);
    }
    let agent: AgentId =
        serde_json::from_value(args["agent_id"].clone()).map_err(|_| Error::Invalid)?;
    let source = delegated::source(&state.db, chat)
        .await?
        .ok_or(Error::Refused)?;
    let reader = delegated::Facts::open(state, chat, &source).await?;
    let place = reader
        .memberships()
        .iter()
        .find(|m| args["workspace_id"] == m.workspace_id.as_str())
        .ok_or(Error::Refused)?;
    let facts = reader.select(place).await?;
    let info = facts.info();
    if info.state != Lifecycle::Active {
        return Err(Error::Changed);
    }
    if restore && info.stopped.is_some() {
        return Err(Error::Changed);
    }
    let current = find_agent(&facts, &agent).await?;
    authorize_agent(
        restore,
        Some(place.role),
        &place.member_id,
        &current.owner,
        current.removed.is_some(),
    )?;
    use crate::services::assistant_card_text::{label, line};
    let presentation = crate::models::assistant_acknowledgement::CardPresentation {
        lines: vec![line(
            if restore {
                "Bring {{name}} back to {{detail}}"
            } else {
                "Remove {{name}} from {{detail}}"
            },
            label(&current.name),
            label(&info.name),
        )],
        ..Default::default()
    };
    let choice = AgentIntent {
        workspace_id: info.id.clone(),
        member_id: place.member_id.clone(),
        revision: info.revision,
        target: AgentChoice {
            agent,
            revision: current.revision,
            restore,
        },
    };
    reader.finish().await?;
    SetupActor::Chat(chat).check(state, true).await?;
    let mode = acks::effective_access_mode(&state.db, chat).await?;
    let mut result = intent::prepare_with_card(
        state,
        chat,
        &value(choice)?,
        &starts::deployment(state)?,
        mode,
        if restore { Kind::Action } else { Kind::Archive },
        Some(&presentation),
    )
    .await?;
    result["instructions"] = json!(if restore {
        "Only the signed-in workspace owner or administrator can bring this agent back. Its computer may have to share it again. No work returns. Do not claim completion."
    } else {
        "Explain that active runs end, open work goes back for reassignment and history stays. Replace a missing coordinator in workspace settings or a lead in Departments. Only the signed-in person can remove it. Do not claim completion."
    });
    Ok(result)
}

type Registration = guild_client::contract::runtime::Agent;

async fn check_agent(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    me: &Membership,
    choice: &AgentChoice,
) -> Result<Registration> {
    if !agent_changes(state, &person.user.to_string()).await? {
        return Err(Error::Refused);
    }
    let row: Registration = parse(
        &call(
            state,
            "getAgent",
            Some(ws),
            Some(Resource::Agent(&choice.agent)),
        )?
        .send(state, person)
        .await?,
    )?;
    if row.id != choice.agent || row.revision != choice.revision {
        return Err(Error::Changed);
    }
    authorize_agent(
        choice.restore,
        me.role,
        &me.member_id,
        &row.owner,
        row.removed.is_some(),
    )?;
    Ok(row)
}

pub(super) async fn change_agent(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    choice: AgentChoice,
    key: Uuid,
) -> Result<Value> {
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    let workspace = info(state, person, ws).await?;
    if workspace.state != Lifecycle::Active || (choice.restore && workspace.stopped.is_some()) {
        return Err(Error::Changed);
    }
    let registration = check_agent(state, person, ws, &me, &choice).await?;
    send_agent(state, person, ws, registration, choice, key).await
}

async fn send_agent(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    row: Registration,
    choice: AgentChoice,
    key: Uuid,
) -> Result<Value> {
    let req = if choice.restore {
        let mut req = call(
            state,
            "restoreAgent",
            Some(ws),
            Some(Resource::Agent(&choice.agent)),
        )?
        .at_revision(choice.revision)?;
        req.request = req.request.header("Idempotency-Key", key.to_string());
        req
    } else {
        let mut req = call(
            state,
            "archiveAgent",
            Some(ws),
            Some(Resource::AgentRegistration(
                &row.runtime_id,
                &row.external_id,
            )),
        )?;
        req.request = req.request.query(&ArchiveAgentQuery {
            as_person: Some(true),
        });
        req
    };
    contract::checked(state, req.send(state, person).await).await?;
    Ok(json!({"ok":true}))
}

async fn review_agent(
    state: &AppState,
    person: Person,
    intent: &Intent,
    submit: Option<Decision>,
) -> Result<Value> {
    let choice: AgentIntent =
        serde_json::from_value(intent.payload["args"].clone()).map_err(|_| Error::Unavailable)?;
    let ws = &choice.workspace_id;
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    if me.member_id != choice.member_id {
        return Err(Error::Refused);
    }
    let workspace = info(state, person, ws).await?;
    if workspace.revision != choice.revision
        || workspace.state != Lifecycle::Active
        || (choice.target.restore && workspace.stopped.is_some())
    {
        return Err(Error::Changed);
    }
    let row = check_agent(state, person, ws, &me, &choice.target).await?;
    let operation = if choice.target.restore {
        "restore_agent"
    } else {
        "remove_agent"
    };
    let Some(d) = submit else {
        return Ok(
            json!({"workspace":ws,"name":workspace.name,"conversation":intent.row.conversation_id,
            "button":intent.button,"operation":operation,"member":me.member_id,
            "agent":{"id":row.id,"name":row.name,"revision":choice.target.revision}}),
        );
    };
    if d.expected != operation || d.assignee.is_some() || d.due_at.is_some() {
        return Err(Error::Invalid);
    }
    intent.consume(state, person).await?;
    send_agent(state, person, ws, row, choice.target, d.key).await
}

pub(in crate::services::assistant_workspaces) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> Result<Value> {
    let ws: WorkspaceId =
        serde_json::from_value(args["workspace_id"].clone()).map_err(|_| Error::Invalid)?;
    let editing = args["operation"] == "edit_work";
    if !editing
        && (["title", "goal", "acceptance_criteria", "restart"]
            .iter()
            .any(|k| args.get(*k).is_some())
            || (args.get("revision").is_some() && args["operation"] != "repeat"))
    {
        return Err(Error::Invalid);
    }
    if editing && args.get("revision").is_none() {
        return Err(Error::Invalid);
    }
    if let Some(op @ ("remove_agent" | "restore_agent")) = args["operation"].as_str() {
        return Box::pin(prepare_agent(state, chat, args, op == "restore_agent")).await;
    }
    if args.get("agent_id").is_some() {
        return Err(Error::Invalid);
    }
    let operation: Operation =
        serde_json::from_value(args["operation"].clone()).map_err(|_| Error::Invalid)?;
    let source = delegated::source(&state.db, chat)
        .await?
        .ok_or(Error::Refused)?;
    let reader = delegated::Facts::open(state, chat, &source).await?;
    let place = reader
        .memberships()
        .iter()
        .find(|m| m.workspace_id == ws)
        .ok_or(Error::Refused)?;
    let facts = reader.select(place).await?;
    let info = facts.info();
    authorize(
        operation,
        Some(place.role),
        info.state,
        info.stopped.is_some(),
    )?;
    let mut edit = None;
    let item = match (operation, args["item"].as_str()) {
        (Operation::Repeat | Operation::EditWork, Some(key)) => {
            let key = Search::normalized(key);
            let w = facts.item(&key).await?;
            if w.workspace_id != ws || (w.key != key && w.id.as_str() != key) {
                return Err(Error::Changed);
            }
            if args
                .get("revision")
                .is_some_and(|r| r.as_u64() != Some(w.revision.0))
            {
                reader.finish().await?;
                return Ok(json!({"error":"revision_mismatch","current":{
                    "id":w.id,"status":w.status,"revision":w.revision,
                    "closed":crate::services::guild::work_over(&w)
                },"instructions":"The work changed. Review its current state before deciding again. No change was prepared."}));
            }
            if editing == crate::services::guild::work_over(&w) {
                return Err(Error::Changed);
            }
            if editing {
                let mut fields = args.clone();
                let object = fields.as_object_mut().ok_or(Error::Invalid)?;
                object.remove("operation");
                object.remove("workspace_id");
                fields["item"] = json!(w.id);
                let mut change: EditWork =
                    serde_json::from_value(fields).map_err(|_| Error::Invalid)?;
                change.title = change.title.filter(|v| v != &w.title);
                change.goal = change.goal.filter(|v| v != &w.goal);
                change.acceptance_criteria = change
                    .acceptance_criteria
                    .filter(|v| v != &w.acceptance_criteria);
                change.patch()?;
                change.visible(&w.acceptance_criteria)?;
                edit = Some(change);
                None
            } else {
                Some((w.id, w.revision))
            }
        }
        (Operation::Repeat | Operation::EditWork, None) | (_, Some(_)) => {
            return Err(Error::Invalid);
        }
        _ => None,
    };
    let choice = Choice {
        operation,
        workspace_id: ws,
        member_id: place.member_id.clone(),
        revision: info.revision,
        item,
        edit,
    };
    reader.finish().await?;
    SetupActor::Chat(chat).check(state, true).await?;
    let mode = acks::effective_access_mode(&state.db, chat).await?;
    let kind = if operation == Operation::Archive {
        Kind::Archive
    } else {
        Kind::Action
    };
    let mut result = intent::prepare(
        state,
        chat,
        &value(choice)?,
        &starts::deployment(state)?,
        mode,
        kind,
    )
    .await?;
    result["instructions"] = json!(match operation {
        Operation::EditWork =>
            "Show the proposed changes for the signed-in person to confirm. Only their click edits the work. If the save reports agent=not_told with reason=cannot_hear, the text is saved. The person can restart from the notice. Do not propose the same edit again.",
        Operation::Repeat =>
            "Explain the card. Failed work restarts where allowed and can repeat actions. Otherwise choose a recipient and a new due date if needed. Only the signed-in click sends work. Do not create a second item or claim success.",
        Operation::Archive =>
            "Explain that running and queued work can continue. Close open work first to stop it. The owner can archive with one click on the card. Do not claim completion.",
        Operation::Restore =>
            "The owner can restore with one click. Remind them to replace invitations and workspace questions and check agent sharing. Do not claim completion.",
    });
    Ok(result)
}

async fn info(state: &AppState, person: Person, ws: &WorkspaceId) -> Result<Workspace> {
    let current: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
            .send(state, person)
            .await?,
    )?;
    if current.id != *ws {
        return Err(Error::Unavailable);
    }
    Ok(current)
}

pub(super) async fn lifecycle(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    revision: Revision,
    archive: bool,
    key: Uuid,
) -> Result<Value> {
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    if me.role != Some(Role::Owner) {
        return Err(Error::Refused);
    }
    let current = info(state, person, ws).await?;
    let op = if archive {
        Operation::Archive
    } else {
        Operation::Restore
    };
    authorize(op, me.role, current.state, current.stopped.is_some())?;
    if current.revision != revision {
        return Err(Error::Changed);
    }
    change_state(state, person, &current, archive, key, None).await
}

async fn change_state(
    state: &AppState,
    person: Person,
    current: &Workspace,
    archive: bool,
    key: Uuid,
    intent: Option<&Intent>,
) -> Result<Value> {
    let target = if archive {
        Lifecycle::Archived
    } else {
        Lifecycle::Active
    };
    let mut request =
        call(state, "updateWorkspace", Some(&current.id), None)?.at_revision(current.revision)?;
    request.request = request
        .request
        .header("Idempotency-Key", key.to_string())
        .json(&UpdateWorkspace {
            state: Some(target),
            ..Default::default()
        });
    if let Some(intent) = intent {
        intent.consume(state, person).await?;
    }
    let result = match request.send(state, person).await {
        Ok(bytes) => parse::<Workspace>(&bytes).ok(),
        Err(Error::Unavailable) => None,
        Err(e) => return Err(e),
    };
    let result = match result {
        Some(v) => v,
        None => info(state, person, &current.id).await?,
    };
    if result.id != current.id || result.state != target || result.revision <= current.revision {
        return Err(Error::Changed);
    }
    Ok(json!({"ok":true}))
}

async fn original(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    item: &WorkItemId,
    revision: Revision,
    closed: bool,
) -> Result<WorkItem> {
    let w: WorkItem = parse(
        &call(state, "getWorkItem", Some(ws), Some(Resource::Item(item)))?
            .send(state, person)
            .await?,
    )?;
    if w.workspace_id != *ws
        || w.id != *item
        || w.revision != revision
        || crate::services::guild::work_over(&w) != closed
    {
        return Err(Error::Changed);
    }
    Ok(w)
}

async fn restartable(
    state: &AppState,
    person: Person,
    me: &Membership,
    w: &WorkItem,
) -> Result<bool> {
    if w.status != Status::Failed {
        return Ok(false);
    }
    // The contract only permits agents as department leaders.
    if me.role < Some(Role::Admin) && me.member_id != w.originator {
        return Ok(false);
    }
    match &w.parent_id {
        Some(parent) => parent_open(state, person, &w.workspace_id, parent).await,
        None => Ok(true),
    }
}

pub(super) async fn copy(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    item: WorkItemId,
    revision: Revision,
    fields: NewWork,
    key: Uuid,
) -> Result<Value> {
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    if me.role < Some(Role::Member) {
        return Err(Error::Refused);
    }
    let w = original(state, person, ws, &item, revision, true).await?;
    create(state, person, w, fields, key, None).await
}

pub(super) struct NewWork {
    pub assignee: Assignment,
    pub due_at: Option<Timestamp>,
    pub goal: Option<String>,
}

async fn create(
    state: &AppState,
    person: Person,
    w: WorkItem,
    fields: NewWork,
    key: Uuid,
    intent: Option<&Intent>,
) -> Result<Value> {
    let assignee: Assignee = fields.assignee.into();
    if fields
        .due_at
        .is_some_and(|t| t.0.as_millisecond() <= chrono::Utc::now().timestamp_millis())
        || matches!(
            (&w.review, &assignee),
            (ReviewPolicy::Reviewer { reviewer: Party::Agent(r) }, Assignee::Agent(a)) if a == r
        )
    {
        return Err(Error::Invalid);
    }
    let goal = match fields.goal {
        Some(goal) => text(goal, 20000)?,
        None => w.goal,
    };
    let mut body: CreateWorkItem =
        serde_json::from_value(json!({"title":w.title,"goal":goal})).map_err(|_| Error::Invalid)?;
    body.acceptance_criteria = w.acceptance_criteria;
    body.expected_values = w.expected_values;
    body.review = match w.review {
        ReviewPolicy::Unknown => ReviewPolicy::None,
        leader @ ReviewPolicy::Leader { .. } => {
            if !matches!(assignee, Assignee::Department { .. }) {
                body.department_id = Some(w.department_id.ok_or(Error::Changed)?);
            }
            leader
        }
        other => other,
    };
    body.limits.max_revisions = w.limits.max_revisions;
    body.assignee = Some(assignee);
    body.due_at = fields.due_at;
    body.extensions.0.insert(SOURCE.into(), json!(w.id));
    let mut request = call(state, "createWorkItem", Some(&w.workspace_id), None)?;
    request.request = request
        .request
        .header("Idempotency-Key", key.to_string())
        .json(&body);
    if let Some(intent) = intent {
        intent.consume(state, person).await?;
    }
    let bytes = request
        .send_checked(
            person.bearer(state).await?,
            None,
            Some(ResponseContext::Copy),
        )
        .await?;
    let made: Created<WorkItemId> = parse(&bytes)?;
    value(made)
}

pub(super) struct Decision {
    pub key: Uuid,
    pub assignee: Option<Assignment>,
    pub due_at: Option<Timestamp>,
    pub expected: String,
}

pub(super) async fn review(
    state: &AppState,
    person: Person,
    id: &str,
    submit: Option<Decision>,
) -> Result<Value> {
    SetupActor::Human(person).check(state, true).await?;
    let intent = intent::open_for(state, person, id, Kind::Action).await?;
    if intent.payload["deployment"] != starts::deployment(state)? {
        return Err(Error::Changed);
    }
    if intent.payload["args"].get("target").is_some() {
        return Box::pin(review_agent(state, person, &intent, submit)).await;
    }
    let choice: Choice =
        serde_json::from_value(intent.payload["args"].clone()).map_err(|_| Error::Unavailable)?;
    let ws = &choice.workspace_id;
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    if me.member_id != choice.member_id {
        return Err(Error::Refused);
    }
    let current = info(state, person, ws).await?;
    authorize(
        choice.operation,
        me.role,
        current.state,
        current.stopped.is_some(),
    )?;
    if current.revision != choice.revision {
        return Err(Error::Changed);
    }
    let mut preview = json!({"workspace":ws,"name":current.name,"conversation":intent.row.conversation_id,
        "button":intent.button,"operation":choice.operation,"member":me.member_id});
    if choice.operation == Operation::EditWork {
        let edit = choice.edit.ok_or(Error::Invalid)?;
        let w = original(state, person, ws, &edit.item, edit.revision, false).await?;
        let Some(d) = submit else {
            preview["key"] = json!(w.key);
            preview["edit"] = value(edit)?;
            return Ok(preview);
        };
        if d.expected != "edit_work" || d.assignee.is_some() || d.due_at.is_some() {
            return Err(Error::Invalid);
        }
        intent.consume(state, person).await?;
        return Box::pin(edit.save(state, person, ws, d.key)).await;
    }
    let Some((item, revision)) = choice.item else {
        let Some(d) = submit else { return Ok(preview) };
        if preview["operation"] != d.expected || d.assignee.is_some() || d.due_at.is_some() {
            return Err(Error::Invalid);
        }
        return change_state(
            state,
            person,
            &current,
            choice.operation == Operation::Archive,
            d.key,
            Some(&intent),
        )
        .await;
    };
    let w = original(state, person, ws, &item, revision, true).await?;
    let restart = restartable(state, person, &me, &w).await?;
    preview["operation"] = json!(if restart { "restart" } else { "copy" });
    let Some(d) = submit else {
        let mut safe: Item = serde_json::from_value(value(&w)?).map_err(|_| Error::Unavailable)?;
        safe.result = None;
        safe.failure = None;
        preview["item"] = value(safe)?;
        return Ok(preview);
    };
    if preview["operation"] != d.expected {
        return Err(Error::Changed);
    }
    if !restart {
        let fields = NewWork {
            assignee: d.assignee.ok_or(Error::Invalid)?,
            due_at: d.due_at,
            goal: None,
        };
        return Box::pin(create(state, person, w, fields, d.key, Some(&intent))).await;
    }
    if d.assignee.is_some() || d.due_at.is_some() {
        return Err(Error::Invalid);
    }
    let mut req = call(
        state,
        "startWorkItem",
        Some(ws),
        Some(Resource::Item(&item)),
    )?;
    req = req.viewed(state, Some(revision)).await?;
    req.request = req.request.header("Idempotency-Key", d.key.to_string());
    intent.consume(state, person).await?;
    contract::checked(state, req.send(state, person).await).await?;
    Ok(json!({"ok":true}))
}

pub(super) async fn source_link(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    item: &Item,
) -> Option<Value> {
    let id: WorkItemId = serde_json::from_value(item.extensions.get(SOURCE)?.clone()).ok()?;
    if id == item.id {
        return None;
    }
    #[derive(Deserialize)]
    struct Link {
        workspace_id: WorkspaceId,
        id: WorkItemId,
        key: String,
    }
    let request = call(state, "getWorkItem", Some(ws), Some(Resource::Item(&id))).ok()?;
    let bytes = tokio::time::timeout(Duration::from_secs(2), request.send(state, person))
        .await
        .ok()?
        .ok()?;
    let link: Link = parse(&bytes).ok()?;
    (link.id == id && link.workspace_id == *ws).then(|| json!({"id":id,"key":link.key}))
}
