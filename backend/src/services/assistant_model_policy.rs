use std::collections::HashSet;

use bson::{Document, doc};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::Database;
use uuid::Uuid;

use super::{
    assistant_nyxagent as engine, audit_service, feature_flag_service as flags, org_service,
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_model_policy::{COLLECTION_NAME, Policy, Routes},
        platform_model::{Effect, PlatformModel, SubjectKind},
        user::User,
    },
};

pub const FLAG: &str = "assistant:model-policy";
pub const AUTO: &str = "auto";
pub const THINKING: &str = "auto-thinking";

pub fn automatic(choice: &str) -> bool {
    matches!(choice, AUTO | THINKING)
}

pub fn legacy_default(model: &str) -> &str {
    match model {
        AUTO => engine::DEFAULT_MODEL,
        THINKING => "nyxagent/research",
        id => id,
    }
}

/// A saved choice records intent even when its ID is also a built-in default.
pub fn preference<'a>(
    model: &'a str,
    choice: Option<&'a str>,
    enabled: bool,
    channel: bool,
) -> &'a str {
    if !enabled {
        return legacy_default(choice.unwrap_or(model));
    }
    choice.unwrap_or(match model {
        engine::DEFAULT_MODEL => AUTO,
        "nyxagent/research" => THINKING,
        "nyxagent/channel" if channel => AUTO,
        _ => model,
    })
}

pub fn channel_work(row: &crate::models::assistant_conversation::AssistantConversation) -> bool {
    use crate::models::assistant_conversation::TurnOrigin;
    row.automation_thread
        || row.channel.is_some()
        || row.active_turn.as_ref().is_some_and(|t| {
            matches!(t.origin, TurnOrigin::Channel | TurnOrigin::Trigger)
                || t.automation_work.is_some()
        })
}

pub fn valid_specialty(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

#[derive(Clone)]
pub enum Scope {
    Global,
    Org(String),
    Person(String),
}

impl Scope {
    pub fn key(&self) -> String {
        match self {
            Self::Global => "global".into(),
            Self::Org(id) => format!("org:{id}"),
            Self::Person(id) => id.clone(),
        }
    }
}

pub async fn get(db: &Database, scope: &Scope) -> AppResult<Option<Policy>> {
    Ok(db
        .collection::<Policy>(COLLECTION_NAME)
        .find_one(doc! {"_id":scope.key()})
        .await?)
}

async fn primary_org(db: &Database, person: &str) -> AppResult<Option<String>> {
    let user = db
        .collection::<User>("users")
        .find_one(doc! {"_id":person})
        .await?;
    if let Some(ref user) = user
        && user.user_type.is_org()
    {
        return Ok(Some(user.id.clone()));
    }
    if let Some(org) = user.and_then(|u| u.primary_org_id)
        && org_service::get_active_membership(db, &org, person)
            .await?
            .is_some()
    {
        return Ok(Some(org));
    }
    Ok(None)
}

async fn applicable(
    db: &Database,
    person: Option<&str>,
    org: Option<&str>,
) -> AppResult<Vec<Policy>> {
    let keys: Vec<_> = person
        .map(str::to_owned)
        .into_iter()
        .chain(org.map(|id| Scope::Org(id.into()).key()))
        .chain(Some(Scope::Global.key()))
        .collect();
    let mut rows: Vec<Policy> = db
        .collection(COLLECTION_NAME)
        .find(doc! {"_id":{"$in":&keys}})
        .limit(3)
        .await?
        .try_collect()
        .await?;
    rows.sort_by_key(|row| keys.iter().position(|key| key == &row.id));
    Ok(rows)
}

tokio::task_local! {
    static REQUEST_COHORT: (String, bool);
}

pub(crate) async fn with_request_cohort<T>(
    actor: String,
    enabled: bool,
    admission: impl Future<Output = T>,
) -> T {
    REQUEST_COHORT.scope((actor, enabled), admission).await
}

/// A group ACL covers one owner. The personal cohort also honors flag
/// overrides from the actor's other active memberships.
pub(crate) async fn cohort_enabled(db: &Database, actor: &str) -> AppResult<bool> {
    let enabled = !flags::personal_flags_enabled(db, actor, &[FLAG])
        .await?
        .is_empty();
    if enabled {
        flags::warn_if_flag_in_effect_unready(db, actor, FLAG).await;
    }
    Ok(enabled)
}

pub async fn active(db: &Database, actor: &str) -> AppResult<bool> {
    let cohort = REQUEST_COHORT
        .try_with(|(person, enabled)| (person == actor).then_some(*enabled))
        .ok()
        .flatten();
    let enabled = match cohort {
        Some(enabled) => enabled,
        None => cohort_enabled(db, actor).await?,
    };
    require_ready_when_active(db, enabled).await
}

pub(crate) async fn active_for_turn(
    db: &Database,
    actor: &str,
    start: &engine::TurnStart,
) -> AppResult<bool> {
    if let Some(access) = start
        .org_access
        .as_ref()
        .and_then(|access| access.channel())
        && access.execution().guest
    {
        let enabled = flags::resolve_enabled_features(
            db,
            &access.execution().org_id,
            "",
            crate::models::org_membership::OrgRole::Member,
        )
        .await?
        .iter()
        .any(|key| key == FLAG);
        return require_ready_when_active(db, enabled).await;
    }
    active(db, actor).await
}

async fn require_ready_when_active(db: &Database, active: bool) -> AppResult<bool> {
    if active {
        super::security_readiness_service::require_serving(db, FLAG).await?;
    }
    Ok(active)
}

pub async fn for_agent(db: &Database, actor: &str, agent_owner: &str) -> AppResult<Vec<Policy>> {
    let owning_org = actor != agent_owner
        && db
            .collection::<Document>("users")
            .find_one(doc! {"_id":agent_owner,"user_type":"org"})
            .projection(doc! {"_id":1})
            .await?
            .is_some();
    let org = if owning_org {
        Some(agent_owner.to_owned())
    } else {
        primary_org(db, actor).await?
    };
    applicable(db, Some(actor), org.as_deref()).await
}

pub fn allowed(rows: &[Policy], model: &str) -> bool {
    rows.iter()
        .find_map(|r| r.allowed_models.as_ref())
        .is_none_or(|list| list.iter().any(|m| m == model))
}

pub async fn check_pick(
    db: &Database,
    actor: &str,
    agent_owner: &str,
    model: &str,
) -> AppResult<bool> {
    if active(db, actor).await? {
        if automatic(model) || allowed(&for_agent(db, actor, agent_owner).await?, model) {
            return Ok(true);
        }
        return Err(AppError::AssistantModelUnavailable);
    }
    if automatic(model) {
        return Err(AppError::AssistantModelUnavailable);
    }
    Ok(false)
}

#[derive(Clone, Copy)]
pub enum Work<'a> {
    Chat,
    Thinking,
    Channel,
    Specialist(Option<&'a str>),
}

pub struct Resolution<'a> {
    pub model: &'a str,
    pub reason: &'static str,
    pub displaced: bool,
}

// 'unusable' contains candidates declined by the ordinary turn admission checks.
pub fn resolve<'a>(
    rows: &'a [Policy],
    choice: &'a str,
    work: Work<'_>,
    builtin: &'a str,
    unusable: &HashSet<String>,
) -> Resolution<'a> {
    let explicit = !automatic(choice);
    let mut reason = "route";
    if explicit && allowed(rows, choice) && !unusable.contains(choice) {
        return Resolution {
            model: choice,
            reason: "explicit",
            displaced: false,
        };
    }
    if explicit {
        reason = if allowed(rows, choice) {
            "unavailable"
        } else {
            "outside_allowed_list"
        };
    }
    let specialties = rows.iter().filter_map(|row| match work {
        Work::Specialist(Some(role)) => row.routes.specialist_roles.get(role),
        _ => None,
    });
    let routes = rows.iter().filter_map(|row| match work {
        Work::Thinking => row.routes.thinking.as_ref(),
        Work::Channel => row.routes.channel.as_ref(),
        Work::Specialist(_) => row.routes.specialist.as_ref(),
        Work::Chat => row.routes.chat.as_ref(),
    });
    let chat_defaults = rows.iter().filter_map(|row| {
        if matches!(work, Work::Specialist(_)) {
            row.routes.chat.as_ref()
        } else {
            None
        }
    });
    for model in specialties.chain(routes).chain(chat_defaults) {
        if !super::assistant_platform_model::own::is_own(model)
            && allowed(rows, model)
            && !unusable.contains(model)
        {
            return Resolution {
                model,
                reason,
                displaced: explicit,
            };
        }
        if !explicit {
            reason = "route_unavailable";
        }
    }
    Resolution {
        model: builtin,
        reason: if reason == "route" { "builtin" } else { reason },
        displaced: explicit,
    }
}

/// Request the next candidate only when the live check declines a platform
/// route. The first legacy profile (including the built-in) ends the search.
pub(crate) fn candidates<'a>(
    rows: &'a [Policy],
    choice: &'a str,
    work: Work<'a>,
    builtin: &'a str,
    mut unusable: HashSet<String>,
) -> impl Iterator<Item = Resolution<'a>> {
    let mut previous: Option<&str> = None;
    std::iter::from_fn(move || {
        if let Some(model) = previous {
            if !model.starts_with("nyxid/") {
                return None;
            }
            unusable.insert(model.to_owned());
        }
        let next = resolve(rows, choice, work, builtin, &unusable);
        previous = Some(next.model);
        Some(next)
    })
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub expected_revision: Option<Uuid>,
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub routes: Routes,
}

fn validate(update: &Update, inherited: &[Policy]) -> AppResult<()> {
    let bad = |s: &str| AppError::ValidationError(s.into());
    if let Some(list) = &update.allowed_models
        && (list.len() > 32
            || list.iter().collect::<HashSet<_>>().len() != list.len()
            || list.iter().any(|id| !engine::valid_model(id)))
    {
        return Err(bad("Choose up to 32 distinct public model IDs"));
    }
    let routes = &update.routes;
    if routes.specialist_roles.len() > 16
        || routes.specialist_roles.keys().any(|k| !valid_specialty(k))
    {
        return Err(bad("Choose up to 16 valid specialist roles"));
    }
    for id in [
        &routes.chat,
        &routes.thinking,
        &routes.channel,
        &routes.specialist,
    ]
    .into_iter()
    .flatten()
    .chain(routes.specialist_roles.values())
    {
        if !engine::valid_model(id)
            || !update
                .allowed_models
                .as_ref()
                .map_or_else(|| allowed(inherited, id), |list| list.contains(id))
        {
            return Err(bad("Every route must name an allowed public model ID"));
        }
    }
    Ok(())
}

async fn warnings(db: &Database, scope: &Scope, update: &Update) -> AppResult<Vec<String>> {
    let routes = &update.routes;
    let ids: std::collections::BTreeSet<_> = update
        .allowed_models
        .iter()
        .flatten()
        .chain(
            [
                &routes.chat,
                &routes.thinking,
                &routes.specialist,
                &routes.channel,
            ]
            .into_iter()
            .flatten(),
        )
        .chain(routes.specialist_roles.values())
        .filter(|m| m.starts_with("nyxid/"))
        .cloned()
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let requested = Vec::from_iter(ids);
    let rows: Vec<PlatformModel> = db
        .collection(crate::models::platform_model::COLLECTION_NAME)
        .find(doc! {"public_id":{"$in":&requested}})
        .await?
        .try_collect()
        .await?;
    let person = if let Scope::Person(id) = scope {
        Some(super::platform_model_service::EntitlementSnapshot::load(db, id).await?)
    } else {
        None
    };
    Ok(requested
        .into_iter()
        .filter(|id| {
            !rows.iter().any(|r| {
                if &r.public_id != id {
                    return false;
                }
                if let Some(person) = &person {
                    return person.policy_reason(&r.entitlements) == "allowed";
                }
                if let Scope::Org(org) = scope
                    && r.entitlements.rules.iter().any(|rule| {
                        rule.subject_kind == SubjectKind::Org
                            && &rule.subject_id == org
                            && rule.effect == Effect::Deny
                    })
                {
                    return false;
                }
                r.entitlements.all_people
                    || r.entitlements.rules.iter().any(|rule| {
                        rule.effect == Effect::Allow
                            && match scope {
                                Scope::Org(org) => {
                                    rule.subject_kind == SubjectKind::Org && &rule.subject_id == org
                                }
                                _ => true,
                            }
                    })
            })
        })
        .collect())
}

pub async fn write(
    db: &Database,
    scope: Scope,
    actor: audit_service::AuditActor,
    expected: Option<Uuid>,
    update: Option<Update>,
) -> AppResult<(Option<Policy>, Vec<String>)> {
    super::security_readiness_service::require_serving(db, FLAG).await?;
    let org = if let Scope::Person(id) = &scope {
        primary_org(db, id).await?
    } else {
        None
    };
    let warnings = if let Some(update) = &update {
        let inherited = match &scope {
            Scope::Global => Vec::new(),
            _ => applicable(db, None, org.as_deref()).await?,
        };
        validate(update, &inherited)?;
        warnings(db, &scope, update).await?
    } else {
        Vec::new()
    };
    let next = update.map(|update| Policy {
        id: scope.key(),
        revision: Uuid::new_v4().to_string(),
        allowed_models: update.allowed_models,
        routes: update.routes,
        updated_by: actor.user_id.clone(),
        updated_at: Utc::now(),
    });
    let ctx = (
        db.clone(),
        scope,
        actor,
        expected.map(|v| v.to_string()),
        next,
    );
    super::transaction_service::run_db_only(
        db,
        &ctx,
        |session, (db, scope, actor, expected, next)| {
            Box::pin(replace_in_session(
                db,
                session,
                scope,
                actor,
                expected.as_deref(),
                next.as_ref(),
            ))
        },
    )
    .await?;
    Ok((ctx.4, warnings))
}

async fn replace_in_session(
    db: &Database,
    session: &mut mongodb::ClientSession,
    scope: &Scope,
    actor: &audit_service::AuditActor,
    expected: Option<&str>,
    next: Option<&Policy>,
) -> AppResult<()> {
    match scope {
        Scope::Person(id) => {
            super::erasure_admission::fence_in_session(db, id, session).await?;
            if db
                .collection::<Document>("users")
                .find_one(doc! {"_id": id, "user_type": {"$ne": "org"}})
                .session(&mut *session)
                .await?
                .is_none()
            {
                return Err(AppError::NotFound("Person not found".into()));
            }
        }
        Scope::Org(org) => {
            let grant = db.collection::<Document>("org_memberships").update_one(
                doc! {"org_user_id": org, "member_user_id": &actor.user_id, "revoked_at": null, "role": "admin"},
                doc! {"$inc": {"model_policy_write_fence": 1_i64}},
            ).session(&mut *session).await?;
            if grant.matched_count != 1 {
                return Err(AppError::OrgRoleInsufficient("Admin role required".into()));
            }
        }
        Scope::Global => {}
    }
    let collection = db.collection::<Policy>(COLLECTION_NAME);
    let filter = doc! {"_id": scope.key(), "revision": expected};
    let conflict = || AppError::Conflict("Model policy changed. Reload before saving.".into());
    let matched = match (next, expected) {
        (Some(row), None) => {
            collection
                .insert_one(row)
                .session(&mut *session)
                .await
                .map_err(|error| {
                    if super::assistant_team_service::is_duplicate(&error) {
                        conflict()
                    } else {
                        error.into()
                    }
                })?;
            true
        }
        (Some(row), Some(_)) => {
            collection
                .replace_one(filter, row)
                .session(&mut *session)
                .await?
                .matched_count
                == 1
        }
        (None, Some(_)) => {
            collection
                .delete_one(filter)
                .session(&mut *session)
                .await?
                .deleted_count
                == 1
        }
        (None, None) => false,
    };
    if !matched {
        return Err(conflict());
    }
    audit_service::log_actor_event_in_transaction(db, session, actor, "assistant_model_policy_changed",
        serde_json::json!({"scope":scope.key(), "revision":next.map(|r| &r.revision), "deleted":next.is_none()})).await
}

pub(crate) struct AdmissionSnapshot {
    pub actor: String,
    pub agent_id: String,
    pub policies: Vec<Policy>,
    pub unavailable_profiles: HashSet<String>,
    pub platform_rate_ttl: Option<u64>,
}

pub(crate) fn targets(rows: &[Policy]) -> HashSet<&str> {
    rows.iter()
        .flat_map(|row| {
            let r = &row.routes;
            [&r.chat, &r.thinking, &r.channel, &r.specialist]
                .into_iter()
                .flatten()
                .chain(r.specialist_roles.values())
                .map(String::as_str)
        })
        .filter(|id| allowed(rows, id))
        .collect()
}

pub(crate) async fn bind_turn(
    db: &Database,
    session: &mut mongodb::ClientSession,
    row: &mut crate::models::assistant_conversation::AssistantConversation,
    start: &engine::TurnStart,
    metadata: Option<&engine::RestartMetadata>,
) -> AppResult<()> {
    use super::assistant_platform_model as platform;
    use crate::models::{assistant_agent::AssistantAgent, assistant_conversation::TurnOrigin};
    if !active_for_turn(db, &row.user_id, start).await? {
        if start.origin == TurnOrigin::User && start.model.as_deref().is_some_and(automatic) {
            return Err(AppError::AssistantModelUnavailable);
        }
        if let Some(choice) = row.model_choice.as_deref() {
            let fallback = legacy_default(choice);
            if fallback != row.model {
                reset_model(row, fallback.to_owned());
            }
        }
        if start.conversation_id.is_none() {
            row.model_choice = None;
        }
        row.policy_reason = None;
        row.policy_notice_at = None;
        row.policy_notice_turn = None;
        return platform::bind_in_session(db, session, row).await;
    }
    let agent = db
        .collection::<AssistantAgent>("assistant_agents")
        .find_one(doc! {"_id":row.agent_id.as_deref()})
        .session(&mut *session)
        .await?
        .ok_or_else(|| AppError::NotFound("Agent not found".into()))?;
    let snapshot = metadata.and_then(|m| m.policy_snapshot.as_ref());
    let loaded;
    let rows = match snapshot {
        Some(s) if s.actor == row.user_id && s.agent_id == agent.id => &s.policies,
        Some(_) => {
            return Err(AppError::Conflict(
                "The agent changed during model selection".into(),
            ));
        }
        None => {
            loaded = for_agent(db, &row.user_id, &agent.user_id).await?;
            &loaded
        }
    };
    let channel =
        matches!(start.origin, TurnOrigin::Channel | TurnOrigin::Trigger) || channel_work(row);
    let choice = preference(&row.model, row.model_choice.as_deref(), true, channel).to_owned();
    if start.conversation_id.is_none()
        && start.origin == TurnOrigin::User
        && start.model.is_some()
        && !automatic(&choice)
        && !allowed(rows, &choice)
    {
        return Err(AppError::AssistantModelUnavailable);
    }
    let work = if choice == THINKING {
        Work::Thinking
    } else if channel {
        Work::Channel
    } else if !agent.is_nyxbot() {
        Work::Specialist(agent.specialty.as_deref())
    } else {
        Work::Chat
    };
    let builtin = if choice == THINKING {
        "nyxagent/research"
    } else if channel && agent.model == "nyxagent/channel" {
        "nyxagent/channel"
    } else {
        engine::DEFAULT_MODEL
    };
    let prior = row.model.clone();
    let unusable = snapshot
        .map(|s| s.unavailable_profiles.clone())
        .unwrap_or_default();
    let mut routes = candidates(rows, &choice, work, builtin, unusable);
    let resolution = loop {
        let result = routes.next().ok_or_else(platform::unavailable)?;
        if platform::own::is_own(&choice) && result.model != choice {
            return Err(platform::unavailable());
        }
        if !result.model.starts_with("nyxid/") {
            break result;
        }
        let routed = automatic(&choice) || result.model != choice;
        if routed {
            let subject = platform::turn_subject(row);
            let ttl = match subject {
                super::platform_model_service::Subject::Workspace(_) => {
                    Some(super::guild::organization::model::rate_ttl())
                }
                _ => snapshot.and_then(|s| s.platform_rate_ttl),
            };
            if platform::incompatible_turn(row) || ttl.is_none() {
                continue;
            }
            if platform::plan_for(db, subject, result.model, ttl.unwrap_or_default())
                .await
                .is_err()
            {
                continue;
            }
        }
        row.model = result.model.into();
        match platform::bind_in_session(db, session, row).await {
            Ok(()) => break result,
            Err(
                AppError::AssistantModelUnavailable
                | AppError::SecurityReadinessUnavailable
                | AppError::Forbidden(_)
                | AppError::NotFound(_),
            ) if !platform::own::is_own(&choice)
                && (routed || (!rows.is_empty() && start.conversation_id.is_some())) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    };
    drop(routes);
    row.model = prior.clone();
    let changed = resolution.model != prior;
    if changed {
        if row.message_count > 0 || row.nyxagent_session_id.is_some() {
            reset_model(row, resolution.model.into());
        } else {
            row.model = resolution.model.into();
        }
        if start.conversation_id.is_some() {
            let actor = audit_service::AuditActor {
                user_id: row.user_id.clone(),
                ip_address: None,
                user_agent: None,
                api_key_id: None,
                api_key_name: None,
            };
            audit_service::log_actor_event_in_transaction(
                db,
                session,
                &actor,
                "assistant_model_changed",
                serde_json::json!({
                    "scope": "conversation", "conversation_id": row.id, "agent_id": agent.id,
                    "reason": "policy", "preference": choice, "resolution": resolution.reason
                }),
            )
            .await?;
        }
    }
    if resolution.displaced && (changed || row.policy_notice_at.is_none()) {
        row.policy_notice_at = Some(Utc::now());
        row.policy_notice_turn = row.active_turn.as_ref().map(|t| t.turn_id.clone());
    } else if !resolution.displaced {
        row.policy_notice_at = None;
        row.policy_notice_turn = None;
    }
    row.policy_reason = Some(resolution.reason.into());
    row.model_choice = Some(choice);
    Ok(())
}

fn reset_model(
    row: &mut crate::models::assistant_conversation::AssistantConversation,
    model: String,
) {
    row.model = model;
    row.owner_model_route = None;
    row.nyxagent_session_id = None;
    row.nyxagent_instruction_binding = None;
    row.nyxagent_last_response_id = None;
    row.context_reset_at = Some(Utc::now());
    row.context_reset_reason = Some("model_changed".into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        org_membership::{OrgMembership, OrgRole},
        user::UserType,
    };
    use crate::test_utils;

    fn route(id: &str, model: &str) -> Policy {
        Policy {
            id: id.into(),
            allowed_models: None,
            revision: Uuid::new_v4().to_string(),
            updated_by: "admin".into(),
            updated_at: Utc::now(),
            routes: Routes {
                chat: Some(model.into()),
                ..Default::default()
            },
        }
    }

    #[test]
    fn inherits_each_field_and_skips_an_unusable_platform_route() {
        let mut person = route("person", "nyxid/example");
        person.allowed_models = Some(vec![
            "nyxid/example".into(),
            "nyxagent/worker".into(),
            "nyxagent/channel".into(),
        ]);
        let mut org = route("org", "nyxagent/worker");
        org.routes.channel = Some("nyxagent/channel".into());
        let rows = [person, org, route("global", "nyxagent/chat")];
        let excluded = HashSet::from(["nyxid/example".into()]);
        let result = resolve(&rows, AUTO, Work::Chat, "nyxagent/chat", &excluded);
        assert_eq!(
            (result.model, result.reason),
            ("nyxagent/worker", "route_unavailable")
        );
        assert_eq!(
            resolve(&rows, AUTO, Work::Channel, "nyxagent/chat", &excluded).model,
            "nyxagent/channel"
        );
        let displaced = resolve(
            &rows,
            "nyxagent/removed",
            Work::Chat,
            "nyxagent/chat",
            &excluded,
        );
        assert!(displaced.displaced);
        assert_eq!(displaced.reason, "outside_allowed_list");
    }

    #[test]
    fn explicit_profiles_are_distinct_from_auto_and_its_thinking_mode() {
        let mut policy = route("global", "nyxagent/new");
        policy.routes.thinking = Some("nyxagent/deep".into());
        policy
            .routes
            .specialist_roles
            .insert("legal".into(), "nyxagent/law".into());
        let rows = [policy];
        for (choice, work, expected) in [
            (THINKING, Work::Thinking, "nyxagent/deep"),
            (AUTO, Work::Specialist(Some("legal")), "nyxagent/law"),
            ("nyxagent/research", Work::Thinking, "nyxagent/research"),
            ("nyxagent/chat", Work::Chat, "nyxagent/chat"),
        ] {
            assert_eq!(
                resolve(&rows, choice, work, "nyxagent/chat", &HashSet::new()).model,
                expected
            );
        }
    }

    #[tokio::test]
    async fn primary_and_owning_org_use_separate_policy_chains() {
        let db = test_utils::connect_transaction_test_database("model_policy_orgs").await;
        let actor = Uuid::new_v4().to_string();
        let primary = org_service::create_org_user(&db, "Primary", None, None)
            .await
            .unwrap();
        let other = org_service::create_org_user(&db, "Owning", None, None)
            .await
            .unwrap();
        let mut user = test_utils::test_user(&actor, UserType::Person);
        user.primary_org_id = Some(primary.id.clone());
        db.collection::<User>("users")
            .insert_one(user)
            .await
            .unwrap();
        for org in [&primary, &other] {
            db.collection::<OrgMembership>("org_memberships")
                .insert_one(test_utils::test_membership(
                    &org.id,
                    &actor,
                    OrgRole::Admin,
                    None,
                ))
                .await
                .unwrap();
        }
        let global = route("global", "nyxagent/chat");
        let per_org = route(&Scope::Org(primary.id.clone()).key(), "nyxagent/primary");
        let owning = route(&Scope::Org(other.id.clone()).key(), "nyxagent/owned");
        db.collection::<Policy>(COLLECTION_NAME)
            .insert_many([global, per_org, owning])
            .await
            .unwrap();
        for (owner, expected) in [(&actor, "nyxagent/primary"), (&other.id, "nyxagent/owned")] {
            let rows = for_agent(&db, &actor, owner).await.unwrap();
            assert_eq!(
                resolve(
                    &rows,
                    AUTO,
                    Work::Chat,
                    engine::DEFAULT_MODEL,
                    &HashSet::new()
                )
                .model,
                expected
            );
        }
        test_utils::drop_test_database(&db).await;
    }

    #[tokio::test]
    async fn guest_setup_and_adapter_auto_turns_skip_platform_routes() {
        let fixture =
            super::super::assistant_authority_tests::orchestrator_fixture("model_policy_lanes")
                .await;
        let db = &fixture.state.db;
        super::super::security_readiness_service::ready_test_replica(db).await;
        flags::set_platform_override(db, FLAG, &flags::FlagTarget::Global, true, &fixture.owner)
            .await
            .unwrap();
        let mut policy = route("global", "nyxid/private");
        policy.routes.channel = Some("nyxid/private".into());
        let snapshot = engine::RestartMetadata {
            policy_snapshot: Some(AdmissionSnapshot {
                actor: fixture.owner.clone(),
                agent_id: fixture.row.agent_id.clone().unwrap(),
                policies: vec![policy],
                platform_rate_ttl: Some(60),
                unavailable_profiles: Default::default(),
            }),
            ..Default::default()
        };
        let mut start = engine::TurnStart::from(&engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
            agent_id: None,
            conversation_id: Some(fixture.row.id.clone()),
            text: "Hello".into(),
            model: None,
            access_mode: None,
        });
        start.origin = crate::models::assistant_conversation::TurnOrigin::Channel;
        for (guest, setup, adapter) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let mut row = fixture.row.clone();
            row.model_choice = Some(AUTO.into());
            row.guest_turn = guest;
            row.guest_model_setup = setup;
            row.active_turn.as_mut().unwrap().channel_adapter_origin =
                adapter.then(|| crate::models::channel_adapter::TurnAuthority {
                    binding_id: "binding".into(),
                    session_id: "session".into(),
                    binding_revision: 1,
                    generation: 1,
                    credential_identity: "test".into(),
                });
            assert!(super::super::assistant_platform_model::incompatible_turn(
                &row
            ));
            let mut session = db.client().start_session().await.unwrap();
            session.start_transaction().await.unwrap();
            bind_turn(db, &mut session, &mut row, &start, Some(&snapshot))
                .await
                .unwrap();
            assert_eq!(row.model, engine::DEFAULT_MODEL);
            assert_eq!(row.policy_reason.as_deref(), Some("route_unavailable"));
            assert!(row.active_turn.unwrap().platform_model_context.is_none());
            session.abort_transaction().await.unwrap();
        }
        super::super::security_readiness_service::stop_test_replica(db).await;
        test_utils::drop_test_database(db).await;
    }

    #[tokio::test]
    async fn legacy_chat_follows_global_org_and_person_routes_and_audits_context_resets() {
        let fixture =
            super::super::assistant_authority_tests::orchestrator_fixture("model_policy_scopes")
                .await;
        let db = &fixture.state.db;
        let owner = &fixture.owner;
        let org = org_service::create_org_user(db, "Model policy", None, None)
            .await
            .unwrap();
        db.collection::<OrgMembership>("org_memberships")
            .insert_one(test_utils::test_membership(
                &org.id,
                owner,
                OrgRole::Member,
                None,
            ))
            .await
            .unwrap();
        db.collection::<Document>("users")
            .update_one(doc! {"_id":owner}, doc! {"$set":{"primary_org_id":&org.id}})
            .await
            .unwrap();
        super::super::security_readiness_service::ready_test_replica(db).await;
        flags::set_platform_override(db, FLAG, &flags::FlagTarget::Global, true, owner)
            .await
            .unwrap();
        fixture.finish_turn(&fixture.row).await;
        let threads = db.collection::<Document>("assistant_conversations");
        let request = engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
            agent_id: None,
            conversation_id: Some(fixture.row.id.clone()),
            text: "Hello".into(),
            model: None,
            access_mode: None,
        };
        for (index, (scope, model)) in [
            (Scope::Global, "nyxagent/global"),
            (Scope::Org(org.id), "nyxagent/worker"),
            (Scope::Person(owner.clone()), "nyxagent/research"),
        ]
        .into_iter()
        .enumerate()
        {
            threads.update_one(doc!{"_id":&fixture.row.id}, doc!{"$set":{"model":"nyxagent/chat","nyxagent_session_id":"previous","nyxagent_last_response_id":"response"},"$unset":{"model_choice":""}}).await.unwrap();
            db.collection::<Policy>(COLLECTION_NAME)
                .insert_one(route(&scope.key(), model))
                .await
                .unwrap();
            let row = engine::begin_turn(db, owner, &request, &fixture.state.encryption_keys)
                .await
                .unwrap();
            assert_eq!(row.model, model);
            assert_eq!(row.model_choice.as_deref(), Some(AUTO));
            assert_eq!(row.context_reset_reason.as_deref(), Some("model_changed"));
            assert!(row.nyxagent_session_id.is_none() && row.nyxagent_last_response_id.is_none());
            assert_eq!(db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME).count_documents(doc!{"event_type":"assistant_model_changed","event_data.reason":"policy","event_data.preference":AUTO,"event_data.conversation_id":&row.id}).await.unwrap(), (index+1) as u64);
            fixture.finish_turn(&row).await;
        }
        super::super::security_readiness_service::stop_test_replica(db).await;
        test_utils::drop_test_database(db).await;
    }

    #[test]
    fn legacy_defaults_depend_on_work_and_saved_explicit_picks_win() {
        for (model, channel, expected) in [
            ("nyxagent/chat", false, AUTO),
            ("nyxagent/research", false, THINKING),
            ("nyxagent/channel", true, AUTO),
            ("nyxagent/channel", false, "nyxagent/channel"),
            ("nyxagent/worker", false, "nyxagent/worker"),
            ("nyxid/example", true, "nyxid/example"),
        ] {
            assert_eq!(preference(model, None, true, channel), expected);
            assert_eq!(preference(model, Some(model), true, channel), model);
            assert_eq!(preference(model, None, false, channel), model);
        }
    }

    #[tokio::test]
    async fn legacy_research_routes_to_thinking_and_other_allowed_profiles_stay_explicit() {
        let f =
            super::super::assistant_authority_tests::orchestrator_fixture("policy_legacy_route")
                .await;
        let db = &f.state.db;
        f.finish_turn(&f.row).await;
        let mut policy = route("global", "nyxagent/fast");
        policy.routes.thinking = Some("nyxagent/deep".into());
        policy.allowed_models = Some(
            [
                "nyxagent/fast",
                "nyxagent/deep",
                "nyxagent/custom",
                "nyxagent/chat",
            ]
            .map(String::from)
            .to_vec(),
        );
        db.collection::<Policy>(COLLECTION_NAME)
            .insert_one(policy)
            .await
            .unwrap();
        flags::set_platform_override(db, FLAG, &flags::FlagTarget::Global, true, &f.owner)
            .await
            .unwrap();
        let threads = db.collection::<Document>("assistant_conversations");
        let request = engine::TurnRequest {
            conversation_id: Some(f.row.id.clone()),
            text: "hello".into(),
            model: None,
            attachment_ids: vec![],
            acknowledgement_id: None,
            retry_of: None,
            agent_id: None,
            access_mode: None,
        };
        for (stored, choice, model) in [
            ("nyxagent/research", THINKING, "nyxagent/deep"),
            ("nyxagent/custom", "nyxagent/custom", "nyxagent/custom"),
        ] {
            threads
                .update_one(
                    doc! {"_id":&f.row.id},
                    doc! {"$set":{"model":stored},"$unset":{"model_choice":""}},
                )
                .await
                .unwrap();
            let row = engine::begin_turn(db, &f.owner, &request, &f.state.encryption_keys)
                .await
                .unwrap();
            assert_eq!(row.model, model);
            assert_eq!(row.model_choice.as_deref(), Some(choice));
            f.finish_turn(&row).await;
        }
        engine::change_model(db, &f.owner, &f.row.id, "nyxagent/chat")
            .await
            .unwrap();
        let row = engine::begin_turn(db, &f.owner, &request, &f.state.encryption_keys)
            .await
            .unwrap();
        assert_eq!(row.model, "nyxagent/chat");
        assert_eq!(row.model_choice.as_deref(), Some("nyxagent/chat"));
        super::super::security_readiness_service::stop_test_replica(db).await;
        test_utils::drop_test_database(db).await;
    }

    #[tokio::test]
    async fn new_thread_and_specialist_inherit_auto_from_legacy_nyxbot() {
        use super::super::assistant_team_service as team;
        let f =
            super::super::assistant_authority_tests::orchestrator_fixture("policy_legacy_agent")
                .await;
        let db = &f.state.db;
        assert!(
            team::ensure_nyxbot(db, &f.owner)
                .await
                .unwrap()
                .model_choice
                .is_none()
        );
        flags::set_platform_override(db, FLAG, &flags::FlagTarget::Global, true, &f.owner)
            .await
            .unwrap();
        db.collection::<Policy>(COLLECTION_NAME)
            .insert_one(route("global", "nyxagent/fast"))
            .await
            .unwrap();
        let request = engine::TurnRequest {
            conversation_id: None,
            text: "hello".into(),
            model: None,
            attachment_ids: vec![],
            acknowledgement_id: None,
            retry_of: None,
            agent_id: None,
            access_mode: None,
        };
        let row = engine::begin_turn(db, &f.owner, &request, &f.state.encryption_keys)
            .await
            .unwrap();
        assert_eq!(row.model, "nyxagent/fast");
        assert_eq!(row.model_choice.as_deref(), Some(AUTO));
        let (agent, home) = team::create_specialist(
            db,
            &f.state.encryption_keys,
            &f.owner,
            team::CreateRequest {
                machines: None,
                logins: None,
                name: "writer".into(),
                description: "Writes reports".into(),
                display_name: None,
                persona: None,
                voice_instructions: None,
                targets: Default::default(),
                account_read: false,
                specialty: None,
                created_by: "user",
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(agent.model_choice.as_deref(), Some(AUTO));
        assert_eq!(home.model_choice.as_deref(), Some(AUTO));
        super::super::security_readiness_service::stop_test_replica(db).await;
        test_utils::drop_test_database(db).await;
    }

    #[tokio::test]
    async fn disabled_policy_leaves_legacy_rows_untouched() {
        let f = super::super::assistant_authority_tests::orchestrator_fixture("policy_legacy_off")
            .await;
        let db = &f.state.db;
        db.collection::<Policy>(COLLECTION_NAME)
            .insert_one(route("global", "nyxagent/worker"))
            .await
            .unwrap();
        f.finish_turn(&f.row).await;
        let request = engine::TurnRequest {
            conversation_id: Some(f.row.id.clone()),
            text: "hello".into(),
            model: None,
            attachment_ids: vec![],
            acknowledgement_id: None,
            retry_of: None,
            agent_id: None,
            access_mode: None,
        };
        let row = engine::begin_turn(db, &f.owner, &request, &f.state.encryption_keys)
            .await
            .unwrap();
        assert_eq!(row.model, "nyxagent/chat");
        assert!(
            row.model_choice.is_none()
                && row.policy_reason.is_none()
                && row.policy_notice_at.is_none()
        );
        let raw = db
            .collection::<Document>("assistant_conversations")
            .find_one(doc! {"_id":row.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!raw.contains_key("model_choice"));
        assert_eq!(
            db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {"event_type":"assistant_model_changed"})
                .await
                .unwrap(),
            0
        );
        super::super::security_readiness_service::stop_test_replica(db).await;
        test_utils::drop_test_database(db).await;
    }

    #[tokio::test]
    async fn policy_admission_resets_context_and_preserves_displaced_pick() {
        let fixture =
            super::super::assistant_authority_tests::orchestrator_fixture("model_policy_turns")
                .await;
        let db = &fixture.state.db;
        let mut policy = route("global", "nyxagent/worker");
        policy.allowed_models = Some(vec!["nyxagent/worker".into()]);
        db.collection::<Policy>(COLLECTION_NAME)
            .insert_one(&policy)
            .await
            .unwrap();
        let request = engine::TurnRequest {
            acknowledgement_id: None,
            retry_of: None,
            attachment_ids: vec![],
            agent_id: None,
            conversation_id: None,
            text: "Hello".into(),
            model: Some("nyxagent/custom".into()),
            access_mode: None,
        };
        let legacy =
            engine::begin_turn(db, &fixture.owner, &request, &fixture.state.encryption_keys)
                .await
                .unwrap();
        assert_eq!(legacy.model, "nyxagent/custom");
        assert!(legacy.model_choice.is_none());
        let threads = db.collection::<Document>("assistant_conversations");
        threads.update_one(doc!{"_id":&legacy.id},doc!{"$set":{"active_turn":null,"nyxagent_session_id":"old","nyxagent_last_response_id":"old"}}).await.unwrap();
        super::super::security_readiness_service::ready_test_replica(db).await;
        flags::set_platform_override(db, FLAG, &flags::FlagTarget::Global, true, &fixture.owner)
            .await
            .unwrap();
        assert!(matches!(
            engine::change_model(db, &fixture.owner, &legacy.id, "nyxagent/custom").await,
            Err(AppError::AssistantModelUnavailable)
        ));
        let continuation = engine::TurnRequest {
            conversation_id: Some(legacy.id.clone()),
            model: None,
            ..request
        };
        let row = engine::begin_turn(
            db,
            &fixture.owner,
            &continuation,
            &fixture.state.encryption_keys,
        )
        .await
        .unwrap();
        assert_eq!(row.model, "nyxagent/worker");
        assert_eq!(row.model_choice.as_deref(), Some("nyxagent/custom"));
        assert_eq!(row.context_reset_reason.as_deref(), Some("model_changed"));
        assert!(row.nyxagent_session_id.is_none() && row.nyxagent_last_response_id.is_none());
        let note = row.policy_notice_at.unwrap();
        threads
            .update_one(doc! {"_id":&legacy.id}, doc! {"$set":{"active_turn":null}})
            .await
            .unwrap();
        let next = engine::begin_turn(
            db,
            &fixture.owner,
            &continuation,
            &fixture.state.encryption_keys,
        )
        .await
        .unwrap();
        assert_eq!(
            next.policy_notice_at.unwrap().timestamp_millis(),
            note.timestamp_millis()
        );
        super::super::security_readiness_service::stop_test_replica(db).await;
        test_utils::drop_test_database(db).await;
    }
}
