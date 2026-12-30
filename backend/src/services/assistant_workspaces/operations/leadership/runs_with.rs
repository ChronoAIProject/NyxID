//! Display settings for the signed-in agent list only. Never send the local
//! projection back to a runtime or use a reported permission as authority.
use super::*;
use crate::{
    models::{
        assistant_agent,
        assistant_settings::{self, AccessMode},
        feature_flag_override,
    },
    services::{
        assistant_model_policy as policy, assistant_nyxagent as engine, assistant_platform_model,
        feature_flag_service as flags, guild,
        platform_model_service::{self as platform, selection_names},
    },
};
use mongodb::{Database, bson::Document};
use std::collections::HashMap;

#[derive(Serialize)]
pub(super) struct RunsWith<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    default_model: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permission: Option<&'a str>,
}

pub(super) fn external(row: &Listing) -> Option<RunsWith<'_>> {
    let extension = &row.extensions["nyxid.ai/runs_with"];
    let model = row.label(&extension["model"], 60);
    let effort = row.label(&extension["effort"], 20);
    let permission = extension["permission"].as_str().filter(|&p| {
        matches!(p, "ask" | "auto" | "full_access" | "read_only")
            && row.external_id.as_deref() != Some(p)
    });
    (model.is_some() || effort.is_some() || permission.is_some()).then_some(RunsWith {
        model,
        default_model: false,
        effort,
        permission,
    })
}

#[derive(Deserialize)]
struct LocalAgent {
    #[serde(rename = "_id")]
    id: String,
    model: String,
    model_choice: Option<String>,
    reasoning_effort: Option<String>,
    access_mode_override: Option<AccessMode>,
}

#[derive(Deserialize)]
struct Batch {
    agents: Vec<LocalAgent>,
    settings: Option<Settings>,
    flags: Vec<flags::ScopedOverride>,
    names: Option<selection_names::Names>,
}

#[derive(Deserialize)]
struct Settings {
    access_mode: Option<AccessMode>,
    #[serde(default)]
    skip_destructive_confirmation: bool,
}

impl Settings {
    fn mode(&self) -> AccessMode {
        // Same legacy opt-out as assistant_settings_service::get.
        self.access_mode
            .unwrap_or(if self.skip_destructive_confirmation {
                AccessMode::Autopilot
            } else {
                AccessMode::default()
            })
    }
}

const FLAGS: &[&str] = &[policy::FLAG, platform::FLAG];

async fn load(db: &Database, owner: &str, ids: Vec<&str>) -> Result<Option<Batch>> {
    let pipeline = [
        doc! {"$match":{"_id":{"$in":ids},"user_id":owner,"destroyed_at":null,
        "kind":{"$in":["nyxbot","specialist"]}}},
        doc! {"$project":{"model":1,"model_choice":1,"reasoning_effort":1,"access_mode_override":1}},
        doc! {"$group":{"_id":null,"agents":{"$push":"$$ROOT"},
        "choices":{"$addToSet":{"$ifNull":["$model_choice","$model"]}}}},
        doc! {"$lookup":{"from":assistant_settings::COLLECTION_NAME,"as":"settings","pipeline":[
            {"$match":{"_id":owner}},
            {"$project":{"access_mode":1,"skip_destructive_confirmation":1}}
        ]}},
        doc! {"$lookup":{"from":feature_flag_override::COLLECTION_NAME,
        "pipeline":flags::scoped_overrides(owner,FLAGS)?,"as":"flags"}},
        selection_names::lookup(owner, "choices"),
        doc! {"$project":{"agents":1,"flags":1,"settings":{"$first":"$settings"},"names":{"$first":"$names"}}},
    ];
    db.collection::<Document>(assistant_agent::COLLECTION_NAME)
        .aggregate(pipeline)
        .with_type::<Batch>()
        .await
        .map_err(|_| Error::Unavailable)?
        .try_next()
        .await
        .map_err(|_| Error::Unavailable)
}

pub(super) async fn personal(
    db: &Database,
    owner: &str,
    runtime: &str,
    rows: &[Listing],
    shares: &[Share],
    output: &mut Value,
) -> Result<()> {
    // The local share binds both IDs and the member. An external ID alone
    // must never select a local record, even on the configured runtime.
    let mut positions = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if row.agent.runtime_id.as_str() == runtime
            && let AgentOwner::Member(member) = &row.agent.owner
            && let Some(share) = shares.iter().find(|s| {
                s.remote_id.as_deref() == Some(row.agent.id.as_str())
                    && s.user_id == owner
                    && s.organization.is_none()
                    && s.member_id == member.as_str()
                    && s.desired
                    && s.ended_generation != Some(s.generation)
                    && row.external_id.as_deref() == Some(s.agent_id.as_str())
            })
        {
            positions.insert(share.agent_id.as_str(), i);
        }
    }
    if positions.is_empty() {
        return Ok(());
    }
    let Some(batch) = load(db, owner, positions.keys().copied().collect()).await? else {
        return Ok(());
    };
    let enabled = flags::resolve_scoped_overrides(owner, FLAGS, batch.flags);
    let policy_enabled = enabled.iter().any(|f| f == policy::FLAG);
    let names = batch
        .names
        .filter(|_| enabled.iter().any(|f| f == platform::FLAG));
    let inherited = batch
        .settings
        .as_ref()
        .map(Settings::mode)
        .unwrap_or_default();
    for agent in batch.agents {
        let Some(&i) = positions.get(agent.id.as_str()) else {
            continue;
        };
        let choice = agent
            .model_choice
            .as_deref()
            .unwrap_or_else(|| policy::preference(&agent.model, None, policy_enabled, false));
        let default_model =
            choice.is_empty() || policy::automatic(choice) || choice == engine::DEFAULT_MODEL;
        let alias = engine::valid_legacy_model(choice)
            .then(|| guild::profile_label(choice))
            .flatten();
        let model = if default_model || assistant_platform_model::own::is_own(choice) {
            None
        } else if assistant_platform_model::valid_id(choice) {
            names.as_ref().and_then(|n| n.get(owner, choice))
        } else {
            alias.as_deref()
        };
        let permission = match agent.access_mode_override.unwrap_or(inherited) {
            AccessMode::AskEveryTime => "ask",
            AccessMode::Nyxmode => "auto",
            AccessMode::Autopilot => "full_access",
        };
        output[i]["runs_with"] = value(RunsWith {
            model: model.and_then(|m| display_label(m, 160)),
            default_model,
            effort: agent
                .reasoning_effort
                .as_deref()
                .and_then(|e| display_label(e, 20)),
            permission: Some(permission),
        })?;
    }
    Ok(())
}
