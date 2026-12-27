//! Explicit voice binding; fixed provider origin and live ACL before decryption.
use crate::{
    AppState,
    errors::{AppError, AppResult, voice_start::Stage},
    models::{
        assistant_voice::{VoiceKeySource, VoicePreferences},
        downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService, VoiceProtocol},
        service_billing::{BillingMetric, ServiceBilling},
        usage_meter::CredentialClass,
        user_service::{COLLECTION_NAME as CONNECTIONS, UserService},
    },
    services::{
        billing::{BillingIngress, BillingRouteContext, NodeIntent},
        proxy_service as proxy,
    },
};
use mongodb::bson::doc;
use sha2::Sha256;
use zeroize::Zeroizing;

pub struct Resolved {
    pub delegation_model: Option<String>,
    pub concurrency_policy: Option<crate::models::service_concurrency::ServiceConcurrencyPolicy>,
    pub key: Zeroizing<String>,
    pub identity: String,
    pub voice: String,
    pub billing: BillingRouteContext,
    pub token_billing: BillingRouteContext,
    pub protocol: VoiceProtocol,
}

pub async fn resolve(
    state: &AppState,
    user: &str,
    conversation: &str,
    p: &VoicePreferences,
) -> AppResult<Resolved> {
    resolve_audio(state, user, conversation, p, false).await
}

pub(crate) async fn resolve_audio(
    state: &AppState,
    user: &str,
    conversation: &str,
    p: &VoicePreferences,
    dictation: bool,
) -> AppResult<Resolved> {
    super::super::assistant_voice::validate_preferences(p)?;
    let thread = super::super::assistant_voice::thread(&state.db, user, conversation)
        .await
        .map_err(|e| Stage::Thread.error(e))?;
    let service = state
        .db
        .collection::<DownstreamService>(SERVICES)
        .find_one(doc! {"_id":&p.service_id,"is_active":true})
        .await?
        .ok_or(AppError::VoiceProviderUnavailable)?;
    let metadata = service
        .inference
        .as_ref()
        .and_then(|i| i.voice.as_ref())
        .ok_or(AppError::VoiceProviderUnavailable)?;
    let voice = super::selected_voice(metadata, &p.model, p.voice.as_deref())?;
    let protocol = metadata.protocol;
    let delegation_model = metadata.delegation_model.clone();
    if !dictation
        && crate::services::inference_voice::conversation_unavailable_reason(metadata).is_some()
    {
        return Err(AppError::ValidationError(
            "Configure a Responses delegation model in the voice catalog".into(),
        ));
    }
    if protocol == VoiceProtocol::XaiRealtime {
        if p.input_mode != crate::models::assistant_voice::VoiceInputMode::PushToTalk {
            return Err(AppError::ValidationError("Grok beta requires Hold to talk with headphones; automatic speaker mode is not verified".into()));
        }
        if !super::super::feature_flag_service::personal_flag_enabled(
            &state.db,
            user,
            super::super::feature_flag_service::VOICE_GROK_FLAG_KEY,
        )
        .await
        .map_err(|e| Stage::Flag.error(e))?
        {
            return Err(Stage::Flag.error(AppError::VoiceProviderUnavailable));
        }
    }
    if !official_provider_origin(&service.base_url, &protocol) {
        return Err(Stage::Origin.error(AppError::VoiceProviderUnavailable));
    }
    let voice_billing = duration_billing(&p.key_source, service.billing.as_ref())
        .map_err(|e| Stage::BillingReservation.error(e))?;
    let selected_connection = (p.key_source == VoiceKeySource::Own)
        .then_some(p.connection_id.as_deref())
        .flatten();
    let authority = inference_authority(&state.db, &thread).await?;
    authorize_operation(
        &state.db,
        &authority,
        &service,
        selected_connection,
        dictation,
    )
    .await?;
    let resource_owner = if thread.shared_agent_thread {
        selected_connection
            .and_then(|id| {
                authority
                    .0
                    .org_agent_access
                    .as_ref()
                    .and_then(|a| a.shared())
                    .and_then(|a| a.connections().get(id))
                    .map(|s| s.user_id.as_str())
            })
            .unwrap_or(user)
    } else {
        thread.agent_owner_id.as_deref().unwrap_or(user)
    };
    let (mut target, class, owner, key_id, revision) = match p.key_source {
        VoiceKeySource::Platform => {
            // Paid enablement is a separate, default-off operator gate.
            if !super::super::feature_flag_service::personal_flag_enabled(
                &state.db,
                user,
                platform_flag(&protocol),
            )
            .await
            .map_err(|e| Stage::Flag.error(e))?
            {
                return Err(Stage::Flag.error(AppError::VoiceProviderUnavailable));
            }
            let revision =
                keyed_fingerprint(state, b"credential-revision", &service.credential_encrypted);
            let target = Box::pin(proxy::resolve_catalog_platform_target(
                &state.db,
                &state.encryption_keys,
                user,
                service.clone(),
                state.platform_user_rate_limit,
            ))
            .await?;
            (
                target,
                CredentialClass::NyxidManagedMaster,
                user.to_owned(),
                None,
                revision,
            )
        }
        VoiceKeySource::Own => {
            let id = p
                .connection_id
                .as_deref()
                .ok_or(AppError::VoiceProviderUnavailable)?;
            Box::pin(own_snapshot(
                &state.db,
                &state.encryption_keys,
                &thread,
                &service,
                id,
            ))
            .await?;
            let resolved = Box::pin(proxy::resolve_proxy_target_by_user_service_id(
                &state.db,
                &state.encryption_keys,
                user,
                id,
                None,
                Some(&service.id),
                proxy::ProxyExecutionContext::new(
                    Some(&state.connection_expiry_notifier),
                    state.platform_user_rate_limit,
                )
                .with_assistant_access(authority.0.org_agent_access.as_deref()),
            ))
            .await?
            .ok_or(AppError::VoiceProviderUnavailable)?;
            if resolved.node_id.is_some()
                || resolved.master_credential
                || !official_provider_origin(&resolved.target.base_url, &protocol)
            {
                return Err(AppError::VoiceProviderUnavailable);
            }
            let revision = format!(
                "{}:{}",
                resolved.api_key_id.as_deref().unwrap_or_default(),
                resolved.credential_epoch
            );
            (
                resolved.target,
                CredentialClass::UserOwned,
                resource_owner.to_owned(),
                resolved.api_key_id,
                revision,
            )
        }
    };
    if target.apex_binding.is_some() {
        return Err(AppError::VoiceProviderUnavailable);
    }
    let key = std::mem::take(&mut target.credential);
    if target.auth_method != "bearer" || key.is_empty() {
        return Err(AppError::VoiceProviderUnavailable);
    }
    let payer = state
        .billing
        .owner_resolver()
        .resolve_for_assistant_execution(
            user,
            &owner,
            class,
            authority.0.org_agent_access.as_deref(),
        )
        .await
        .map_err(|e| Stage::BillingReservation.error(e))?;
    let billing = BillingRouteContext::new(
        BillingIngress::LlmProvider,
        uuid::Uuid::new_v4().to_string(),
        payer.owner_id.clone(),
        user.into(),
        key_id.clone(),
        p.connection_id.clone(),
        Some(service.id.clone()),
        Some(service.slug.clone()),
        NodeIntent::Direct,
        "bearer".into(),
        class,
        BillingMetric::VoiceSeconds,
        voice_billing,
        false,
    );
    let token_billing = BillingRouteContext::new(
        BillingIngress::LlmProvider,
        uuid::Uuid::new_v4().to_string(),
        payer.owner_id,
        user.into(),
        key_id,
        p.connection_id.clone(),
        Some(service.id.clone()),
        Some(service.slug.clone()),
        NodeIntent::Direct,
        "bearer".into(),
        class,
        BillingMetric::Tokens,
        service.billing.as_ref().filter(|b| match p.key_source {
            VoiceKeySource::Own => b.byok_pricing.is_some(),
            VoiceKeySource::Platform => b.platform_key_pricing.is_some(),
        }),
        false,
    );
    let identity = keyed_fingerprint(
        state,
        if protocol == VoiceProtocol::XaiRealtime {
            b"session-identity-xai-realtime"
        } else {
            b"session-identity"
        },
        format!(
            "{}:{}:{}:{}:{}:{}",
            thread.credential_api_key_id,
            service.id,
            owner,
            p.connection_id.as_deref().unwrap_or("platform"),
            revision,
            delegation_model.as_deref().unwrap_or_default()
        )
        .as_bytes(),
    );
    Ok(Resolved {
        delegation_model,
        concurrency_policy: service.concurrency_policy.clone(),
        voice,
        key,
        identity,
        billing,
        token_billing,
        protocol,
    })
}

/// Shared read-only BYOK eligibility for discovery and start. Never decrypts,
/// refreshes, provisions or touches a credential, and preserves snapshot errors.
pub(crate) async fn own_snapshot(
    db: &mongodb::Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    thread: &crate::models::assistant_conversation::AssistantConversation,
    service: &DownstreamService,
    id: &str,
) -> AppResult<proxy::UserServiceResolution> {
    let shared_auth = if thread.shared_agent_thread {
        Some(crate::mw::auth::api_key_auth_user_for_voice(db, thread).await?)
    } else {
        None
    };
    let owner = if let Some(auth) = &shared_auth {
        let shared = auth
            .org_agent_access
            .as_ref()
            .and_then(|a| a.shared())
            .ok_or(AppError::VoiceProviderUnavailable)?;
        let connection = shared
            .catalog_connections(&service.id, true)
            .into_iter()
            .find(|s| s.id == id)
            .ok_or(AppError::VoiceProviderUnavailable)?;
        connection.user_id
    } else {
        thread
            .agent_owner_id
            .as_deref()
            .unwrap_or(&thread.user_id)
            .to_owned()
    };
    let connection = db
        .collection::<UserService>(CONNECTIONS)
        .find_one(doc! {"_id":id,"user_id":&owner,"is_active":true,
        "catalog_service_id":&service.id,"deleted_at":mongodb::bson::Bson::Null})
        .await?
        .ok_or(AppError::VoiceProviderUnavailable)?;
    if connection.node_id.is_some()
        || connection.credential_binding.as_deref() == Some("platform")
        || connection.api_key_id.is_none()
        || connection.auth_method != "bearer"
    {
        return Err(AppError::VoiceProviderUnavailable);
    }
    let snapshot = Box::pin(proxy::read_proxy_authority_snapshot_with_access(
        db,
        keys,
        &thread.user_id,
        id,
        None,
        shared_auth
            .as_ref()
            .and_then(|auth| auth.org_agent_access.as_deref()),
    ))
    .await?
    .ok_or(AppError::VoiceProviderUnavailable)?;
    let protocol = &service
        .inference
        .as_ref()
        .and_then(|i| i.voice.as_ref())
        .ok_or(AppError::VoiceProviderUnavailable)?
        .protocol;
    if snapshot.node_id.is_some()
        || snapshot.master_credential
        || !snapshot.has_server_credential
        || snapshot.target.auth_method != "bearer"
        || !official_provider_origin(&snapshot.target.base_url, protocol)
    {
        return Err(AppError::VoiceProviderUnavailable);
    }
    Ok(snapshot)
}

/// Only expected authority/credential refusals hide an option. Infrastructure
/// and data-integrity errors must remain errors, never eligible discoveries.
pub(crate) fn discovery_result<T>(result: AppResult<T>) -> AppResult<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(
            AppError::Forbidden(_)
            | AppError::Unauthorized(_)
            | AppError::NotFound(_)
            | AppError::ApiKeyScopeForbidden(_)
            | AppError::OrgRoleInsufficient(_)
            | AppError::CredentialUnavailable(_)
            | AppError::VoiceProviderUnavailable,
        ) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Keyed, domain-separated fingerprint for change detection. Never a password
/// hash: inputs may include credential ciphertext, so an unkeyed digest is not used.
fn keyed_fingerprint(state: &AppState, domain: &[u8], material: &[u8]) -> String {
    use crate::crypto::hmac_keys::HmacKeyInit;
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<Sha256>::new_from_slice(state.audit_chain_hmac_key.as_slice())
        .expect("HMAC accepts any key length");
    mac.update(b"nyxid-voice-");
    mac.update(domain);
    mac.update(b"\0");
    mac.update(material);
    hex::encode(mac.finalize().into_bytes())
}

pub fn platform_flag(protocol: &VoiceProtocol) -> &'static str {
    if *protocol == VoiceProtocol::XaiRealtime {
        super::super::feature_flag_service::VOICE_GROK_PLATFORM_FLAG_KEY
    } else {
        super::super::feature_flag_service::VOICE_OPENAI_PLATFORM_FLAG_KEY
    }
}
pub fn official_provider_origin(base: &str, protocol: &VoiceProtocol) -> bool {
    url::Url::parse(base).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str()
                == Some(if *protocol == VoiceProtocol::XaiRealtime {
                    "api.x.ai"
                } else {
                    "api.openai.com"
                })
            && u.port_or_known_default() == Some(443)
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && matches!(u.path(), "" | "/" | "/v1" | "/v1/")
    })
}

/// A request-local, exact private-thread authentication result. Only the loader
/// can construct it; reuse in discovery never persists beyond that request.
pub(crate) struct InferenceAuthority(crate::mw::auth::AuthUser);

pub(crate) async fn inference_authority(
    db: &mongodb::Database,
    thread: &crate::models::assistant_conversation::AssistantConversation,
) -> AppResult<InferenceAuthority> {
    super::super::assistant_voice::private_thread(thread)?;
    let auth = crate::mw::auth::api_key_auth_user_for_voice(db, thread).await?;
    auth.ensure_llm_proxy_access()?;
    // Model transport uses the normal assistant inference exception, bounded
    // here to this exact private thread and its live durable credential. A draft
    // needs no active turn. Ordinary/unbound/rebound keys cannot use this path.
    let chat = auth.assistant_chat.as_ref().ok_or_else(|| {
        AppError::Forbidden("Voice requires the thread's live conversation credential".into())
    })?;
    if chat.guest
        || chat.user_id != thread.user_id
        || chat.conversation_id != thread.id
        || chat.api_key_id != thread.credential_api_key_id
        || match thread.agent_id.as_deref() {
            Some(id) => chat.agent_id != id,
            // Legacy threads belong to the person's NyxBot; auth resolves that
            // same thread's agent before constructing this authority.
            None => chat.role != crate::models::assistant_conversation::AgentRole::Orchestrator,
        }
    {
        return Err(AppError::Forbidden(
            "Voice conversation credential does not match this thread".into(),
        ));
    }
    Ok(InferenceAuthority(auth))
}

pub(crate) async fn authorize_with_authority(
    db: &mongodb::Database,
    authority: &InferenceAuthority,
    service: &DownstreamService,
    connection: Option<&str>,
) -> AppResult<()> {
    authorize_operation(db, authority, service, connection, false).await
}

pub(crate) async fn authorize_dictation(
    db: &mongodb::Database,
    authority: &InferenceAuthority,
    service: &DownstreamService,
    connection: Option<&str>,
) -> AppResult<()> {
    authorize_operation(db, authority, service, connection, true).await
}

async fn authorize_operation(
    db: &mongodb::Database,
    authority: &InferenceAuthority,
    service: &DownstreamService,
    connection: Option<&str>,
    dictation: bool,
) -> AppResult<()> {
    let auth = &authority.0;
    let shared = auth.org_agent_access.as_ref().and_then(|a| a.shared());
    // Platform audio is inference, independent of tool grants. BYOK must hold
    // the selected UserService grant, never a catalog-ID substitute.
    if connection.is_some_and(|id| {
        auth.api_key_service_scope()
            .is_some_and(|ids| !ids.iter().any(|allowed| allowed == id))
            && !shared.is_some_and(|access| {
                access
                    .catalog_connections(&service.id, true)
                    .iter()
                    .any(|s| s.id == id && access.allows_model_connection(s))
            })
    }) {
        return Err(AppError::Forbidden(
            "This agent cannot use the selected voice service".into(),
        ));
    }
    let grok = service
        .inference
        .as_ref()
        .and_then(|i| i.voice.as_ref())
        .is_some_and(|v| v.protocol == VoiceProtocol::XaiRealtime);
    let method = if grok || dictation { "GET" } else { "POST" };
    let policy_path = if grok || dictation {
        "/realtime"
    } else {
        "/live/sessions"
    };
    let path = super::super::proxy_authorization::CanonicalPath::from_mcp_literal(policy_path)?;
    super::super::proxy_authorization::authorize_proxy_operation(service, method, &path)?;
    // Resolve the selected connection's identity like proxy/LLM do, so a scope
    // saved on that connection applies; catalog-only intersects every scope
    // bound to the catalog.
    let (scope_id, catalog_id) = super::super::agent_operation_scope_service::execution_identity(
        auth,
        connection,
        &service.id,
    );
    let scoped = super::super::agent_operation_scope_service::is_scoped(
        &auth.assistant_operation_scopes,
        scope_id,
        catalog_id,
    );
    super::super::agent_operation_scope_service::authorize(
        &auth.assistant_operation_scopes,
        scope_id,
        catalog_id,
        None,
        method,
        &path,
        false,
        true, // Both adapters open a WebSocket (OpenAI attaches a sideband).
    )?;
    // Voice sessions send no caller query or body; any input limit refuses them.
    super::super::agent_operation_scope_service::check_inputs(
        &auth.assistant_operation_scopes,
        scope_id,
        catalog_id,
        None,
        method,
        &path,
        None,
        &[],
        None,
    )?;
    Box::pin(
        super::super::agent_operation_scope_service::check_non_mcp_context(
            db,
            auth,
            scoped,
            scope_id,
            catalog_id,
            method,
            Some(&path),
            // Match the owner-scope check above: both adapters open a WebSocket.
            super::super::agent_operation_scope_service::GuestHttpContext {
                query: None,
                websocket: true,
                ..Default::default()
            },
        ),
    )
    .await?;
    if let Some(access) = shared {
        let selected = super::shared::connection(access, &service.id, connection)?;
        crate::services::shared_agent_transport::require_stream_policy(
            db,
            access.actor(),
            &selected,
            service,
            auth.api_key_id.as_deref(),
        )
        .await?;
        let owner = &selected.user_id;
        if owner != access.actor()
            && access.level(&selected.id) != Some(crate::models::assistant_agent::GuestAccess::All)
        {
            return Err(AppError::Forbidden(
                "Shared voice requires explicit full service access".into(),
            ));
        }
        let descriptor =
            crate::services::operation_descriptor::build_http_descriptor(method, policy_path, None);
        let (outcome, _) = crate::services::approval_service::evaluate_for_chat(
            db,
            access.actor(),
            owner,
            &selected.id,
            &descriptor,
            Some("api_key"),
            auth.api_key_id.as_deref().unwrap_or_default(),
            false,
            selected.source.as_deref() == Some("auto_provision"),
            Some(&selected.id),
            auth.assistant_chat.as_deref(),
            auth.api_key_id.as_deref(),
        )
        .await?;
        match outcome {
            crate::services::approval_service::ApprovalOutcome::Allowed { .. } => {}
            crate::services::approval_service::ApprovalOutcome::NeedsApproval(_) => {
                return Err(AppError::ApprovalUnsupported);
            }
            _ => {
                return Err(AppError::Forbidden(
                    "The selected voice service is denied".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Shared admission/quote policy. BYOK without an authored duration price meters
/// seconds without legacy fallback; any authored primary/duration must be synced.
pub fn duration_billing<'a>(
    source: &VoiceKeySource,
    billing: Option<&'a ServiceBilling>,
) -> AppResult<Option<&'a ServiceBilling>> {
    use crate::models::service_billing::PricingSyncStatus;
    if billing.is_some_and(|b| b.resale_billable) {
        return Err(AppError::VoiceProviderUnavailable);
    }
    let lane = billing.and_then(|b| match source {
        VoiceKeySource::Own => b.byok_pricing.as_ref(),
        VoiceKeySource::Platform => b.platform_key_pricing.as_ref(),
    });
    if *source == VoiceKeySource::Own
        && lane.is_none_or(|p| {
            p.sync_status == PricingSyncStatus::Synced
                && p.metric != BillingMetric::VoiceSeconds
                && !p
                    .components
                    .iter()
                    .any(|c| c.metric == BillingMetric::VoiceSeconds)
        })
    {
        return Ok(None);
    }
    if lane.is_some_and(|p| {
        p.sync_status == PricingSyncStatus::Synced
            && (p.metric == BillingMetric::VoiceSeconds
                || p.components.iter().any(|c| {
                    c.metric == BillingMetric::VoiceSeconds
                        && c.sync_status == PricingSyncStatus::Synced
                }))
    }) {
        Ok(billing)
    } else {
        Err(AppError::VoiceProviderUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        models::{
            assistant_agent::AgentGrants,
            service_endpoint::{COLLECTION_NAME as ENDPOINTS, ServiceEndpoint},
        },
        services::{
            agent_operation_scope_service as scopes, assistant_authority_tests::direct_fixture,
            assistant_team_service as team, feature_flag_service as flags,
            proxy_authorization::CanonicalPath,
        },
    };
    use std::{collections::BTreeMap, sync::Arc};

    #[tokio::test]
    async fn guest_voice_operation_selection_refuses_websockets() {
        let f = Box::pin(direct_fixture("guest_voice_websocket_scope")).await;
        flags::set_platform_override(
            &f.state.db,
            flags::GUEST_OPERATION_SCOPES_FLAG_KEY,
            &flags::FlagTarget::Global,
            true,
            &f.owner,
        )
        .await
        .unwrap();
        // Voice admission already excludes guests. Exercise the lower-level
        // operation check directly so it must independently retain WS semantics.
        let mut owner_auth = f.auth.clone();
        owner_auth.assistant_chat = Some(Arc::new(f.chat.clone()));
        let owner = InferenceAuthority(owner_auth);
        let mut guest_auth = owner.0.clone();
        Arc::make_mut(guest_auth.assistant_chat.as_mut().unwrap()).guest = true;
        let guest = InferenceAuthority(guest_auth);
        assert!(guest.0.assistant_operation_scopes.is_empty());

        for slug in ["llm-openai", "llm-xai"] {
            let mut service = crate::test_utils::test_auto_connected_catalog_service();
            service.slug = slug.into();
            service.inference = crate::services::inference_service::default_inference(slug);
            f.state
                .db
                .collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
                .insert_one(&service)
                .await
                .unwrap();
            let endpoints = [
                crate::test_utils::test_service_endpoint(
                    &service.id,
                    "live",
                    "POST",
                    "/live/sessions",
                ),
                crate::test_utils::test_service_endpoint(
                    &service.id,
                    "realtime",
                    "GET",
                    "/realtime",
                ),
            ];
            f.state
                .db
                .collection::<ServiceEndpoint>(ENDPOINTS)
                .insert_many(&endpoints)
                .await
                .unwrap();
            team::set_grants(
                &f.state.db,
                &f.owner,
                &f.chat.agent_id,
                team::GrantChange::Add(AgentGrants {
                    platform_service_ids: vec![service.id.clone()],
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
            team::set_grants(
                &f.state.db,
                &f.owner,
                &f.chat.agent_id,
                team::GrantChange::GuestOperations {
                    base: Box::new(team::GrantChange::Guests(BTreeMap::new())),
                    selections: BTreeMap::from([(
                        service.id.clone(),
                        serde_json::from_value(serde_json::json!({
                            "expected_revision": 0,
                            "endpoint_ids": endpoints.iter().map(|e| &e.id).collect::<Vec<_>>()
                        }))
                        .unwrap(),
                    )]),
                },
            )
            .await
            .unwrap();
            for dictation in [false, true] {
                let (method, path) = if slug == "llm-xai" || dictation {
                    ("GET", "/realtime")
                } else {
                    ("POST", "/live/sessions")
                };
                // The same HTTP operation is selected and permitted by the
                // guest level. Only the voice transport's WS bit must refuse it.
                let path = CanonicalPath::from_mcp_literal(path).unwrap();
                assert!(
                    scopes::check_non_mcp_context(
                        &f.state.db,
                        &guest.0,
                        false,
                        &service.id,
                        Some(&service.id),
                        method,
                        Some(&path),
                        Default::default(),
                    )
                    .await
                    .unwrap()
                );
                authorize_operation(&f.state.db, &owner, &service, None, dictation)
                    .await
                    .unwrap();
                let error = authorize_operation(&f.state.db, &guest, &service, None, dictation)
                    .await
                    .unwrap_err();
                assert!(
                    matches!(error, AppError::ApiKeyScopeForbidden(ref message)
                    if message.starts_with("Specialist operation scope denied this call")),
                    "{slug}, dictation={dictation}: {error}"
                );
            }
        }
        f.state.db.drop().await.unwrap();
    }
}
