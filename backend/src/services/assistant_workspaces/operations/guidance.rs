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
    match current.holder {
        Party::Agent(agent) if current.state == RunState::Active && current.accepts_guidance => {
            Ok(Target {
                run: current.id,
                agent,
            })
        }
        _ => Err(Error::Reason(StatusCode::CONFLICT, "guidance_ended")),
    }
}

pub(super) async fn send(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    item: WorkItemId,
    run: RunId,
    message: String,
    key: Uuid,
) -> Result<Value> {
    let body = SendGuidance {
        text: text(message, 8000)?,
        to: Recipient::Worker,
        restart: false,
    };
    let member = leave::membership(state, person, ws)
        .await?
        .filter(|m| matches!(m.role, Some(Role::Member | Role::Admin | Role::Owner)))
        .ok_or(Error::Refused)?;

    // Guild addresses the item, not a run. Recheck as late as possible.
    // A successful write still means pending until the worker takes it.
    target(state, person, ws, &item, &run).await?;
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
