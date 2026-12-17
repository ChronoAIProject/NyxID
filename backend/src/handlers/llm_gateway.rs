use axum::response::IntoResponse;
use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{Method, Request, StatusCode},
    response::Response,
};
use futures::StreamExt;
use mongodb::bson::doc;
use tokio_stream::wrappers::ReceiverStream;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::service_billing::{BillingMetric, PlatformUsage, ResaleUsage};
use crate::mw::auth::AuthUser;
use crate::services::{
    approval_service, audit_service, chatgpt_translator, delegation_service, llm_gateway_service,
    llm_usage_service, notification_service, operation_descriptor, proxy_service, sse_parser,
};

use crate::services::llm_gateway_service::{
    credential_class as llm_credential_class, resolve_provider_slug_with_fallback,
};

fn resale_usage_from_optional_reported(
    metric: BillingMetric,
    usage: Option<&llm_usage_service::ReportedLlmUsage>,
    fallback_bytes: i64,
) -> Option<ResaleUsage> {
    match metric {
        BillingMetric::Tokens => Some(ResaleUsage {
            metric,
            quantity: llm_usage_service::token_quantity_or_estimate(usage, fallback_bytes),
        }),
        BillingMetric::Requests => Some(ResaleUsage {
            metric,
            quantity: 1,
        }),
        BillingMetric::Bytes => Some(ResaleUsage {
            metric,
            quantity: fallback_bytes.max(0),
        }),
        _ => None,
    }
}

pub(crate) fn llm_platform_usage(
    usage: Option<&llm_usage_service::ReportedLlmUsage>,
    fallback_bytes: i64,
) -> PlatformUsage {
    llm_usage_service::platform_usage(usage, fallback_bytes, true)
}

pub(crate) fn enforce_llm_billing_classification(
    request: &Request<Body>,
    expected: crate::services::billing::BillingIngress,
) -> AppResult<crate::services::billing::route_inventory::BillingEgressPermit> {
    crate::services::billing::route_inventory::enforce_billing_egress_classification(
        request
            .extensions()
            .get::<crate::services::billing::route_inventory::BillingRoutePolicy>()
            .copied(),
        expected,
    )
}

fn supports_stream_options_include_usage(provider_slug: &str) -> bool {
    matches!(provider_slug, "openai" | "deepseek" | "xai")
}

fn should_force_stream_usage(provider_slug: &str, path: &str, body: &serde_json::Value) -> bool {
    supports_stream_options_include_usage(provider_slug)
        && path.contains("chat/completions")
        && body.get("stream").and_then(|value| value.as_bool()) == Some(true)
}

fn force_stream_usage_for_provider(
    provider_slug: &str,
    path: &str,
    mut body: serde_json::Value,
) -> serde_json::Value {
    if should_force_stream_usage(provider_slug, path, &body) {
        llm_usage_service::force_stream_options_include_usage(&mut body);
    }
    body
}

fn force_stream_usage_bytes_for_provider(
    provider_slug: &str,
    path: &str,
    body_bytes: bytes::Bytes,
) -> bytes::Bytes {
    if body_bytes.is_empty()
        || !supports_stream_options_include_usage(provider_slug)
        || !path.contains("chat/completions")
    {
        return body_bytes;
    }
    llm_usage_service::force_stream_usage_bytes(body_bytes)
}

fn chatgpt_usage_callback(
    billing: std::sync::Arc<crate::services::billing::BillingService>,
    metered: crate::services::billing::MeteredProxyContext,
    request_len: i64,
    resale_metric: Option<BillingMetric>,
    model: Option<String>,
) -> chatgpt_translator::UsageCompleteCallback {
    std::sync::Arc::new(move |usage, response_len| {
        let total_bytes = request_len + response_len;
        let resale = resale_metric.and_then(|metric| {
            resale_usage_from_optional_reported(metric, usage.as_ref(), total_bytes)
        });
        Box::pin(settle_meter_async(
            billing.clone(),
            metered.clone(),
            llm_platform_usage(usage.as_ref(), total_bytes),
            resale,
            model.clone(),
        ))
    })
}

async fn settle_meter_async(
    billing: std::sync::Arc<crate::services::billing::BillingService>,
    metered: crate::services::billing::MeteredProxyContext,
    platform: PlatformUsage,
    resale: Option<ResaleUsage>,
    model: Option<String>,
) {
    if !metered.is_enabled() {
        return;
    }

    if billing
        .settle_deferred(&metered, platform, resale, model)
        .await
        .is_err()
    {
        let billing_request_id = metered
            .route
            .as_ref()
            .map(|route| route.billing_request_id.as_str())
            .unwrap_or("unknown");
        tracing::warn!(
            billing_request_id,
            "Failed to persist LLM usage settlement intent"
        );
    }
}

/// Maximum size for upstream response bodies (50 MB).
const MAX_RESPONSE_BODY_SIZE: usize = 50 * 1024 * 1024;

/// Response headers that are safe to forward back to the client.
const ALLOWED_RESPONSE_HEADERS: &[&str] = &[
    "content-type",
    "content-length",
    "content-encoding",
    "content-language",
    "content-disposition",
    "cache-control",
    "etag",
    "last-modified",
    "x-request-id",
    "x-correlation-id",
    "vary",
    "access-control-allow-origin",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "access-control-expose-headers",
];

/// GET /api/v1/llm/status
///
/// Return which LLM providers the user can use and their proxy URLs.
pub async fn llm_status(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<llm_gateway_service::LlmStatusResponse>> {
    llm_gateway_service::require_ordinary_purpose(auth_user.api_key_purpose)?;
    auth_user.ensure_llm_proxy_access()?;

    let user_id_str = auth_user.user_id.to_string();

    let status =
        llm_gateway_service::get_llm_status(&state.db, &user_id_str, &state.config.base_url)
            .await?;

    Ok(Json(status))
}

#[derive(serde::Deserialize, utoipa::IntoParams)]
pub struct PoolAliasesQuery {
    pub offset: Option<u64>,
    pub limit: Option<u32>,
}
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct PoolAlias {
    pub id: String,
    pub pool_id: String,
    pub name: String,
    pub owner_id: String,
    pub slug_route: String,
    pub available: bool,
}
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct PoolAliasesResponse {
    pub pools: Vec<PoolAlias>,
    pub next_offset: Option<u64>,
}

#[utoipa::path(get,path="/api/v1/llm/pools",params(PoolAliasesQuery),responses((status=200,body=PoolAliasesResponse)),tag="LLM Gateway")]
pub async fn pool_aliases(
    State(state): State<AppState>,
    auth: AuthUser,
    axum::extract::Query(query): axum::extract::Query<PoolAliasesQuery>,
) -> AppResult<Json<PoolAliasesResponse>> {
    use crate::models::service_pool::{PoolMemberContract, PoolStrategy, ServicePool};
    use futures::TryStreamExt;
    llm_gateway_service::require_ordinary_purpose(auth.api_key_purpose)?;
    auth.ensure_llm_proxy_access()?;
    let actor = auth.proxy_resolution_user_id();
    let mut owners = vec![actor.clone()];
    if let Some(shared) = auth.org_agent_access.as_ref().and_then(|a| a.shared()) {
        crate::services::shared_agent_transport::require_ready(&state.db).await?;
        owners.push(shared.owner().to_owned());
    } else {
        owners.extend(
            crate::services::org_service::find_active_memberships_with_timeout(&state.db, &actor)
                .await?
                .into_iter()
                .filter(|m| m.role.can_proxy())
                .map(|m| m.org_user_id),
        );
    }
    let offset = query.offset.unwrap_or(0);
    if offset > 1_000_000 {
        return Err(AppError::BadRequest("Invalid alias offset".into()));
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 100) as usize;
    let mut rows:Vec<ServicePool>=state.db.collection("service_pools").find(doc! {"user_id":{"$in":owners},"is_active":true,"strategy":"priority","member_contract":"ai_chat"}).sort(doc! {"slug":1,"_id":1}).skip(offset).limit((limit+1) as i64).await?.try_collect().await?;
    let next_offset = (rows.len() > limit).then_some(offset + limit as u64);
    rows.truncate(limit);
    let allowed =
        (!auth.allow_all_services).then(|| auth.allowed_service_ids.iter().cloned().collect());
    let nodes = (!auth.allow_all_nodes).then(|| auth.allowed_node_ids.iter().cloned().collect());
    let mut pools = Vec::new();
    for row in rows {
        let selected =
            match super::proxy::find_pool_for_proxy_actor(&state, &auth, &actor, &row.slug).await {
                Ok(Some(pool)) => pool,
                Ok(None) => continue,
                Err(error) if crate::services::service_pool_service::member_unavailable(&error) => {
                    continue;
                }
                Err(error) => return Err(error),
            };
        if selected.id != row.id
            || selected.strategy != PoolStrategy::Priority
            || selected.member_contract != PoolMemberContract::AiChat
        {
            continue;
        }
        let plan = crate::services::service_pool_service::plan_candidates_with_access(
            &state.db,
            &state.encryption_keys,
            &actor,
            auth.api_key_id.as_deref(),
            &row.user_id,
            &row.slug,
            &Method::POST,
            Some("chat/completions"),
            0,
            Some(br#"{"messages":[{"role":"user","content":""}]}"#),
            allowed.as_ref(),
            nodes.as_ref(),
            auth.org_agent_access.as_deref(),
        )
        .await;
        let available = match plan {
            Ok(plan) => {
                if !auth.assistant_operation_scopes.is_empty()
                    && !plan.candidates.iter().any(|candidate| {
                        let Some(chat) = candidate.chat_plan.as_ref() else {
                            return false;
                        };
                        let Ok(path) =
                            crate::services::proxy_authorization::CanonicalPath::from_rest_decoded(
                                &chat.path,
                            )
                        else {
                            return false;
                        };
                        // Discovery uses the same translated member operation as
                        // execution, using only the already-loaded candidate.
                        crate::services::agent_operation_scope_service::authorize(
                            &auth.assistant_operation_scopes,
                            &candidate.service.id,
                            candidate.service.catalog_service_id.as_deref(),
                            None,
                            "POST",
                            &path,
                            false,
                            false,
                        )
                        .is_ok()
                    })
                {
                    continue;
                }
                !plan.candidates.is_empty()
            }
            Err(
                AppError::ServicePoolNoViableMember(_)
                | AppError::ServicePoolMemberInvalid(_)
                | AppError::BadRequest(_),
            ) => continue,
            Err(error) => return Err(error),
        };
        pools.push(PoolAlias {
            id: format!("pool:{}", row.slug),
            pool_id: row.id,
            name: row.name,
            owner_id: row.user_id,
            slug_route: format!(
                "{}/api/v1/proxy/s/{}/chat/completions",
                state.config.base_url.trim_end_matches('/'),
                row.slug
            ),
            available,
        });
    }
    Ok(Json(PoolAliasesResponse { pools, next_offset }))
}

/// ANY /api/v1/llm/{provider_slug}/v1/{*path}
///
/// Forward the request to the provider's API using the user's stored credential.
/// This is a passthrough proxy -- no request/response translation.
pub async fn llm_proxy_request(
    State(state): State<AppState>,
    auth_user: AuthUser,
    path: Path<(String, String)>,
    mut request: Request<Body>,
) -> AppResult<Response> {
    if let Some(context) = &auth_user.execution_permission {
        context.bind_cancellation(crate::downstream_disconnect::request_cancellation(&request));
    }
    let trace = crate::turn_trace::TurnContext::for_request(
        request.headers(),
        auth_user
            .assistant_chat
            .as_ref()
            .and_then(|chat| chat.turn_id.as_deref()),
    );
    let model = if request.method() == Method::POST
        && crate::services::assistant_model_observer::protocol(&path.0.1)
            != crate::services::assistant_model_observer::Protocol::Unknown
    {
        crate::services::assistant_model_observer::ModelRequest::from_auth(&state.db, &auth_user)
    } else {
        None
    };
    crate::services::assistant_model_observer::CURRENT_MODEL
        .scope(
            model,
            trace.response(crate::turn_trace::Stage::Proxy, async move {
                let diagnostic =
                    super::invocation_diagnostics::HttpInvocation::start(&state, &mut request);
                if diagnostic.is_none() {
                    return Box::pin(llm_proxy_request_inner(
                        State(state),
                        auth_user,
                        path,
                        request,
                    ))
                    .await;
                }
                let result = Box::pin(llm_proxy_request_inner(
                    State(state.clone()),
                    auth_user.clone(),
                    path,
                    request,
                ))
                .await;
                super::invocation_diagnostics::HttpInvocation::finish(
                    diagnostic, &state, &auth_user, result,
                )
                .await
            }),
        )
        .await
}

async fn llm_proxy_request_inner(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((provider_slug, path)): Path<(String, String)>,
    request: Request<Body>,
) -> AppResult<Response> {
    if crate::services::assistant_service_execution::is_shared_auth(&auth_user)
        && (request.method() == Method::CONNECT
            || request.headers().contains_key(axum::http::header::UPGRADE))
    {
        return Err(AppError::Forbidden(
            "Shared streams must use the service proxy".into(),
        ));
    }
    llm_gateway_service::require_ordinary_purpose(auth_user.api_key_purpose)?;
    auth_user.ensure_llm_proxy_access()?;
    auth_user
        .ensure_live_assistant_turn(&state.db, "llm.provider")
        .await?;
    if !auth_user.assistant_operation_scopes.is_empty() {
        crate::services::proxy_authorization::CanonicalPath::from_mcp_built(request.uri().path())?;
    }

    let billing_egress_permit = enforce_llm_billing_classification(
        &request,
        crate::services::billing::BillingIngress::LlmProvider,
    )?;

    // Per-agent rate limit check
    crate::mw::rate_limit::check_agent_rate_limit(&state.per_agent_limiter, &auth_user).await?;

    let diagnostic_target = request
        .extensions()
        .get::<super::invocation_diagnostics::Target>()
        .cloned();
    let user_id_str = auth_user.user_id.to_string();

    // Resolve the downstream service for this provider slug
    let (service, _provider) =
        llm_gateway_service::resolve_llm_service_by_slug(&state.db, &provider_slug).await?;
    crate::services::shutdown::diagnostics::resolved_catalog(&service);

    let service_id = service.id.clone();

    // Read request parts and body before credential resolution so Deny
    // policies can short-circuit without decrypting downstream credentials.
    let request_method_str = request.method().as_str().to_string();
    let method = request.method().clone();
    let caller_uri = request.uri().clone();
    let caller_path = path.clone();
    let query = request.uri().query().map(String::from);
    let headers = request.headers().clone();
    let body_bytes =
        super::body_limit::read_request_body(request, state.config.llm_max_body_size, "LLM proxy")
            .await?;
    check_channel_guest_model_request(
        &auth_user,
        &method,
        &path,
        query.as_deref(),
        &headers,
        &body_bytes,
    )?;

    capture_permission_input(
        &auth_user,
        Some(&provider_slug),
        &path,
        &method,
        query.as_deref(),
        &body_bytes,
        &headers,
    );

    let operation_path = if !auth_user.assistant_operation_scopes.is_empty()
        && provider_slug == "openai-codex"
        && !body_bytes.is_empty()
    {
        let json: serde_json::Value = serde_json::from_slice(&body_bytes)
            .map_err(|_| AppError::BadRequest("Invalid request JSON".into()))?;
        llm_gateway_service::get_translator(&provider_slug)
            .translate_request(&path, &json)?
            .path
    } else {
        path.clone()
    };
    Box::pin(preflight_llm_deny_before_resolution(
        &state,
        &auth_user,
        &service_id,
        &path,
        &request_method_str,
        if body_bytes.is_empty() {
            None
        } else {
            Some(&body_bytes)
        },
    ))
    .await?;

    let tool_operation =
        if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
            let canonical = crate::services::proxy_authorization::CanonicalPath::from_rest_decoded(
                &operation_path,
            )?;
            crate::services::tool_publication_service::gate(
                &state.db,
                &service,
                &request_method_str,
                &canonical,
            )
            .await?
        } else {
            None
        };

    // Two-tier credential resolution:
    //   1. Prefer the new UserService / UserApiKey model (created via
    //      `nyxid service add` / POST /api/v1/keys). Its target has the
    //      credential baked into `auth_method` + `credential`, so no legacy
    //      delegation lookup is needed.
    //   2. Fall back to the legacy `DownstreamService` + `UserProviderToken`
    //      path (`resolve_proxy_target` + `resolve_delegated_credentials`)
    //      for users who still have legacy provider tokens.
    // Resolve against the UserService by catalog_service_id only. The URL's
    // `provider_slug` (e.g. "anthropic", "deepseek") is the ProviderConfig
    // slug and has no relation to UserService.slug, which is user-chosen
    // when the service is added via AI Services. Passing it here would make
    // `lookup_user_service` run `find_by_slug(user_id, "anthropic")` against
    // user-picked slugs like "llm-anthropic" or "my-anthropic-prod" --
    // always None -- and then fall through to the legacy delegation path
    // with the "Provider ... connection required" error, even though the
    // user has a perfectly valid UserService linked by catalog_service_id.
    let mut is_auto_connected_for_approval = false;
    let mut credential_source = None;
    let mut operation_user_service_id = None;
    let (mut dispatch_path, dispatch_body, dispatch_headers, dispatch_base) =
        if provider_slug == "openai-codex" && !body_bytes.is_empty() {
            let translator = llm_gateway_service::get_translator(&provider_slug);
            let json: serde_json::Value = serde_json::from_slice(&body_bytes)
                .map_err(|_| AppError::BadRequest("Invalid model request".into()))?;
            let translated = translator.translate_request(&path, &json)?;
            (
                translated.path,
                bytes::Bytes::from(
                    serde_json::to_vec(&translated.body)
                        .map_err(|_| AppError::BadRequest("Invalid model request".into()))?,
                ),
                chatgpt_translator::execution_headers(),
                translator.gateway_base_url().map(str::to_owned),
            )
        } else {
            (
                path.clone(),
                force_stream_usage_bytes_for_provider(&provider_slug, &path, body_bytes.clone()),
                Vec::new(),
                None,
            )
        };
    let projection = crate::services::assistant_service_execution::HttpProjection {
        apply_agent_override: false,
        replace_headers: provider_slug == "openai-codex",
        base_url: dispatch_base,
        extra_headers: dispatch_headers,
        ..Default::default()
    };
    let (target, resolved_via_user_service, master_credential, owner_for_approval) =
        match crate::services::assistant_service_execution::resolve_implicit_for_request(
            &state,
            &auth_user,
            &service_id,
            Some((
                &request_method_str,
                &dispatch_path,
                query.as_deref(),
                &dispatch_body,
                &headers,
                &projection,
            )),
        )
        .await?
        {
            Some(resolution) => {
                if let Some(target) = &diagnostic_target {
                    target.record(Some(&resolution.user_service_id));
                }
                operation_user_service_id = Some(resolution.user_service_id.clone());
                credential_source = resolution.credential_source;
                is_auto_connected_for_approval = resolution.is_auto_connected;
                let effective_owner = resolution
                    .org_routing
                    .as_ref()
                    .map(|routing| routing.org_user_id.clone())
                    .unwrap_or_else(|| auth_user.proxy_resolution_user_id());
                (
                    resolution.target,
                    true,
                    resolution.master_credential,
                    Some(effective_owner),
                )
            }
            None => {
                // Before the legacy fallback, block org viewers whose
                // org has any presence for this service so they cannot
                // slip into the LLM gateway approval flow via the
                // legacy path (see ChronoAIProject/NyxID#375).
                proxy_service::guard_slug_against_viewer_orgs(
                    &state.db,
                    &user_id_str,
                    None,
                    Some(&service_id),
                )
                .await?;
                let legacy = proxy_service::resolve_proxy_target(
                    &state.db,
                    &state.encryption_keys,
                    &user_id_str,
                    &service_id,
                    state.platform_user_rate_limit,
                )
                .await?;
                (legacy, false, false, None)
            }
        };
    let llm_scope = Box::pin(enforce_agent_llm_operations(
        &state.db,
        &auth_user,
        operation_user_service_id.as_deref(),
        &service_id,
        method.as_str(),
        &operation_path,
        &headers,
        query.as_deref(),
        &body_bytes,
    ))
    .await?;
    if llm_scope.identity.is_some() {
        crate::services::agent_operation_scope_service::validate_target(&target, method.as_str())?;
    }
    let path = if provider_slug == "openai-codex" {
        path
    } else {
        llm_scope.forwarding.clone().unwrap_or(path)
    };
    if provider_slug != "openai-codex" {
        dispatch_path.clone_from(&path);
    }
    // Input limits check the bytes dispatch will send (Codex translation or
    // stream-usage normalization are deterministic), before approvals and billing.
    if llm_scope.identity.is_some() {
        if provider_slug == "openai-codex" && !body_bytes.is_empty() {
            let json: serde_json::Value = serde_json::from_slice(&body_bytes)
                .map_err(|e| AppError::BadRequest(format!("Invalid JSON body: {e}")))?;
            let translated = llm_gateway_service::get_translator(&provider_slug)
                .translate_request(&path, &json)?;
            llm_scope.check_outbound(
                &auth_user,
                method.as_str(),
                &translated.path,
                query.as_deref(),
                &serde_json::to_vec(&translated.body).unwrap_or_default(),
                &headers,
            )?;
        } else {
            llm_scope.check_outbound(
                &auth_user,
                method.as_str(),
                &path,
                query.as_deref(),
                &force_stream_usage_bytes_for_provider(&provider_slug, &path, body_bytes.clone()),
                &headers,
            )?;
        }
    }

    let mut target = target;
    projection.apply(&mut target);
    let billing_resolution_user_id = auth_user.proxy_resolution_user_id();
    let billing_resource_owner_id = owner_for_approval
        .as_deref()
        .unwrap_or(&billing_resolution_user_id);
    let credential_class = llm_credential_class(
        resolved_via_user_service,
        master_credential,
        credential_source.as_deref(),
        &target,
    );
    let billing_request_id = uuid::Uuid::new_v4().to_string();
    let mut request_audit = crate::services::service_insights_activity::RequestAudit::new(
        &state.db,
        &auth_user,
        operation_user_service_id.as_deref(),
        &service_id,
        billing_resource_owner_id,
        &billing_request_id,
        credential_class,
    );
    let model_request = crate::services::assistant_model_observer::current();
    if let Some(model) = &model_request {
        model.configure_policy(
            &auth_user,
            &target.service,
            method.as_str(),
            &path,
            query.as_deref(),
            &headers,
            &body_bytes,
            None,
        );
    }
    request_audit.observe_model(model_request.as_ref());
    // Only enrolled callers can carry coverage; unenrolled requests skip this work.
    if auth_user.execution_permission.is_some() {
        let mut permission_operation = operation_descriptor::build_llm_descriptor(
            &request_method_str,
            &dispatch_path,
            Some(&dispatch_body),
        );
        operation_descriptor::apply_inference_contract(
            &mut permission_operation,
            &target.service,
            Some(&dispatch_body),
            crate::services::mcp_service::http_carries_method_override(
                &request_method_str,
                &headers,
                query.as_deref(),
                &dispatch_body,
            ),
            llm_scope.guest,
        );
        let permission_headers = if provider_slug == "openai-codex" {
            chatgpt_translator::execution_header_map()
        } else {
            headers.clone()
        };
        crate::services::execution_permission_dispatch::admit_http(
            &state,
            &auth_user,
            operation_user_service_id.as_deref(),
            owner_for_approval.as_deref(),
            &mut target,
            &request_method_str,
            &dispatch_path,
            None,
            query.as_deref(),
            &dispatch_body,
            &permission_headers,
            None,
            &permission_operation,
            is_auto_connected_for_approval,
            None,
        )
        .await?;
    }

    // Check approval against the owner selected by credential resolution.
    // Legacy credentials are personal, so `None` retains the actor fallback.
    let approval_auto = check_llm_approval(
        &state,
        &auth_user,
        &service_id,
        &service,
        &path,
        &request_method_str,
        if body_bytes.is_empty() {
            None
        } else {
            Some(&body_bytes)
        },
        owner_for_approval.as_deref(),
        is_auto_connected_for_approval,
        llm_scope.guest,
        operation_user_service_id.as_deref(),
        crate::services::mcp_service::http_carries_method_override(
            method.as_str(),
            &headers,
            query.as_deref(),
            &body_bytes,
        ),
    )
    .await?;

    let mut assistant_decision =
        crate::services::assistant_service_execution::check_http_projected(
            &state,
            &auth_user,
            operation_user_service_id.as_deref(),
            owner_for_approval.as_deref(),
            &target,
            &request_method_str,
            &dispatch_path,
            query.as_deref(),
            &dispatch_body,
            headers
                .get(crate::services::assistant_service_execution::ACK_HEADER)
                .and_then(|value| value.to_str().ok()),
            None,
            &headers,
            &projection,
        )
        .await
        .inspect_err(|error| request_audit.admission_error(error))?;
    if let Some(refusal) = assistant_decision.refusal.as_ref() {
        request_audit.denied(409);
        return Ok((axum::http::StatusCode::CONFLICT, axum::Json(refusal)).into_response());
    }
    if let Some(admission) = assistant_decision.admission.as_mut() {
        admission
            .materialize_http(
                &state.db,
                &state.encryption_keys,
                &mut target,
                &request_method_str,
                &dispatch_path,
                &projection,
            )
            .await
            .inspect_err(|error| request_audit.admission_error(error))?;
    }
    target
        .require_credential_materialized()
        .inspect_err(|error| request_audit.admission_error(error))?;

    let billing_owner = state
        .billing
        .owner_resolver()
        .resolve_for_assistant_execution(
            &billing_resolution_user_id,
            billing_resource_owner_id,
            credential_class,
            auth_user.org_agent_access.as_deref(),
        )
        .await
        .inspect_err(|error| request_audit.admission_error(error))?;
    let billing_ctx = crate::services::billing::BillingRouteContext::new(
        crate::services::billing::BillingIngress::LlmProvider,
        billing_request_id,
        billing_owner.owner_id,
        user_id_str.clone(),
        auth_user.api_key_id.clone(),
        operation_user_service_id.clone(),
        Some(service_id.clone()),
        Some(service.slug.clone()),
        crate::services::billing::NodeIntent::Direct,
        target.auth_method.clone(),
        credential_class,
        BillingMetric::Tokens,
        target.service.billing.as_ref().or(service.billing.as_ref()),
        state.billing.resale_enabled(),
    );
    let priced_operation =
        if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
            tool_operation
        } else {
            state
                .billing
                .http_operation(&billing_ctx, &request_method_str, &operation_path)
                .await
                .inspect_err(|error| request_audit.admission_error(error))?
        };
    let mut billing_ctx = billing_ctx
        .with_assistant_payer(auth_user.assistant_chat.as_deref())
        .with_assistant_provenance(
            auth_user.assistant_turn_fence.is_some(),
            false,
            crate::services::llm_usage_service::model_execution(
                true,
                &request_method_str,
                &operation_path,
                false,
            ),
        )
        .with_operation(priced_operation.as_deref())
        .with_llm_request_bound(
            &request_method_str,
            &operation_path,
            Some(&body_bytes),
            None,
            state.config.llm_max_body_size,
        );
    billing_ctx.capture_requested_model(&body_bytes);
    let concurrency = crate::services::service_concurrency_service::acquire(
        &state.db,
        &target.service,
        &auth_user.user_id.to_string(),
    )
    .await?;
    let metered = state
        .billing
        .open(&billing_ctx)
        .await
        .inspect_err(|error| request_audit.admission_error(error))?
        .with_hold_lease(&state.db);

    // Preserve selected credentials and Codex bearer synthesis. The shared
    // helper admits optional legacy tokens only for automatic no-auth routes.
    let delegated = if resolved_via_user_service {
        // New path: target already carries the credential. For openai-codex,
        // which reads the token via `extract_bearer_token`, synthesize a
        // bearer DelegatedCredential from the resolved target when possible.
        if provider_slug == "openai-codex" && target.auth_method == "bearer" {
            vec![delegation_service::DelegatedCredential {
                provider_slug: provider_slug.clone(),
                injection_method: "bearer".to_string(),
                injection_key: "Authorization".to_string(),
                credential: target.credential.clone(),
            }]
        } else if let Some(user_service_id) = operation_user_service_id.as_deref() {
            delegation_service::resolve_optional_auto_provision_credentials(
                &state.db,
                &state.encryption_keys,
                proxy_service::delegated_credential_owner(
                    &user_id_str,
                    owner_for_approval.as_deref(),
                ),
                user_service_id,
                &service_id,
                &target,
                Some(&state.connection_expiry_notifier),
            )
            .await?
        } else {
            Vec::new()
        }
    } else {
        delegation_service::resolve_delegated_credentials(
            &state.db,
            &state.encryption_keys,
            &user_id_str,
            &service_id,
            Some(&state.connection_expiry_notifier),
        )
        .await
        .map_err(|e| {
            AppError::BadRequest(format!(
                "Provider credentials not available: {e}. Please connect the provider first."
            ))
        })?
    };

    // OpenAI Codex: use the specialized HTTP SSE transport with Responses API
    // translation and Codex-specific headers.
    let egress_guard = assistant_decision
        .admission
        .as_ref()
        .map(|admission| {
            admission
                .http_egress(
                    &state.db,
                    &state.encryption_keys,
                    &target,
                    method.as_str(),
                    &dispatch_path,
                )
                .projected(&projection)
                .observed(model_request.as_ref())
        })
        .or_else(|| {
            crate::services::assistant_service_execution::HttpEgressGuard::model_observation_only(
                model_request.as_ref(),
            )
        });
    let egress_guard =
        crate::services::assistant_service_execution::HttpEgressGuard::with_channel_guest(
            egress_guard,
            &state.db,
            auth_user.assistant_chat.as_deref(),
            None,
        );
    let execution = Box::pin(async {
        if let (Some(chat), Some(admission), Some(id)) = (
            auth_user.assistant_chat.as_deref(),
            assistant_decision.admission.as_ref(),
            operation_user_service_id.as_deref(),
        ) {
            let validation = async {
                crate::services::assistant_service_execution::verify_resolved_projected(
                    &state.db,
                    &state.encryption_keys,
                    chat,
                    id,
                    &target,
                    method.as_str(),
                    &dispatch_path,
                    &projection,
                )
                .await?;
                admission.revalidate(&state.db, id, Some(&target)).await
            }
            .await;
            if let Err(error) = validation {
                state
                    .billing
                    .reject_before_send(&metered, "assistant_authority_changed", false)
                    .await?;
                return Err(error);
            }
        }
        let response = if provider_slug == "openai-codex" && !body_bytes.is_empty() {
            let body_json: serde_json::Value = serde_json::from_slice(&body_bytes)
                .map_err(|e| AppError::BadRequest(format!("Invalid JSON body: {e}")))?;
            let usage_context = llm_usage_service::UsageAuditContext {
                db: state.db.clone(),
                user_id: user_id_str.clone(),
                provider_slug: Some(provider_slug.clone()),
                service_id: Some(service_id.clone()),
                model: body_json
                    .get("model")
                    .and_then(|value| value.as_str())
                    .map(str::to_string),
                path: path.clone(),
                api_key_id: auth_user.api_key_id.clone(),
                api_key_name: auth_user.api_key_name.clone(),
            };

            // Path determines response format: chat/completions → Chat Completions,
            // responses → Responses API passthrough
            let is_chat_completions_path = path.contains("chat/completions");

            let translator = llm_gateway_service::get_translator(&provider_slug);
            let translated = translator.translate_request(&path, &body_json)?;

            let request_len = serde_json::to_vec(&translated.body)
                .map(|bytes| bytes.len() as i64)
                .unwrap_or(body_bytes.len() as i64);

            let bearer_token = extract_bearer_token(&delegated)?;
            let is_streaming = body_json
                .get("stream")
                .and_then(|s| s.as_bool())
                .unwrap_or(false);
            let usage_complete = chatgpt_usage_callback(
                state.billing.clone(),
                metered.clone(),
                request_len,
                metered
                    .route
                    .as_ref()
                    .and_then(|ctx| ctx.resale.as_ref().map(|spec| spec.metric)),
                body_json
                    .get("model")
                    .and_then(|value| value.as_str())
                    .map(str::to_string),
            );

            state.billing.mark_forwarded(&metered).await?;
            fence_guest_model_dispatch(&state, &auth_user, &metered).await?;
            if let Some(guard) = egress_guard.as_ref()
                && let Err(error) = guard.revalidate().await
            {
                state
                    .billing
                    .reject_before_send(&metered, "assistant_authority_changed", false)
                    .await?;
                return Err(error);
            }
            chatgpt_translator::send_to_chatgpt(
                &translated.body,
                &bearer_token,
                is_streaming,
                is_chat_completions_path,
                query.as_deref(),
                Some(usage_context),
                Some(usage_complete),
                billing_egress_permit,
                Some(&target),
            )
            .await?
        } else {
            let body = if body_bytes.is_empty() {
                None
            } else {
                Some(force_stream_usage_bytes_for_provider(
                    &provider_slug,
                    &path,
                    body_bytes,
                ))
            };
            let request_len = body.as_ref().map(|bytes| bytes.len() as i64).unwrap_or(0);

            let reqwest_method = convert_method(&method)?;
            let reqwest_headers = convert_headers(&headers);

            state.billing.mark_forwarded(&metered).await?;
            let location = super::proxy::AsyncLocationContext::new(
                &target,
                &caller_uri,
                &caller_path,
                &delegated,
            );
            fence_guest_model_dispatch(&state, &auth_user, &metered).await?;
            let downstream_result = proxy_service::forward_request_with_egress_guard(
                llm_scope.redirects(),
                &target,
                reqwest_method,
                &path,
                query.as_deref(),
                reqwest_headers,
                proxy_service::ProxyBody::Buffered(body),
                vec![].into(), // no identity headers for LLM proxy
                delegated,
                None,
                &state.token_exchange_cache,
                &state.cloud_response_cache,
                vec![llm_usage_service::identity_encoding_header()].into(),
                billing_egress_permit,
                egress_guard.as_ref(),
            )
            .await;
            if matches!(
                &downstream_result,
                Err(proxy_service::ForwardRequestError::PreDispatchRejected(_))
            ) {
                state
                    .billing
                    .reject_before_send(&metered, "assistant_authority_changed", false)
                    .await?;
            }
            let downstream_response =
                crate::services::assistant_service_execution::observe_transport(
                    &state.db,
                    auth_user.assistant_chat.as_deref(),
                    assistant_decision.admission.as_ref(),
                    downstream_result,
                )
                .await?;
            llm_usage_service::warn_http_usage_encoding(&service_id, &downstream_response);

            let usage_context = llm_usage_service::UsageAuditContext {
                db: state.db.clone(),
                user_id: user_id_str.clone(),
                provider_slug: Some(provider_slug.clone()),
                service_id: Some(service_id.clone()),
                model: None,
                path: path.clone(),
                api_key_id: auth_user.api_key_id.clone(),
                api_key_name: auth_user.api_key_name.clone(),
            };

            let location = location.map(|ctx| ctx.after_redirects(&downstream_response));
            build_filtered_response(
                downstream_response,
                location.as_ref(),
                Some(usage_context),
                state.config.proxy_stream_idle_timeout_secs,
                metered.clone(),
                state.billing.clone(),
                request_len,
            )
            .await?
        };

        Ok(response)
    });
    let response = match concurrency {
        Some(lease) => {
            let response = lease.run(execution).await?;
            lease.hold_response(response)
        }
        None => execution.await?,
    };
    let receipt_operation =
        operation_descriptor::build_llm_descriptor(&request_method_str, &path, None);
    let response = assistant_decision
        .finish_http(
            response,
            state.db.clone(),
            auth_user.assistant_chat.as_deref().cloned(),
            &request_method_str,
            crate::services::assistant_service_execution::HttpApprovalReceipt::new(
                approval_auto,
                &service_id,
                &service.name,
                &receipt_operation,
            ),
        )
        .await;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "llm_proxy_request",
        Some(serde_json::json!({
            "provider_slug": &provider_slug,
            "method": method.as_str(),
            "path": &path,
            "response_status": response.status().as_u16(),
            "api_key_id": &auth_user.api_key_id,
            "api_key_name": &auth_user.api_key_name,
        })),
    );

    if let Some(model) = &model_request {
        model.complete().await?;
    }
    request_audit.response(response.status().as_u16()).await;
    Ok(response)
}

/// ANY /api/v1/llm/gateway/v1/{*path}
///
/// OpenAI-compatible gateway. Accepts OpenAI-format requests, routes to the
/// correct provider based on the `model` field, translates request/response
/// formats as needed.
pub fn gateway_request(
    state: State<AppState>,
    auth_user: AuthUser,
    path: Path<String>,
    mut request: Request<Body>,
) -> futures::future::BoxFuture<'static, AppResult<Response>> {
    Box::pin(async move {
        if let Some(context) = &auth_user.execution_permission {
            context.bind_cancellation(crate::downstream_disconnect::request_cancellation(&request));
        }
        let trace = crate::turn_trace::TurnContext::for_request(
            request.headers(),
            auth_user
                .assistant_chat
                .as_ref()
                .and_then(|chat| chat.turn_id.as_deref()),
        );
        let model = if request.method() == Method::POST
            && crate::services::assistant_model_observer::protocol(&path.0)
                != crate::services::assistant_model_observer::Protocol::Unknown
        {
            crate::services::assistant_model_observer::ModelRequest::from_auth(
                &state.0.db,
                &auth_user,
            )
        } else {
            None
        };
        crate::services::assistant_model_observer::CURRENT_MODEL
            .scope(
                model,
                trace.response(crate::turn_trace::Stage::Proxy, async move {
                    let diagnostic = super::invocation_diagnostics::HttpInvocation::start(
                        &state.0,
                        &mut request,
                    );
                    if diagnostic.is_none() {
                        return Box::pin(gateway_request_inner(state, auth_user, path, request))
                            .await;
                    }
                    let result = Box::pin(gateway_request_inner(
                        state.clone(),
                        auth_user.clone(),
                        path,
                        request,
                    ))
                    .await;
                    super::invocation_diagnostics::HttpInvocation::finish(
                        diagnostic, &state.0, &auth_user, result,
                    )
                    .await
                }),
            )
            .await
    })
}

async fn gateway_request_inner(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(path): Path<String>,
    request: Request<Body>,
) -> AppResult<Response> {
    if !auth_user.assistant_operation_scopes.is_empty() {
        crate::services::proxy_authorization::CanonicalPath::from_mcp_built(request.uri().path())?;
    }
    let model_cancellation = crate::downstream_disconnect::request_cancellation(&request);
    let gateway_started_at = std::time::Instant::now();
    let gateway_uri = request.uri().clone();
    let gateway_extensions = request.extensions().clone();
    llm_gateway_service::require_ordinary_purpose(auth_user.api_key_purpose)?;
    auth_user.ensure_llm_proxy_access()?;
    auth_user
        .ensure_live_assistant_turn(&state.db, "llm.gateway")
        .await?;
    if path == "assistant-model-context" {
        return super::assistant_platform_models::context(&state, &auth_user, request).await;
    }
    let billing_egress_permit = enforce_llm_billing_classification(
        &request,
        crate::services::billing::BillingIngress::LlmGateway,
    )?;

    // Per-agent rate limit check
    crate::mw::rate_limit::check_agent_rate_limit(&state.per_agent_limiter, &auth_user).await?;

    let method = request.method().clone();
    let query = request.uri().query().map(String::from);
    let headers = request.headers().clone();

    // Read the full request body to extract the model field
    let body_bytes = super::body_limit::read_request_body(
        request,
        state.config.llm_max_body_size,
        "LLM gateway",
    )
    .await?;
    check_channel_guest_model_request(
        &auth_user,
        &method,
        &path,
        query.as_deref(),
        &headers,
        &body_bytes,
    )?;

    capture_permission_input(
        &auth_user,
        None,
        &path,
        &method,
        query.as_deref(),
        &body_bytes,
        &headers,
    );

    // Parse body as JSON to extract model
    let body_json: serde_json::Value = if body_bytes.is_empty() {
        return Err(AppError::ValidationError(
            "Request body is required with a 'model' field".to_string(),
        ));
    } else {
        serde_json::from_slice(&body_bytes)
            .map_err(|e| AppError::BadRequest(format!("Invalid JSON body: {e}")))?
    };

    let is_streaming = body_json.get("stream").and_then(|v| v.as_bool()) == Some(true);

    let model = body_json
        .get("model")
        .and_then(|m| m.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            AppError::ValidationError("'model' field is required in request body".to_string())
        })?;

    // Reserved platform IDs must never fall through to provider-name heuristics.
    if model.starts_with("nyxid/") {
        return Box::pin(super::platform_model_gateway::execute(
            state,
            auth_user,
            path,
            method,
            query,
            headers,
            body_bytes,
            body_json,
            model_cancellation,
        ))
        .await;
    }

    if let Some(pool_slug) = model.strip_prefix("pool:") {
        if pool_slug.is_empty() || pool_slug.contains('/') {
            return Err(AppError::BadRequest("Invalid pool model alias".into()));
        }
        let mut pool_request = Request::builder()
            .method(method)
            .uri(gateway_uri)
            .body(Body::from(body_bytes))
            .map_err(|e| AppError::Internal(e.to_string()))?;
        *pool_request.headers_mut() = headers;
        *pool_request.extensions_mut() = gateway_extensions;
        pool_request
            .extensions_mut()
            .insert(super::proxy::PoolGatewayIngress);
        pool_request
            .extensions_mut()
            .insert(super::proxy::PoolIngressAdmitted);
        pool_request
            .extensions_mut()
            .insert(super::proxy::ProxyExchangeStartedAt(gateway_started_at));
        return Box::pin(super::proxy::proxy_request_by_slug(
            State(state),
            auth_user,
            crate::telemetry::TelemetryContext::default(),
            Path((pool_slug.to_owned(), path)),
            pool_request,
        ))
        .await;
    }

    Box::pin(gateway_provider_request(
        state,
        auth_user,
        path,
        method,
        query,
        headers,
        body_bytes,
        body_json,
        model,
        is_streaming,
        billing_egress_permit,
        gateway_extensions
            .get::<super::invocation_diagnostics::Target>()
            .cloned(),
    ))
    .await
}

async fn fence_guest_model_dispatch(
    state: &AppState,
    auth: &AuthUser,
    metered: &crate::services::billing::meter::MeteredProxyContext,
) -> AppResult<()> {
    if auth
        .assistant_chat
        .as_ref()
        .is_some_and(|chat| chat.channel_guest.is_some())
        && let Err(error) = auth
            .ensure_live_assistant_turn(&state.db, "llm.dispatch")
            .await
    {
        state
            .billing
            .reject_before_send(metered, "assistant_authority_changed", false)
            .await?;
        return Err(error);
    }
    Ok(())
}

// Provider-specific resolution and translation is outside the pool entrance's
// poll frame. A pool never constructs or polls this larger state machine.
#[allow(clippy::too_many_arguments)]
async fn gateway_provider_request(
    state: AppState,
    auth_user: AuthUser,
    path: String,
    method: Method,
    query: Option<String>,
    headers: axum::http::HeaderMap,
    body_bytes: bytes::Bytes,
    mut body_json: serde_json::Value,
    model: String,
    is_streaming: bool,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    diagnostic_target: Option<super::invocation_diagnostics::Target>,
) -> AppResult<Response> {
    if crate::services::assistant_service_execution::is_shared_auth(&auth_user)
        && (method == Method::CONNECT || headers.contains_key(axum::http::header::UPGRADE))
    {
        return Err(AppError::Forbidden(
            "Shared streams must use the service proxy".into(),
        ));
    }
    let user_id_str = auth_user.user_id.to_string();
    // Resolve provider slug from model name
    let primary_slug =
        llm_gateway_service::resolve_provider_for_model(&model).ok_or_else(|| {
            AppError::BadRequest(format!(
                "Unknown model: '{model}'. Cannot determine provider."
            ))
        })?;

    // Try to find the user's active token for the resolved provider.
    // For OpenAI models, fall back to openai-codex if openai is not connected.
    let (provider_slug, selected) =
        resolve_provider_slug_for_caller(&state, &auth_user, primary_slug).await?;
    body_json = force_stream_usage_for_provider(&provider_slug, &path, body_json);

    let service = match selected {
        Some(service) => *service,
        None => {
            llm_gateway_service::resolve_llm_service_by_slug(&state.db, &provider_slug)
                .await?
                .0
        }
    };
    crate::services::shutdown::diagnostics::resolved_catalog(&service);

    let service_id = service.id.clone();

    // Get the translator
    let translator = llm_gateway_service::get_translator(&provider_slug);

    // Apply translation if needed
    let (final_path, final_body_bytes, extra_headers) = if translator.needs_translation() {
        let translated = translator.translate_request(&path, &body_json)?;

        let translated_bytes = serde_json::to_vec(&translated.body).map_err(|e| {
            AppError::Internal(format!("Failed to serialize translated request: {e}"))
        })?;

        (
            translated.path,
            Some(bytes::Bytes::from(translated_bytes)),
            translated.extra_headers,
        )
    } else {
        // M-2: body_bytes guaranteed non-empty (validated above), use directly
        (path.clone(), Some(body_bytes.clone()), vec![])
    };
    drop(body_json);

    Box::pin(preflight_llm_deny_before_resolution(
        &state,
        &auth_user,
        &service_id,
        &path,
        "POST",
        if body_bytes.is_empty() {
            None
        } else {
            Some(&body_bytes)
        },
    ))
    .await?;

    let tool_operation = if service.offering_kind
        == crate::models::downstream_service::OfferingKind::Tool
    {
        let canonical =
            crate::services::proxy_authorization::CanonicalPath::from_rest_decoded(&final_path)?;
        crate::services::tool_publication_service::gate(&state.db, &service, "POST", &canonical)
            .await?
    } else {
        None
    };
    let requested_path = final_path.clone();

    // Two-tier proxy target resolution (mirrors `llm_proxy_request`):
    //   1. Prefer the new UserService / UserApiKey model, which bakes the
    //      credential into `target` (via auth_method + credential).
    //   2. Fall back to the legacy `DownstreamService` path for users who
    //      still have `UserProviderToken` records.
    //
    // Capture `effective_owner_for_approval` along the way so the approval
    // check below can apply the org-aware cascade -- for org-routed
    // resolutions the owner is the org's user_id, otherwise it falls
    // through to the actor.
    let mut effective_owner_for_approval: Option<String> = None;
    let mut is_auto_connected_for_approval = false;
    // See `llm_proxy_request` for why we pass `None` as the slug here
    // instead of `provider_slug` -- the URL's provider slug does not
    // match UserService.slug, which is user-chosen at provision time.
    let mut credential_source = None;
    let mut operation_user_service_id = None;
    let projection = crate::services::assistant_service_execution::HttpProjection {
        apply_agent_override: false,
        replace_headers: provider_slug == "openai-codex",
        base_url: translator.gateway_base_url().map(str::to_owned),
        extra_headers: if provider_slug == "openai-codex" {
            chatgpt_translator::execution_headers()
        } else {
            extra_headers.clone()
        },
        ..Default::default()
    };
    let (target, resolved_via_user_service, master_credential) =
        match crate::services::assistant_service_execution::resolve_implicit_for_request(
            &state,
            &auth_user,
            &service_id,
            Some((
                "POST",
                &final_path,
                query.as_deref(),
                final_body_bytes.as_deref().unwrap_or_default(),
                &headers,
                &projection,
            )),
        )
        .await?
        {
            Some(resolution) => {
                if let Some(target) = &diagnostic_target {
                    target.record(Some(&resolution.user_service_id));
                }
                operation_user_service_id = Some(resolution.user_service_id.clone());
                credential_source = resolution.credential_source;
                is_auto_connected_for_approval = resolution.is_auto_connected;
                effective_owner_for_approval = Some(
                    resolution
                        .org_routing
                        .as_ref()
                        .map(|r| r.org_user_id.clone())
                        .unwrap_or_else(|| auth_user.proxy_resolution_user_id()),
                );
                let pool_metadata = resolution.pool_selection.as_ref().map(|selection| {
                    serde_json::json!({
                        "pool_id": selection.pool_id,
                        "pool_slug": selection.pool_slug,
                        "chosen_user_service_id": selection.selected_member_id,
                        "pool_strategy": selection.strategy.as_str(),
                    })
                });
                // Audit org-routed LLM gateway calls so the org's owner can
                // see who is using shared credentials. Mirrors the pattern
                // in handlers/proxy.rs.
                if let Some(routing) = &resolution.org_routing {
                    let mut event_data = serde_json::json!({
                        "routed_via": "org",
                        "service_id": service_id,
                        "user_service_id": resolution.user_service_id,
                        "org_user_id": routing.org_user_id,
                        "member_user_id": routing.member_user_id,
                        "membership_id": routing.membership_id,
                    });
                    if let Some(metadata) = pool_metadata.clone()
                        && let (Some(dst), Some(src)) =
                            (event_data.as_object_mut(), metadata.as_object())
                    {
                        dst.extend(src.clone());
                    }
                    audit_service::log_for_user(
                        state.db.clone(),
                        &auth_user,
                        "llm_gateway_routed_via_org",
                        Some(event_data),
                    );
                } else {
                    let mut event_data = serde_json::json!({
                        "routed_via": "personal",
                        "service_id": service_id,
                        "user_service_id": resolution.user_service_id,
                    });
                    if let Some(metadata) = pool_metadata
                        && let (Some(dst), Some(src)) =
                            (event_data.as_object_mut(), metadata.as_object())
                    {
                        dst.extend(src.clone());
                    }
                    audit_service::log_for_user(
                        state.db.clone(),
                        &auth_user,
                        "llm_gateway_routed_via_personal",
                        Some(event_data),
                    );
                }
                (resolution.target, true, resolution.master_credential)
            }
            None => {
                let legacy = proxy_service::resolve_proxy_target(
                    &state.db,
                    &state.encryption_keys,
                    &user_id_str,
                    &service_id,
                    state.platform_user_rate_limit,
                )
                .await?;
                // Still personal routing — attribute it so unmigrated users
                // are present in the audit trail just like migrated ones.
                // `user_service_id` is null because the legacy path resolves
                // straight from the catalog + provider-token store, with no
                // `UserService` record to point at. See NyxID#423.
                audit_service::log_for_user(
                    state.db.clone(),
                    &auth_user,
                    "llm_gateway_routed_via_personal",
                    Some(serde_json::json!({
                        "routed_via": "personal",
                        "service_id": service_id,
                        "user_service_id": serde_json::Value::Null,
                    })),
                );
                (legacy, false, false)
            }
        };

    let llm_scope = Box::pin(enforce_agent_llm_operations(
        &state.db,
        &auth_user,
        operation_user_service_id.as_deref(),
        &service_id,
        method.as_str(),
        &final_path,
        &headers,
        query.as_deref(),
        final_body_bytes.as_deref().unwrap_or_default(),
    ))
    .await?;
    if llm_scope.identity.is_some() {
        crate::services::agent_operation_scope_service::validate_target(&target, method.as_str())?;
    }
    let final_path = llm_scope.forwarding.clone().unwrap_or(final_path);
    // The gateway sends `final_body_bytes` unchanged on every branch.
    llm_scope.check_outbound(
        &auth_user,
        method.as_str(),
        &final_path,
        query.as_deref(),
        final_body_bytes.as_deref().unwrap_or_default(),
        &headers,
    )?;

    let mut target = target;
    projection.apply(&mut target);
    // Only enrolled callers can carry coverage; unenrolled requests skip this work.
    let billing_resolution_user_id = auth_user.proxy_resolution_user_id();
    let billing_resource_owner_id = effective_owner_for_approval
        .as_deref()
        .unwrap_or(&billing_resolution_user_id);
    let credential_class = llm_credential_class(
        resolved_via_user_service,
        master_credential,
        credential_source.as_deref(),
        &target,
    );
    let billing_request_id = uuid::Uuid::new_v4().to_string();
    let mut request_audit = crate::services::service_insights_activity::RequestAudit::new(
        &state.db,
        &auth_user,
        operation_user_service_id.as_deref(),
        &service_id,
        billing_resource_owner_id,
        &billing_request_id,
        credential_class,
    );
    let model_request = crate::services::assistant_model_observer::current();
    if let Some(model) = &model_request {
        model.configure_policy(
            &auth_user,
            &target.service,
            method.as_str(),
            &path,
            query.as_deref(),
            &headers,
            &body_bytes,
            None,
        );
    }
    request_audit.observe_model(model_request.as_ref());
    if auth_user.execution_permission.is_some() {
        let mut permission_operation = operation_descriptor::build_llm_descriptor(
            "POST",
            &final_path,
            final_body_bytes.as_deref(),
        );
        operation_descriptor::apply_inference_contract(
            &mut permission_operation,
            &target.service,
            final_body_bytes.as_deref(),
            crate::services::mcp_service::http_carries_method_override(
                "POST",
                &headers,
                query.as_deref(),
                final_body_bytes.as_deref().unwrap_or_default(),
            ),
            llm_scope.guest,
        );
        let permission_headers = if provider_slug == "openai-codex" {
            chatgpt_translator::execution_header_map()
        } else {
            headers.clone()
        };
        crate::services::execution_permission_dispatch::admit_http(
            &state,
            &auth_user,
            operation_user_service_id.as_deref(),
            effective_owner_for_approval.as_deref(),
            &mut target,
            "POST",
            &final_path,
            None,
            query.as_deref(),
            final_body_bytes.as_deref().unwrap_or_default(),
            &permission_headers,
            None,
            &permission_operation,
            is_auto_connected_for_approval,
            None,
        )
        .await?;
    }

    // Check approval if user has it enabled (uses cascade if the service
    // turned out to be org-owned).
    let approval_auto = check_llm_approval(
        &state,
        &auth_user,
        &service_id,
        &service,
        &path,
        "POST",
        if body_bytes.is_empty() {
            None
        } else {
            Some(&body_bytes)
        },
        effective_owner_for_approval.as_deref(),
        is_auto_connected_for_approval,
        llm_scope.guest,
        operation_user_service_id.as_deref(),
        crate::services::mcp_service::http_carries_method_override(
            method.as_str(),
            &headers,
            query.as_deref(),
            &body_bytes,
        ),
    )
    .await?;

    let mut assistant_decision =
        crate::services::assistant_service_execution::check_http_projected(
            &state,
            &auth_user,
            operation_user_service_id.as_deref(),
            effective_owner_for_approval.as_deref(),
            &target,
            "POST",
            &final_path,
            query.as_deref(),
            final_body_bytes.as_deref().unwrap_or_default(),
            headers
                .get(crate::services::assistant_service_execution::ACK_HEADER)
                .and_then(|value| value.to_str().ok()),
            None,
            &headers,
            &projection,
        )
        .await
        .inspect_err(|error| request_audit.admission_error(error))?;
    if let Some(refusal) = assistant_decision.refusal.as_ref() {
        request_audit.denied(409);
        return Ok((axum::http::StatusCode::CONFLICT, axum::Json(refusal)).into_response());
    }
    if let Some(admission) = assistant_decision.admission.as_mut() {
        admission
            .materialize_http(
                &state.db,
                &state.encryption_keys,
                &mut target,
                "POST",
                &final_path,
                &projection,
            )
            .await
            .inspect_err(|error| request_audit.admission_error(error))?;
    }
    target
        .require_credential_materialized()
        .inspect_err(|error| request_audit.admission_error(error))?;

    let billing_owner = state
        .billing
        .owner_resolver()
        .resolve_for_assistant_execution(
            &billing_resolution_user_id,
            billing_resource_owner_id,
            credential_class,
            auth_user.org_agent_access.as_deref(),
        )
        .await
        .inspect_err(|error| request_audit.admission_error(error))?;
    let billing_ctx = crate::services::billing::BillingRouteContext::new(
        crate::services::billing::BillingIngress::LlmGateway,
        billing_request_id,
        billing_owner.owner_id,
        user_id_str.clone(),
        auth_user.api_key_id.clone(),
        operation_user_service_id,
        Some(service_id.clone()),
        Some(service.slug.clone()),
        crate::services::billing::NodeIntent::Direct,
        target.auth_method.clone(),
        credential_class,
        BillingMetric::Tokens,
        target.service.billing.as_ref().or(service.billing.as_ref()),
        state.billing.resale_enabled(),
    );
    let priced_operation =
        if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
            tool_operation
        } else {
            state
                .billing
                .http_operation(&billing_ctx, "POST", &requested_path)
                .await
                .inspect_err(|error| request_audit.admission_error(error))?
        };
    let mut billing_ctx = billing_ctx
        .with_assistant_payer(auth_user.assistant_chat.as_deref())
        .with_assistant_provenance(
            auth_user.assistant_turn_fence.is_some(),
            false,
            crate::services::llm_usage_service::model_execution(
                true,
                "POST",
                &requested_path,
                false,
            ),
        )
        .with_operation(priced_operation.as_deref())
        .with_llm_request_bound(
            "POST",
            &requested_path,
            Some(&body_bytes),
            None,
            state.config.llm_max_body_size,
        );
    billing_ctx.capture_requested_model(&body_bytes);
    drop(body_bytes);
    let concurrency = crate::services::service_concurrency_service::acquire(
        &state.db,
        &target.service,
        &auth_user.user_id.to_string(),
    )
    .await?;
    let metered = state
        .billing
        .open(&billing_ctx)
        .await
        .inspect_err(|error| request_audit.admission_error(error))?
        .with_hold_lease(&state.db);

    // Match the provider route: selected credentials stay on their existing
    // path; automatic no-auth routes can add optional legacy provider tokens.
    let delegated = if resolved_via_user_service {
        if provider_slug == "openai-codex" && target.auth_method == "bearer" {
            vec![delegation_service::DelegatedCredential {
                provider_slug: provider_slug.clone(),
                injection_method: "bearer".to_string(),
                injection_key: "Authorization".to_string(),
                credential: target.credential.clone(),
            }]
        } else if let Some(user_service_id) = billing_ctx.user_service_id.as_deref() {
            delegation_service::resolve_optional_auto_provision_credentials(
                &state.db,
                &state.encryption_keys,
                proxy_service::delegated_credential_owner(
                    &user_id_str,
                    effective_owner_for_approval.as_deref(),
                ),
                user_service_id,
                &service_id,
                &target,
                Some(&state.connection_expiry_notifier),
            )
            .await?
        } else {
            Vec::new()
        }
    } else {
        delegation_service::resolve_delegated_credentials(
            &state.db,
            &state.encryption_keys,
            &user_id_str,
            &service_id,
            Some(&state.connection_expiry_notifier),
        )
        .await
        .map_err(|e| {
            AppError::BadRequest(format!(
                "Provider '{}' not connected. Connect at /providers. ({})",
                provider_slug, e
            ))
        })?
    };

    let reqwest_method = convert_method(&method)?;
    let mut reqwest_headers = convert_headers(&headers);

    // Remove forwarded headers that the translator wants to override, so
    // the translator's version takes precedence (reqwest appends, not replaces).
    for (key, _) in &extra_headers {
        if let Ok(name) = reqwest::header::HeaderName::from_bytes(key.as_bytes()) {
            reqwest_headers.remove(&name);
        }
    }

    // L-4: Extend delegated credentials immutably via iterator chaining
    let delegated: Vec<_> =
        delegated
            .into_iter()
            .chain(extra_headers.iter().map(|(key, value)| {
                delegation_service::DelegatedCredential {
                    provider_slug: provider_slug.clone(),
                    injection_method: "header".to_string(),
                    injection_key: key.clone(),
                    credential: value.clone().into(),
                }
            }))
            .collect();

    // Construct usage context once -- all branches share the same fields.
    let usage_context = llm_usage_service::UsageAuditContext {
        db: state.db.clone(),
        user_id: user_id_str.clone(),
        provider_slug: Some(provider_slug.clone()),
        service_id: Some(service_id.clone()),
        model: Some(model.to_string()),
        path: path.clone(),
        api_key_id: auth_user.api_key_id.clone(),
        api_key_name: auth_user.api_key_name.clone(),
    };
    let idle_timeout_secs = state.config.proxy_stream_idle_timeout_secs;
    let request_len = final_body_bytes
        .as_ref()
        .map(|body| body.len() as i64)
        .unwrap_or(0);

    // OpenAI Codex: use the specialized HTTP SSE transport and preserve query
    // parameters on the translated request.
    let egress_guard = assistant_decision
        .admission
        .as_ref()
        .map(|admission| {
            admission
                .http_egress(
                    &state.db,
                    &state.encryption_keys,
                    &target,
                    method.as_str(),
                    &final_path,
                )
                .projected(&projection)
                .observed(model_request.as_ref())
        })
        .or_else(|| {
            crate::services::assistant_service_execution::HttpEgressGuard::model_observation_only(
                model_request.as_ref(),
            )
        });
    let egress_guard =
        crate::services::assistant_service_execution::HttpEgressGuard::with_channel_guest(
            egress_guard,
            &state.db,
            auth_user.assistant_chat.as_deref(),
            None,
        );
    let execution = Box::pin(async {
        if let (Some(chat), Some(admission), Some(id)) = (
            auth_user.assistant_chat.as_deref(),
            assistant_decision.admission.as_ref(),
            billing_ctx.user_service_id.as_deref(),
        ) {
            let validation = async {
                crate::services::assistant_service_execution::verify_resolved_projected(
                    &state.db,
                    &state.encryption_keys,
                    chat,
                    id,
                    &target,
                    method.as_str(),
                    &final_path,
                    &projection,
                )
                .await?;
                admission.revalidate(&state.db, id, Some(&target)).await
            }
            .await;
            if let Err(error) = validation {
                state
                    .billing
                    .reject_before_send(&metered, "assistant_authority_changed", false)
                    .await?;
                return Err(error);
            }
        }
        let response = if provider_slug == "openai-codex" {
            let bearer_token = extract_bearer_token(&delegated)?;
            // final_body_bytes is already the translated Responses API body
            let translated_body: serde_json::Value = serde_json::from_slice(
                final_body_bytes.as_deref().unwrap_or(&[]),
            )
            .map_err(|e| AppError::Internal(format!("Failed to parse translated body: {e}")))?;

            // Path determines response format: chat/completions → translate back
            // to Chat Completions, responses → return Responses API as-is
            let is_chat_completions_path = path.contains("chat/completions");
            let usage_complete = chatgpt_usage_callback(
                state.billing.clone(),
                metered.clone(),
                request_len,
                metered
                    .route
                    .as_ref()
                    .and_then(|ctx| ctx.resale.as_ref().map(|spec| spec.metric)),
                Some(model.to_string()),
            );

            state.billing.mark_forwarded(&metered).await?;
            fence_guest_model_dispatch(&state, &auth_user, &metered).await?;
            if let Some(guard) = egress_guard.as_ref()
                && let Err(error) = guard.revalidate().await
            {
                state
                    .billing
                    .reject_before_send(&metered, "assistant_authority_changed", false)
                    .await?;
                return Err(error);
            }
            chatgpt_translator::send_to_chatgpt(
                &translated_body,
                &bearer_token,
                is_streaming,
                is_chat_completions_path,
                query.as_deref(),
                Some(usage_context),
                Some(usage_complete),
                billing_egress_permit,
                Some(&target),
            )
            .await?
        } else {
            state.billing.mark_forwarded(&metered).await?;
            // The body selects the provider, so only external downloads have a caller URL.
            let location = super::proxy::AsyncLocationContext::for_target(&target, &delegated);
            fence_guest_model_dispatch(&state, &auth_user, &metered).await?;
            let downstream_result = proxy_service::forward_request_with_egress_guard(
                llm_scope.redirects(),
                &target,
                reqwest_method,
                &final_path,
                query.as_deref(),
                reqwest_headers,
                proxy_service::ProxyBody::Buffered(final_body_bytes),
                vec![].into(),
                delegated,
                None,
                &state.token_exchange_cache,
                &state.cloud_response_cache,
                vec![llm_usage_service::identity_encoding_header()].into(),
                billing_egress_permit,
                egress_guard.as_ref(),
            )
            .await;
            if matches!(
                &downstream_result,
                Err(proxy_service::ForwardRequestError::PreDispatchRejected(_))
            ) {
                state
                    .billing
                    .reject_before_send(&metered, "assistant_authority_changed", false)
                    .await?;
            }
            let downstream_response =
                crate::services::assistant_service_execution::observe_transport(
                    &state.db,
                    auth_user.assistant_chat.as_deref(),
                    assistant_decision.admission.as_ref(),
                    downstream_result,
                )
                .await?;
            llm_usage_service::warn_http_usage_encoding(&service_id, &downstream_response);

            // If translator needs translation, parse and translate the response
            if translator.needs_translation() && !downstream_response.status().is_redirection() {
                if is_streaming {
                    // Streaming: translate SSE events on the fly
                    build_translated_sse_response(
                        downstream_response,
                        translator,
                        Some(usage_context),
                        idle_timeout_secs,
                        metered.clone(),
                        state.billing.clone(),
                        request_len,
                    )
                    .await?
                } else {
                    // Non-streaming: buffer and translate the full response
                    build_translated_json_response(
                        downstream_response,
                        translator.as_ref(),
                        Some(usage_context),
                        metered.clone(),
                        state.billing.clone(),
                        request_len,
                    )
                    .await?
                }
            } else {
                build_filtered_response(
                    downstream_response,
                    location.as_ref(),
                    Some(usage_context),
                    idle_timeout_secs,
                    metered.clone(),
                    state.billing.clone(),
                    request_len,
                )
                .await?
            }
        };

        Ok(response)
    });
    let response = match concurrency {
        Some(lease) => {
            let response = lease.run(execution).await?;
            lease.hold_response(response)
        }
        None => execution.await?,
    };
    let receipt_operation = operation_descriptor::build_llm_descriptor("POST", &path, None);
    let response = assistant_decision
        .finish_http(
            response,
            state.db.clone(),
            auth_user.assistant_chat.as_deref().cloned(),
            "POST",
            crate::services::assistant_service_execution::HttpApprovalReceipt::new(
                approval_auto,
                &service_id,
                &service.name,
                &receipt_operation,
            ),
        )
        .await;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "llm_gateway_request",
        Some(serde_json::json!({
            "model": model,
            "provider_slug": &provider_slug,
            "method": method.as_str(),
            "path": &path,
            "response_status": response.status().as_u16(),
            "api_key_id": &auth_user.api_key_id,
            "api_key_name": &auth_user.api_key_name,
        })),
    );

    if let Some(model) = &model_request {
        model.complete().await?;
    }
    request_audit.response(response.status().as_u16()).await;
    Ok(response)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn check_channel_guest_model_request(
    auth: &AuthUser,
    method: &Method,
    path: &str,
    query: Option<&str>,
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> AppResult<()> {
    use crate::services::channel_guest_access::{guest_tools, policy};
    if auth
        .assistant_chat
        .as_deref()
        .is_some_and(|chat| chat.channel_guest.is_some())
        && !guest_tools::stateless_model_request(method, path, query, headers, body)
    {
        return Err(policy::denied());
    }
    Ok(())
}

/// Assistant selection is resolved before legacy provider fallback. In
/// particular an org primary must reach its exact consent gate instead of
/// silently becoming a personal Codex request.
async fn resolve_provider_slug_for_caller(
    state: &AppState,
    auth: &AuthUser,
    primary: &str,
) -> AppResult<llm_gateway_service::ProviderSelection> {
    let Some(chat) = auth.assistant_chat.as_deref() else {
        return resolve_provider_slug_with_fallback(
            &state.db,
            &auth.proxy_resolution_user_id(),
            primary,
        )
        .await;
    };
    let selection = state
        .db
        .collection::<bson::Document>(crate::services::assistant_service_execution::COLLECTION)
        .find_one(doc! {
            "kind":"selection", "user_id":&chat.user_id,
            "conversation_id":&chat.conversation_id, "api_key_id":&chat.api_key_id,
            "turn_id":&chat.turn_id, "expires_at":{"$gt":bson::DateTime::now()},
        })
        .await?;
    let slugs = llm_gateway_service::provider_candidates(primary);
    let mut primary_available = None;
    for slug in slugs {
        let (service, _) =
            match llm_gateway_service::resolve_llm_service_by_slug(&state.db, slug).await {
                Ok(resolved) => resolved,
                Err(AppError::NotFound(_) | AppError::BadRequest(_)) => continue,
                Err(error) => return Err(error),
            };
        if selection.as_ref().is_some_and(|row| {
            row.get_str("catalog_service_id") == Ok(service.id.as_str())
                || row
                    .get_document("operation")
                    .ok()
                    .and_then(|op| op.get_str("provider").ok())
                    == Some(service.id.as_str())
        }) {
            return Ok((slug.to_owned(), Some(Box::new(service))));
        }
        if slug == primary {
            let memberships = crate::services::org_service::list_memberships_for_member(
                &state.db,
                &chat.user_id,
                false,
            )
            .await?;
            let rows = crate::services::user_service_service::list_user_services_with_sources_selected_in_group(
                &state.db, &chat.user_id, false, false, &memberships,
                crate::services::user_service_service::ServiceSelection {
                    ids: None, catalog_service_id: Some(&service.id),
                },
            ).await?;
            if rows.iter().any(|row| {
                !matches!(
                    row.source,
                    crate::services::user_service_service::CredentialSource::Org {
                        allowed: false,
                        ..
                    }
                ) && (auth.allow_all_services
                    || auth.allowed_service_ids.contains(&row.service.id)
                    || service.inference.is_some())
            }) {
                primary_available = Some(Box::new(service));
            }
        }
    }
    if primary_available.is_some() {
        return Ok((primary.to_owned(), primary_available));
    }
    resolve_provider_slug_with_fallback(&state.db, &chat.user_id, primary).await
}

/// Extract the bearer token from delegated credentials.
fn extract_bearer_token(
    delegated: &[delegation_service::DelegatedCredential],
) -> AppResult<zeroize::Zeroizing<String>> {
    delegated
        .iter()
        .find(|c| c.injection_method == "bearer")
        .map(|c| c.credential.clone())
        .ok_or_else(|| {
            AppError::BadRequest(
                "No bearer token available for openai-codex. Connect the provider first."
                    .to_string(),
            )
        })
}

fn convert_method(method: &Method) -> AppResult<reqwest::Method> {
    match *method {
        Method::GET => Ok(reqwest::Method::GET),
        Method::POST => Ok(reqwest::Method::POST),
        Method::PUT => Ok(reqwest::Method::PUT),
        Method::DELETE => Ok(reqwest::Method::DELETE),
        Method::PATCH => Ok(reqwest::Method::PATCH),
        Method::HEAD => Ok(reqwest::Method::HEAD),
        Method::OPTIONS => Ok(reqwest::Method::OPTIONS),
        _ => Err(AppError::BadRequest("Unsupported HTTP method".to_string())),
    }
}

fn convert_headers(headers: &axum::http::HeaderMap) -> reqwest::header::HeaderMap {
    let mut reqwest_headers = reqwest::header::HeaderMap::new();
    for (name, value) in headers.iter() {
        if let Ok(reqwest_name) = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes())
            && let Ok(reqwest_value) = reqwest::header::HeaderValue::from_bytes(value.as_bytes())
        {
            reqwest_headers.insert(reqwest_name, reqwest_value);
        }
    }
    reqwest_headers
}

/// Read a reqwest response body with a size limit.
async fn read_response_with_limit(response: reqwest::Response) -> AppResult<bytes::Bytes> {
    let resp_bytes = response
        .bytes()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to read downstream response: {e}")))?;

    if resp_bytes.len() > MAX_RESPONSE_BODY_SIZE {
        return Err(AppError::Internal(
            "Upstream response too large".to_string(),
        ));
    }

    Ok(resp_bytes)
}

async fn build_filtered_response(
    downstream_response: reqwest::Response,
    location: Option<&super::proxy::AsyncLocationContext>,
    usage_context: Option<llm_usage_service::UsageAuditContext>,
    idle_timeout_secs: u64,
    metered: crate::services::billing::MeteredProxyContext,
    billing: std::sync::Arc<crate::services::billing::BillingService>,
    request_len: i64,
) -> AppResult<Response> {
    let status = StatusCode::from_u16(downstream_response.status().as_u16())
        .unwrap_or(StatusCode::BAD_GATEWAY);

    let is_sse = downstream_response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/event-stream"));

    let mut response_builder = Response::builder().status(status);

    for (name, value) in downstream_response.headers().iter() {
        let name_lower = name.as_str().to_lowercase();
        // Skip content-length for SSE -- the body is streamed, length unknown
        if is_sse && name_lower == "content-length" {
            continue;
        }
        if status.is_redirection() && name_lower == "location" {
            if let Some(value) = location
                .and_then(|context| context.header_value(status, &name_lower, value.to_str().ok()?))
            {
                response_builder = response_builder.header(name, value);
            }
            continue;
        }
        if ALLOWED_RESPONSE_HEADERS.contains(&name_lower.as_str())
            && let Ok(header_name) =
                axum::http::header::HeaderName::from_bytes(name.as_str().as_bytes())
            && let Ok(header_value) = axum::http::header::HeaderValue::from_bytes(value.as_bytes())
        {
            response_builder = response_builder.header(header_name, header_value);
        }
    }

    if is_sse {
        if let Some(context) = usage_context {
            let idle_timeout = std::time::Duration::from_secs(idle_timeout_secs);
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(32);
            let stream_metered = metered.clone();
            let stream_billing = billing.clone();
            let resale_metric = stream_metered
                .route
                .as_ref()
                .and_then(|ctx| ctx.resale.as_ref().map(|spec| spec.metric));

            let checkpoint_eligible = status.is_success()
                && crate::services::billing::usage_checkpoint::supports_path(
                    downstream_response.url().path(),
                );
            crate::turn_trace::spawn_cleanup(async move {
                let mut buffer = String::new();
                let mut stream = downstream_response.bytes_stream();
                let mut accumulator = llm_usage_service::ReportedLlmUsageAccumulator::default();
                let mut response_len: i64 = 0;
                let mut checkpoints =
                    stream_billing.stream_checkpoints(&stream_metered, checkpoint_eligible);

                loop {
                    match {
                        let shutdown = crate::services::shutdown::process();
                        tokio::select! {
                            biased;
                            () = shutdown.stopped() => break,
                            result = tokio::time::timeout(idle_timeout, stream.next()) => result,
                        }
                    } {
                        Ok(Some(Ok(bytes))) => {
                            response_len += bytes.len() as i64;
                            crate::services::proxy_http_response::observe_sse_chunk(
                                &mut buffer,
                                &mut accumulator,
                                &mut checkpoints,
                                &bytes,
                                status.is_success(),
                            )
                            .await;

                            if tx.send(Ok(bytes)).await.is_err() {
                                break;
                            }
                        }
                        Ok(Some(Err(error))) => {
                            let _ = tx.send(Err(std::io::Error::other(error))).await;
                            break;
                        }
                        Ok(None) => break,
                        Err(_) => {
                            tracing::warn!(
                                idle_timeout_secs,
                                "LLM gateway SSE stream idle timeout reached"
                            );
                            break;
                        }
                    }
                }

                let usage = accumulator.finalize();
                if let Some(usage) = usage.clone() {
                    llm_usage_service::log_reported_usage_async(context.clone(), usage);
                }
                let resale = resale_metric.and_then(|metric| {
                    resale_usage_from_optional_reported(
                        metric,
                        usage.as_ref(),
                        request_len + response_len,
                    )
                });
                settle_meter_async(
                    stream_billing,
                    stream_metered,
                    llm_platform_usage(usage.as_ref(), request_len + response_len),
                    resale,
                    context.model,
                )
                .await;
            });

            let body = Body::from_stream(ReceiverStream::new(rx));
            return response_builder
                .body(body)
                .map_err(|e| AppError::Internal(format!("Failed to build response: {e}")));
        }

        // Stream SSE responses directly without buffering
        let mut stream = downstream_response.bytes_stream();
        let stream_metered = metered.clone();
        let stream_billing = billing.clone();
        let body_stream = async_stream::stream! {
            let mut response_len: i64 = 0;
            while let Some(next) = stream.next().await {
                match next {
                    Ok(bytes) => {
                        response_len += bytes.len() as i64;
                        yield Ok::<_, reqwest::Error>(bytes);
                    }
                    Err(error) => {
                        yield Err(error);
                        break;
                    }
                }
            }
            settle_meter_async(
                stream_billing,
                stream_metered,
                llm_platform_usage(None, request_len + response_len),
                None,
                None,
            )
            .await;
        };
        let body = Body::from_stream(body_stream);
        response_builder
            .body(body)
            .map_err(|e| AppError::Internal(format!("Failed to build response: {e}")))
    } else {
        // H-3: Buffer non-streaming responses with size limit
        let response_body = read_response_with_limit(downstream_response).await?;

        let mut reported_usage = None;
        let mut model = None;
        if let Some(context) = usage_context
            && let Ok(json) = serde_json::from_slice::<serde_json::Value>(&response_body)
            && let Some(usage) = llm_usage_service::extract_reported_usage_for_path(
                &json,
                &context.path,
                status.is_success(),
            )
        {
            model = context.model.clone();
            llm_usage_service::log_reported_usage_async(context, usage.clone());
            reported_usage = Some(usage);
        }
        let response_len = response_body.len() as i64;
        let resale = metered.route.as_ref().and_then(|ctx| {
            ctx.resale.as_ref().and_then(|spec| {
                resale_usage_from_optional_reported(
                    spec.metric,
                    reported_usage.as_ref(),
                    request_len + response_len,
                )
            })
        });
        billing
            .settle(
                &metered,
                llm_platform_usage(reported_usage.as_ref(), request_len + response_len),
                resale,
                model,
            )
            .await?;

        response_builder
            .body(Body::from(response_body))
            .map_err(|e| AppError::Internal(format!("Failed to build response: {e}")))
    }
}

/// Build a non-streaming translated response (buffer, translate, return).
/// Used by `gateway_request` when `needs_translation() && !is_streaming`.
async fn build_translated_json_response(
    downstream_response: reqwest::Response,
    translator: &dyn llm_gateway_service::LlmTranslator,
    usage_context: Option<llm_usage_service::UsageAuditContext>,
    metered: crate::services::billing::MeteredProxyContext,
    billing: std::sync::Arc<crate::services::billing::BillingService>,
    request_len: i64,
) -> AppResult<Response> {
    let status = downstream_response.status();
    let resp_headers = downstream_response.headers().clone();
    let resp_bytes = read_response_with_limit(downstream_response).await?;

    if status.is_success() {
        let resp_json: serde_json::Value = serde_json::from_slice(&resp_bytes).map_err(|e| {
            AppError::Internal(format!("Failed to parse provider response as JSON: {e}"))
        })?;

        let translated = translator.translate_response(resp_json)?;
        let mut reported_usage = None;
        let mut model = None;
        if let Some(context) = usage_context
            && let Some(usage) = llm_usage_service::extract_reported_usage(&translated)
        {
            model = context.model.clone();
            llm_usage_service::log_reported_usage_async(context, usage.clone());
            reported_usage = Some(usage);
        }
        let translated_bytes = serde_json::to_vec(&translated).map_err(|e| {
            AppError::Internal(format!("Failed to serialize translated response: {e}"))
        })?;
        let response_len = translated_bytes.len() as i64;
        let resale = metered.route.as_ref().and_then(|ctx| {
            ctx.resale.as_ref().and_then(|spec| {
                resale_usage_from_optional_reported(
                    spec.metric,
                    reported_usage.as_ref(),
                    request_len + response_len,
                )
            })
        });
        billing
            .settle(
                &metered,
                llm_platform_usage(reported_usage.as_ref(), request_len + response_len),
                resale,
                model,
            )
            .await?;

        let axum_status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);

        let mut response_builder = Response::builder()
            .status(axum_status)
            .header("content-type", "application/json");

        for (name, value) in resp_headers.iter() {
            let name_lower = name.as_str().to_lowercase();
            if name_lower != "content-type"
                && name_lower != "content-length"
                && ALLOWED_RESPONSE_HEADERS.contains(&name_lower.as_str())
                && let Ok(header_name) =
                    axum::http::header::HeaderName::from_bytes(name.as_str().as_bytes())
                && let Ok(header_value) =
                    axum::http::header::HeaderValue::from_bytes(value.as_bytes())
            {
                response_builder = response_builder.header(header_name, header_value);
            }
        }

        response_builder
            .body(Body::from(translated_bytes))
            .map_err(|e| AppError::Internal(format!("Failed to build response: {e}")))
    } else {
        // M-6: Translate error responses to OpenAI error format
        let axum_status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);

        let error_message = serde_json::from_slice::<serde_json::Value>(&resp_bytes)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .map(String::from)
            })
            .unwrap_or_else(|| format!("Upstream provider error (HTTP {})", status.as_u16()));

        let error_body = serde_json::json!({
            "error": {
                "message": error_message,
                "type": "gateway_error",
                "code": status.as_u16(),
            }
        });

        let error_bytes = serde_json::to_vec(&error_body)
            .map_err(|e| AppError::Internal(format!("Failed to serialize error response: {e}")))?;
        billing
            .settle(
                &metered,
                llm_platform_usage(None, request_len + error_bytes.len() as i64),
                None,
                usage_context.and_then(|context| context.model),
            )
            .await?;

        Response::builder()
            .status(axum_status)
            .header("content-type", "application/json")
            .body(Body::from(error_bytes))
            .map_err(|e| AppError::Internal(format!("Failed to build response: {e}")))
    }
}

/// Build a streaming SSE response with on-the-fly event translation.
/// Parses provider SSE events, translates each to OpenAI chunk format, and
/// re-emits as SSE text without buffering the full response.
async fn build_translated_sse_response(
    downstream_response: reqwest::Response,
    translator: Box<dyn llm_gateway_service::LlmTranslator>,
    usage_context: Option<llm_usage_service::UsageAuditContext>,
    idle_timeout_secs: u64,
    metered: crate::services::billing::MeteredProxyContext,
    billing: std::sync::Arc<crate::services::billing::BillingService>,
    request_len: i64,
) -> AppResult<Response> {
    let status = downstream_response.status();

    // If the upstream returned an error, buffer and return as translated JSON error
    if !status.is_success() {
        return build_translated_json_response(
            downstream_response,
            translator.as_ref(),
            usage_context,
            metered,
            billing,
            request_len,
        )
        .await;
    }

    let axum_status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK);
    let idle_timeout = std::time::Duration::from_secs(idle_timeout_secs);

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(32);
    let stream_metered = metered.clone();
    let stream_billing = billing.clone();
    let resale_metric = stream_metered
        .route
        .as_ref()
        .and_then(|ctx| ctx.resale.as_ref().map(|spec| spec.metric));

    let checkpoint_eligible = downstream_response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(crate::mw::security_headers::is_sse_media_type)
        && crate::services::billing::usage_checkpoint::supports_path(
            downstream_response.url().path(),
        );
    crate::turn_trace::spawn_cleanup(async move {
        let mut buffer = String::new();
        let mut state = llm_gateway_service::StreamTranslationState::default();
        let mut stream = downstream_response.bytes_stream();
        let mut accumulator = llm_usage_service::ReportedLlmUsageAccumulator::default();
        let mut response_len: i64 = 0;
        let mut checkpoints =
            stream_billing.stream_checkpoints(&stream_metered, checkpoint_eligible);

        loop {
            match {
                let shutdown = crate::services::shutdown::process();
                tokio::select! {
                    biased;
                    () = shutdown.stopped() => break,
                    result = tokio::time::timeout(idle_timeout, stream.next()) => result,
                }
            } {
                Ok(Some(Ok(bytes))) => {
                    buffer.push_str(&String::from_utf8_lossy(&bytes));

                    while let Some(event) = parse_next_sse_event(&mut buffer) {
                        if let Ok(value) = serde_json::from_str(&event.data) {
                            checkpoints
                                .observe_value(event.event_type.as_deref(), &value)
                                .await;
                            if let Some((usage, mode)) =
                                llm_usage_service::extract_reported_usage_from_value(
                                    event.event_type.as_deref(),
                                    &value,
                                )
                            {
                                accumulator.observe(usage, mode);
                            }
                        }

                        if let Some(translated) =
                            translator.translate_stream_event(&event, &mut state)
                            && {
                                response_len += translated.len() as i64;
                                tx.send(Ok(bytes::Bytes::from(translated))).await.is_err()
                            }
                        {
                            if let Some(context) = usage_context.clone()
                                && let Some(usage) = accumulator.clone().finalize()
                            {
                                llm_usage_service::log_reported_usage_async(context, usage);
                            }
                            let usage = accumulator.clone().finalize();
                            let resale = resale_metric.and_then(|metric| {
                                resale_usage_from_optional_reported(
                                    metric,
                                    usage.as_ref(),
                                    request_len + response_len,
                                )
                            });
                            settle_meter_async(
                                stream_billing,
                                stream_metered,
                                llm_platform_usage(usage.as_ref(), request_len + response_len),
                                resale,
                                usage_context.and_then(|context| context.model),
                            )
                            .await;
                            return; // client disconnected
                        }
                    }
                }
                Ok(Some(Err(e))) => {
                    if let Some(context) = usage_context.clone()
                        && let Some(usage) = accumulator.clone().finalize()
                    {
                        llm_usage_service::log_reported_usage_async(context, usage);
                    }
                    let _ = tx.send(Err(std::io::Error::other(e))).await;
                    return;
                }
                Ok(None) => break,
                Err(_) => {
                    tracing::warn!(
                        idle_timeout_secs,
                        "LLM gateway translated SSE stream idle timeout reached"
                    );
                    break;
                }
            }
        }

        if let Some(context) = usage_context
            && let Some(usage) = accumulator.clone().finalize()
        {
            llm_usage_service::log_reported_usage_async(context, usage);
        }
        let usage = accumulator.finalize();
        let resale = resale_metric.and_then(|metric| {
            resale_usage_from_optional_reported(metric, usage.as_ref(), request_len + response_len)
        });
        settle_meter_async(
            stream_billing,
            stream_metered,
            llm_platform_usage(usage.as_ref(), request_len + response_len),
            resale,
            None,
        )
        .await;
    });

    let body = Body::from_stream(ReceiverStream::new(rx));

    Response::builder()
        .status(axum_status)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .body(body)
        .map_err(|e| AppError::Internal(format!("Failed to build SSE response: {e}")))
}

/// Convenience wrapper around the shared SSE parser.
fn parse_next_sse_event(buffer: &mut String) -> Option<sse_parser::SseEvent> {
    sse_parser::parse_next_event(buffer)
}

/// Check approval for LLM proxy request.
///
/// `service_owner_user_id` is the user_id that owns the resolved
/// `UserService` (the actor for personal credentials, an org for
/// org-shared credentials). When `None`, the caller couldn't determine
/// the owner -- the function falls back to the actor's policy only.
pub(super) async fn preflight_llm_deny_before_resolution(
    state: &AppState,
    auth_user: &AuthUser,
    service_id: &str,
    path: &str,
    method_str: &str,
    body: Option<&[u8]>,
) -> AppResult<()> {
    let approval_owner_user_id = auth_user.effective_approval_owner_user_id();
    let hint = proxy_service::find_approval_resolution_hint(
        &state.db,
        &approval_owner_user_id,
        None,
        Some(service_id),
    )
    .await?
    .unwrap_or_else(|| proxy_service::ApprovalResolutionHint {
        service_id: service_id.to_string(),
        service_owner_id: approval_owner_user_id.clone(),
        is_auto_connected: false,
    });

    // Operation scopes are checked after credential resolution, which runs
    // before approvals, billing and dispatch. Checking here would use the
    // catalog-only identity and intersect sibling connections' scopes.
    let operation = operation_descriptor::build_llm_descriptor(method_str, path, body);
    // Every admitted effect below passes the full approval evaluator. This
    // preflight may reject Deny, but must let an explicit Ask reach that gate.
    let policy = approval_service::resolve_org_aware_approval(
        &state.db,
        &approval_owner_user_id,
        &hint.service_owner_id,
        &hint.service_id,
        &operation,
        hint.is_auto_connected,
        auth_user.api_key_id.as_deref(),
    )
    .await?;

    if policy.effect == crate::models::service_approval_config::ApprovalEffect::Deny {
        crate::services::assistant_model_observer::denied_before_resolution(
            state,
            auth_user,
            &hint.service_id,
            &hint.service_owner_id,
            None,
            method_str,
            path,
        )
        .await?;
        return Err(AppError::Forbidden(
            "Operation denied by approval policy".to_string(),
        ));
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn check_llm_approval(
    state: &AppState,
    auth_user: &AuthUser,
    service_id: &str,
    service: &crate::models::downstream_service::DownstreamService,
    path: &str,
    method_str: &str,
    body: Option<&[u8]>,
    service_owner_user_id: Option<&str>,
    is_auto_connected: bool,
    operation_guest: bool,
    connection_id: Option<&str>,
    method_override: bool,
) -> AppResult<Option<crate::services::assistant_acknowledgement_service::AutoAllowed>> {
    let mut operation = operation_descriptor::build_llm_descriptor(method_str, path, body);
    operation_descriptor::apply_inference_contract(
        &mut operation,
        service,
        body,
        method_override,
        auth_user
            .assistant_chat
            .as_deref()
            .is_some_and(|chat| chat.guest && chat.turn_live),
    );
    check_llm_approval_descriptor(
        state,
        auth_user,
        service_id,
        &service.name,
        &service.slug,
        operation,
        service_owner_user_id,
        is_auto_connected,
        operation_guest,
        connection_id,
    )
    .await
}

/// Shared policy/card path; the caller supplies its verified operation descriptor.
#[allow(clippy::too_many_arguments)]
pub(super) async fn check_llm_approval_descriptor(
    state: &AppState,
    auth_user: &AuthUser,
    service_id: &str,
    service_name: &str,
    service_slug: &str,
    operation: operation_descriptor::OperationDescriptor,
    service_owner_user_id: Option<&str>,
    is_auto_connected: bool,
    operation_guest: bool,
    connection_id: Option<&str>,
) -> AppResult<Option<crate::services::assistant_acknowledgement_service::AutoAllowed>> {
    let approval_owner_user_id = auth_user.effective_approval_owner_user_id();
    let owner_for_resolution = service_owner_user_id.unwrap_or(&approval_owner_user_id);
    let (approval_outcome, automatic) = crate::services::execution_permission_dispatch::approval(
        auth_user.execution_permission.as_ref(),
        &state.db,
        &approval_owner_user_id,
        owner_for_resolution,
        service_id,
        connection_id,
        &operation,
        auth_user.approval_requester_type(),
        &auth_user.approval_requester_id(),
        auth_user.auth_method == crate::mw::auth::AuthMethod::Session,
        is_auto_connected,
        auth_user.assistant_chat.as_deref(),
        auth_user.api_key_id.as_deref(),
    )
    .await?;

    let approval_outcome = crate::services::execution_permission_dispatch::approval_for_catalog(
        auth_user.execution_permission.as_ref(),
        owner_for_resolution,
        service_id,
        approval_outcome,
    );
    if let Err(error) = crate::services::agent_operation_scope_service::check_guest_approval(
        operation_guest,
        &approval_outcome,
    ) {
        if !matches!(approval_outcome, approval_service::ApprovalOutcome::Denied) {
            Box::pin(crate::services::guest_approval_refusal_service::record(
                &state.db,
                auth_user.assistant_chat.as_deref(),
                connection_id,
                service_id,
                service_name,
                &operation,
                &approval_outcome,
            ))
            .await;
        }
        return Err(error);
    }
    let pending = match approval_outcome {
        approval_service::ApprovalOutcome::Allowed { .. } => return Ok(automatic),
        approval_service::ApprovalOutcome::Denied => {
            return Err(AppError::Forbidden(
                "Operation denied by approval policy".to_string(),
            ));
        }
        approval_service::ApprovalOutcome::NeedsApproval(pending) => pending,
    };

    crate::services::assistant_model_observer::before_approval_request(None).await?;
    let notify_user_ids = approval_service::approval_notification_recipients(
        &state.db,
        &approval_owner_user_id,
        &pending,
    )
    .await?;
    let timeout_recipient = notify_user_ids.first().cloned().ok_or_else(|| {
        AppError::Internal("approval recipient list unexpectedly empty".to_string())
    })?;
    let channel =
        notification_service::get_or_create_channel(&state.db, &timeout_recipient).await?;

    let timeout_secs = channel.approval_timeout_secs;
    let mut request_operation = approval_service::ApprovalRequestOperation::from_descriptor(
        &operation,
        pending.resolution.grant_scope.clone(),
    );
    request_operation.fresh_decision = pending.resolution.fresh_decision;
    request_operation.caller_api_key_id = auth_user.api_key_id.clone();
    request_operation.org_policy = pending.resolution.policy_stamp();
    request_operation.assistant_group = crate::services::org_group_service::approval_binding(
        &state.db,
        auth_user.assistant_group_id.as_deref(),
        &auth_user.user_id.to_string(),
        auth_user.api_key_id.as_deref(),
    )
    .await?;
    request_operation.apply_connected_budget(timeout_secs);
    let approval_request = approval_service::create_approval_request(
        &state.db,
        &state.config,
        &state.http_client,
        state.fcm_auth.as_deref(),
        state.apns_auth.as_deref(),
        &pending.primary_owner_user_id,
        service_id,
        service_name,
        service_slug,
        &pending.requester_type,
        &pending.requester_id,
        None,
        request_operation,
        pending.resolution.mode.clone(),
        timeout_secs,
        notify_user_ids,
        pending.resolution.from_org_policy,
    )
    .await?;

    // Block until the user approves/rejects or timeout expires
    let req_id = approval_request.id.clone();
    approval_service::wait_for_decision(&state.db, &approval_request.id, timeout_secs)
        .await
        .map_err(|error| {
            approval_service::map_wait_for_decision_error(
                error,
                &req_id,
                &state.config.frontend_url,
            )
        })?;
    approval_service::recheck_after_decision(
        &state.db,
        &approval_owner_user_id,
        owner_for_resolution,
        service_id,
        &operation,
        is_auto_connected,
        auth_user.api_key_id.as_deref(),
        &approval_request.approval_mode,
    )
    .await?;
    if let Some(chat) = auth_user.assistant_chat.as_deref() {
        crate::services::assistant_invocation_service::revalidate_after_approval(&state.db, chat)
            .await?;
    }
    Ok(None)
}

#[cfg(test)]
fn should_bypass_approval_flow(
    requires_approval: bool,
    auth_method: &crate::mw::auth::AuthMethod,
) -> bool {
    !requires_approval || *auth_method == crate::mw::auth::AuthMethod::Session
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn enforce_agent_llm_operations(
    db: &mongodb::Database,
    auth: &AuthUser,
    user_service: Option<&str>,
    catalog: &str,
    method: &str,
    path: &str,
    headers: &axum::http::HeaderMap,
    query: Option<&str>,
    body: &[u8],
) -> AppResult<LlmOperationScope> {
    use crate::services::agent_operation_scope_service as operations;
    Box::pin(crate::services::org_agent_service::authorize_execution(
        db,
        auth,
        user_service,
    ))
    .await?;
    let (id, catalog_id) = operations::execution_identity(auth, user_service, catalog);
    let scoped = operations::is_scoped(&auth.assistant_operation_scopes, id, catalog_id);
    let method_override =
        crate::services::mcp_service::http_carries_method_override(method, headers, query, body);
    if !scoped {
        // Guest and webhook limits are turn authority and apply to unscoped
        // services too; ordinary keys return without database reads.
        if method_override
            && auth
                .assistant_chat
                .as_deref()
                .is_some_and(|chat| chat.guest || chat.confirmation_policy.is_some())
        {
            return Err(AppError::ApiKeyScopeForbidden(
                "Guest and webhook calls forbid method overrides".into(),
            ));
        }
        let canonical =
            crate::services::proxy_authorization::CanonicalPath::from_mcp_built(path).ok();
        let guest = Box::pin(operations::check_non_mcp_context(
            db,
            auth,
            false,
            id,
            catalog_id,
            method,
            canonical.as_ref(),
            operations::GuestHttpContext {
                query,
                websocket: headers.contains_key(axum::http::header::UPGRADE),
                ..Default::default()
            },
        ))
        .await?;
        return Ok(LlmOperationScope {
            guest,
            ..Default::default()
        });
    }
    let canonical = crate::services::proxy_authorization::CanonicalPath::from_mcp_built(path)?;
    let forwarding = operations::authorize(
        &auth.assistant_operation_scopes,
        id,
        catalog_id,
        None,
        method,
        &canonical,
        method_override,
        headers.contains_key(axum::http::header::UPGRADE),
    )?;
    let guest = Box::pin(operations::check_non_mcp_context(
        db,
        auth,
        true,
        id,
        catalog_id,
        method,
        Some(&canonical),
        operations::GuestHttpContext {
            query,
            websocket: headers.contains_key(axum::http::header::UPGRADE),
            ..Default::default()
        },
    ))
    .await?;
    Ok(LlmOperationScope {
        forwarding,
        guest,
        identity: Some((id.to_owned(), catalog_id.map(str::to_owned))),
    })
}

/// The operation scope that applied to an LLM call, kept until dispatch: input
/// limits check the bytes actually sent (after translation and stream-usage
/// normalization), and a scoped call never follows a redirect.
#[derive(Default)]
pub(super) struct LlmOperationScope {
    forwarding: Option<String>,
    guest: bool,
    identity: Option<(String, Option<String>)>,
}

impl LlmOperationScope {
    pub(super) fn check_outbound(
        &self,
        auth: &AuthUser,
        method: &str,
        path: &str,
        query: Option<&str>,
        body: &[u8],
        headers: &axum::http::HeaderMap,
    ) -> AppResult<()> {
        let Some((id, catalog)) = &self.identity else {
            return Ok(());
        };
        crate::services::agent_operation_scope_service::check_inputs(
            &auth.assistant_operation_scopes,
            id,
            catalog.as_deref(),
            None,
            method,
            &crate::services::proxy_authorization::CanonicalPath::from_mcp_built(path)?,
            query,
            body,
            headers
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
        )
    }

    fn redirects(&self) -> proxy_service::Redirects {
        if self.guest || self.identity.is_some() {
            proxy_service::Redirects::Return
        } else {
            proxy_service::Redirects::SameOrigin
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        force_stream_usage_bytes_for_provider, gateway_request, llm_platform_usage,
        resale_usage_from_optional_reported, should_bypass_approval_flow,
    };
    use crate::errors::AppError;
    use crate::models::service_billing::BillingMetric;
    use crate::mw::auth::AuthMethod;
    use crate::services::billing::{BillingIngress, route_inventory::BillingRoutePolicy};
    use crate::services::llm_usage_service::ReportedLlmUsage;
    use axum::{
        body::Body,
        extract::{Path, State},
        http::Request,
    };

    #[tokio::test]
    async fn new_user_stateless_llm_generation_does_not_wait_or_create_approval_settings() {
        use crate::models::downstream_service::{
            InferenceWireProtocol, ServiceInference, test_helpers::dummy_service,
        };
        use mongodb::bson::doc;
        let db = crate::test_utils::connect_test_database("llm_default_read_generation")
            .await
            .expect("real Mongo required");
        let state = crate::test_utils::test_app_state(db.clone());
        let owner = uuid::Uuid::new_v4().to_string();
        let mut auth = crate::test_utils::test_auth_user(&owner);
        auth.auth_method = AuthMethod::ApiKey;
        auth.api_key_id = Some("new-user-llm-agent".into());
        let mut service = dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.inference = Some(ServiceInference {
            wire_protocol: InferenceWireProtocol::OpenaiCompletions,
            accepts_own_keys: true,
            model_list: true,
            realtime: false,
            voice: None,
        });
        let payload = br#"{"model":"test-model","messages":[{"role":"user","content":"hello"}]}"#;
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            super::check_llm_approval(
                &state,
                &auth,
                &service.id,
                &service,
                "chat/completions",
                "POST",
                Some(payload),
                None,
                false,
                false,
                None,
                false,
            ),
        )
        .await
        .expect("stateless inference must not wait for approval")
        .unwrap();
        for collection in ["approval_requests", "notification_channels"] {
            assert_eq!(
                db.collection::<mongodb::bson::Document>(collection)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
        }

        // The ordinary read above is safe. Under Writes only, a caller-supplied
        // method override must require write approval before any provider work.
        crate::test_utils::set_test_writes_only_approval(&db, &owner).await;
        db.collection::<crate::models::user::User>("users")
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        db.collection::<crate::models::downstream_service::DownstreamService>(
            "downstream_services",
        )
        .insert_one(&service)
        .await
        .unwrap();
        let method_override = crate::services::mcp_service::http_carries_method_override(
            "GET",
            &axum::http::HeaderMap::new(),
            Some("_method=DELETE"),
            &[],
        );
        assert!(method_override);
        let request = super::check_llm_approval(
            &state,
            &auth,
            &service.id,
            &service,
            "models",
            "GET",
            None,
            None,
            false,
            false,
            None,
            method_override,
        );
        tokio::pin!(request);
        let pending = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                result = &mut request => panic!(
                    "method override completed before write approval (error: {})",
                    result.is_err()
                ),
                pending = async {
                    loop {
                        if let Some(row) = db
                            .collection::<crate::models::approval_request::ApprovalRequest>("approval_requests")
                            .find_one(doc! {"service_id": &service.id, "status": "pending"})
                            .await
                            .unwrap()
                        {
                            break row;
                        }
                        tokio::task::yield_now().await;
                    }
                } => pending,
            }
        })
        .await
        .expect("method override must persist a pending approval");
        assert_eq!(pending.user_id, owner);
        assert_eq!(pending.verb.as_deref(), Some("write"));
        let axum::Json(decision) = crate::handlers::approvals::decide_request(
            State(state.clone()),
            crate::test_utils::test_auth_user(&owner),
            Path(pending.id),
            Default::default(),
            axum::http::HeaderMap::new(),
            axum::Json(crate::handlers::approvals::DecideRequest {
                approved: false,
                duration_sec: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(decision.status, "rejected");
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), request)
            .await
            .unwrap();
        assert!(matches!(result, Err(AppError::ApprovalFailed { .. })));
        let channel = db
            .collection::<mongodb::bson::Document>("notification_channels")
            .find_one(doc! {"user_id": &owner})
            .await
            .unwrap()
            .unwrap();
        assert!(!channel.contains_key("approval_required"));
    }

    #[tokio::test]
    async fn ordinary_gateway_status_and_first_service_follow_catalog_order() {
        use crate::models::{
            downstream_service::{self, test_helpers::dummy_service},
            provider_config, user_service,
        };
        use crate::test_utils::{
            connect_test_database_with_command_handler, test_app_state, test_auth_user,
            test_user_service,
        };
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{Arc, Mutex};

        let reads = Arc::new(Mutex::new(Vec::new()));
        let observer = reads.clone();
        let db = connect_test_database_with_command_handler(
            "llm_routes",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event
                    && event.command_name == "find"
                {
                    observer.lock().unwrap().push(event.command);
                }
            }),
        )
        .await
        .unwrap();
        let actor = "00000000-0000-4000-8000-000000000001";
        use crate::models::user::{self, UserType};
        db.collection::<user::User>(user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(actor, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let base = state.config.base_url.trim_end_matches('/').to_owned();
        let app = axum::Router::new().route(
            "/api/v1/llm/status",
            axum::routing::get(move || {
                super::llm_status(axum::extract::State(state), test_auth_user(actor))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/api/v1/llm/status",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let now = bson::DateTime::now();
        db.collection::<bson::Document>(provider_config::COLLECTION_NAME)
            .insert_one(bson::doc! {
                "_id":"p","name":"OpenAI","slug":"openai","provider_type":"api_key",
                "is_active":true,"created_by":"test","created_at":now,"updated_at":now,
            })
            .await
            .unwrap();
        let catalog = db.collection::<downstream_service::DownstreamService>(
            downstream_service::COLLECTION_NAME,
        );
        let connections = db.collection::<user_service::UserService>(user_service::COLLECTION_NAME);
        for order in [["a", "b"], ["b", "a"]] {
            catalog.delete_many(bson::doc! {}).await.unwrap();
            for id in order {
                let mut service = dummy_service();
                service.id = id.into();
                service.is_active = true;
                service.slug = format!("llm-{id}");
                service.provider_config_id = Some("p".into());
                catalog.insert_one(service).await.unwrap();
            }
            for connected in ["", "a", "b", "ab"] {
                connections.delete_many(bson::doc! {}).await.unwrap();
                for id in order.into_iter().filter(|id| connected.contains(*id)) {
                    connections
                        .insert_one(test_user_service(id, actor, id, id, Some(id), None))
                        .await
                        .unwrap();
                }
                reads.lock().unwrap().clear();
                let response = client.get(&url).send().await.unwrap();
                assert_eq!(response.status(), 200);
                let body: serde_json::Value = response.json().await.unwrap();
                assert_eq!(body["gateway_url"], format!("{base}/api/v1/llm/gateway/v1"));
                assert_eq!(
                    body["supported_models"],
                    serde_json::json!([
                        "gpt-*",
                        "o1-*",
                        "o3-*",
                        "o4-*",
                        "chatgpt-*",
                        "claude-*",
                        "gemini-*",
                        "mistral-*",
                        "codestral-*",
                        "pixtral-*",
                        "ministral-*",
                        "open-mistral-*",
                        "devstral-*",
                        "magistral-*",
                        "command-*",
                        "embed-*",
                        "rerank-*",
                        "deepseek-*",
                        "grok-*"
                    ])
                );
                assert_eq!(body["providers"].as_array().unwrap().len(), 2);
                for (row, id) in body["providers"].as_array().unwrap().iter().zip(order) {
                    assert_eq!(
                        row["status"],
                        if connected.contains(id) {
                            "ready"
                        } else {
                            "not_connected"
                        }
                    );
                    assert_eq!(row["proxy_url"], format!("{base}/api/v1/llm/openai/v1"));
                }
                let count = |name: &str| {
                    reads
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|cmd| cmd.get_str("find") == Ok(name))
                        .count()
                };
                assert_eq!(count(provider_config::COLLECTION_NAME), 1);
                assert_eq!(count(user_service::COLLECTION_NAME), 2);
                reads.lock().unwrap().clear();
                let route = super::resolve_provider_slug_with_fallback(&db, actor, "openai").await;
                assert_eq!(count(provider_config::COLLECTION_NAME), 1);
                assert_eq!(count(downstream_service::COLLECTION_NAME), 1);
                assert_eq!(count(user_service::COLLECTION_NAME), 1);
                if connected.contains(order[0]) {
                    let (slug, selected) = route.unwrap();
                    assert_eq!(slug, "openai");
                    assert_eq!(selected.unwrap().id, order[0]);
                } else {
                    assert!(
                        matches!(route, Err(crate::errors::AppError::BadRequest(message))
                        if message == "Provider 'openai' not connected. Connect at /providers.")
                    );
                }
            }
        }
        server.abort();
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn gateway_provider_selection_batches_grants_and_reuses_primary_and_fallback_providers() {
        use crate::models::{
            downstream_service::{
                self, PlatformKeyAudience, PlatformKeyConfig, test_helpers::dummy_service,
            },
            org_membership::{self, OrgRole},
            provider_config::{self, ProviderConfig},
            user::{self, UserType},
            user_provider_token,
        };
        use crate::test_utils::{
            connect_transaction_test_database_with_command_handler, test_membership, test_user,
        };
        use mongodb::bson::{self, doc};
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{Arc, Mutex};

        // system.profile is a capped, best-effort server log: a completed find
        // need not leave a profile row. Observe this dedicated client's
        // synchronous command events to measure the request's batching directly.
        let commands = Arc::new(Mutex::new(Vec::new()));
        let observed = commands.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && event.command_name == "find"
                && let Ok(collection) = event.command.get_str("find")
            {
                observed
                    .lock()
                    .unwrap()
                    .push((event.db, collection.to_owned()));
            }
        });
        let db = connect_transaction_test_database_with_command_handler(
            "gateway_selection_batch",
            handler,
        )
        .await;
        let actor = uuid::Uuid::new_v4().to_string();
        let org = uuid::Uuid::new_v4().to_string();
        db.collection::<user::User>(user::COLLECTION_NAME)
            .insert_many([
                test_user(&actor, UserType::Person),
                test_user(&org, UserType::Org),
            ])
            .await
            .unwrap();
        db.collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
            .insert_one(test_membership(&org, &actor, OrgRole::Member, None))
            .await
            .unwrap();
        let mut providers = vec![];
        for slug in ["openai", "openai-codex"] {
            let now = bson::DateTime::now();
            let provider: ProviderConfig = bson::from_document(doc! {
                "_id": uuid::Uuid::new_v4().to_string(), "slug": slug, "name": slug,
                "provider_type": "api_key", "is_active": true, "created_by": "test",
                "created_at": now, "updated_at": now,
            })
            .unwrap();
            db.collection::<ProviderConfig>(provider_config::COLLECTION_NAME)
                .insert_one(&provider)
                .await
                .unwrap();
            providers.push(provider);
        }
        let mut catalog = dummy_service();
        catalog.slug = "llm-openai".into();
        catalog.is_active = true;
        catalog.provider_config_id = Some(providers[0].id.clone());
        catalog.platform_key = Some(PlatformKeyConfig {
            purpose: Default::default(),
            enabled: true,
            audience: PlatformKeyAudience::Restricted,
            allowed_owner_ids: vec![org.clone()],
        });
        catalog.credential_encrypted = vec![1];
        db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
            .insert_one(&catalog)
            .await
            .unwrap();
        let now = bson::DateTime::now();
        db.collection::<bson::Document>(user_provider_token::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": uuid::Uuid::new_v4().to_string(), "user_id": &actor,
                "provider_config_id": &providers[1].id, "token_type": "oauth2", "status": "active",
                "created_at": now, "updated_at": now,
            })
            .await
            .unwrap();
        for (expected, token_reads) in [("openai", 0), ("openai-codex", 1), ("openai", 1)] {
            commands.lock().unwrap().clear();
            let selected = super::resolve_provider_slug_with_fallback(&db, &actor, "openai").await;
            let (slug, selected) = selected.unwrap();
            assert_eq!(slug, expected);
            assert_eq!(
                selected.as_ref().map(|row| &row.id),
                (expected == "openai").then_some(&catalog.id)
            );
            assert_eq!(
                commands
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(database, found)| database == db.name()
                        && found == user_provider_token::COLLECTION_NAME)
                    .count(),
                token_reads
            );
            if expected == "openai-codex" {
                db.collection::<bson::Document>(user_provider_token::COLLECTION_NAME)
                    .insert_one(doc! {
                        "_id": uuid::Uuid::new_v4().to_string(), "user_id": &actor,
                        "provider_config_id": &providers[0].id, "token_type": "oauth2", "status": "expired",
                        "created_at": now, "updated_at": now,
                    }).await.unwrap();
            }
            for collection in [
                org_membership::COLLECTION_NAME,
                provider_config::COLLECTION_NAME,
                downstream_service::COLLECTION_NAME,
            ] {
                assert_eq!(
                    commands
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(database, found)| database == db.name() && found == collection)
                        .count(),
                    1,
                    "one {collection} find per request, including fallback selection"
                );
            }
            db.collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
                .update_many(
                    doc! {},
                    doc! {"$set": {"revoked_at": bson::DateTime::now()}},
                )
                .await
                .unwrap();
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn gateway_uses_configured_llm_body_limit() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.llm_max_body_size = 4;
        let mut request = Request::new(Body::from("12345"));
        request
            .extensions_mut()
            .insert(BillingRoutePolicy::Metered(BillingIngress::LlmGateway));

        let result = gateway_request(
            State(state),
            crate::test_utils::test_auth_user("a026fd00-bd86-4284-9832-9e5e65fc8f50"),
            Path("chat/completions".to_string()),
            request,
        )
        .await;

        assert!(matches!(
            result,
            Err(AppError::RequestBodyTooLarge { max_bytes: 4, .. })
        ));
    }

    #[test]
    fn shared_oauth_app_is_classified_for_platform_charging() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.requires_user_credential = true;
        let target = crate::services::proxy_service::ProxyTarget {
            apex_binding: None,
            catalog_is_public: false,
            catalog_slug: Some(service.slug.clone()),
            execution_request: None,
            execution_permission: None,
            credential_deferred: false,
            workspace_destinations_pending: false,
            target_id: None,
            base_url: service.base_url.clone(),
            auth_method: "bearer".into(),
            auth_key_name: "Authorization".into(),
            credential: "test-token".to_owned().into(),
            service,
            catalog_default_headers: Default::default(),
            user_service_default_headers: Vec::new(),
            ws_frame_injections: Vec::new(),
            connection_id: None,
        };
        for (source, expected) in [
            (
                Some("platform"),
                crate::models::usage_meter::CredentialClass::NyxidPlatformOauthApp,
            ),
            (
                Some("byo"),
                crate::models::usage_meter::CredentialClass::UserOwned,
            ),
            (None, crate::models::usage_meter::CredentialClass::UserOwned),
        ] {
            assert_eq!(
                super::llm_credential_class(true, false, source, &target),
                expected
            );
            assert_eq!(
                super::llm_credential_class(true, true, source, &target),
                crate::models::usage_meter::CredentialClass::NyxidManagedMaster
            );
        }
    }

    #[test]
    fn bypasses_when_approval_is_disabled() {
        assert!(should_bypass_approval_flow(false, &AuthMethod::Session));
        assert!(should_bypass_approval_flow(false, &AuthMethod::ApiKey));
    }

    #[test]
    fn bypasses_for_session_when_approval_is_required() {
        assert!(should_bypass_approval_flow(true, &AuthMethod::Session));
    }

    #[test]
    fn relay_does_not_bypass_when_approval_is_required() {
        assert!(!should_bypass_approval_flow(true, &AuthMethod::Relay));
    }

    #[test]
    fn does_not_bypass_for_programmatic_auth_when_required() {
        assert!(!should_bypass_approval_flow(true, &AuthMethod::ApiKey));
        assert!(!should_bypass_approval_flow(true, &AuthMethod::AccessToken));
        assert!(!should_bypass_approval_flow(true, &AuthMethod::Delegated));
        assert!(!should_bypass_approval_flow(
            true,
            &AuthMethod::ServiceAccount
        ));
    }

    #[test]
    fn llm_platform_usage_uses_reported_tokens() {
        let usage = ReportedLlmUsage {
            prompt_tokens: 8,
            completion_tokens: 12,
            total_tokens: 20,
            cached_tokens: 3,
            cache_creation_tokens: 0,
            reported_cost: None,
            ..Default::default()
        };

        let platform = llm_platform_usage(Some(&usage), 10_000);

        assert_eq!(platform.requests, 1);
        assert_eq!(platform.bytes, 10_000);
        assert_eq!(platform.tokens, 20);
    }

    #[test]
    fn llm_platform_usage_estimates_when_usage_is_omitted() {
        let platform = llm_platform_usage(None, 17);

        assert_eq!(platform.requests, 1);
        assert_eq!(platform.bytes, 17);
        assert_eq!(platform.tokens, 5);
    }

    #[test]
    fn token_resale_usage_estimates_when_usage_is_omitted() {
        let resale = resale_usage_from_optional_reported(BillingMetric::Tokens, None, 9)
            .expect("token resale usage");

        assert_eq!(resale.metric, BillingMetric::Tokens);
        assert_eq!(resale.quantity, 3);
    }

    #[test]
    fn differential_replay_stream_usage() {
        let body = bytes::Bytes::from_static(br#"{"model":"gpt-4o-mini","stream":true}"#);
        let record = || {
            let rewritten =
                force_stream_usage_bytes_for_provider("openai", "chat/completions", body.clone());
            let output: serde_json::Value = serde_json::from_slice(&rewritten).unwrap();
            assert_eq!(output["stream_options"]["include_usage"], true);
            serde_json::json!({
                "input": {"provider":"openai","path":"chat/completions","body":body.as_ref()},
                "prepared_body": rewritten.as_ref()
            })
        };
        crate::differential_replay::compare("stream", record(), record());
    }

    #[test]
    fn force_stream_usage_bytes_only_for_supported_provider() {
        let body = bytes::Bytes::from_static(br#"{"model":"gpt-4o-mini","stream":true}"#);
        let forced =
            force_stream_usage_bytes_for_provider("openai", "chat/completions", body.clone());
        let forced_json: serde_json::Value = serde_json::from_slice(&forced).unwrap();

        assert_eq!(forced_json["stream_options"]["include_usage"], true);

        let unchanged =
            force_stream_usage_bytes_for_provider("anthropic", "chat/completions", body);
        let unchanged_json: serde_json::Value = serde_json::from_slice(&unchanged).unwrap();
        assert!(unchanged_json.get("stream_options").is_none());
    }

    // -----------------------------------------------------------------------
    // convert_method tests
    // -----------------------------------------------------------------------

    use super::ALLOWED_RESPONSE_HEADERS;
    use super::MAX_RESPONSE_BODY_SIZE;
    use super::{convert_headers, convert_method, extract_bearer_token, parse_next_sse_event};
    use crate::services::delegation_service::DelegatedCredential;
    use axum::http::Method;

    #[test]
    fn convert_method_get() {
        let result = convert_method(&Method::GET).unwrap();
        assert_eq!(result, reqwest::Method::GET);
    }

    #[test]
    fn convert_method_post() {
        let result = convert_method(&Method::POST).unwrap();
        assert_eq!(result, reqwest::Method::POST);
    }

    #[test]
    fn convert_method_put() {
        let result = convert_method(&Method::PUT).unwrap();
        assert_eq!(result, reqwest::Method::PUT);
    }

    #[test]
    fn convert_method_delete() {
        let result = convert_method(&Method::DELETE).unwrap();
        assert_eq!(result, reqwest::Method::DELETE);
    }

    #[test]
    fn convert_method_patch() {
        let result = convert_method(&Method::PATCH).unwrap();
        assert_eq!(result, reqwest::Method::PATCH);
    }

    #[test]
    fn convert_method_head() {
        let result = convert_method(&Method::HEAD).unwrap();
        assert_eq!(result, reqwest::Method::HEAD);
    }

    #[test]
    fn convert_method_options() {
        let result = convert_method(&Method::OPTIONS).unwrap();
        assert_eq!(result, reqwest::Method::OPTIONS);
    }

    #[test]
    fn convert_method_trace_is_unsupported() {
        let result = convert_method(&Method::TRACE);
        assert!(result.is_err());
    }

    #[test]
    fn convert_method_connect_is_unsupported() {
        let result = convert_method(&Method::CONNECT);
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // convert_headers tests
    // -----------------------------------------------------------------------

    #[test]
    fn convert_headers_copies_standard_headers() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert("authorization", "Bearer tok123".parse().unwrap());

        let converted = convert_headers(&headers);
        assert_eq!(
            converted.get("content-type").map(|v| v.to_str().unwrap()),
            Some("application/json")
        );
        assert_eq!(
            converted.get("authorization").map(|v| v.to_str().unwrap()),
            Some("Bearer tok123")
        );
    }

    #[test]
    fn convert_headers_handles_empty_map() {
        let headers = axum::http::HeaderMap::new();
        let converted = convert_headers(&headers);
        assert!(converted.is_empty());
    }

    #[test]
    fn convert_headers_preserves_multiple_headers() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-custom", "value1".parse().unwrap());
        headers.insert("x-another", "value2".parse().unwrap());
        headers.insert("accept", "text/plain".parse().unwrap());

        let converted = convert_headers(&headers);
        assert_eq!(converted.len(), 3);
    }

    // -----------------------------------------------------------------------
    // extract_bearer_token tests
    // -----------------------------------------------------------------------

    #[test]
    fn extract_bearer_token_finds_bearer_credential() {
        let creds = vec![
            DelegatedCredential {
                provider_slug: "openai".into(),
                injection_method: "header".into(),
                injection_key: "X-Custom".into(),
                credential: "custom-val".to_owned().into(),
            },
            DelegatedCredential {
                provider_slug: "openai".into(),
                injection_method: "bearer".into(),
                injection_key: "Authorization".into(),
                credential: "sk-test-12345".to_owned().into(),
            },
        ];

        let token = extract_bearer_token(&creds).unwrap();
        assert_eq!(token.as_str(), "sk-test-12345");
    }

    #[test]
    fn extract_bearer_token_returns_first_bearer() {
        let creds = vec![
            DelegatedCredential {
                provider_slug: "openai".into(),
                injection_method: "bearer".into(),
                injection_key: "Authorization".into(),
                credential: "first-token".to_owned().into(),
            },
            DelegatedCredential {
                provider_slug: "openai".into(),
                injection_method: "bearer".into(),
                injection_key: "Authorization".into(),
                credential: "second-token".to_owned().into(),
            },
        ];

        let token = extract_bearer_token(&creds).unwrap();
        assert_eq!(token.as_str(), "first-token");
    }

    #[test]
    fn extract_bearer_token_fails_when_no_bearer() {
        let creds = vec![DelegatedCredential {
            provider_slug: "openai".into(),
            injection_method: "header".into(),
            injection_key: "X-Key".into(),
            credential: "not-a-bearer".to_owned().into(),
        }];

        let result = extract_bearer_token(&creds);
        assert!(result.is_err());
    }

    #[test]
    fn extract_bearer_token_fails_on_empty_slice() {
        let result = extract_bearer_token(&[]);
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // parse_next_sse_event tests
    // -----------------------------------------------------------------------

    #[test]
    fn parse_next_sse_event_extracts_data_event() {
        let mut buffer = "data: {\"id\":\"1\"}\n\n".to_string();
        let event = parse_next_sse_event(&mut buffer).expect("should parse one event");
        assert_eq!(event.data, "{\"id\":\"1\"}");
        assert!(buffer.is_empty());
    }

    #[test]
    fn parse_next_sse_event_extracts_typed_event() {
        let mut buffer = "event: message\ndata: hello\n\n".to_string();
        let event = parse_next_sse_event(&mut buffer).expect("should parse one event");
        assert_eq!(event.event_type.as_deref(), Some("message"));
        assert_eq!(event.data, "hello");
    }

    #[test]
    fn parse_next_sse_event_returns_none_for_incomplete() {
        let mut buffer = "data: partial".to_string();
        assert!(parse_next_sse_event(&mut buffer).is_none());
        // Buffer should remain intact
        assert_eq!(buffer, "data: partial");
    }

    #[test]
    fn parse_next_sse_event_returns_none_for_empty() {
        let mut buffer = String::new();
        assert!(parse_next_sse_event(&mut buffer).is_none());
    }

    #[test]
    fn parse_next_sse_event_handles_multiple_data_lines() {
        let mut buffer = "data: line1\ndata: line2\n\n".to_string();
        let event = parse_next_sse_event(&mut buffer).expect("should parse");
        assert_eq!(event.data, "line1\nline2");
    }

    #[test]
    fn parse_next_sse_event_consumes_first_leaves_second() {
        let mut buffer = "data: first\n\ndata: second\n\n".to_string();
        let event1 = parse_next_sse_event(&mut buffer).expect("should parse first");
        assert_eq!(event1.data, "first");

        let event2 = parse_next_sse_event(&mut buffer).expect("should parse second");
        assert_eq!(event2.data, "second");

        assert!(buffer.is_empty());
    }

    #[test]
    fn parse_next_sse_event_done_marker() {
        let mut buffer = "data: [DONE]\n\n".to_string();
        let event = parse_next_sse_event(&mut buffer).expect("should parse [DONE]");
        assert_eq!(event.data, "[DONE]");
    }

    // -----------------------------------------------------------------------
    // ALLOWED_RESPONSE_HEADERS constant tests
    // -----------------------------------------------------------------------

    #[test]
    fn allowed_response_headers_contains_essentials() {
        assert!(ALLOWED_RESPONSE_HEADERS.contains(&"content-type"));
        assert!(ALLOWED_RESPONSE_HEADERS.contains(&"content-length"));
        assert!(ALLOWED_RESPONSE_HEADERS.contains(&"cache-control"));
        assert!(ALLOWED_RESPONSE_HEADERS.contains(&"etag"));
    }

    #[test]
    fn allowed_response_headers_excludes_security_sensitive() {
        // Set-Cookie and Authorization should not be forwarded
        assert!(!ALLOWED_RESPONSE_HEADERS.contains(&"set-cookie"));
        assert!(!ALLOWED_RESPONSE_HEADERS.contains(&"authorization"));
        assert!(!ALLOWED_RESPONSE_HEADERS.contains(&"cookie"));
    }

    // -----------------------------------------------------------------------
    // MAX_RESPONSE_BODY_SIZE constant test
    // -----------------------------------------------------------------------

    #[test]
    fn max_response_body_size_is_50mb() {
        assert_eq!(MAX_RESPONSE_BODY_SIZE, 50 * 1024 * 1024);
    }
}

#[cfg(test)]
mod agent_operation_tests {
    use super::*;
    use crate::services::billing::{BillingIngress, route_inventory::BillingRoutePolicy};
    #[tokio::test]
    async fn assistant_operation_scope_denies_llm_passthrough_gateway_and_inference_alias() {
        use crate::models::{
            agent_operation_scope::OperationSelection, api_key::ApiKey,
            assistant_agent::AgentGrants,
        };
        use crate::services::{
            agent_operation_scope_service as scopes,
            assistant_authority_tests::{connected, fixture},
            assistant_team_service as team,
        };
        let f = fixture("scoped_llm").await;
        crate::test_utils::set_agent_operation_scopes_enabled(&f.state.db, &f.owner, true).await;
        let provider_id = uuid::Uuid::new_v4().to_string();
        let provider:crate::models::provider_config::ProviderConfig=mongodb::bson::from_document(doc!{
            "_id":&provider_id,"slug":"openai","name":"Test provider","provider_type":"api_key","is_active":true,
            "created_by":&f.owner,"created_at":mongodb::bson::DateTime::now(),"updated_at":mongodb::bson::DateTime::now()
        }).unwrap();
        f.state
            .db
            .collection(crate::models::provider_config::COLLECTION_NAME)
            .insert_one(provider)
            .await
            .unwrap();
        let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
        catalog.slug = "llm-openai".into();
        catalog.provider_config_id = Some(provider_id);
        f.state
            .db
            .collection::<crate::models::downstream_service::DownstreamService>(
                crate::models::downstream_service::COLLECTION_NAME,
            )
            .insert_one(&catalog)
            .await
            .unwrap();
        let id = connected(&f.state.db, &f.owner, "limited-llm", "http://127.0.0.1:9").await;
        f.state
            .db
            .collection::<mongodb::bson::Document>(crate::models::user_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&id},
                doc! {"$set":{"catalog_service_id":&catalog.id}},
            )
            .await
            .unwrap();
        team::set_grants(
            &f.state.db,
            &f.owner,
            &f.chat.agent_id,
            team::GrantChange::Add(AgentGrants {
                service_ids: vec![id.clone()],
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        scopes::set(
            &f.state.db,
            &f.owner,
            &f.chat.agent_id,
            &id,
            &OperationSelection {
                expected_revision: 0,
                all_operations: false,
                endpoint_ids: vec![],
                rules: vec![],
                contract_digest: None,
                inputs: Default::default(),
            },
            true,
        )
        .await
        .unwrap();
        let key = f
            .state
            .db
            .collection::<ApiKey>(crate::models::api_key::COLLECTION_NAME)
            .find_one(doc! {"_id":&f.chat.api_key_id})
            .await
            .unwrap()
            .unwrap();
        let auth = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
            .await
            .unwrap();
        for gateway in [false, true] {
            let mut request = Request::builder()
                .method("POST")
                .uri("/api/v1/llm/openai/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hello"}]}"#,
                ))
                .unwrap();
            request
                .extensions_mut()
                .insert(BillingRoutePolicy::Metered(if gateway {
                    BillingIngress::LlmGateway
                } else {
                    BillingIngress::LlmProvider
                }));
            let response = if gateway {
                gateway_request(
                    State(f.state.clone()),
                    auth.clone(),
                    Path("chat/completions".into()),
                    request,
                )
                .await
            } else {
                Box::pin(llm_proxy_request(
                    State(f.state.clone()),
                    auth.clone(),
                    Path(("openai".into(), "chat/completions".into())),
                    request,
                ))
                .await
            };
            assert!(
                matches!(response, Err(AppError::ApiKeyScopeForbidden(_))),
                "LLM path must refuse before any provider lookup effects"
            );
        }
        let alias = scopes::execution_identity(&auth, Some("ungranted-instance"), &catalog.id);
        assert!(
            scopes::authorize(
                &auth.assistant_operation_scopes,
                alias.0,
                alias.1,
                None,
                "POST",
                &crate::services::proxy_authorization::CanonicalPath::from_mcp_literal(
                    "/chat/completions"
                )
                .unwrap(),
                false,
                false
            )
            .is_err()
        );
        f.state
            .db
            .collection::<mongodb::bson::Document>(
                crate::models::downstream_service::COLLECTION_NAME,
            )
            .update_one(
                doc! {"_id": &catalog.id},
                doc! {"$set":{"offering_kind":"tool"}},
            )
            .await
            .unwrap();
        let mut unrestricted = auth.clone();
        unrestricted.assistant_operation_scopes.clear();
        for gateway in [false, true] {
            let mut request = Request::builder()
                .method("POST")
                .uri("/api/v1/llm/openai/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hello"}]}"#,
                ))
                .unwrap();
            request
                .extensions_mut()
                .insert(BillingRoutePolicy::Metered(if gateway {
                    BillingIngress::LlmGateway
                } else {
                    BillingIngress::LlmProvider
                }));
            let response = if gateway {
                gateway_request(
                    State(f.state.clone()),
                    unrestricted.clone(),
                    Path("chat/completions".into()),
                    request,
                )
                .await
            } else {
                Box::pin(llm_proxy_request(
                    State(f.state.clone()),
                    unrestricted.clone(),
                    Path(("openai".into(), "chat/completions".into())),
                    request,
                ))
                .await
            };
            assert!(
                matches!(response, Err(AppError::ToolOperationNotPublished)),
                "unpublished LLM Tool must fail before credential resolution: {response:?}"
            );
        }
        f.state.db.drop().await.unwrap();
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_permission_input(
    auth: &AuthUser,
    provider: Option<&str>,
    path: &str,
    method: &Method,
    query: Option<&str>,
    body: &[u8],
    headers: &axum::http::HeaderMap,
) {
    let Some(context) = &auth.execution_permission else {
        return;
    };
    use crate::models::execution_proposal::PreparedAdapter;
    let adapter = if body.len() + 2048
        <= crate::services::execution_permission_dispatch::proposals::MAX_PAYLOAD
        && serde_json::from_slice::<serde_json::Value>(body).is_ok()
    {
        PreparedAdapter::Llm {
            provider: provider.map(str::to_owned),
            path: path.into(),
            method: method.to_string(),
            query: query.map(str::to_owned),
            body: String::from_utf8_lossy(body).into_owned(),
            headers: crate::services::proxy_service::collect_forward_headers_with_defaults(
                headers,
                &[],
            ),
        }
    } else {
        tracing::info!(
            reason = "llm_input_not_retainable",
            "Execution proposal uses legacy prompts"
        );
        PreparedAdapter::Unsupported
    };
    context.retain_adapter(adapter, headers);
}
