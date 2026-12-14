//! Personal specialist guest delivery. The only entry is the admitted channel
//! turn. No model tool, retry queue or general upload read authority.
use super::*;
use crate::{
    models::{
        assistant_agent::COLLECTION_NAME as AGENTS,
        node::{COLLECTION_NAME as NODES, Node, NodeStatus},
        nyxbot_channel::{COLLECTION_NAME as CHANNELS, THREADS_COLLECTION_NAME as THREADS},
    },
    services::{
        assistant_team_service, feature_flag_service as flags, machine_service,
        security_readiness_service,
    },
};
use axum::body::Body;
use bson::Document;
use futures::TryStreamExt;
use nyxid_machine::{
    Operation,
    handoff::{self as wire, Manifest},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod admission;
pub(crate) use admission::run;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    node_id: String,
    directory: String,
    #[serde(default)]
    include_text: bool,
}

#[derive(Deserialize)]
struct Config {
    destination: Destination,
    revision: String,
    #[serde(default)]
    failure: Option<String>,
}

#[derive(Serialize)]
pub struct Settings {
    enabled: bool,
    eligible: bool,
    destination: Option<Destination>,
    failure: Option<String>,
    machines: Vec<Choice>,
}
#[derive(Serialize)]
struct Choice {
    id: String,
    name: String,
}

async fn enabled(db: &Database, owner: &str) -> AppResult<bool> {
    if !flags::personal_flag_enabled(db, owner, flags::GUEST_HANDOFF).await? {
        return Ok(false);
    }
    match security_readiness_service::require_serving(db, flags::GUEST_HANDOFF).await {
        Ok(()) => Ok(true),
        Err(AppError::SecurityReadinessUnavailable) => Ok(false),
        Err(e) => Err(e),
    }
}

async fn personal(db: &Database, owner: &str, id: &str) -> AppResult<()> {
    let agent = assistant_team_service::agent(db, owner, id).await?;
    if agent.user_id != owner
        || agent.is_nyxbot()
        || agent.destroyed_at.is_some()
        || db
            .collection::<Document>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {"_id":owner,"user_type":"org"})
            .await?
            .is_some()
    {
        return Err(AppError::Forbidden("Guest handoff requires a personal specialist you own. Organization specialists are unsupported.".into()));
    }
    Ok(())
}

async fn eligible(db: &Database, owner: &str, id: &str) -> AppResult<bool> {
    let mut channels = db
        .collection::<Document>(CHANNELS)
        .find(doc! {"user_id":owner,"status":"active","org_specialist":null})
        .projection(doc! {"agent_id":1,"private_chats":1})
        .await?;
    while let Some(channel) = channels.try_next().await? {
        let default = channel.get_str("agent_id").ok() == Some(id);
        let everyone = channel.get_str("private_chats").ok() == Some("everyone");
        if default && everyone {
            return Ok(true);
        }
        let mut filter = doc! {"channel_id":channel.get_str("_id").unwrap_or_default(),"user_id":owner,
        "$or":[{"kind":{"$ne":"private"},"members":"everyone"},{"kind":{"$ne":"private"},"members":null,"owner_seen":true}]};
        if everyone {
            filter
                .get_array_mut("$or")
                .unwrap()
                .push(doc! {"kind":"private","owner_chat":{"$ne":true}}.into());
        }
        filter.insert(
            "agent_id",
            if default {
                bson::Bson::Document(doc! {"$in":[id,null]})
            } else {
                bson::Bson::String(id.into())
            },
        );
        if db
            .collection::<Document>(THREADS)
            .find_one(filter)
            .await?
            .is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn owner_filter(owner: &str, id: &str) -> Document {
    doc! {"_id":id,"user_id":owner,"destroyed_at":null}
}
async fn config(db: &Database, owner: &str, id: &str) -> AppResult<Option<Config>> {
    let value = db
        .collection::<Document>(AGENTS)
        .find_one(owner_filter(owner, id))
        .projection(doc! {"guest_handoff":1})
        .await?;
    value
        .and_then(|row| row.get_document("guest_handoff").ok().cloned())
        .map(bson::from_document)
        .transpose()
        .map_err(|_| AppError::Internal("Invalid handoff configuration".into()))
}

pub async fn settings(db: &Database, owner: &str, id: &str) -> AppResult<Settings> {
    personal(db, owner, id).await?;
    let config = config(db, owner, id).await?;
    let enabled = enabled(db, owner).await?;
    let eligible = enabled && eligible(db, owner, id).await?;
    let mut machines = vec![];
    if eligible {
        let mut rows = db
            .collection::<Node>(NODES)
            .find(doc! {"user_id":owner,"machine.files":true,"machine.guest_handoff_v1":true})
            .await?;
        while let Some(node) = rows.try_next().await? {
            if machine_service::capable(&node, Operation::GuestHandoff).is_ok() {
                machines.push(Choice {
                    id: node.id,
                    name: node.name,
                });
            }
        }
    }
    Ok(Settings {
        enabled,
        eligible,
        machines,
        failure: config.as_ref().and_then(|c| c.failure.clone()),
        destination: config.map(|c| c.destination),
    })
}

fn support_profile(
    online: bool,
    profile: Option<&nyxid_machine::MachineProfile>,
) -> Result<(), &'static str> {
    if !online {
        return Err("machine_offline");
    }
    let profile = profile.ok_or("files_disabled")?;
    if !profile.files {
        return Err("files_disabled");
    }
    if !profile.guest_handoff_v1 {
        return Err("node_unsupported");
    }
    Ok(())
}

async fn target(db: &Database, owner: &str, dest: &Destination) -> Result<Node, &'static str> {
    let node = db
        .collection::<Node>(NODES)
        .find_one(doc! {"_id":&dest.node_id,"user_id":owner})
        .await
        .map_err(|_| "machine_unavailable")?
        .ok_or("machine_unavailable")?;
    support_profile(node.status == NodeStatus::Online, node.machine.as_ref())?;
    machine_service::capable(&node, Operation::GuestHandoff).map_err(|_| "node_unsupported")?;
    Ok(node)
}

async fn send(
    state: &AppState,
    node: &Node,
    params: Value,
    body: Body,
) -> Result<(), &'static str> {
    use crate::services::node_ws_manager::{ProxyResponseType, StreamChunk};
    let req = machine_service::signed_request(state, node, Operation::GuestHandoff, params, None)
        .await
        .map_err(|_| "machine_unavailable")?;
    let ProxyResponseType::Streaming(mut rx) = state
        .node_dispatch
        .proxy_upload(req.with_parameters_owner(), body)
        .await
        .map_err(|err| match err.error {
            AppError::NodeOffline(_) => "machine_offline",
            AppError::MachineCapabilityDisabled => "files_disabled",
            _ => "transfer_failed",
        })?
    else {
        return Err("transfer_failed");
    };
    let mut ack = Vec::new();
    if !matches!(
        rx.recv().await,
        Some(StreamChunk::Start { status: 200, .. })
    ) {
        return Err("transfer_failed");
    }
    loop {
        match rx.recv().await {
            Some(StreamChunk::Data(bytes)) if ack.len() + bytes.len() <= 8 => {
                ack.extend_from_slice(&bytes)
            }
            Some(StreamChunk::End) if ack == b"accepted" => return Ok(()),
            _ => return Err("transfer_failed"),
        }
    }
}

pub async fn configure(
    state: &AppState,
    owner: &str,
    id: &str,
    destination: Option<Destination>,
) -> AppResult<()> {
    let db = &state.db;
    personal(db, owner, id).await?;
    let update = if let Some(dest) = destination {
        if !enabled(db, owner).await? || !eligible(db, owner, id).await? {
            return Err(AppError::Forbidden(
                "Guest handoff requires rollout readiness and a channel open to guests".into(),
            ));
        }
        if dest.directory.len() > 1024
            || !dest.directory.starts_with('/')
            || dest.directory.chars().any(char::is_control)
            || uuid::Uuid::parse_str(&dest.node_id).is_err()
        {
            return Err(AppError::ValidationError(
                "Invalid guest handoff destination".into(),
            ));
        }
        let node = target(db, owner, &dest)
            .await
            .map_err(|code| AppError::ValidationError(code.into()))?;
        tokio::time::timeout(
            Duration::from_secs(15),
            send(
                state,
                &node,
                json!({"path":dest.directory,"probe":true,"max_bytes":1}),
                Body::from("1"),
            ),
        )
        .await
        .map_err(|_| AppError::NodeProxyTimeout)?
        .map_err(|_| AppError::ValidationError("Machine refused the handoff directory".into()))?;
        if !enabled(db, owner).await? {
            return Err(AppError::SecurityReadinessUnavailable);
        }
        doc! {"$set":{"guest_handoff":{"revision":uuid::Uuid::new_v4().to_string(),"destination":{
        "node_id":dest.node_id,"directory":dest.directory,"include_text":dest.include_text}}}}
    } else {
        doc! {"$unset":{"guest_handoff":""}}
    };
    if db
        .collection::<Document>(AGENTS)
        .update_one(owner_filter(owner, id), update)
        .await?
        .matched_count
        != 1
    {
        return Err(AppError::NotFound("Specialist unavailable".into()));
    }
    Ok(())
}

pub(super) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<Document>(EVENTS)
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"guest_handoff.bot_id":1,"guest_handoff.at":1})
                .options(
                    mongodb::options::IndexOptions::builder()
                        .sparse(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}
