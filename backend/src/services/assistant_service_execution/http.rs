use super::*;

/// Deterministic server-owned provider translation applied to both the held
/// target and its fresh authoritative resolution. Never constructed from input.
pub struct HttpProjection {
    pub apply_agent_override: bool,
    pub(crate) archive_leg: bool,
    pub(crate) destructive: bool,
    pub replace_headers: bool,
    pub base_url: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    /// Server-only binding for an enabled attached or effective built-in package.
    pub(crate) skill_read: Option<crate::services::agent_skill_service::OrnnSkillRead>,
    /// The real request query, retained through deferred credential resolution.
    pub(crate) skill_read_query: Option<String>,
    /// Purpose-limited Ornn org membership callback, never a user bearer.
    pub(crate) org_skill_lookup: bool,
    pub(crate) machine_git: Option<crate::models::downstream_service::GitHttp>,
}
impl Default for HttpProjection {
    fn default() -> Self {
        Self {
            apply_agent_override: true,
            archive_leg: false,
            destructive: false,
            replace_headers: false,
            base_url: None,
            extra_headers: Vec::new(),
            skill_read: None,
            skill_read_query: None,
            org_skill_lookup: false,
            machine_git: None,
        }
    }
}
impl HttpProjection {
    pub(crate) fn for_machine(
        ingress: Option<&crate::services::machine_gateway_service::Ingress>,
    ) -> Self {
        Self {
            machine_git: ingress.and_then(|ingress| ingress.git.clone()),
            ..Self::default()
        }
    }

    pub fn apply(&self, target: &mut crate::services::proxy_service::ProxyTarget) {
        if self.org_skill_lookup {
            target.service.forward_access_token = true;
        }
        if let Some(base) = &self.base_url {
            target.base_url.clone_from(base);
            target.target_id = None;
            target.workspace_destinations_pending = false;
        }
    }
    pub(super) fn headers(
        &self,
        target: &crate::services::proxy_service::ProxyTarget,
        headers: &axum::http::HeaderMap,
    ) -> Vec<(String, String)> {
        if self.replace_headers {
            return self.extra_headers.clone();
        }
        let mut headers = crate::services::proxy_service::collect_forward_headers_with_defaults(
            headers,
            &[
                target.catalog_headers(),
                target.user_service_default_headers.as_slice(),
            ],
        );
        for (name, value) in &self.extra_headers {
            headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            headers.push((name.clone(), value.clone()));
        }
        headers
    }
}

/// Compare the held concrete execution with a newly resolved exact connection.
/// Reading current rows alone cannot authorize a stale already-resolved target.
#[allow(clippy::too_many_arguments)]
pub fn verify_resolved<'a>(
    db: &'a Database,
    keys: &'a crate::crypto::aes::EncryptionKeys,
    chat: &'a acks::ChatAuthority,
    id: &'a str,
    actual: &'a crate::services::proxy_service::ProxyTarget,
    method: &'a str,
    path: &'a str,
) -> futures::future::BoxFuture<'a, AppResult<()>> {
    verify_mcp_resolved(db, keys, chat, id, actual, method, path, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_mcp_resolved<'a>(
    db: &'a Database,
    keys: &'a crate::crypto::aes::EncryptionKeys,
    chat: &'a acks::ChatAuthority,
    id: &'a str,
    actual: &'a crate::services::proxy_service::ProxyTarget,
    method: &'a str,
    path: &'a str,
    continuation: Option<&'a AsyncContinuation>,
) -> futures::future::BoxFuture<'a, AppResult<()>> {
    Box::pin(async move {
        verify_resolved_projected_inner(
            db,
            keys,
            chat,
            id,
            actual,
            method,
            path,
            &HttpProjection::default(),
            false,
            continuation,
        )
        .await
    })
}

#[allow(clippy::too_many_arguments)]
pub fn verify_resolved_projected<'a>(
    db: &'a Database,
    keys: &'a crate::crypto::aes::EncryptionKeys,
    chat: &'a acks::ChatAuthority,
    id: &'a str,
    actual: &'a crate::services::proxy_service::ProxyTarget,
    method: &'a str,
    path: &'a str,
    projection: &'a HttpProjection,
) -> futures::future::BoxFuture<'a, AppResult<()>> {
    Box::pin(verify_resolved_projected_inner(
        db, keys, chat, id, actual, method, path, projection, false, None,
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_resolved_projected_inner(
    db: &Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    chat: &acks::ChatAuthority,
    id: &str,
    actual: &crate::services::proxy_service::ProxyTarget,
    method: &str,
    path: &str,
    projection: &HttpProjection,
    model: bool,
    continuation: Option<&AsyncContinuation>,
) -> AppResult<()> {
    // Keep the large resolution state off the proxy caller's debug stack.
    Box::pin(resolve_projected(
        db,
        keys,
        chat,
        id,
        actual,
        method,
        path,
        projection,
        !actual.credential_deferred,
        model,
        continuation,
        None,
    ))
    .await
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_projected(
    db: &Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    chat: &acks::ChatAuthority,
    id: &str,
    actual: &crate::services::proxy_service::ProxyTarget,
    method: &str,
    path: &str,
    projection: &HttpProjection,
    materialize: bool,
    model: bool,
    continuation: Option<&AsyncContinuation>,
    final_admission: Option<&Admission>,
) -> AppResult<crate::services::proxy_service::ProxyTarget> {
    if let Some(binding) = &projection.skill_read {
        binding
            .revalidate(
                db,
                &chat.user_id,
                Some(chat),
                Some(id),
                method,
                path,
                projection.skill_read_query.as_deref(),
            )
            .await?;
    }
    // Use the same exact watch on both sides of credential resolution.
    // A later foreground turn cannot supply either snapshot.
    let compare_model = model && continuation.is_none();
    let binding = async || {
        if let Some(w) = continuation.and_then(AsyncContinuation::workspace_watch) {
            if w.service_id != id
                || w.api_key_id != chat.api_key_id
                || w.conversation_id != chat.conversation_id
            {
                return Err(AppError::AssistantTurnRequired);
            }
            watch_binding(db, w).await
        } else if compare_model {
            super::authority::model_resolution_digest(db, id, chat, actual.platform_binding).await
        } else {
            super::authority::action_binding(db, chat, id).await
        }
    };
    let before = binding().await?;
    let mut fresh = if materialize {
        crate::services::proxy_service::resolve_proxy_target_by_user_service_id(
            db,
            keys,
            &chat.user_id,
            id,
            None,
            None,
            crate::services::proxy_service::ProxyExecutionContext::new(
                None,
                crate::mw::rate_limit::PlatformUserRateLimitPolicy::disabled(),
            )
            .with_assistant_access(chat.org_agent_access.as_deref()),
        )
        .await?
    } else {
        crate::services::proxy_service::read_proxy_authority_snapshot_by_user_service_id(
            db,
            keys,
            &chat.user_id,
            id,
            None,
        )
        .await?
    }
    .ok_or_else(|| AppError::NotFound("Service connection unavailable".into()))?;
    let canonical = crate::services::proxy_authorization::CanonicalPath::from_mcp_built(path)?;
    crate::services::destination_routing::resolve_target(
        &mut fresh.target,
        method,
        &canonical,
        Some(actual.target_id.as_deref()),
    )?;
    let key = db
        .collection::<ApiKey>("api_keys")
        .find_one(doc! {"_id":&chat.api_key_id,"is_active":true})
        .await?
        .ok_or_else(|| AppError::Forbidden("Assistant credential revoked".into()))?;
    if materialize
        && projection.apply_agent_override
        && key
            .assistant_agent_owner_id
            .as_deref()
            .is_none_or(|owner| owner == chat.user_id)
        && let Some(override_credential) =
            crate::services::proxy_service::resolve_agent_credential_override(
                db,
                keys,
                &chat.user_id,
                &chat.api_key_id,
                id,
                &fresh.target,
                None,
            )
            .await?
    {
        fresh.target.credential = override_credential;
    }
    projection.apply(&mut fresh.target);
    if let Some(git) = projection.machine_git.as_ref() {
        crate::services::machine_gateway_service::apply_live_git_target(
            db,
            &mut fresh.target,
            fresh.master_credential,
            git,
        )
        .await?;
    }
    let binding_matches = if let Some(admission) = final_admission {
        // The final admission already rebuilds every binding field after
        // materialization. Compare both snapshots there, across no dispatch.
        if continuation.is_some()
            || admission.chat.api_key_id != chat.api_key_id
            || model != (admission.operation_identity["kind"] == "raw_inference")
        {
            return Err(AppError::AssistantModelAuthorityChanged);
        }
        Box::pin(admission.revalidate_inner(db, id, Some(actual), Some(&before))).await?;
        true
    } else if model && !compare_model {
        super::authority::model_bindings_match(db, id, chat, &[&before]).await?
    } else {
        before == binding().await?
    };
    if !binding_matches
        || execution_projection_digest(actual, !actual.credential_deferred)
            != execution_projection_digest(&fresh.target, !actual.credential_deferred)
    {
        if model {
            return Err(AppError::AssistantModelAuthorityChanged);
        }
        return Err(AppError::Conflict(
            "Resolved service connection changed before execution".into(),
        ));
    }
    Ok(fresh.target)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn check_http<'a>(
    state: &'a crate::AppState,
    auth: &'a crate::mw::auth::AuthUser,
    id: Option<&'a str>,
    owner: Option<&'a str>,
    target: &'a crate::services::proxy_service::ProxyTarget,
    method: &'a str,
    path: &'a str,
    query: Option<&'a str>,
    body: &'a [u8],
    acknowledgement: Option<&'a str>,
    pool: Option<&'a str>,
    headers: &'a axum::http::HeaderMap,
) -> futures::future::BoxFuture<'a, AppResult<Decision>> {
    Box::pin(async move {
        check_http_projected(
            state,
            auth,
            id,
            owner,
            target,
            method,
            path,
            query,
            body,
            acknowledgement,
            pool,
            headers,
            &HttpProjection::default(),
        )
        .await
    })
}

#[allow(clippy::too_many_arguments)]
pub fn check_http_projected<'a>(
    state: &'a crate::AppState,
    auth: &'a crate::mw::auth::AuthUser,
    id: Option<&'a str>,
    owner: Option<&'a str>,
    target: &'a crate::services::proxy_service::ProxyTarget,
    method: &'a str,
    path: &'a str,
    query: Option<&'a str>,
    body: &'a [u8],
    acknowledgement: Option<&'a str>,
    pool: Option<&'a str>,
    headers: &'a axum::http::HeaderMap,
    projection: &'a HttpProjection,
) -> futures::future::BoxFuture<'a, AppResult<Decision>> {
    Box::pin(check_http_projected_inner(
        state,
        auth,
        id,
        owner,
        target,
        method,
        path,
        query,
        body,
        acknowledgement,
        pool,
        headers,
        projection,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn check_http_projected_inner(
    state: &crate::AppState,
    auth: &crate::mw::auth::AuthUser,
    id: Option<&str>,
    owner: Option<&str>,
    target: &crate::services::proxy_service::ProxyTarget,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: &[u8],
    acknowledgement: Option<&str>,
    pool: Option<&str>,
    headers: &axum::http::HeaderMap,
    projection: &HttpProjection,
) -> AppResult<Decision> {
    if let Some(binding) = &projection.skill_read {
        if !body.is_empty() || pool.is_some() {
            return Err(AppError::SkillRead(
                crate::errors::skill_read::SkillReadReason::SkillNotBound,
            ));
        }
        binding
            .revalidate(
                &state.db,
                &auth.user_id.to_string(),
                auth.assistant_chat.as_deref(),
                id,
                method,
                path,
                query,
            )
            .await?;
    }
    if auth
        .org_agent_access
        .as_ref()
        .is_some_and(|a| a.shared().is_some())
        && id.is_none()
    {
        return Err(AppError::Forbidden(
            "Shared execution requires an exact service connection".into(),
        ));
    }
    if let Some(chat) = auth.assistant_chat.as_deref()
        && !chat.turn_live
        && let Some(owner) = owner
        && state
            .db
            .collection::<crate::models::user::User>("users")
            .find_one(doc! {"_id":owner,"is_active":true})
            .await?
            .is_some_and(|row| row.user_type == crate::models::user::UserType::Org)
    {
        return Err(AppError::AssistantTurnRequired);
    }
    if is_shared_auth(auth) {
        require_shared_context(auth)?;
    }
    let Some(chat) = auth.assistant_chat.as_deref() else {
        return Ok(Decision {
            refusal: None,
            admission: None,
            automatic: None,
        });
    };
    let method_override = mcp_service::http_carries_method_override(method, headers, query, body);
    let generation = !method_override
        && super::request_identity::legacy_model_generation(target, method, path, body);
    // Compaction has the Responses input contract without server-side storage.
    // Use that projection only for the workspace model check. Keep the actual
    // endpoint and body on the operation, the meter and the outbound request.
    let compact = (chat
        .org_agent_access
        .as_ref()
        .and_then(|a| a.workspace())
        .is_some()
        && matches!(
            path.trim_matches('/'),
            "responses/compact" | "v1/responses/compact"
        ))
    .then(|| serde_json::from_slice::<Value>(body).ok())
    .flatten()
    .and_then(|mut input| {
        input
            .as_object_mut()?
            .entry("store")
            .or_insert(Value::Bool(false));
        serde_json::to_vec(&input).ok()
    });
    let (model_path, model_body) = compact
        .as_deref()
        .map_or((path, body), |bytes| ("responses", bytes));
    // Model transport uses the same closed shape for owner admission and guest binding.
    let model_route = super::request_identity::assistant_model_transport(
        auth,
        &target.service,
        method,
        model_path,
        query,
        headers,
        model_body,
        pool,
    )
    .then(|| {
        super::request_identity::model_route_operation(
            target, method, model_path, query, model_body,
        )
    })
    .flatten()
    .map(|mut route| {
        route["path"] = json!(path);
        bind_headers(&mut route, &projection.headers(target, headers));
        route
    });
    let mut operation = http_operation(target, method, path, query, body);
    if crate::services::assistant_guest_model_setup::is_setup(&state.db, &chat.conversation_id)
        .await?
    {
        let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        if model_route.is_none()
            || request
                .get("tools")
                .is_some_and(|tools| !tools.as_array().is_some_and(|items| items.is_empty()))
        {
            return Err(AppError::Forbidden(
                "Visitor setup only admits model generation without tools".into(),
            ));
        }
    }
    bind_headers(&mut operation, &projection.headers(target, headers));
    if is_shared_chat(chat)
        && crate::services::telnyx_platform_service::contract(&target.service).is_some()
    {
        crate::services::shared_agent_transport::require_ready(&state.db).await?;
        operation["transport"] = json!("managed");
    }
    let stream = method == "CONNECT"
        || headers
            .get("upgrade")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    if stream && is_shared_chat(chat) {
        crate::services::shared_agent_transport::require_ready(&state.db).await?;
        operation["transport"] = json!(if method == "CONNECT" {
            "connect"
        } else {
            "websocket"
        });
        let access = chat
            .org_agent_access
            .as_ref()
            .and_then(|a| a.shared())
            .expect("shared");
        let connection = id
            .and_then(|id| access.connections().get(id))
            .ok_or_else(crate::services::shared_agent_service::missing)?;
        // A CONNECT rule, like a WebSocket handshake rule, cannot constrain
        // subsequent opaque traffic to the reviewed HTTP operation.
        if crate::services::agent_operation_scope_service::is_scoped(
            &auth.assistant_operation_scopes,
            &connection.id,
            connection.catalog_service_id.as_deref(),
        ) {
            return Err(AppError::ApiKeyScopeForbidden(
                "Shared streams require unrestricted agent operation authority".into(),
            ));
        }
        crate::services::shared_agent_transport::require_stream_policy(
            &state.db,
            &chat.user_id,
            connection,
            &target.service,
            auth.api_key_id.as_deref(),
        )
        .await?;
        if id
            .and_then(|id| access.connections().get(id))
            .is_some_and(|s| s.user_id == access.owner())
            && id.and_then(|id| access.level(id))
                != Some(crate::models::assistant_agent::GuestAccess::All)
        {
            return Err(AppError::Forbidden(
                "Shared streams require explicit full service access".into(),
            ));
        }
    }
    let stateless =
        operation["kind"] == "inference" || (compact.is_some() && model_route.is_some());
    let guest_inference = chat.guest && target.service.inference.is_some();
    let shape_failure = if method_override {
        Some(super::model_diagnostic::Reason::MethodOverride.into())
    } else if pool.is_some() {
        Some(super::model_diagnostic::Reason::Pool.into())
    } else if !generation {
        Some(super::model_diagnostic::Reason::RequestShape.into())
    } else {
        super::request_identity::model_shape(
            model_path,
            &serde_json::from_slice(model_body).unwrap_or(Value::Null),
        )
        .err()
    };
    let workspace_model = if let Some(work) =
        chat.org_agent_access.as_ref().and_then(|a| a.workspace())
        && target.service.inference.is_some()
    {
        // Never extend implicit model scope to other HTTP operations, pools
        // or a service that replaced the approved binding under the same slug.
        if work.route.profile.starts_with("nyxid/")
            || work.route.catalog != target.service.id
            || work.route.connection.as_deref() != id
            || model_route.is_none()
            || !generation
            || !stateless
            || shape_failure.is_some()
        {
            return Err(AppError::AssistantModelAuthorityChanged);
        }
        work.payer
            .validate(&state.db, &chat.user_id, &chat.user_id)
            .await?;
        true
    } else {
        false
    };
    if guest_inference {
        if !chat.turn_live {
            return super::model_diagnostic::refuse(
                &state.db,
                chat,
                super::model_diagnostic::Reason::NoAdmission,
            )
            .await;
        }
        if let Some(reason) = shape_failure {
            return super::model_diagnostic::refuse(&state.db, chat, reason).await;
        }
        operation = model_route
            .clone()
            .ok_or(AppError::GuestModelRouteRequired)?;
        super::guest_model::require(&state.db, chat, id, target, &mut operation).await?;
    } else if chat.turn_live && target.service.inference.is_some() && !stateless {
        super::model_diagnostic::record(
            &state.db,
            chat,
            shape_failure.unwrap_or_else(|| super::model_diagnostic::Reason::RequestShape.into()),
        )
        .await?;
    }
    let read = matches!(method, "GET" | "HEAD" | "OPTIONS")
        && !method_override
        && !(stream && is_shared_chat(chat));
    let destructive = projection.destructive || method == "DELETE" || method_override;
    // A raw proxy activity is inserted lazily at the decision gate. A
    // stream handshake gives no evidence about later calls on the stream.
    if chat
        .org_agent_access
        .as_ref()
        .is_some_and(|a| a.workspace().is_some())
    {
        let class = acks::service_action_class(read, destructive);
        let _ = crate::services::assistant_activity_decision::PROXY_ACTIVITY.try_with(|a| {
            a.read_only
                .set(!stream && class == acks::OwnerActionClass::Read)
        });
    }
    let Some(id) = id else {
        if !chat.guest
            && chat.turn_live
            && let Some(route) = model_route.as_ref()
        {
            super::guest_model::remember_owner(&state.db, chat, None, target, route).await?;
        }
        return Ok(Decision {
            refusal: None,
            admission: None,
            automatic: None,
        });
    };
    if pool.is_none() {
        verify_resolved_projected_inner(
            &state.db,
            &state.encryption_keys,
            chat,
            id,
            target,
            method,
            path,
            projection,
            !chat.guest && !is_shared_chat(chat) && generation && stateless && !method_override,
            None,
        )
        .await?;
    }
    if let Some(pool) = pool {
        operation["pool_id"] = json!(pool);
        let row = state
            .db
            .collection::<crate::models::service_pool::ServicePool>("service_pools")
            .find_one(doc! {"_id":pool,"is_active":true})
            .await?
            .ok_or_else(|| AppError::Conflict("Service pool unavailable".into()))?;
        operation["pool_revision"] = json!(row.config_revision);
    }
    if method_override
        && chat
            .org_agent_access
            .as_ref()
            .is_some_and(|a| a.shared().is_some())
    {
        return Err(AppError::Forbidden(
            "Shared calls cannot override HTTP methods".into(),
        ));
    }
    // Shared turns run as the acting person. The owner-only guest model route
    // is deliberately selected only by `guest_inference` above.
    let model_transport = !chat.guest && generation;
    let legacy_inference = model_transport && (!chat.turn_live || !stateless);
    if legacy_inference {
        // This only preserves the existing model transport scope exception. It
        // neither installs turn consent nor proves cross-account equivalence.
        operation["kind"] = json!("legacy_inference");
    }
    let raw_inference = chat.turn_live && stateless && !chat.guest && !method_override;
    // An organization administrator already confirmed this exact route.
    // Never create a private connection-selection card for the organization.
    let mut consent = ModelConsent::preapproved(workspace_model && raw_inference);
    if raw_inference {
        operation["kind"] = json!("raw_inference");

        operation
            .as_object_mut()
            .expect("operation object")
            .remove("body");
        // A resumed choice can carry the original input. Read both sources
        // in the same live scope, preserving that choice's precedence. Later
        // selection and consent checks still read their own current rows.
        let mut filter = scope(chat)?;
        filter.insert("kind", doc! {"$in":["selection","input_admission"]});
        let evidence: Vec<Document> = state
            .db
            .collection::<Document>(COLLECTION)
            .find(filter)
            .projection(doc! {"kind":1,"operation.kind":1,
            "operation.input_admission":1,"input_admission":1})
            .limit(3)
            .await?
            .try_collect()
            .await?;
        let input_admission = if let Some(input) = model_input(&evidence)? {
            input.to_owned()
        } else {
            // Rolling compatibility for turns admitted before this version.
            // Only the first server-stored initiating message is eligible.
            let input = state.db.collection::<Document>("assistant_messages").find_one(doc! {
                    "user_id": &chat.user_id, "conversation_id": &chat.conversation_id, "turn_id": &chat.turn_id,
                    "role": {"$in": ["user", "event", "orchestrator", "group", "trigger"]},
                }).sort(doc! {"seq": 1}).await?
                    .ok_or_else(|| AppError::Forbidden("Model use needs a server-admitted turn input".into()))?;
            digest(
                json!({"id": input.get_str("_id").ok(), "turn_id": &chat.turn_id,
                    "origin": input.get("origin"), "text": input.get_str("text").ok()}),
            )
        };
        operation["input_admission"] = json!(input_admission);
        let mut grant_filter = scope(chat)?;
        grant_filter.extend(doc! {"kind": "model_consent", "connection_id": id, "operation": digest(operation.clone())});
        if let Some(grant) = state
            .db
            .collection::<Document>(COLLECTION)
            .find_one(grant_filter)
            .await?
        {
            // Do not treat a lookup hit as permission. The common admission
            // builds one current binding and checks the stored grant against it.
            consent = ModelConsent::Stored(
                grant
                    .get_str("binding")
                    .map_err(|_| AppError::AssistantModelAuthorityChanged)?
                    .to_owned(),
            );
        }
    }
    let summary = if matches!(
        target.catalog_slug.as_deref(),
        Some("api-github" | "api-github-pat")
    ) && let Some(review) =
        crate::services::mcp_service::github::review_summary(method, path, body, None)
    {
        format!(
            "{review} using {}",
            crate::services::assistant_card_text::label(&target.service.name)
        )
    } else if raw_inference {
        format!(
            "Use {} / {} for this turn",
            crate::services::assistant_card_text::label(&target.service.name),
            Box::pin(crate::services::assistant_nyxagent::card_model_label(
                &state.db,
                &chat.user_id,
                operation["model"].as_str().unwrap_or("model"),
            ))
            .await
        )
    } else {
        format!(
            "{} {} using {}",
            method,
            crate::services::assistant_nyxagent::identifier(path),
            crate::services::assistant_card_text::label(&target.service.name)
        )
    };
    let needs_grant = raw_inference && matches!(consent, ModelConsent::Absent);
    let mut decision = Box::pin(check_inner(
        &state.db,
        &state.node_ws_manager,
        chat,
        id,
        owner.unwrap_or(&chat.user_id),
        &operation,
        acks::ActionFacts::of(acks::service_action_class(
            read || raw_inference || guest_inference || (legacy_inference && stateless),
            destructive,
        )),
        acknowledgement,
        &summary,
        pool.is_some(),
        Some(target),
        consent,
        Some((
            body,
            headers
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
        )),
        false,
        projection.archive_leg,
        None,
        Some((&state.jwt_keys, &state.config)),
    ))
    .await?;
    if projection.skill_read.is_some()
        && let Some(admission) = decision.admission.as_mut()
    {
        admission.bound_skill_read = true;
    }
    // An authenticated callback does not prove which model generation produced
    // it. Keep its durable card/refusal, but do not set or clear a generation's
    // fallback marker from the currently live window/authority snapshot.
    if let Some(admission) = decision.admission.as_ref().filter(|_| {
        needs_grant
            && chat
                .execution_permission
                .as_ref()
                .and_then(|c| c.permit())
                .is_none()
    }) {
        persist_model_consent(&state.db, chat, admission, target, &operation).await?;
    }
    if let Some(admission) = decision.admission.as_ref() {
        admission.revalidate(&state.db, id, Some(target)).await?;
    }
    if model_transport
        && chat.turn_live
        && decision.admission.is_some()
        && let Some(route) = model_route.as_ref()
    {
        super::guest_model::remember_owner(&state.db, chat, Some(id), target, route).await?;
    }
    Ok(decision)
}

// Publish only the authority that actually admitted the operation. A newer
// database snapshot must never upgrade an old approval into a new credential.
pub(super) async fn persist_model_consent(
    db: &Database,
    chat: &acks::ChatAuthority,
    admission: &Admission,
    target: &crate::services::proxy_service::ProxyTarget,
    operation: &Value,
) -> AppResult<()> {
    admission
        .revalidate(db, &admission.connection, Some(target))
        .await?;
    let mut grant = scope(chat)?;
    grant.extend(
        doc! {"_id":uuid::Uuid::new_v4().to_string(), "kind":"model_consent",
        "connection_id":&admission.connection, "binding":&admission.binding,
        "operation":digest(operation.clone()),
        "expires_at":bson::DateTime::from_chrono(Utc::now()+Duration::minutes(35))},
    );
    crate::services::erasure_admission::insert_owned(db, COLLECTION, &chat.user_id, &grant).await?;
    Ok(())
}

impl Admission {
    pub(crate) async fn materialize_http(
        &mut self,
        db: &Database,
        keys: &crate::crypto::aes::EncryptionKeys,
        target: &mut crate::services::proxy_service::ProxyTarget,
        method: &str,
        path: &str,
        projection: &HttpProjection,
    ) -> AppResult<()> {
        if !target.credential_deferred {
            return Ok(());
        }
        self.revalidate(db, &self.connection, Some(target)).await?;
        let fresh = Box::pin(resolve_projected(
            db,
            keys,
            &self.chat,
            &self.connection,
            target,
            method,
            path,
            projection,
            true,
            self.operation_identity["kind"] == "raw_inference" && !is_shared_chat(&self.chat),
            self.async_continuation.as_ref(),
            None,
        ))
        .await?;
        self.revalidate(db, &self.connection, Some(target)).await?;
        target.credential = fresh.credential;
        target.apex_binding = fresh.apex_binding;
        target.credential_deferred = false;
        self.bind_materialized_http(db, target).await
    }

    pub(crate) async fn bind_materialized_http(
        &mut self,
        db: &Database,
        target: &crate::services::proxy_service::ProxyTarget,
    ) -> AppResult<()> {
        target.require_credential_materialized()?;
        self.revalidate(db, &self.connection, Some(target)).await?;
        self.execution = Some(execution_projection_digest(target, true));
        self.execution_credential = true;
        self.revalidate(db, &self.connection, Some(target)).await?;
        Ok(())
    }
}

/// A resumed selection can supply the original input, but cannot legitimize
/// duplicate evidence. The query asks for one row beyond the valid pair.
fn model_input(evidence: &[Document]) -> AppResult<Option<&str>> {
    if evidence.len() > 2 {
        return Err(AppError::AssistantModelAuthorityChanged);
    }
    let mut selection = None;
    let mut input = None;
    for row in evidence {
        match row.get_str("kind") {
            Ok("selection") if selection.is_none() => selection = Some(row),
            Ok("input_admission") if input.is_none() => input = Some(row),
            _ => return Err(AppError::AssistantModelAuthorityChanged),
        }
    }
    if let Some(inherited) = selection
        .and_then(|row| row.get_document("operation").ok())
        .filter(|op| op.get_str("kind") == Ok("raw_inference"))
        .and_then(|op| op.get_str("input_admission").ok())
    {
        return Ok(Some(inherited));
    }
    input
        .map(|row| {
            row.get_str("input_admission")
                .map_err(|_| AppError::Forbidden("Invalid input admission".into()))
        })
        .transpose()
}

#[test]
fn model_input_refuses_duplicate_evidence_even_with_inherited_input() {
    let selection =
        doc! {"kind":"selection","operation":{"kind":"raw_inference","input_admission":"original"}};
    let input = doc! {"kind":"input_admission","input_admission":"resumed"};
    assert_eq!(
        model_input(&[input.clone(), selection.clone()]).unwrap(),
        Some("original")
    );
    for rows in [
        vec![selection.clone(), input.clone(), input.clone()],
        vec![input.clone(), selection.clone(), selection.clone()],
        vec![input.clone(), input],
        vec![selection.clone(), selection],
    ] {
        assert!(matches!(
            model_input(&rows),
            Err(AppError::AssistantModelAuthorityChanged)
        ));
    }
}
