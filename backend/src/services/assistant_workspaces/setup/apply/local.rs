use super::*;
use crate::{
    models::{
        agent_operation_scope::OperationSelection,
        assistant_agent::{AgentGrants, AssistantAgent, COLLECTION_NAME as AGENTS},
        assistant_settings::AccessMode,
        catalog_skill_revision::SkillReference,
        guild_share,
    },
    services::{
        agent_operation_scope_service as scopes, agent_skill_service as skills,
        assistant_model_policy, assistant_team_service as team, guild::registration,
        machine_service,
    },
};
use guild_client::contract::ids::{AgentId, WorkspaceId};

#[derive(Clone)]
pub(crate) struct Specialist {
    pub id: String,
    ticket: Ticket,
    mode: AccessMode,
    pins: Vec<SkillReference>,
    operations: Vec<(String, OperationSelection)>,
    machines: Vec<Value>,
}

impl Specialist {
    fn from_review(w: &Work<'_>, ticket: &Ticket, i: usize) -> Result<Self> {
        let a = &w.plan.agents[i];
        let rev = &w.payload["resolved"]["revisions"][i];
        let row = &w.payload["resolved"]["agents"][i];
        let mut operations = Vec::new();
        for add in &a.services {
            if let Some(ids) = &add.endpoint_ids {
                let digest = rev["contracts"][&add.id].as_str().ok_or(Error::Changed)?;
                let mut selection = if let Some(mounted) = rev["mounted"].get(&add.id) {
                    serde_json::from_value(mounted["selection"].clone())
                        .map_err(|_| Error::Changed)?
                } else {
                    // Stored IDs, including reviews from before mounted selections.
                    OperationSelection {
                        expected_revision: 0,
                        all_operations: false,
                        endpoint_ids: ids.clone(),
                        rules: vec![],
                        contract_digest: None,
                        inputs: Default::default(),
                    }
                };
                selection.contract_digest = Some(digest.into());
                operations.push((add.id.clone(), selection));
            }
        }
        Ok(Self {
            id: a
                .id
                .clone()
                .unwrap_or_else(|| w.run.steps[ticket.slot].key.clone()),
            ticket: ticket.clone(),
            mode: serde_json::from_value(row["mode"].clone()).map_err(|_| Error::Changed)?,
            pins: serde_json::from_value(rev["pins"].clone()).map_err(|_| Error::Changed)?,
            operations,
            machines: row["added"]["machines"]
                .as_array()
                .cloned()
                .ok_or(Error::Changed)?,
        })
    }

    fn check_machines(&self, agent: &AssistantAgent) -> AppResult<()> {
        for row in &self.machines {
            let id = row["id"].as_str().ok_or_else(invalid)?;
            let access = agent
                .machine_access
                .as_ref()
                .and_then(|p| p.assignments.get(id))
                .ok_or_else(invalid)?;
            if !agent.machine_node_ids.iter().any(|v| v == id)
                || json!(access.capabilities) != row["capabilities"]
                || access.mode != row["mode"]
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    /// Called inside the ordinary creation transaction, before the home
    /// thread key is derived. Never publish a temporary unscoped credential.
    pub(crate) async fn configure(
        &self,
        db: &Database,
        agent: &mut AssistantAgent,
        tx: &mut ClientSession,
    ) -> AppResult<()> {
        if agent.id != self.id || agent.user_id != self.ticket.person.user.to_string() {
            return Err(invalid());
        }
        self.check_machines(agent)?;
        agent.access_mode_override = Some(self.mode);
        if !self.pins.is_empty() {
            skills::validate(&skills::Selection {
                expected_revision: 0,
                skills: self.pins.clone(),
            })?;
            agent.skills.clone_from(&self.pins);
            agent.skills_revision = 1;
        }
        for (id, selection) in &self.operations {
            Box::pin(scopes::initial_selection(db, agent, id, selection, tx)).await?;
        }
        Ok(())
    }

    pub(crate) async fn commit(&self, db: &Database, tx: &mut ClientSession) -> AppResult<()> {
        self.ticket.commit(db, tx, &self.id).await
    }
}

async fn configure(w: &Work<'_>, ticket: &Ticket, i: usize) -> Result<()> {
    let state = w.state;
    let db = &state.db;
    let owner = &w.head.user_id;
    let a = &w.plan.agents[i];
    let row = &w.payload["resolved"]["agents"][i];
    let approved = Specialist::from_review(w, ticket, i)?;
    let ids: Vec<_> = a.services.iter().map(|s| s.id.clone()).collect();
    let mut targets = Box::pin(team::resolve_targets(
        db,
        &state.node_ws_manager,
        owner,
        owner,
        &ids,
    ))
    .await?;
    if ids
        .iter()
        .any(|id| !targets.service_ids.contains(id) && !targets.platform_service_ids.contains(id))
        || targets.platform_service_ids.iter().any(|id| {
            !w.payload["resolved"]["revisions"][i]["platform"]
                .as_array()
                .is_some_and(|platform| platform.contains(&json!(id)))
        })
    {
        return Err(Error::Changed);
    }
    for s in row["added"]["services"].as_array().into_iter().flatten() {
        if let Some(model) = s["model"].as_str() {
            targets.add_model(model, s["id"].as_str().ok_or(Error::Changed)?.into());
        }
    }
    let machines = (!a.machine_ids.is_empty()).then(|| a.machine_ids.clone());
    if a.kind == Kind::NewSpecialist {
        let request = team::CreateRequest {
            name: row["handle"].as_str().ok_or(Error::Changed)?.into(),
            description: a.job.clone(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets,
            machines,
            logins: None,
            account_read: false,
            specialty: None,
            created_by: "user",
        };
        Box::pin(team::create_workspace_specialist(
            state,
            owner,
            request,
            row["model"].as_str().ok_or(Error::Changed)?,
            &approved,
        ))
        .await?;
        return Ok(());
    }
    let grants = AgentGrants {
        service_ids: targets.service_ids,
        platform_service_ids: targets.platform_service_ids,
        account_read: false,
    };
    let change = if machines.is_some()
        || !grants.service_ids.is_empty()
        || !grants.platform_service_ids.is_empty()
    {
        Some(
            Box::pin(machine_service::resolve_grant_change(
                db,
                owner,
                machines,
                None,
                team::GrantChange::Add(grants),
                team::MachineGrantMode::Add,
            ))
            .await?,
        )
    } else {
        None
    };
    transaction_service::run_db_only(
        db,
        &(db, owner, a, approved, change),
        |tx, (db, owner, a, step, change)| {
            Box::pin(async move {
                let agents = db.collection::<AssistantAgent>(AGENTS);
                let filter = doc! {"_id":&step.id,"user_id":*owner,"destroyed_at":null};
                let mut agent = agents
                    .find_one(filter.clone())
                    .session(&mut *tx)
                    .await?
                    .ok_or_else(invalid)?;
                step.ticket.check_agent(&agent)?;
                if agent.is_nyxbot() != (a.kind == Kind::Nyxbot) {
                    return Err(invalid());
                }
                if let Some(change) = change {
                    agent = Box::pin(team::apply_grants_in_session(
                        db, owner, &step.id, change, tx,
                    ))
                    .await?;
                    step.check_machines(&agent)?;
                    for (service, input) in &step.operations {
                        let mut edit = input.clone();
                        edit.expected_revision = agent
                            .operation_scope_revisions
                            .get(service)
                            .copied()
                            .unwrap_or_default();
                        agent = Box::pin(scopes::apply_in_session(
                            db, owner, &agent.id, service, &edit, true, tx,
                        ))
                        .await?;
                    }
                }
                if !step.pins.is_empty() {
                    let mut selection = skills::Selection {
                        expected_revision: agent.skills_revision,
                        skills: agent.skills.clone(),
                    };
                    selection.skills.extend(step.pins.iter().cloned());
                    skills::apply_verified_in_session(
                        db,
                        &agent,
                        &selection,
                        &agent.skill_metadata,
                        tx,
                    )
                    .await?;
                }
                let mut set = doc! {};
                if let Some(mode) = a.mode {
                    set.insert(
                        "access_mode_override",
                        bson::to_bson(&mode).map_err(|_| invalid())?,
                    );
                }
                if let Some(model) = &a.model {
                    let policy = team::validate_agent_model(db, owner, &agent, model).await?;
                    set.insert("model", assistant_model_policy::legacy_default(model));
                    set.insert("model_choice", policy.then_some(model.as_str()));
                    set.insert("reasoning_effort", bson::Bson::Null);
                }
                if !set.is_empty() {
                    set.insert("updated_at", bson::DateTime::now());
                    if agents
                        .update_one(filter, doc! {"$set":set})
                        .session(&mut *tx)
                        .await?
                        .matched_count
                        != 1
                    {
                        return Err(invalid());
                    }
                }
                step.commit(db, tx).await
            })
        },
    )
    .await?;
    Ok(())
}

pub(super) async fn execute(w: &Work<'_>, ticket: &mut Ticket, s: &Step) -> Result<Option<String>> {
    let i = s.index.ok_or(Error::Changed)? as usize;
    if s.kind == "agent" {
        let reviewed = &w.payload["resolved"]["agents"][i];
        if reviewed["organization"].is_object() {
            // The next step publishes this exact pre-existing agent through
            // registration, where membership and the reviewed version are fenced.
            return Ok(Some(
                reviewed["id"].as_str().ok_or(Error::Changed)?.to_owned(),
            ));
        }
        Box::pin(configure(w, ticket, i)).await?;
        return Ok(None);
    }
    let id = result(w.run, "agent", s.index).ok_or(Error::Changed)?;
    let ws = result(w.run, "workspace", None).ok_or(Error::Changed)?;
    if s.kind == "consent" {
        let previous = &w.payload["resolved"]["revisions"][i];
        let clear = w.payload["resolved"]["agents"][i]["clear_instructions"] == true;
        if let Some(text) = w.plan.agents[i]
            .instructions
            .as_deref()
            .or(clear.then_some(""))
        {
            let generation = previous["share"].as_i64().unwrap_or(0) + 1;
            let revision =
                templates::role::prepare(w.state, &w.head.user_id, id, ws, generation, text)
                    .await?;
            let versions = if text.is_empty() {
                vec![]
            } else {
                store::link_role(
                    w.state,
                    w.head,
                    &w.plan.agents[i].reference,
                    text,
                    &revision.id,
                )
                .await?
            };
            ticket.role = Some(Box::new(RoleConsent { revision, versions }));
        }
        Box::pin(registration::share_for_setup(
            w.state,
            id,
            WorkspaceId::try_from(ws.to_string()).map_err(|_| Error::Changed)?,
            ticket,
            previous,
            // An older approved plan did not review a public description.
            &w.payload["resolved"]["agents"][i],
            w.plan.agents[i].access,
        ))
        .await?;
        return Ok(None);
    }
    let principal = w.payload["resolved"]["agents"][i]["organization"]["id"]
        .as_str()
        .unwrap_or(&w.head.user_id);
    let share = w
        .state
        .db
        .collection::<guild_share::Share>(guild_share::COLLECTION_NAME)
        .find_one(doc! {"agent_id":id,"workspace_id":ws,"user_id":principal,"desired":true})
        .await?
        .ok_or(Error::Changed)?;
    if Some(share.generation.to_string().as_str()) != result(w.run, "consent", s.index) {
        return Err(Error::Changed);
    }
    if matches!(
        share.status,
        guild_share::Status::Pending | guild_share::Status::Retrying
    ) {
        return Err(Error::Busy);
    }
    if share.status != guild_share::Status::Active
        || share.observed_generation != Some(share.generation)
    {
        return Err(Error::Conflict);
    }
    let id =
        AgentId::try_from(share.remote_id.ok_or(Error::Changed)?).map_err(|_| Error::Changed)?;
    Ok(Some(id.to_string()))
}
