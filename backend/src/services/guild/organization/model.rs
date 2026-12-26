//! Resolve the organization's route before consent. No credential is opened
//! and no provider request is made during the review.
use super::*;
use crate::{
    models::{
        downstream_service::DownstreamService, guild_share::ModelRoute,
        usage_meter::CredentialClass,
    },
    services::{
        assistant_direct::DIRECT_LLM_SLUG, assistant_model_policy as policy,
        assistant_nyxagent as engine, assistant_platform_model as platform,
        platform_model_service::Subject, proxy_service,
    },
};
use std::sync::OnceLock;

pub(in crate::services::guild) static RATE_TTL: OnceLock<u64> = OnceLock::new();

pub(crate) fn rate_ttl() -> u64 {
    RATE_TTL.get().copied().unwrap_or(900)
}

pub(in crate::services::guild) fn automatic(agent: &AssistantAgent) -> bool {
    policy::automatic(policy::preference(
        &agent.model,
        agent.model_choice.as_deref(),
        true,
        true,
    ))
}

pub(in crate::services::guild) fn matches_choice(
    automatic: bool,
    approved: Option<&ModelRoute>,
    resolved: Option<&ModelRoute>,
) -> bool {
    matches!((approved, resolved), (Some(old), Some(new))
        if old == new || (automatic && old.profile != new.profile))
}

// Record a policy transition with the first admission that uses it, or a
// settings save. Reading a share never changes a running turn's route.
pub(in crate::services::guild) async fn audit_change(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    share: &Share,
    old: &ModelRoute,
    next: &ModelRoute,
) -> AppResult<()> {
    use crate::services::{audit_service, security_effect_service};
    let intent = audit_service::required::intent(
        None,
        "assistant.workspace.default_model_changed",
        Some(
            serde_json::json!({"owner_id":share.user_id,"agent_id":share.agent_id,
        "workspace_id":share.workspace_id,"generation":share.generation,
        "previous_profile":old.profile,"profile":next.profile}),
        ),
    )?;
    security_effect_service::enqueue_in_session(db, tx, &[intent]).await
}

pub(crate) async fn resolve(
    db: &Database,
    agent: &AssistantAgent,
) -> AppResult<Option<ModelRoute>> {
    Ok(selection(db, agent).await?.route)
}

const CHANNEL: &str = "nyxagent/channel";
pub(crate) const CHANNEL_MESSAGE: &str = "This agent uses the model for messaging channels, which isn't available in Workspaces. Choose another model.";

pub(in crate::services::guild) struct Selection {
    pub channel_model: bool,
    pub route: Option<ModelRoute>,
}

pub(in crate::services::guild) async fn selection(
    db: &Database,
    agent: &AssistantAgent,
) -> AppResult<Selection> {
    let owner = &agent.user_id;
    let mut selection = Selection {
        channel_model: false,
        route: None,
    };
    if agent.model == CHANNEL && agent.model_choice.is_none() {
        selection.channel_model = true;
        return Ok(selection);
    }
    let selected = policy::preference(&agent.model, agent.model_choice.as_deref(), true, true);
    let builtin = policy::legacy_default(selected);
    let policies = if policy::active(db, owner).await? {
        policy::for_agent(db, owner, owner).await?
    } else {
        Vec::new()
    };
    let work = if selected == policy::THINKING {
        policy::Work::Thinking
    } else {
        policy::Work::Channel
    };
    for candidate in policy::candidates(&policies, selected, work, builtin, Default::default()) {
        if candidate.displaced {
            break;
        }
        let profile = candidate.model;
        selection.channel_model = profile == CHANNEL;
        // Only a definite denial of an automatic candidate allows fallback.
        // Price, readiness and database failures leave the publication intact.
        selection.route = Box::pin(resolve_profile(db, agent, profile.to_owned())).await?;
        if selection.route.is_some() || !policy::automatic(selected) {
            break;
        }
    }
    Ok(selection)
}

pub(super) async fn resolve_profile(
    db: &Database,
    agent: &AssistantAgent,
    profile: String,
) -> AppResult<Option<ModelRoute>> {
    match Box::pin(resolve_inner(db, agent, profile)).await {
        Ok(route) => Ok(Some(route)),
        // Only a definitive denial or a removed binding invalidates consent.
        Err(
            AppError::AssistantTurnRequired
            | AppError::AssistantModelUnavailable
            | AppError::NotFound(_)
            | AppError::Forbidden(_),
        ) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn resolve_inner(
    db: &Database,
    agent: &AssistantAgent,
    profile: String,
) -> AppResult<ModelRoute> {
    let owner = &agent.user_id;
    if platform::valid_id(&profile) && !platform::own::is_own(&profile) {
        platform::require_ready(db).await?;
        let plan = Box::pin(platform::plan_for(
            db,
            Subject::Workspace(owner),
            &profile,
            rate_ttl(),
        ))
        .await?;
        platform::agent_scope(db, owner, agent, &plan.offering.id).await?;
        // The platform selects routes. Publication binds the model and
        // offering, with the payer class compared separately on ModelRoute.
        let binding = format!("{}:{}", plan.model.id, plan.offering.id);
        return Ok(ModelRoute {
            profile,
            catalog: plan.offering.id,
            slug: plan.offering.slug,
            connection: None,
            credential: CredentialClass::NyxidManagedMaster,
            binding,
        });
    }
    if profile == CHANNEL || !engine::valid_legacy_model(&profile) {
        return Err(denied());
    }
    let established = agent
        .owner_model_route
        .as_deref()
        .filter(|r| r.profile == profile);
    let filter = if let Some(r) = established {
        doc! {"_id":&r.catalog_service_id}
    } else if matches!(
        profile.as_str(),
        engine::DEFAULT_MODEL | "nyxagent/research"
    ) {
        doc! {"slug":DIRECT_LLM_SLUG}
    } else {
        return Err(denied());
    };
    let service = db
        .collection::<DownstreamService>("downstream_services")
        .find_one(filter)
        .await?
        .filter(|s| s.inference.is_some() && !s.forward_access_token && !s.inject_delegation_token)
        .ok_or_else(denied)?;
    if !service.is_active {
        return Err(AppError::BillingProviderUnavailable(
            "Model temporarily unavailable".into(),
        ));
    }
    let catalog = service.id.clone();
    let slug = service.slug.clone();
    let (connection, credential, identity) = if let Some(r) =
        proxy_service::read_default_model_authority(db, owner, &slug).await?
    {
        let implicit = slug == DIRECT_LLM_SLUG && r.is_auto_connected && r.master_credential;
        if (!implicit && !agent.grants.service_ids.contains(&r.user_service_id))
            || r.node_id.is_some()
            || r.pool_selection.is_some()
            || r.target.service.id != catalog
            || r.target.service.inference.is_none()
            || r.org_routing.is_some()
        {
            return Err(denied());
        }
        let instance=db.collection::<UserService>(crate::models::user_service::COLLECTION_NAME)
            .find_one(doc!{"_id":&r.user_service_id,"user_id":owner,"catalog_service_id":&catalog,"is_active":true}).await?.ok_or_else(denied)?;
        if instance.node_id.is_some()
            || instance.forward_access_token
            || instance.inject_delegation_token
            || instance.deleted_at.is_some()
            || instance.service_type != "http"
        {
            return Err(denied());
        }
        let class = if r.master_credential {
            CredentialClass::NyxidManagedMaster
        } else if r.target.auth_method == "none" {
            CredentialClass::NoAuth
        } else if r.api_key_id.is_none() {
            return Err(denied());
        } else if r.credential_source.as_deref() == Some("platform") {
            CredentialClass::NyxidPlatformOauthApp
        } else {
            CredentialClass::UserOwned
        };
        let binding = serde_json::json!([
            r.target.base_url,
            r.target.auth_method,
            r.target.auth_key_name,
            r.target.service.auth_scheme,
            instance.user_id
        ]);
        (Some(r.user_service_id), class, binding)
    } else {
        if slug != DIRECT_LLM_SLUG {
            return Err(denied());
        }
        proxy_service::authorize_master_credential(
            db,
            &service,
            &proxy_service::EffectiveActor::from_user_id(owner),
        )
        .await?;
        (
            None,
            CredentialClass::NyxidManagedMaster,
            serde_json::Value::Null,
        )
    };
    if established.is_some_and(|r| r.connection_id != connection) {
        return Err(denied());
    }
    let binding = crate::services::assistant_continuation::canonical_digest(&serde_json::json!([
        identity,
        service.base_url,
        service.auth_method,
        service.auth_key_name,
        service.auth_scheme
    ]));
    Ok(ModelRoute {
        profile,
        catalog,
        slug,
        connection,
        credential,
        binding,
    })
}

#[cfg(test)]
pub(crate) async fn default_service(state: &crate::AppState) {
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = uuid::Uuid::new_v4().to_string();
    service.slug = DIRECT_LLM_SLUG.into();
    service.base_url = "http://127.0.0.1:1".into();
    service.auth_method = "bearer".into();
    service.visibility = "public".into();
    service.service_category = "internal".into();
    service.platform_key = None;
    service.requires_user_credential = false;
    service.forward_access_token = false;
    service.inject_delegation_token = false;
    service.inference = Some(
        serde_json::from_value(
            serde_json::json!({"wire_protocol":"openai_responses","model_list":true}),
        )
        .unwrap(),
    );
    crate::handlers::credential_record_fixtures::set_catalog_credential(
        &state.encryption_keys,
        &mut service,
        b"test",
    )
    .await;
    state
        .db
        .collection::<DownstreamService>("downstream_services")
        .insert_one(service)
        .await
        .unwrap();
}
