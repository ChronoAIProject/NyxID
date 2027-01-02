use super::*;
use crate::{
    crypto::aes::RecordContext,
    models::workspace_request::{Approval, COLLECTION_NAME, State},
    mw::auth::{AuthMethod, AuthUser, PROXY_SCOPE},
    services::{
        assistant_continuation::canonical_digest,
        assistant_links::AssistantPage,
        assistant_team_service as team,
        assistant_workspaces::{self as workspaces, operations},
        audit_service, erasure_admission,
        guild::record,
        transaction_service,
    },
};
use chrono::Duration;
use guild_client::contract::{
    common::Revision,
    ids::{AgentId, DepartmentId, RuntimeId, TriggerId, WorkspaceId},
};
use mongodb::ClientSession;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use zeroize::Zeroizing;

mod input;
use input::{RuntimeRef, Target};
mod review;
mod schedule;
pub(crate) mod sharing;
pub(crate) use review::{Decision, page};
mod send;
pub(crate) use send::{confirmed, roles, sweep};
mod confirmation;
pub(crate) use confirmation::{Details, PURPOSE, read_details};
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::specialist::Sharing;

pub(crate) const READY: &str = "assistant:workspace-requests-v1";
pub(crate) const EXPANDED_READY: &str = "assistant:workspace-requests-expanded-v1";
const RETENTION: Duration = Duration::days(7);

const APPROVAL_EXPIRED: &str = "approval_expired";

fn finish(row: &mut Approval, state: State, at: chrono::DateTime<Utc>) {
    row.state = state;
    row.due_at = None;
    let purge = bson::DateTime::from_chrono(at + RETENTION);
    row.expires_at = purge.to_chrono();
    row.purge_at = Some(purge);
}

fn set_deadline(row: &mut Approval, deadline: chrono::DateTime<Utc>) {
    row.expires_at = bson::DateTime::from_chrono(deadline).to_chrono();
    row.purge_at = Some(bson::DateTime::from_chrono(deadline + RETENTION));
}

// Project the first unresolved entry's sealed deadline onto the sweep and TTL indexes.
// A successful replay never extends the approval for starting the next entry.
fn refresh_sending(row: &mut Approval, data: &mut Payload, now: i64) -> Result<bool> {
    let next = data
        .entries
        .iter_mut()
        .find(|e| !matches!(e.outcome, Outcome::Sent { .. }))
        .ok_or(Error::Changed)?;
    let until = match next.outcome {
        Outcome::NotSent => data.start_until.ok_or(Error::Changed)?,
        Outcome::InProgress { until } => until,
        _ => return Err(Error::Changed),
    };
    let deadline = bson::DateTime::from_millis(until).to_chrono();
    if now < until {
        set_deadline(row, deadline);
        return Ok(false);
    }
    let reason = if matches!(next.outcome, Outcome::InProgress { .. }) {
        next.outcome = Outcome::Unknown;
        next.outcome.status()
    } else {
        APPROVAL_EXPIRED
    };
    data.reason_code = Some(reason.into());
    finish(row, State::Failed, deadline);
    Ok(true)
}

#[derive(Serialize, Deserialize)]
struct Requester {
    kind: String,
    id: String,
    name: String,
}

#[derive(Serialize, Deserialize)]
struct Payload {
    requester: Requester,
    return_to: Option<String>,
    deployment: String,
    entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sharing: Option<sharing::Request>,
    start_until: Option<i64>,
    reason_code: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    target: Target,
    body: String,
    review: Value,
    outcome: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    NotSent,
    InProgress {
        until: i64,
    },
    Sent {
        answer: Value,
        secret_until: Option<i64>,
    },
    Refused {
        error: String,
    },
    #[serde(rename = "outcome_unknown")]
    Unknown,
}

impl Outcome {
    fn status(&self) -> &'static str {
        match self {
            Self::NotSent => "not_sent",
            Self::InProgress { .. } => "in_progress",
            Self::Sent { .. } => "sent",
            Self::Refused { .. } => "refused",
            Self::Unknown => "outcome_unknown",
        }
    }
}

fn deployment(state: &AppState) -> Result<String> {
    let cfg = state.workspaces.as_ref().ok_or(Error::Missing)?;
    let client = cfg.request_client.as_ref().ok_or(Error::Missing)?;
    Ok(canonical_digest(&json!([cfg.base, client])))
}

async fn active(state: &AppState, owner: &str) -> Result<()> {
    deployment(state)?;
    plans::active(state, owner, Some(flags::WORKSPACE_REQUESTS_FLAG_KEY)).await?;
    security_readiness_service::require_serving(&state.db, READY).await?;
    Ok(())
}

async fn caller(state: &AppState, auth: &AuthUser) -> Result<Requester> {
    let owner = auth.user_id.to_string();
    active(state, &owner).await?;
    if !auth.has_scope(PROXY_SCOPE) || auth.acting_client_id.is_some() {
        return Err(Error::Refused);
    }
    match (&auth.auth_method, &auth.api_key_id, &auth.oauth_client_id) {
        (AuthMethod::ApiKey, Some(id), None) if auth.org_agent_access.is_none() => {
            let key = inventory::connected(&state.db, &owner)
                .await?
                .remove(id)
                .filter(|k| k.agent_key())
                .ok_or(Error::Refused)?;
            let name = if schema::visible_name(&key.name, 100) {
                key.name
            } else {
                "Agent key".to_owned()
            };
            Ok(Requester {
                kind: "agent_key".into(),
                id: id.clone(),
                name,
            })
        }
        (AuthMethod::AccessToken, None, client) => {
            let name = plans::app_name(&state.db, client.as_deref()).await?;
            Ok(Requester {
                kind: if client.is_some() { "app" } else { "nyxid" }.into(),
                id: client.clone().unwrap_or_else(|| "nyxid".into()),
                name,
            })
        }
        _ => Err(Error::Refused),
    }
}

impl Requester {
    fn client(&self) -> String {
        canonical_digest(&json!([self.kind, self.id]))
    }
}

async fn seal(state: &AppState, row: &mut Approval, data: &Payload) -> Result<()> {
    row.generation += 1;
    row.secret_until = data
        .entries
        .iter()
        .filter_map(|e| match &e.outcome {
            Outcome::Sent {
                secret_until: Some(t),
                answer,
            } if secret_present(answer) => Some(bson::DateTime::from_millis(*t)),
            _ => None,
        })
        .min();
    let plain = Zeroizing::new(serde_json::to_vec(data).map_err(|_| Error::Invalid)?);
    let path = row.generation.to_string();
    let parts = record::path(record::request_purpose(row.state), &path);
    let context = RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &parts)?;
    row.sealed.bytes = state
        .encryption_keys
        .encrypt_record(&plain, &context)
        .await?;
    Ok(())
}

async fn open(state: &AppState, row: &Approval) -> Result<Payload> {
    let data = unseal(state, row).await?;
    let mut expected = deployment(state)?;
    if data.sharing.is_some() {
        expected = sharing::deployment(&expected);
    }
    if data.deployment != expected {
        return Err(Error::Missing);
    }
    Ok(data)
}

async fn unseal(state: &AppState, row: &Approval) -> Result<Payload> {
    let generation = row.generation.to_string();
    let parts = record::path(record::request_purpose(row.state), &generation);
    let context = RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &parts)?;
    let plain = state
        .encryption_keys
        .decrypt_record(&row.sealed.bytes, &context)
        .await?;
    let data: Payload = serde_json::from_slice(&plain).map_err(|_| Error::Unavailable)?;
    if data.requester.client() != row.client {
        return Err(Error::Missing);
    }
    Ok(data)
}

async fn load(state: &AppState, owner: &str, id: &str, client: Option<&str>) -> Result<Approval> {
    let mut filter = doc! {"_id":id,"user_id":owner};
    if let Some(client) = client {
        filter.insert("client", client);
    }
    let rows = state.db.collection::<Approval>(COLLECTION_NAME);
    for _ in 0..4 {
        let mut row = rows.find_one(filter.clone()).await?.ok_or(Error::Missing)?;
        let now = bson::DateTime::now();
        if row.purge_at.is_some_and(|t| t <= now) {
            return Err(Error::Missing);
        }
        if row.expires_at > now.to_chrono() || row.state == State::Expired {
            if row.state == State::Sending && row.due_at.is_none() {
                let mut data = unseal(state, &row).await?;
                if let Some(request) = &data.sharing
                    && !sharing::pending(&state.db, &row, request).await?
                {
                    data.reason_code = Some("superseded".into());
                    finish(&mut row, State::Failed, now.to_chrono());
                    match save(state, &mut row, &data, None).await {
                        Err(Error::Conflict) => continue,
                        result => result?,
                    }
                }
            }
            return Ok(row);
        }
        match row.state {
            State::Waiting => {
                let updated = rows
                    .find_one_and_update(
                        doc! { "_id": id, "user_id": owner, "state": "waiting",
                        "expires_at": {"$lte": now} },
                        doc! {"$set":{"state":"expired"}},
                    )
                    .return_document(mongodb::options::ReturnDocument::After)
                    .await?;
                if let Some(row) = updated {
                    return Ok(row);
                }
            }
            State::Sending => {
                // Expiry needs neither a working deployment nor an active owner.
                let mut data = unseal(state, &row).await?;
                if let Some(request) = &data.sharing {
                    let deadline = row.expires_at;
                    let reason = if sharing::pending(&state.db, &row, request).await? {
                        request.expiry_reason()
                    } else {
                        "superseded"
                    };
                    data.reason_code = Some(reason.into());
                    finish(&mut row, State::Failed, deadline);
                } else {
                    refresh_sending(&mut row, &mut data, now.timestamp_millis())?;
                }
                match save(state, &mut row, &data, None).await {
                    Err(Error::Conflict) => continue,
                    result => result?,
                }
                if row.purge_at.is_some_and(|t| t <= bson::DateTime::now()) {
                    return Err(Error::Missing);
                }
                return Ok(row);
            }
            _ => return Err(Error::Missing),
        }
    }
    Err(Error::Conflict)
}

async fn audit(
    tx: &mut ClientSession,
    db: &Database,
    row: &Approval,
    data: &Payload,
    event: &str,
) -> AppResult<()> {
    let requester = &data.requester;
    let actor = audit_service::AuditActor {
        user_id: row.user_id.clone(),
        ip_address: None,
        user_agent: None,
        api_key_id: (row.state == State::Waiting && requester.kind == "agent_key")
            .then(|| requester.id.clone()),
        api_key_name: None,
    };
    let key = audit_service::audit_chain_hmac_key().ok_or_else(workspaces::refused)?;
    let mut targets = data
        .entries
        .iter()
        .map(|entry| {
            let mut target = json!(entry.target);
            if let Some(external) = target["runtime_id"].get("external_id") {
                target["runtime_id"] = entry.review["runtime"]
                    .get("id")
                    .cloned()
                    .unwrap_or_else(|| json!({"external_id_digest":canonical_digest(external)}));
            }
            target
        })
        .collect::<Vec<_>>();
    if let Some(request) = &data.sharing {
        targets.push(request.audit_target());
    }
    let mut details = json!({
        "request_id":row.id, "requester_kind":requester.kind,
        "requester_id":requester.id, "targets":targets
    });
    if matches!(row.state, State::Sending | State::Declined) {
        details["decided_by"] = json!(row.user_id);
    }
    audit_service::log_actor_event_in_session(db, tx, key, &actor, event, details).await
}

async fn save(
    state: &AppState,
    row: &mut Approval,
    data: &Payload,
    decision: Option<(Person, &'static str)>,
) -> Result<()> {
    let mut filter =
        doc! {"_id":&row.id,"user_id":&row.user_id,"generation":row.generation,"epoch":row.epoch};
    seal(state, row, data).await?;
    let db = &state.db;
    let changed = if let Some((person, event)) = decision {
        filter.insert("state", "waiting");
        let inputs = (db, &*row, data, &filter, person, event);
        transaction_service::run_db_only(
            db,
            &inputs,
            |tx, &(db, row, data, filter, person, event)| {
                Box::pin(async move {
                    store::recheck(tx, db, &row.user_id, Actor::Human(person)).await?;
                    let mut guard = filter.clone();
                    guard.insert("expires_at", doc! {"$gt":bson::DateTime::now()});
                    let result = db
                        .collection::<Approval>(COLLECTION_NAME)
                        .replace_one(guard, row)
                        .session(&mut *tx)
                        .await?;
                    if result.matched_count == 1 {
                        audit(tx, db, row, data, event).await?;
                    }
                    Ok(result.matched_count)
                })
            },
        )
        .await?
    } else {
        transaction_service::durable_database(db)
            .collection::<Approval>(COLLECTION_NAME)
            .replace_one(filter, &*row)
            .await?
            .matched_count
    };
    if changed == 0 {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(crate) async fn post(
    state: &AppState,
    auth: &AuthUser,
    key: Option<&str>,
    raw: Option<&RawValue>,
) -> Result<Value> {
    let mut requester = caller(state, auth).await?;
    let owner = auth.user_id.to_string();
    let key = canonical_digest(&json!(plans::valid_key(key)?));
    let client = requester.client();
    let lookup = doc! {"user_id":&owner,"client":&client,"key":&key};
    let db = &state.db;
    let rows = db.collection::<Approval>(COLLECTION_NAME);
    let prior = rows.find_one(lookup.clone()).await?;
    let invalid = || {
        if prior.is_some() {
            Error::Conflict
        } else {
            Error::Invalid
        }
    };
    let raw = raw.ok_or_else(invalid)?.get();
    let value = crate::unique_json::from_slice(raw.as_bytes()).map_err(|_| invalid())?;
    let digest = canonical_digest(&value);
    if let Some(row) = prior {
        if row.digest != digest {
            return Err(Error::Conflict);
        }
        let saved = load(state, &owner, &row.id, Some(&client)).await?;
        let data = open(state, &saved).await?;
        return Ok(receipt(state, &saved, &data));
    }
    let decoded = value.to_string();
    if !value.is_object() {
        return Err(Error::Invalid);
    }
    if team::looks_secret(&decoded) || decoded.contains("whsec_") {
        return Err(schema::issue("requests", "invalid_value"));
    }
    if value.get("return_to").is_some_and(|uri| {
        uri.as_str()
            .is_none_or(|s| s.is_empty() || !schema::valid_department_text(s, 2048))
    }) {
        return Err(schema::issue("return_to", "invalid_value"));
    }
    let submission: input::Submission =
        serde_json::from_value(value).map_err(|_| Error::Invalid)?;
    if let Some(uri) = &submission.return_to {
        let id = auth.oauth_client_id.as_deref().ok_or(Error::Refused)?;
        plans::registered(db, id, uri).await?;
    }
    let mut deployment = deployment(state)?;
    let (entries, sharing) = if submission.requests.iter().any(sharing::operation) {
        if requester.kind != "app" {
            return Err(Error::Refused);
        }
        let limit = crate::mw::rate_limit::PerKeyRateLimiter::with_db(
            db.clone(),
            "workspace_specialist_request",
            30,
            60,
        );
        if !limit.check_shared(&format!("{owner}:{client}")).await? {
            return Err(Error::Busy);
        }
        deployment = sharing::deployment(&deployment);
        (
            Vec::new(),
            Some(
                Box::pin(sharing::prepare(
                    state,
                    &owner,
                    &requester,
                    submission.requests,
                ))
                .await?,
            ),
        )
    } else {
        if requester.kind == "app" && requester.name.is_empty() {
            requester.name = "A connected app".into();
        }
        (
            input::entries(state, &owner, submission.requests).await?,
            None,
        )
    };
    let data = Payload {
        requester,
        return_to: submission.return_to,
        entries,
        sharing,
        deployment,
        start_until: None,
        reason_code: None,
    };
    let created_at = bson::DateTime::now().to_chrono();
    let expires_at = created_at + Duration::hours(24);
    let mut row = Approval {
        id: Uuid::new_v4().to_string(),
        user_id: owner,
        client,
        key,
        digest,
        state: State::Waiting,
        generation: 0,
        epoch: 0,
        created_at,
        expires_at,
        due_at: None,
        secret_until: None,
        purge_at: Some(bson::DateTime::from_chrono(expires_at + RETENTION)),
        sealed: bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: vec![],
        },
    };
    seal(state, &mut row, &data).await?;
    let inputs = (db, &row, &data, &lookup);
    let saved = transaction_service::run_db_only(db, &inputs, |tx, &(db, row, data, lookup)| {
        Box::pin(async move {
            let owner = &row.user_id;
            erasure_admission::fence_in_session(db, owner, tx).await?;
            let rows = db.collection::<Approval>(COLLECTION_NAME);
            if let Some(old) = rows.find_one(lookup.clone()).session(&mut *tx).await? {
                return Ok(Some(old));
            }
            let waiting = doc! {
                "user_id": owner, "client": &row.client, "state": "waiting",
                "expires_at": {"$gt": bson::DateTime::now()}
            };
            if !plans::room_for(db, tx, COLLECTION_NAME, doc! {"user_id":owner}, waiting).await? {
                return Ok(None);
            }
            rows.insert_one(row).session(&mut *tx).await?;
            audit(tx, db, row, data, "workspace_request_received").await?;
            Ok(Some(row.clone()))
        })
    })
    .await?
    .ok_or(Error::Busy)?;
    if saved.digest != row.digest {
        return Err(Error::Conflict);
    }
    if saved.id != row.id {
        let data = open(state, &saved).await?;
        return Ok(receipt(state, &saved, &data));
    }
    Ok(receipt(state, &saved, &data))
}

fn receipt(state: &AppState, row: &Approval, data: &Payload) -> Value {
    let url = AssistantPage::WorkspaceRequest { id: &row.id }.url(&state.config.frontend_url);
    let window_url =
        AssistantPage::WorkspaceRequestReview { id: &row.id }.url(&state.config.frontend_url);
    let mut receipt = json!({"id":row.id,"url":url,"window_url":window_url,"status":row.state,"expires_at":row.expires_at});
    if let Some(request) = &data.sharing {
        request.status(&mut receipt, row.state, data.reason_code.as_deref());
    }
    receipt
}

fn secret_present(answer: &Value) -> bool {
    answer["secret"].is_string() || answer["signing_secret"]["secret"].is_string()
}

fn remove_secret(answer: &mut Value) {
    if let Some(map) = answer.as_object_mut() {
        map.remove("secret");
        if let Some(nested) = map.get_mut("signing_secret").and_then(Value::as_object_mut) {
            nested.remove("secret");
        }
    }
}

async fn purge_secrets(state: &AppState, row: &mut Approval) -> Result<()> {
    let mut data = unseal(state, row).await?;
    for entry in &mut data.entries {
        if let Outcome::Sent {
            answer,
            secret_until: Some(until),
        } = &mut entry.outcome
            && *until <= Utc::now().timestamp_millis()
        {
            remove_secret(answer);
        }
    }
    save(state, row, &data, None).await
}

pub(crate) async fn get(state: &AppState, auth: &AuthUser, id: &str) -> Result<Value> {
    let client = caller(state, auth).await?.client();
    for _ in 0..4 {
        let mut row = load(state, &auth.user_id.to_string(), id, Some(&client)).await?;
        let mut data = open(state, &row).await?;
        let mut reply = receipt(state, &row, &data);
        if let Some(request) = &data.sharing {
            reply["results"] = json!([{"operation":request.operation(),"status":reply["status"]}]);
            return Ok(reply);
        }
        if let Some(reason) = &data.reason_code {
            reply["reason_code"] = json!(reason);
        }
        let mut results = Vec::new();
        let mut changed = false;
        for entry in &mut data.entries {
            let mut result = json!({"operation":entry.target.operation(),"status":entry.outcome.status(),"answer":null,"error":null});
            match &mut entry.outcome {
                Outcome::Sent {
                    answer,
                    secret_until,
                } => {
                    result["answer"] = answer.clone();
                    if secret_until.is_some() {
                        if secret_present(answer) {
                            remove_secret(answer);
                            changed = true;
                        } else {
                            result["secret_read"] = json!(true);
                        }
                    }
                }
                Outcome::Refused { error } => result["error"] = json!(error),
                _ => {}
            }
            results.push(result);
        }
        if changed {
            match save(state, &mut row, &data, None).await {
                Err(Error::Conflict) => continue,
                other => other?,
            }
            let now = Utc::now().timestamp_millis();
            for (result, entry) in results.iter_mut().zip(&data.entries) {
                if let Outcome::Sent {
                    secret_until: Some(until),
                    ..
                } = entry.outcome
                    && until <= now
                {
                    remove_secret(&mut result["answer"]);
                    result["secret_read"] = json!(true);
                }
            }
        }
        reply["results"] = Value::Array(results);
        return Ok(reply);
    }
    Err(Error::Unavailable)
}
