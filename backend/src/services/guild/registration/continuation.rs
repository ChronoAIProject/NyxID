//! Renew the same organization publication under the share write fence.
//! Rotation invalidates old worker proofs, never the identity of the work.
use super::*;
use crate::models::{
    assistant_acknowledgement as ack, assistant_agent::AssistantAgent, guild_answer, guild_link,
    guild_review, guild_run, user_service,
};
use crate::services::{
    agent_operation_scope_service as scopes, assistant_service_execution as execution,
    proxy_authorization::CanonicalPath,
};
use bson::Document;

pub(super) async fn transfer(
    db: &Database,
    tx: &mut ClientSession,
    row: &Share,
    tools: Option<(Tools, &crate::crypto::aes::EncryptionKeys)>,
) -> AppResult<()> {
    let Some(remote) = &row.remote_id else {
        return Ok(());
    };
    let generation = row.generation + 1;
    let identity = doc! {"user_id":&row.user_id,"agent_id":&row.agent_id,
    "workspace_id":&row.workspace_id,"generation":row.generation};
    let mut filter = identity.clone();
    filter.extend(
        doc! {"runtime_id":&row.runtime_id,"owner_kind":"organization","remote_id":remote,
        "revoked":{"$ne":true},"phase":{"$ne":"ended"}},
    );
    let common = doc! {"generation":generation,"record_generation":{"$ifNull":["$record_generation","$generation"]},
    "epoch":{"$add":["$epoch",1_i64]},"lease_until":null,"due_at":"$$NOW","needs_confirmation":tools.is_none(),
    "provider_attempt":"$$REMOVE"};
    let runs = db.collection::<Document>(guild_run::COLLECTION_NAME);
    let mut fields = common.clone();
    // Preserve a settled result and any already sealed finish. A running
    // model may have acted, so resume its own thread via a fresh claim.
    let interrupt =
        doc! {"$and":[{"$eq":["$phase","running"]},{"$eq":[{"$ifNull":["$reason",null]},null]}]};
    fields.extend(doc!{
        "reason":{"$cond":[&interrupt,"authorization","$reason"]},
        "credit_wait":{"$cond":[&interrupt,true,"$credit_wait"]},
        "credit_reason":{"$cond":[&interrupt,"publication","$credit_reason"]},
        "credit_signal":{"$cond":[&interrupt,true,"$credit_signal"]},
        "due_at":{"$cond":[{"$and":[{"$eq":["$phase","waiting"]},
            {"$or":["$resume_sent",{"$and":[{"$not":["$answered"]},{"$not":["$credit_wait"]}]}]}]},"$due_at","$$NOW"]}
    });
    runs.update_many(
        filter.clone(),
        vec![doc! {"$set":fields}, super::super::worker::schedule()],
    )
    .session(&mut *tx)
    .await?;
    db.collection::<Document>(guild_answer::COLLECTION_NAME)
        .update_many(filter.clone(), vec![doc! {"$set":common}])
        .session(&mut *tx)
        .await?;
    // A submitted child can return to its parent. A queued outbound write
    // remains bound to the generation, turn and lease that authorized it.
    filter.extend(doc! {"phase":"linked","member_id":"","parent":{"$ne":null}});
    db.collection::<Document>(guild_link::COLLECTION_NAME)
        .update_many(filter, doc! {"$set":{"generation":generation}})
        .session(&mut *tx)
        .await?;
    // Bound work by live checkpoints, never by historical receipts.
    let reviews = db.collection::<guild_review::Review>(guild_review::COLLECTION_NAME);
    let mut live = identity;
    live.extend(
        doc! {"owner_kind":"organization","generation":generation,"remote_id":remote,
        "runtime_id":&row.runtime_id,"revoked":{"$ne":true},"phase":{"$ne":"ended"},
        "$or":[{"card":{"$type":"string"}},{"approved_call":{"$type":"string"}}]},
    );
    let mut cursor = runs
        .clone_with_type::<guild_run::Run>()
        .find(live)
        .session(&mut *tx)
        .await?;
    let agent = db
        .collection::<AssistantAgent>(AGENTS)
        .find_one(doc! {"_id":&row.agent_id,"user_id":&row.user_id})
        .session(&mut *tx)
        .await?
        .ok_or_else(absent)?;
    while let Some(job) = cursor.next(&mut *tx).await.transpose()? {
        let pending = job.card.as_deref();
        let carried = job
            .resumed_card
            .as_deref()
            .filter(|_| job.approved_call.is_some());
        for id in pending.into_iter().chain(carried) {
            let review = reviews
                .find_one(
                    doc! {"_id":id,"user_id":&row.user_id,"workspace_id":&row.workspace_id,
                    "agent_id":&row.agent_id,"generation":row.generation},
                )
                .session(&mut *tx)
                .await?;
            let allowed = match (&review, tools) {
                (_, None) => true,
                (Some(review), Some((tools, keys))) => {
                    granted(db, tx, &agent, &job, &review.id, tools, keys).await?
                }
                _ => false,
            };
            if !allowed {
                let expired=db.collection::<Document>(ack::COLLECTION_NAME).update_one(
                    doc!{"_id":id,"user_id":&row.user_id,"status":{"$in":["pending","allowed"]}},
                    doc!{"$set":{"status":"expired","expiry_reason":"stale"}}).session(&mut *tx).await?;
                if expired.modified_count == 1 {
                    reviews
                        .delete_one(doc! {"_id":id})
                        .session(&mut *tx)
                        .await?;
                    let mut fields = if pending == Some(id) {
                        doc! {"card":null,"answered":false,"pending_call":null,"credit_wait":true,
                        "credit_reason":"publication","credit_signal":true}
                    } else {
                        doc! {"approved_call":null,"resumed_card":null,"approval_receipt":null}
                    };
                    if pending.is_none() || pending == Some(id) {
                        fields.extend(doc! {"pending_arguments":null,"arguments_until":null});
                    }
                    fields.insert("due_at", "$$NOW");
                    runs.update_one(
                        doc! {"_id":&job.id},
                        vec![doc! {"$set":fields}, super::super::worker::schedule()],
                    )
                    .session(&mut *tx)
                    .await?;
                    continue;
                }
            }
            // An unused approval may already have crossed a funding pause.
            // Keep its original receipt paired with the live decision. Only
            // this historical row can prove that exact call at the next claim.
            if carried == Some(id)
                && let Some(receipt) = job.approval_receipt.as_ref().or(job.checkpoint.as_ref())
            {
                runs.update_one(
                    doc! {"_id":receipt,"user_id":&row.user_id,"agent_id":&row.agent_id,
                    "workspace_id":&row.workspace_id,"runtime_id":&row.runtime_id,
                    "owner_kind":"organization","generation":row.generation,"remote_id":remote,
                    "item":&job.item,"conversation_id":&job.conversation_id,
                    "phase":"ended","reason":"continued","card":id,"answered":true,
                    "pending_call":&job.approved_call,"revoked":{"$ne":true}},
                    vec![doc! {"$set":{"generation":generation,
                    "record_generation":{"$ifNull":["$record_generation","$generation"]}}}],
                )
                .session(&mut *tx)
                .await?;
            }
            reviews
                .update_one(
                    doc! {"_id":id,"generation":row.generation},
                    vec![doc! {"$set":{"generation":generation,
                    "record_generation":{"$ifNull":["$record_generation","$generation"]}}}],
                )
                .session(&mut *tx)
                .await?;
        }
    }
    Ok(())
}

async fn granted(
    db: &Database,
    tx: &mut ClientSession,
    agent: &AssistantAgent,
    run: &guild_run::Run,
    id: &str,
    tools: Tools,
    keys: &crate::crypto::aes::EncryptionKeys,
) -> AppResult<bool> {
    let Some(card) = db
        .collection::<Document>(ack::COLLECTION_NAME)
        .find_one(doc! {"_id":id,"user_id":&agent.user_id})
        .session(&mut *tx)
        .await?
    else {
        return Ok(false);
    };
    let Some(request) =
        super::super::worker::authorization::arguments::request_data(keys, run, id).await?
    else {
        return Ok(false);
    };
    if card.get_str("tool_name") == Ok("nyxid__guild_ask_person") {
        return Ok(tools == Tools::ReadAndCreate
            || capability_ready(db, super::super::HOLDER_QUESTION_READINESS).await?);
    }
    if card.get_str("tool_name") != Ok("nyxid.service_execution") {
        if card
            .get_document("confirmation")
            .is_ok_and(|c| c.get_document("workspace_message").is_ok())
        {
            return Ok(tools == Tools::ReadAndCreate);
        }
        return Ok(service_granted(&request, &agent.grants.service_ids));
    }
    let data = &request["service"];
    let Some(connection) = data["connection"].as_str() else {
        return Ok(false);
    };
    if !agent.grants.service_ids.iter().any(|id| id == connection) {
        return Ok(false);
    }
    let Some(service) = db
        .collection::<Document>(user_service::COLLECTION_NAME)
        .find_one(
            doc! {"_id":connection,"user_id":&agent.user_id,"is_active":true,"deleted_at":null},
        )
        .session(&mut *tx)
        .await?
    else {
        return Ok(false);
    };
    let catalog = service.get_str("catalog_service_id").ok();
    let Some(binding) = execution::workspace_connection(db, &agent.user_id, connection).await?
    else {
        return Ok(false);
    };
    if data["binding"] != binding {
        return Ok(false);
    }
    let op = &data["operation"];
    let (Some(method), Some(path)) = (
        op["method"].as_str(),
        op["path"]
            .as_str()
            .and_then(|p| CanonicalPath::from_mcp_built(p).ok()),
    ) else {
        return Ok(false);
    };
    let endpoint = op["endpoint_id"].as_str();
    Ok(scopes::authorize(
        &agent.operation_scopes,
        connection,
        catalog,
        endpoint,
        method,
        &path,
        false,
        false,
    )
    .is_ok()
        && scopes::check_inputs(
            &agent.operation_scopes,
            connection,
            catalog,
            endpoint,
            method,
            &path,
            op["query"].as_str(),
            data["body"].as_str().unwrap_or_default().as_bytes(),
            data["content_type"].as_str(),
        )
        .is_ok())
}

fn service_granted(request: &serde_json::Value, services: &[String]) -> bool {
    request["arguments"]["service_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty() && services.iter().any(|s| s == id))
}

#[test]
fn a_service_card_needs_the_exact_connection_after_republication() {
    let allowed = ["first".to_string()];
    assert!(!service_granted(
        &serde_json::json!({"arguments":{}}),
        &allowed
    ));
    for (id, expected) in [("first", true), ("other", false), ("", false)] {
        assert_eq!(
            service_granted(
                &serde_json::json!({"arguments":{"service_id":id}}),
                &allowed
            ),
            expected
        );
    }
}
