//! Work starts on the service clock. Chat may read and prepare, only a
//! first-party session can send the reviewed change.
use super::super::setup::recurring as proposal;
use super::*;
use crate::services::{
    assistant_acknowledgement_service::ChatAuthority, assistant_continuation::canonical_digest,
    assistant_team_service as team,
};
use guild_client::contract::{
    common::{OffReason, SwitchedOff},
    ids::TriggerId,
    trigger::{Missed, Overlap, TriggerSource},
};
mod chat;
mod history;
pub(in crate::services::assistant_workspaces) use chat::{schema, tool};

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Op {
    Create,
    Edit,
    Pause,
    Resume,
    Delete,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    action: Op,
    id: Option<TriggerId>,
    revision: Option<Revision>,
    name: Option<String>,
    title: Option<String>,
    goal: Option<String>,
    assignee: Option<String>,
    expected_lead: Option<AgentId>,
    cron: Option<String>,
    time_zone: Option<String>,
    missed: Option<Missed>,
    overlap: Option<Overlap>,
}

// Keep all untouched fields of a template inside the service boundary. In
// particular editing a title must not discard review policy or expected values.
#[derive(Deserialize)]
struct Schedule {
    id: TriggerId,
    revision: Revision,
    originator: MemberId,
    name: String,
    enabled: bool,
    switched_off: Option<SwitchedOff>,
    source: TriggerSource,
    template: Value,
    next_fire_at: Option<Timestamp>,
    last_fired_at: Option<Timestamp>,
}

#[derive(Deserialize)]
struct Template {
    title: String,
    goal: String,
    assignee: Option<Assignee>,
    department_id: Option<DepartmentId>,
}

impl Schedule {
    fn fields(&self) -> Result<Value> {
        let TriggerSource::Schedule {
            cron,
            time_zone,
            missed,
            overlap,
        } = &self.source
        else {
            return Err(Error::Missing);
        };
        let t: Template =
            serde_json::from_value(self.template.clone()).map_err(|_| Error::Unavailable)?;
        Ok(
            json!({"id":self.id,"revision":self.revision,"name":self.name,
            "title":t.title,"goal":t.goal,"department_id":t.department_id,"assignee":t.assignee,"originator":self.originator,
            "enabled":self.enabled,"switched_off":self.switched_off,
            "cron":cron,"time_zone":time_zone,"missed":missed,"overlap":overlap,
            "next_fire_at":self.next_fire_at,"last_fired_at":self.last_fired_at}),
        )
    }
}

struct Reader<'a> {
    state: &'a AppState,
    bearer: header::HeaderValue,
}
impl Reader<'_> {
    async fn get<T: DeserializeOwned>(&self, request: Call) -> Result<T> {
        if request
            .request
            .try_clone()
            .and_then(|q| q.build().ok())
            .is_none_or(|q| q.method() != reqwest::Method::GET)
        {
            return Err(Error::Refused);
        }
        parse(&request.send_with(self.bearer.clone()).await?)
    }

    async fn workspace(&self, ws: &WorkspaceId) -> Result<Workspace> {
        let w: Workspace = self
            .get(call(self.state, "getWorkspace", Some(ws), None)?)
            .await?;
        if &w.id != ws {
            return Err(Error::Unavailable);
        }
        Ok(w)
    }

    async fn list(&self, ws: &WorkspaceId, cursor: Option<&str>, chat: bool) -> Result<Value> {
        let mut request = call(self.state, "listTriggers", Some(ws), None)?;
        // Bound even a page of long templates. Never copy webhook fields.
        request.request = request.request.query(&[("limit", 10)]);
        if let Some(c) = cursor {
            request.request = request.request.query(&[("cursor", c)]);
        }
        let page: Page<Schedule> = self.get(request).await?;
        if page.items.len() > 10 {
            return Err(Error::Unavailable);
        }
        map::check_page(page.items.len(), page.next_cursor.as_deref(), cursor)?;
        let schedules: Vec<_> = page
            .items
            .into_iter()
            .filter(|s| matches!(s.source, TriggerSource::Schedule { .. }))
            .collect();
        let mut rows = schedules
            .iter()
            .map(Schedule::fields)
            .collect::<Result<Vec<_>>>()?;
        history::attach(self, ws, &schedules, &mut rows).await;
        if chat {
            for row in &mut rows {
                if let Some(goal) = row["goal"].as_str() {
                    let short: String = goal.chars().take(300).collect();
                    let shortened = short.len() != goal.len();
                    row["goal"] = json!(short);
                    row["goal_shortened"] = json!(shortened);
                }
            }
        }
        Ok(json!({"items":rows,"next_cursor":page.next_cursor}))
    }
}

fn permitted(cmd: &Command, member: &Membership, old: Option<&Schedule>) -> Result<()> {
    let role = member.role.ok_or(Error::Refused)?;
    if role < Role::Member {
        return Err(Error::Refused);
    }
    let Some(s) = old else {
        return if cmd.action == Op::Create {
            Ok(())
        } else {
            Err(Error::Invalid)
        };
    };
    if Some(&s.id) != cmd.id.as_ref() || Some(s.revision) != cmd.revision {
        return Err(Error::Changed);
    }
    if !matches!(s.source, TriggerSource::Schedule { .. }) {
        return Err(Error::Missing);
    }
    let own = member.member_id == s.originator;
    let admin = role >= Role::Admin;
    let allowed = match cmd.action {
        Op::Create => false,
        Op::Edit => own,
        Op::Delete => own || admin,
        Op::Pause => (own || admin) && s.enabled,
        Op::Resume => {
            own && !s.enabled
                && matches!(
                    s.switched_off.as_ref().map(|sw| sw.reason),
                    None | Some(OffReason::Owner | OffReason::OriginatorGone)
                )
        }
    };
    if allowed { Ok(()) } else { Err(Error::Refused) }
}

struct Prepared {
    command: Command,
    preview: Value,
    body: Value,
}

fn safe(value: String, limit: usize, line: bool) -> Result<String> {
    if team::looks_secret(&value) {
        return Err(Error::Invalid);
    }
    if line {
        name_text(value, limit)
    } else {
        text(value, limit)
    }
}

impl Reader<'_> {
    async fn prepare(&self, w: &Workspace, member: &Membership, cmd: Command) -> Result<Prepared> {
        let ws = &w.id;
        if w.stopped.is_some() && cmd.action != Op::Delete {
            return Err(Error::Reason(StatusCode::CONFLICT, "workspace_stopped"));
        }
        let old: Option<Schedule> = match (&cmd.id, cmd.revision, cmd.action) {
            (None, None, Op::Create) => None,
            (Some(id), Some(_), op) if op != Op::Create => Some(
                self.get(call(
                    self.state,
                    "getTrigger",
                    Some(ws),
                    Some(Resource::Trigger(id)),
                )?)
                .await?,
            ),
            _ => return Err(Error::Invalid),
        };
        permitted(&cmd, member, old.as_ref())?;
        let fields = old.as_ref().map(Schedule::fields).transpose()?;
        let mut preview = fields.unwrap_or_else(|| json!({}));
        if !matches!(w.state, Lifecycle::Active) && cmd.action != Op::Delete {
            return Err(Error::Refused);
        }
        let mut body = json!({});
        let edit = matches!(cmd.action, Op::Create | Op::Edit);
        if edit {
            let mut template = old
                .as_ref()
                .map_or_else(|| json!({}), |s| s.template.clone());
            let title = cmd
                .title
                .as_deref()
                .or_else(|| template["title"].as_str())
                .ok_or(Error::Invalid)?;
            let name = cmd
                .name
                .as_deref()
                .or_else(|| preview["name"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| title.chars().take(100).collect());
            body["name"] = json!(safe(name, 100, true)?);
            template["title"] = json!(safe(title.to_owned(), 200, true)?);
            let goal = cmd
                .goal
                .as_deref()
                .or_else(|| template["goal"].as_str())
                .ok_or(Error::Invalid)?;
            template["goal"] = json!(safe(goal.to_owned(), 20000, false)?);
            match cmd.assignee.as_deref() {
                Some(id) if id.starts_with("dep_") => {
                    let id: DepartmentId = id.to_owned().try_into().map_err(|_| Error::Invalid)?;
                    let d: Department = self
                        .get(call(
                            self.state,
                            "getDepartment",
                            Some(ws),
                            Some(Resource::Department(&id)),
                        )?)
                        .await?;
                    let Some(Leader::Agent(lead)) = d.leader else {
                        return Err(Error::Refused);
                    };
                    if d.id != id || d.state != Lifecycle::Active {
                        return Err(Error::Refused);
                    }
                    if cmd
                        .expected_lead
                        .as_ref()
                        .is_some_and(|expected| expected != &lead)
                    {
                        return Err(Error::Changed);
                    }
                    template["department_id"] = json!(id);
                    template["assignee"] = value(Assignee::Agent(lead))?;
                    preview["department_name"] = json!(d.name);
                }
                Some(id) => {
                    let id: AgentId = id.to_owned().try_into().map_err(|_| Error::Invalid)?;
                    template
                        .as_object_mut()
                        .ok_or(Error::Invalid)?
                        .remove("department_id");
                    template["assignee"] = value(Assignee::Agent(id))?;
                }
                None if old.is_none() => {
                    let coordinator = w
                        .coordinator
                        .clone()
                        .ok_or(Error::Reason(StatusCode::CONFLICT, "no_coordinator"))?;
                    template["assignee"] = value(Assignee::Agent(coordinator))?;
                }
                None => {}
            }
            let cron = cmd
                .cron
                .as_deref()
                .or_else(|| preview["cron"].as_str())
                .ok_or(Error::Invalid)?;
            if cron.split_ascii_whitespace().count() != 5 || cron.len() > 256 {
                return Err(Error::Reason(StatusCode::BAD_REQUEST, "schedule_cron"));
            }
            let time_zone = cmd
                .time_zone
                .as_deref()
                .or_else(|| preview["time_zone"].as_str())
                .ok_or(Error::Invalid)?;
            if time_zone.len() > 64 || time_zone.is_empty() {
                return Err(Error::Reason(StatusCode::BAD_REQUEST, "schedule_zone"));
            }
            let (missed, overlap) = match old.as_ref().map(|s| &s.source) {
                Some(TriggerSource::Schedule {
                    missed, overlap, ..
                }) => (*missed, *overlap),
                _ => (Missed::Skip, Overlap::Skip),
            };
            let missed = cmd.missed.unwrap_or(missed);
            let overlap = cmd.overlap.unwrap_or(overlap);
            if missed == Missed::Unknown || overlap == Overlap::Unknown {
                return Err(Error::Invalid);
            }
            body["source"] = value(TriggerSource::Schedule {
                cron: cron.to_owned(),
                time_zone: time_zone.to_owned(),
                missed,
                overlap,
            })?;
            for field in ["cron", "time_zone", "missed", "overlap"] {
                preview[field] = body["source"][field].clone();
            }
            for field in ["title", "goal", "assignee", "department_id"] {
                preview[field] = template[field].clone();
            }
            preview["name"] = body["name"].clone();
            if old.as_ref().is_none_or(|s| s.template != template) {
                body["template"] = template;
            }
        } else {
            if cmd.title.is_some()
                || cmd.goal.is_some()
                || cmd.name.is_some()
                || cmd.assignee.is_some()
                || cmd.cron.is_some()
                || cmd.time_zone.is_some()
                || cmd.missed.is_some()
                || cmd.overlap.is_some()
            {
                return Err(Error::Invalid);
            }
            if cmd.action != Op::Delete {
                body["enabled"] = json!(cmd.action == Op::Resume);
            }
        }
        preview["action"] = json!(cmd.action);
        preview["workspace"] = json!(ws);
        preview["workspace_name"] = json!(w.name);
        preview["workspace_revision"] = json!(w.revision);
        preview["member"] = json!(member.member_id);
        preview["owner_type"] = json!(match w.owner {
            Owner::Organization(_) => "organization",
            Owner::Person(_) => "person",
        });
        // A firing need not change the schedule revision.
        for field in ["last_fired_at", "next_fire_at"] {
            preview.as_object_mut().ok_or(Error::Invalid)?.remove(field);
        }
        let check = edit || cmd.action == Op::Resume;
        let dest: Option<Assignee> =
            serde_json::from_value(preview["assignee"].clone()).map_err(|_| Error::Invalid)?;
        match dest {
            Some(Assignee::Agent(id)) if check => {
                let mut request =
                    call(self.state, "getAgent", Some(ws), Some(Resource::Agent(&id)))?;
                request.request = request.request.query(&[("may_start_for", StartFor::New)]);
                let a: Agent = self.get(request).await?;
                if a.id != id || !a.may_start.ok_or(Error::Unavailable)?.allowed {
                    return Err(Error::Refused);
                }
                preview["target_name"] = json!(a.name);
                preview["agent_owner"] = value(a.owner)?;
            }
            Some(Assignee::Department(id)) if check => {
                let d: Department = self
                    .get(call(
                        self.state,
                        "getDepartment",
                        Some(ws),
                        Some(Resource::Department(&id)),
                    )?)
                    .await?;
                if d.id != id || d.state != Lifecycle::Active {
                    return Err(Error::Refused);
                }
                preview["target_name"] = json!(d.name);
            }
            _ => {}
        }
        Ok(Prepared {
            command: cmd,
            preview,
            body,
        })
    }
}

impl Prepared {
    async fn send(
        self,
        state: &AppState,
        person: Person,
        ws: &WorkspaceId,
        key: Uuid,
    ) -> Result<Value> {
        let id = self.command.id.as_ref();
        let op = self.command.action;
        let name = match op {
            Op::Create => "createTrigger",
            Op::Delete => "deleteTrigger",
            _ => "updateTrigger",
        };
        let mut request = call(state, name, Some(ws), id.map(Resource::Trigger))?;
        if op == Op::Delete {
            request.send(state, person).await?;
            return Ok(json!({"deleted":true}));
        }
        if let Some(revision) = self.command.revision {
            request = request.at_revision(revision)?;
        }
        request.request = request
            .request
            .header("Idempotency-Key", key.to_string())
            .json(&self.body);
        let bytes = request.send(state, person).await?;
        #[derive(Deserialize)]
        struct CreatedSchedule {
            trigger: Schedule,
        }
        let saved: Schedule = if op == Op::Create {
            parse::<CreatedSchedule>(&bytes)?.trigger
        } else {
            parse(&bytes)?
        };
        if (op == Op::Create && self.preview["member"] != saved.originator.as_str())
            || id.is_some_and(|wanted| wanted != &saved.id)
            || !matches!(saved.source, TriggerSource::Schedule { .. })
        {
            return Err(Error::Unavailable);
        }
        Ok(json!({"id":saved.id,"enabled":saved.enabled,"revision":saved.revision}))
    }
}

async fn human(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    cmd: Command,
) -> Result<Prepared> {
    let member = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    let reader = Reader {
        state,
        bearer: person.bearer(state).await?,
    };
    let w = reader.workspace(ws).await?;
    reader.prepare(&w, &member, cmd).await
}

async fn review(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &str,
    decision: Option<String>,
) -> Result<Value> {
    let (row, payload) = proposal::load(state, person, ws, id).await?;
    if row.approved_at.is_some() {
        if decision.is_some() {
            return Err(Error::Missing);
        }
        // Someone who left the workspace gets the same answer as a stranger.
        leave::membership(state, person, ws)
            .await?
            .ok_or(Error::Missing)?;
        return Ok(json!({"confirmed_at":row.approved_at}));
    }
    let cmd = serde_json::from_value(payload["command"].clone()).map_err(|_| Error::Changed)?;
    let prepared = human(state, person, ws, cmd).await?;
    if payload["expected"] != prepared.binding() {
        return Err(Error::Changed);
    }
    let review = canonical_digest(&json!([
        person.sid,
        person.user,
        row.digest,
        prepared.preview
    ]));
    if let Some(sent) = decision {
        if sent != review {
            return Err(Error::Changed);
        }
        let key = id
            .strip_prefix("recurring-")
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(Error::Invalid)?;
        proposal::consume(state, person, &row).await?;
        return prepared.send(state, person, ws, key).await;
    }
    Ok(json!({"review":review,"change":prepared.preview,"expires_at":row.expires_at}))
}

impl Prepared {
    fn binding(&self) -> String {
        canonical_digest(&json!([self.preview, self.body]))
    }
}

pub(super) async fn change(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    key: Uuid,
    command: Option<Box<Command>>,
    id: Option<String>,
    decision: Option<String>,
) -> Result<Value> {
    match (command, id, decision) {
        (Some(cmd), None, None) => {
            // A live roster update must not silently substitute a different
            // department lead for the one displayed on the page.
            if cmd
                .assignee
                .as_deref()
                .is_some_and(|id| id.starts_with("dep_"))
                != cmd.expected_lead.is_some()
            {
                return Err(Error::Invalid);
            }
            human(state, person, ws, *cmd)
                .await?
                .send(state, person, ws, key)
                .await
        }
        (None, Some(id), Some(sent)) => review(state, person, ws, &id, Some(sent)).await,
        _ => Err(Error::Invalid),
    }
}

pub(super) async fn read(
    state: &AppState,
    person: Person,
    ws: WorkspaceId,
    cursor: Option<String>,
    id: Option<String>,
) -> Result<Value> {
    if let Some(id) = id {
        if cursor.is_some() {
            return Err(Error::Invalid);
        }
        return review(state, person, &ws, &id, None).await;
    }
    let reader = Reader {
        state,
        bearer: person.bearer(state).await?,
    };
    let page = reader.list(&ws, cursor.as_deref(), false).await?;
    person.check(state).await?;
    Ok(page)
}
