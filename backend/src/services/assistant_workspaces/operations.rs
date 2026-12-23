//! The pinned client's high-level methods collect the entire reply (including errors).
//! Use its operation table, IDs, input types and pages with a streaming size limit.
use std::time::Duration;

use guild_client::contract::{
    ask::{Answer, AnswerAsk, AskBody, AskState, Choice, Verdict},
    common::{Actor, Assignee, Fence, Page, Party, Revision, Timestamp},
    ids::{
        AgentId, AskId, CommentId, DepartmentId, GuidanceId, MemberId, RunId, RuntimeId,
        WorkItemId, WorkspaceId,
    },
    lifecycle::Status,
    operation::{Method, OPERATIONS, Repeat},
    org::{CreateWorkspace, Lifecycle, Owner, Role, UpdateWorkspace},
    runtime::{AgentAccess, AgentOwner, AgentState, DeliveryState, Scope},
    work::{Assign, Close, CloseAs, CreateComment, CreateWorkItem, Hold, Resume, RunState},
};
use reqwest::{RequestBuilder, StatusCode, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{AppState, Person, Uuid};
use crate::errors::AppError;

mod connection;
mod invitations;

const PAGE_SIZE: usize = 30;
const MAX_REPLY: usize = 2 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub(crate) enum Error {
    Reason(StatusCode, &'static str),
    Invalid,
    Refused,
    Missing,
    Conflict,
    Changed,
    Busy,
    Unavailable,
}

impl From<AppError> for Error {
    fn from(error: AppError) -> Self {
        match error {
            AppError::Forbidden(_) => Self::Refused,
            _ => Self::Unavailable,
        }
    }
}

impl Error {
    // The remote detail is developer text. Only public problem codes may reach the UI.
    fn problem(status: StatusCode, bytes: &[u8]) -> Self {
        #[derive(Deserialize)]
        struct Problem {
            code: String,
        }
        let fallback = Self::status(status);
        let Ok(problem) = parse::<Problem>(bytes) else {
            return fallback;
        };
        let reason = match (status.as_u16(), problem.code.as_str()) {
            (409, "already_answered") => "already_answered",
            (409, "open_children") => "open_children",
            (409, "invalid_state") => "invalid_state",
            (409, "idempotency_conflict") => "idempotency_conflict",
            (409, "idempotency_in_flight") => "idempotency_in_flight",
            (409, "already_exists") => "already_exists",
            (403, "person_required") => "person_required",
            (403 | 409, "not_independent") => "not_independent",
            (409 | 429, "limit_reached") => "limit_reached",
            _ => return fallback,
        };
        Self::Reason(status, reason)
    }

    pub(super) fn status(status: StatusCode) -> Self {
        match status.as_u16() {
            400 | 422 => Self::Invalid,
            401 | 403 => Self::Refused,
            404 => Self::Missing,
            409 => Self::Conflict,
            412 => Self::Changed,
            429 => Self::Busy,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum View {
    Mine,
    Workspace,
    Identity,
    Agents,
    Connections,
    Members,
    Work,
    Item,
    Parts,
    Runs,
    Comments,
    Messages,
    Questions,
    Invitations,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Read {
    view: View,
    workspace: Option<WorkspaceId>,
    item: Option<WorkItemId>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    workspace: Option<WorkspaceId>,
    key: Uuid,
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    NewWorkspace {
        name: String,
        key_prefix: String,
        organization: Option<Uuid>,
        access: Option<Access>,
    },
    Settings {
        name: String,
        revision: Revision,
        access: Option<Access>,
    },
    Create {
        title: String,
        goal: String,
        assignee: Option<AgentId>,
    },
    Comment {
        item: WorkItemId,
        text: String,
    },
    Answer {
        ask: AskId,
        text: String,
    },
    Review {
        ask: AskId,
        approve: bool,
        feedback: String,
    },
    Assign {
        item: WorkItemId,
        assignee: AgentId,
    },
    Start {
        item: WorkItemId,
    },
    Route {
        ask: AskId,
        assignee: AgentId,
    },
    Decide {
        ask: AskId,
        choice: Choice,
        assignee: Option<AgentId>,
    },
    ConnectNyxid {},
    CreateInvitation {
        role: Role,
    },
    RevokeInvitation {
        invitation: invitations::Id,
    },
    PreviewInvitation {
        invitation: invitations::Id,
        token: zeroize::Zeroizing<String>,
    },
    AcceptInvitation {
        invitation: invitations::Id,
        token: zeroize::Zeroizing<String>,
    },
    Resume {
        item: WorkItemId,
        run: RunId,
    },
    Cancel {
        item: WorkItemId,
        reason: String,
    },
}

// Positive projections only. Do not serialize resources, runtime URLs, key IDs,
// arbitrary output, input, extensions, or authorization links.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Access {
    Members,
    InviteOnly,
}

#[derive(Deserialize)]
struct Me {
    subject: String,
    memberships: Vec<Membership>,
}

#[derive(Deserialize)]
struct Membership {
    workspace_id: WorkspaceId,
    member_id: MemberId,
}

#[derive(Deserialize)]
struct Found {
    workspaces: Vec<Place>,
    can_create_for: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Place {
    id: WorkspaceId,
    name: String,
    owner: Owner,
    state: Lifecycle,
    role: Role,
    entered: bool,
}

#[derive(Deserialize, Serialize)]
struct Workspace {
    id: WorkspaceId,
    name: String,
    owner: Owner,
    state: Lifecycle,
    revision: Revision,
    organization_access: Option<Access>,
    spend_unit: Option<String>,
    #[serde(skip_deserializing)]
    nyxid_runtime: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Agent {
    id: AgentId,
    name: String,
    runtime_id: RuntimeId,
    owner: AgentOwner,
    access: AgentAccess,
    state: AgentState,
    enabled: bool,
}

#[derive(Deserialize, Serialize)]
struct Member {
    id: MemberId,
    display_name: String,
}

#[derive(Deserialize, Serialize)]
struct Connection {
    runtime_id: RuntimeId,
    delivery_state: DeliveryState,
    scopes: Vec<Scope>,
}

#[derive(Deserialize, Serialize)]
struct Item {
    id: WorkItemId,
    key: String,
    title: String,
    goal: String,
    status: Status,
    originator: MemberId,
    parent_id: Option<WorkItemId>,
    department_id: Option<DepartmentId>,
    #[serde(skip_deserializing)]
    leader: Option<Party>,
    #[serde(skip_deserializing)]
    parent_open: Option<bool>,
    assignee: Option<Assignee>,
    waiting_for: Option<Waiting>,
    #[serde(skip_serializing)]
    fence: Option<Fence>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    resume_run: Option<RunId>,
    holds: Vec<Hold>,
    blocked_by: Vec<WorkItemId>,
    acceptance_criteria: Vec<String>,
    result: Option<Submission>,
    failure: Option<Failure>,
}

#[derive(Deserialize, Serialize)]
struct Waiting {
    #[serde(rename = "type")]
    kind: String,
    reason: Option<String>,
    until: Option<Timestamp>,
}

#[derive(Deserialize, Serialize)]
struct Submission {
    summary: String,
}

#[derive(Deserialize, Serialize)]
struct Failure {
    message: String,
}

#[derive(Deserialize, Serialize)]
struct Run {
    id: RunId,
    state: RunState,
    holder: Party,
    started_at: Timestamp,
    progress: Option<Progress>,
    note: Option<String>,
    result: Option<Submission>,
    failure: Option<Failure>,
}

#[derive(Deserialize, Serialize)]
struct Progress {
    message: String,
    percent: Option<u8>,
}

#[derive(Deserialize, Serialize)]
struct Comment {
    id: CommentId,
    author: Actor,
    text: String,
    created_at: Timestamp,
}

#[derive(Deserialize, Serialize)]
struct Message {
    id: GuidanceId,
    from: Actor,
    text: String,
    created_at: Timestamp,
}

#[derive(Deserialize, Serialize)]
struct Question {
    id: AskId,
    from: Actor,
    to: Party,
    state: AskState,
    body: AskBody,
    answer: Option<Answer>,
}

#[derive(Deserialize, Serialize)]
struct Created<T> {
    id: T,
}

type Result<T> = std::result::Result<T, Error>;

fn value(body: impl Serialize) -> Result<Value> {
    serde_json::to_value(body).map_err(|_| Error::Unavailable)
}

fn page<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<Value> {
    let page: Page<T> = parse(bytes)?;
    if page.items.len() > PAGE_SIZE || page.next_cursor.as_ref().is_some_and(|v| v.len() > 512) {
        return Err(Error::Unavailable);
    }
    value(page)
}

fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| Error::Unavailable)
}

fn text(input: String, limit: usize) -> Result<String> {
    if input.trim().is_empty() || input.chars().count() > limit {
        Err(Error::Invalid)
    } else {
        Ok(input)
    }
}

pub(super) struct Call {
    pub request: RequestBuilder,
    pub success: u16,
}

// All substitutions come from the contract's validated ID newtypes.
pub(super) fn call(
    state: &AppState,
    name: &'static str,
    ws: Option<&WorkspaceId>,
    item: Option<&WorkItemId>,
    ask: Option<&AskId>,
) -> Result<Call> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let op = OPERATIONS
        .iter()
        .find(|o| o.id == name)
        .ok_or(Error::Unavailable)?;
    let mut path = op.path.to_owned();
    if let Some(id) = ws {
        path = path.replace("{workspace_id}", id.as_str());
    }
    if let Some(id) = item {
        path = path.replace("{work_item_id}", id.as_str());
    }
    if let Some(id) = ask {
        path = path.replace("{ask_id}", id.as_str());
    }
    let url = format!("{}{path}", config.base);
    if path.contains('{') {
        return Err(Error::Invalid);
    }
    // Fail closed on any change to the shared contract’s repeat requirements.
    let request = match (op.method, op.repeat) {
        (Method::Get, Repeat::Safe) => config.http.get(url),
        (Method::Post, Repeat::Key) => config.http.post(url),
        (Method::Patch, Repeat::KeyAndRevision) if name == "updateWorkspace" => {
            config.http.patch(url)
        }
        _ => return Err(Error::Unavailable),
    };
    Ok(Call {
        request,
        success: op.success(),
    })
}

impl Call {
    async fn send(self, state: &AppState, person: Person) -> Result<Vec<u8>> {
        self.send_with(person.bearer(state).await?).await
    }

    async fn send_with(self, bearer: header::HeaderValue) -> Result<Vec<u8>> {
        let mut response = self
            .request
            .header(header::AUTHORIZATION, bearer.clone())
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        let status = response.status();
        let failure = status.as_u16() != self.success;
        let limit = if failure { 32 * 1024 } else { MAX_REPLY };
        if response.content_length().is_some_and(|n| n > limit as u64) {
            return Err(Error::Unavailable);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
            if bytes.len() + chunk.len() > limit {
                return Err(Error::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        if failure {
            return Err(Error::problem(status, &bytes));
        }
        // Reject even a nominal success that echoes the request credential.
        let token = &bearer.as_bytes()[7..];
        if bytes.windows(token.len()).any(|part| part == token) {
            return Err(Error::Unavailable);
        }
        Ok(bytes)
    }
}

// This is the only operation which may name a person. Its operation and
// request type postdate the worker's client pin. No browser-supplied fields.
#[derive(Serialize)]
struct FindWorkspaces<'a> {
    subject: &'a str,
    organization_ids: &'a [&'a str],
}

async fn directory(state: &AppState, person: Person) -> Result<Value> {
    use crate::services::{
        organization_directory::{self, Audience},
        service_account_service,
    };
    use std::collections::{HashMap, HashSet};

    person.check(state).await?;
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let account = state.guild.as_ref().ok_or(Error::Refused)?;
    let subject = person.user.to_string();
    let memberships = organization_directory::lookup(
        &state.db,
        bson::doc! {"member_user_id":&subject},
        Audience::Userinfo { names: true },
    )
    .await?;
    let ids: Vec<_> = memberships
        .iter()
        .map(|row| row.org_user_id.as_str())
        .collect();
    let credential = service_account_service::authenticate_client_credentials(
        &state.db,
        &state.config,
        &state.jwt_keys,
        &account.service_account_id,
        account.service_account_secret.expose(),
        None,
    )
    .await
    .map_err(|_| Error::Unavailable)?;
    let bearer = super::secret_header(zeroize::Zeroizing::new(credential.access_token))?;
    let mut workspaces = vec![];
    let mut seen = HashSet::new();
    let mut allowed = HashSet::new();
    let mut total = 0;
    // A subject with no organizations can still have personal memberships.
    for start in (0..ids.len().max(1)).step_by(100) {
        let organization_ids = &ids[start..ids.len().min(start + 100)];
        person.check(state).await?;
        let bytes = Call {
            request: config
                .http
                .post(format!("{}/v1/people/workspaces", config.base))
                .json(&FindWorkspaces {
                    subject: &subject,
                    organization_ids,
                }),
            success: 200,
        }
        .send_with(bearer.clone())
        .await?;
        total += bytes.len();
        if total > MAX_REPLY {
            return Err(Error::Unavailable);
        }
        let found: Found = parse(&bytes)?;
        for id in found.can_create_for {
            if !organization_ids.contains(&id.as_str()) {
                return Err(Error::Unavailable);
            }
            allowed.insert(id);
        }
        for place in found.workspaces {
            if seen.insert(place.id.clone()) {
                workspaces.push(place);
            }
        }
    }
    person.check(state).await?;
    let can_create_for: Vec<_> = memberships
        .iter()
        .filter(|row| allowed.contains(&row.org_user_id))
        .map(|row| json!({"id":row.org_user_id,"name":row.name}))
        .collect();
    let organizations: HashMap<_, _> = memberships
        .iter()
        .filter(|row| {
            workspaces
                .iter()
                .any(|w| matches!(&w.owner, Owner::Organization(id) if *id == row.org_user_id))
        })
        .map(|row| (&row.org_user_id, &row.name))
        .collect();
    let result = json!({"workspaces":workspaces,"can_create_for":can_create_for,"organizations":organizations});
    if serde_json::to_vec(&result)
        .map_err(|_| Error::Unavailable)?
        .len()
        > MAX_REPLY
    {
        return Err(Error::Unavailable);
    }
    Ok(result)
}

// Only a person viewing this exact item can learn the paused run. Never
// accept an early resume against a running turn, or infer a pause from text.
async fn detail(state: &AppState, ws: &WorkspaceId, id: &WorkItemId, bytes: &[u8]) -> Result<Item> {
    let mut item = parse::<Item>(bytes)?;
    if &item.id != id {
        return Err(Error::Unavailable);
    }
    if item.status == Status::Waiting
        && item
            .waiting_for
            .as_ref()
            .is_some_and(|w| w.kind == "authorization")
        && let Some(fence) = item.fence.and_then(|f| i64::try_from(f.0).ok())
    {
        let row = state
            .db
            .collection::<bson::Document>(crate::models::guild_run::COLLECTION_NAME)
            .find_one(
                bson::doc! {"workspace_id":ws.as_str(),"item":id.as_str(),"fence":fence,
                "restart_pause":true},
            )
            .projection(bson::doc! {"run_id":1})
            .await
            .map_err(|_| Error::Unavailable)?;
        item.resume_run = row.and_then(|d| d.get_str("run_id").ok()?.to_owned().try_into().ok());
    }
    Ok(item)
}

pub(crate) async fn read(state: &AppState, person: Person, query: Read) -> Result<Value> {
    person.admit(state).await?;
    let Read {
        view,
        workspace,
        item,
        cursor,
    } = query;
    if cursor
        .as_ref()
        .is_some_and(|c| c.is_empty() || c.len() > 512)
    {
        return Err(Error::Invalid);
    }
    let name = match view {
        View::Invitations => {
            if item.is_some() {
                return Err(Error::Invalid);
            }
            return invitations::list(state, person, workspace.ok_or(Error::Invalid)?, cursor)
                .await;
        }
        View::Mine => {
            if workspace.is_some() || item.is_some() || cursor.is_some() {
                return Err(Error::Invalid);
            }
            return tokio::time::timeout(Duration::from_secs(15), directory(state, person))
                .await
                .map_err(|_| Error::Unavailable)?;
        }
        View::Identity => "getMe",
        View::Workspace => "getWorkspace",
        View::Agents => "listAgents",
        View::Members => "listMembers",
        View::Connections => "listConnections",
        View::Work | View::Parts => "listWorkItems",
        View::Item => "getWorkItem",
        View::Runs => "listRuns",
        View::Comments => "listComments",
        View::Messages => "listGuidance",
        View::Questions => "listAsks",
    };
    let mut request = call(state, name, workspace.as_ref(), item.as_ref(), None)?;
    if !matches!(view, View::Identity | View::Workspace | View::Item) {
        request.request = request.request.query(&[("limit", PAGE_SIZE)]);
        if let Some(cursor) = cursor {
            request.request = request.request.query(&[("cursor", cursor)]);
        }
        if matches!(view, View::Questions | View::Parts) {
            let field = if matches!(view, View::Questions) {
                "work_item_id"
            } else {
                "parent_id"
            };
            request.request = request
                .request
                .query(&[(field, item.as_ref().ok_or(Error::Invalid)?)]);
        }
    }
    let bytes = request.send(state, person).await?;
    match view {
        View::Mine | View::Invitations => Err(Error::Invalid),
        View::Identity => {
            let me: Me = parse(&bytes)?;
            if me.subject != person.user.to_string() {
                return Err(Error::Refused);
            }
            let id = workspace.ok_or(Error::Invalid)?;
            let member = me.memberships.into_iter().find(|m| m.workspace_id == id);
            value(member.map(|m| m.member_id))
        }
        View::Workspace => {
            let mut place: Workspace = parse(&bytes)?;
            place.nyxid_runtime = state.guild.as_ref().map(|config| config.runtime_id.clone());
            value(place)
        }
        View::Agents => page::<Agent>(&bytes),
        View::Members => page::<Member>(&bytes),
        View::Connections => page::<Connection>(&bytes),
        View::Work | View::Parts => page::<Item>(&bytes),
        View::Item => {
            let mut detail = detail(
                state,
                workspace.as_ref().ok_or(Error::Invalid)?,
                item.as_ref().ok_or(Error::Invalid)?,
                &bytes,
            )
            .await?;
            if let Some(id) = &detail.department_id {
                detail.leader =
                    leader(state, person, workspace.as_ref().ok_or(Error::Invalid)?, id)
                        .await
                        .ok()
                        .flatten();
            }
            if matches!(detail.status, Status::Failed)
                && let Some(parent) = &detail.parent_id
            {
                detail.parent_open = parent_open(
                    state,
                    person,
                    workspace.as_ref().ok_or(Error::Invalid)?,
                    parent,
                )
                .await
                .ok();
            }
            value(detail)
        }
        View::Runs => page::<Run>(&bytes),
        View::Comments => page::<Comment>(&bytes),
        View::Messages => page::<Message>(&bytes),
        View::Questions => page::<Question>(&bytes),
    }
}

// Optional planning facts. An unavailable lookup hides the corresponding
// control without hiding the work item or guessing at a person's authority.
async fn leader(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &DepartmentId,
) -> Result<Option<Party>> {
    #[derive(Deserialize)]
    struct Department {
        leader: Party,
        state: Lifecycle,
    }
    let op = OPERATIONS
        .iter()
        .find(|o| {
            o.id == "getDepartment" && matches!((o.method, o.repeat), (Method::Get, Repeat::Safe))
        })
        .ok_or(Error::Unavailable)?;
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let path = op
        .path
        .replace("{workspace_id}", ws.as_str())
        .replace("{department_id}", id.as_str());
    let bytes = Call {
        request: config.http.get(format!("{}{path}", config.base)),
        success: op.success(),
    }
    .send(state, person)
    .await?;
    let department: Department = parse(&bytes)?;
    Ok(matches!(department.state, Lifecycle::Active).then_some(department.leader))
}

async fn parent_open(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &WorkItemId,
) -> Result<bool> {
    #[derive(Deserialize)]
    struct Parent {
        status: Status,
    }
    let bytes = call(state, "getWorkItem", Some(ws), Some(id), None)?
        .send(state, person)
        .await?;
    Ok(matches!(
        parse::<Parent>(&bytes)?.status,
        Status::Backlog | Status::Queued | Status::Working | Status::Waiting | Status::InReview
    ))
}

pub(crate) async fn change(state: &AppState, person: Person, change: Change) -> Result<Value> {
    person.admit(state).await?;
    let Change {
        workspace,
        key,
        action,
    } = change;
    let ws = workspace.as_ref();
    let new_workspace = matches!(action, Action::NewWorkspace { .. });
    if new_workspace != ws.is_none() {
        return Err(Error::Invalid);
    }
    let creating = matches!(action, Action::Create { .. });
    let (mut request, body) = match action {
        Action::ConnectNyxid {} => {
            return tokio::time::timeout(
                Duration::from_secs(15),
                connection::connect(state, person, ws.ok_or(Error::Invalid)?),
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        }
        Action::CreateInvitation { .. }
        | Action::RevokeInvitation { .. }
        | Action::PreviewInvitation { .. }
        | Action::AcceptInvitation { .. } => {
            return invitations::change(state, person, ws.ok_or(Error::Invalid)?, key, action)
                .await;
        }
        Action::Start { item } => {
            let mut start = call(state, "startWorkItem", ws, Some(&item), None)?;
            start.request = start.request.header("Idempotency-Key", key.to_string());
            start.send(state, person).await?;
            return Ok(json!({"ok":true}));
        }
        Action::Assign { item, assignee } => (
            call(state, "assignWorkItem", ws, Some(&item), None)?,
            value(Assign {
                assignee: Some(Assignee::Agent(assignee)),
                note: String::new(),
            })?,
        ),
        Action::Route { ask, assignee } => (
            call(state, "answerAsk", ws, None, Some(&ask))?,
            value(AnswerAsk {
                answer: Answer::Routing {
                    assignee: Party::Agent(assignee),
                    note: String::new(),
                },
                usage: None,
            })?,
        ),
        Action::Decide {
            ask,
            choice,
            assignee,
        } => {
            if matches!(choice, Choice::Unknown)
                || matches!(choice, Choice::Reassign) != assignee.is_some()
            {
                return Err(Error::Invalid);
            }
            (
                call(state, "answerAsk", ws, None, Some(&ask))?,
                value(AnswerAsk {
                    answer: Answer::Decision {
                        choice,
                        assignee: assignee.map(Assignee::Agent),
                        note: String::new(),
                    },
                    usage: None,
                })?,
            )
        }
        Action::NewWorkspace {
            name,
            key_prefix,
            organization,
            access,
        } => {
            if !(2..=10).contains(&key_prefix.len())
                || !key_prefix.as_bytes()[0].is_ascii_uppercase()
                || !key_prefix
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                || (access.is_some() && organization.is_none())
            {
                return Err(Error::Invalid);
            }
            let owner = match organization {
                Some(id) => Owner::Organization(id.to_string()),
                None => Owner::Person(person.user.to_string()),
            };
            let mut body = value(CreateWorkspace {
                owner,
                name: text(name, 100)?,
                key_prefix,
                spend_unit: Some("credit".into()),
                limits: Default::default(),
                extensions: Default::default(),
            })?;
            if let Some(access) = access {
                body["organization_access"] = value(access)?;
            }
            (call(state, "createWorkspace", None, None, None)?, body)
        }
        Action::Settings {
            name,
            revision,
            access,
        } => {
            if !(1..=9_007_199_254_740_991).contains(&revision.0) {
                return Err(Error::Invalid);
            }
            let mut request = call(state, "updateWorkspace", ws, None, None)?;
            request.request = request
                .request
                .header(header::IF_MATCH, format!("\"{}\"", revision.0));
            let mut body = value(UpdateWorkspace {
                name: Some(text(name, 100)?),
                ..Default::default()
            })?;
            if let Some(access) = access {
                body["organization_access"] = value(access)?;
            }
            (request, body)
        }
        Action::Create {
            title,
            goal,
            assignee,
        } => {
            let body: CreateWorkItem = serde_json::from_value(json!({
                "title": text(title, 200)?, "goal": text(goal, 20000)?,
                "assignee": assignee.map(Assignee::Agent),
            }))
            .map_err(|_| Error::Invalid)?;
            (call(state, "createWorkItem", ws, None, None)?, value(body)?)
        }
        Action::Comment {
            item,
            text: message,
        } => (
            call(state, "createComment", ws, Some(&item), None)?,
            value(CreateComment {
                text: text(message, 20000)?,
                reply_to: None,
                mentions: vec![],
            })?,
        ),
        Action::Resume { item, run } => {
            let bytes = call(state, "getWorkItem", ws, Some(&item), None)?
                .send(state, person)
                .await?;
            let current = detail(state, ws.ok_or(Error::Invalid)?, &item, &bytes).await?;
            if current.resume_run.as_ref() != Some(&run) {
                return Err(Error::Changed);
            }
            (
                call(state, "resumeWorkItem", ws, Some(&item), None)?,
                value(Resume {
                    run_id: Some(run),
                    note: String::new(),
                })?,
            )
        }
        Action::Cancel { item, reason } => (
            call(state, "closeWorkItem", ws, Some(&item), None)?,
            value(Close {
                outcome: CloseAs::Canceled,
                reason: text(reason, 2000)?,
            })?,
        ),
        Action::Answer { ask, text: message } => (
            call(state, "answerAsk", ws, None, Some(&ask))?,
            value(AnswerAsk {
                answer: Answer::Question {
                    text: text(message, 20000)?,
                },
                usage: None,
            })?,
        ),
        Action::Review {
            ask,
            approve,
            feedback,
        } => {
            let verdict = if approve {
                Verdict::Approve
            } else {
                Verdict::RequestChanges
            };
            let feedback = if approve && feedback.is_empty() {
                feedback
            } else {
                text(feedback, 20000)?
            };
            (
                call(state, "answerAsk", ws, None, Some(&ask))?,
                value(AnswerAsk {
                    answer: Answer::Review { verdict, feedback },
                    usage: None,
                })?,
            )
        }
    };
    request.request = request
        .request
        .header("Idempotency-Key", key.to_string())
        .json(&body);
    let bytes = request.send(state, person).await?;
    if new_workspace {
        value(parse::<Created<WorkspaceId>>(&bytes)?)
    } else if creating {
        value(parse::<Created<WorkItemId>>(&bytes)?)
    } else {
        Ok(json!({"ok": true}))
    }
}
