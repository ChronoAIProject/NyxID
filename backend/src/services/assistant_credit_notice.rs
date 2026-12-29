//! Personal NyxBot credit guidance. No provider calls or billing mutations.
use super::{
    account_credit_status::{self, Observation},
    assistant_links::AssistantPage,
    assistant_model_policy as policy, assistant_nyxagent as engine,
    assistant_platform_model as platform, assistant_team_service,
    billing::{self, BillingIngress, BillingRouteContext, NodeIntent, owner_resolver::PaysFrom},
    feature_flag_service, platform_key_service,
};
use crate::{
    AppState,
    errors::AppResult,
    models::{
        assistant_agent::{self, AssistantAgent, OwnerModelRoute},
        assistant_conversation::{AssistantConversation, TurnOrigin},
        assistant_settings::{self, AssistantSettings},
        credits::Credits,
        downstream_service::{self, DownstreamService},
        service_billing::BillingMetric,
        usage_meter::CredentialClass,
        user_service::{self, UserService},
    },
};
use chrono::{DateTime, Duration, Utc};
use mongodb::{
    Database,
    bson::{self, doc},
};
use serde::Serialize;

const LOW_CREDITS: Credits = Credits::from_whole(2);
const OBSERVATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

struct Charge {
    service: String,
    slug: String,
    metrics: Vec<BillingMetric>,
}

#[derive(Serialize)]
pub(crate) struct Status {
    #[serde(skip)]
    pub(crate) positive_credits: Option<bool>,
    level: Option<&'static str>,
    available: Option<String>,
    own_key: bool,
    valid_for_ms: i64,
}

fn current_credits(observation: &Observation, grants: Credits) -> Option<Credits> {
    if observation.freshness != "current"
        || !matches!(observation.wallet_status, "available" | "exhausted")
    {
        return None;
    }
    observation.available?.checked_add(grants).ok()
}

/// Whether one discretionary turn can be paid for. The turn's own reservation
/// still decides; the snapshot's age only matters for proving nothing is left.
fn can_pay(observation: &Observation, grants: Credits) -> Option<bool> {
    if !matches!(observation.wallet_status, "available" | "exhausted") {
        return None;
    }
    let positive = observation.available?.checked_add(grants).ok()? > Credits::ZERO;
    (positive || observation.freshness == "current").then_some(positive)
}

fn built_in(model: &str) -> bool {
    matches!(
        model,
        engine::DEFAULT_MODEL | "nyxagent/channel" | "nyxagent/research"
    )
}

/// An agent has no model route before its first turn. The same person's NyxBot
/// has already established the one this built-in model uses.
async fn established_route(
    db: &Database,
    owner: &str,
    model: &str,
) -> AppResult<Option<Box<OwnerModelRoute>>> {
    #[derive(serde::Deserialize)]
    struct Row {
        #[serde(default)]
        owner_model_route: Option<Box<OwnerModelRoute>>,
    }
    if !built_in(model) {
        return Ok(None);
    }
    Ok(db
        .collection::<Row>(assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"user_id":owner, "kind":"nyxbot", "destroyed_at":null})
        .projection(doc! {"_id":0, "owner_model_route":1})
        .await?
        .and_then(|row| row.owner_model_route)
        .filter(|route| route.profile == model))
}

fn level(
    observation: &Observation,
    grants: Credits,
    charge: &Charge,
) -> Option<(&'static str, Option<String>)> {
    if observation.allowances.iter().any(|a| {
        a.service_id == charge.service
            && charge.metrics.contains(&a.metric)
            && a.available_quantity > 0
    }) {
        return None;
    }
    let amount = current_credits(observation, grants)?;
    if amount >= LOW_CREDITS {
        Some(("sufficient", None))
    } else if amount > Credits::ZERO {
        Some(("low", Some(amount.to_string())))
    } else if observation.wallet_status == "exhausted" && amount == Credits::ZERO {
        Some(("exhausted", None))
    } else {
        None
    }
}

pub(super) fn personal(row: &AssistantConversation) -> bool {
    !row.guest_turn
        && !row.guest_model_setup
        && row.group_id.is_none()
        && row.agent_id.as_deref().is_some_and(|id| row.owns_agent(id))
        && row.active_turn.as_ref().is_none_or(|t| {
            t.channel_guest.is_none()
                && t.collaboration.is_none()
                && t.channel_context
                    .as_ref()
                    .is_none_or(|c| c.channel_guest.is_none() && c.org_origin.is_none())
        })
        && row
            .channel
            .as_ref()
            .is_none_or(|c| c.org_execution.is_none())
}

async fn charge(
    state: &AppState,
    agent: &AssistantAgent,
    model: &str,
    route: Option<&OwnerModelRoute>,
) -> AppResult<Option<Charge>> {
    use CredentialClass::{NoAuth, NyxidManagedMaster};
    let actor = &agent.user_id;
    if platform::own::is_own(model) {
        return Ok(None);
    }
    let (class, charge) = if platform::valid_id(model) {
        platform::validate_selection(&state.db, actor, agent, model, false).await?;
        let plan = platform::selection_plan(state, actor, model).await?;
        if !plan.tariff.paid() {
            return Ok(None);
        }
        (
            NyxidManagedMaster,
            Charge {
                service: plan.offering.id,
                slug: plan.offering.slug,
                metrics: plan
                    .tariff
                    .tariff()
                    .components
                    .iter()
                    .filter(|c| !c.explicit_free)
                    .map(|c| c.metric)
                    .collect(),
            },
        )
    } else {
        // Legacy profiles can use a separate inference service. Prefer the
        // server-bound owner route, never a guessed provider for a profile.
        let (filter, class) = if let Some(route) = route.filter(|r| r.profile == model) {
            if let Some(connection) = &route.connection_id {
                let Some(binding) = state.db.collection::<UserService>(user_service::COLLECTION_NAME)
                    .find_one(doc!{"_id":connection, "user_id":actor, "deleted_at":null, "is_active":true,
                        "catalog_service_id":&route.catalog_service_id}).await? else { return Ok(None) };
                if platform_key_service::binding(&binding) != "platform" {
                    return Ok(None);
                }
            }
            (
                doc! {"_id":&route.catalog_service_id, "is_active":true},
                NyxidManagedMaster,
            )
        } else if built_in(model) {
            (doc! {"slug":engine::SERVICE_SLUG, "is_active":true}, NoAuth)
        } else {
            return Ok(None);
        };
        let Some(service) = state
            .db
            .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
            .find_one(filter)
            .await?
        else {
            return Ok(None);
        };
        let context = BillingRouteContext::new(
            BillingIngress::Proxy,
            String::new(),
            actor.clone(),
            actor.clone(),
            None,
            None,
            Some(service.id.clone()),
            Some(service.slug.clone()),
            NodeIntent::Direct,
            service.auth_method.clone(),
            class,
            billing::metric_resolution::platform_metric_for_request(&service, false),
            service.billing.as_ref(),
            false,
        );
        if !context.service_platform_billable {
            return Ok(None);
        }
        (
            class,
            Charge {
                service: service.id,
                slug: service.slug,
                metrics: context.platform_specs().map(|(metric, _)| metric).collect(),
            },
        )
    };
    let payer = state
        .billing
        .owner_resolver()
        .resolve_for_ordinary_execution(actor, actor, class)
        .await?;
    Ok((payer.owner_id == *actor && payer.pays == PaysFrom::Personal).then_some(charge))
}

async fn observe(
    state: &AppState,
    actor: &str,
    agent_id: &str,
    row: Option<&AssistantConversation>,
    draft: Option<&str>,
) -> AppResult<Option<Status>> {
    if !state.billing.billing_enabled()
        || !state.billing.lago_configured()
        || row.is_some_and(|r| {
            !personal(r) || r.user_id != actor || r.agent_id.as_deref() != Some(agent_id)
        })
        || !feature_flag_service::billing_rollout_enabled(&state.db, actor, actor).await?
    {
        return Ok(None);
    }
    let agent = assistant_team_service::agent(&state.db, actor, agent_id).await?;
    if agent.user_id != actor || agent.destroyed_at.is_some() {
        return Ok(None);
    }
    let model = match row {
        Some(chat) => chat.model.clone(),
        None => {
            let choice = draft.unwrap_or(&agent.model);
            if policy::automatic(choice) && policy::active(&state.db, actor).await? {
                let rows = policy::for_agent(&state.db, actor, actor).await?;
                let (work, builtin) = if choice == policy::THINKING {
                    (policy::Work::Thinking, "nyxagent/research")
                } else if agent.is_nyxbot() {
                    (policy::Work::Chat, engine::DEFAULT_MODEL)
                } else {
                    (
                        policy::Work::Specialist(agent.specialty.as_deref()),
                        engine::DEFAULT_MODEL,
                    )
                };
                policy::resolve(&rows, choice, work, builtin, &Default::default())
                    .model
                    .to_owned()
            } else {
                choice.to_owned()
            }
        }
    };
    let route = row
        .and_then(|r| r.owner_model_route.as_deref())
        .or(agent.owner_model_route.as_deref())
        .filter(|r| r.profile == model);
    let established = if route.is_none() && !agent.is_nyxbot() {
        established_route(&state.db, actor, &model).await?
    } else {
        None
    };
    let route = route.or(established.as_deref());
    let Some(charge) = charge(state, &agent, &model, route).await? else {
        return Ok(None);
    };
    let own_key = platform::own::enabled(&state.db, actor)
        .await
        .unwrap_or(false);
    let (obs, grants) = account_credit_status::observe_for_service(
        &state.db,
        actor,
        Some((&charge.service, &charge.slug)),
    )
    .await?;
    if matches!(obs.wallet_status, "unconfigured" | "suspended") {
        return Ok(None);
    }
    let valid_for_ms = obs.balance_synced_at.map_or(0, |at| {
        (at + Duration::seconds(obs.maximum_age_seconds) - Utc::now())
            .num_milliseconds()
            .max(0)
    });
    let (level, available) = level(&obs, grants, &charge)
        .filter(|_| valid_for_ms > 0)
        .map_or((None, None), |(level, available)| (Some(level), available));
    Ok(Some(Status {
        // Matching allowances suppress a notice but do not prove the
        // person has credits for a discretionary model turn.
        positive_credits: can_pay(&obs, grants),
        level,
        available,
        own_key,
        valid_for_ms,
    }))
}

pub(crate) async fn web(
    state: &AppState,
    actor: &str,
    agent: &str,
    conversation: Option<&str>,
    draft: Option<&str>,
) -> Option<Status> {
    tokio::time::timeout(OBSERVATION_TIMEOUT, async {
        let row = match conversation {
            Some(id) => Some(engine::get_public(&state.db, actor, id).await.ok()?),
            None => None,
        };
        observe(state, actor, agent, row.as_ref(), draft)
            .await
            .ok()
            .flatten()
    })
    .await
    .ok()
    .flatten()
}

// One indexed read lets most channel turns skip the credit observation.
async fn claimable(db: &Database, person: &str, now: DateTime<Utc>) -> bool {
    let recent = doc! {"_id":person,
    "credit_notice_at":{"$gt":bson::DateTime::from_chrono(now - Duration::days(1))}};
    db.collection::<bson::Document>(assistant_settings::COLLECTION_NAME)
        .find_one(recent)
        .projection(doc! {"_id":1})
        .await
        .is_ok_and(|row| row.is_none())
}

// Hold the daily claim on the person, not on a channel or conversation.
// The conditional upsert can lose a race on _id. Either failure is silent.
async fn claim(db: &Database, person: &str, now: DateTime<Utc>) -> bool {
    let Ok(mut defaults) = bson::to_document(&AssistantSettings::defaults(person)) else {
        return false;
    };
    defaults.remove("_id");
    let filter = doc! {"_id":person, "$or":[
        {"credit_notice_at":null},
        {"credit_notice_at":{"$lte":bson::DateTime::from_chrono(now - Duration::days(1))}}
    ]};
    db.collection::<bson::Document>(assistant_settings::COLLECTION_NAME)
        .update_one(filter, doc!{"$setOnInsert":defaults, "$set":{"credit_notice_at":bson::DateTime::from_chrono(now)}})
        .upsert(true).await.is_ok()
}

fn line(frontend: &str, label: &str, own: bool) -> String {
    let topup = AssistantPage::Billing {
        tab: "billing",
        section: Some("billing/topup"),
    }
    .url(frontend);
    let mut line = format!("{label} [Add credits]({topup})");
    if own {
        let setup = AssistantPage::AgentDetails {
            agent: "nyxbot",
            tab: "overview",
        }
        .url(frontend);
        line.push_str(&format!(" or [use your own model key]({setup})"));
    }
    line
}

#[derive(Clone)]
pub(crate) struct ChannelNotice {
    pub failure: bool,
    pub text: String,
}

pub(crate) fn append(text: &str, notice: &str) -> String {
    if text.trim().is_empty() {
        notice.to_owned()
    } else {
        format!("{}\n\n{notice}", text.trim_end())
    }
}

pub(crate) fn channel<'a>(
    state: &'a AppState,
    row: &'a AssistantConversation,
    result: &'a engine::TurnResult,
) -> futures::future::BoxFuture<'a, Option<ChannelNotice>> {
    Box::pin(channel_notice(state, row, result))
}

async fn channel_notice(
    state: &AppState,
    row: &AssistantConversation,
    result: &engine::TurnResult,
) -> Option<ChannelNotice> {
    let turn = row.active_turn.as_ref()?;
    if !(turn.origin == TurnOrigin::Channel || turn.platform_origin.is_some())
        || !personal(row)
        || (result.error.is_none() && result.text.trim().is_empty())
    {
        return None;
    }
    tokio::time::timeout(OBSERVATION_TIMEOUT, async {
        let agent = row.agent_id.as_deref()?;
        if result.error.is_none() && !claimable(&state.db, &row.user_id, Utc::now()).await {
            return None;
        }
        let status = observe(state, &row.user_id, agent, Some(row), None)
            .await
            .ok()
            .flatten()?;
        let failure = result.error.is_some();
        let label = if failure {
            "There aren't enough credits to run this turn."
        } else {
            let label = match status.level? {
                "low" => "Your credits are running low.",
                "exhausted" => "You're out of credits.",
                _ => return None,
            };
            if !claim(&state.db, &row.user_id, Utc::now()).await {
                return None;
            }
            label
        };
        Some(ChannelNotice {
            failure,
            text: line(&state.config.frontend_url, label, status.own_key),
        })
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests;
