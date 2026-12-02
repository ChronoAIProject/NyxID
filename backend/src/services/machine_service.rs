//! Live machine authorization and server-issued job authority.
use super::node_service;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::{AssistantConversation, COLLECTION_NAME as CONVERSATIONS},
        machine_job::{COLLECTION_NAME as JOBS, MachineJob},
        node::{COLLECTION_NAME as NODES, Node, NodeStatus},
    },
    services::{assistant_acknowledgement_service::ChatAuthority, org_service},
};
use chrono::{Duration, Utc};
use futures::{StreamExt, TryStreamExt};
use mongodb::{
    Database,
    bson::{self, doc},
};
use nyxid_machine::authority::Authority;
use nyxid_machine::{Confirmation, Operation, Request};
use serde_json::{Value, json};

/// A setup/control notification and its watch settle atomically. The ordinary
/// assistant retry runner can wake a queued event after any replica crashes.
pub async fn settle_watch(
    db: &Database,
    watch: &crate::models::nyxbot_channel::NyxbotWatch,
    kind: &str,
    text: String,
    error: Option<&str>,
) -> AppResult<bool> {
    let event = super::nyxbot_watch_service::watch_event(watch, kind, text);
    settle_watch_event(db, watch, event, error).await
}

pub async fn settle_watch_event(
    db: &Database,
    watch: &crate::models::nyxbot_channel::NyxbotWatch,
    event: crate::models::assistant_conversation::AgentEvent,
    error: Option<&str>,
) -> AppResult<bool> {
    use super::api_key_mutation_service as transactions;
    let mut session = db.client().start_session().await?;
    let db = db.clone();
    let watch = watch.clone();
    let error = error.map(str::to_owned);
    session
        .start_transaction()
        .and_run((db, watch, error, event), |session, (db, watch, error, event)| Box::pin(async move {
            let result: AppResult<bool> = async {
                if !super::assistant_invocation_service::fence_in_session(
                    db,
                    session,
                    &watch.user_id,
                    watch.invocation_id.as_deref(),
                )
                .await?
                {
                    return Ok(false);
                }
                let update = db
                    .collection::<bson::Document>(
                        crate::models::nyxbot_channel::WATCHES_COLLECTION_NAME,
                    )
                    .update_one(
                        doc! {"_id":&watch.id,"user_id":&watch.user_id,"status":{"$in":["pending","claimed"]}},
                        doc! {
                            "$set":{
                                "status":if error.is_some(){
                                    "failed"
                                }else{
                                    "done"
                                },
                                "last_error":&*error
                            }
                        },
                    )
                    .session(&mut *session)
                    .await?;
                if update.modified_count == 0 {
                    return Ok(false);
                }
                if !super::assistant_nyxagent::append_events_in_session(
                    db, &watch.user_id, &watch.conversation_id,
                    std::slice::from_ref(event), session,
                ).await? {
                    return Err(AppError::Conflict("Assistant event queue is unavailable".into()));
                }
                Ok(true)
            }
            .await;
            transactions::transaction_result(result)
        }))
        .await
        .map_err(transactions::map_transaction_error)
}

pub fn caller(chat: &ChatAuthority) -> AppResult<()> {
    if chat.guest
        || chat
            .org_agent_access
            .as_ref()
            .is_some_and(|access| access.shared().is_some())
    {
        return Err(AppError::MachineNotAllowed);
    }
    Ok(())
}

/// One membership snapshot and one node query; never a lookup per node.
pub async fn visible_nodes(db: &Database, chat: &ChatAuthority) -> AppResult<Vec<Node>> {
    caller(chat)?;
    let owners = if chat.is_orchestrator() {
        // NyxBot is always personal; retain its existing batched read budget.
        usable_owners(db, &chat.user_id).await?
    } else {
        let agent = super::org_agent_service::chat_agent(db, chat).await?;
        if agent.user_id != chat.user_id {
            vec![agent.user_id]
        } else {
            usable_owners(db, &chat.user_id).await?
        }
    };
    Ok(db
        .collection::<Node>(NODES)
        .find(doc! {
            "user_id":{
                "$in":owners
            },
            "is_active":true,
            "machine.version":nyxid_machine::PROTOCOL_VERSION as i64,
            "$or":[{
                "machine.shell":true
            },{
                "machine.files":true
            },{
                "machine.computer":true
            },{"machine.browser":true}]
        })
        .sort(doc! {"name":1,"_id":1})
        .limit(500)
        .await?
        .try_collect()
        .await?)
}

pub fn granted(chat: &ChatAuthority, node: &Node) -> bool {
    chat.is_orchestrator() || chat.machine_node_ids.contains(&node.id)
}

pub fn capable(node: &Node, operation: Operation) -> AppResult<()> {
    if node.status != NodeStatus::Online {
        return Err(AppError::NodeOffline(
            "Machine is offline; ask the owner to start its daemon".into(),
        ));
    }
    if !node
        .machine
        .as_ref()
        .is_some_and(|profile| operation.allowed(profile))
    {
        return Err(AppError::MachineCapabilityDisabled);
    }
    Ok(())
}

pub fn changing(operation: Operation, parameters: &Value) -> bool {
    match operation {
        Operation::ListFiles | Operation::ReadFile | Operation::ShareFile | Operation::Job => false,
        Operation::Browser => !matches!(
            parameters["action"].as_str(),
            Some("snapshot" | "tabs" | "wait" | "console" | "network" | "screenshot")
        ),
        Operation::Computer => {
            static TOOLS: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(|| {
                serde_json::from_str(nyxid_machine::CUA_TOOLS).expect("embedded cua contract")
            });
            let tools = &*TOOLS;
            !tools
                .iter()
                .any(|t| t["name"] == parameters["tool"] && t["read_only"] == true)
        }
        _ => true,
    }
}

pub fn confirmation(node: &Node, operation: Operation, parameters: &Value) -> bool {
    node.machine_confirm == Confirmation::All
        || (node.machine_confirm == Confirmation::Changes && changing(operation, parameters))
}

pub fn metadata(node: &Node) -> Value {
    json!({
        "id":node.id,
        "name":node.name,
        "status":node.status,
        "machine":node.machine,
        "machine_confirm":node.machine_confirm,
        "agent_version":super::machine_update_service::current(node),
        "supported_version":super::machine_update_service::TARGET,
        "update_available":super::machine_update_service::update_available(node),
        "updater":super::machine_update_service::companion_status(node),
        "allow_single_user_saved_logins":node.allow_single_user_saved_logins
    })
}

#[cfg(test)]
pub fn issue_job<'a>(
    db: &'a Database,
    chat: &'a ChatAuthority,
    node: &'a Node,
    timeout: u64,
    services: Vec<crate::models::machine_job::DeclaredService>,
) -> futures::future::BoxFuture<'a, AppResult<MachineJob>> {
    issue_job_with_id(
        db,
        chat,
        node,
        timeout,
        services,
        uuid::Uuid::new_v4().to_string(),
    )
}

pub fn issue_job_with_id<'a>(
    db: &'a Database,
    chat: &'a ChatAuthority,
    node: &'a Node,
    timeout: u64,
    services: Vec<crate::models::machine_job::DeclaredService>,
    id: String,
) -> futures::future::BoxFuture<'a, AppResult<MachineJob>> {
    Box::pin(async move {
        caller(chat)?;
        let now = Utc::now();
        let runtime_id = node
            .machine
            .as_ref()
            .map(|profile| profile.runtime_id.clone())
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
            .ok_or_else(|| AppError::NodeOffline("Machine runtime has not connected".into()))?;
        let runtime_generation = if super::remote_machine_runtime::is_managed(node) {
            if timeout == 0 || timeout > 3600 {
                return Err(AppError::ValidationError(
                    "Managed command timeout must be 1 to 3600 seconds".into(),
                ));
            }
            let machine = super::remote_machine_service::managed_machine_for_node(db, &node.id)
                .await?
                .ok_or(AppError::MachineNotAllowed)?;
            Some(
                u64::try_from(machine.runtime_generation)
                    .map_err(|_| AppError::MachineAuthorityStale)?,
            )
        } else {
            None
        };
        let job = MachineJob {
            automation_run_id: chat.automation_work.as_ref().map(|w| w.run_id.clone()),
            execution_task: super::execution_permission_dispatch::tasks::child(chat),
            id,
            user_id: chat.user_id.clone(),
            node_id: node.id.clone(),
            runtime_id,
            binding: chat
                .turn_id
                .as_ref()
                .filter(|_| !chat.turn_stopped)
                .map(
                    |turn_id| crate::models::machine_job::MachineJobBinding::Assistant {
                        version: 1,
                        conversation_id: chat.conversation_id.clone(),
                        turn_id: turn_id.clone(),
                        api_key_id: chat.api_key_id.clone(),
                        agent_id: chat.agent_id.clone(),
                    },
                ),
            runtime_generation,
            conversation_id: chat.conversation_id.clone(),
            issuing_turn_id: chat.turn_id.clone(),
            api_key_id: chat.api_key_id.clone(),
            agent_id: chat.agent_id.clone(),
            state: "running".into(),
            exit_code: None,
            stop_reason: None,
            duration_ms: None,
            cancellation_requested_by: None,
            cancellation_requested_at: None,
            services,
            report_to: chat
                .report_to
                .clone()
                .filter(|_| chat.turn_live && !chat.turn_stopped),
            report_provenance: if chat.turn_live && !chat.turn_stopped {
                crate::models::assistant_conversation::REPORT_PROVENANCE_V1
            } else {
                0
            },
            created_at: now,
            expires_at: now + Duration::seconds(timeout.min(86400) as i64 + 15),
            finished_at: None,
            retain_until: None,
        };
        // Job publication and Stop contend on the exact active-turn write. A
        // revocation capturing jobs cannot miss a concurrent admitted publication.
        let mut session = db.client().start_session().await?;
        let db = db.clone();
        let chat = chat.clone();
        let node = node.clone();
        session
            .start_transaction()
            .and_run2(async move |session| {
                let result: AppResult<_> = async {
                    fence_turn_operation_in_session(&db, session, &chat, &node).await?;
                    if let Some(task) = &job.execution_task {
                        super::execution_permission_dispatch::tasks::fence(&db, session, task)
                            .await?;
                    }
                    db.collection::<MachineJob>(JOBS)
                        .insert_one(&job)
                        .session(&mut *session)
                        .await?;
                    Ok(job.clone())
                }
                .await;
                super::api_key_mutation_service::transaction_result(result)
            })
            .await
            .map_err(super::api_key_mutation_service::map_transaction_error)
    })
}

pub async fn job(
    db: &Database,
    chat: &ChatAuthority,
    node: &str,
    id: &str,
) -> AppResult<MachineJob> {
    caller(chat)?;
    db.collection::<MachineJob>(JOBS)
        .find_one(doc! {
            "_id":id,
            "node_id":node,
            "conversation_id":&chat.conversation_id,
            "api_key_id":&chat.api_key_id,
            "user_id":&chat.user_id
        })
        .await?
        .ok_or_else(|| AppError::MachineJobNotFound)
}
/// One indexed binding lookup; all identity is recovered from this server row.
pub async fn gateway_job(
    db: &Database,
    node: &str,
    runtime: &str,
    conversation: &str,
    id: &str,
) -> AppResult<MachineJob> {
    let job = db
        .collection::<MachineJob>(JOBS)
        .find_one(doc! {"_id":id,"node_id":node,"runtime_id":runtime,
        "state":"running","expires_at":{"$gt":bson::DateTime::now()}})
        .await?
        .ok_or_else(|| {
            AppError::Forbidden("Machine service call has no live server-issued job".into())
        })?;
    if !matches!(
        job.binding,
        Some(crate::models::machine_job::MachineJobBinding::External { .. })
    ) && (conversation.is_empty() || job.conversation_id != conversation)
    {
        return Err(AppError::MachinePermissionRevoked);
    }
    Ok(job)
}

pub async fn finish(db: &Database, id: &str) -> AppResult<()> {
    db.collection::<MachineJob>(JOBS)
        .update_one(
            doc! {"_id":id,"state":"running"},
            doc! {"$set":{"state":"finished","finished_at":bson::DateTime::now(),"retain_until":bson::DateTime::from_chrono(Utc::now()+Duration::days(30))}},
        )
        .await?;
    Ok(())
}

/// Resolve optional picker/tool grants without changing omitted fields.
pub async fn resolve_grant_change(
    db: &Database,
    owner: &str,
    machines: Option<Vec<String>>,
    logins: Option<Vec<String>>,
    base: super::assistant_team_service::GrantChange,
    mode: super::assistant_team_service::MachineGrantMode,
) -> AppResult<super::assistant_team_service::GrantChange> {
    if machines.is_none() && logins.is_none() {
        return Ok(base);
    }
    let owners = usable_owners(db, owner).await?;
    let resolve =
        |requested: Vec<String>, candidates: Vec<(String, String)>| -> AppResult<Vec<String>> {
            if requested.len() > 64 {
                return Err(AppError::ValidationError(
                    "At most 64 machine or login grants are allowed".into(),
                ));
            }
            let mut ids = Vec::new();
            for name in requested {
                // Revocation must work after deletion, disablement or loss of
                // membership. Removing a UUID never grants new authority.
                if matches!(
                    mode,
                    super::assistant_team_service::MachineGrantMode::Remove
                ) && uuid::Uuid::parse_str(&name).is_ok()
                {
                    if !ids.contains(&name) {
                        ids.push(name);
                    }
                    continue;
                }
                let mut found = candidates
                    .iter()
                    .filter(|(id, label)| *id == name || *label == name);
                let id = found
                    .next()
                    .ok_or_else(|| {
                        AppError::NotFound("Machine or saved login not found or not usable".into())
                    })?
                    .0
                    .clone();
                if found.next().is_some() {
                    return Err(AppError::ValidationError(
                        "Ambiguous name; use the ID".into(),
                    ));
                }
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            Ok(ids)
        };
    let machines = if let Some(names) = machines {
        let nodes: Vec<Node> = db
            .collection::<Node>(NODES)
            .find(doc! {
                "user_id":{
                    "$in":&owners
                },
                "is_active":true,
                "machine.version":nyxid_machine::PROTOCOL_VERSION as i64
            })
            .await?
            .try_collect()
            .await?;
        Some(resolve(
            names,
            nodes
                .into_iter()
                .filter(|n| n.machine.as_ref().is_some_and(|p| p.enabled()))
                .map(|n| (n.id, n.name))
                .collect(),
        )?)
    } else {
        None
    };
    let logins = if let Some(names) = logins {
        let rows: Vec<crate::models::saved_login::SavedLogin> = db
            .collection(crate::models::saved_login::COLLECTION_NAME)
            .find(doc! {"user_id":{"$in":&owners}})
            .await?
            .try_collect()
            .await?;
        Some(resolve(
            names,
            rows.into_iter().map(|r| (r.id, r.label)).collect(),
        )?)
    } else {
        None
    };
    Ok(super::assistant_team_service::GrantChange::Machine {
        base: Box::new(base),
        machines,
        logins,
        mode,
    })
}

/// Equivalent write-owner membership gate, resolved in batches for machine pickers.
pub async fn usable_owners(db: &Database, actor: &str) -> AppResult<Vec<String>> {
    let memberships = org_service::list_memberships_for_member(db, actor, false).await?;
    let orgs: Vec<_> = memberships
        .into_iter()
        .filter(|m| m.role.can_admin())
        .map(|m| m.org_user_id)
        .collect();
    let mut owners = vec![actor.to_owned()];
    if !orgs.is_empty() {
        let rows: Vec<bson::Document> = db
            .collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
            .find(doc! {"_id":{"$in":orgs},"user_type":"org","is_active":true})
            .projection(doc! {"_id":1})
            .await?
            .try_collect()
            .await?;
        owners.extend(
            rows.iter()
                .filter_map(|row| row.get_str("_id").ok().map(str::to_owned)),
        );
    }
    Ok(owners)
}

pub async fn dispatch(
    state: &AppState,
    node: &Node,
    operation: Operation,
    parameters: Value,
) -> AppResult<Value> {
    dispatch_authorized(state, node, operation, parameters, None).await
}
pub(crate) async fn dispatch_authorized(
    state: &AppState,
    node: &Node,
    operation: Operation,
    parameters: Value,
    authority: Option<Box<Authority>>,
) -> AppResult<Value> {
    let request = signed_request(state, node, operation, parameters, authority).await?;
    Ok(state
        .node_dispatch
        .machine_request_with_node(request, node)
        .await?
        .result)
}

pub(crate) async fn signed_request(
    state: &AppState,
    node: &Node,
    operation: Operation,
    parameters: Value,
    authority: Option<Box<Authority>>,
) -> AppResult<Request> {
    capable(node, operation)?;
    let secret = node_service::signing_secret_from_node(&state.encryption_keys, node).await?;
    let mut request = Request {
        external_authority: None,
        version: if authority.is_some() { 2 } else { 1 },
        authority,
        request_id: uuid::Uuid::new_v4().to_string(),
        node_id: node.id.clone(),
        operation,
        parameters,
        timestamp: Utc::now().timestamp(),
        nonce: uuid::Uuid::new_v4().to_string(),
        signature: String::new(),
    };
    request.signature = nyxid_machine::signing::sign(&request, &secret);
    Ok(request)
}

/// Persist the issue-time runtime beside the exact turn before dispatch. Stop
/// writes this same conversation, so capture cannot miss an admitted operation.
pub(crate) async fn admit_turn_operation(
    db: &Database,
    chat: &ChatAuthority,
    node: &Node,
) -> AppResult<()> {
    let mut session = db.client().start_session().await?;
    let db = db.clone();
    let chat = chat.clone();
    let node = node.clone();
    session
        .start_transaction()
        .and_run2(async move |session| {
            let result = fence_turn_operation_in_session(&db, session, &chat, &node).await;
            super::api_key_mutation_service::transaction_result(result)
        })
        .await
        .map_err(super::api_key_mutation_service::map_transaction_error)
}

async fn fence_turn_operation_in_session(
    db: &Database,
    session: &mut mongodb::ClientSession,
    chat: &ChatAuthority,
    node: &Node,
) -> AppResult<()> {
    use crate::models::assistant_conversation::{
        AssistantConversation, COLLECTION_NAME, MachineTurnScope,
    };
    let turn_id = chat
        .turn_id
        .as_deref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let scope = node
        .machine
        .as_ref()
        .filter(|profile| uuid::Uuid::parse_str(&profile.runtime_id).is_ok())
        .map(|profile| MachineTurnScope {
            node_id: node.id.clone(),
            runtime_id: profile.runtime_id.clone(),
        });
    if chat.platform_thread && scope.is_none() {
        return Err(AppError::NodeOffline(
            "Machine runtime has not connected".into(),
        ));
    }
    if let Some(scope) = &scope {
        let node_fence = db
            .collection::<bson::Document>(NODES)
            .update_one(
                doc! {"_id":&node.id,"machine.runtime_id":&scope.runtime_id,"status":"online"},
                doc! {"$inc":{"machine_issue_generation":1_i64}},
            )
            .session(&mut *session)
            .await?;
        if node_fence.matched_count != 1 {
            return Err(AppError::MachineTurnStopped);
        }
    }
    let mut add = doc! {"active_turn.machine_node_ids":&node.id};
    if let Some(scope) = &scope {
        add.insert(
            "active_turn.machine_scopes",
            bson::to_bson(scope).map_err(|_| AppError::MachineTurnStopped)?,
        );
    }
    let row=db.collection::<AssistantConversation>(COLLECTION_NAME).find_one_and_update(
        doc! {"_id":&chat.conversation_id,"user_id":&chat.user_id,"credential_api_key_id":&chat.api_key_id,
            "agent_id":&chat.agent_id,"active_turn.turn_id":turn_id,"active_turn.stop_requested":false},
        doc! {"$addToSet":add,"$inc":{"machine_issue_generation":1_i64}},
    ).session(&mut *session).await?.ok_or(AppError::MachineTurnStopped)?;
    if super::assistant_nyxagent::live_turn(&row, Utc::now()).is_none() {
        return Err(AppError::MachineTurnStopped);
    }
    let invocation = row
        .active_turn
        .as_ref()
        .and_then(|turn| turn.invocation_id.as_deref());
    if invocation != chat.invocation_id.as_deref()
        || !super::assistant_invocation_service::fence_in_session(
            db,
            session,
            &chat.user_id,
            invocation,
        )
        .await?
    {
        return Err(AppError::MachineTurnStopped);
    }
    if let Some(origin) = row
        .active_turn
        .as_ref()
        .and_then(|turn| turn.platform_origin.as_ref())
    {
        let origin = super::platform_personal_turn_service::contract_origin(origin)?;
        let turn = super::platform_manager_contract::TurnRef {
            conversation_id: row.id.clone(),
            turn_id: turn_id.to_owned(),
        };
        let outcome = super::platform_personal_turn_service::fence_execution_in_session(
            db,
            session,
            &super::platform_personal_binding_service::IdentityProducer,
            &chat.user_id,
            &chat.api_key_id,
            &turn,
            &origin,
        )
        .await?;
        if !matches!(
            outcome,
            super::platform_manager_contract::FenceOutcome::Authorized
        ) {
            return Err(AppError::MachineTurnStopped);
        }
    }
    Ok(())
}

/// Driver cleanup is owned by the original turn, never by a stale cancellation
/// result. The explicit human Stop endpoint retains its broader entry below.
pub(crate) async fn cancel_owned_conversation(
    state: &AppState,
    row: &AssistantConversation,
) -> AppResult<()> {
    let mut session = state.db.client().start_session().await?;
    let nodes = session
        .start_transaction()
        .and_run((&state.db, row), |session, (db, row)| {
            Box::pin(async move {
                let result: AppResult<Vec<String>> = async {
                    super::execution_permission_dispatch::proposals::fence_retained_settlement(
                        db, session, row,
                    )
                    .await?;
                    let mut filter = super::assistant_nyxagent::WorkerFence::capture(row)?.filter();
                    filter.insert(
                        "active_turn.worker_instance.id",
                        row.active_turn
                            .as_ref()
                            .and_then(|turn| turn.worker_instance.as_ref())
                            .map(|worker| worker.id.as_str()),
                    );
                    filter.insert("credential_api_key_id", &row.credential_api_key_id);
                    // Stop authorization is durable. Lease/authority refusal
                    // cannot mint Stop, and scoped automation cleanup belongs
                    // to the handler that captured its protected run set.
                    filter.insert("active_turn.stop_requested", true);
                    filter.insert("automation_v2", doc! {"$ne": true});
                    let current = db
                        .collection::<AssistantConversation>(CONVERSATIONS)
                        .find_one_and_update(
                            filter,
                            doc! {"$inc": {"execution_dispatch_fence": 1_i64}},
                        )
                        .return_document(mongodb::options::ReturnDocument::After)
                        .session(&mut *session)
                        .await?
                        .ok_or(AppError::AssistantTurnRequired)?;
                    let mut cursor = db
                        .collection::<MachineJob>(JOBS)
                        .find(doc! {
                            "conversation_id": &row.id,
                            "user_id": &row.user_id,
                            "state": "running",
                        })
                        .session(&mut *session)
                        .await?;
                    let jobs: Vec<MachineJob> = cursor.stream(&mut *session).try_collect().await?;
                    let ids: Vec<_> = jobs.iter().map(|job| job.id.as_str()).collect();
                    db.collection::<MachineJob>(JOBS)
                        .update_many(
                            doc! {
                                "_id": {"$in": ids},
                                "conversation_id": &row.id,
                                "user_id": &row.user_id,
                                "state": "running",
                            },
                            doc! {"$set": {
                                "state": "finished",
                                "finished_at": bson::DateTime::now(),
                            }},
                        )
                        .session(&mut *session)
                        .await?;
                    let mut nodes: std::collections::HashSet<String> =
                        jobs.into_iter().map(|job| job.node_id).collect();
                    nodes.extend(
                        current
                            .active_turn
                            .as_ref()
                            .into_iter()
                            .flat_map(|turn| turn.machine_node_ids.iter().cloned()),
                    );
                    Ok(nodes.into_iter().collect())
                }
                .await;
                super::api_key_mutation_service::transaction_result(result)
            })
        })
        .await
        .map_err(super::api_key_mutation_service::map_transaction_error)?;
    let args = json!({
        "conversation_id": row.id,
        "turn_id": row.active_turn.as_ref().map(|turn| turn.turn_id.as_str()).unwrap_or_default(),
    });
    futures::stream::iter(nodes)
        .for_each_concurrent(16, |node| {
            let args = args.clone();
            async move {
                send_cancel(state, &node, args).await;
            }
        })
        .await;
    Ok(())
}

pub(crate) async fn cancel_conversation(state: &AppState, user: &str, id: &str) -> AppResult<()> {
    let row = state
        .db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find_one_and_update(
            doc! {"_id":id,"user_id":user,"active_turn":{"$ne":null}},
            doc! {"$set":{"active_turn.stop_requested":true}},
        )
        .return_document(mongodb::options::ReturnDocument::After)
        .await?;
    cancel_conversation_work(state, user, id, row.as_ref()).await
}

/// Clean up a cancelled runtime only under the original worker's durable Stop
/// fence. A settled/replaced turn can retire only jobs issued by that turn.
/// Authority loss or an upstream cancellation never creates Stop authorization.
pub(crate) async fn cancel_runtime_turn(
    state: &AppState,
    row: &AssistantConversation,
) -> AppResult<()> {
    if cancel_owned_conversation(state, row).await.is_ok() {
        return Ok(());
    }
    let Some(turn) = row.active_turn.as_ref() else {
        return Ok(());
    };
    #[cfg(test)]
    super::durable_wake_tests::after("cancelled_machine_after_fence").await;
    let retired = state
        .db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find_one(doc! {"_id": &row.id, "user_id": &row.user_id,
        "active_turn.turn_id": {"$ne": &turn.turn_id}})
        .await?;
    if retired.is_some() {
        cancel_turn(state, &row.user_id, &row.id, turn).await?;
    }
    Ok(())
}

/// Post-commit cleanup for an explicitly authorized skill-run Stop. The durable
/// flag must already exist; this helper cannot authorize cancellation. Retained
/// turns and settled/replaced turns use only exact-turn transport cleanup.
pub(crate) async fn cancel_cancelled_turn(
    state: &AppState,
    user: &str,
    id: &str,
    turn_id: &str,
) -> AppResult<()> {
    #[cfg(test)]
    super::durable_wake_tests::after("cancelled_machine_before_fence").await;
    let row = state
        .db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find_one(
            doc! {"_id": id, "user_id": user, "active_turn.turn_id": turn_id,
            "active_turn.stop_requested": true},
        )
        .await?;
    #[cfg(test)]
    super::durable_wake_tests::after("cancelled_machine_after_fence").await;
    if let Some(row) = row {
        if super::execution_permission_dispatch::proposals::retained_turn(&row) {
            if let Some(turn) = &row.active_turn {
                return cancel_turn(state, user, id, turn).await;
            }
        } else if cancel_owned_conversation(state, &row).await.is_ok() {
            return Ok(());
        }
    }
    cancel_turn_nodes(state, user, id, turn_id, &[]).await
}

async fn cancel_conversation_work(
    state: &AppState,
    user: &str,
    id: &str,
    row: Option<&AssistantConversation>,
) -> AppResult<()> {
    let mut nodes: std::collections::HashSet<String> = row
        .as_ref()
        .and_then(|r| r.active_turn.as_ref())
        .map(|t| t.machine_node_ids.iter().cloned().collect())
        .unwrap_or_default();
    let mut jobs = state
        .db
        .collection::<MachineJob>(JOBS)
        .find(doc! {"conversation_id":id,"user_id":user,"state":"running"})
        .await?;
    while let Some(job) = jobs.next().await {
        nodes.insert(job?.node_id);
    }
    state
        .db
        .collection::<MachineJob>(JOBS)
        .update_many(
            doc! {"conversation_id":id,"user_id":user,"state":"running"},
            doc! {"$set":{"state":"finished","finished_at":bson::DateTime::now()}},
        )
        .await?;
    // Cancelling every job in this conversation also covers background jobs
    // started by an earlier turn. New turns have new node admission scopes.
    let args = json!({"conversation_id":id,"turn_id":row.as_ref().and_then(|r|r.active_turn.as_ref()).map(|t|t.turn_id.as_str()).unwrap_or_default()});
    futures::stream::iter(nodes)
        .for_each_concurrent(16, |node| {
            let args = args.clone();
            async move {
                send_cancel(state, &node, args).await;
            }
        })
        .await;
    Ok(())
}

/// Keep main's cleanup of background jobs from earlier ordinary turns, while
/// preserving jobs owned by other live runs sharing this conversation.
pub(crate) async fn cancel_unrelated(
    state: &AppState,
    user: &str,
    id: &str,
    stopped: Option<&AssistantConversation>,
) -> AppResult<()> {
    let turn = stopped.and_then(|r| r.active_turn.as_ref());
    let target = turn
        .and_then(|t| t.automation_work.as_ref())
        .map(|w| w.run_id.as_str());
    let ctx = (
        state.db.clone(),
        user.to_owned(),
        id.to_owned(),
        target.map(str::to_owned),
    );
    let (jobs, protected) = super::transaction_service::run_db_only(&state.db, &ctx, |session, (db, user, id, target)| Box::pin(async move {
        db.collection::<bson::Document>(CONVERSATIONS).update_one(doc! {"_id": id, "user_id": user}, doc! {"$inc": {"automation_handoff_version": 1_i64}}).session(&mut *session).await?;
        let protected = super::trigger_schedule::continuation::stop_protected_runs_in_session(db, user, target.as_deref(), session).await?;
        let filter = doc! {"conversation_id": id, "user_id": user, "state": "running", "automation_run_id": {"$nin": &protected}};
        let mut cursor = db.collection::<MachineJob>(JOBS).find(filter.clone()).session(&mut *session).await?;
        let jobs: Vec<MachineJob> = cursor.stream(&mut *session).try_collect().await?;
        db.collection::<MachineJob>(JOBS).update_many(filter, doc! {"$set": {"state": "finished", "finished_at": bson::DateTime::now()}}).session(session).await?;
        Ok((jobs, protected))
    })).await?;
    let mut nodes: std::collections::HashSet<String> = turn
        .map(|t| t.machine_node_ids.iter().cloned().collect())
        .unwrap_or_default();
    nodes.extend(jobs.iter().map(|j| j.node_id.clone()));
    for node_id in nodes {
        if protected.is_empty() {
            send_cancel(state, &node_id, json!({"conversation_id": id, "turn_id": turn.map(|t| t.turn_id.as_str()).unwrap_or_default()})).await;
        } else {
            send_cancel_exact(
                state,
                &node_id,
                id,
                turn.map(|t| t.turn_id.as_str()).unwrap_or_default(),
                jobs.iter()
                    .filter(|j| j.node_id == node_id)
                    .map(|j| j.id.clone())
                    .collect(),
            )
            .await;
        }
    }
    Ok(())
}

async fn send_cancel_exact(
    state: &AppState,
    node_id: &str,
    thread: &str,
    turn: &str,
    jobs: Vec<String>,
) {
    let work = async {
        if let Some(node) = state
            .db
            .collection::<Node>(NODES)
            .find_one(doc! {"_id": node_id})
            .await?
        {
            if node.machine.as_ref().is_some_and(|p| p.exact_cancel) {
                dispatch(
                    state,
                    &node,
                    nyxid_machine::Operation::CancelExact,
                    json!({"conversation_id": thread, "turn_id": turn, "job_ids": jobs}),
                )
                .await?;
            } else {
                // Old nodes' Cancel preempts every job in the conversation.
                // Individual job cancellation preserves other live runs.
                for job in jobs {
                    dispatch(
                        state,
                        &node,
                        nyxid_machine::Operation::JobCancel,
                        json!({"job_id": job, "conversation_id": thread, "turn_id": turn}),
                    )
                    .await?;
                }
            }
        }
        AppResult::Ok(())
    };
    if !tokio::time::timeout(std::time::Duration::from_millis(800), work)
        .await
        .is_ok_and(|r| r.is_ok())
    {
        tracing::warn!(
            node_id,
            "Scoped machine stop delivery pending or node offline"
        );
    }
}

/// Scope transport cancellation to the captured turn, including after it settled.
pub(crate) async fn cancel_turn(
    state: &AppState,
    user: &str,
    id: &str,
    turn: &crate::models::assistant_conversation::ActiveTurn,
) -> AppResult<()> {
    cancel_turn_nodes(state, user, id, &turn.turn_id, &turn.machine_node_ids).await
}

/// Main's exact-turn job cancellation, also used after a cancelled turn lost
/// its fence (with an empty node list).
pub(crate) async fn cancel_turn_nodes(
    state: &AppState,
    user: &str,
    id: &str,
    turn_id: &str,
    machine_node_ids: &[String],
) -> AppResult<()> {
    let filter = doc! {"conversation_id": id, "user_id": user, "issuing_turn_id": turn_id, "state": "running"};
    let mut nodes: std::collections::HashSet<String> = machine_node_ids.iter().cloned().collect();
    let mut job_ids = std::collections::HashMap::<String, Vec<String>>::new();
    let mut jobs = state
        .db
        .collection::<MachineJob>(JOBS)
        .find(filter.clone())
        .await?;
    while let Some(job) = jobs.next().await {
        let job = job?;
        nodes.insert(job.node_id.clone());
        job_ids.entry(job.node_id).or_default().push(job.id);
    }
    state
        .db
        .collection::<MachineJob>(JOBS)
        .update_many(
            filter,
            doc! {"$set": {"state": "finished", "finished_at": bson::DateTime::now()}},
        )
        .await?;
    for node in nodes {
        send_cancel_exact(
            state,
            &node,
            id,
            turn_id,
            job_ids.remove(&node).unwrap_or_default(),
        )
        .await;
    }
    Ok(())
}

pub(crate) async fn send_cancel(state: &AppState, id: &str, args: serde_json::Value) {
    let work = async {
        if let Some(node) = state
            .db
            .collection::<Node>(NODES)
            .find_one(doc! {"_id":id})
            .await?
        {
            dispatch(state, &node, nyxid_machine::Operation::Cancel, args).await?;
        }
        AppResult::Ok(())
    };
    if !tokio::time::timeout(std::time::Duration::from_millis(800), work)
        .await
        .is_ok_and(|r| r.is_ok())
    {
        tracing::warn!(
            node_id = id,
            "Machine stop delivery pending or node offline"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scoped_cancel_never_sends_conversation_cancel_to_legacy_or_exact_nodes() {
        use crate::services::{
            assistant_authority_tests::orchestrator_fixture,
            machine_integration_tests::{node, peer},
        };
        for exact in [false, true] {
            let f = orchestrator_fixture("automation_scoped_cancel_transport").await;
            let mut node = node(&f, &f.owner).await;
            node.machine.as_mut().unwrap().exact_cancel = exact;
            f.state
                .db
                .collection::<Node>(NODES)
                .replace_one(doc! {"_id": &node.id}, &node)
                .await
                .unwrap();
            let (task, mut requests) = peer(&f, &node, json!({"ok": true})).await;
            send_cancel_exact(
                &f.state,
                &node.id,
                "shared-thread",
                "ordinary-turn",
                vec!["old-job".into(), "current-job".into()],
            )
            .await;
            if exact {
                let request = requests.try_recv().unwrap();
                assert_eq!(request.operation, Operation::CancelExact);
                assert_eq!(
                    request.parameters,
                    json!({"conversation_id": "shared-thread", "turn_id": "ordinary-turn", "job_ids": ["old-job", "current-job"]})
                );
            } else {
                for job in ["old-job", "current-job"] {
                    let request = requests.try_recv().unwrap();
                    assert_eq!(request.operation, Operation::JobCancel);
                    assert_eq!(request.parameters["job_id"], job);
                    assert_eq!(request.parameters["conversation_id"], "shared-thread");
                    assert_eq!(request.parameters["turn_id"], "ordinary-turn");
                }
            }
            assert!(requests.try_recv().is_err());
            task.abort();
        }
    }

    #[test]
    fn changes_confirm_all_commands_and_only_mutating_computer_tools() {
        for op in [
            Operation::Exec,
            Operation::JobCancel,
            Operation::WriteFile,
            Operation::EditFile,
            Operation::SaveAttachment,
            Operation::FillLogin,
        ] {
            assert!(changing(op, &json!({})));
        }
        for op in [
            Operation::Job,
            Operation::ReadFile,
            Operation::ListFiles,
            Operation::ShareFile,
        ] {
            assert!(!changing(op, &json!({})));
        }
        assert!(!changing(
            Operation::Computer,
            &json!({"tool":"get_window_state"})
        ));
        assert!(changing(Operation::Computer, &json!({"tool":"click"})));
        assert!(changing(Operation::Computer, &json!({"tool":"unknown"})));
    }
}
