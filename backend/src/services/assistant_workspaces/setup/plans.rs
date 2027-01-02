//! A connected app can submit a sealed draft with canonical operation IDs.
//! Only a private card can review the team or authorize an effect.
use super::{schema::Kind, *};
use crate::{
    models::{
        assistant_agent::AssistantAgent,
        assistant_message, oauth_client,
        workspace_proposal::{COLLECTION_NAME, Creation, Proposal},
    },
    mw::auth::{AuthMethod, AuthUser, PROXY_SCOPE},
    services::{
        assistant_continuation::canonical_digest, assistant_team_service as team,
        assistant_team_tools::matches_spec, erasure_admission, transaction_service,
    },
};
use mongodb::ClientSession;
use serde::Deserialize;
use serde_json::value::RawValue;

mod receipt;
pub(super) use receipt::{decided, finished, room_for};

pub(crate) const READY: &str = "assistant:workspace-plans-v1";
pub(crate) const AGENT_NAMES_READY: &str = "assistant:workspace-plan-agent-names-v1";
pub(crate) const INSTRUCTIONS_READY: &str = "assistant:workspace-role-instructions-v1";
pub(crate) const COORDINATOR_READY: &str = "assistant:workspace-plan-coordinator-v1";
pub(crate) const ANY_COORDINATOR_READY: &str = "assistant:workspace-plan-any-coordinator-v1";
pub(crate) const HIRE_READY: &str = "assistant:workspace-plan-hire-v1";
pub(crate) const HIRE_ACCESS_READY: &str = "assistant:workspace-plan-hire-access-v1";

pub(in crate::services::assistant_workspaces) async fn hire_ready(
    state: &AppState,
    owner: &str,
) -> Result<()> {
    hire_ready_with(state, owner, Vec::new()).await
}

pub(super) async fn hire_ready_with(
    state: &AppState,
    owner: &str,
    mut required: Vec<&'static str>,
) -> Result<()> {
    required.push(HIRE_READY);
    security_readiness_service::require_serving_all(&state.db, &required).await?;
    if !flags::personal_flag_enabled(&state.db, owner, flags::ASSISTANT_GUILD_FLAG_KEY).await? {
        return Err(Error::Missing);
    }
    if !crate::services::guild::registration::assignment_ready(&state.db).await? {
        return Err(Error::Unavailable);
    }
    Ok(())
}

struct Caller {
    owner: String,
    client: String,
    name: String,
}

// AuthUser has already checked the token, registration and live consent.
// Do not promote app credentials to a workspace Person.
async fn caller(state: &AppState, auth: &AuthUser) -> Result<Caller> {
    if !matches!(auth.auth_method, AuthMethod::AccessToken)
        || auth.acting_client_id.is_some()
        || auth.api_key_id.is_some()
        || !auth.has_scope(PROXY_SCOPE)
    {
        return Err(Error::Refused);
    }
    let owner = auth.user_id.to_string();
    active(state, &owner, None).await?;
    let mut name = app_name(&state.db, auth.oauth_client_id.as_deref()).await?;
    if name.is_empty() {
        name = "A connected app".into();
    }
    Ok(Caller {
        owner,
        name,
        client: canonical_digest(&json!(auth.oauth_client_id)),
    })
}

pub(super) async fn active(state: &AppState, owner: &str, extra: Option<&str>) -> Result<()> {
    let db = &state.db;
    let features = flags::personal_feature_snapshot(db, owner).await?.enabled;
    if state.workspaces.is_none()
        || !features_enabled(&features)
        || extra.is_some_and(|key| !features.iter().any(|f| f == key))
        || !features
            .iter()
            .any(|f| f == flags::ASSISTANT_GUILD_FLAG_KEY)
    {
        return Err(Error::Missing);
    }
    if !db
        .collection::<user::User>(user::COLLECTION_NAME)
        .find_one(doc! {"_id":owner,"is_active":true,"platform_personal_deleting":{"$ne":true}})
        .await?
        .is_some_and(|u| u.user_type.is_person())
    {
        return Err(Error::Refused);
    }
    Ok(())
}

pub(super) fn display_name(client: &Document) -> &str {
    client
        .get_str("client_name")
        .ok()
        .filter(|s| !s.is_empty() && schema::visible_name(s, 100))
        .unwrap_or_default()
}

pub(super) async fn app_name(db: &Database, client: Option<&str>) -> Result<String> {
    Ok(if let Some(id) = client {
        let client = db
            .collection::<Document>(oauth_client::COLLECTION_NAME)
            .find_one(doc! {"_id":id,"is_active":true})
            .projection(doc! {"client_name":1})
            .await?
            .ok_or(Error::Refused)?;
        display_name(&client).to_owned()
    } else {
        "NyxID".to_owned()
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    plan: Plan,
    #[serde(default)]
    return_to: Option<String>,
    #[serde(default, deserialize_with = "schema::optional_starts")]
    daily_starts: Option<u32>,
}

fn parse(raw: &RawValue, value: &Value) -> Result<Submission> {
    let hire = value["plan"].get("workspace_id").is_some();
    let mut spec = schema::plan_spec("draft_workspace", hire);
    if hire {
        // App credentials can propose department hires only. Coordinator
        // replacement is confined to the person's private NyxBot review.
        let fields = &mut spec["properties"]["plan"]["properties"];
        fields.as_object_mut().unwrap().remove("coordinator");
        let item = &mut fields["agents"]["items"];
        item["properties"].as_object_mut().unwrap().remove("id");
        item["properties"]["kind"]["enum"] = json!(["new_specialist"]);
        item["required"] = json!(["ref", "kind", "name", "job", "department_id"]);
        spec["properties"]["return_to"] = json!({"type":"string","minLength":1,"maxLength":2048});
    }
    let invalid = || {
        let (path, reason) = schema::shape_error(value, &spec);
        schema::issue(path, reason)
    };
    let submission: Submission = serde_json::from_str(raw.get()).map_err(|_| invalid())?;
    if !matches_spec(value, &spec) {
        return Err(invalid());
    }
    Ok(submission)
}

pub(crate) fn diagnostic(path: &str, reason: &str) -> Value {
    let mut problem = schema::diagnostic("draft_workspace", path, reason);
    problem.as_object_mut().unwrap().remove("error");
    if reason == "unknown_agent" {
        problem["fix"] = json!(
            "Use the ID of a connected agent key owned by this person, or omit id for their NyxBot."
        );
    }
    if path == "idempotency_key" {
        problem["fix"] = json!("Send one Idempotency-Key header with a nonempty visible value.");
    }
    json!({"error":"invalid","problems":[problem]})
}

pub(crate) async fn get(state: &AppState, auth: &AuthUser, id: &str) -> Result<Value> {
    let app = caller(state, auth).await?;
    let filter =
        doc! {"user_id":&app.owner,"plan_client":&app.client,"proposal_id":format!("receipt-{id}")};
    let row = state
        .db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(filter)
        .await?
        .ok_or(Error::Missing)?;
    receipt::response(state, row, None).await
}

// Use the registration exactly as stored. OAuth loopback port substitutions
// do not apply to this optional navigation link.
pub(super) async fn registered(db: &Database, client: &str, uri: &str) -> Result<()> {
    if crate::services::oauth_service::validate_redirect_uri_scheme(uri).is_err()
        || db
            .collection::<Document>(oauth_client::COLLECTION_NAME)
            .find_one(doc! {"_id":client,"is_active":true,"redirect_uris":uri})
            .projection(doc! {"_id":1})
            .await?
            .is_none()
    {
        return Err(schema::issue("return_to", "invalid_selection"));
    }
    Ok(())
}

pub(super) async fn return_link(state: &AppState, payload: &Value) -> Result<Value> {
    let link = &payload["return_link"];
    let client = link["client"].as_str().ok_or(Error::Missing)?;
    let uri = link["uri"].as_str().ok_or(Error::Missing)?;
    registered(&state.db, client, uri).await?;
    Ok(json!({"return_to":uri}))
}

pub(super) fn valid_key(key: Option<&str>) -> Result<&str> {
    key.filter(|s| !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| schema::issue("idempotency_key", "missing_or_invalid"))
}

pub(crate) async fn post(
    state: &AppState,
    auth: &AuthUser,
    key: Option<&str>,
    raw: Option<&RawValue>,
) -> Result<Value> {
    let app = caller(state, auth).await?;
    let key = valid_key(key)?;
    let lookup = doc! {"user_id":&app.owner,"plan_client":&app.client,"plan_key":canonical_digest(&json!(key))};
    let db = &state.db;
    // A replay survives revocation of a key, expiration of the review, and
    // changes in inventory. It never opens another chat or retries a job.
    let existing = db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(lookup.clone())
        .await?;
    let Some(raw) = raw else {
        return Err(if existing.is_some() {
            Error::Conflict
        } else {
            schema::issue("plan", "invalid_value")
        });
    };
    let value: Value = serde_json::from_str(raw.get()).map_err(|_| Error::Invalid)?;
    let body = canonical_digest(&value);
    if let Some(row) = existing {
        if serde_json::from_str::<Submission>(raw.get()).is_err() {
            return Err(Error::Conflict);
        }
        return receipt::response(state, row, Some(&body)).await;
    }
    let Submission {
        mut plan,
        daily_starts,
        return_to,
    } = parse(raw, &value)?;
    security_readiness_service::require_serving(db, READY).await?;
    security_readiness_service::require_serving(db, CREATE_READY).await?;
    let title = if let Some(ws) = &plan.workspace_id {
        hire_ready(state, &app.owner).await?;
        let title =
            super::super::operations::provision::hire::destination(state, &app.owner, ws).await?;
        plan.default_hire();
        title
    } else {
        plan.name.clone()
    };
    let link = if let Some(uri) = return_to {
        let client = auth.oauth_client_id.as_deref().ok_or(Error::Refused)?;
        registered(db, client, &uri).await?;
        Some(json!({"client":client,"uri":uri}))
    } else {
        None
    };
    let bot = team::ensure_nyxbot(db, &app.owner).await?;
    plan.default_nyxbot(&bot.id);
    let keys = inventory::connected(db, &app.owner).await?;
    for (i, a) in plan.agents.iter().enumerate() {
        a.validate_instructions(i)?;
        // An app shares the person's own NyxBot as it is. Its model and skills
        // also apply outside this workspace, so an app cannot change them.
        if a.kind == Kind::Nyxbot {
            for (field, set) in own_settings(a) {
                if set {
                    return Err(schema::issue(
                        format!("agents[{i}].{field}"),
                        "unsupported_settings",
                    ));
                }
            }
        }
        match a.kind {
            Kind::Nyxbot if a.id.as_deref() != Some(bot.id.as_str()) => {
                return Err(schema::issue(format!("agents[{i}].id"), "unknown_agent"));
            }
            Kind::Connected
                if !a
                    .id
                    .as_ref()
                    .and_then(|id| keys.get(id))
                    .is_some_and(inventory::PersonalKey::agent_key) =>
            {
                return Err(schema::issue(format!("agents[{i}].id"), "unknown_agent"));
            }
            Kind::Connected
                if a.access == Some(crate::models::guild_share::Assignment::Department) =>
            {
                return Err(schema::issue(
                    format!("agents[{i}].access"),
                    "computer_access",
                ));
            }
            _ => {}
        }
    }
    plan.validate(false)?;
    templates::plan_ready(state, &plan).await?;
    if team::looks_secret(&json!(plan).to_string()) {
        return Err(schema::issue("plan", "invalid_value"));
    }
    // Do not disclose private service presence, names or routes to a submitting
    // app. Only the owner can see the full selection on the review.
    Box::pin(inventory::normalize_submission(
        state, &app.owner, &mut plan,
    ))
    .await
    .map_err(|e| match e {
        Error::Plan {
            path,
            reason: "unknown_service",
            ..
        } => schema::issue(format!("{path}.endpoint_ids[0]"), "invalid_selection"),
        e @ Error::Plan {
            reason: "unsupported_settings",
            ..
        } => e,
        Error::Plan { path, .. } => schema::issue(path, "invalid_selection"),
        other => other,
    })?;
    let conversation = format!("nyxa-{}", Uuid::new_v4().simple());
    let mut draft = store::initial_for(&app.owner, &conversation, &Uuid::new_v4().to_string())?;
    draft.proposal_id = format!("incoming-{}", draft.id);
    draft.phase = "proposal".into();
    draft.generation = 1;
    draft.app_plan = Some(Uuid::new_v4().to_string());
    let mut payload = json!({"plan":plan,"prepared_by":app.name,"daily_starts":daily_starts,"receipt":draft.app_plan});
    if let Some(link) = link {
        payload["return_link"] = link;
    }
    store::bind_intent(&mut draft, &payload);
    store::seal(state, &mut draft, &payload).await?;
    let receipt = receipt::new(state, &draft, &plan, &lookup, &body).await?;
    let input = (state, &lookup, &receipt, &draft, &bot, &title, &app.name);
    let row = transaction_service::run_db_only(
        db,
        &input,
        |tx, &(state, lookup, receipt, draft, bot, title, name)| {
            Box::pin(async move {
                let db = &state.db;
                let owner = &draft.user_id;
                // The owner fence serializes both limits and replay across replicas.
                erasure_admission::fence_in_session(db, owner, tx).await?;
                let rows = db.collection::<Document>(COLLECTION_NAME);
                if let Some(saved) = rows.find_one(lookup.clone()).session(&mut *tx).await? {
                    return Ok(Some(saved));
                }
                if !receipt::room(db, tx, lookup).await? {
                    return Ok(None);
                }
                Box::pin(chat(state, tx, draft, bot, title, name)).await?;
                rows.insert_one(receipt).session(&mut *tx).await?;
                db.collection::<Proposal>(COLLECTION_NAME)
                    .insert_one(draft)
                    .session(&mut *tx)
                    .await?;
                store::audit_plan(tx, db, None, draft, "workspace_plan_received").await?;
                Ok(Some(receipt.clone()))
            })
        },
    )
    .await?
    .ok_or(Error::Busy)?;
    receipt::response(state, row, Some(&body)).await
}

pub(super) async fn chat(
    state: &AppState,
    tx: &mut ClientSession,
    draft: &Proposal,
    bot: &AssistantAgent,
    title: &str,
    name: &str,
) -> AppResult<()> {
    Box::pin(team::create_plan_thread(
        &state.db,
        &state.encryption_keys,
        bot,
        &draft.conversation_id,
        title,
        tx,
    ))
    .await?;
    let event = doc! {
        "_id":Uuid::new_v4().to_string(),"user_id":&draft.user_id,"conversation_id":&draft.conversation_id,
        "turn_id":&draft.turn_id,"seq":1_i64,"role":"event","status":"completed","origin":"event",
        "text":if draft.phase == cma::create::PHASE { "Follow agent setup in the workspace.".into() } else { format!("{name} prepared this team.") },"created_at":bson::DateTime::now(),
        "activities":[],"attachments":[],"activity_total":0_i64
    };
    state
        .db
        .collection::<Document>(assistant_message::COLLECTION_NAME)
        .insert_one(event)
        .session(tx)
        .await?;
    Ok(())
}

pub(super) async fn resolve(
    state: &AppState,
    actor: Actor<'_>,
    plan: &Plan,
    previous: Option<&Value>,
) -> Result<Value> {
    let source = match previous {
        Some(review) => inventory::Resolution::Draft(Some(review)),
        None => inventory::Resolution::App,
    };
    let live = Box::pin(inventory::resolve(state, actor, plan, source)).await?;
    for (i, agent) in plan.agents.iter().enumerate() {
        if agent.kind == Kind::Connected && live["revisions"][i]["agent_key"] != true {
            return Err(schema::issue(format!("agents[{i}].id"), "unknown_agent"));
        }
    }
    Ok(live)
}

// Only a signed-in read converts the sealed intent into an immutable review.
pub(super) async fn review(state: &AppState, person: Person, mut filter: Document) -> Result<()> {
    let actor = Actor::Human(person);
    filter.extend(
        doc! {"user_id":actor.owner(),"phase":"proposal","app_plan":{"$exists":true},
        "expires_at":{"$gt":bson::DateTime::now()},"generation":1_i64},
    );
    let Some(mut draft) = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(filter)
        .await?
    else {
        return Ok(());
    };
    let request = store::open_intent(state, &draft).await?;
    if request["receipt"] != json!(draft.app_plan) {
        return Err(Error::Changed);
    }
    let mut plan: Plan =
        serde_json::from_value(request["plan"].clone()).map_err(|_| Error::Unavailable)?;
    templates::offer_vacancies(state, &draft.user_id, &mut plan, None).await?;
    plan.validate(false)?;
    let selected = Box::pin(resolve(state, actor, &plan, None)).await;
    let resolved = match selected {
        Ok(resolved) => resolved,
        Err(e @ (Error::Invalid | Error::Plan { .. } | Error::Missing | Error::Conflict)) => {
            // A selection may have disappeared between submission and opening.
            // Record no inventory detail. A successful review replaces this
            // pending row, even if another tab was already resolving it.
            let marked = state
                .db
                .collection::<Document>(COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&draft.id,"user_id":&draft.user_id,
                    "phase":"proposal","app_plan":&draft.app_plan,"digest":&draft.digest},
                    doc! {"$set":{"review_unavailable":true}},
                )
                .await?;
            if marked.matched_count == 0 {
                return store::current(&state.db, &draft.user_id, &draft.id)
                    .await
                    .map(|_| ());
            }
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    let daily =
        serde_json::from_value(request["daily_starts"].clone()).map_err(|_| Error::Unavailable)?;
    let mut payload = revision(&plan, resolved, None, actor, true, daily)?;
    if let Some(link) = request.get("return_link") {
        payload["return_link"] = link.clone();
    }
    payload["prepared_by"] = request["prepared_by"].clone();
    payload["receipt"] = request["receipt"].clone();
    draft.proposal_id = draft.id.clone();
    draft.phase = "head".into();
    draft.generation = 0;
    draft.sealed = None;
    if let Err(error) = store::save(state, actor, &draft, Write::Revision(&payload)).await {
        // Another tab may have created the review first.
        store::current(&state.db, &draft.user_id, &draft.id)
            .await
            .map_err(|_| error)?;
    }
    Ok(())
}

fn own_settings(agent: &schema::Agent) -> [(&'static str, bool); 3] {
    [
        ("model", agent.model.is_some()),
        ("mode", agent.mode.is_some()),
        ("skill_ids", !agent.skill_ids.is_empty()),
    ]
}

pub(super) fn one_click(head: &Proposal, plan: &Plan, agents: &[Value]) -> bool {
    if plan.has_instructions() {
        return false;
    }
    if plan.workspace_id.is_some() {
        return !agents.is_empty()
            && agents.len() == plan.agents.len()
            && (!plan.appoints() || head.app_plan.is_none())
            && plan.agents.iter().zip(agents).all(|(a, row)| {
                row["ready"] == true
                    && a.matches_hire_access(row)
                    && (a.kind == Kind::NewSpecialist
                        || (matches!(a.kind, Kind::Specialist | Kind::WorkspaceAgent)
                            && a.reference == plan.coordinator))
            });
    }
    head.app_plan.is_some()
        && plan.agents.len() == agents.len()
        && plan.agents.iter().all(|a| {
            matches!(a.kind, Kind::Nyxbot | Kind::Connected)
                && a.id.is_some()
                && own_settings(a).iter().all(|(_, set)| !set)
        })
        && agents.iter().all(|a| a["ready"] == true)
}
