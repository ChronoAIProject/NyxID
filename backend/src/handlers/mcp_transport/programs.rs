//! MCP owns all live authority, preparation and dispatch. Only the outer
//! request can select the program runner.
use super::*;
use crate::services::{billing::route_inventory::BillingEgressPermit, mcp_programs};
use mcp_service::{McpToolEndpoint, McpToolService, McpToolSource, PreparedProxyCall};
use nyxid_programs::{
    self as runner, Binding, Failure, Reply, Tools,
    answer::{self, Audience, Output},
};
use serde_json::{Value, json};

pub(super) use runner::discovery::NAME;
const UNAVAILABLE: Failure = Failure("programs_unavailable");
const CHANGED: Failure = Failure("authority_changed");
const INVALID: Failure = Failure("invalid_binding");

tokio::task_local! {
    static EXPECTED: Binding;
    static CARD: Option<String>;
}

pub(super) fn supplied_card(value: &Value) -> bool {
    CARD.try_with(|card| card.as_deref().is_some_and(|id| value.as_str() == Some(id)))
        .unwrap_or(false)
}

pub(super) fn target(params: &Value) -> bool {
    retry_identity::business_name(params) == Some(NAME)
}

fn generation(service: &McpToolService, endpoint: &McpToolEndpoint) -> Value {
    let source = match &service.source {
        McpToolSource::UserManaged {
            user_service_id,
            node_id,
            effective_owner_id,
            catalog_service_id,
            ..
        } => json!([
            user_service_id,
            node_id,
            effective_owner_id,
            catalog_service_id
        ]),
        McpToolSource::Platform {
            downstream_service_id,
        } => json!(downstream_service_id),
        McpToolSource::Internal => Value::Null,
    };
    json!([
        service.service_id,
        service.service_slug,
        endpoint.name,
        endpoint.endpoint_id,
        mcp_service::endpoint_contract_digest(endpoint),
        mcp_service::producer_operation_generation(service, endpoint),
        source
    ])
}

fn visible(services: &[McpToolService]) -> impl Iterator<Item = Value> {
    services
        .iter()
        .filter(|s| s.executable && !matches!(s.source, McpToolSource::Internal))
        .flat_map(|s| s.endpoints.iter().map(move |e| generation(s, e)))
}

fn operation(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    prepared: &PreparedProxyCall,
) -> Binding {
    let facts = prepared.action_facts();
    let effects = prepared.effects();
    let destination = match &service.source {
        McpToolSource::UserManaged {
            user_service_id, ..
        } => user_service_id,
        _ => &service.service_id,
    };
    Binding {
        connection: service.service_id.clone(),
        destination: destination.to_owned(),
        operation: json!([
            prepared.method().as_str(),
            prepared.card_path(),
            prepared.query(),
            endpoint.target_id
        ])
        .to_string(),
        generations: generation(service, endpoint),
        read: facts.read_only
            && effects.reads
            && !effects.destructive
            && !prepared.carries_method_override(),
    }
}

pub(super) fn agrees(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    prepared: &PreparedProxyCall,
) -> bool {
    EXPECTED
        .try_with(|b| *b == operation(service, endpoint, prepared))
        .unwrap_or(true)
}

#[derive(Clone)]
pub(super) enum Identity {
    Key(i64),
    Access(std::sync::Arc<jwt::Claims>),
    Session,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Identity([REDACTED])")
    }
}

pub(super) fn eligible(auth: &McpAuthContext) -> bool {
    match &auth.chat {
        Some(chat) => {
            auth.program_identity.is_some()
                && !(chat.workspace_report() || chat.guest && chat.is_orchestrator())
        }
        None => {
            auth.program_identity.is_some()
                && matches!(
                    auth.auth_method,
                    AuthMethod::ApiKey
                        | AuthMethod::Session
                        | AuthMethod::AccessToken
                        | AuthMethod::Delegated
                        | AuthMethod::ServiceAccount
                )
        }
    }
}

pub(super) fn catalog(services: &[McpToolService]) -> runner::Catalog {
    runner::Catalog::new(
        services
            .iter()
            .filter(|s| {
                !matches!(s.source, McpToolSource::Internal)
                    && !matches!(s.service_slug.as_str(), "nyx" | "nyxid")
            })
            .flat_map(|s| {
                s.endpoints
                    .iter()
                    .map(move |e| format!("{}__{}", s.service_slug, e.name))
            })
            .filter(|name| !native_activity_names().contains(name)),
    )
}

// Ordinary authentication updates last_used_at and advances state_version.
// Bind runs to the existing authority fence, which survives that update.
async fn key_fence(state: &AppState, auth: &McpAuthContext) -> runner::Result<Option<i64>> {
    let Some(id) = auth.api_key_id.as_ref() else {
        return Ok(None);
    };
    let row = state
        .db
        .collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME)
        .find_one(doc! {"_id":id,"user_id":&auth.user_id,"is_active":true,
        "$or":[{"expires_at":null},{"$expr":{"$gt":["$expires_at","$$NOW"]}}]})
        .projection(doc! {"machine_external_fence":1})
        .await
        .map_err(|_| Failure("storage_unavailable"))?
        .ok_or(CHANGED)?;
    crate::services::machine_external_source_service::source_fence(&row)
        .map(Some)
        .map_err(|_| CHANGED)
}

struct Handler<'a> {
    key_fence: Option<i64>,
    state: &'a AppState,
    auth: &'a McpAuthContext,
    session: Option<&'a str>,
    permit: BillingEgressPermit,
    services: Vec<McpToolService>,
}

#[async_trait::async_trait]
impl Tools<mcp_programs::Lease> for Handler<'_> {
    async fn live(&self) -> runner::Result<()> {
        let auth = self.auth;
        if auth.connection_cancellation.is_cancelled() {
            return Err(Failure("cancelled"));
        }
        if !programs_enabled(self.state, auth).await {
            return Err(UNAVAILABLE);
        }
        let db = &self.state.db;
        if let Some(chat) = &auth.chat {
            chat.ensure_live_turn(db, None, None, "mcp.tools.call")
                .await
                .map_err(|_| CHANGED)?;
        }
        match auth.program_identity.as_ref().ok_or(UNAVAILABLE)? {
            Identity::Key(version) => {
                let credential = auth.diagnostic_credential.as_deref().ok_or(CHANGED)?;
                let (owner, key, child) =
                    crate::services::key_service::observe_api_key(db, credential)
                        .await
                        .map_err(|_| CHANGED)?;
                if owner != auth.user_id
                    || key.state_version < *version
                    || self.key_fence.is_none()
                    || key_fence(self.state, auth).await? != self.key_fence
                    || child != auth.api_key_credential_id
                    || auth.api_key_id.as_deref() != Some(&key.id)
                    || !auth::scope_allows_rest_proxy(&key.scopes)
                {
                    return Err(CHANGED);
                }
                verify_user_active(self.state, owner)
                    .await
                    .map_err(|_| CHANGED)?;
                let access =
                    crate::services::org_agent_service::resolve_credential_access(db, &key)
                        .await
                        .map_err(|_| CHANGED)?;
                crate::services::org_group_service::validate_key(db, &key, access.as_ref())
                    .await
                    .map_err(|_| CHANGED)?;
                let services =
                    crate::services::key_service::effective_allowed_service_ids_with_access(
                        db,
                        &key,
                        access.as_deref(),
                    )
                    .await
                    .map_err(|_| CHANGED)?;
                let (all_nodes, nodes) =
                    crate::services::org_agent_service::key_nodes(db, &key, access.as_deref())
                        .await
                        .map_err(|_| CHANGED)?;
                let operations = access.as_ref().and_then(|a| a.shared()).map_or_else(
                    || key.assistant_operation_scopes.clone(),
                    |shared| shared.operation_scopes(),
                );
                let same_ids = |left: &[String], right: &[String]| {
                    left.iter().collect::<std::collections::BTreeSet<_>>()
                        == right.iter().collect::<std::collections::BTreeSet<_>>()
                };
                if key.allow_all_services != auth.allow_all_services
                    || !same_ids(&services, &auth.allowed_service_ids)
                    || all_nodes != auth.allow_all_nodes
                    || !same_ids(&nodes, &auth.allowed_node_ids)
                    || operations != auth.assistant_operation_scopes
                    || access.as_ref().map(|a| a.eligibility_revision())
                        != auth
                            .org_agent_access
                            .as_ref()
                            .map(|a| a.eligibility_revision())
                {
                    return Err(CHANGED);
                }
            }
            Identity::Access(claims) => {
                if claims.exp <= chrono::Utc::now().timestamp() {
                    return Err(Failure("expired"));
                }
                use crate::services::{
                    catalog_delegation_service as grants, oauth_token_authority_service as tokens,
                };
                let user = tokens::validate_claims_with_user_for_route(db, claims, "mcp")
                    .await
                    .map_err(|_| CHANGED)?;
                if claims.act.is_some() && grants::scope_has_catalog_read(&claims.scope) {
                    grants::validate_live_grant(db, &self.state.config, claims)
                        .await
                        .map_err(|_| CHANGED)?;
                }
                if auth.auth_method == AuthMethod::ServiceAccount {
                    let (id, owner) = verify_service_account_active(self.state, claims)
                        .await
                        .map_err(|_| CHANGED)?;
                    if id != auth.user_id || Some(&owner) != auth.approval_owner_user_id.as_ref() {
                        return Err(CHANGED);
                    }
                } else {
                    let user = user.filter(|u| u.id == auth.user_id).ok_or(CHANGED)?;
                    if auth.auth_method == AuthMethod::AccessToken && claims.client_id.is_none() {
                        crate::services::session_authority::mfa_assurance_for_active_user(
                            db,
                            &user.id,
                            user.mfa_enabled,
                            claims.sid.as_deref(),
                        )
                        .await
                        .map_err(|_| CHANGED)?;
                    }
                }
            }
            Identity::Session => {
                let sid = self.session.ok_or(CHANGED)?;
                let session = self
                    .state
                    .mcp_sessions
                    .get_for_auth(sid)
                    .await
                    .map_err(|_| CHANGED)?
                    .ok_or(CHANGED)?;
                if session.user_id != auth.user_id
                    || session.parent_session_id != auth.parent_session_id
                    || !session.session_fallback_allowed
                    || !session.proxy_authorized
                {
                    return Err(CHANGED);
                }
                crate::services::session_authority::mcp_fallback_assurance(db, sid, &session)
                    .await
                    .map_err(|_| CHANGED)?;
            }
        }
        Ok(())
    }

    async fn prepare(&self, request: &program_engine::Request) -> runner::Result<Binding> {
        let (service, endpoint) =
            mcp_service::resolve_tool_call(&request.name, &self.services).ok_or(INVALID)?;
        if !service.executable {
            return Err(CHANGED);
        }
        let args = request.args.to_json();
        if args.get("acknowledgement_id").is_some() {
            return Err(Failure("invalid_arguments"));
        }
        let prepared = mcp_service::prepare_chat_proxy_tool_call(
            &self.state.db,
            &self.state.encryption_keys,
            self.auth.chat.as_ref(),
            &self.auth.assistant_operation_scopes,
            service,
            endpoint,
            &args,
        )
        .await
        .map_err(|_| Failure("invalid_arguments"))?;
        prepared
            .authorize_agent_operations(&self.auth.assistant_operation_scopes, service, endpoint)
            .map_err(|_| CHANGED)?;
        Ok(operation(service, endpoint, &prepared))
    }

    async fn decision(&self, pending: &runner::Pending) -> runner::Result<runner::Resolution> {
        use crate::models::{assistant_acknowledgement as ack, assistant_sharing as share};
        use runner::{Reason, Resolution, rules::Decision::*};
        let auth = self.auth;
        let db = &self.state.db;
        let mut receipt = None;
        let status = |s: &str| match s {
            "pending" | "queued" | "preparing" | "waiting" | "dispatched" => Pending,
            "approved" | "allowed" => Approved,
            "denied" | "rejected" => Denied,
            "expired" => Expired,
            "cancelled" => Cancelled,
            _ => Revoked,
        };
        let decision = match pending.reason {
            Reason::AcknowledgementRequired => {
                let chat = auth.chat.as_ref().ok_or(CHANGED)?;
                let row = db
                    .collection::<ack::AssistantAcknowledgement>(ack::COLLECTION_NAME)
                    .find_one(doc! {"_id":&pending.reference,"user_id":&chat.user_id,
                    "api_key_id":&chat.api_key_id,"conversation_id":&chat.conversation_id,
                    "invocation_id":&chat.invocation_id})
                    .await
                    .map_err(|_| Failure("storage_unavailable"))?;
                row.map_or(Revoked, |card| {
                    status(
                        crate::services::assistant_acknowledgement_service::presentation_status(
                            &card,
                        ),
                    )
                })
            }
            Reason::SharedConnectionConsentRequired => {
                let chat = auth.chat.as_ref().ok_or(CHANGED)?;
                let row = db
                    .collection::<share::AgentConsent>(share::CONSENTS_COLLECTION_NAME)
                    .find_one(
                        doc! {"_id":&pending.reference,"api_key_id":&chat.api_key_id,
                        "conversation_id":&chat.conversation_id,"agent_id":&chat.agent_id},
                    )
                    .await
                    .map_err(|_| Failure("storage_unavailable"))?;
                match row.map(|c| c.decision) {
                    Some(share::ConsentDecision::Pending) => Pending,
                    Some(share::ConsentDecision::Once | share::ConsentDecision::Always) => Approved,
                    Some(share::ConsentDecision::Skip) => Denied,
                    _ => Revoked,
                }
            }
            Reason::ApprovalRequired => {
                let row = approval_service::get_request(db, &pending.reference)
                    .await
                    .map_err(|_| CHANGED)?;
                if row.user_id != auth.user_id
                    || row
                        .caller_api_key_id
                        .as_ref()
                        .is_some_and(|id| Some(id) != auth.api_key_id.as_ref())
                {
                    Revoked
                } else if pending.background {
                    let user =
                        build_permission_dispatch_auth(auth, auth.api_key_credential_id.clone())
                            .map_err(|_| CHANGED)?;
                    let view =
                        crate::services::execution_permission_dispatch::proposals::v2::readback(
                            self.state, &user, &row,
                        )
                        .await
                        .map_err(|_| CHANGED)?;
                    match view.state.as_str() {
                        "not_sent" => {
                            receipt = Some(Reply::Refused(answer::failed(None)));
                            Approved
                        }
                        "completed" | "unknown" | "failed" => {
                            use crate::services::service_tool_outcome::workspace_response_settled;
                            if view.state == "completed"
                                && let Some(result) = view.result
                                && !result.partial
                                && workspace_response_settled(true, result.status)
                            {
                                let content_type = result
                                    .headers
                                    .iter()
                                    .find(|(key, _)| key.eq_ignore_ascii_case("content-type"))
                                    .map(|(_, value)| value.as_str());
                                let response = mcp_service::tool_response(
                                    result.status,
                                    content_type,
                                    result.body.as_bytes(),
                                );
                                if response.media.is_none() {
                                    let error = !(200..300).contains(&response.status);
                                    let text = if error {
                                        response.service_error_text()
                                    } else {
                                        response.text
                                    };
                                    receipt = Some(answer::business(
                                        &[json!({"type":"text","text":text})],
                                        error,
                                        error.then_some(text.as_str()),
                                    ));
                                }
                            }
                            Approved
                        }
                        s => status(s),
                    }
                } else {
                    status(&row.status)
                }
            }
        };
        Ok(Resolution { decision, receipt })
    }

    async fn call(
        &self,
        lease: &mcp_programs::Lease,
        p: &runner::Prepared,
        active: runner::ActiveTime,
    ) -> Reply {
        if let Some(chat) = self.auth.chat.as_ref().filter(|c| c.guild.is_some()) {
            match crate::services::guild::worker::authorization::program_card(&self.state.db, chat)
                .await
            {
                Ok(Some(id))
                    if !p
                        .continuation
                        .as_ref()
                        .is_some_and(|pending| pending.reference == id) =>
                {
                    return Reply::Stopped(runner::Stop::WorkspaceBusy);
                }
                Err(_) => return Reply::Stopped(runner::Stop::Revoked),
                _ => (),
            }
        }
        let card = p
            .continuation
            .as_ref()
            .filter(|p| p.reason == runner::Reason::AcknowledgementRequired && !p.background)
            .map(|p| p.reference.clone());
        let args = if let Some(id) = &card {
            let mut args = p.request.args.to_json();
            args["acknowledgement_id"] = json!(id);
            args.to_string()
        } else {
            p.request.args.as_str().to_owned()
        };
        let (result, limit) = mcp_programs::dispatch(
            self.state,
            lease,
            p,
            active,
            CARD.scope(
                card,
                EXPECTED.scope(
                    p.binding.clone(),
                    program::call(
                        self.state,
                        self.auth,
                        self.session,
                        self.permit,
                        &p.request.name,
                        &args,
                    ),
                ),
            ),
        )
        .await;
        if limit && matches!(result.disposition, program::Disposition::NotSent) {
            return Reply::Stopped(runner::Stop::WaitingLimit);
        }
        if matches!(result.disposition, program::Disposition::NotSent)
            && let Some(reason) = result.stop_reason
        {
            return Reply::Stopped(match reason {
                program::StopReason::Denied => runner::Stop::Denied,
                program::StopReason::Expired => runner::Stop::Expired,
                program::StopReason::Cancelled => runner::Stop::Cancelled,
            });
        }
        let message = result.message.as_deref();
        match result.disposition {
            program::Disposition::Answer | program::Disposition::ToolError => {
                answer::business(&result.content, result.is_error, message)
            }
            program::Disposition::Failed => Reply::Failed(answer::failed(message)),
            program::Disposition::NotSent => Reply::Refused(answer::failed(message)),
            program::Disposition::Waiting(w) => {
                use crate::services::service_tool_outcome::ContinuationOwner;
                let Ok(reason) = serde_json::from_value(json!(w.reason)) else {
                    return Reply::Failed(answer::failed(None));
                };
                Reply::Wait(runner::Pending {
                    reference: w.id,
                    reason,
                    expires_ms: w.expires_at.timestamp_millis().max(0) as u64,
                    background: w.owner == ContinuationOwner::ExecutionProposal,
                })
            }
        }
    }
}

fn arguments(params: &Value) -> Value {
    let args = &params["arguments"];
    if params["name"] == NAME {
        return args.clone();
    }
    if args.get("result_query").is_some()
        || (args.get("arguments_json").is_some() && !args["arguments_json"].is_string())
    {
        return Value::Null;
    }
    if let Some(obj) = args.as_object()
        && (obj.contains_key("arguments_json") || obj.contains_key("arguments"))
        && obj.len() != 2
    {
        return Value::Null;
    }
    retry_identity::decode_arguments(args).unwrap_or(Value::Null)
}

pub(super) fn execute<'a>(
    state: &'a AppState,
    auth: &'a McpAuthContext,
    session: Option<&'a str>,
    params: &'a Value,
    permit: BillingEgressPermit,
) -> futures::future::BoxFuture<'a, Output> {
    box_tool_future(|| async move {
        if program::active() || !eligible(auth) || !programs_enabled(state, auth).await {
            return Output::error(UNAVAILABLE.0);
        }
        let input = match runner::run::parse(&arguments(params)) {
            Ok(input) => input,
            Err(out) => return out,
        };
        let Ok(services) = load_all_services_for_meta_tools(state, auth).await else {
            return Output::error(CHANGED.0);
        };
        let names = catalog(&services);
        let key_fence = match key_fence(state, auth).await {
            Ok(fence) => fence,
            Err(e) => return Output::error(e.0),
        };
        let tools = Handler {
            key_fence,
            state,
            auth,
            session,
            permit,
            services,
        };
        let mut store = mcp_programs::Store::new(state);
        let tenant = auth
            .org_agent_access
            .as_ref()
            .map_or(auth.user_id.as_str(), |a| a.owner());
        let (caller, authority, audience) = if let Some(chat) = auth.chat.as_ref() {
            let actor = chat
                .channel_guest
                .as_ref()
                .map_or(auth.user_id.as_str(), |g| g.actor.id.as_str());
            let Ok(worker) =
                crate::services::guild::worker::authorization::program_source(&state.db, chat)
                    .await
            else {
                return Output::error(CHANGED.0);
            };
            let credential = match &worker {
                Some((root, _)) => json!(["workspace", root, chat.agent_id]).to_string(),
                None => json!([auth.api_key_id, auth.api_key_credential_id]).to_string(),
            };
            let caller = store.caller(&auth.user_id, tenant, actor, &auth.user_id, &credential);
            let authority = if let Some((root, turn)) = worker {
                json!({"workspace":root,"turn":turn,"agent":chat.agent_id,"conversation":chat.conversation_id,
                "org_revision":auth.org_agent_access.as_ref().map(|a|a.eligibility_revision())})
            } else {
                json!({"key":auth.api_key_id,"version":key_fence,"agent":chat.agent_id,
            "conversation":chat.conversation_id,"turn":chat.turn_id,"task":chat.execution_task,
            "invocation":chat.invocation_id,"guest":chat.guest,"channel":chat.channel_guest,
            "org_revision":auth.org_agent_access.as_ref().map(|a|a.eligibility_revision())})
            };

            (caller, authority, Audience::Chat)
        } else {
            let Some(identity) = &auth.program_identity else {
                return Output::error(UNAVAILABLE.0);
            };
            let (credential, binding) = match identity {
                Identity::Key(_) => (
                    json!(["key", auth.api_key_id, auth.api_key_credential_id]),
                    json!(key_fence),
                ),
                Identity::Session => (json!(["person", auth.parent_session_id]), Value::Null),
                Identity::Access(c) => {
                    let key = if c.client_id.is_none() && c.act.is_none() && c.sa != Some(true) {
                        json!(["person", c.sid])
                    } else {
                        json!([
                            "access",
                            auth.oauth_client_id,
                            auth.acting_client_id,
                            c.sid,
                            c.sa
                        ])
                    };
                    (key, json!([c.protected_consent, auth.oauth_lineage, c.cnf]))
                }
            };
            let actor = auth.acting_client_id.as_deref().unwrap_or(&auth.user_id);
            let caller = store.caller(
                &auth.user_id,
                tenant,
                actor,
                &auth.user_id,
                &credential.to_string(),
            );
            let authority = json!({"audience":"external","key":auth.api_key_id,"binding":binding,
                "scope":auth.scope,"resources":auth.resource_uris,"agent":auth.assistant_agent_owner_id,
                "org_revision":auth.org_agent_access.as_ref().map(|a|a.eligibility_revision()),
                "services":[auth.allow_all_services,auth.allowed_service_ids],
                "nodes":[auth.allow_all_nodes,auth.allowed_node_ids],
                "operations":auth.assistant_operation_scopes});
            (caller, authority, Audience::External)
        };
        store.bind_access(&caller, visible(&tools.services));
        let mut journal = mcp_programs::RunJournal {
            store,
            caller,
            authority,
            audience,
        };
        let output = runner::run::Runner {
            journal: &journal,
            tools: &tools,
            clock: &runner::SystemClock,
            audience,
        }
        .execute(input, names)
        .await;
        let Ok(run_id) = output.run_id() else {
            return Output::error("storage_unavailable");
        };
        if let Some(id) = run_id {
            if let Err(failure) = tools.live().await {
                return Output::error(failure.0);
            }
            let Ok(current) = load_all_services_for_meta_tools(state, auth).await else {
                return Output::error(CHANGED.0);
            };
            journal
                .store
                .bind_access(&journal.caller, visible(&current));
            if journal.store.delivery(&journal.caller, &id).await.is_err() {
                return Output::error(CHANGED.0);
            }
        }
        output
    })
}

pub(super) fn definition() -> mcp_service::McpToolDefinition {
    mcp_service::McpToolDefinition {
        name: NAME.into(),
        description: runner::discovery::DESCRIPTION.into(),
        input_schema: runner::discovery::schema(),
    }
}

pub(super) fn listing() -> Value {
    let tool = definition();
    json!({"name":tool.name,"description":tool.description,"inputSchema":tool.input_schema,
        "title":"Run a program","annotations":runner::discovery::annotations()})
}
