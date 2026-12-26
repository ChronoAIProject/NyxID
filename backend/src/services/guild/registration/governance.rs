//! An administrator publishes an organization specialist independently of
//! their own membership. The actor remains the person in the audit record.
use super::*;
use crate::{
    models::{
        assistant_agent::AssistantAgent,
        assistant_settings::AccessMode,
        guild_share::{ModelRoute, OrganizationConsent},
    },
    services::{
        guild::organization,
        org_agent_service::{self as acl, MemberFence, SpecialistRights},
    },
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publication {
    pub mode: AccessMode,
    pub(super) version: String,
    pub(super) confirm_publication: bool,
    #[serde(default)]
    pub(super) confirm_restricted_chat: bool,
}

#[derive(Serialize)]
pub(crate) struct Policy {
    pub id: String,
    pub can_publish: bool,
    pub available: bool,
    pub model_unavailable: bool,
    pub channel_model: bool,
    #[serde(skip)]
    route: Option<ModelRoute>,
    #[serde(skip)]
    automatic: bool,
    pub restricted_chat: bool,
    pub unavailable_skills: Vec<String>,
    #[serde(skip)]
    pub(crate) public_skills: Vec<String>,
    pub version: String,
    #[serde(skip)]
    digest: String,
}

impl Policy {
    pub(crate) fn current(&self, share: &Share) -> bool {
        share.organization.as_ref().is_some_and(|c| {
            !c.requires_confirmation
                && share.status != Status::Blocked
                && c.publication_id.is_some()
                && organization::model::matches_choice(
                    self.automatic,
                    c.model_route.as_ref(),
                    self.route.as_ref(),
                )
                && c.grant_digest.as_ref() == Some(&self.digest)
                && self
                    .public_skills
                    .iter()
                    .all(|pin| c.public_skills.contains(pin))
        })
    }
}

pub(crate) async fn draft(
    db: &Database,
    actor: &str,
    id: &str,
) -> AppResult<Option<(AssistantAgent, Policy)>> {
    let (agent, rights) = match manager(db, actor, id).await {
        Ok(pair) => pair,
        Err(AppError::NotFound(_) | AppError::Forbidden(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let result = match policy(db, actor, &agent, rights).await {
        Ok(p) if p.available => p,
        Ok(_) | Err(AppError::NotFound(_) | AppError::Forbidden(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some((agent, result)))
}

fn version(
    agent: &AssistantAgent,
    public: &[String],
    route: Option<&ModelRoute>,
) -> AppResult<String> {
    let rendered = serde_json::to_string(&(
        &agent.id,
        &agent.user_id,
        &agent.name,
        agent.org_access_revision,
        agent.skills_revision,
        public,
        route.filter(|_| !organization::model::automatic(agent)),
        agent.org_use_revision,
        agent.org_maintain_revision,
        organization::grant_digest(agent)?,
    ))
    .map_err(|_| changed())?;
    Ok(crate::services::guild::routing::digest(&rendered))
}

pub(crate) async fn manager(
    db: &Database,
    actor: &str,
    id: &str,
) -> AppResult<(AssistantAgent, SpecialistRights)> {
    let agent = db
        .collection::<AssistantAgent>(AGENTS)
        .find_one(doc! {"_id":id,"user_id":{"$ne":actor},"kind":"specialist","destroyed_at":null})
        .await?
        .ok_or_else(absent)?;
    let rights = acl::specialist_rights(
        actor,
        &agent,
        &acl::access(db, actor, &agent.user_id).await?,
    );
    if !(rights.can_govern || rights.can_maintain) || !team::valid_name(&agent.name) {
        return Err(absent());
    }
    Ok((agent, rights))
}

pub(crate) async fn policy(
    db: &Database,
    actor: &str,
    agent: &AssistantAgent,
    rights: SpecialistRights,
) -> AppResult<Policy> {
    let available = if let Some(runtime) = organization::runtime() {
        organization::enabled(db, &agent.user_id, runtime).await?
            && actor_enabled(db, actor).await?
    } else {
        false
    };
    if !available && !rights.can_govern {
        return Err(absent());
    }
    let public_skills = if available {
        organization::skills::selection(db, agent).await
    } else {
        vec![]
    };
    let (channel_model, route) = if available {
        let profile = organization::model::profile(db, agent).await?;
        (
            profile == organization::model::CHANNEL,
            Box::pin(organization::model::resolve_profile(db, agent, profile)).await?,
        )
    } else {
        (false, None)
    };
    Ok(Policy {
        id: agent.user_id.clone(),
        can_publish: rights.can_govern,
        available: available && route.is_some(),
        channel_model,
        model_unavailable: available && route.is_none(),
        restricted_chat: agent.org_user_ids.is_some(),
        version: version(agent, &public_skills, route.as_ref())?,
        route,
        automatic: organization::model::automatic(agent),
        unavailable_skills: organization::skills::excluded(agent, &public_skills),
        public_skills,
        digest: organization::grant_digest(agent)?,
    })
}

pub(crate) async fn actor_enabled(db: &Database, actor: &str) -> AppResult<bool> {
    let flags = flags::personal_feature_snapshot(db, actor).await?;
    Ok(flags
        .enabled
        .iter()
        .any(|k| k == flags::WORKSPACE_ORG_AGENTS_FLAG_KEY))
}

pub(super) async fn verify(
    state: &AppState,
    actor: &str,
    owner: &str,
    workspace: &str,
) -> AppResult<()> {
    let runtime = &state.guild.as_ref().ok_or_else(absent)?.runtime_id;
    if !organization::enabled(&state.db, owner, runtime).await?
        || !actor_enabled(&state.db, actor).await?
    {
        return Err(absent());
    }
    let ws = WorkspaceId::try_from(workspace.to_owned()).map_err(|_| absent())?;
    tokio::time::timeout(limits::DIRECTORY_TIMEOUT, async {
        Directory::connect(state)
            .await?
            .participant(&ws, actor)
            .await
    })
    .await
    .unwrap_or(Err(Unavailable))
    .map_err(|_| changed())?
    .ok_or_else(absent)?;
    Ok(())
}

pub(super) struct Approval {
    pub owner: String,
    pub admin: bool,
    pub publication: Option<Publication>,
    eligibility: i64,
    public_skills: Vec<String>,
    maintain: i64,
    route: Option<ModelRoute>,
}

impl Approval {
    pub(super) async fn new(
        db: &Database,
        agent: &AssistantAgent,
        rights: SpecialistRights,
        publication: Option<Publication>,
    ) -> AppResult<Self> {
        let public_skills = if publication.is_some() {
            organization::skills::selection(db, agent).await
        } else {
            vec![]
        };
        let route = if publication.is_some() {
            let profile = organization::model::profile(db, agent).await?;
            if profile == organization::model::CHANNEL {
                return Err(AppError::BadRequest(
                    organization::model::CHANNEL_MESSAGE.into(),
                ));
            }
            Some(
                Box::pin(organization::model::resolve_profile(db, agent, profile))
                    .await?
                    .ok_or(AppError::AssistantModelUnavailable)?,
            )
        } else {
            None
        };
        if let Some(p) = &publication
            && p.version != version(agent, &public_skills, route.as_ref())?
        {
            return Err(changed());
        }
        Ok(Self {
            owner: agent.user_id.clone(),
            admin: rights.can_govern,
            route,
            publication,
            eligibility: rights.eligibility_revision,
            public_skills,
            maintain: agent.org_maintain_revision,
        })
    }

    pub(super) async fn confirm(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        change: &Change<'_>,
        previous: Option<&Share>,
    ) -> AppResult<Option<OrganizationConsent>> {
        let actor = &change.actor.user_id;
        let agent = db.collection::<AssistantAgent>(AGENTS)
            .find_one(doc!{"_id":change.agent_id,"user_id":&self.owner,"kind":"specialist","destroyed_at":null})
            .session(&mut *tx).await?.ok_or_else(absent)?;
        let rights =
            acl::member_rights_in_session(db, tx, actor, &agent, MemberFence::MemberAndOrg).await?;
        if !(rights.can_govern || rights.can_maintain)
            || self.admin != rights.can_govern
            || self.eligibility != rights.eligibility_revision
            || self.maintain != agent.org_maintain_revision
        {
            return Err(absent());
        }
        let Some(target) = &change.target else {
            return Ok(None);
        };
        let p = self.publication.as_ref().ok_or_else(changed)?;
        if p.version != version(&agent, &self.public_skills, self.route.as_ref())?
            || self.route != Box::pin(organization::model::resolve(db, &agent)).await?
            || !organization::enabled(db, &self.owner, &target.runtime_id).await?
            || !actor_enabled(db, actor).await?
        {
            return Err(changed());
        }
        let digest = organization::grant_digest(&agent)?;
        let publication_id = if p.confirm_publication {
            if !rights.can_govern || (agent.org_user_ids.is_some() && !p.confirm_restricted_chat) {
                return Err(changed());
            }
            Uuid::new_v4().to_string()
        } else {
            let old = previous.filter(|s| s.desired).ok_or_else(changed)?;
            let consent = old
                .organization
                .as_ref()
                .filter(|c| !c.requires_confirmation && c.grant_digest.as_ref() == Some(&digest))
                .ok_or_else(changed)?;
            if old.status == Status::Blocked
                || change.reconnect.is_some()
                || !organization::model::matches_choice(
                    organization::model::automatic(&agent),
                    consent.model_route.as_ref(),
                    self.route.as_ref(),
                )
                || widens(old, consent.mode, target, p.mode)
                || self
                    .public_skills
                    .iter()
                    .any(|pin| !consent.public_skills.contains(pin))
            {
                return Err(AppError::Forbidden(
                    "An organization administrator must approve this change.".into(),
                ));
            }
            if let (Some(prior), Some(next)) = (&consent.model_route, &self.route)
                && prior.profile != next.profile
            {
                organization::model::audit_change(db, tx, old, prior, next).await?;
            }
            consent.publication_id.clone().ok_or_else(changed)?
        };
        Ok(Some(OrganizationConsent {
            model_route: self.route.clone(),
            mode: p.mode,
            requires_confirmation: false,
            grant_digest: Some(digest),
            publication_id: Some(publication_id),
            public_skills: self.public_skills.clone(),
        }))
    }
}

fn widens(old: &Share, before: AccessMode, target: &Target, after: AccessMode) -> bool {
    let tools = |v| match v {
        Tools::Off => 0,
        Tools::Read => 1,
        Tools::ReadAndCreate => 2,
    };
    let freedom = |v| match v {
        AccessMode::AskEveryTime => 0,
        AccessMode::Nyxmode => 1,
        AccessMode::Autopilot => 2,
    };
    let audience = |access| match access {
        Assignment::Owner => 0,
        Assignment::Department => 1,
        Assignment::Workspace => 2,
    };
    audience(target.access) > audience(old.access)
        || tools(target.tools) > tools(old.tools)
        || freedom(after) > freedom(before)
        || (target.show_model && !old.show_model)
        || (target.show_skills && !old.show_skills)
        || (target.description.is_some() && target.description != old.description)
}
