//! Person-to-worker guidance. A run is live authority for the target only.
//! Guild checks whether the person may message this item on the write.
use super::*;
use guild_client::contract::work::{Recipient, SendGuidance};

#[derive(Serialize)]
pub(super) struct Target {
    run: RunId,
    agent: AgentId,
}

#[derive(Deserialize)]
struct Current {
    id: RunId,
    work_item_id: WorkItemId,
    state: RunState,
    holder: Party,
    accepts_guidance: bool,
}

pub(super) enum Listener {
    Ready(Target),
    CannotHear,
    Paused,
    Gone,
}

pub(super) async fn listener(
    state: &AppState,
    bearer: header::HeaderValue,
    ws: &WorkspaceId,
    item: &WorkItemId,
    run: &RunId,
) -> Result<Listener> {
    let bytes = call(state, "getRun", Some(ws), Some(Resource::Run(run)))?
        .send_with(bearer)
        .await?;
    let current: Current = parse(&bytes)?;
    if &current.id != run || &current.work_item_id != item {
        return Err(Error::Missing);
    }
    let Party::Agent(agent) = current.holder else {
        return Ok(Listener::Gone);
    };
    Ok(match current.state {
        RunState::Active if current.accepts_guidance => Listener::Ready(Target {
            run: current.id,
            agent,
        }),
        RunState::Active => Listener::CannotHear,
        RunState::Paused => Listener::Paused,
        _ => Listener::Gone,
    })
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
    (item, run): (WorkItemId, RunId),
    note: Note,
    key: Uuid,
    edit_bearer: Option<header::HeaderValue>,
) -> Result<Value> {
    let bearer = async || match &edit_bearer {
        Some(token) => Ok(token.clone()),
        None => person.bearer(state).await,
    };
    let member = leave::membership_with(state, person, ws, bearer().await?)
        .await?
        .filter(|m| matches!(m.role, Some(Role::Member | Role::Admin | Role::Owner)))
        .ok_or(Error::Refused)?;

    // Guild addresses the item, not a run. Recheck as late as possible.
    // A successful write still means pending until the worker takes it.
    match (
        listener(state, bearer().await?, ws, &item, &run).await?,
        &note,
    ) {
        (Listener::Ready(_), _)
        | (Listener::Paused, Note::Edit { .. })
        | (Listener::CannotHear, Note::Edit { restart: true, .. }) => {}
        (Listener::CannotHear, Note::Edit { .. }) => {
            return Err(Error::Reason(StatusCode::CONFLICT, "cannot_hear"));
        }
        _ => return Err(Error::Reason(StatusCode::CONFLICT, "guidance_ended")),
    }
    let body = note.body(&member.member_id);
    let mut request = call(state, "sendGuidance", Some(ws), Some(Resource::Item(&item)))?;
    request.request = request
        .request
        .header("Idempotency-Key", key.to_string())
        .json(&body);
    let bytes = request.send_with(bearer().await?).await?;
    #[derive(Deserialize)]
    struct Sent {
        work_item_id: WorkItemId,
        effect: Option<Value>,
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
    let mut result = value(sent.message)?;
    if let Some(effect) = sent.effect.as_ref().and_then(Value::as_str)
        && matches!(effect, "woken" | "told" | "restarted" | "next_start")
    {
        result["effect"] = json!(effect);
    }
    Ok(result)
}
