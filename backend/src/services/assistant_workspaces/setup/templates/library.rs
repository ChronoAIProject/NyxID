use super::*;
use crate::{
    crypto::aes::RecordContext,
    models::workspace_template::{COLLECTION_NAME, Template},
    services::{guild::record, transaction_service},
};
use zeroize::Zeroizing;

pub(super) const BUILTIN: &str = "engineering";
pub(super) const MAX_TEMPLATES: u64 = 100;

fn format(content: &Value) -> u8 {
    if content["plan"]["agents"]
        .as_array()
        .is_some_and(|roles| roles.iter().any(|r| r.get("skill_refs").is_some()))
    {
        2
    } else {
        1
    }
}

pub(super) fn summary(id: &str, version: i64, content: &Value) -> Result<Value> {
    let plan = &content["plan"];
    let roles = plan["agents"].as_array().ok_or(Error::Unavailable)?;
    Ok(
        json!({"template_id":id,"version":version,"format":format(content),"name":plan["name"],"purpose":content["purpose"],
        "roles":roles.len(),"computers":roles.iter().filter(|r| r["kind"]=="connected").count(),
        "departments":plan["departments"].as_array().ok_or(Error::Unavailable)?.len()}),
    )
}

pub(super) async fn open(state: &AppState, row: &Template) -> Result<Value> {
    let plain = state
        .encryption_keys
        .decrypt_record(
            &row.sealed.bytes,
            &RecordContext::new(
                COLLECTION_NAME,
                &row.id,
                &row.user_id,
                &record::path(&row.phase, &row.generation.to_string()),
            )?,
        )
        .await?;
    let mut payload: Value = serde_json::from_slice(&plain).map_err(|_| Error::Unavailable)?;
    if payload["template_id"] != row.template_id {
        return Err(Error::Unavailable);
    }
    Ok(payload["content"].take())
}

pub(super) async fn seal(
    state: &AppState,
    owner: &str,
    id: &str,
    generation: i64,
    phase: &str,
    content: &Value,
) -> Result<Template> {
    let row_id = Uuid::new_v4().to_string();
    let plain = Zeroizing::new(
        serde_json::to_vec(&json!({"template_id":id,"content":content}))
            .map_err(|_| Error::Invalid)?,
    );
    let bytes = state
        .encryption_keys
        .encrypt_record(
            &plain,
            &RecordContext::new(
                COLLECTION_NAME,
                &row_id,
                owner,
                &record::path(phase, &generation.to_string()),
            )?,
        )
        .await?;
    Ok(Template {
        id: row_id,
        user_id: owner.to_owned(),
        template_id: id.to_owned(),
        generation,
        current: true,
        filled: vec![],
        shares: vec![],
        share_revision: None,
        visibility: "private".into(),
        phase: phase.into(),
        created_at: Utc::now(),
        sealed: bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes,
        },
    })
}

pub(super) fn filter(owner: &str) -> Document {
    doc! {"user_id":owner,"current":true,"phase":"template","visibility":"private"}
}

pub(super) async fn read(
    state: &AppState,
    owner: &str,
    id: &str,
    version: Option<i64>,
) -> Result<Value> {
    let (generation, content, revision, shared) = if id == BUILTIN {
        (1, Content::builtin()?.review(true)?.0, None, false)
    } else {
        let mut query = filter(owner);
        query.insert("template_id", id);
        let row = state
            .db
            .collection::<Template>(COLLECTION_NAME)
            .find_one(query)
            .await?
            .ok_or(Error::Missing)?;
        (
            row.generation,
            open(state, &row).await?,
            row.share_revision,
            !row.shares.is_empty(),
        )
    };
    if version.is_some_and(|v| v != generation) {
        return Err(Error::Changed);
    }
    let mut result = summary(id, generation, &content)?;
    result["content"] = content;
    result["shared"] = json!(shared);
    result["share_revision"] = json!(revision);
    Ok(result)
}

pub(super) async fn list(state: &AppState, owner: &str, after: Option<&str>) -> Result<Value> {
    let mut output = vec![];
    let mut query = filter(owner);
    if let Some(id) = after {
        Uuid::parse_str(id).map_err(|_| Error::Invalid)?;
        query.insert("template_id", doc! {"$gt":id});
    } else {
        output.push(summary(BUILTIN, 1, &Content::builtin()?.review(true)?.0)?);
    }
    let mut rows = state
        .db
        .collection::<Template>(COLLECTION_NAME)
        .find(query)
        .sort(doc! {"template_id":1})
        .limit(21)
        .await?;
    let mut next = None;
    for i in 0..=20 {
        let Some(row) = rows.try_next().await? else {
            break;
        };
        if i == 20 {
            next = output.last().map(|v| v["template_id"].clone());
            break;
        }
        output.push(summary(
            &row.template_id,
            row.generation,
            &open(state, &row).await?,
        )?);
    }
    Ok(json!({"templates":output,"next":next}))
}

// Compare the reviewed version in the same transaction as the owner and session fence.
pub(super) async fn change(
    state: &AppState,
    person: Person,
    id: &str,
    version: i64,
    content: Option<&Value>,
    button: Option<&crate::models::workspace_proposal::Proposal>,
    share_revision: Option<&str>,
) -> Result<Value> {
    if id == BUILTIN || !(0..i64::MAX).contains(&version) {
        return Err(Error::Invalid);
    }
    let actor = Actor::Human(person);
    let owner = actor.owner();
    if content.is_some_and(|c| format(c) == 2) {
        security_readiness_service::require_serving(&state.db, SKILLS_READY).await?;
    }
    let row = match content {
        Some(value) => Some(seal(state, &owner, id, version + 1, "template", value).await?),
        None if version > 0 => None,
        None => return Err(Error::Invalid),
    };
    gate(state, actor).await?;
    let db = &state.db;
    let input = (db, actor, &owner, id, version, &row, button, share_revision);
    let changed = transaction_service::run_db_only(
        db,
        &input,
        |tx, &(db, actor, owner, id, version, row, button, share_revision)| {
            Box::pin(async move {
                store::recheck(tx, db, owner, actor).await?;
                let rows = db.collection::<Template>(COLLECTION_NAME);
                // Count under the owner fence, including on transaction retries.
                if version == 0
                    && rows
                        .count_documents(filter(owner))
                        .limit(MAX_TEMPLATES)
                        .session(&mut *tx)
                        .await?
                        >= MAX_TEMPLATES
                {
                    return Ok(None);
                }
                let mut prior = None;
                if version > 0 {
                    let mut query = filter(owner);
                    query.extend(doc! {"template_id":id,"generation":version});
                    // Drafts keep their own copy. Nothing reads a replaced version.
                    if row.is_some() {
                        query.insert("share_revision", share_revision);
                    }
                    prior = rows.find_one_and_delete(query).session(&mut *tx).await?;
                    if prior.is_none() {
                        return Ok(Some(false));
                    }
                }
                if let Some(button) = button {
                    claim(db, tx, owner, button).await?;
                }
                if let Some(row) = row {
                    let mut saved = row.clone();
                    if let Some(old) = prior {
                        saved.share_revision = old.share_revision;
                        saved.shares = old.shares;
                    }
                    rows.insert_one(saved).session(&mut *tx).await?;
                }
                Ok(Some(true))
            })
        },
    )
    .await?;
    match changed {
        None => return Err(schema::issue("template_id", "template_limit")),
        Some(false) => return Err(Error::Changed),
        Some(true) => {}
    }
    match content {
        Some(value) => summary(id, version + 1, value),
        None => Ok(json!({"deleted":true})),
    }
}

pub(super) async fn claim(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    owner: &str,
    button: &crate::models::workspace_proposal::Proposal,
) -> AppResult<()> {
    use crate::models::workspace_proposal;
    let claimed = db
        .collection::<Document>(workspace_proposal::COLLECTION_NAME)
        .delete_one(
            doc! {"_id":&button.id,"user_id":owner,"digest":&button.digest,
            "approved_at":null, "expires_at":{"$gt":bson::DateTime::now()}},
        )
        .session(&mut *tx)
        .await?;
    if claimed.deleted_count != 1 {
        return Err(AppError::Conflict("Template decision changed".into()));
    }
    Ok(())
}

async fn open_positions(state: &AppState, owner: &str, ws: &str) -> Result<Vec<(i32, Value)>> {
    let Some(row) = state
        .db
        .collection::<Template>(COLLECTION_NAME)
        .find_one(doc! {"user_id":owner,"phase":"vacancies","template_id":ws,"current":true})
        .await?
    else {
        return Ok(vec![]);
    };
    let roles = open(state, &row).await?;
    Ok(roles
        .as_array()
        .ok_or(Error::Unavailable)?
        .iter()
        .enumerate()
        .filter(|(i, _)| !row.filled.contains(&(*i as i32)))
        .map(|(i, role)| (i as i32, role.clone()))
        .collect())
}

pub(in crate::services::assistant_workspaces::setup) async fn vacancies(
    state: &AppState,
    owner: &str,
    ws: &str,
) -> Result<Value> {
    let mut roles = vec![];
    for (_, mut role) in open_positions(state, owner, ws).await? {
        let fields = role.as_object_mut().ok_or(Error::Unavailable)?;
        for field in ["instructions", "skills", "skill_refs"] {
            fields.remove(field);
        }
        roles.push(role);
    }
    Ok(Value::Array(roles))
}

fn fills(role: &Value, agent: &schema::Agent, coordinator: bool) -> bool {
    if role["can_create_specialist"] != true
        || role["coordinator"] != coordinator
        || role["ref"] != agent.reference
        || role["job"] != agent.job
    {
        return false;
    }
    match role["departments"].as_array().map(Vec::as_slice) {
        Some([]) => coordinator && role["needs_computer"] == false,
        Some([d]) => {
            !coordinator
                && d["lead"] == false
                && d["department_id"].is_string()
                && agent.department_id.as_deref() == d["department_id"].as_str()
        }
        _ => false,
    }
}

pub(in crate::services::assistant_workspaces::setup) async fn offer_vacancies(
    state: &AppState,
    owner: &str,
    plan: &mut Plan,
    previous: Option<&Value>,
) -> Result<Vec<String>> {
    let mut offered = Vec::new();
    let Some(ws) = &plan.workspace_id else {
        return Ok(offered);
    };
    let reviewed = |agent: &schema::Agent| {
        previous.is_none_or(|v| {
            v["resolved"]["agents"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["ref"] == agent.reference && row["role_skills"].is_array())
            })
        })
    };
    if let Some(choices) = previous.and_then(|p| p.get("vacancy_overrides")) {
        plan.vacancy_overrides =
            serde_json::from_value(choices.clone()).map_err(|_| Error::Unavailable)?;
    }
    if !visible(&state.db, owner).await {
        return Ok(offered);
    }
    let roles = open_positions(state, owner, ws).await?;
    for agent in &mut plan.agents {
        if agent.kind != schema::Kind::NewSpecialist {
            continue;
        }
        let matched = roles
            .iter()
            .find(|(_, role)| fills(role, agent, agent.reference == plan.coordinator));
        if reviewed(agent) && let Some((_, role)) = matched {
            if let Some(names) = role.get("skills") {
                agent.role_skills.names =
                    serde_json::from_value(names.clone()).map_err(|_| Error::Unavailable)?;
                if let Some(refs) = role.get("skill_refs") {
                    agent.role_skills.refs =
                        serde_json::from_value(refs.clone()).map_err(|_| Error::Unavailable)?;
                }
            }
        }
        let text = matched
            .and_then(|(_, role)| role["instructions"].as_str())
            .filter(|text| !text.is_empty());
        if let Some(choice) = &agent.instructions {
            if Some(choice.as_str()) != text {
                plan.vacancy_overrides.insert(agent.reference.clone());
            }
            continue;
        }
        let Some(text) = text else {
            continue;
        };
        if plan.vacancy_overrides.contains(&agent.reference) {
            agent.instructions = previous
                .and_then(|p| p["plan"]["agents"].as_array())
                .and_then(|rows| rows.iter().find(|a| a["ref"] == agent.reference))
                .and_then(|old| old["instructions"].as_str())
                .map(str::to_owned);
        } else {
            offer_instructions(agent, text);
            offered.push(agent.reference.clone());
        }
    }
    Ok(offered)
}

pub(in crate::services::assistant_workspaces::setup) enum VacancyChange {
    Created(Template),
    Hired(String, Vec<i32>),
}

impl VacancyChange {
    pub(in crate::services::assistant_workspaces::setup) async fn persist(
        &self,
        db: &Database,
        tx: &mut mongodb::ClientSession,
        owner: &str,
    ) -> AppResult<()> {
        let rows = db.collection::<Template>(COLLECTION_NAME);
        match self {
            Self::Created(row) => {
                rows.insert_one(row).session(&mut *tx).await?;
            }
            Self::Hired(ws, indices) => {
                rows.update_one(
                    doc! {"user_id":owner, "phase":"vacancies","template_id":ws, "current":true},
                    doc! {"$addToSet":{"filled":{"$each":indices.clone()}}},
                )
                .session(&mut *tx)
                .await?;
            }
        }
        Ok(())
    }
}

pub(in crate::services::assistant_workspaces::setup) async fn coordinator_vacancy(
    state: &AppState,
    owner: &str,
    plan: &Plan,
) -> Result<Option<VacancyChange>> {
    let Some(ws) = &plan.workspace_id else {
        return Ok(None);
    };
    let Some(agent) = plan.agents.iter().find(|a| a.reference == plan.coordinator) else {
        return Ok(None);
    };
    // Updating an existing vacancy is part of the appointment receipt.
    // The library flag still gates all user-facing template reads and edits.
    for (i, role) in open_positions(state, owner, ws).await? {
        if fills(&role, agent, true) {
            security_readiness_service::require_serving(&state.db, READY).await?;
            return Ok(Some(VacancyChange::Hired(ws.clone(), vec![i])));
        }
    }
    Ok(None)
}

pub(in crate::services::assistant_workspaces::setup) async fn snapshot(
    state: &AppState,
    owner: &str,
    plan: &Plan,
    run: &crate::models::workspace_proposal::Creation,
    payload: &Value,
) -> Result<Option<VacancyChange>> {
    if run.steps.iter().any(|s| s.result.is_none()) {
        return Ok(None);
    }
    if let Some(ws) = &plan.workspace_id {
        if !visible(&state.db, owner).await {
            return Ok(None);
        }
        // Never infer that a different hire with a similar name filled the role.
        // Coordinator vacancies close separately with the appointment receipt.
        let mut indices = vec![];
        for (i, role) in open_positions(state, owner, ws).await? {
            if plan.agents.iter().any(|a| fills(&role, a, false)) {
                indices.push(i);
            }
        }
        return Ok((!indices.is_empty()).then(|| VacancyChange::Hired(ws.clone(), indices)));
    }
    if !plan.agents.iter().any(|a| a.open) {
        return Ok(None);
    }
    let ws = apply::result(run, "workspace", None).ok_or(Error::Changed)?;
    let mut roles = open_roles(plan, &payload["template"], Some(run))?;
    let source = payload["template"]["plan"]["agents"]
        .as_array()
        .ok_or(Error::Changed)?;
    for role in roles.as_array_mut().ok_or(Error::Changed)? {
        if role["can_create_specialist"] != true {
            continue;
        }
        let original = source
            .iter()
            .find(|a| a["ref"] == role["ref"])
            .ok_or(Error::Changed)?;
        if let Some(text) = original["instructions"].as_str().filter(|s| !s.is_empty()) {
            role["instructions"] = json!(text);
        }
        if plan
            .agents
            .iter()
            .any(|a| role["ref"] == a.reference && !a.role_skills.review.is_empty())
        {
            role["skills"] = original["skills"].clone();
            if let Some(refs) = original.get("skill_refs") {
                role["skill_refs"] = refs.clone();
            }
        }
    }
    let row = seal(state, owner, ws, 1, "vacancies", &roles).await?;
    Ok(Some(VacancyChange::Created(row)))
}
