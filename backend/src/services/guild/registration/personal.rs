//! Carry only surviving personal authority through a save of the same binding.
use super::super::{requester::goals, routing::digest, worker::authorization};
use super::*;
use crate::models::{
    assistant_acknowledgement as ack, assistant_conversation, guild_answer, guild_link, guild_run,
};
use bson::Document;
use guild_client::contract::{
    common::{ExternalIdQuery, Party},
    ids::AgentId,
    org::Lifecycle,
    runtime::{AgentQuery, AgentState},
};
use std::collections::HashSet;

pub(super) struct Audience {
    members: Vec<String>,
    actors: Vec<String>,
    previous: Vec<String>,
}

// Read the roster outside the write transaction, and only on a reduction.
// An agent acts for its member owner. A workspace agent needs workspace access.
pub(super) async fn narrower(
    state: &AppState,
    row: &Share,
    access: Assignment,
) -> AppResult<Option<Audience>> {
    if !matches!(
        (row.access, access),
        (
            Assignment::Workspace,
            Assignment::Department | Assignment::Owner
        ) | (Assignment::Department, Assignment::Owner)
    ) {
        return Ok(None);
    }
    let Some(remote) = row.remote_id.clone() else {
        return Ok(None);
    };
    let workspace =
        WorkspaceId::try_from(row.workspace_id.clone()).map_err(|_| connection_changed())?;
    let id = AgentId::try_from(remote).map_err(|_| connection_changed())?;
    let (workspace, id) = (&workspace, &id);
    let mut members = HashSet::from([row.member_id.clone()]);
    let mut colleagues = HashSet::new();
    if access == Assignment::Department {
        let mut query = ExternalIdQuery {
            external_id: None,
            limit: Some(200),
            cursor: None,
        };
        for _ in 0..16 {
            let request = &query;
            let page = verify_read(state, |directory| async move {
                directory
                    .client
                    .as_agent(id)
                    .list_departments(workspace, request)
                    .await
                    .map_err(|e| directory.rejected(&e))
            })
            .await?;
            for d in page.items.into_iter().filter(|d| {
                d.state == Lifecycle::Active && d.members.contains(&Party::Agent(id.clone()))
            }) {
                for party in d.members {
                    match party {
                        Party::Agent(a) => {
                            colleagues.insert(a.to_string());
                        }
                        Party::Member(m) => {
                            members.insert(m.to_string());
                        }
                    }
                }
            }
            query.cursor = page.next_cursor;
            if query.cursor.is_none() {
                break;
            }
        }
        if query.cursor.is_some() {
            return Err(access_unverified());
        }
    }
    let mut agents = Vec::new();
    let mut query = AgentQuery {
        limit: Some(200),
        ..Default::default()
    };
    for _ in 0..16 {
        let request = &query;
        let page = verify_read(state, |directory| async move {
            directory
                .client
                .as_agent(id)
                .list_agents(workspace, request)
                .await
                .map_err(|e| directory.rejected(&e))
        })
        .await?;
        for agent in page.items {
            if let AgentOwner::Member(owner) = agent.owner {
                if agent.state != AgentState::Archived && colleagues.contains(agent.id.as_str()) {
                    members.insert(owner.to_string());
                }
                agents.push((agent.id, owner));
            }
        }
        query.cursor = page.next_cursor;
        if query.cursor.is_none() {
            break;
        }
    }
    if query.cursor.is_some() {
        return Err(access_unverified());
    }
    let mut actors: Vec<_> = members.iter().map(|m| digest(m)).collect();
    let beneficiaries = actors.clone();
    actors.extend(
        agents
            .into_iter()
            .filter(|(_, m)| members.contains(m.as_str()))
            .map(|(a, _)| digest(a.as_str())),
    );
    // Runs claimed before originator hashes were recorded still have
    // their creator digest. Recover the missing fact from the exact item.
    let mut previous = Vec::new();
    let mut jobs = state
        .db
        .collection::<guild_run::Run>(guild_run::COLLECTION_NAME)
        .find(
            doc! {"user_id":&row.user_id,"agent_id":&row.agent_id,"workspace_id":&row.workspace_id,
            "runtime_id":&row.runtime_id,"remote_id":id.as_str(),"generation":row.generation,
            "phase":{"$ne":"ended"},"originator_hash":null,"creator_hash":{"$in":&actors}},
        )
        .await?;
    while let Some(job) = jobs.try_next().await? {
        let item = &job.item;
        let child = verify_read(state, |directory| async move {
            match directory
                .client
                .as_agent(id)
                .get_work_item(workspace, item)
                .await
            {
                Ok(w) => Ok(Some(w)),
                Err(e) if super::super::worker::denied(&e) => Ok(None),
                Err(e) => Err(directory.rejected(&e)),
            }
        })
        .await?;
        match child {
            Some(work)
                if &work.workspace_id == workspace
                    && work.id.as_str() == job.item
                    && work.root_id.as_str() == job.root
                    && members.contains(work.originator.as_str())
                    && super::super::worker::creator_hash(&work.created_by) == job.creator_hash =>
            {
                previous.push(job.id)
            }
            _ => {}
        }
    }
    Ok(Some(Audience {
        members: beneficiaries,
        actors,
        previous,
    }))
}

pub(super) async fn transfer(
    db: &Database,
    tx: &mut ClientSession,
    row: &Share,
    target: &Target,
) -> AppResult<()> {
    let Some(remote) = &row.remote_id else {
        return Ok(());
    };
    let generation = row.generation + 1;
    let binding = doc! {"user_id":&row.user_id,"agent_id":&row.agent_id,"workspace_id":&row.workspace_id,
    "runtime_id":&row.runtime_id,"remote_id":remote,"generation":row.generation,"owner_kind":{"$ne":"organization"},
    "phase":{"$ne":"ended"},"revoked":{"$ne":true}};
    let mut eligible = binding.clone();
    let mut questions = binding.clone();
    if let Some(allowed) = &target.narrower {
        eligible.extend(doc! {"$or":[{"_id":{"$in":&allowed.previous}},
        {"creator_hash":{"$in":&allowed.actors},"originator_hash":{"$in":&allowed.members}}]});
        questions.extend(doc! {"requester_hash":{"$in":&allowed.actors}});
    }
    let runs = db.collection::<Document>(guild_run::COLLECTION_NAME);
    if target.tools != Tools::ReadAndCreate && row.tools == Tools::ReadAndCreate {
        let keep_questions = capability_ready(db, super::super::HOLDER_QUESTION_READINESS).await?;
        let mut candidates = eligible.clone();
        candidates.extend(doc!{"$and":[{"$or":[{"card":{"$type":"string"}},{"approved_call":{"$type":"string"}},{"has_children":true},{"question_pending":true}]}]});
        let mut rows = runs
            .clone_with_type::<guild_run::Run>()
            .find(candidates)
            .session(&mut *tx)
            .await?;
        let mut stop = Vec::new();
        let tools: Vec<_> = goals::TOOLS
            .iter()
            .copied()
            .filter(|&t| goals::writes(t) && (!keep_questions || t != goals::PERSON))
            .map(|t| format!("nyxid__{t}"))
            .collect();
        while let Some(run) = rows.next(&mut *tx).await.transpose()? {
            let mut incompatible = run.has_children || (run.question_pending && !keep_questions);
            for card in run.card.iter().chain(run.resumed_card.iter()) {
                let expired=db.collection::<Document>(ack::COLLECTION_NAME).update_one(
                    doc!{"_id":card,"user_id":&row.user_id,"conversation_id":&run.conversation_id,"tool_name":{"$in":&tools},"status":{"$in":["pending","allowed"]}},
                    doc!{"$set":{"status":"expired","expiry_reason":"stale"}}).session(&mut *tx).await?;
                incompatible |= expired.modified_count == 1;
            }
            if incompatible {
                stop.push(run.id);
            }
        }
        eligible.insert("_id", doc! {"$nin":stop});
    }
    // The model is still on the same claim and epoch. Preserve its original
    // encryption context and the marker held in memory by its stop watcher.
    let fields = doc! {"generation":generation,"record_generation":{"$ifNull":["$record_generation","$generation"]}};
    let mut next = fields.clone();
    next.insert("turn_generation",doc!{"$cond":[{"$eq":["$phase","running"]},{"$ifNull":["$turn_generation","$generation"]},"$$REMOVE"]});
    runs.update_many(eligible, vec![doc! {"$set":next}])
        .session(&mut *tx)
        .await?;
    let mut running = binding.clone();
    running.extend(doc! {"generation":generation,"phase":"running"});
    // NyxBot and a coordinator can have several goals running.
    let mut live = runs.find(running).session(&mut *tx).await?;
    while let Some(run) = live.next(&mut *tx).await.transpose()? {
        db.collection::<Document>(assistant_conversation::COLLECTION_NAME).update_one(
            doc!{"_id":run.get_str("conversation_id").map_err(|_|connection_changed())?,"user_id":&row.user_id,
                "guild_run_id":run.get_str("_id").map_err(|_|connection_changed())?,"active_turn.turn_id":run.get_str("turn_id").map_err(|_|connection_changed())?,
                "active_turn.guild.share_generation":row.generation},
            doc!{"$set":{"active_turn.guild.share_generation":generation}}).session(&mut *tx).await?;
    }
    // Only checkpoints left on the superseded generation have lost consent.
    authorization::invalidate(db, tx, binding.clone()).await?;
    db.collection::<Document>(guild_answer::COLLECTION_NAME)
        .update_many(questions, vec![doc! {"$set":fields}])
        .session(&mut *tx)
        .await?;
    if target.tools == Tools::ReadAndCreate {
        let mut links = binding;
        links.extend(doc! {"phase":"linked","member_id":&row.member_id});
        // Fence a reader that is about to close the old generation.
        db.collection::<Document>(guild_link::COLLECTION_NAME).update_many(links,vec![doc!{"$set":{
            "generation":generation,"epoch":{"$add":["$epoch",1_i64]},"lease_until":null,
            "due_at":{"$cond":[{"$ne":[{"$ifNull":["$lease_until",null]},null]},"$$NOW","$due_at"]}}}]).session(&mut *tx).await?;
    }
    Ok(())
}
