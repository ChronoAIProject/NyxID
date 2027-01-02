//! Client-owned keys use the same key rows and revocation path as personal keys.
//! A slot keeps only hashes. Never reconstruct a secret for a retried request.
use super::*;
use crate::models::{
    api_key::ClientOwnership,
    consent::{COLLECTION_NAME as CONSENTS, Consent},
    oauth_client::{COLLECTION_NAME as CLIENTS, OauthClient},
    user::{COLLECTION_NAME as USERS, User},
};
use crate::services::{
    approval_service::{self, Membership},
    audit_service, consent_service, transaction_service,
};
use chrono::{DateTime, Duration};
use mongodb::{ClientSession, Database};
use serde_json::json;

pub(crate) const WINDOW: Duration = Duration::days(90);
pub(super) const LIFETIME: Duration = Duration::days(30);

mod create;
mod issuance;
pub(crate) use create::{Creation, Selection, issue_caller_key};

pub(crate) enum Operation {
    Create(Box<Creation>),
    Renew {
        id: String,
        attempt: i64,
        hash: String,
    },
    Confirm(String),
    End(String),
}

pub(crate) enum Reply {
    Issued {
        id: String,
        secret: String,
        expiry: DateTime<Utc>,
        attempt: i64,
    },
    Confirmed,
    Ended(DateTime<Utc>),
    AlreadyConfirmed {
        id: String,
        expiry: DateTime<Utc>,
        attempt: i64,
    },
    Used,
    Superseded(i64),
    Mismatch,
    Consent(Vec<String>),
    Inactive,
    KeyEnded,
    WindowOver,
    Forbidden,
    Missing,
    InvalidClient,
    InvalidRequest,
    InvalidToken,
}

fn inconsistent() -> AppError {
    AppError::Internal("Client key state changed".into())
}

fn ownership(key: &ApiKey) -> AppResult<&ClientOwnership> {
    key.client_ownership.as_ref().ok_or_else(inconsistent)
}

fn now() -> DateTime<Utc> {
    bson::DateTime::now().to_chrono()
}

async fn latest(db: &Database, tx: &mut ClientSession, slot: &str) -> AppResult<Option<ApiKey>> {
    Ok(db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! {"client_ownership.slot":{"$eq":slot,"$type":"string"}})
        .sort(doc! {"client_ownership.attempt":-1})
        .session(tx)
        .await?)
}

#[derive(Debug, PartialEq, Eq)]
enum Attempt {
    Superseded,
    Ended,
    Confirmed,
    Used,
    Replace,
}

fn decide_attempt(asked: i64, highest: i64, confirmed: Option<i64>, ended: bool) -> Attempt {
    if asked < highest {
        Attempt::Superseded
    } else if ended {
        Attempt::Ended
    } else if confirmed == Some(highest) {
        Attempt::Confirmed
    } else if asked == highest {
        Attempt::Used
    } else {
        Attempt::Replace
    }
}

fn retry_answer(
    last: &ApiKey,
    attempt: i64,
    hash: &str,
    source_ended: bool,
    withdrawn: bool,
) -> AppResult<Option<Reply>> {
    let own = ownership(last)?;
    let confirmed = own.confirmed_at.map(|_| own.attempt);
    // A confirmed winner outlives its source. Ending just a pending
    // successor still lets the live source issue a higher attempt.
    let ended = if confirmed.is_some() {
        !last.is_active
    } else {
        source_ended
    };
    Ok(
        match decide_attempt(attempt, own.attempt, confirmed, ended || withdrawn) {
            Attempt::Superseded => Some(Reply::Superseded(own.attempt)),
            Attempt::Ended => Some(Reply::KeyEnded),
            Attempt::Confirmed => Some(Reply::AlreadyConfirmed {
                id: last.id.clone(),
                expiry: last.expires_at.ok_or_else(inconsistent)?,
                attempt: own.attempt,
            }),
            _ if last.is_active && hash != own.idempotency_hash => Some(Reply::Mismatch),
            Attempt::Used => Some(Reply::Used),
            Attempt::Replace => None,
        },
    )
}

struct Request<'a> {
    db: &'a Database,
    client: &'a OauthClient,
    op: Operation,
}

pub(crate) async fn execute(
    db: &Database,
    client: &OauthClient,
    op: Operation,
) -> AppResult<Reply> {
    let request = Request { db, client, op };
    if matches!(request.op, Operation::Create(_) | Operation::Renew { .. }) {
        issuance::run(db, &client.id, &request, |tx, req| Box::pin(req.apply(tx))).await
    } else {
        transaction_service::run_db_only(db, &request, |tx, req| Box::pin(req.apply(tx))).await
    }
}

impl Request<'_> {
    async fn apply(&self, tx: &mut ClientSession) -> AppResult<Reply> {
        let db = self.db;
        let client_id = &self.client.id;
        let Some(client) = db
            .collection::<OauthClient>(CLIENTS)
            .find_one(doc! {"_id":client_id,"is_active":true,"client_type":"confidential"})
            .session(&mut *tx)
            .await?
        else {
            return Ok(Reply::InvalidClient);
        };
        if client.client_secret_hash != self.client.client_secret_hash {
            return Ok(Reply::InvalidClient);
        }
        if !matches!(self.op, Operation::End(_)) && !client.client_key_renewal_enabled {
            return Ok(Reply::Forbidden);
        }
        let id = match &self.op {
            Operation::Create(input) => return input.issue(db, tx, client_id).await,
            Operation::Renew { id, .. } | Operation::Confirm(id) | Operation::End(id) => id,
        };
        let Some(key) = db
            .collection::<ApiKey>(API_KEYS)
            .find_one(doc! {"_id":id,"client_ownership.client_id":client_id})
            .session(&mut *tx)
            .await?
        else {
            return Ok(Reply::Missing);
        };
        let own = ownership(&key)?;
        if matches!(self.op, Operation::End(_)) {
            let ended = end(db, tx, &key).await?;
            if own.ended_at.is_none() {
                audit(db, tx, &key, "client_key_ended", None).await?;
            }
            return Ok(Reply::Ended(ended));
        }
        let withdrawn = !allowed(db, &key, Some(&mut *tx)).await?;
        let pending = match &self.op {
            Operation::Renew { attempt, hash, .. } => {
                let last = latest(db, tx, id).await?;
                if let Some(previous) = &last {
                    if let Some(answer) =
                        retry_answer(previous, *attempt, hash, !key.is_active, withdrawn)?
                    {
                        return Ok(answer);
                    }
                } else if !key.is_active || withdrawn {
                    return Ok(Reply::KeyEnded);
                }
                last
            }
            Operation::Confirm(_) => {
                let last = latest(db, tx, &own.slot).await?.ok_or_else(inconsistent)?;
                if last.id != key.id {
                    return Ok(Reply::Superseded(ownership(&last)?.attempt));
                }
                if !key.is_active || withdrawn {
                    return Ok(Reply::KeyEnded);
                }
                None
            }
            Operation::Create(_) | Operation::End(_) => unreachable!(),
        };
        if key.allow_all_services
            || key.allow_auto_connected_services
            || key.allow_all_nodes
            || !exact_scopes(&key.scopes)
        {
            return Ok(Reply::KeyEnded);
        }
        if let Some(refusal) =
            authorize(db, tx, client_id, &key.user_id, Access::Existing(&key)).await?
        {
            return Ok(refusal);
        }
        match &self.op {
            Operation::Renew { attempt, hash, .. } => {
                let expiry = key.expires_at.ok_or_else(inconsistent)?;
                let at = now();
                if at > expiry + WINDOW {
                    return Ok(Reply::WindowOver);
                }
                key_mutations::fence_issuance(db, &key, true, tx).await?;
                lifecycle::confirm_use(db, tx, &key, at).await?;
                if let Some(previous) = pending {
                    end(db, tx, &previous).await?;
                }
                let (key_prefix, secret, key_hash) = generate_scoped_api_key();
                let created_at =
                    creation_time(db, tx, client_id, &key.user_id, at.max(key.created_at)).await?;
                let expires = at + LIFETIME.min(expiry - key.issued_at());
                let next = ApiKey {
                    id: Uuid::new_v4().to_string(),
                    key_prefix,
                    key_hash,
                    created_at,
                    updated_at: Some(at),
                    last_used_at: None,
                    expires_at: Some(expires),
                    rotation_predecessor_id: None,
                    state_version: 1,
                    machine_external_grants_present: false,
                    client_ownership: Some(ClientOwnership {
                        client_id: client_id.clone(),
                        slot: id.clone(),
                        predecessor_id: Some(id.clone()),
                        attempt: *attempt,
                        idempotency_hash: hash.clone(),
                        confirmed_at: None,
                        issued_at: (created_at != at).then_some(at),
                        retire_at: None,
                        ended_at: None,
                    }),
                    ..key.clone()
                };
                key_mutations::insert_one(db, &next, Some(&mut *tx)).await?;
                copy_bindings(db, tx, &key, &next).await?;
                approval_service::edit_personal_memberships(
                    db,
                    &key.user_id,
                    &key.user_id,
                    id,
                    Membership::Overlap(&next.id),
                    tx,
                )
                .await?;
                audit(db, tx, &next, "client_key_renewed", None).await?;
                Ok(Reply::Issued {
                    id: next.id,
                    secret,
                    expiry: expires,
                    attempt: *attempt,
                })
            }
            Operation::Confirm(_) => {
                let mut changed = confirm(db, tx, &key, now()).await?;
                if let Some(old_id) = &own.predecessor_id {
                    let old = predecessor(db, tx, &key, old_id).await?;
                    // First use already confirmed this key. Explicit confirmation
                    // can still end the predecessor's remaining grace.
                    if ownership(&old)?.ended_at.is_none() {
                        end(db, tx, &old).await?;
                        changed = true;
                    }
                }
                if changed {
                    audit(db, tx, &key, "client_key_confirmed", None).await?;
                }
                Ok(Reply::Confirmed)
            }
            Operation::Create(_) | Operation::End(_) => unreachable!(),
        }
    }
}

pub(super) fn exact_scopes(scopes: &str) -> bool {
    !scopes.trim().is_empty()
        && scopes
            .split_ascii_whitespace()
            .all(|s| matches!(s, "proxy" | "read"))
}

pub(super) async fn live_resources(
    db: &Database,
    tx: &mut ClientSession,
    user: &str,
    services: &[String],
    nodes: &[String],
) -> AppResult<bool> {
    let result = async {
        api_key_scope_service::validate_service_ids_with_session(
            db,
            user,
            services,
            ScopeAuthorization::for_actor(Some(user)),
            tx,
        )
        .await?;
        api_key_scope_service::validate_node_ids_with_session(
            db,
            user,
            nodes,
            ScopeAuthorization::for_actor(Some(user)),
            tx,
        )
        .await
    }
    .await;
    match result {
        Ok(()) => Ok(true),
        Err(AppError::ValidationError(_) | AppError::Forbidden(_) | AppError::NotFound(_)) => {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

enum Access<'a> {
    Creation(&'a Creation),
    Existing(&'a ApiKey),
}

async fn authorize(
    db: &Database,
    tx: &mut ClientSession,
    client: &str,
    user: &str,
    access: Access<'_>,
) -> AppResult<Option<Reply>> {
    let live;
    let (services, token) = match access {
        Access::Creation(input) => (input.selection.services.as_slice(), Some(&input.auth)),
        Access::Existing(key) => {
            live = match api_key_scope_service::validate_renewal_resources(
                db,
                &key.user_id,
                &key.allowed_service_ids,
                &key.allowed_node_ids,
                tx,
            )
            .await
            {
                Ok(services) => services,
                Err(
                    AppError::ValidationError(_) | AppError::Forbidden(_) | AppError::NotFound(_),
                ) => {
                    return Ok(Some(Reply::KeyEnded));
                }
                Err(e) => return Err(e),
            };
            (live.as_slice(), None)
        }
    };
    let users = db.collection::<User>(USERS);
    let filter = doc! {"_id":user,"is_active":true,"platform_personal_deleting":{"$ne":true}};
    if !users
        .find_one(filter.clone())
        .session(&mut *tx)
        .await?
        .is_some_and(|u| u.user_type.is_person())
    {
        return Ok(Some(Reply::Inactive));
    }
    let consents = db.collection::<Consent>(CONSENTS);
    let consent = consents
        .find_one(doc! {"user_id":user,"client_id":client})
        .session(&mut *tx)
        .await?;
    let Some(consent) = consent.filter(|c| c.expires_at.is_none_or(|t| t > now())) else {
        return Ok(Some(Reply::Consent(services.to_vec())));
    };
    let missing: Vec<_> = services
        .iter()
        .filter(|s| {
            (!consent.allow_all_services
                && !consent
                    .allowed_service_ids
                    .as_ref()
                    .is_some_and(|ids| ids.contains(s)))
                || token.is_some_and(|auth| {
                    !auth.allow_all_services && !auth.allowed_service_ids.contains(s)
                })
        })
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Ok(Some(Reply::Consent(missing)));
    }
    // Also serialize with disabling the account or the client's switch.
    let fence = doc! {"$set":{"oauth_issuance_fence":Uuid::new_v4().to_string()}};
    if users
        .update_one(filter, fence.clone())
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
        || db
            .collection::<OauthClient>(CLIENTS)
            .update_one(doc! {"_id":client,"client_key_renewal_enabled":true}, fence)
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        || consents
            .update_one(
                consent_service::version_filter(&consent),
                doc! {"$set":{"issuance_fence":Uuid::new_v4().to_string()}},
            )
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
    {
        return Err(inconsistent());
    }
    Ok(None)
}

async fn copy_bindings(
    db: &Database,
    tx: &mut ClientSession,
    old: &ApiKey,
    next: &ApiKey,
) -> AppResult<()> {
    let bindings = db.collection::<AgentServiceBinding>(AGENT_BINDINGS);
    let mut cursor = bindings
        .find(doc! {"user_id":&old.user_id,"api_key_id":&old.id})
        .session(&mut *tx)
        .await?;
    let mut rows: Vec<AgentServiceBinding> = cursor.stream(&mut *tx).try_collect().await?;
    for row in &mut rows {
        row.id = Uuid::new_v4().to_string();
        row.api_key_id.clone_from(&next.id);
        row.created_at = next.issued_at();
        row.updated_at = next.issued_at();
    }
    if !rows.is_empty() {
        bindings.insert_many(rows).session(tx).await?;
    }
    Ok(())
}

async fn predecessor(
    db: &Database,
    tx: &mut ClientSession,
    key: &ApiKey,
    id: &str,
) -> AppResult<ApiKey> {
    db.collection::<ApiKey>(API_KEYS)
        .find_one(doc!{"_id":id,"user_id":&key.user_id,"client_ownership.client_id":&ownership(key)?.client_id})
        .session(tx).await?.ok_or_else(inconsistent)
}

async fn confirm(
    db: &Database,
    tx: &mut ClientSession,
    key: &ApiKey,
    at: DateTime<Utc>,
) -> AppResult<bool> {
    if ownership(key)?.confirmed_at.is_some() {
        return Ok(false);
    }
    let changed = key_mutations::update_one(
        db,
        doc! {"_id":&key.id,"is_active":true,"client_ownership.confirmed_at":null},
        doc! {"$set":{"client_ownership.confirmed_at":bson::DateTime::from_chrono(at)}},
        Some(tx),
    )
    .await?;
    if changed.matched_count != 1 {
        return Err(inconsistent());
    }
    Ok(true)
}

async fn end(db: &Database, tx: &mut ClientSession, key: &ApiKey) -> AppResult<DateTime<Utc>> {
    if let Some(t) = ownership(key)?.ended_at {
        return Ok(t);
    }
    if key.is_active {
        delete_api_key_in_session(db, &key.user_id, &key.id, None, Some(&mut *tx)).await?;
    } else {
        // A bulk revocation can switch off the row without completing the
        // client lifecycle. Finish it without revoking the same source twice.
        api_key_credential_service::revoke_children_audited(
            db,
            &key.id,
            CredentialRevokedReason::ParentRevoked,
            Some(&mut *tx),
        )
        .await?;
        finish_deactivation(db, &key.user_id, &key.id, false, tx).await?;
        clear_deactivated_key_bindings(db, &key.user_id, &key.id, Some(&mut *tx)).await?;
    }
    let ended = db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! {"_id":&key.id})
        .session(tx)
        .await?
        .ok_or_else(inconsistent)?;
    ownership(&ended)?.ended_at.ok_or_else(inconsistent)
}

/// Owner deletion and rotation also enter here. Read confirmation in the
/// transaction that stopped the key, even when the caller read it earlier.
pub(super) async fn finish_deactivation(
    db: &Database,
    user: &str,
    id: &str,
    rotated: bool,
    tx: &mut ClientSession,
) -> AppResult<()> {
    let root = db
        .collection::<ApiKey>(API_KEYS)
        .find_one(doc! {"_id":id, "user_id":user})
        .session(&mut *tx)
        .await?
        .ok_or_else(inconsistent)?;
    let at = bson::DateTime::now();
    let mut keys = vec![root];
    while let Some(key) = keys.pop() {
        let own = ownership(&key)?;
        if key.id != id {
            deactivate_related(db, user, &key.id, tx).await?;
        }
        record_end(db, &key, rotated && key.id == id, at, tx).await?;
        // Only a confirmed key retires its older keys in grace. In the
        // other direction, a confirmed successor has its own lifetime.
        if own.confirmed_at.is_some()
            && let Some(old_id) = &own.predecessor_id
        {
            let old = predecessor(db, tx, &key, old_id).await?;
            if old.is_active {
                keys.push(old);
            }
        }
        if let Some(next) = latest(db, tx, &key.id).await?
            && next.is_active
            && ownership(&next)?.confirmed_at.is_none()
        {
            if next.user_id != user || ownership(&next)?.client_id != own.client_id {
                return Err(inconsistent());
            }
            keys.push(next);
        }
    }
    Ok(())
}

async fn record_end(
    db: &Database,
    key: &ApiKey,
    rotated: bool,
    at: bson::DateTime,
    tx: &mut ClientSession,
) -> AppResult<()> {
    let user = &key.user_id;
    key_mutations::update_one(
        db,
        doc! {"_id":&key.id,"user_id":user,"client_ownership.ended_at":null},
        doc! {
            "$set":{"client_ownership.ended_at":at},
            "$unset":{"client_ownership.retire_at":""},
        },
        Some(&mut *tx),
    )
    .await?;
    if !rotated {
        approval_service::edit_personal_memberships(db, user, user, &key.id, Membership::End, tx)
            .await?;
    }
    Ok(())
}

async fn deactivate_related(
    db: &Database,
    user: &str,
    id: &str,
    tx: &mut ClientSession,
) -> AppResult<()> {
    deactivate_one(
        db,
        user,
        id,
        None,
        &doc! {"_id":id,"user_id":user},
        None,
        tx,
    )
    .await?;
    clear_deactivated_key_bindings(db, user, id, Some(tx)).await
}

async fn audit(
    db: &Database,
    tx: &mut ClientSession,
    key: &ApiKey,
    event: &str,
    token_client: Option<&str>,
) -> AppResult<()> {
    let own = ownership(key)?;
    let actor = audit_service::AuditActor {
        user_id: key.user_id.clone(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let data = json!({
        "client_id":own.client_id,
        "token_client_id":token_client,
        "key_id":key.id,
        "predecessor_id":own.predecessor_id,
        "attempt":own.attempt,
    });
    let signing_key = audit_service::audit_chain_hmac_key().ok_or_else(inconsistent)?;
    audit_service::log_actor_event_in_session(db, tx, signing_key, &actor, event, data).await
}

mod lifecycle;
pub(crate) use lifecycle::expire_overlaps;
pub(super) use lifecycle::first_use;
mod withdrawal;
pub(crate) use withdrawal::{
    active_count, allowed, clean_withdrawn, cutoff, fence_current, require_current, retain_current,
};
pub(super) use withdrawal::{creation_time, fence_use};

#[cfg(test)]
pub(crate) mod tests;
