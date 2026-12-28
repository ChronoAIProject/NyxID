//! Reuse the encrypted creator-link journal and its lease. A communication
//! never owns the unique work item link or starts a new model turn.
use super::*;
use crate::crypto::aes::RecordContext;
use crate::models::guild_link::Communication;
use access::Access;
use guild_client::contract::{
    ask::{Ask, AskCoordinator, CreateAsk},
    ids::WorkItemId,
};
use zeroize::Zeroizing;

pub(super) fn paused(name: &str) -> String {
    format!("{name} is paused. Give it work instead, or ask somebody else.")
}

pub(super) async fn paused_target(a: &Access, row: &Link) -> String {
    let label = match row.communication.as_ref() {
        Some(Communication::Coordinator { agent } | Communication::Question { agent, .. }) => {
            contacts::agent_label(a, agent).await.ok()
        }
        _ => None,
    };
    paused(
        label
            .as_ref()
            .map_or("This agent", |label| label.name.as_str()),
    )
}

pub(super) fn message_text(args: &Value) -> AppResult<&str> {
    args["text"]
        .as_str()
        .filter(|s| {
            !s.trim().is_empty()
                && s.chars().count() <= 8000
                && team::workspace_credential(s).is_none()
        })
        .ok_or_else(|| AppError::ValidationError("Use a short message without credentials.".into()))
}

pub(super) async fn tool(
    state: &AppState,
    scope: &goals::Scope,
    share: &Share,
    a: &Access,
    name: &str,
    args: &Value,
    approved_message: bool,
) -> AppResult<(Value, bool)> {
    let thread = scope.thread.as_ref();
    let durable = transaction_service::durable_database(&state.db);
    let db = &durable;
    if !live(db).await? || a.info.stopped.is_some() {
        return Err(invalid());
    }
    let run = Box::pin(contacts::held(db, thread, share)).await?;
    let edge = match name {
        goals::CONTACTS => {
            let contacts = Box::pin(contacts::list(db, thread, share, a, run.as_ref())).await?;
            let destinations: Vec<_> = contacts
                .into_iter()
                .map(|c| {
                    let kind = match c.edge {
                        Communication::Part { .. } => "delegated_part",
                        Communication::Requester { .. } => "requester",
                        _ => "neighbour",
                    };
                    let mut row =
                        json!({"contact":c.key,"name":c.label.text(),"relationship":kind});
                    if let Some(title) = c.title {
                        row["title"] = json!(title);
                    }
                    if let Some(owner) = &c.label.owner {
                        a.names.attach(&mut row, &a.giver, owner);
                    }
                    row
                })
                .collect();
            return Ok((json!({"contacts":destinations}), false));
        }
        goals::SEND => {
            Box::pin(contacts::select(
                db,
                thread,
                share,
                run.as_ref(),
                args,
                approved_message,
            ))
            .await?
        }
        goals::ASK if share.tools == Tools::ReadAndCreate => {
            let parent = run.as_ref().ok_or_else(invalid)?;
            let id = args["agent_id"]
                .as_str()
                .filter(|id| *id != a.creator.as_str())
                .ok_or_else(invalid)?;
            let wait = args["wait"].as_bool().unwrap_or(false);
            if wait && parent.round >= limits::SYNTHESIS_ROUNDS {
                return Err(AppError::ValidationError(create::FINAL_ROUND.into()));
            }
            Communication::Question {
                agent: id.to_owned(),
                item: parent.item.clone(),
                wait,
            }
        }
        goals::COORDINATOR if share.tools == Tools::ReadAndCreate => {
            let agent = a
                .info
                .coordinator
                .as_ref()
                .filter(|id| **id != a.creator)
                .ok_or_else(|| {
                    AppError::ValidationError(
                        "There is no other workspace coordinator to ask.".into(),
                    )
                })?;
            Communication::Coordinator {
                agent: agent.to_string(),
            }
        }
        _ => return Err(invalid()),
    };
    let text = message_text(args)?;
    let mut row = Box::pin(intent(state, scope, share, edge, text, run.as_ref())).await?;
    let saved =
        transaction_service::run_db_only(db, &(db, &row, thread), |tx, (db, row, thread)| {
            Box::pin(save(db, tx, row, thread))
        })
        .await?;
    if saved == row.id {
        let result = Box::pin(send(state, db, &row)).await;
        let retry = match result {
            Ok(None) => None,
            Ok(Some(delay)) => Some(delay),
            Err(
                AppError::AssistantTurnRequired
                | AppError::NotFound(_)
                | AppError::ValidationError(_),
            ) => {
                store::close(db, &row, "unavailable").await?;
                None
            }
            Err(_) => Some(create::retry(&row, Duration::ZERO)),
        };
        if let Some(delay) = retry {
            release(db, &row, Some(delay)).await?
        }
        if let Some(config) = &state.guild {
            let _ = config.wake.send(());
        }
    }
    row = links(db)
        .find_one(doc! {"_id":saved,"user_id":&share.user_id,"conversation_id":&thread.id})
        .await?
        .ok_or_else(invalid)?;
    if row.reason.as_deref() == Some("agent_paused") {
        return Ok((
            json!({"error":"agent_paused","message":paused_target(a,&row).await}),
            true,
        ));
    }
    Ok(outcome(&row))
}

pub(super) const LIMIT_NOTICE: &str =
    "The workspace limit refused this message or question. Continue the work without retrying it.";

fn outcome(row: &Link) -> (Value, bool) {
    match row.reason.as_deref() {
        Some("run_ended") => (json!({"error":"run_ended","message":contacts::ENDED}), true),
        Some("sent") => (json!({"sent":true,"status":"accepted"}), false),
        Some(code) if let Some(message) = super::super::refusals::message(code) => {
            (json!({"error":"limit_reached","message":message}), true)
        }
        Some("limit_reached") => (
            json!({"error":"limit_reached","message":LIMIT_NOTICE}),
            true,
        ),
        Some("target_unavailable") => (
            json!({"error":"target_unavailable","message":"The agent cannot accept this question. Check the workspace audience and whether the agent is stopped."}),
            true,
        ),
        Some("coordinator_denied") => (
            json!({"error":"workspace_read_required","message":"This agent cannot read the whole workspace. Ask the agent that gave you this work through the workspace contacts."}),
            true,
        ),
        Some("delivered") | None if row.ask_id.is_some() => (
            json!({"asked":true,"instructions":if row.communication.as_ref().is_some_and(Communication::waiting){"End this response when ready. The work will wait for the answer."}else{"Continue the work. The answer arrives automatically."}}),
            false,
        ),
        None if row.phase == "sending" => (
            json!({"status":"pending","instructions":"Delivery is being confirmed. Do not resend."}),
            false,
        ),
        _ => (
            json!({"error":"workspace_delivery_unavailable","message":"Delivery could not be confirmed. Do not repeat this action."}),
            true,
        ),
    }
}

async fn intent(
    state: &AppState,
    scope: &goals::Scope,
    share: &Share,
    edge: Communication,
    text: &str,
    run: Option<&Run>,
) -> AppResult<Link> {
    let thread = &scope.thread;
    let turn = thread.active_turn.as_ref().ok_or_else(invalid)?;
    let id = Uuid::new_v4().to_string();
    let hash = digest(
        &json!([
            share.workspace_id,
            share.remote_id,
            share.generation,
            run.map(|r| &r.id),
            edge,
            text
        ])
        .to_string(),
    );
    let mut row:Link=bson::from_document(doc!{"_id":&id,"user_id":&thread.user_id,"agent_id":&share.agent_id,
        "runtime_id":&share.runtime_id,"workspace_id":&share.workspace_id,"remote_id":share.remote_id.as_deref().ok_or_else(invalid)?,
        "member_id":&share.member_id,"generation":share.generation,"creator_ref":Uuid::new_v4().to_string(),
        "operation":&hash,"digest":&hash,"target":&share.agent_id,"epoch":1_i64,
        "conversation_id":&thread.id,"turn_id":&turn.turn_id,"credential_id":&thread.credential_api_key_id,
        "created_at":DateTime::now(),"phase":"sending"}).map_err(|_|invalid())?;
    row.owner_kind = share.owner_kind();
    row.communication = Some(edge);
    row.source_event = turn.origin == TurnOrigin::Event;
    if let Some(run) = run {
        row.parent = Some(Parent {
            run: run.id.clone(),
            item: run.item.clone(),
            round: run.round,
            depth: 0,
            origin_link: None,
        });
    } else {
        row.destination.clone_from(&scope.destination);
    }
    let generation = row.generation.to_string();
    let path = super::super::record::path("create", &generation);
    let context = RecordContext::new(guild_link::COLLECTION_NAME, &id, &row.user_id, &path)?;
    let clear = Zeroizing::new(serde_json::to_vec(&text).map_err(|_| invalid())?);
    row.sealed = Some(bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: state
            .encryption_keys
            .encrypt_record(&clear, &context)
            .await?,
    });
    Ok(row)
}

async fn save(
    db: &Database,
    tx: &mut ClientSession,
    row: &Link,
    thread: &AssistantConversation,
) -> AppResult<String> {
    access::fence(db, tx, row, thread).await?;
    let scope = doc! {"user_id":&row.user_id,"conversation_id":&row.conversation_id,"workspace_id":&row.workspace_id};
    let mut identity = scope.clone();
    identity.extend(doc! {"turn_id":&row.turn_id,"operation":&row.operation});
    if let Some(saved) = links(db).find_one(identity).session(&mut *tx).await? {
        return Ok(saved.id);
    }
    let edge = row.communication.as_ref().ok_or_else(invalid)?;
    if matches!(edge, Communication::Coordinator { .. }) {
        let mut earlier = scope;
        earlier.extend(
            doc! {"communication.kind":"coordinator","phase":{"$ne":"ended"},"terminal":false},
        );
        if links(db)
            .find_one(earlier)
            .session(&mut *tx)
            .await?
            .is_some()
        {
            return Err(AppError::ValidationError(
                "A question to the coordinator is already waiting for an answer.".into(),
            ));
        }
    }
    let live=db.collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one_and_update(doc!{"_id":&row.conversation_id,"user_id":&row.user_id,"agent_id":&row.agent_id,
          "active_turn.turn_id":&row.turn_id,"active_turn.stop_requested":false,"credential_api_key_id":&row.credential_id},
          doc!{"$inc":{"async_operation_generation":1_i64}}).session(&mut *tx).await?.ok_or_else(invalid)?;
    if row.parent.is_none() {
        access::same_line(thread, &live)?;
    }
    if !access::matches(row, &live) {
        return Err(invalid());
    }
    if let Some(parent) = &row.parent {
        let marker = live
            .active_turn
            .as_ref()
            .and_then(|t| t.guild.as_ref())
            .ok_or_else(invalid)?;
        let mut filter = worker::live(&parent.run, marker.worker_epoch, row.generation);
        filter.extend(doc!{"phase":"running","turn_id":&row.turn_id,"agent_id":&row.agent_id,"item":&parent.item});
        let mut update = doc! {"$inc":{"communication_revision":1_i64}};
        if edge.waiting() {
            let count=links(db).count_documents(doc!{"parent.run":&parent.run,"parent.round":parent.round,"communication.wait":true}).session(&mut *tx).await?;
            if count >= limits::WAITING_QUESTIONS as u64 {
                return Err(AppError::ValidationError(
                    "This work already has its full set of questions.".into(),
                ));
            }
            update.insert("$set", doc! {"has_children":true});
        }
        if db
            .collection::<Run>(guild_run::COLLECTION_NAME)
            .update_one(filter, update)
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(invalid());
        }
    }
    let mut saved = bson::to_document(row).map_err(|_| invalid())?;
    let due = DateTime::from_millis(DateTime::now().timestamp_millis() + limits::LOCAL_LEASE_MS);
    saved.extend(
        doc! {"creator_hash":digest(&row.creator_ref),"due_at":due,"lease_until":due,
        "expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL)},
    );
    db.collection::<Document>(guild_link::COLLECTION_NAME)
        .insert_one(saved)
        .session(tx)
        .await?;
    Ok(row.id.clone())
}

async fn operation(
    db: &Database,
    a: &Access,
    row: &Link,
    edge: &Communication,
    thread: &AssistantConversation,
    run: Option<&Run>,
    text: String,
) -> AppResult<Result<Option<Ask>, guild_client::Error>> {
    let client = match run {
        None => a.client.clone(),
        Some(parent) => a.client.during(&worker::held(parent)?),
    };
    let target = match edge {
        Communication::Question { agent, .. } | Communication::Coordinator { agent } => {
            let id = AgentId::try_from(agent.clone()).map_err(|_| invalid())?;
            use guild_client::contract::runtime::StartFor;
            let work = match (edge, run) {
                (Communication::Question { .. }, Some(parent)) => {
                    StartFor::WorkItem(parent.item.clone().try_into().map_err(|_| invalid())?)
                }
                (Communication::Coordinator { .. }, _) => StartFor::New,
                _ => return Err(invalid()),
            };
            if id == a.creator {
                return Err(invalid());
            }
            if !row.dispatched {
                match Box::pin(a.eligible_target(&id, work)).await {
                    Ok(_) => (),
                    Err(access::TargetError::Retry(after)) => {
                        return Err(AppError::RateLimitedWithRetry {
                            retry_after: after.as_secs(),
                        });
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Some(id)
        }
        _ => None,
    };
    Ok(match edge {
        Communication::Question { item, .. } => {
            let id = WorkItemId::try_from(item.clone()).map_err(|_| invalid())?;
            if !run.is_some_and(|r| r.item == *item) {
                return Err(invalid());
            }
            store::dispatch(db, row).await?;
            client
                .create_ask(
                    &a.workspace,
                    &id,
                    &CreateAsk {
                        extensions: Default::default(),
                        to: Party::Agent(target.ok_or_else(invalid)?),
                        text,
                        choices: vec![],
                        escalate_after_seconds: Some(limits::QUESTION_SECONDS),
                    },
                    &row.id,
                )
                .await
                .map(Some)
        }
        Communication::Coordinator { .. } => {
            if target != a.info.coordinator {
                return Err(invalid());
            }
            store::dispatch(db, row).await?;
            a.client
                .ask_coordinator(
                    &a.workspace,
                    &AskCoordinator {
                        text,
                        extensions: Default::default(),
                    },
                    &row.id,
                )
                .await
                .map(Some)
        }
        _ => {
            let (item, to) = Box::pin(contacts::destination(db, a, row, thread, run, edge)).await?;
            store::dispatch(db, row).await?;
            let result = client
                .send_guidance(
                    &a.workspace,
                    &item,
                    &SendGuidance {
                        to,
                        text,
                        restart: false,
                    },
                    &row.id,
                )
                .await;
            match result {
                Ok(g)
                    if g.work_item_id == item
                        && g.from == Actor::Agent(a.creator.clone())
                        && matches!(
                            (super::super::recipient(&g.recipient, &g.to), to),
                            (Some(Party::Agent(_)), Recipient::Requester)
                                | (None, Recipient::Worker)
                        ) =>
                {
                    Ok(None)
                }
                Ok(_) => return Err(invalid()),
                Err(e) => Err(e),
            }
        }
    })
}

pub(super) async fn send(
    state: &AppState,
    db: &Database,
    row: &Link,
) -> AppResult<Option<Duration>> {
    match Box::pin(dispatch(state, db, row)).await {
        Ok(Some(wait)) => Ok(Some(create::retry(row, wait))),
        Err(AppError::RateLimitedWithRetry { retry_after }) => {
            Ok(Some(create::retry(row, Duration::from_secs(retry_after))))
        }
        Err(AppError::ValidationError(_)) => {
            store::close(db, row, "target_unavailable").await?;
            Ok(None)
        }
        result => result,
    }
}

async fn dispatch(state: &AppState, db: &Database, row: &Link) -> AppResult<Option<Duration>> {
    if !live(db).await? {
        return Err(deferred());
    }
    if Utc::now() - row.created_at.to_chrono()
        >= chrono::TimeDelta::days(limits::REPLAY_DAYS) - chrono::TimeDelta::minutes(1)
    {
        store::close(db, row, "delivery_unknown").await?;
        return Ok(None);
    }
    let edge = row.communication.as_ref().ok_or_else(invalid)?;
    let thread = access::thread(db, row).await?;
    access::local(db, row, &thread).await?;
    if thread
        .active_turn
        .as_ref()
        .is_some_and(|t| t.turn_id == row.turn_id && t.stop_requested)
    {
        return Err(invalid());
    }
    let a = Access::load(state, row).await?;
    if a.info.stopped.is_some() {
        return Err(invalid());
    }
    let parent = if row.parent.is_some() {
        Some(access::parent(db, row).await?)
    } else {
        None
    };
    let generation = row.generation.to_string();
    let path = super::super::record::path("create", &generation);
    let context = RecordContext::new(guild_link::COLLECTION_NAME, &row.id, &row.user_id, &path)?;
    let clear = state
        .encryption_keys
        .decrypt_record(&row.sealed.as_ref().ok_or_else(invalid)?.bytes, &context)
        .await?;
    let text = serde_json::from_slice::<String>(&clear).map_err(|_| invalid())?;
    // Answers can follow an approval checkpoint into the continued run.
    // An unsent request must never borrow that run's new lease and fence.
    if digest(
        &json!([
            row.workspace_id,
            row.remote_id,
            row.generation,
            parent.as_ref().map(|r| &r.id),
            edge,
            text
        ])
        .to_string(),
    ) != row.digest
    {
        return Err(invalid());
    }
    let result = Box::pin(operation(db, &a, row, edge, &thread, parent.as_ref(), text)).await;
    let reason = match result {
        Err(AppError::ValidationError(_)) if matches!(edge, Communication::Part { .. }) => {
            "run_ended"
        }
        Err(e) => return Err(e),
        Ok(Ok(None)) => "sent",
        Ok(Ok(Some(ask))) => {
            if ask.work_item_id.as_ref().map(|id| id.as_str()) != edge.item()
                || ask.from != Actor::Agent(a.creator.clone())
            {
                return Err(invalid());
            }
            // Bind before the one reconciliation read. An answer racing the
            // POST is visible either there or to the signed push transaction.
            links(db)
                .update_one(
                    owned(row),
                    doc! {"$set":{"phase":"linked","ask_id":ask.id.as_str(),"sealed":null,
                    "lease_until":null,"due_at":DateTime::now(),"check_answer":true}},
                )
                .await?;
            return Ok(None);
        }
        Ok(Err(e)) => {
            let retry = a.directory.retry_after(&e);
            if let Some(parent) = parent
                && e.ends_run()
            {
                worker::lost(db, &parent).await?;
                store::close(db, row, "run_ended").await?;
                return Ok(None);
            }
            if let Some(wait) = retry {
                return Ok(Some(wait));
            }
            if matches!(edge, Communication::Part { .. })
                && matches!(&e, guild_client::Error::Refused(r)
                if r.problem.status == 409 && r.problem.code == guild_client::contract::error::ErrorCode::InvalidState)
            {
                "run_ended"
            } else if edge.question()
                && matches!(&e, guild_client::Error::Refused(r)
                if r.problem.status == 409 && r.problem.code == guild_client::contract::error::ErrorCode::InvalidState
                && r.problem.conflict.as_ref().and_then(|c|c.status.as_deref())==Some("paused"))
            {
                "agent_paused"
            } else if let Some(code) = super::super::refusals::remote(&e) {
                code
            } else if matches!(edge, Communication::Coordinator { .. }) && worker::denied(&e) {
                "coordinator_denied"
            } else {
                "delivery_refused"
            }
        }
    };
    if (matches!(reason, "limit_reached" | "agent_paused" | "run_ended")
        || super::super::refusals::message(reason).is_some())
        && row.epoch > 1
        && !edge.waiting()
    {
        // The tool already returned a pending receipt. Report a later refusal
        // through the exact turn or its transcript, never a new model turn.
        // A blocking question instead returns its refusal in synthesis.
        let key = digest(&format!("{}:limit", row.id));
        links(db).update_one(owned(row), doc! {"$set":{
            "phase":"linked","reason":reason,"terminal":true,"sealed":null,
            "lease_until":null,"due_at":DateTime::now(),
            "pending":[{"event":&key,"receipt":&key,"item":edge.item().unwrap_or_default(),
                        "kind":"limit","queued":false,"turn":null,"steering":false,"boundary_only":false}]
        }}).await?;
    } else {
        store::close(db, row, reason).await?;
    }
    Ok(None)
}
