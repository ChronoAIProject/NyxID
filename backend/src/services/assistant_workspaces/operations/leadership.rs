//! A role may require a separate, explicitly reviewed capability on one share.
//! The board's hint is advisory. Resolve the agent and consent again on submit.
use super::*;
use crate::{
    models::guild_share::{self, Share, Tools},
    services::{
        assistant_continuation::canonical_digest,
        audit_service::AuditActor,
        guild::{
            assignment,
            registration::{self, governance},
        },
    },
};
use futures::{StreamExt, TryStreamExt, stream};
use mongodb::bson::doc;
use tokio::sync::OnceCell;

mod runs_with;

#[derive(Deserialize, Serialize)]
struct Listing {
    #[serde(default, skip_serializing)]
    capabilities: Vec<String>,
    #[serde(skip_serializing)]
    external_id: Option<String>,
    #[serde(default, skip_serializing)]
    extensions: Value,
    #[serde(flatten)]
    agent: Agent,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Hint {
    Saving,
    Ready,
    Owner,
    Administrator,
    Unavailable,
    Grant {
        review: String,
        restricted_chat: bool,
        #[serde(skip)]
        policy: Option<Box<governance::Policy>>,
    },
}

async fn assess(
    state: &AppState,
    person: Person,
    row: &Listing,
    share: &Share,
    personal: &OnceCell<bool>,
) -> Result<Hint> {
    let a = &row.agent;
    if a.state != AgentState::Active
        || !a.enabled
        || a.revision.is_none()
        || !share.desired
        || share.ended_generation == Some(share.generation)
        || share.remote_id.as_deref() != Some(a.id.as_str())
        || share.runtime_id != a.runtime_id.as_str()
        || row.external_id.as_deref() != Some(&share.agent_id)
        || !match &a.owner {
            AgentOwner::Member(member) => {
                share.organization.is_none() && member.as_str() == share.member_id
            }
            AgentOwner::Workspace => {
                share
                    .organization
                    .as_ref()
                    .is_some_and(|c| !c.requires_confirmation && c.publication_id.is_some())
                    && share.member_id.is_empty()
            }
        }
    {
        return Ok(Hint::Unavailable);
    }
    if matches!(
        share.status,
        guild_share::Status::Pending | guild_share::Status::Retrying
    ) {
        return Ok(Hint::Saving);
    }
    if share.status != guild_share::Status::Active
        || share.observed_generation != Some(share.generation)
        || a.access != assignment::remote(share.access)
    {
        return Ok(Hint::Unavailable);
    }
    if share.tools == Tools::ReadAndCreate {
        return Ok(Hint::Ready);
    }
    let actor = person.user.to_string();
    let policy = if share.organization.is_some() {
        let Some((_, policy)) =
            Box::pin(governance::draft(&state.db, &actor, &share.agent_id)).await?
        else {
            return Ok(Hint::Administrator);
        };
        if !policy.can_publish {
            return Ok(Hint::Administrator);
        }
        if !policy.current(share) || policy.id != share.user_id || policy.channel_model {
            return Ok(Hint::Unavailable);
        }
        Some(Box::new(policy))
    } else {
        if share.user_id != actor {
            return Ok(Hint::Owner);
        }
        if !*personal
            .get_or_init(|| async {
                registration::enabled(&state.db, &actor)
                    .await
                    .unwrap_or(false)
            })
            .await
        {
            return Ok(Hint::Unavailable);
        }
        None
    };
    let review = canonical_digest(&json!([
        "create_parts",
        actor,
        share.workspace_id,
        share.id,
        share.generation,
        share.member_id,
        share.access,
        share.tools,
        a.id,
        a.revision,
        policy.as_ref().map(|p| &p.version)
    ]));
    Ok(Hint::Grant {
        review,
        restricted_chat: policy.as_ref().is_some_and(|p| p.restricted_chat),
        policy,
    })
}

// Validate before trimming so a multiline or invisible value cannot turn
// into a different, apparently valid label.
fn display_label(name: &str, limit: usize) -> Option<&str> {
    use std::sync::LazyLock;
    static INVALID: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]",
            // A label needs a base character. Exclude blank braille and Hangul fillers too.
            r"|^[\s\p{M}\u{2800}\u{115f}\u{1160}\u{3164}\u{ffa0}]*$"
        ))
        .unwrap()
    });
    if name.chars().count() > limit || INVALID.is_match(name) {
        return None;
    }
    let label = name.trim();
    if crate::services::assistant_team_service::looks_secret(label)
        || label.contains("://")
        || label.parse::<std::net::IpAddr>().is_ok()
        || label.parse::<std::net::SocketAddr>().is_ok()
        || label.parse::<Uuid>().is_ok()
        || RuntimeId::try_from(label.to_owned()).is_ok()
        || AgentId::try_from(label.to_owned()).is_ok()
    {
        return None;
    }
    Some(label)
}

impl Listing {
    fn label<'a>(&self, field: &'a Value, limit: usize) -> Option<&'a str> {
        display_label(field.as_str()?, limit)
            .filter(|&label| self.external_id.as_deref() != Some(label))
    }
}

// CMA registers an owner-only member agent with its share ID as external
// ID. This is a display hint only, never evidence of a link or permission.
fn cma_listing(row: &Listing) -> bool {
    matches!(row.agent.owner, AgentOwner::Member(_))
        && row.agent.access == AgentAccess::Owner
        && row
            .external_id
            .as_deref()
            .and_then(|id| id.strip_prefix("gsh_"))
            .is_some_and(|id| {
                id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
}

pub(super) async fn agents(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    bytes: &[u8],
) -> Result<Value> {
    let page = checked_page::<Listing>(bytes)?;
    let mut output = value(&page)?;
    let nyxid = state.guild.as_ref().map(|cfg| cfg.runtime_id.as_str());
    let workflows = super::workflows::require_access(state, person)
        .await
        .is_ok();
    for (i, row) in page.items.iter().enumerate() {
        if Some(row.agent.runtime_id.as_str()) != nyxid {
            if cma_listing(row) {
                output["items"][i]["cma"] = json!(true);
            } else {
                if let Some(label) = row.label(&row.extensions["nyxid.ai/computer"], 60) {
                    output["items"][i]["computer"] = json!(label);
                }
                if let Some(setup) = runs_with::external(row) {
                    output["items"][i]["runs_with"] = value(setup)?;
                }
            }
        }
        let supports: Vec<_> = row
            .agent
            .supports
            .iter()
            .filter(|s| {
                *s == "commands"
                    || (workflows && matches!(s.as_str(), "expected_values" | "check_reports"))
            })
            .collect();
        if !supports.is_empty() {
            output["items"][i]["supports"] = json!(supports);
        }
        if assignment::runs_commands(&row.agent.supports) {
            output["items"][i]["capabilities"] = json!(
                row.capabilities
                    .iter()
                    .filter(|cap| {
                        cap.strip_prefix("command:")
                            .is_some_and(super::workflows::command_name)
                    })
                    .collect::<Vec<_>>()
            );
        }
        if row
            .agent
            .supports
            .iter()
            .any(|feature| feature == "expected_values")
        {
            output["items"][i]["supports_expected_values"] = json!(true);
        }
    }
    let Some(cfg) = &state.guild else {
        return Ok(output);
    };
    let ids: Vec<_> = page
        .items
        .iter()
        .filter(|r| r.agent.runtime_id.as_str() == cfg.runtime_id)
        .map(|r| r.agent.id.as_str())
        .collect();
    if ids.is_empty() {
        return Ok(output);
    }
    let shares: Vec<Share> = state
        .db
        .collection(guild_share::COLLECTION_NAME)
        .find(
            doc! {"runtime_id":&cfg.runtime_id,"workspace_id":ws.as_str(),"remote_id":{"$in":ids}},
        )
        .limit(PAGE_SIZE as i64)
        .await
        .map_err(|_| Error::Unavailable)?
        .try_collect()
        .await
        .map_err(|_| Error::Unavailable)?;
    if Box::pin(runs_with::personal(
        &state.db,
        &person.user.to_string(),
        &cfg.runtime_id,
        &page.items,
        &shares,
        &mut output["items"],
    ))
    .await
    .is_err()
    {
        tracing::warn!("Workspace agent list could not load personal run settings");
    }
    // Share the caller's flag lookup within this request only. Organizational
    // policy is specific to each specialist. Keep up to four checks in flight.
    let personal = OnceCell::new();
    let checks = page
        .items
        .into_iter()
        .enumerate()
        .filter(|(_, row)| row.agent.runtime_id.as_str() == cfg.runtime_id)
        .map(|(i, row)| {
            let personal = &personal;
            let share = shares
                .iter()
                .find(|s| s.remote_id.as_deref() == Some(row.agent.id.as_str()));
            async move {
                let hint = match share {
                    Some(s) => Box::pin(assess(state, person, &row, s, personal))
                        .await
                        .unwrap_or(Hint::Unavailable),
                    None => Hint::Unavailable,
                };
                (i, hint)
            }
        });
    let pending = stream::iter(checks).buffer_unordered(4);
    tokio::pin!(pending);
    while let Some((i, hint)) = pending.next().await {
        output["items"][i]["leadership"] = value(hint)?;
    }
    Ok(output)
}

pub(super) enum RoleChange<'a> {
    Create,
    Edit(&'a DepartmentId, Revision),
    Coordinator(Revision),
    Repair(Option<&'a DepartmentId>),
}

async fn verify_role(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    agent: &AgentId,
    share: &Share,
    role: RoleChange<'_>,
) -> Result<()> {
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    if !(matches!(me.role, Some(Role::Admin | Role::Owner))
        || me.role == Some(Role::Member) && matches!(role, RoleChange::Repair(_)))
    {
        return Err(Error::Refused);
    }
    let place: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
            .send(state, person)
            .await?,
    )?;
    if &place.id != ws
        || place.state != Lifecycle::Active
        || place.stopped.is_some()
        || if share.organization.is_some() {
            place.owner != Owner::Organization(share.user_id.clone())
        } else {
            me.member_id.as_str() != share.member_id
        }
    {
        return Err(Error::Changed);
    }
    let valid = match role {
        RoleChange::Create => true,
        RoleChange::Coordinator(rev) => place.revision == rev,
        RoleChange::Repair(None) => place.coordinator.as_ref() == Some(agent),
        RoleChange::Edit(id, _) | RoleChange::Repair(Some(id)) => {
            let dept: Department = parse(
                &call(
                    state,
                    "getDepartment",
                    Some(ws),
                    Some(Resource::Department(id)),
                )?
                .send(state, person)
                .await?,
            )?;
            &dept.id == id
                && dept.state == Lifecycle::Active
                && match role {
                    RoleChange::Edit(_, rev) => dept.revision == rev,
                    _ => dept.leader.as_ref().and_then(Leader::agent) == Some(agent),
                }
        }
    };
    if !valid {
        return Err(Error::Changed);
    }
    person.revalidate(state).await?;
    Ok(())
}

pub(super) async fn ensure(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &AgentId,
    grant: Option<&str>,
    role: RoleChange<'_>,
) -> Result<()> {
    let external = || {
        if grant.is_some() {
            Err(Error::Changed)
        } else {
            Ok(())
        }
    };
    let Some(cfg) = &state.guild else {
        return external();
    };
    let row: Listing = parse(
        &call(state, "getAgent", Some(ws), Some(Resource::Agent(id)))?
            .send(state, person)
            .await?,
    )?;
    if &row.agent.id != id || !row.agent.enabled || row.agent.state != AgentState::Active {
        return Err(Error::Changed);
    }
    if row.agent.runtime_id.as_str() != cfg.runtime_id {
        return external();
    }
    let share = state
        .db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(
            doc! {"workspace_id":ws.as_str(),"runtime_id":&cfg.runtime_id,"remote_id":id.as_str()},
        )
        .await
        .map_err(|_| Error::Unavailable)?
        .ok_or(Error::Changed)?;
    match Box::pin(assess(state, person, &row, &share, &OnceCell::new())).await? {
        Hint::Ready => Ok(()),
        // Routing and review work without the ability to create child work.
        Hint::Owner | Hint::Administrator if grant.is_none() => Ok(()),
        Hint::Owner | Hint::Administrator => Err(Error::Refused),
        Hint::Grant { review, policy, .. } if grant == Some(&review) => {
            Box::pin(verify_role(state, person, ws, id, &share, role)).await?;
            let actor = AuditActor {
                user_id: person.user.to_string(),
                ip_address: None,
                user_agent: None,
                api_key_id: None,
                api_key_name: None,
            };
            Box::pin(registration::grant_creation(
                state,
                actor,
                &share,
                policy.as_deref(),
            ))
            .await
            .map_err(|e| match e {
                AppError::NotFound(_) | AppError::Forbidden(_) => Error::Refused,
                AppError::Conflict(_) | AppError::BadRequest(_) => Error::Changed,
                _ => Error::Unavailable,
            })
        }
        _ => Err(Error::Changed),
    }
}

#[cfg(test)]
mod tests;
