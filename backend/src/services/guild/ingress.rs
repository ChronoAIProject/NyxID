//! Authenticate before decoding. Only the stable envelope identifies a replay:
//! Guild can rebuild a delivery with different candidates and visibility.
use std::collections::HashSet;

use chrono::Utc;
use guild_client::{
    PushError,
    contract::{
        common::{Sequence, Timestamp},
        event::{ActorType, EVENT_TYPES, EventBody, JsonMediaType, SCHEMA_BASE, SpecVersion},
        ids::{DeliveryId, EventId, MemberId, WorkItemId, WorkspaceId},
        lifecycle::{Cause, Status},
        request::Received,
        signing::{ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER},
    },
};
use mongodb::Database;
use reqwest::header::HeaderMap;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{errors::AppError, models::guild_event::Identity};

use super::{Config, limits::MAX_BATCH_EVENTS, receipts, routing::Effect};

pub(crate) enum Rejection {
    Unauthorized,
    Invalid,
    Unavailable,
}

pub(crate) async fn receive(
    db: &Database,
    config: &Config,
    headers: &HeaderMap,
    bytes: &[u8],
) -> Result<(), Rejection> {
    if [ID_HEADER, TIMESTAMP_HEADER, SIGNATURE_HEADER]
        .iter()
        .any(|key| headers.get_all(*key).iter().count() != 1)
    {
        return Err(Rejection::Unauthorized);
    }
    let push = guild_client::receive(
        &config.signing_secrets,
        headers,
        bytes,
        Utc::now().timestamp(),
    )
    .map_err(|error| match error {
        PushError::Signature(_) => Rejection::Unauthorized,
        PushError::Body(_) => refused("body"),
    })?;
    let events = validate(&config.runtime_id, push, bytes).ok_or_else(|| refused("envelope"))?;
    receipts::store(db, events)
        .await
        .map(|()| {
            let _ = config.wake.send(());
        })
        .map_err(|error| match error {
            AppError::BadRequest(_) => refused("identity"),
            _ => {
                tracing::warn!("Guild event receipts were not stored");
                Rejection::Unavailable
            }
        })
}

/// Guild repeats a refused batch and later suspends the connection, so a signed
/// batch must never be refused silently. The stage carries no event content.
fn refused(stage: &'static str) -> Rejection {
    tracing::warn!(stage, "Refused a signed Guild event batch");
    Rejection::Invalid
}

// The kit preserves future types as arbitrary JSON. Read the common envelope
// independently so a malformed known type cannot pass as a future event.
#[derive(Deserialize)]
struct Envelope<'a> {
    specversion: SpecVersion,
    id: EventId,
    source: String,
    #[serde(rename = "type")]
    kind: String,
    subject: String,
    time: Timestamp,
    datacontenttype: JsonMediaType,
    dataschema: String,
    workspaceid: WorkspaceId,
    sequence: Sequence,
    actortype: ActorType,
    actorid: Option<String>,
    #[serde(borrow)]
    data: &'a serde_json::value::RawValue,
}

fn validate(
    runtime: &str,
    push: guild_client::Push,
    bytes: &[u8],
) -> Option<Vec<(Identity, Effect)>> {
    DeliveryId::try_from(push.delivery_id).ok()?;
    if !(1..=MAX_BATCH_EVENTS).contains(&push.events.len()) {
        return None;
    }
    let envelopes: Vec<Envelope<'_>> = serde_json::from_slice(bytes).ok()?;
    let workspace = &envelopes.first()?.workspaceid;
    let source = format!("/v1/workspaces/{workspace}");
    let mut last = 0;
    let mut seen = HashSet::new();
    let mut batch = Vec::with_capacity(envelopes.len());
    for (e, event) in envelopes.iter().zip(push.events) {
        if &e.workspaceid != workspace
            || e.source != source
            || e.sequence.get() <= last
            || !seen.insert(&e.id)
            || e.specversion != SpecVersion::V1
            || e.datacontenttype != JsonMediaType::Json
            || e.kind.is_empty()
            || e.subject.is_empty()
            || e.dataschema != format!("{SCHEMA_BASE}/{}.json", e.kind)
            || (e.actortype != ActorType::Unknown
                && (e.actortype == ActorType::System) != e.actorid.is_none())
            || !e.data.get().starts_with('{')
        {
            return None;
        }
        let reconcile = match &event {
            Received::Known(event) => match &event.body {
                EventBody::ConnectionUpdated(e) => e.runtime_id.as_str() == runtime,
                EventBody::MemberUpdated(_) | EventBody::WorkspaceUpdated(_) => true,
                EventBody::AgentUpdated(e) => {
                    e.runtime_id.as_str() == runtime
                        && e.change.fields.iter().any(|field| field == "enabled")
                }
                _ => false,
            },
            _ => false,
        };
        let effect = match &event {
            Received::Known(event) => {
                let mut effect = Effect::new(&event.body, reconcile);
                if let EventBody::WorkItemMoved(m) = &event.body
                    && m.cause == Cause::Resume
                    && m.from == Status::Waiting
                    && m.work_item.status == Status::Queued
                    && e.actortype == ActorType::Member
                    && e.actorid
                        .clone()
                        .is_some_and(|id| MemberId::try_from(id).is_ok())
                    && let Some(route) = &mut effect.route
                {
                    route.member_resume = true;
                }
                effect
            }
            _ => Effect::default(),
        };
        let event_type = match event {
            Received::Known(event) if matches_subject(&event.body, &e.subject, workspace) => {
                e.kind.as_str()
            }
            Received::Unknown(_) if !EVENT_TYPES.iter().any(|t| t.name == e.kind) => "unknown",
            _ => return None,
        };
        last = e.sequence.get();
        let stable = serde_json::to_vec(&(&e.kind, &e.subject, e.time)).ok()?;
        batch.push((
            Identity {
                event_id: e.id.to_string(),
                runtime_id: runtime.to_owned(),
                workspace_id: workspace.to_string(),
                sequence: i64::try_from(last).ok()?,
                event_type: event_type.to_owned(),
                envelope_hash: hex::encode(Sha256::digest(stable)),
            },
            effect,
        ));
    }
    Some(batch)
}

fn matches_subject(body: &EventBody, subject: &str, workspace: &WorkspaceId) -> bool {
    use EventBody::*;
    let expected = match body {
        WorkspaceCreated(e) | WorkspaceUpdated(e) => e.change.id.as_str(),
        DepartmentCreated(e) | DepartmentUpdated(e) => e.change.id.as_str(),
        ProjectCreated(e) | ProjectUpdated(e) => e.change.id.as_str(),
        MemberUpdated(e) => e.change.id.as_str(),
        AgentUpdated(e) => e.change.id.as_str(),
        ConnectionUpdated(e) => e.runtime_id.as_str(),
        WorkItemCreated(e) | WorkItemOverdue(e) | WorkItemUnclaimed(e) | WorkItemUnrouted(e) => {
            e.work_item.id.as_str()
        }
        WorkItemUpdated(e) => e.work_item.id.as_str(),
        WorkItemOffered(e) => e.work_item.id.as_str(),
        WorkItemMoved(e) => e.work_item.id.as_str(),
        WorkItemBlockersChanged(e) => e.work_item.id.as_str(),
        RunProgressedEvent(e) => e.work_item_id.as_str(),
        AskCreated(e) | AskAnswered(e) | AskCanceled(e) | AskEscalated(e) => e
            .work_item_id
            .as_ref()
            .map_or(e.id.as_str(), WorkItemId::as_str),
        GuidanceSent(e) | GuidanceTaken(e) => e.work_item_id.as_str(),
        CommentCreated(e) => e.work_item_id.as_str(),
        ArtifactCreated(e) => e.work_item_id.as_str(),
        ContractChanged(e) => e.change.id.as_str(),
        TriggerUpdated(e) => e.change.id.as_str(),
        TriggerFiredEvent(e) => e.id.as_str(),
        // A line limit can refer to a different root from the triggering item.
        LimitReached(e) if e.root_id.is_some() => {
            return WorkItemId::try_from(subject.to_owned()).is_ok();
        }
        LimitReached(e) => e
            .department_id
            .as_ref()
            .map_or(workspace.as_str(), |id| id.as_str()),
    };
    expected == subject
}
