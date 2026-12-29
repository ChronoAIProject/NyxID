//! Person-to-worker guidance. A run is live authority for the target only.
//! Guild checks whether the person may message this item on the write.
use super::*;
use guild_client::contract::work::{Recipient, SendGuidance};

#[derive(Serialize)]
pub(super) struct Target {
    run: RunId,
    agent: AgentId,
}

pub(super) async fn target(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    item: &WorkItemId,
    run: &RunId,
    edited_run: Option<RunState>,
) -> Result<Target> {
    #[derive(Deserialize)]
    struct Current {
        id: RunId,
        work_item_id: WorkItemId,
        state: RunState,
        holder: Party,
        accepts_guidance: bool,
    }
    let bytes = call(state, "getRun", Some(ws), Some(Resource::Run(run)))?
        .send(state, person)
        .await?;
    let current: Current = parse(&bytes)?;
    if &current.id != run || &current.work_item_id != item {
        return Err(Error::Missing);
    }
    let eligible = match edited_run {
        Some(expected) => current.state == expected,
        None => current.state == RunState::Active && current.accepts_guidance,
    };
    match current.holder {
        Party::Agent(agent) if eligible => Ok(Target {
            run: current.id,
            agent,
        }),
        _ => Err(Error::Reason(StatusCode::CONFLICT, "guidance_ended")),
    }
}

#[derive(Deserialize)]
pub(super) struct Saved {
    pub(super) id: WorkItemId,
    pub(super) run_id: Option<RunId>,
    pub(super) paused_run_id: Option<RunId>,
    revision: Revision,
    updated_at: Timestamp,
    goal: String,
}

pub(super) enum Note {
    Direct(String),
    Edit { saved: Saved, restart: bool },
}

impl Note {
    fn body(self, member: &MemberId) -> SendGuidance {
        let (message, restart) = match self {
            Self::Direct(message) => (message, false),
            Self::Edit { saved, restart } => {
                let intro = format!(
                    "Member {member} edited the work item at {} (revision {}). The new text replaces the earlier assignment. If the work item shows a higher revision, follow that revision. Read the current title and acceptance criteria on the work item.",
                    saved.updated_at.0, saved.revision.0
                );
                let message = text(format!("{intro}\nNew goal: {}", saved.goal), 8000)
                    .unwrap_or_else(|_| {
                        format!("{intro} Please read the new goal on the work item.")
                    });
                (message, restart)
            }
        };
        SendGuidance {
            text: message,
            to: Recipient::Worker,
            restart,
        }
    }
}

pub(super) async fn send(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    item: WorkItemId,
    run: RunId,
    note: Note,
    key: Uuid,
) -> Result<Value> {
    let member = leave::membership(state, person, ws)
        .await?
        .filter(|m| matches!(m.role, Some(Role::Member | Role::Admin | Role::Owner)))
        .ok_or(Error::Refused)?;

    // Guild addresses the item, not a run. Recheck as late as possible.
    // A successful write still means pending until the worker takes it.
    let edited_run = match &note {
        Note::Direct(_) => None,
        Note::Edit { saved, .. } if saved.run_id.is_some() => Some(RunState::Active),
        Note::Edit { .. } => Some(RunState::Paused),
    };
    target(state, person, ws, &item, &run, edited_run).await?;
    let body = note.body(&member.member_id);
    let mut request = call(state, "sendGuidance", Some(ws), Some(Resource::Item(&item)))?;
    request.request = request
        .request
        .header("Idempotency-Key", key.to_string())
        .json(&body);
    let bytes = request.send(state, person).await?;
    #[derive(Deserialize)]
    struct Sent {
        work_item_id: WorkItemId,
        #[serde(flatten)]
        message: Message,
    }
    let sent: Sent = parse(&bytes)?;
    if sent.work_item_id != item
        || sent.message.from != Actor::Member(member.member_id)
        || sent.message.recipient.is_some()
        || sent.message.to.is_some()
        || sent.message.text != body.text
    {
        return Err(Error::Unavailable);
    }
    value(sent.message)
}
