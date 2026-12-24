//! Observational reconciliation of CMA's terminal primary-answer receipt.
use crate::services::job_health::mongo::DbJob;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        accepted_answer::{AcceptedAnswer, AnswerIdentity},
        api_key,
        nyxbot_channel::{
            COLLECTION_NAME as CHANNELS, EVENTS_COLLECTION_NAME as EVENTS, NyxbotChannel,
        },
    },
    services::{
        key_service, nyxbot_channel_key, nyxbot_gateway_service as gateway, transaction_service,
    },
};
use bson::{Document, doc};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use mongodb::{Database, options::ReturnDocument};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Claim {
    #[serde(rename = "_id")]
    event: String,
    channel_id: String,
    user_id: String,
    event_id: String,
    accepted_answer: AcceptedAnswer,
}

#[derive(Deserialize)]
struct Receipt {
    answer: AnswerIdentity,
    result: ResultFields,
}

#[derive(Deserialize)]
struct ResultFields {
    delivery_id: String,
    settled_at: i64,
    dispatch: String,
    outcome: String,
    reason: String,
}

enum Read {
    Retry,
    Stop,
    Terminal(Document),
}

fn classify(status: u16, body: Value, expected: &AnswerIdentity) -> Read {
    if status != 200 {
        return match (status, body["detail"].as_str()) {
            (404, Some("answer_receipt_absent")) | (408 | 429 | 500..=599, _) => Read::Retry,
            _ => Read::Stop,
        };
    }
    let Ok(Receipt { answer, result }) = serde_json::from_value(body) else {
        return Read::Stop;
    };
    let Some(settled) = DateTime::from_timestamp(result.settled_at, 0) else {
        return Read::Stop;
    };
    if answer != *expected || result.delivery_id.is_empty() || result.settled_at <= 0 {
        return Read::Stop;
    }
    let valid = matches!(
        (
            result.dispatch.as_str(),
            result.outcome.as_str(),
            result.reason.as_str()
        ),
        ("attempted", "confirmed", "platform_confirmed")
            | ("not_dispatched", "rejected", "refused_before_dispatch")
            | ("attempted", "rejected", "platform_refused")
            | ("attempted", "unknown", "partial_delivery")
            | (
                "not_dispatched" | "attempted" | "indeterminate",
                "unknown",
                "delivery_unconfirmed"
            )
    );
    if !valid {
        return Read::Stop;
    }
    Read::Terminal(
        doc! {"dispatch":result.dispatch,"outcome":result.outcome,"reason":result.reason,
        "settled_at":bson::DateTime::from_chrono(settled),
        "delivery_digest":crate::crypto::token::hash_token(&result.delivery_id)},
    )
}

fn channel_filter(claim: &Claim) -> Document {
    let accepted = &claim.accepted_answer;
    doc! {"_id":&claim.channel_id,"user_id":&claim.user_id,"transport":"gateway","status":"active",
    "gateway_channel_id":&accepted.answer.channel_id,"binding_id":&accepted.answer.binding_id,
    "agent_api_key_id":&accepted.agent_key_id,"pending_agent_api_key_id":null,"gateway_setup_release_id":null,
    "$or":[{"gateway_source":null},{"gateway_native_phase":"ready"}]}
}

async fn read(state: &AppState, claim: &Claim, filter: &Document) -> AppResult<bool> {
    let accepted = &claim.accepted_answer;
    if claim.event_id != accepted.answer.event_id || accepted.expires_at <= Utc::now() {
        return Ok(false);
    }
    let Some(channel) = state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(channel_filter(claim))
        .await?
    else {
        return Ok(false);
    };
    use super::org_channel_service::OrgAccess;
    match super::nyxbot_channel_setup_service::org_access_with(state, &channel, None).await? {
        OrgAccess::Lost => return Ok(false),
        OrgAccess::Unavailable => return Ok(true),
        OrgAccess::Holds => {}
    }
    let Some(key) = nyxbot_channel_key::open(&state.encryption_keys, &channel).await? else {
        return Ok(false);
    };
    let (owner, key_row, child) = key_service::observe_api_key(&state.db, &key).await?;
    if owner != claim.user_id || key_row.id != accepted.agent_key_id || child.is_some() {
        return Ok(false);
    }
    let response = gateway::gateway_call(
        state,
        reqwest::Method::POST,
        "/accepted-answer-receipts/lookup",
        &key,
        Some(&serde_json::json!(accepted.answer)),
        None,
    )
    .await?;
    let observation = classify(response.status, response.body, &accepted.answer);
    if let Read::Terminal(result) = observation {
        #[cfg(test)]
        super::durable_wake_tests::after("accepted_answer_observed").await;
        apply(&state.db, claim, filter, result, &key_row.key_hash).await?;
        return Ok(false);
    }
    Ok(matches!(observation, Read::Retry))
}

async fn apply(
    db: &Database,
    claim: &Claim,
    filter: &Document,
    result: Document,
    key_hash: &str,
) -> AppResult<()> {
    let ctx = (
        db.clone(),
        channel_filter(claim),
        claim.user_id.clone(),
        claim.accepted_answer.agent_key_id.clone(),
        key_hash.to_owned(),
        filter.clone(),
        result,
    );
    transaction_service::run_db_only(db, &ctx, |tx, (db, channel, owner, key, key_hash, filter, result)| {
        Box::pin(async move {
            let changed = db.collection::<Document>(EVENTS).update_one(filter.clone(),
                doc! {"$set":{"accepted_answer.result":result},"$unset":{"accepted_answer.due":"","accepted_answer.claim":""}})
                .session(&mut *tx).await?;
            if changed.modified_count == 0 {
                return Ok(());
            }
            let revoked = || AppError::Forbidden("Answer receipt authority changed".into());
            let channel = db.collection::<NyxbotChannel>(CHANNELS)
                .find_one_and_update(channel.clone(), doc! {"$inc":{"answer_receipt_revision":1_i64}})
                .session(&mut *tx).await?.ok_or_else(revoked)?;
            let bot_owner = channel.bot_owner_id.as_deref().unwrap_or(owner);
            super::platform_bot_authority::fence_personal_routes(db,&channel.channel_bot_id,bot_owner,tx).await?;
            if channel.org_specialist.is_some() {
                super::org_channel_service::fence_binding_authority(db,tx,&channel,owner,false).await?;
            } else if bot_owner != owner {
                let membership = db.collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
                    .update_one(doc! {"org_user_id":bot_owner,"member_user_id":owner,"role":"admin","revoked_at":null},
                        doc! {"$inc":{"answer_receipt_revision":1_i64}}).session(&mut *tx).await?;
                if membership.matched_count != 1 { return Err(revoked()); }
            }
            for (collection, predicate) in [
                (api_key::COLLECTION_NAME, doc! {"_id":key,"user_id":owner,"key_hash":key_hash,"is_active":true,
                    "$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::now()}}]}),
                (crate::models::user::COLLECTION_NAME,doc! {"_id":owner,"is_active":true,"platform_personal_deleting":{"$ne":true}}),
            ] {
                let live = db.collection::<Document>(collection)
                    .update_one(predicate,doc! {"$inc":{"answer_receipt_revision":1_i64}}).session(&mut *tx).await?;
                if live.matched_count != 1 { return Err(revoked()); }
            }
            Ok(())
        })
    }).await
}

pub(crate) async fn reconcile(state: &AppState, event: &str) -> AppResult<()> {
    let events = state.db.collection::<Document>(EVENTS);
    let token = uuid::Uuid::new_v4().to_string();
    let claimed = events.find_one_and_update(doc! {"_id":event,"accepted_answer.due":{"$type":"date"},
        "accepted_answer.result":null,"$expr":{"$and":[{"$lte":["$accepted_answer.due","$$NOW"]},
        {"$gt":["$accepted_answer.expires_at","$$NOW"]}]}},
        vec![doc! {"$set":{"accepted_answer.claim":&token,"accepted_answer.due":{"$add":["$$NOW",60_000]},
            "accepted_answer.attempts":{"$min":[5,{"$add":[{"$ifNull":["$accepted_answer.attempts",0]},1]}]}}}])
        .projection(doc! {"_id":1,"event_id":1,"channel_id":1,"user_id":1,"accepted_answer":1})
        .return_document(ReturnDocument::After).await?;
    let Some(row) = claimed else {
        return Ok(());
    };
    let attempts = row
        .get_document("accepted_answer")
        .and_then(|a| a.get_i32("attempts"))
        .unwrap_or(5);
    let claim: Claim = bson::from_document(row)
        .map_err(|_| AppError::Internal("Invalid answer receipt identity".into()))?;
    let mut filter = doc! {"_id":&claim.event,"event_id":&claim.event_id,"channel_id":&claim.channel_id,"user_id":&claim.user_id,
    "accepted_answer.claim":token,"accepted_answer.result":null,
    "accepted_answer.answer":bson::to_document(&claim.accepted_answer.answer).map_err(|_|AppError::Internal("Invalid answer receipt identity".into()))?,
    "accepted_answer.expires_at":{"$gt":bson::DateTime::now()}};
    filter.insert(
        "$expr",
        doc! {"$gt":["$accepted_answer.expires_at","$$NOW"]},
    );
    let retry = match read(state, &claim, &filter).await {
        Ok(read) => read,
        Err(AppError::Unauthorized(_) | AppError::Forbidden(_) | AppError::NotFound(_)) => false,
        Err(_) => true,
    };
    if retry {
        let seconds = match attempts {
            1 => 15,
            2 => 30,
            3 => 60,
            4 => 120,
            _ => 300,
        };
        events
            .update_one(
                filter,
                vec![
                    doc! {"$set":{"accepted_answer.due":{
                    "$min":["$accepted_answer.expires_at",{"$add":["$$NOW", seconds * 1000]}]}}},
                    doc! {"$unset":"accepted_answer.claim"},
                ],
            )
            .await?;
    } else {
        events
            .update_one(
                filter,
                doc! {"$unset":{"accepted_answer.due":"","accepted_answer.claim":""}},
            )
            .await?;
    }
    Ok(())
}

pub(crate) fn spawn_sweep(state: AppState) {
    let shutdown = state.shutdown.clone();
    shutdown.spawn_recurring(DbJob::LateDelivery, async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while let Some(_work) = state.shutdown.tick(&mut interval).await {
            if sweep(&state).await.is_err() {
                tracing::warn!("Primary answer receipt sweep deferred");
            }
        }
    });
}

fn due_filter(now: bson::DateTime) -> Document {
    doc! {
        "accepted_answer.due": {"$type": "date", "$lte": now},
        "accepted_answer.expires_at": {"$gt": now},
    }
}

async fn sweep(state: &AppState) -> AppResult<()> {
    let rows = state
        .db
        .collection::<Document>(EVENTS)
        .find(due_filter(bson::DateTime::now()))
        .projection(doc! {"_id":1})
        .sort(doc! {"accepted_answer.due":1})
        .limit(32)
        .await?;
    rows.for_each_concurrent(4, |row| async move {
        let Some(_work) = state.shutdown.background() else {
            return;
        };
        if let Ok(row) = row
            && let Ok(id) = row.get_str("_id")
            && reconcile(state, id).await.is_err()
        {
            tracing::warn!("Primary answer receipt check deferred");
        }
    })
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn accepted_answer_sweep_uses_partial_due_index() {
        let db =
            crate::test_utils::connect_transaction_test_database("answer_receipt_due_plan").await;
        Box::pin(crate::db::ensure_indexes(&db)).await.unwrap();
        let now = bson::DateTime::now();
        let future = bson::DateTime::from_millis(now.timestamp_millis() + 60_000);
        let events = db.collection::<Document>(EVENTS);
        // Legacy, terminal and future events outnumber the only eligible answer.
        let mut rows: Vec<_> = (0..256).map(|_| doc! {}).collect();
        rows.extend([
            doc! {"accepted_answer": {"result": {"outcome": "confirmed"}}},
            doc! {"accepted_answer": {"due": future, "expires_at": future}},
            doc! {"accepted_answer": {"due": now, "expires_at": now}},
            doc! {"accepted_answer": {"due": now, "expires_at": future}},
        ]);
        events.insert_many(rows).await.unwrap();
        let explain = db.run_command(doc! {
            "explain": {"find": EVENTS, "filter": due_filter(now), "sort": {"accepted_answer.due": 1},
                        "projection": {"_id": 1}, "limit": 32}, "verbosity": "executionStats"
        }).await.unwrap();
        let plan = explain
            .get_document("queryPlanner")
            .unwrap()
            .get_document("winningPlan")
            .unwrap();
        let plan = serde_json::to_string(plan).unwrap();
        assert!(
            plan.contains("IXSCAN") && plan.contains("nyxbot_events_accepted_answer_due_v1"),
            "{plan}"
        );
        assert!(
            !plan.contains("\"SORT\"") && !plan.contains("COLLSCAN"),
            "{plan}"
        );
        let stats = explain.get_document("executionStats").unwrap();
        assert_eq!(stats.get_i32("nReturned"), Ok(1));
        assert_eq!(stats.get_i32("totalDocsExamined"), Ok(2));
        db.drop().await.unwrap();
    }

    #[test]
    fn accepted_answer_lookup_checks_every_identity_field_and_result() {
        let expected = AnswerIdentity {
            channel_id: "c".into(),
            binding_id: "b".into(),
            event_id: "e".into(),
            response_id: "r".into(),
            item_id: "i".into(),
        };
        for (dispatch, outcome, reason) in [
            ("attempted", "confirmed", "platform_confirmed"),
            ("not_dispatched", "rejected", "refused_before_dispatch"),
            ("attempted", "rejected", "platform_refused"),
            ("attempted", "unknown", "partial_delivery"),
            ("indeterminate", "unknown", "delivery_unconfirmed"),
        ] {
            let body = json!({"answer":expected,"result":{"delivery_id":"private-id","settled_at":42,"dispatch":dispatch,"outcome":outcome,"reason":reason}});
            let Read::Terminal(fact) = classify(200, body.clone(), &expected) else {
                panic!("missing receipt")
            };
            assert_eq!(fact.get_str("reason"), Ok(reason));
            for key in [
                "channel_id",
                "binding_id",
                "event_id",
                "response_id",
                "item_id",
            ] {
                let mut other = body.clone();
                other["answer"][key] = json!("wrong");
                assert!(matches!(classify(200, other, &expected), Read::Stop));
            }
            for key in ["dispatch", "outcome", "reason", "delivery_id", "settled_at"] {
                let mut other = body.clone();
                other["result"][key] = json!("");
                assert!(matches!(classify(200, other, &expected), Read::Stop));
            }
            let mut other = body;
            other["result"]["dispatch"] = json!("indeterminate");
            assert_eq!(
                matches!(classify(200, other, &expected), Read::Terminal(_)),
                reason == "delivery_unconfirmed"
            );
        }
        for (status, detail, retry) in [
            (404, "answer_receipt_absent", true),
            (503, "answer_receipt_unavailable", true),
            (502, "", true),
            (404, "other", false),
            (410, "answer_receipt_expired", false),
            (403, "answer_receipt_revoked", false),
            (409, "answer_receipt_conflict", false),
            (400, "answer_receipt_invalid", false),
        ] {
            assert_eq!(
                matches!(
                    classify(status, json!({"detail":detail}), &expected),
                    Read::Retry
                ),
                retry
            );
        }
    }
}
