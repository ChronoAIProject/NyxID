//! Assistant-only, human-authored permission requests. No legacy prompt is authority here.
use super::*;
use crate::models::{
    approval_request::{ApprovalRequest, COLLECTION_NAME as REQUESTS},
    assistant_conversation::AssistantConversation,
    execution_proposal::{Choice, ExecutionProposal, PreparedEffect, Proposal, Review},
};
use chrono::Duration;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

mod batch;
pub(crate) mod continuation;
pub(in crate::services::execution_permission_dispatch) mod effects;
mod lifecycle;
mod local;
#[cfg(test)]
pub(crate) mod owner_lookup_test;

mod presentation;
pub(crate) mod record;
mod resume;
use record::{Arm, Field, Slot};
pub(crate) mod v2;
pub(crate) mod v3;
#[cfg(test)]
pub(crate) use batch::legacy_window_identity_for_test;
pub(crate) use batch::{
    checkpoint_identity, completion_identity, fence_checkpoint,
    fence_settlement as fence_retained_settlement, filter_decisions,
    record_admission as record_owner_admission, retained_identity_matches, retained_turn,
    window_identity,
};
pub(crate) use continuation::ResumeOutcome;
pub(crate) use effects::ensure_indexes as ensure_owner_continuation_indexes;

pub(crate) use lifecycle::{cancel_in_session, sweep};
pub(crate) use presentation::delivery_notice;
#[cfg(test)]
pub(crate) use resume::{RESUME_BOUNDARY, ResumeBoundaryHook};
pub(crate) use resume::{Resume, result_for_human, resume_turn};
use v3::{AssistantVersion, assistant_selector};
pub(crate) const READINESS: &str = "permissions:execution-authoring-v1";
pub(crate) const MAX_PAYLOAD: usize = 256 * 1024;

#[cfg(test)]
pub(crate) type ModelApprovalHook = std::sync::Arc<
    dyn Fn(Database, ApprovalRequest) -> futures::future::BoxFuture<'static, ()> + Send + Sync,
>;
#[cfg(test)]
tokio::task_local! {
    pub(crate) static MODEL_APPROVAL_ABORT_AFTER_BIND: bool;
    pub(crate) static MODEL_APPROVAL_DELAY: std::time::Duration;
    pub(crate) static MODEL_APPROVAL_PREPARE: ModelApprovalHook;
    pub(crate) static MODEL_APPROVAL_SETTLED: Option<tokio::sync::watch::Receiver<()>>;
}

fn missing() -> AppError {
    AppError::NotFound("Permission request not found".into())
}
fn conflict() -> AppError {
    AppError::Conflict("Permission review is no longer current".into())
}
fn audit_key() -> AppResult<&'static [u8]> {
    super::super::audit_service::audit_chain_hmac_key()
        .ok_or_else(|| AppError::Internal("Audit chain unavailable".into()))
}
pub(super) fn fingerprint(value: &impl Serialize) -> AppResult<String> {
    super::super::audit_service::keyed_fingerprint(
        Some(audit_key()?),
        b"execution-proposal-v1",
        &serde_json::to_vec(value).map_err(encoding)?,
    )
    .ok_or_else(refused)
}
fn label(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect()
}
fn operation_label(method: &str, path: &str) -> String {
    // Proxy paths are relative. Display their HTTP spelling without changing
    // the retained payload, digest or operation identity.
    let path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    format!("{} {}", method, label(&path))
}
fn binary(bytes: Vec<u8>) -> bson::Binary {
    bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes,
    }
}

pub(crate) fn supported_chat(chat: &acks::ChatAuthority) -> bool {
    chat.turn_live
        && !chat.turn_stopped
        && !chat.guest
        && !chat.execution_unsupported
        && !chat.execution_voice_task
        && !chat.platform_thread
        && chat.platform_origin.is_none()
        && chat.channel_adapter_origin.is_none()
        && chat.confirmation_policy.is_none()
        && chat.execution_task.is_some()
        && (chat.org_agent_access.is_none()
            || chat
                .org_agent_access
                .as_ref()
                .is_some_and(|a| a.shared().is_some())
            || chat.collaboration_thread)
}

/// All reusable uses must have this closed transport shape, including requests
/// arriving after authoring. Arbitrary headers and non-JSON bodies cannot be scoped.
pub(super) fn reusable_shape(
    method: &str,
    body: &[u8],
    content_type: Option<&str>,
    headers: &[(String, String)],
) -> bool {
    headers.iter().all(|(k, v)| {
        k.eq_ignore_ascii_case("content-type")
            && v.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    }) && if matches!(method, "GET" | "HEAD" | "OPTIONS" | "DELETE") {
        body.is_empty()
    } else {
        content_type.is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        }) && serde_json::from_slice::<serde_json::Value>(body).is_ok()
    }
}

fn retain(effect: &Effect<'_>, context: &RequestContext) -> Result<PreparedEffect, &'static str> {
    if effect.target.service.slug == "llm-openai-codex" {
        return Err("destination_not_retainable");
    }
    if super::effect_path(
        effect.path,
        effect.endpoint,
        Some(context),
        effect.rest_path,
    )
    .map_err(|_| "path_not_retainable")?
    .is_none()
    {
        return Err("path_not_retainable");
    }
    retainable_path(effect.path)?;
    if effect.body.len() > MAX_PAYLOAD {
        return Err("payload_too_large");
    }
    if !effect.body.is_empty()
        && (!effect.content_type.is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        }) || serde_json::from_slice::<serde_json::Value>(effect.body).is_err())
    {
        return Err("body_not_retainable");
    }
    if effect.headers.iter().any(|(k, _)| {
        matches!(
            k.to_ascii_lowercase().as_str(),
            "authorization" | "cookie" | "x-api-key" | "proxy-authorization"
        )
    }) {
        return Err("credential_header_not_retainable");
    }
    Ok(PreparedEffect {
        supervisor: context.supervisor.get().cloned(),
        destination: Some(crate::models::execution_proposal::PreparedDestination {
            target_id: effect.target.target_id.clone(),
            origin: effect.target.base_url.clone(),
        }),

        generated_correlation: context.generated_correlation.get().cloned(),
        connection: effect.connection.into(),
        catalog: effect.target.service.id.clone(),
        method: effect.method.into(),
        path: effect.path.into(),
        query: effect.query.map(str::to_owned),
        body: String::from_utf8(effect.body.to_vec()).map_err(|_| "body_not_retainable")?,
        headers: effect.headers.to_vec(),
        endpoint: effect.endpoint.map(str::to_owned),
    })
}

fn retainable_path(path: &str) -> Result<(), &'static str> {
    let invalid = || "path_not_retainable";
    if !path.is_ascii()
        || path
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(invalid());
    }
    // This parser validates every %HH and refuses encoded separators, nested
    // encodings and decoded dot segments. It is validation only: keep the
    // original forwarding bytes in the encrypted effect and its digest.
    CanonicalPath::from_mcp_built(path).map_err(|_| invalid())?;
    let decoded = urlencoding::decode(path).map_err(|_| invalid())?;
    if !decoded.is_ascii()
        || decoded
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(invalid());
    }
    Ok(())
}
fn scope(
    effect: &Effect<'_>,
    context: &RequestContext,
    endpoint: Option<&Document>,
    reusable: bool,
) -> AppResult<crate::models::agent_operation_scope::AgentOperationScope> {
    use crate::models::agent_operation_scope::{AgentOperationScope, ScopedOperation};
    use crate::models::downstream_service::{ProxyOperationRule, ProxyPathConstraint};
    use crate::services::proxy_authorization;
    let path = super::effect_path(
        effect.path,
        effect.endpoint,
        Some(context),
        effect.rest_path,
    )?
    .ok_or_else(conflict)?;
    let rule = if let Some(endpoint) = endpoint {
        let endpoint: crate::models::service_endpoint::ServiceEndpoint =
            bson::from_document(endpoint.clone()).map_err(encoding)?;
        if !endpoint.method.eq_ignore_ascii_case(effect.method) {
            return Err(conflict());
        }
        proxy_authorization::rule_from_endpoint(
            &endpoint.method,
            &endpoint.path,
            endpoint.parameters.as_ref(),
        )?
    } else {
        // Concrete data never enters the admin template grammar. Existing exact
        // path-value rules pin each generated capture, including ':' and '('.
        // MultiSegment permits literal colons without inventing a custom verb;
        // exact single-segment values prevent it from widening the request.
        let concrete = path.as_policy_path();
        let mut rule = ProxyOperationRule {
            method: effect.method.into(),
            path_template: "/".into(),
            ..Default::default()
        };
        if concrete != "/" {
            rule.path_template = format!(
                "/{}",
                concrete[1..]
                    .split('/')
                    .enumerate()
                    .map(|(index, _)| {
                        let name = format!("segment{index}");
                        rule.path_parameter_constraints
                            .insert(name.clone(), ProxyPathConstraint::MultiSegment);
                        format!("{{{name}}}")
                    })
                    .collect::<Vec<_>>()
                    .join("/")
            );
        }
        rule
    };
    let arguments = proxy_authorization::match_path_arguments(&rule, &path).ok_or_else(conflict)?;
    let path_inputs = arguments
        .iter()
        .map(|(name, value)| {
            (
                name.clone(),
                nyxid_permissions::ValueRule::Exact {
                    value: json!(value),
                },
            )
        })
        .collect();
    let mut query = std::collections::BTreeMap::new();
    for (k, v) in url::form_urlencoded::parse(effect.query.unwrap_or("").as_bytes()) {
        if query
            .insert(
                k.to_string(),
                nyxid_permissions::google::QueryParameter {
                    required: true,
                    rule: nyxid_permissions::ValueRule::Exact { value: json!(v) },
                },
            )
            .is_some()
        {
            return Err(conflict());
        }
    }
    let body = if effect.body.is_empty() {
        None
    } else {
        Some(nyxid_permissions::google::JsonShape::Exact {
            value: serde_json::from_slice(effect.body).map_err(encoding)?,
        })
    };
    let inputs = nyxid_permissions::values::InputRules {
        path: path_inputs,
        query: reusable.then_some(query),
        body: if reusable { body } else { None },
    };
    inputs
        .validate(
            effect.method,
            &arguments.keys().map(String::as_str).collect(),
        )
        .map_err(|_| conflict())?;
    inputs
        .check(&arguments, effect.query, effect.body, effect.content_type)
        .map_err(|_| conflict())?;

    Ok(AgentOperationScope {
        revision: 1,
        catalog_service_id: Some(effect.target.service.id.clone()),
        operations: vec![ScopedOperation {
            endpoint_id: effect.endpoint.map(str::to_owned),
            rule,
            inputs: Some(inputs),
            ..Default::default()
        }],
    })
}

fn scope_covers(
    context: &RequestContext,
    effect: &Effect<'_>,
    compiled: &ExecutionContract,
) -> AppResult<bool> {
    let path = super::effect_path(
        effect.path,
        effect.endpoint,
        Some(context),
        effect.rest_path,
    )?
    .ok_or_else(conflict)?;
    Ok(contract::operation_covered(
        &compiled.operations,
        &contract::Request {
            now: Utc::now(),
            subject: &compiled.subject,
            binding: &compiled.binding,
            audience: &compiled.context.audience,
            conversation_id: "",
            operation: contract::PreparedOperation {
                id: &context.operation_id,
                digest: "",
                catalog_service_id: Some(&effect.target.service.id),
                endpoint_id: effect.endpoint,
                method: effect.method,
                path: &path,
                query: effect.query,
                body: effect.body,
                content_type: effect.content_type,
            },
            task: None,
            resource: None,
            floors: effect.floors,
            authority: contract::LiveAuthority::Allowed,
            eligible_decider: true,
            claim: contract::ClaimState::Available,
            delegation_ceilings: &[],
        },
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn create(
    db: &Database,
    keys: &Arc<EncryptionKeys>,
    context: &RequestContext,
    chat: &acks::ChatAuthority,
    effect: &Effect<'_>,
    subject: Subject,
    binding: ConnectionBinding,
    audience: Audience,
    digest: String,
    snapshot: &authority::Snapshot,
    gaps: &[contract::Gap],
) -> AppResult<Option<ApprovalRequest>> {
    if !supported_chat(chat) || effect.floors.is_empty() {
        return Ok(None);
    }
    if effect.floors.iter().any(|f| !contract::satisfiable(*f)) {
        return Err(refused());
    }
    let mut endpoint_row = None;
    let endpoint_digest = if let Some(id) = effect
        .endpoint
        .filter(|id| *id != super::super::mcp_service::GENERIC_PROXY_ENDPOINT_ID)
    {
        let Some(row) = db
            .collection::<Document>("service_endpoints")
            .find_one(doc! {"_id":id,"service_id":&effect.target.service.id})
            .await?
        else {
            tracing::info!(
                reason = "endpoint_not_recoverable",
                "Execution proposal uses legacy prompts"
            );
            return Ok(None);
        };
        let digest = endpoint_digest(&row)?;
        endpoint_row = Some(row);
        Some(digest)
    } else {
        None
    };
    let retained = match retain(effect, context) {
        Ok(v) => v,
        Err(reason) => {
            tracing::info!(reason, "Execution proposal uses legacy prompts");
            return Ok(None);
        }
    };
    let encoded = Zeroizing::new(serde_json::to_vec(&retained).map_err(encoding)?);
    // Reserve room for the envelope's wrapped key/nonce/tag as well as plaintext.
    if encoded.len() + 2048 > MAX_PAYLOAD {
        tracing::info!(
            reason = "payload_too_large",
            "Execution proposal uses legacy prompts"
        );
        return Ok(None);
    }
    super::super::security_readiness_service::require_serving(db, READINESS).await?;
    let task = chat.execution_task.as_ref().ok_or_else(refused)?.clone();
    if task.actor_user_id != chat.user_id || task.audience != audience {
        return Err(refused());
    }
    let now = Utc::now();
    let end = (now + Duration::minutes(10)).min(task.hard_deadline);
    let id = Uuid::new_v4().to_string();
    let mut reusable = reusable_shape(
        effect.method,
        effect.body,
        effect.content_type,
        &scope_headers(
            effect.headers,
            context.generated_correlation.get().map(String::as_str),
        ),
    ) && !sensitive_inputs(effect);
    let compiled = scope(effect, context, endpoint_row.as_ref(), reusable).or_else(|error| {
        if reusable {
            reusable = false;
            scope(effect, context, endpoint_row.as_ref(), false)
        } else {
            Err(error)
        }
    });
    let operations = match compiled {
        Ok(v) => v,
        Err(_) => {
            tracing::info!(
                reason = "inputs_not_representable",
                "Execution proposal uses legacy prompts"
            );
            return Ok(None);
        }
    };
    let contract = ExecutionContract {
        subject,
        binding,
        context: ExecutionContext {
            audience,
            conversation: ConversationScope::Exact {
                conversation_id: chat.conversation_id.clone(),
            },
        },
        operations,
        resource_policy: None,
        validity: Validity::Operation {
            operation_id: context.operation_id.clone(),
            prepared_digest: digest.clone(),
            expires_at: end,
        },
        satisfies: effect.floors.to_vec(),
        revision: 1,
    };
    if !scope_covers(context, effect, &contract)? {
        tracing::info!(
            reason = "scope_not_representable",
            "Execution proposal uses legacy prompts"
        );
        return Ok(None);
    }
    let authority_digest = snapshot.digest();
    let gap_key = fingerprint(
        &json!({"subject":contract.subject,"binding":contract.binding,"context":contract.context,"task":task.task,"epoch":task.epoch,"deadline":task.hard_deadline,"key":chat.api_key_id,"occurrence_turn":chat.turn_id,"digest":digest,"authority":authority_digest,"floors":effect.floors,"compiler":1,"report_to":chat.report_to}),
    )?;

    let gap_key = if let Some(source) = &task.channel_source {
        fingerprint(&json!({"legacy_gap":gap_key,"channel_source":source,"envelope":4}))?
    } else {
        gap_key
    };

    let mut choices = vec![("operation", "This operation", contract.validity.clone())];
    if reusable {
        choices.extend([
            (
                "task",
                "This task",
                Validity::Task {
                    task: task.task.clone(),
                    hard_deadline: task.hard_deadline,
                },
            ),
            (
                "window",
                "For one hour",
                Validity::Window {
                    starts_at: now,
                    ends_at: now + Duration::hours(1),
                },
            ),
            (
                "persistent",
                "Until revoked or this account binding changes",
                Validity::Persistent,
            ),
        ]);
    }
    let mut choices = choices
        .into_iter()
        .map(|(id, label, validity)| {
            Ok(Choice {
                conversation_scope: None,
                id: id.into(),
                label: label.into(),
                digest: fingerprint(&json!({"scope":contract,"choice":validity}))?,
                validity,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    let version = if retained.supervisor.is_some() {
        AssistantVersion::V5.require_serving(db).await?;
        AssistantVersion::V5
    } else {
        v3::choose_version(db, &contract, reusable).await?
    };
    let (encrypted, payload_context_version) = Slot::Assistant(version)
        .seal(keys, &id, &chat.user_id, Field::Payload, &encoded)
        .await?;
    if encrypted.len() > MAX_PAYLOAD {
        tracing::info!(
            reason = "encrypted_payload_too_large",
            "Execution proposal uses legacy prompts"
        );
        return Ok(None);
    }
    if version == AssistantVersion::V3 {
        choices.push(v3::choice(&contract)?);
    }
    let p = Proposal {
        program: crate::services::service_tool_outcome::program_active(),
        program_accepted: false,
        owner_continuation: None,
        revision: 1,
        gap_key: gap_key.clone(),
        effect_id: context.operation_id.clone(),
        prepared_digest: digest,
        authority_digest,
        key_id: chat.api_key_id.clone(),
        conversation_id: chat.conversation_id.clone(),
        source_turn_id: chat.turn_id.clone().ok_or_else(refused)?,
        source_credential_id: context.source_credential.get().cloned(),
        endpoint_digest,
        selected_choice_digest: None,
        notification_claimed_at: None,
        wake_at: None,
        maintenance_at: None,
        delivery_abandoned: false,
        independent_request_id: None,
        independent_card_id: None,
        delivered_turn_id: None,
        task,
        report_to: chat.report_to.clone(),
        invocation_id: chat.invocation_id.clone(),
        contract,
        choices,
        review: review(
            db,
            chat,
            effect,
            reusable,
            context.candidates(db, effect.connection).await?,
            gaps,
        )
        .await?,
        payload: Some(binary(encrypted)),
        payload_context_version,
        state: "pending".into(),
        grant_id: None,
        selected_choice: None,
        claim_id: None,
        resume_turn_id: None,
        claimed_at: None,
        result: None,
        http_status: None,
        result_context_version: None,
        failure_code: None,
    };
    let group_binding = super::super::org_group_service::approval_binding(
        db,
        chat.execution_group_id.as_deref(),
        &chat.user_id,
        Some(&chat.api_key_id),
    )
    .await?;
    let request = ApprovalRequest {
        supervisor_write: None,
        fresh_decision: false,
        caller_api_key_id: None,
        approval_protocol: None,
        grant_expiry_days_snapshot: None,
        org_policy: None,
        activity_outcome: None,
        activity_execution: None,
        execution_proposal: Some(version.envelope(p)),
        assistant_group: group_binding,
        id,
        user_id: chat.user_id.clone(),
        service_id: effect.target.service.id.clone(),
        service_name: label(&effect.target.service.name),
        service_slug: label(&effect.target.service.slug),
        requester_type: "user".into(),
        requester_id: chat.user_id.clone(),
        requester_label: Some(label(&chat.agent_name)),
        operation_summary: operation_label(effect.method, effect.path),
        action_description: Some("Review an execution permission for this task".into()),
        http_method: Some(effect.method.into()),
        resource: Some(label(effect.path)),
        verb: None,
        grant_scope: Some(LEGACY_SCOPE.into()),
        tool_name: None,
        tool_call_id: None,
        tool_arguments: None,
        is_destructive: None,
        approval_mode: crate::models::service_approval_config::ApprovalMode::PerRequest,
        status: "pending".into(),
        idempotency_key: format!("execution:v1:{gap_key}"),
        notification_channel: None,
        telegram_message_id: None,
        telegram_chat_id: None,
        expires_at: end,
        decided_at: None,
        decision_channel: None,
        decision_idempotency_key: None,
        notify_user_ids: vec![chat.user_id.clone()],
        from_org_policy: false,
        exact_service: None,
        created_at: now,
    };
    #[cfg(test)]
    if let Ok(hook) = MODEL_APPROVAL_PREPARE.try_with(Clone::clone) {
        hook(db.clone(), request.clone()).await;
    }
    let result = async {
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run((db,chat,&request,snapshot),|session,(db,chat,request,snapshot)|Box::pin(async move {
        let result:AppResult<(ApprovalRequest, Option<crate::services::assistant_activity_decision::ActivityBinding>)>=async {
            require_enrolled(db,&chat.user_id,Some(session)).await?;
            let p=proposal(request)?;
            AssistantVersion::of(request)?.require_serving(db).await?;
            tasks::fence(db,session,&p.task).await?;
            let (row,_,_)=Box::pin(acks::fence(db,chat,session)).await?;
            super::super::assistant_access_policy::require_same_live_turn(chat,&row)?;
            snapshot.fence(db,session).await?;
            fence_endpoint(db,session,p).await?;
            let collection=db.collection::<ApprovalRequest>(REQUESTS);
            // Reused and new proposals both end this model turn. Keep the claim
            // transactional so the watcher cannot beat an uncommitted insert.
            crate::services::assistant_model_observer::before_approval_request(Some(&mut *session)).await?;
            if let Some(existing)=collection.find_one(assistant_selector(doc!{"execution_proposal.v1.gap_key":&p.gap_key})).sort(doc!{"created_at":-1}).session(&mut *session).await? {
                // Denial is task-bound. A pending or dispatched effect is never queued twice.
                let activity = bind_proposal_activity(db, chat, &existing.id, session).await?;
                crate::services::mcp_programs::dispatching();
                return Ok((existing, activity));
            }
            if collection.count_documents(assistant_selector(doc!{"user_id":&chat.user_id,"execution_proposal.v1.task.task":bson::to_bson(&p.task.task).map_err(encoding)?})).session(&mut *session).await?>=32 {return Err(AppError::Forbidden("Too many permission requests for this task".into()));}
            #[cfg(test)]
            if let Ok(delay) = MODEL_APPROVAL_DELAY.try_with(|delay| *delay) {
                eprintln!("model approval claim-to-insert stress: {} ms", delay.as_millis());
                tokio::time::sleep(delay).await;
            }
            collection.insert_one(*request).session(&mut *session).await?;
            audit(db,session,&chat.user_id,"execution_permission_requested",&request.id).await?;
            // Settlement must see the recovery evidence with the refusal, even
            // when the callback is cancelled immediately after commit.
            let activity = bind_proposal_activity(db, chat, &request.id, session).await?;
            // Once this transaction can commit, the independent dispatcher
            // can carry out the effect even if the program future times out.
            crate::services::mcp_programs::dispatching();
            Ok(((*request).clone(), activity))
        }.await;
        super::super::api_key_mutation_service::transaction_result(result)
    })).await.map_err(super::super::api_key_mutation_service::map_transaction_error)
    }.await;
    let result = result.map(|(request, activity)| {
        if let Some(activity) = activity {
            activity.publish_after_commit();
        }
        request
    });
    #[cfg(test)]
    if result.is_ok()
        && let Ok(Some(mut settled)) = MODEL_APPROVAL_SETTLED.try_with(Clone::clone)
    {
        // The test releases the callback only after observing real settlement.
        let _ = settled.changed().await;
    }
    if result.is_err() {
        // The transaction has ended: no approval can still commit behind this
        // refusal. Preserve the base's terminal model outcome on failure too.
        // The creation error is what the caller must see; a failure to record
        // the refusal must not replace it.
        if let Err(error) =
            crate::services::assistant_model_observer::failed_approval_proposal().await
        {
            tracing::warn!(
                error_code = error.error_code(),
                "Model approval refusal was not recorded after a failed proposal"
            );
        }
    }
    result.map(Some)
}

async fn bind_proposal_activity(
    db: &Database,
    chat: &acks::ChatAuthority,
    id: &str,
    session: &mut mongodb::ClientSession,
) -> AppResult<Option<crate::services::assistant_activity_decision::ActivityBinding>> {
    let binding = crate::services::assistant_activity_decision::bind_in_session(
        db, chat, "approval", id, false, session,
    )
    .await?;
    #[cfg(test)]
    if MODEL_APPROVAL_ABORT_AFTER_BIND
        .try_with(|abort| *abort)
        .unwrap_or(false)
    {
        return Err(AppError::Internal(
            "fixture: proposal aborted after activity writes".into(),
        ));
    }
    Ok(binding)
}

/// Called only for a bound lookup or after the proposal transaction commits.
/// A rejected proposal has no independent sender that can take ownership.
pub(super) fn observe_replay(context: &RequestContext, row: &ApprovalRequest) {
    if let Ok(p) = proposal(row) {
        context.observation.replay(&row.status, &p.state);
        if row.status == "rejected" && p.state == "denied" {
            use crate::services::service_tool_outcome::{Disposition, PROGRAM_CALL, StopReason};
            let _ = PROGRAM_CALL.try_with(|slot| {
                let mut call = slot.borrow_mut();
                call.result.disposition = Disposition::NotSent;
                call.result.stop_reason = Some(StopReason::Denied);
            });
        }
    }
}

pub(crate) fn proposal(row: &ApprovalRequest) -> AppResult<&Proposal> {
    match Arm::of(row)? {
        Arm::Assistant(_, p) => Ok(p),
        Arm::V2(_) => Err(conflict()),
    }
}
async fn audit(
    db: &Database,
    session: &mut ClientSession,
    actor: &str,
    event: &str,
    id: &str,
) -> AppResult<()> {
    super::super::audit_service::log_actor_event_in_session(
        db,
        session,
        audit_key()?,
        &super::super::audit_service::AuditActor {
            user_id: actor.into(),
            api_key_id: None,
            api_key_name: None,
            ip_address: None,
            user_agent: None,
        },
        event,
        json!({"request_id":id}),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub approved: bool,
    pub expected_revision: i64,
    pub choice_id: Option<String>,
    pub choice_digest: Option<String>,
    pub idempotency_key: String,
}

/// Human authentication is required by the handler. Live actor/source fences are
/// also applied here, inside the same transaction as the permission and intent.
pub(crate) async fn decide(
    state: &crate::AppState,
    actor: &str,
    id: &str,
    input: &Decision,
) -> AppResult<ApprovalRequest> {
    if input.idempotency_key.is_empty() || input.idempotency_key.len() > 128 {
        return Err(AppError::ValidationError(
            "A bounded decision idempotency key is required".into(),
        ));
    }
    super::super::security_readiness_service::require_serving(&state.db, READINESS).await?;
    super::super::security_readiness_service::require_serving(&state.db, super::READINESS).await?;
    super::super::security_readiness_service::require_serving(
        &state.db,
        super::super::feature_flag_service::EXECUTION_PERMISSIONS_FLAG_KEY,
    )
    .await?;
    let row = state
        .db
        .collection::<ApprovalRequest>(REQUESTS)
        .find_one(doc! {"_id":id,"user_id":actor,"execution_proposal.version":{"$in":[1,2,3,4,5]}})
        .await?
        .ok_or_else(missing)?;
    if row
        .execution_proposal
        .as_ref()
        .is_some_and(|p| p.version == 2)
    {
        return v2::decide(state, actor, id, input).await;
    }
    let p = proposal(&row)?;
    let version = AssistantVersion::of(&row)?;
    version.require_serving(&state.db).await?;
    if row.status != "pending" {
        return replay(&row, input);
    }
    if let Err(error) = tasks::check(&state.db, &p.task).await {
        if error.is_forbidden() {
            expire_pending(&state.db, version, actor, id, "task_unavailable").await?;
        }
        return Err(error);
    }
    let snapshot = match authority::Snapshot::load(
        &state.db,
        &p.contract.binding.connection_id,
        &p.key_id,
        p.source_credential_id.as_deref(),
    )
    .await
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            if error.is_forbidden() {
                expire_pending(&state.db, version, actor, id, "authority_unavailable").await?;
            }
            return Err(error);
        }
    };
    if snapshot.digest() != p.authority_digest {
        expire_pending(&state.db, version, actor, id, "authority_changed").await?;
        return Err(conflict());
    }
    let grant_id = Uuid::new_v4().to_string();
    let mut session = state.db.client().start_session().await?;
    session.start_transaction().and_run((&state.db,actor,id,input,&snapshot,&grant_id),|session,(db,actor,id,input,snapshot,grant_id)|Box::pin(async move {
        let result:AppResult<ApprovalRequest>=async {
            require_enrolled(db,actor,Some(session)).await?;
            let collection=db.collection::<ApprovalRequest>(REQUESTS);
            let mut row=collection.find_one(doc!{"_id":*id,"user_id":*actor}).session(&mut *session).await?.ok_or_else(missing)?;
            let p=proposal(&row)?.clone();
            let version=AssistantVersion::of(&row)?;
            version.require_serving(db).await?;
            if row.status!="pending" {
                return replay(&row,input);
            }
            if p.revision!=input.expected_revision||row.expires_at<=Utc::now(){return Err(conflict());}
            tasks::fence(db,session,&p.task).await?;
            snapshot.fence(db,session).await?;
            let conversations=db.collection::<AssistantConversation>("assistant_conversations");
            let source=conversations.find_one(doc!{"_id":&p.conversation_id,"user_id":*actor,"credential_api_key_id":&p.key_id}).session(&mut *session).await?.ok_or_else(missing)?;
            super::super::assistant_agent_credential_service::authority_in_session(db,&source,session).await?;
            fence_behavior(db,session,&source,&p).await?;
            fence_endpoint(db,session,&p).await?;
            if source.collaboration.is_some(){super::super::collaboration_group_service::runtime::fence_decision(db,&source,actor,session).await?;}
            let current_audience=if let Some(channel)=&p.task.channel_source {
                crate::services::execution_permission_channel::audience(channel)
            } else if let Some(group)=source.collaboration.as_ref().map(|b|&b.group_id).or(source.group_id.as_ref()) {
                let group=db.collection::<crate::models::assistant_group::AssistantGroup>("assistant_groups").find_one(doc!{"_id":group}).session(&mut *session).await?.ok_or_else(missing)?;
                group_audience(&group)
            } else {Audience::Private{user_id:actor.to_string()}};
            if current_audience!=p.contract.context.audience{return Err(conflict());}
            let now=Utc::now();
            let mut updated=p.clone();
            if input.approved {
                let choice=p.choices.iter().find(|c|Some(&c.id)==input.choice_id.as_ref()&&Some(&c.digest)==input.choice_digest.as_ref()).ok_or_else(conflict)?;
                let contract=v3::selected_contract(version,&p,choice)?;
                let grant=ApprovalGrant{org_policy:None,execution_use:None,execution_review:Some(p.review.clone()),execution_last_used_at:None,execution:Some(ExecutionPermission{version:VERSION,v1:Some(contract.clone())}),id:(*grant_id).clone(),user_id:actor.to_string(),service_id:row.service_id.clone(),service_name:row.service_name.clone(),requester_type:row.requester_type.clone(),requester_id:row.requester_id.clone(),requester_label:row.requester_label.clone(),approval_request_id:row.id.clone(),scope:Some(LEGACY_SCOPE.into()),granted_at:now,expires_at:contract::legacy_expiry(&contract.validity),revoked:false,org_scoped:false};
                db.collection::<ApprovalGrant>("approval_grants").insert_one(grant).session(&mut *session).await?;
                updated.grant_id=Some((*grant_id).clone());updated.selected_choice=input.choice_id.clone();updated.selected_choice_digest=input.choice_digest.clone();updated.state="queued".into();updated.wake_at=Some(now);
            } else {
                updated.state = "denied".into();
                updated.payload = None;
                updated.payload_context_version = None;
            }
            row.status=if input.approved{"approved"}else{"rejected"}.into();row.decided_at=Some(now);row.decision_channel=Some("web".into());row.decision_idempotency_key=Some(input.idempotency_key.clone());row.execution_proposal=Some(version.envelope(updated));
            if collection.replace_one(version.selector(doc!{"_id":&row.id,"status":"pending","execution_proposal.v1.revision":p.revision}),&row).session(&mut *session).await?.matched_count!=1{return Err(conflict());}
            let mut event=super::super::assistant_team_service::event("permission_decided",if input.approved{"An execution permission was saved. NyxID will execute the retained operation and report its result; do not reconstruct or repeat it."}else{"The person denied the execution permission. Nothing was sent; do not repeat this request."}.into(),None).bound_to(p.report_to.as_deref()).for_invocation(p.invocation_id.as_deref());
            event.member_use = source.member_use;
            event.execution_task=Some(p.task.clone());event.id=format!("execution-decision:{}",row.id);
            let entry=bson::to_bson(&event).map_err(encoding)?;
            if conversations.update_one(doc!{"_id":&p.conversation_id,"user_id":*actor,"credential_api_key_id":&p.key_id,"pending_events.63":{"$exists":false}},doc!{"$push":{"pending_events":entry},"$inc":{"execution_dispatch_fence":1_i64}}).session(&mut *session).await?.matched_count!=1{return Err(conflict());}
            if source.collaboration.is_some(){super::super::collaboration_group_service::runtime::queue_decision(db,&source,session).await?;}
            audit(db,session,actor,if input.approved{"execution_permission_saved"}else{"execution_permission_denied"},id).await?;
            Ok(row)
        }.await;
        super::super::api_key_mutation_service::transaction_result(result)
    })).await.map_err(super::super::api_key_mutation_service::map_transaction_error)
}

/// Dedicated safe DTO, never serialize the persisted envelope.
#[derive(Clone, Debug, Serialize)]
pub struct ProposalView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub version: u32,
    pub supported: bool,
    pub revision: i64,
    pub state: String,
    pub can_decide: bool,
    pub review_path: String,
    pub review: Option<Review>,
    pub choices: Vec<ChoiceView>,
    pub grant_id: Option<String>,
    pub failure_code: Option<String>,
    pub result_text: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct ChoiceView {
    pub id: String,
    pub digest: String,
    pub label: String,
    pub valid_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_scope: Option<&'static str>,
}
pub(crate) fn view(row: &ApprovalRequest) -> Option<ProposalView> {
    let envelope = row.execution_proposal.as_ref()?;
    if envelope.version == 2 {
        return Some(v2::view(row));
    }
    let p = proposal(row).ok();
    Some(ProposalView {
        source: None,
        result_text: None,
        version: envelope.version,
        supported: p.is_some(),
        revision: p.map_or(0, |p| p.revision),
        state: if row.status == "pending" && row.expires_at <= Utc::now() {
            "expired".into()
        } else {
            p.map_or_else(|| "unsupported".into(), |p| p.state.clone())
        },
        can_decide: p.is_some() && row.status == "pending" && row.expires_at > Utc::now(),
        review_path: p.map_or_else(
            || super::super::assistant_links::AssistantPage::Approvals.path(),
            |p| match &p.contract.context.audience {
                Audience::Group { group_id, .. } => {
                    super::super::assistant_links::AssistantPage::Group { group: group_id }.path()
                }
                _ => super::super::assistant_links::AssistantPage::ReviewCard {
                    conversation: &p.conversation_id,
                    card: &row.id,
                }
                .path(),
            },
        ),
        review: p.map(|p| p.review.clone()),
        choices: p.map_or_else(Vec::new, |p| {
            p.choices
                .iter()
                .map(|c| ChoiceView {
                    context_scope: (envelope.version == 3).then_some(
                        if c.conversation_scope == Some(ConversationScope::SameAudience) {
                            "private_conversations"
                        } else {
                            "current_conversation"
                        },
                    ),
                    id: c.id.clone(),
                    digest: c.digest.clone(),
                    label: c.label.clone(),
                    valid_until: (!matches!(c.validity, Validity::Persistent))
                        .then(|| contract::legacy_expiry(&c.validity).to_rfc3339()),
                })
                .collect()
        }),
        grant_id: p.and_then(|p| p.grant_id.clone()),
        failure_code: p.and_then(|p| p.failure_code.clone()),
    })
}

pub(crate) fn legacy_refusal(row: &ApprovalRequest) -> AppResult<()> {
    if row.execution_proposal.is_some() {
        Err(AppError::Conflict(
            "This permission request requires its human review page".into(),
        ))
    } else {
        Ok(())
    }
}

fn review_header<'a>(name: &str, value: &'a str) -> &'a str {
    if name.eq_ignore_ascii_case("idempotency-key") || secret_key(name) {
        "[redacted]"
    } else {
        value
    }
}

fn secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace('-', "_");
    [
        "password",
        "secret",
        "token",
        "authorization",
        "cookie",
        "api_key",
        "apikey",
        "credential",
        "private_key",
    ]
    .iter()
    .any(|part| key.contains(part))
}
fn sensitive_json(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(fields) => fields
            .iter()
            .any(|(key, value)| secret_key(key) || sensitive_json(value)),
        serde_json::Value::Array(values) => values.iter().any(sensitive_json),
        _ => false,
    }
}
fn sensitive_inputs(effect: &Effect<'_>) -> bool {
    effect.body.len() > 8192
        || effect.query.is_some_and(|q| {
            q.len() > 2048
                || url::form_urlencoded::parse(q.as_bytes()).any(|(key, _)| secret_key(&key))
        })
        || serde_json::from_slice::<serde_json::Value>(effect.body)
            .is_ok_and(|v| sensitive_json(&v))
}
fn redact(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, value) in fields {
                if secret_key(key) {
                    *value = json!("[redacted]");
                } else {
                    redact(value);
                }
            }
        }
        serde_json::Value::Array(values) => values.iter_mut().for_each(redact),
        _ => {}
    }
}
async fn review(
    db: &Database,
    chat: &acks::ChatAuthority,
    effect: &Effect<'_>,
    reusable: bool,
    grants: &[ApprovalGrant],
    gaps: &[contract::Gap],
) -> AppResult<Review> {
    let connection = db
        .collection::<crate::models::user_service::UserService>("user_services")
        .find_one(doc! {"_id":effect.connection,"user_id":effect.owner})
        .await?
        .ok_or_else(refused)?;
    let query = url::form_urlencoded::parse(effect.query.unwrap_or("").as_bytes())
        .map(|(k, v)| {
            (
                k.to_string(),
                if secret_key(&k) {
                    "[redacted]".to_owned()
                } else {
                    v.to_string()
                },
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut body =
        serde_json::from_slice::<serde_json::Value>(effect.body).unwrap_or(serde_json::Value::Null);
    redact(&mut body);
    let inputs=serde_json::to_string(&json!({"query":query,"body":body,"headers":effect.headers.iter().map(|(k,v)|(k,review_header(k,v))).collect::<std::collections::BTreeMap<_,_>>()})).map_err(encoding)?;
    let destination = effect
        .target
        .target_id
        .as_ref()
        .map(|id| {
            format!(
                " · destination {} ({})",
                label(id),
                label(&effect.target.base_url)
            )
        })
        .unwrap_or_default();
    let mut displayed = Review {
        agent:label(&chat.agent_name),
        connection:format!("{} · {} · {}",label(&connection.slug),if effect.owner==chat.user_id{"your connection"}else{"shared connection"},effect.connection.chars().rev().take(8).collect::<String>().chars().rev().collect::<String>()) + &destination,

        operation:operation_label(effect.method,effect.path),
        audience:if let Some(source)=chat.execution_task.as_ref().and_then(|t|t.channel_source.as_ref()) {format!("{} — the original channel chat/thread and everyone who can see it. Decide only in NyxID; the result will be replied there while its source is valid.",label(&source.audience_label))}else if chat.execution_group_id.is_some(){"This group and its current participants".into()}else{"This private conversation".into()},
        scope:if reusable{"Only this exact path, query and JSON input in this conversation"}else{"Only this retained operation, including its exact inputs and headers"}.into(),
        inputs:inputs.chars().filter(|c| !c.is_control()).take(12_000).collect(),
        existing_permission:existing_permissions(grants,gaps),
        added_permission:effect.floors.iter().map(|f|match f {
            ExecutionFloor::AccessModeRisk=>"access-mode review",
            ExecutionFloor::PersonalServiceApproval=>"personal service approval",
            ExecutionFloor::SharedConnectionConsent=>"your consent to this shared agent using this exact connection",
            _=>"A separate required review (not granted)",
        }).collect::<Vec<_>>().join("; "),
        reusable_unavailable:(!reusable).then(||"Only this operation is available: the headers, sensitive values or input size cannot be represented as a reusable permission".into()),
    };
    if chat
        .execution_permission
        .as_ref()
        .is_some_and(|c| c.supervisor().is_some())
    {
        displayed.added_permission.push_str(
            "; every write still requires its separate exact decision in the original owner chat",
        );
    }
    Ok(displayed)
}
fn replay(row: &ApprovalRequest, input: &Decision) -> AppResult<ApprovalRequest> {
    let p = proposal(row)?;
    if row.decision_idempotency_key.as_deref() == Some(input.idempotency_key.as_str())
        && p.revision == input.expected_revision
        && p.selected_choice == input.choice_id
        && p.selected_choice_digest == input.choice_digest
        && (row.status == "approved") == input.approved
    {
        Ok(row.clone())
    } else {
        Err(conflict())
    }
}

pub(super) fn approve_url(frontend_url: &str) -> String {
    format!(
        "{}{}",
        frontend_url.trim_end_matches('/'),
        super::super::assistant_links::AssistantPage::Approvals.path()
    )
}

/// Matching model retries are receipt lookups, including under a reusable grant.
/// Pending/denied/uncertain effects remain task-bound. A completed receipt can
/// authorize a new occurrence only in a different server-admitted turn after
/// settlement delivered that receipt; retries of either original/resume turn join it.
/// A released retained-owner turn also joins prior marked successes in the task,
/// including later reviewed readbacks. Ordinary admitted follow-ups stay independent.
pub(super) async fn existing_effect(
    db: &Database,
    context: &RequestContext,
    chat: &acks::ChatAuthority,
    connection: &str,
    method: &str,
    digest: &str,
    frontend_url: &str,
) -> AppResult<()> {
    let task = chat.execution_task.as_ref().ok_or_else(refused)?;
    // Include the current turn's immutable release in the same bounded lookup.
    // A first-time ordinary call still pays for one no-match proposal query.
    let effect_filter = assistant_selector(doc! {
        "user_id":&chat.user_id,"execution_proposal.v1.key_id":&chat.api_key_id,
        "execution_proposal.v1.conversation_id":&chat.conversation_id,"execution_proposal.v1.task.task":bson::to_bson(&task.task).map_err(encoding)?,
        "execution_proposal.v1.task.epoch":task.epoch,"execution_proposal.v1.contract.binding.connection_id":connection,
        "execution_proposal.v1.prepared_digest":digest,
        "$or":[{"execution_proposal.v1.state":{"$ne":"completed"}},
            {"execution_proposal.v1.owner_continuation.version":{"$in":[1,2,3]}},

            {"execution_proposal.v1.delivered_turn_id":null},
            {"execution_proposal.v1.source_turn_id":&chat.turn_id},
            {"execution_proposal.v1.resume_turn_id":&chat.turn_id}]
    });
    let filter = match continuation::release_filter(chat)? {
        Some(release) => doc! {"$or":[effect_filter,release]},
        None => effect_filter,
    };
    // A task has at most 32 assistant proposals, including the release anchor.
    let rows: Vec<ApprovalRequest> = db
        .collection::<ApprovalRequest>(REQUESTS)
        .find(filter)
        .limit(32)
        .await?
        .try_collect()
        .await?;
    let released = rows.iter().any(|row| {
        proposal(row).is_ok_and(|p| {
            row.status == "approved"
                && p.state == "completed"
                && p.task.actor_user_id == task.actor_user_id
                && row.activity_outcome.as_deref() == Some("completed")
                && p.owner_continuation.as_ref().is_some_and(|marker| {
                    matches!(marker.version, 1..=3)
                        && !marker.blocked
                        && marker.released_turn_id.is_some()
                        && marker.released_turn_id == chat.turn_id
                })
        })
    });
    if released
        && !matches!(method, "GET" | "HEAD" | "OPTIONS")
        && effects::prior_dispatch(db, chat, connection, digest).await?
    {
        return Err(AppError::Conflict(
            "This original task already dispatched this effect under its execution permission. It will not be repeated; review its outcome.".into(),
        ));
    }
    let mut existing = None;
    let mut marked = None;
    for row in rows {
        let p = proposal(&row)?;
        if p.prepared_digest != digest || p.contract.binding.connection_id != connection {
            continue;
        }
        if p.state != "completed"
            || p.delivered_turn_id.is_none()
            || Some(p.source_turn_id.as_str()) == chat.turn_id.as_deref()
            || p.resume_turn_id == chat.turn_id
        {
            existing = Some(row);
            break;
        }
        marked = Some(row);
    }
    if existing.is_none() && marked.is_some() && released {
        existing = marked;
    }
    if let Some(row) = existing {
        observe_replay(context, &row);
        return Err(if row.status == "pending" && row.expires_at > Utc::now() {
            AppError::ApprovalRequired { request_id: row.id }
        } else {
            AppError::ApprovalFailed{request_id:row.id,reason:"This task already has a decision for this operation. Its retained effect will not be repeated; review its status.".into(),approve_url:approve_url(frontend_url)}
        });
    }
    Ok(())
}
async fn fence_behavior(
    db: &Database,
    session: &mut ClientSession,
    source: &AssistantConversation,
    p: &Proposal,
) -> AppResult<()> {
    if let Some(expected) = &p.contract.binding.behavior_digest {
        let agent_id = source.agent_id.as_ref().ok_or_else(refused)?;
        let agent = db
            .collection::<crate::models::assistant_agent::AssistantAgent>("assistant_agents")
            .find_one(doc! {"_id":agent_id,"destroyed_at":null})
            .session(&mut *session)
            .await?
            .ok_or_else(refused)?;
        let policy = db
            .collection::<crate::models::assistant_sharing::AgentSharing>(
                crate::models::assistant_sharing::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":agent_id,"enabled":true})
            .session(&mut *session)
            .await?
            .ok_or_else(refused)?;
        if super::super::shared_agent_consent::behavior_for_agent(&agent, policy.revision)
            != *expected
        {
            return Err(conflict());
        }
        if db
            .collection::<Document>("assistant_agents")
            .update_one(
                doc! {"_id":agent_id},
                doc! {"$inc":{"execution_dispatch_fence":1_i64}},
            )
            .session(session)
            .await?
            .matched_count
            != 1
        {
            return Err(refused());
        }
    }
    Ok(())
}

fn endpoint_digest(row: &Document) -> AppResult<String> {
    let mut row = row.clone();
    for field in ["updated_at", "created_at", "execution_dispatch_fence"] {
        row.remove(field);
    }
    fingerprint(&row)
}
async fn fence_endpoint(db: &Database, session: &mut ClientSession, p: &Proposal) -> AppResult<()> {
    if let Some(expected) = &p.endpoint_digest {
        let id = p
            .contract
            .operations
            .operations
            .first()
            .and_then(|op| op.endpoint_id.as_ref())
            .ok_or_else(refused)?;
        let row = db
            .collection::<Document>("service_endpoints")
            .find_one(doc! {"_id":id})
            .session(&mut *session)
            .await?
            .ok_or_else(refused)?;
        if endpoint_digest(&row)? != *expected {
            return Err(refused());
        }
        if db
            .collection::<Document>("service_endpoints")
            .update_one(
                doc! {"_id":id},
                doc! {"$inc":{"execution_dispatch_fence":1_i64}},
            )
            .session(session)
            .await?
            .matched_count
            != 1
        {
            return Err(refused());
        }
    }
    Ok(())
}

fn existing_permissions(grants: &[ApprovalGrant], gaps: &[contract::Gap]) -> String {
    let scopes = grants
        .iter()
        .take(8)
        .map(|row| {
            let Some(c) = row
                .execution
                .as_ref()
                .filter(|e| e.version == VERSION)
                .and_then(|e| e.v1.as_ref())
            else {
                return "Unsupported permission version".into();
            };
            let lifetime = match &c.validity {
                Validity::Operation { .. } => "one operation".into(),
                Validity::Task { .. } => "one task".into(),
                Validity::Window { ends_at, .. } => format!("until {}", ends_at.to_rfc3339()),
                Validity::Persistent => "until revoked or binding changes".into(),
            };
            let paths = c
                .operations
                .operations
                .iter()
                .take(4)
                .map(|op| {
                    format!(
                        "{} {}",
                        label(&op.rule.method),
                        label(&op.rule.path_template)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{}{} ({lifetime})",
                if row.revoked { "revoked: " } else { "" },
                paths
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let reasons = gaps
        .iter()
        .map(|gap| match gap {
            contract::Gap::MissingPermission => "no saved permission",
            contract::Gap::Subject => "different actor or principal",
            contract::Gap::Binding => "account, credential or behavior binding changed",
            contract::Gap::Context => "different conversation or result audience",
            contract::Gap::Operation => {
                "operation, resource, inputs or request shape outside scope"
            }
            contract::Gap::Validity => "different operation/task or elapsed validity",
            contract::Gap::Floor(_) => "an additional personal decision is required",
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!("{} Missing coverage: {reasons}. Saved permissions are not enlarged; this decision adds the exact displayed scope.",if grants.is_empty(){"No saved execution permission for this agent and account.".into()}else{format!("Saved permissions ({} total): {scopes}.",grants.len())}).chars().take(4096).collect()
}

/// A local deadline is not proof that another server did not just win
/// approval. Read back the winner if either pending fence has changed.
pub(crate) async fn expire_program_pending(
    db: &Database,
    row: ApprovalRequest,
) -> AppResult<ApprovalRequest> {
    if row.status != "pending" || row.expires_at > Utc::now() {
        return Ok(row);
    }
    let (slot, version) = match Arm::of(&row) {
        Ok(Arm::Assistant(version, p)) if p.state == "pending" => {
            (Slot::Assistant(version), version.number())
        }
        Ok(Arm::V2(p)) if p.state == "pending" => (Slot::V2, 2),
        _ => return Ok(row),
    };
    let filter = v3::rebase(
        doc! {
            "_id": &row.id, "user_id": &row.user_id, "status":"pending",
            "execution_proposal.version": version as i32, "execution_proposal.v1.state":"pending",
            "expires_at":bson::DateTime::from_chrono(row.expires_at), "$expr":{"$lte":["$expires_at","$$NOW"]}
        },
        version,
    );
    let update = v3::rebase(
        doc! {
            "$set":{"status":"expired","execution_proposal.v1.state":"expired",
                "execution_proposal.v1.failure_code":"source_expired"},
            "$unset":slot.unset(&[Field::Payload])
        },
        version,
    );
    if let Some(expired) = db
        .collection::<ApprovalRequest>(REQUESTS)
        .find_one_and_update(filter, update)
        .return_document(mongodb::options::ReturnDocument::After)
        .await?
    {
        return Ok(expired);
    }
    crate::services::approval_service::get_request(db, &row.id).await
}

async fn expire_pending(
    db: &Database,
    version: AssistantVersion,
    actor: &str,
    id: &str,
    reason: &str,
) -> AppResult<()> {
    db.collection::<Document>(REQUESTS).update_one(version.selector(doc!{"_id":id,"user_id":actor,"status":"pending","execution_proposal.v1.state":"pending"}),version.update(doc!{"$set":{"status":"expired","execution_proposal.v1.state":"expired","execution_proposal.v1.failure_code":reason},"$unset":Slot::Assistant(version).unset(&[Field::Payload])})).await?;
    Ok(())
}

/// Exclude only a correlation ID generated by this server request. The retained
/// payload and send-time header comparison still preserve its exact bytes.
pub(super) fn scope_headers(
    headers: &[(String, String)],
    generated: Option<&str>,
) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, value)| {
            !(name.eq_ignore_ascii_case("x-request-id") && generated == Some(value.as_str()))
        })
        .cloned()
        .collect()
}

#[cfg(test)]
pub(crate) use resume::resume_boundary;

/// Verify the cached model credential without decrypting its redundant row.
pub(crate) async fn fence_verified_actor(
    db: &Database,
    session: &mut ClientSession,
    row: &AssistantConversation,
    credential: &crate::services::assistant_agent_credential_service::AssistantCredential,
) -> AppResult<()> {
    let hash = local::credential_hash(row, credential)?;
    local::fence_actor(db, session, row, &hash).await
}

pub(crate) enum ProgramReceipt {
    Private(crate::models::execution_proposal::ExecutionResult),
    Restricted,
    Unavailable,
}

/// Read the receipt for the bound assistant audience. The private encrypted
/// result is never projected into a group, channel or shared conversation.
pub(crate) async fn program_receipt(
    state: &crate::AppState,
    row: &ApprovalRequest,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
) -> AppResult<Option<ProgramReceipt>> {
    let p = proposal(row)?;
    if row.user_id != chat.user_id
        || p.key_id != chat.api_key_id
        || p.conversation_id != chat.conversation_id
        || p.invocation_id != chat.invocation_id
        || !crate::services::service_tool_outcome::program_proposal_settled(
            &p.state,
            p.http_status,
            row.activity_outcome.as_deref(),
            p.failure_code.as_deref(),
            AssistantVersion::of(row)? == AssistantVersion::V5,
            p.program_accepted,
        )
        || !chat
            .execution_task
            .as_ref()
            .is_some_and(|t| crate::services::supervisor_write::same_task(t, &p.task))
    {
        return Ok(None);
    }
    if p.delivery_abandoned {
        return Ok(Some(ProgramReceipt::Unavailable));
    }
    if chat.collaboration_thread
        || chat.execution_group_id.is_some()
        || chat
            .org_agent_access
            .as_ref()
            .is_some_and(|a| a.shared().is_some())
        || !matches!(&p.task.audience, crate::models::execution_permission::Audience::Private { user_id } if user_id == &chat.user_id)
    {
        return Ok(Some(ProgramReceipt::Restricted));
    }
    let result = if p.program && row.created_at >= Utc::now() - Duration::days(1) {
        record::open_program(&state.encryption_keys, row).await?
    } else {
        None
    };
    Ok(Some(result.map_or(
        ProgramReceipt::Unavailable,
        ProgramReceipt::Private,
    )))
}

#[cfg(test)]
mod path_retention_tests {
    use super::*;

    #[test]
    fn encoded_paths_preserve_bytes_and_refuse_ambiguous_encodings_with_stable_cause() {
        let range = "/v4/spreadsheets/book/values/Acceptance%21A1%3AB1";
        assert_eq!(retainable_path(range), Ok(()));
        assert_eq!(range, "/v4/spreadsheets/book/values/Acceptance%21A1%3AB1");
        for path in [
            "/a/%",
            "/a/%0",
            "/a/%gg",
            "/a/%2521",
            "/a/%2F",
            "/a/%5c",
            "/a/%2e",
            "/a/.%2E",
            "/a/..",
            "/a/./b",
            "/a/%00",
            "/a/%0a",
            "/a/%20",
            "/a/ ",
            "/a/é",
            "/a/%C3%A9",
            "/a/\u{7f}",
            "/a/\t",
        ] {
            assert_eq!(
                retainable_path(path),
                Err("path_not_retainable"),
                "{path:?}"
            );
        }
    }
}
