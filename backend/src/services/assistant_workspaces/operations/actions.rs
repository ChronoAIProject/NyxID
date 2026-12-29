//! Only a signed-in person sends these actions. Chat seals the source
//! revision, never a model's copy of the work or the person's credentials.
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
}

#[derive(Deserialize, Serialize)]
struct Choice {
    operation: Operation,
    workspace_id: WorkspaceId,
    member_id: MemberId,
    revision: Revision,
    item: Option<(WorkItemId, Revision)>,
}

fn authorize(
    operation: Operation,
    role: Option<Role>,
    state: Lifecycle,
    stopped: bool,
) -> Result<()> {
    let minimum = if operation == Operation::Repeat {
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

pub(in crate::services::assistant_workspaces) async fn prepare(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> Result<Value> {
    let ws: WorkspaceId =
        serde_json::from_value(args["workspace_id"].clone()).map_err(|_| Error::Invalid)?;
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
    let item = match (operation, args["item"].as_str()) {
        (Operation::Repeat, Some(key)) => {
            let key = Search::normalized(key);
            let w = facts.item(&key).await?;
            if w.workspace_id != ws
                || (w.key != key && w.id.as_str() != key)
                || !crate::services::guild::work_over(&w)
            {
                return Err(Error::Changed);
            }
            Some((w.id, w.revision))
        }
        (Operation::Repeat, None) | (_, Some(_)) => return Err(Error::Invalid),
        _ => None,
    };
    let choice = Choice {
        operation,
        workspace_id: ws,
        member_id: place.member_id.clone(),
        revision: info.revision,
        item,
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
) -> Result<WorkItem> {
    let w: WorkItem = parse(
        &call(state, "getWorkItem", Some(ws), Some(Resource::Item(item)))?
            .send(state, person)
            .await?,
    )?;
    if w.workspace_id != *ws
        || w.id != *item
        || w.revision != revision
        || !crate::services::guild::work_over(&w)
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
    let w = original(state, person, ws, &item, revision).await?;
    create(state, person, w, fields, key, None).await
}

pub(super) struct NewWork {
    pub assignee: Assignment,
    pub due_at: Option<Timestamp>,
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
    let mut body: CreateWorkItem = serde_json::from_value(json!({"title":w.title,"goal":w.goal}))
        .map_err(|_| Error::Invalid)?;
    body.acceptance_criteria = w.acceptance_criteria;
    body.expected_values = w.expected_values;
    body.review = match w.review {
        ReviewPolicy::Unknown => ReviewPolicy::None,
        ReviewPolicy::Leader => {
            if !matches!(assignee, Assignee::Department(_)) {
                body.department_id = Some(w.department_id.ok_or(Error::Changed)?);
            }
            ReviewPolicy::Leader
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
    let made: Created<WorkItemId> = parse(&request.send(state, person).await?)?;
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
    let w = original(state, person, ws, &item, revision).await?;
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
    req.request = req.request.header("Idempotency-Key", d.key.to_string());
    intent.consume(state, person).await?;
    req.send(state, person).await?;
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
