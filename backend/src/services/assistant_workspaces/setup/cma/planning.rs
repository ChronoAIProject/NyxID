//! Inventory uses the owner's ordinary CMA agent API. The proposal worker
//! cannot call the signed-in grant path or assume a share means registration.
use super::super::schema::Kind;
use super::*;
use crate::services::assistant_cma_gateway::CmaAgent;
use chrono::DateTime;

pub(crate) const READY: &str = "assistant:workspace-cma-setup-v1";

pub(in crate::services::assistant_workspaces) async fn gate(
    db: &Database,
    owner: &str,
) -> Result<()> {
    for key in [
        flags::WORKSPACE_CMA_FLAG_KEY,
        flags::ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
    ] {
        if !flags::personal_flag_enabled(db, owner, key).await? {
            return Err(Error::Missing);
        }
    }
    security_readiness_service::require_serving(db, super::READY).await?;
    security_readiness_service::require_serving(db, READY).await?;
    Ok(())
}

async fn inventory_gateway(
    state: &AppState,
    actor: Actor<'_>,
) -> Result<(CatalogCmaGateway, String)> {
    let owner = actor.owner();
    gate(&state.db, &owner).await?;
    let gateway = CatalogCmaGateway::new(state);
    let gateway = match actor {
        Actor::Chat(chat) => {
            if !visible(&state.db, chat).await? {
                return Err(Error::Refused);
            }
            gateway.with_native_authority(chat, acks::effective_access_mode(&state.db, chat).await?)
        }
        Actor::Human(p) => {
            p.check(state).await?;
            gateway
        }
    };
    let target = deployment(&gateway, &owner).await?;
    Ok((gateway, target))
}

fn name(agent: &CmaAgent) -> String {
    let s = links::label(agent.name.as_deref().unwrap_or_default());
    if s.trim().is_empty() {
        agent.id.clone()
    } else {
        s
    }
}

pub(in crate::services::assistant_workspaces) async fn inventory(
    state: &AppState,
    actor: Actor<'_>,
) -> Result<Option<(Vec<Value>, bool)>> {
    let owner = actor.owner();
    let gateway = match inventory_gateway(state, actor).await {
        Ok((g, _)) => g,
        Err(Error::Missing) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut items = Vec::new();
    let mut cursor = None;
    for _ in 0..10 {
        let page = gateway
            .list_agents(&owner, cursor.as_deref())
            .await
            .map_err(|_| Error::Unavailable)?;
        for agent in page.items {
            if agent.owner_id.as_deref() == Some(owner.as_str()) && agent.status != "deleted" {
                items.push(json!({"id":agent.id,"kind":"cma","name":name(&agent),"ready":true}));
            }
        }
        if page.next_cursor.is_none() {
            return Ok(Some((items, false)));
        }
        if page.next_cursor == cursor {
            break;
        }
        cursor = page.next_cursor;
    }
    Ok(Some((items, true)))
}

pub(in crate::services::assistant_workspaces) async fn resolve(
    state: &AppState,
    actor: Actor<'_>,
    id: &str,
    row: &mut Value,
) -> Result<Value> {
    let (gateway, target) = inventory_gateway(state, actor).await?;
    let owner = actor.owner();
    let agent = gateway
        .get_agent(&owner, id)
        .await
        .map_err(|_| Error::Unavailable)?;
    if agent.owner_id.as_deref() != Some(owner.as_str())
        || agent.id != id
        || agent.status == "deleted"
    {
        return Err(Error::Refused);
    }
    let preset = links::preset(&agent).ok_or(Error::Unavailable)?;
    row["name"] = json!(name(&agent));
    row["assigners"] = json!([]);
    row["cma_preset"] = json!(preset);
    row["ready"] = json!(true);
    row["reason"] = Value::Null;
    Ok(json!({"cma_deployment":target}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConfirmLink {
    review: String,
    expires_at: Option<DateTime<Utc>>,
}

// The workspace ID is known only after Create. Resolve every remote ID from
// this approved version, including when an earlier response was lost.
pub(crate) async fn decision(
    state: &AppState,
    auth: &AuthUser,
    id: &str,
    index: usize,
    confirm: Option<ConfirmLink>,
) -> Result<Value> {
    let person = Person::authenticated(auth).map_err(|_| Error::Refused)?;
    let owner = person.user.to_string();
    Actor::Human(person).check(state, true).await?;
    gate(&state.db, &owner).await?;
    security_readiness_service::require_serving(&state.db, CREATE_READY).await?;
    let head = store::current(&state.db, &owner, id).await?;
    let run = head
        .creation
        .as_ref()
        .filter(|r| r.paused && !r.complete && !r.stopped)
        .ok_or(Error::Conflict)?;
    let index_i32 = i32::try_from(index).map_err(|_| Error::Invalid)?;
    if !head.confirmed.contains(&index_i32) {
        return Err(Error::Changed);
    }
    let idx = Some(index_i32);
    let slot = run
        .steps
        .iter()
        .position(|step| {
            step.kind == "cma_permission" && step.index == idx && step.result.is_none()
        })
        .ok_or(Error::Changed)?;
    let ws: WorkspaceId = serde_json::from_value(json!(apply::result(run, "workspace", None)))
        .map_err(|_| Error::Conflict)?;
    let (_, payload) = store::open(state, &head, head.generation).await?;
    let plan: Plan = serde_json::from_value(payload["plan"].clone()).map_err(|_| Error::Changed)?;
    let a = plan
        .agents
        .get(index)
        .filter(|a| a.kind == Kind::Cma)
        .ok_or(Error::Changed)?;
    let agent = a.id.as_deref().ok_or(Error::Changed)?;
    let approved = &payload["resolved"]["agents"][index];
    let target = payload["resolved"]["revisions"][index]["cma_deployment"]
        .as_str()
        .ok_or(Error::Changed)?;
    let work = apply::Work {
        state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run,
    };
    Box::pin(operations::provision::existing(&work)).await?;
    let current = Box::pin(links::preview(state, auth, &ws, agent, false, target)).await?;
    if approved["cma_preset"] != current["preset"] || approved["name"] != current["agent_name"] {
        return Err(Error::Changed);
    }
    let review = canonical_digest(&json!([
        head.digest,
        run.epoch,
        slot,
        current["review"],
        current["workspace_name"]
    ]));
    let active = current["can_use"] == true;
    let valid = active || current["can_give"] == true;
    let Some(choice) = confirm else {
        return Ok(
            json!({"review":review,"version":head.generation,"digest":head.digest,"workspace":ws,"agent":agent,
            "agent_name":current["agent_name"],"workspace_name":current["workspace_name"],"preset":current["preset"],
            "active_until":if active{current["grant"]["expires_at"].clone()}else{Value::Null},
            "can_confirm":valid,"connects":current["connects"],"closed":current["share"]["state"]=="closed",
            "stopping":current["grant"]["end"]["phase"]=="stopping","now":Utc::now()}),
        );
    };
    if !valid || choice.review != review || choice.expires_at.is_some() == active {
        return Err(Error::Changed);
    }
    let mut fence = apply::identity(&head);
    fence.extend(
        doc! {"creation.epoch":run.epoch,"creation.paused":true,"creation.stopped":false,
        format!("creation.steps.{slot}.result"):null},
    );
    let rows = state.db.collection::<Proposal>(COLLECTION_NAME);
    if rows.find_one(fence.clone()).await?.is_none() {
        return Err(Error::Changed);
    }
    let result = if let Some(expires_at) = choice.expires_at {
        let action = if current["grant"].is_null() {
            "link"
        } else {
            "renew"
        };
        let request = serde_json::from_value(
            json!({"workspace":ws,"agent":agent,"action":action,"review":current["review"],
            "preset":approved["cma_preset"],"expires_at":expires_at}),
        )
        .map_err(|_| Error::Invalid)?;
        Box::pin(links::change_from(
            state,
            links::Caller::Browser(auth),
            request,
            Some(id),
        ))
        .await?
    } else {
        // An older permission can still be waiting for its runtime.
        Box::pin(links::change(
            state,
            auth,
            links::Decision::Connect { workspace: ws },
        ))
        .await?;
        current
    };
    if result["share"]["state"] != "active"
        || result["grant"]["state"] != "active"
        || result["grant"]["access"] != "owner"
    {
        return Err(Error::Changed);
    }
    let share = result["share"]["share_id"]
        .as_str()
        .ok_or(Error::Unavailable)?;
    person.check(state).await?;
    if record(&state.db, person, &fence, share, slot).await? {
        apply::kick(state, id);
    }
    Ok(json!({"linked":true,"until":result["grant"]["expires_at"]}))
}

pub(super) async fn record(
    db: &Database,
    person: Person,
    fence: &Document,
    share: &str,
    slot: usize,
) -> Result<bool> {
    let owner = person.user.to_string();
    let inputs = (db, person, &owner, fence, share, slot);
    // Only the last decision wakes creation. Re-read under the same fence so
    // two confirmations cannot lose one another or restart a stopped job.
    let wake = transaction_service::run_db_only(
        db,
        &inputs,
        |tx, &(db, person, owner, fence, share, slot)| {
            Box::pin(async move {
                store::recheck(tx, db, owner, Actor::Human(person)).await?;
                let rows = db.collection::<Proposal>(COLLECTION_NAME);
                let mut run = rows
                    .find_one(fence.clone())
                    .session(&mut *tx)
                    .await?
                    .and_then(|p| p.creation)
                    .ok_or(AppError::AssistantTurnRequired)?;
                let step = run
                    .steps
                    .get_mut(slot)
                    .filter(|s| s.kind == "cma_permission" && s.result.is_none())
                    .ok_or(AppError::AssistantTurnRequired)?;
                step.result = Some(share.to_owned());
                let last = !run
                    .steps
                    .iter()
                    .any(|s| s.kind == "cma_permission" && s.result.is_none());
                if last {
                    apply::wake(&mut run, person);
                }
                let creation = bson::to_bson(&run).map_err(|_| AppError::AssistantTurnRequired)?;
                let saved = rows
                    .update_one(fence.clone(), doc! {"$set":{"creation":creation}})
                    .session(&mut *tx)
                    .await?;
                if saved.modified_count != 1 {
                    return Err(AppError::AssistantTurnRequired);
                }
                Ok(last)
            })
        },
    )
    .await?;
    Ok(wake)
}
