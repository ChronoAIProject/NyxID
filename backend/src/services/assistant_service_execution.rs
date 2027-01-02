//! Assistant-only connection selection and exact organization consent.
//!
//! Caller arguments are proposals. Only an authenticated owner turn can select
//! a connection. Availability evidence and pool pins are produced by the server.
use std::collections::HashMap;

use bson::{Document, doc};
use chrono::{Duration, Utc};
use futures::TryStreamExt;
use mongodb::{ClientSession, Database};
use serde_json::{Value, json};

use super::{
    assistant_acknowledgement_service as acks, mcp_service,
    service_preference_service as preferences,
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        api_key::ApiKey, user_api_key::UserApiKey, user_endpoint::UserEndpoint,
        user_service::UserService,
    },
};

mod admission;
mod async_watch;
pub(crate) mod cma;
pub(crate) use async_watch::{AsyncContinuation, async_contract_binding, workspace_control};
mod egress;
mod lark_managed;
pub(crate) use egress::{HttpEgressGuard, OwnedHttpEgressGuard};
pub(crate) use lark_managed::LarkManagedGuard;
mod node_routes;
mod pools;
pub use admission::Admission;
pub use node_routes::verify_node_route;
pub use pools::pinned_pool_member;
mod bootstrap;
mod card_binding;
pub use bootstrap::{begin_model_attempt, finish_model_attempt};
pub(crate) use bootstrap::{
    bind_model_window_in_session, model_attempt_for_recovery, transfer_model_attempt_in_session,
};
#[cfg(test)]
#[path = "assistant_model_callback_legacy_fixture.rs"]
pub(crate) mod legacy_callback_fixture;

#[cfg(test)]
pub(crate) async fn observe_legacy_model_refusal_for_test(
    db: &Database,
    chat: &acks::ChatAuthority,
    card: &crate::models::assistant_acknowledgement::AssistantAcknowledgement,
) -> AppResult<()> {
    legacy_callback_fixture::observe_model_callback(db, chat, Some(&acks::refusal(card))).await
}
#[cfg(test)]
pub(crate) use card_binding::publish as publish_card_binding;
mod authority;
pub(crate) use authority::card_binding_matches as creation_binding_matches;
pub use authority::connection_binding;
pub(crate) use authority::{checkpoint_binding_matches, watch_binding};
mod availability;
pub(crate) mod guest_model;
pub(crate) mod model_diagnostic;
pub(crate) mod readiness;
pub(crate) mod readiness_notice;
pub use readiness::{
    GuestReadiness, GuestReadinessSettings, guest_readiness, guest_readiness_settings,
};
mod http;
mod receipts;
mod request_identity;
pub(crate) use receipts::HttpApprovalReceipt;
pub(crate) mod instruction;
mod resolution;
mod selection;
use availability::verified_unavailable;
pub use availability::{NodeFailureEvidence, observe_transport};
pub(crate) use guest_model::is_shared_chat;
#[cfg(test)]
pub(crate) use guest_model::owner_model_route_allowed;
#[cfg(test)]
pub use http::check_http;
pub(crate) use http::verify_mcp_resolved;
pub use http::{HttpProjection, check_http_projected, verify_resolved, verify_resolved_projected};
use request_identity::selection_fingerprint;
pub(crate) use request_identity::{
    assistant_model_transport, stateless_inference, stateless_model_transport,
};
pub use request_identity::{bind_headers, http_operation};
pub use resolution::resolve_implicit_for_request;
pub(crate) use resolution::{ModelChoice, default_model_choice};
#[cfg(test)]
use selection::owner_selector;
use selection::scope;
pub use selection::{bind_owner_selection, live_authority};
pub(crate) use selection::{
    bound_skill_authority, personal_authority, require_catalog_only_selection,
};

/// Either projection marks a shared request; losing the other never downgrades it.
pub(crate) fn is_shared_auth(auth: &crate::mw::auth::AuthUser) -> bool {
    auth.org_agent_access
        .as_ref()
        .is_some_and(|a| a.shared().is_some())
        || auth.assistant_chat.as_deref().is_some_and(is_shared_chat)
}

pub(crate) fn require_shared_context(auth: &crate::mw::auth::AuthUser) -> AppResult<()> {
    let denied = || AppError::Forbidden("Complete shared turn authority required".into());
    let access = auth
        .org_agent_access
        .as_ref()
        .and_then(|a| a.shared())
        .ok_or_else(denied)?;
    let chat = auth.assistant_chat.as_deref().ok_or_else(denied)?;
    let snapshot = chat
        .org_agent_access
        .as_ref()
        .and_then(|a| a.shared())
        .ok_or_else(denied)?;
    if !access.matches(&auth.user_id.to_string(), snapshot.owner(), &chat.agent_id)
        || !snapshot.matches(&chat.user_id, access.owner(), &chat.agent_id)
        || access.revision() != snapshot.revision()
        || crate::services::shared_agent_consent::behavior(access)
            != crate::services::shared_agent_consent::behavior(snapshot)
        || auth.api_key_id.as_deref() != Some(chat.api_key_id.as_str())
        || !chat.turn_live
        || chat.turn_stopped
        || chat.guest
    {
        return Err(denied());
    }
    Ok(())
}

pub const COLLECTION: &str = "assistant_service_execution";
pub const ACK_HEADER: &str = "x-nyxid-acknowledgement-id";
const MAX_EVIDENCE: usize = 32;

/// Stateless model bootstrap uses NyxID's platform credential and the acting
/// person's billing lane. It delegates no personal account. Keep BYOK,
/// stateful inference, tools and every other transport behind exact consent.
fn shared_platform_model(
    chat: &acks::ChatAuthority,
    service: &UserService,
    operation: &Value,
    target: Option<&super::proxy_service::ProxyTarget>,
) -> bool {
    service.user_id == chat.user_id
        && super::platform_key_service::binding(service) == "platform"
        && operation["kind"] == "raw_inference"
        && operation["transport"].is_null()
        && target.is_some_and(|target| {
            target.service.inference.is_some()
                && service.catalog_service_id.as_deref() == Some(target.service.id.as_str())
                && super::proxy_service::uses_server_held_master(target)
        })
}

fn digest(value: Value) -> String {
    mcp_service::canonical_sha256(value)
}

/// A retained user key on a platform route is neither the account being
/// used nor a source of availability evidence for the current connection.
fn active_user_key(service: &UserService) -> Option<&str> {
    service
        .api_key_id
        .as_deref()
        .filter(|_| super::platform_key_service::binding(service) != "platform")
}

/// Alternatives must preserve account as well as destination. Shared credential
/// identity is provable; unrelated OAuth authorizations are never equivalent just
/// because they have the same provider or URL. Inference has no implicit account
/// resource, and is ranked only inside its provider's immutable catalog group.
fn equivalent(a: &UserService, b: &UserService, inference: bool) -> bool {
    a.catalog_service_id.is_some()
        && a.catalog_service_id == b.catalog_service_id
        && a.service_type == b.service_type
        && (inference
            || active_user_key(a).is_some_and(|id| Some(id) == active_user_key(b))
            || (a.auth_method == "none" && b.auth_method == "none"))
}

fn selection_matches(row: &Document, service: &UserService, binding: &str) -> bool {
    if row.get_str("selection_source") == Ok("owner") {
        row.get_str("owner_id") == Ok(service.user_id.as_str())
            && row.get("catalog_service_id")
                == bson::to_bson(&service.catalog_service_id).ok().as_ref()
    } else {
        row.get_str("binding") == Ok(binding)
    }
}

pub struct Decision {
    pub refusal: Option<Value>,
    pub admission: Option<Admission>,
    pub automatic: Option<acks::AutoAllowed>,
}

/// A machine job's dynamic requests use its bounded command grant. The
/// ingress identity is private and has already passed node-signature checks.
#[allow(clippy::too_many_arguments)]
pub fn check_job_http<'a>(
    state: &'a crate::AppState,
    job: &'a str,
    id: Option<&'a str>,
    owner: Option<&'a str>,
    target: &'a super::proxy_service::ProxyTarget,
    method: &'a str,
    path: &'a str,
    projection: &'a HttpProjection,
) -> futures::future::BoxFuture<'a, AppResult<Decision>> {
    Box::pin(check_job_http_inner(
        state,
        job,
        id,
        owner,
        target,
        (method, path),
        projection,
    ))
}

async fn check_job_http_inner(
    state: &crate::AppState,
    job: &str,
    id: Option<&str>,
    owner: Option<&str>,
    target: &super::proxy_service::ProxyTarget,
    operation: (&str, &str),
    projection: &HttpProjection,
) -> AppResult<Decision> {
    let Some(id) = id else {
        // Catalog/platform credentials have no UserService owner. Their ACL
        // and credential lane remain the ordinary proxy's responsibility;
        // detached execution still needs the exact live job declaration.
        super::assistant_job_service_use::validate_catalog(&state.db, job, &target.service.id)
            .await?;
        return Ok(Decision {
            admission: None,
            automatic: None,
            refusal: None,
        });
    };
    let owner = owner.ok_or(AppError::MachinePermissionRevoked)?;
    let auth = super::assistant_job_service_use::validate(&state.db, job, id, owner).await?;
    let chat = auth
        .assistant_chat
        .as_deref()
        .ok_or(AppError::MachinePermissionRevoked)?;
    verify_resolved_projected(
        &state.db,
        &state.encryption_keys,
        chat,
        id,
        target,
        operation.0,
        operation.1,
        projection,
    )
    .await?;
    Ok(Decision {
        refusal: None,
        automatic: None,
        admission: Some(Admission {
            supervisor_write: None,
            bound_skill_read: false,
            owner_instruction_receipt: false,
            shared_detached: None,
            shared_permit: None,
            connection: id.to_owned(),
            binding: connection_binding(&state.db, id, &chat.api_key_id).await?,
            execution: Some(execution_projection_digest(
                target,
                !target.credential_deferred,
            )),
            execution_credential: !target.credential_deferred,
            operation: digest(json!({"job_id":job})),
            operation_identity: json!({"job_id":job}),
            native_execution: None,
            read: false,
            api_key_id: chat.api_key_id.clone(),
            summary: "Machine job service use".into(),
            job_id: Some(job.to_owned()),
            async_continuation: None,
            chat: chat.clone(),
        }),
    })
}

/// Run after ACL/operation checks and concrete resolution, before any egress.
/// Exact calls are never rewritten. A refusal names the preferred exact proposal.
#[allow(clippy::too_many_arguments)]
pub fn check<'a>(
    db: &'a Database,
    nodes: &'a super::node_ws_manager::NodeWsManager,
    chat: &'a acks::ChatAuthority,
    connection_id: &'a str,
    effective_owner: &'a str,
    operation: &'a Value,
    facts: acks::ActionFacts,
    acknowledgement: Option<&'a str>,
    summary: &'a str,
    pool: bool,
    target: Option<&'a super::proxy_service::ProxyTarget>,
    model_consent: bool,
    semantic_input: Option<(&'a [u8], Option<&'a str>)>,
) -> futures::future::BoxFuture<'a, AppResult<Decision>> {
    Box::pin(check_inner(
        db,
        nodes,
        chat,
        connection_id,
        effective_owner,
        operation,
        facts,
        acknowledgement,
        summary,
        pool,
        target,
        ModelConsent::preapproved(model_consent),
        semantic_input,
        false,
        false,
        None,
        None,
    ))
}

/// Source replay is a new action, so it never borrows the initial read's
/// implicit continuation. An explicit resource card still requires exact
/// consumption and live authority, including the current access mode.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_mcp<'a>(
    db: &'a Database,
    nodes: &'a super::node_ws_manager::NodeWsManager,
    chat: &'a acks::ChatAuthority,
    connection_id: &'a str,
    effective_owner: &'a str,
    operation: &'a Value,
    facts: acks::ActionFacts,
    acknowledgement: Option<&'a str>,
    summary: &'a str,
    target: &'a super::proxy_service::ProxyTarget,
    semantic_input: Option<(&'a [u8], Option<&'a str>)>,
    resource_replay: bool,
    display: &'a crate::models::assistant_acknowledgement::CardPresentation,
    gateway_config: super::oauth_app_consent::card::GatewayConfig<'a>,
) -> futures::future::BoxFuture<'a, AppResult<Decision>> {
    Box::pin(check_inner(
        db,
        nodes,
        chat,
        connection_id,
        effective_owner,
        operation,
        facts,
        acknowledgement,
        summary,
        false,
        Some(target),
        ModelConsent::Absent,
        semantic_input,
        resource_replay,
        false,
        Some(display),
        Some(gateway_config),
    ))
}

// Service-choice temporaries need not occupy the stack while confirmation
// polls its nested MongoDB transaction. Preserve same-task drop semantics.
fn box_confirmation<'a, F>(
    make: impl FnOnce() -> F,
) -> futures::future::BoxFuture<'a, AppResult<Decision>>
where
    F: std::future::Future<Output = AppResult<Decision>> + Send + 'a,
{
    Box::pin(make())
}

/// A stored grant is evidence to check against the live execution binding.
/// Only an already approved caller may supply consent without a grant.
enum ModelConsent {
    Absent,
    Preapproved,
    Stored(String),
}

impl ModelConsent {
    fn preapproved(approved: bool) -> Self {
        if approved {
            Self::Preapproved
        } else {
            Self::Absent
        }
    }
}

#[derive(serde::Deserialize)]
struct ServiceOwner {
    service: UserService,
    #[serde(default)]
    kind: crate::models::user::UserType,
}

async fn model_service_owner(
    db: &Database,
    owner: &str,
    id: &str,
) -> AppResult<Option<ServiceOwner>> {
    let pipeline = [
        doc! {"$match":{"_id":owner,"is_active":true}},
        doc! {"$project":{"_id":0,"kind":"$user_type"}},
        doc! {"$lookup":{"from":"user_services","pipeline":[
        {"$match":{"_id":id,"user_id":owner}}],"as":"service"}},
        doc! {"$unwind":"$service"},
        doc! {"$match":{"$expr":{"$lt":[{"$bsonSize":"$$ROOT"},16*1024*1024]}}},
    ];
    Ok(db
        .collection::<Document>("users")
        .aggregate(pipeline)
        .with_type::<ServiceOwner>()
        .await?
        .try_next()
        .await?)
}

#[allow(clippy::too_many_arguments)]
async fn check_inner(
    db: &Database,
    nodes: &super::node_ws_manager::NodeWsManager,
    chat: &acks::ChatAuthority,
    connection_id: &str,
    effective_owner: &str,
    operation: &Value,
    facts: acks::ActionFacts,
    acknowledgement: Option<&str>,
    summary: &str,
    pool: bool,
    target: Option<&super::proxy_service::ProxyTarget>,
    consent: ModelConsent,
    semantic_input: Option<(&[u8], Option<&str>)>,
    resource_replay: bool,
    archive_leg: bool,
    display: Option<&crate::models::assistant_acknowledgement::CardPresentation>,
    gateway_config: Option<super::oauth_app_consent::card::GatewayConfig<'_>>,
) -> AppResult<Decision> {
    chat.ensure_live_turn(db, None, None, "assistant.service_execution")
        .await?;
    if chat.workspace_report() && operation["kind"] != "raw_inference" {
        return Err(AppError::AssistantTurnRequired);
    }
    let raw = operation["kind"] == "raw_inference"
        && authority::personal_reader(chat)
        && chat.user_id == effective_owner;
    let joined = if raw {
        Box::pin(model_service_owner(db, effective_owner, connection_id)).await?
    } else {
        None
    };
    #[cfg(test)]
    if joined.is_some() {
        tests::after_model_owner_read(db).await;
    }
    let (service, owner_kind) = match joined {
        Some(row) => (row.service, Some(row.kind)),
        None => (
            super::user_service_service::get_user_service(db, effective_owner, connection_id)
                .await?,
            None,
        ),
    };
    let instruction_covered = !matches!(
        operation["kind"].as_str(),
        Some("raw_inference" | "legacy_inference" | "machine_job")
    ) && instruction::covered(db, chat, &service).await?;
    let instruction_required =
        instruction_covered && !instruction::owner_instruction(db, chat, &service).await?;
    if let Some(access) = chat.org_agent_access.as_ref().and_then(|a| a.shared()) {
        if !chat.turn_live || chat.turn_stopped {
            return Err(AppError::AssistantTurnRequired);
        }
        let model = matches!(
            operation["kind"].as_str(),
            Some("raw_inference" | "legacy_inference")
        ) && access.allows_model_connection(&service);
        if !(access.allows_connection(&service) || model) {
            return Err(AppError::Forbidden(
                "Shared connection is unavailable".into(),
            ));
        }
        if let Some(selected) = selection::selected(db, chat).await?
            && let Ok(selected_id) = selected.get_str("connection_id")
            && selected_id != connection_id
            && service.catalog_service_id.is_some()
            && (selected.get_str("catalog_service_id").ok()
                == service.catalog_service_id.as_deref()
                || selected
                    .get_document("operation")
                    .ok()
                    .and_then(|op| op.get_str("provider").ok())
                    == service.catalog_service_id.as_deref())
        {
            return Err(AppError::Forbidden("Use the person's exact selected connection; choose a new connection before changing accounts".into()));
        }
        let (binding, approval) =
            authority::admission_bindings(db, chat, connection_id, &consent, instruction_covered)
                .await?;
        let needs_connection_consent = service.user_id == chat.user_id
            && !shared_platform_model(chat, &service, operation, target)
            && !super::execution_permission_dispatch::covers(
                chat,
                crate::models::execution_permission::ExecutionFloor::SharedConnectionConsent,
                connection_id,
            );
        if pool {
            super::shared_agent_transport::require_ready(db).await?;
            pools::pin_shared_pool(db, chat, connection_id, &binding, operation).await?;
        }
        if needs_connection_consent
            && let Some(refusal) =
                super::shared_agent_consent::prompt(db, chat, access, &service, &binding, operation)
                    .await?
        {
            return Ok(Decision {
                refusal: Some(refusal),
                admission: None,
                automatic: None,
            });
        }
        // Connection consent is independent of the actor's action policy.
        // Always may remember a connection; it never bypasses an action card.
        let gate = acks::confirmation_needed_with_org(
            db,
            chat,
            facts,
            false,
            if instruction_required {
                acks::OrgInstructionRequirement::Required
            } else {
                acks::OrgInstructionRequirement::None
            },
        )
        .await?;
        let gate = super::image_publication::publication_gate(
            operation,
            gate,
            facts,
            instruction_required,
        );
        let gate = super::execution_permission_dispatch::risk_gate(chat, connection_id, gate);
        if let Some(need) = gate.ask() {
            let args = json!({"connection_id": connection_id, "execution_binding": approval,
                "operation": operation, "acknowledgement_id": acknowledgement});
            if let Some(refusal) =
                acks::confirm_action(db, chat, "nyxid.service_execution", &args, &need, summary)
                    .await?
            {
                let refusal = if instruction_required {
                    attach_org_offer(db, chat, &service, &approval, operation, refusal).await?
                } else {
                    refusal
                };
                return Ok(Decision {
                    refusal: Some(refusal),
                    admission: None,
                    automatic: None,
                });
            }
        }
        let permit = if needs_connection_consent {
            match super::shared_agent_consent::authorize(
                db, chat, access, &service, &binding, operation,
            )
            .await?
            {
                Ok(permit) => Some(permit),
                Err(refusal) => {
                    return Ok(Decision {
                        refusal: Some(refusal),
                        admission: None,
                        automatic: None,
                    });
                }
            }
        } else {
            None
        };
        return Ok(Decision {
            refusal: None,
            automatic: gate.auto_allowed(),
            admission: Some(Admission {
                supervisor_write: None,
                bound_skill_read: false,
                owner_instruction_receipt: instruction_covered,
                shared_detached: None,
                shared_permit: permit,
                connection: connection_id.into(),
                binding,
                execution: target
                    .map(|target| execution_projection_digest(target, !target.credential_deferred)),
                execution_credential: target.is_none_or(|target| !target.credential_deferred),
                operation: digest(operation.clone()),
                operation_identity: operation.clone(),
                native_execution: None,
                read: facts.class == acks::OwnerActionClass::Read,
                api_key_id: chat.api_key_id.clone(),
                summary: summary.into(),
                job_id: None,
                async_continuation: None,
                chat: chat.clone(),
            }),
        });
    }
    let org = match owner_kind {
        Some(kind) => kind.is_org(),
        None => db
            .collection::<crate::models::user::User>("users")
            .find_one(doc! {"_id":effective_owner,"is_active":true})
            .await?
            .ok_or_else(|| AppError::Forbidden("Service owner unavailable".into()))?
            .user_type
            .is_org(),
    };
    if org {
        scope(chat)?;
    }
    let access =
        super::org_service::resolve_owner_access(db, &chat.user_id, effective_owner).await?;
    let eligible = match &access {
        super::org_service::OwnerAccess::Direct
        | super::org_service::OwnerAccess::AsOrgAdmin { .. } => true,
        super::org_service::OwnerAccess::AsOrgMember { role, .. } => {
            role.can_proxy() && !service.admin_only
        }
        super::org_service::OwnerAccess::Forbidden => false,
    };
    if !eligible || !access.allows_resource(connection_id) {
        return Err(AppError::Forbidden("Service access revoked".into()));
    }
    let (binding, approval) = if raw {
        Box::pin(authority::model_admission_bindings(
            db,
            chat,
            connection_id,
            &consent,
        ))
        .await?
    } else {
        authority::admission_bindings(db, chat, connection_id, &consent, instruction_covered)
            .await?
    };
    let model_consent = !matches!(consent, ModelConsent::Absent);
    if pool
        && let Some(failure) =
            availability::pool_predispatch_failure(db, chat, connection_id, &binding, operation)
                .await?
    {
        return Err(AppError::PoolAttemptTransport(failure));
    }
    let pool_members: Vec<String> = if pool {
        if let Some(id) = operation["pool_id"].as_str() {
            db.collection::<crate::models::service_pool::ServicePool>("service_pools")
                .find_one(doc! {"_id": id, "is_active": true})
                .await?
                .map(|pool| {
                    pool.members
                        .into_iter()
                        .map(|member| member.user_service_id)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let mut args = json!({"connection_id": connection_id, "effective_owner_id": effective_owner,
        "execution_binding": approval, "operation": operation});
    let mut continuation = None;
    if acknowledgement.is_none() && !model_consent && !resource_replay {
        // Only a server-validated owner continuation may present a card implicitly
        // (model bootstrap has no opportunity to add an acknowledgement header).
        if let Some(turn) = chat.turn_id.as_deref() {
            continuation = db
                .collection::<Document>("assistant_messages")
                .find_one(
                    doc! {"user_id": &chat.user_id, "conversation_id": &chat.conversation_id,
                    "turn_id": turn, "role": "user", "continuation_of": {"$type": "string"}},
                )
                .await?
                .and_then(|row| row.get_str("continuation_of").ok().map(str::to_owned));
        }
    }
    // A continuation carries authority for only its card's exact operation.
    // Subsequent tool/model rounds must not implicitly replay a used card.
    if let Some(id) = continuation.as_deref() {
        let bound = db.collection::<Document>(COLLECTION).find_one(doc! {
            "_id": id, "kind": "card_binding", "user_id": &chat.user_id,
            "conversation_id": &chat.conversation_id, "api_key_id": &chat.api_key_id,
            "connection_id": connection_id, "binding": &approval,
            "operation": card_binding::operation_bson(operation).map_err(|_| AppError::Internal("Operation binding failed".into()))?,
            "expires_at": {"$gt": bson::DateTime::now()},
        }).await?;
        if bound.is_none() {
            continuation = None;
        }
    }
    let acknowledgement = acknowledgement.or(continuation.as_deref());
    if let Some(id) = acknowledgement {
        args["acknowledgement_id"] = json!(id);
    }
    let selected = selection::selected(db, chat).await?;
    let explicit = selected.as_ref().is_some_and(|row| {
        row.get_str("connection_id") == Ok(connection_id)
            && selection_matches(row, &service, &approval)
            && row.get("operation").is_none_or(|bound| {
                card_binding::operation_bson(operation).is_ok_and(|current| current == *bound)
            })
    });

    if !explicit
        && let Some(selected) = selected.as_ref()
        && let Ok(selected_id) = selected.get_str("connection_id")
    {
        let selected_service =
            super::user_service_service::find_user_service_by_id(db, selected_id).await?;
        let catalog = selected
            .get_str("catalog_service_id")
            .ok()
            .or_else(|| {
                selected
                    .get_document("operation")
                    .ok()
                    .and_then(|op| op.get_str("provider").ok())
            })
            .or_else(|| {
                selected_service
                    .as_ref()
                    .and_then(|row| row.catalog_service_id.as_deref())
            });
        let same_group = preferences::group_key(selected_id, catalog)
            == preferences::group_key(connection_id, service.catalog_service_id.as_deref());
        let applies = selected.get("operation").is_none_or(|op| {
            card_binding::operation_bson(operation).is_ok_and(|current| current == *op)
        });
        let pool_fallback = pool
            && selected.get_str("selection_source") != Ok("owner")
            && operation["pool_id"].as_str().is_some_and(|pool| {
                selected
                    .get_document("operation")
                    .ok()
                    .and_then(|op| op.get_str("pool_id").ok())
                    == Some(pool)
            })
            && if let Some(row) = selected_service.as_ref() {
                verified_unavailable(db, nodes, chat, row, operation).await?
            } else {
                false
            };
        if (same_group || selected_id == connection_id) && !pool_fallback && applies {
            let (reason, instructions) = match selected_service.as_ref() {
                None => (
                    "selected_connection_unavailable",
                    "The owner already selected this connection, but it is now removed, disabled or inaccessible. Enable or reconnect it in Connections, or restore access. Ask the owner for a replacement only if they want a different account; do not substitute one.",
                ),
                Some(_) if selected_id == connection_id => (
                    "selected_connection_changed",
                    "The selected connection's identity or confirmed operation binding changed. Ask the owner to review the changed connection before selecting it again. Do not use another account.",
                ),
                Some(_) => (
                    "wrong_connection",
                    "The owner already selected an exact connection. Use nyx__search_tools with query set to selected_connection_id to find that connection's tool, preserving the operation and arguments. If it cannot be addressed unambiguously, report that limitation. Do not ask the owner to repeat their selection or use another account.",
                ),
            };
            return Ok(Decision {
                refusal: Some(json!({"error":"service_selection_required",
                    "reason":reason,"selected_connection_id":selected_id,"instructions":instructions})),
                admission: None,
                automatic: None,
            });
        }
    }
    if !explicit && service.catalog_service_id.is_some() {
        let key = db
            .collection::<ApiKey>("api_keys")
            .find_one(doc! {"_id": &chat.api_key_id, "is_active": true})
            .await?
            .ok_or_else(|| AppError::Forbidden("Assistant credential unavailable".into()))?;
        let request_access = super::org_agent_service::resolve_credential_access(db, &key).await?;
        let allowed_services = super::key_service::effective_allowed_service_ids_with_access(
            db,
            &key,
            request_access.as_deref(),
        )
        .await?;
        let (allow_all_nodes, allowed_nodes) =
            super::org_agent_service::key_nodes(db, &key, request_access.as_deref()).await?;
        let inference = matches!(
            operation["kind"].as_str(),
            Some("inference" | "raw_inference")
        );
        let candidates =
            resolution::priority_candidates(db, &chat.user_id, &service, |candidate| {
                (chat.turn_live || candidate.user_id == chat.user_id)
                    && (key.allow_all_services
                        || allowed_services.contains(&candidate.id)
                        || matches!(
                            operation["kind"].as_str(),
                            Some("raw_inference" | "legacy_inference")
                        ))
                    && (allow_all_nodes
                        || candidate
                            .node_id
                            .as_ref()
                            .is_none_or(|id| allowed_nodes.contains(id)))
                    && (candidate.id == connection_id || !pool_members.contains(&candidate.id))
            })
            .await?;
        for candidate in candidates {
            if candidate.id == connection_id {
                break;
            }
            // Eligibility is independent of availability. A connection denied
            // this operation cannot block a permitted lower-ranked connection.
            if let (Some(method), Some(path)) =
                (operation["method"].as_str(), operation["path"].as_str())
            {
                let path = super::proxy_authorization::CanonicalPath::from_mcp_built(path)?;
                let scopes = &key.assistant_operation_scopes;
                if super::agent_operation_scope_service::authorize(
                    scopes,
                    &candidate.id,
                    candidate.catalog_service_id.as_deref(),
                    operation["endpoint_id"].as_str(),
                    method,
                    &path,
                    false,
                    false,
                )
                .is_err()
                {
                    continue;
                }
                if let Some((body, content_type)) = semantic_input {
                    if super::agent_operation_scope_service::check_inputs(
                        scopes,
                        &candidate.id,
                        candidate.catalog_service_id.as_deref(),
                        operation["endpoint_id"].as_str(),
                        method,
                        &path,
                        operation["query"].as_str(),
                        body,
                        content_type,
                    )
                    .is_err()
                    {
                        continue;
                    }
                } else if super::agent_operation_scope_service::applicable(
                    scopes,
                    &candidate.id,
                    candidate.catalog_service_id.as_deref(),
                )
                .any(|scope| scope.operations.iter().any(|op| op.inputs.is_some()))
                {
                    // Without semantic inputs an input-limited alternative is
                    // unproven, never an excuse to widen its grant.
                    continue;
                }
            }
            if verified_unavailable(db, nodes, chat, &candidate, operation).await? {
                continue;
            }
            if !equivalent(&service, &candidate, inference) {
                return Ok(Decision {
                    refusal: Some(json!({"error": "service_target_selection_required",
                    "proposed_connection_id": connection_id, "instructions": "These connections may access different accounts. Ask the owner to start a new message with /service <connection UUID>, followed by their request on the next line. Do not replace an account-specific call with another connection."})),
                    admission: None,
                    automatic: None,
                });
            }
            let endpoints =
                super::service_history::collection::<UserEndpoint>(db, "user_endpoints");
            let load = async |row: &UserService| {
                endpoints
                    .find_one(doc! {"_id": &row.endpoint_id, "user_id": &row.user_id})
                    .await?
                    .ok_or_else(|| AppError::NotFound("Service destination unavailable".into()))
            };
            let (endpoint, proposed) = tokio::try_join!(load(&candidate), load(&service))?;
            if endpoint.url != proposed.url
                || endpoint.openapi_spec_url != proposed.openapi_spec_url
            {
                continue;
            }

            return Ok(Decision {
                refusal: Some(json!({"error": "service_priority_required",
                "preferred_connection_id": candidate.id, "preferred_connection_slug": candidate.slug,
                "instructions": "Propose this exact connection for the same operation. Do not change the requested account, resource, provider or model. The owner can select another connection for one turn with /service <connection UUID>. Policy refusal, declined consent, invalid arguments, missing resources and empty results are not outages."})),
                admission: None,
                automatic: None,
            });
        }
    }
    if chat.guest && !instruction_required {
        return Ok(Decision {
            refusal: None,
            admission: Some(Admission {
                supervisor_write: None,
                bound_skill_read: false,
                owner_instruction_receipt: false,
                shared_detached: None,
                shared_permit: None,
                connection: connection_id.into(),
                binding,
                execution: target.map(|target| {
                    execution_projection_digest(target, !pool && !target.credential_deferred)
                }),
                execution_credential: !pool
                    && target.is_none_or(|target| !target.credential_deferred),
                operation: digest(operation.clone()),
                operation_identity: operation.clone(),
                native_execution: None,
                read: facts.class == acks::OwnerActionClass::Read,
                api_key_id: chat.api_key_id.clone(),
                summary: summary.to_owned(),
                job_id: None,
                async_continuation: None,
                chat: chat.clone(),
            }),
            automatic: None,
        });
    }
    // Enabling this binding explicitly delegates model-only guest use. Its
    // hidden setup is a fenced, tool-free model call paid from that same budget,
    // not a member selecting an org connection or a guest asking for a card.
    let org_guest_setup = operation["kind"] == "raw_inference"
        && chat
            .org_agent_access
            .as_ref()
            .and_then(|a| a.channel())
            .is_some_and(|a| a.execution().guest)
        && super::assistant_guest_model_setup::is_setup(db, &chat.conversation_id).await?;
    box_confirmation(move || async move {
        let creation = match super::oauth_app_consent::card::marker(
            db, chat, target, effective_owner, service.catalog_service_id.as_deref(),
            operation, gateway_config, acknowledgement,
        ).await {
            Err(AppError::AssistantMissingAccess(details)) => {
                return Ok(Decision { refusal: Some(*details), admission: None, automatic: None });
            }
            other => other?,
        };
        if let Some(marker)=&creation {
            args["cma_creation"]=json!(marker);
        }
        let summary = if org {
            let owner = db
                .collection::<crate::models::user::User>("users")
                .find_one(doc! {"_id": effective_owner, "is_active": true})
                .await?
                .ok_or_else(|| AppError::Forbidden("Organization unavailable".into()))?;
            format!(
                "Organization connection in {}: {}",
                super::assistant_card_text::label(
                    owner
                        .display_name
                        .as_deref()
                        .unwrap_or(owner.slug.as_deref().unwrap_or("this organization"))
                ),
                summary
            )
        } else {
            summary.to_owned()
        };
        let gate = if archive_leg && !org && !instruction_required && super::zoho_lark_transfer::chat::available(chat) {
            // Only the fixed transfer helper constructs this projection. Its POSTs
            // run after the owner card, inside the unique transfer claim. Generic
            // service grants, credential checks and HTTP egress fences still apply.
            acks::Gate::Proceed
        } else if resource_replay && acknowledgement.is_some() {
            acks::Gate::Ask(acks::ConfirmationNeed { org_instruction: if instruction_required { acks::OrgInstructionRequirement::Required } else { acks::OrgInstructionRequirement::None }, class: facts.class, mode: None, webhook: false, policy: true, delegation: false })
        } else { acks::confirmation_needed_with_org(db, chat, facts,
            (org && !model_consent && !instruction_covered && !org_guest_setup)
                || operation.get("attachment_upload").is_some(),
            if instruction_required { acks::OrgInstructionRequirement::Required } else { acks::OrgInstructionRequirement::None }).await? };
        let gate = super::image_publication::publication_gate(
            operation, gate, facts, instruction_required,
        );
        let gate = super::execution_permission_dispatch::risk_gate(chat, connection_id, gate);
        let gate=if creation.is_some() {
            // Keep any stronger floor and require the owner's signed grant
            // even when the ordinary action policy permits automatic writes.
            let mut need=gate.ask().unwrap_or(acks::ConfirmationNeed{
                org_instruction:acks::OrgInstructionRequirement::None,class:facts.class,mode:None,
                webhook:false,policy:true,delegation:true,
            });
            need.delegation=true;
            acks::Gate::Ask(need)
        } else {gate};
        if gate.ask().is_some() {
            // Legacy idle calls can retain their existing automatic behavior, but
            // cannot mint or redeem turn-bound consent without an admitted turn.
            scope(chat)?;
        }
        if let Some(need) = gate.ask()
            && let Some(refusal) =
                super::guild::worker::authorization::reviews::service_card(chat, &args, semantic_input,
                    Box::pin(async {
                        if let Some(display)=display.filter(|_|chat.guild.is_some()) {
                            acks::confirm_presented(db,chat,"nyxid.service_execution",&args,&need,&summary,display).await
                        } else {
                            acks::confirm_action(db,chat,"nyxid.service_execution",&args,&need,&summary).await
                        }
                    }))
                    .await?
        {
            if refusal["error"] == "acknowledgement_required"
                && let Some(id) = refusal["acknowledgement_id"].as_str()
            {
                let mut fields=doc! {
                            "kind": "card_binding", "user_id": &chat.user_id, "conversation_id": &chat.conversation_id,
                            "api_key_id": &chat.api_key_id, "turn_id": &chat.turn_id, "connection_id": connection_id,
                            "owner_id": effective_owner, "catalog_service_id": &service.catalog_service_id,
                            "binding": &approval, "operation": card_binding::operation_bson(operation).map_err(|_| AppError::Internal("Operation binding failed".into()))?,
                            "expires_at": bson::DateTime::from_chrono(Utc::now() + Duration::minutes(25)),
                        };
                if let Some(marker)=creation {
                    fields.insert("cma_creation",marker);
                }
                card_binding::publish(db,chat,id,fields).await?;
            }
            let mut refusal = refusal;
            if instruction_required {
                refusal = attach_org_offer(db, chat, &service, &approval, operation, refusal).await?;
            }
            return Ok(Decision { refusal: Some(refusal), admission: None, automatic: None });
        }
        Ok(Decision {
            refusal: None,
            admission: Some(Admission {
                supervisor_write: None,
                bound_skill_read: false,
                owner_instruction_receipt: instruction_covered,
                shared_detached: None,
                shared_permit: None,
                connection: connection_id.into(),
                binding,
                execution: target.map(|target| execution_projection_digest(target, !pool && !target.credential_deferred)),
                execution_credential: !pool && target.is_none_or(|target| !target.credential_deferred),
                operation: digest(operation.clone()),
                operation_identity: operation.clone(),
                native_execution: None,
                read: facts.class == acks::OwnerActionClass::Read,
                api_key_id: chat.api_key_id.clone(),
                summary: summary.to_owned(),
                job_id: None,
                async_continuation: None,
                chat: chat.clone(),
            }),
            automatic: gate.auto_allowed(),
        })
    })
    .await
}

/// Card identity excludes the temporary chat key and its expiry. Live
/// grants, inputs, reviewer and turn authority are checked on every retry.
pub(crate) async fn workspace_connection(
    db: &Database,
    owner: &str,
    id: &str,
) -> AppResult<Option<String>> {
    let Some(route) = super::proxy_service::read_connection_authority(db, owner, id).await? else {
        return Ok(None);
    };
    if route.org_routing.is_some() || route.pool_selection.is_some() {
        return Ok(None);
    }
    let target = &route.target;
    Ok(Some(digest(json!([
        owner,
        id,
        route.api_key_id,
        route.credential_epoch,
        route.master_credential_revision,
        route.master_credential,
        route.credential_source,
        route.node_id,
        target.service.id,
        target.base_url,
        target.auth_method,
        target.auth_key_name,
        target.service.auth_scheme,
        target.service.destination_targets
    ]))))
}

async fn attach_org_offer(
    db: &Database,
    chat: &acks::ChatAuthority,
    service: &UserService,
    binding: &str,
    operation: &Value,
    refusal: Value,
) -> AppResult<Value> {
    let refusal =
        super::assistant_connection_service::org_refusal(db, chat, service, refusal).await?;
    if let Some(id) = refusal["acknowledgement_id"].as_str() {
        card_binding::publish(db,chat,id,doc! {
            "kind":"card_binding","user_id":&chat.user_id,"conversation_id":&chat.conversation_id,
            "api_key_id":&chat.api_key_id,"turn_id":&chat.turn_id,"connection_id":&service.id,
            "owner_id":&service.user_id,"catalog_service_id":&service.catalog_service_id,
            "binding":binding,"operation":card_binding::operation_bson(operation).map_err(|_| AppError::Internal("Operation binding failed".into()))?,
            "expires_at":bson::DateTime::from_chrono(Utc::now()+Duration::minutes(25))
        }).await?;
    }
    Ok(refusal)
}

#[cfg(test)]
fn execution_digest(target: &super::proxy_service::ProxyTarget) -> String {
    execution_projection_digest(target, true)
}

/// Held execution projections never leave this process. A random process key
/// binds credential equality without producing a reusable unkeyed fingerprint.
/// Persisted consent and connection bindings use their separate versioned inputs.
fn held_credential_fingerprint(credential: &[u8]) -> String {
    use crate::crypto::hmac_keys::HmacKeyInit;
    use hmac::{Hmac, Mac};
    use rand::Rng;
    use std::sync::LazyLock;
    use zeroize::Zeroizing;

    static KEY: LazyLock<Zeroizing<[u8; 32]>> = LazyLock::new(|| {
        let mut key = Zeroizing::new([0; 32]);
        crate::crypto::os_rng().fill_bytes(key.as_mut());
        key
    });
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(KEY.as_ref())
        .expect("HMAC-SHA256 accepts a 32-byte key");
    mac.update(b"nyxid:assistant-held-execution-credential:v1\0");
    mac.update(credential);
    hex::encode(mac.finalize().into_bytes())
}

fn execution_projection_digest(
    target: &super::proxy_service::ProxyTarget,
    credential: bool,
) -> String {
    let mut projection = json!({"url": target.base_url, "target": target.target_id, "auth_method": target.auth_method,
        "auth_key_name": target.auth_key_name, "auth_scheme": target.service.auth_scheme,
        "custom_user_agent": target.service.custom_user_agent, "category": target.service.service_category,
        "requires_user_credential": target.service.requires_user_credential, "credential": credential.then(|| held_credential_fingerprint(target.credential.as_bytes())),
        "catalog_headers": target.catalog_header_binding(std::convert::identity), "connection_headers": target.user_service_default_headers,
        "identity": [target.service.identity_propagation_mode.clone(), target.service.delegation_token_scope.clone()],
        "identity_fields": [target.service.identity_include_user_id, target.service.identity_include_email, target.service.identity_include_name,
            target.service.forward_access_token, target.service.inject_delegation_token],
        "audience": target.service.identity_jwt_audience, "policy": target.service.proxy_operation_policy,
        "exchange": target.service.token_exchange_config, "ws": target.ws_frame_injections});
    if target.service.identity_include_principal {
        projection["identity_include_principal"] = json!(true);
    }
    if target.service.identity_include_client {
        projection["identity_include_client"] = json!(true);
    }
    if let Some(issuer) = &target.service.identity_token_issuer {
        projection["identity_token_issuer"] = json!(issuer);
    }
    digest(projection)
}

#[cfg(test)]
#[path = "assistant_service_execution_tests.rs"]
mod tests;
