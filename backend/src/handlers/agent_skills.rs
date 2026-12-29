//! HTTP/native adapters for agent guidance. Person-bound Ornn egress uses the normal proxy.
use crate::{
    AppState,
    errors::{AppError, AppResult, skill_read::SkillReadReason},
    mw::auth::AuthUser,
    services::{
        agent_skill_preload as preload,
        agent_skill_service::{
            self as skills, OrnnCode, OrnnLocalRefusal, OrnnOutcome, OrnnReader,
        },
        assistant_acknowledgement_service::{self as acks, ChatAuthority},
        assistant_system_skills_service as system, assistant_team_service as team,
        proxy_destination::INTERNAL_CALLER,
    },
};

use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Path, Query, State},
    http::{self, Request},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) use crate::services::agent_skill_service::OrnnSkillRead;

use crate::services::channel_guest_access::skills as guest_skills;

pub(crate) const GUEST_TOOL_NAME: &str = "nyxid__skill_read";

pub(crate) async fn guest_tool_definition(
    state: &AppState,
    chat: &ChatAuthority,
) -> Option<crate::services::mcp_service::McpToolDefinition> {
    let agent = guest_skills::visible_agent(&state.db, chat).await.ok()?;
    if agent.skills.is_empty() {
        return None;
    }
    Some(crate::services::mcp_service::McpToolDefinition {
        name: GUEST_TOOL_NAME.into(),
        description: crate::services::assistant_team_tools::description("skill_read").into(),
        input_schema: crate::services::assistant_team_tools::skill_read_schema(true),
    })
}

pub(crate) async fn get_guest_skills(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(bot): Path<String>,
) -> AppResult<Json<guest_skills::Inventory>> {
    require_skill_maintainer_session(&auth)?;
    Ok(Json(
        guest_skills::get(&state.db, &auth.user_id.to_string(), &bot).await?,
    ))
}

pub(crate) async fn set_guest_skills(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(bot): Path<String>,
    Json(input): Json<guest_skills::Update>,
) -> AppResult<Json<guest_skills::Inventory>> {
    require_skill_maintainer_session(&auth)?;
    let actor = crate::services::audit_service::AuditActor::from_auth_user(&auth);
    Ok(Json(guest_skills::set(&state, &actor, &bot, input).await?))
}

fn require_skill_maintainer_session(auth: &AuthUser) -> AppResult<()> {
    super::login_client_context::require_first_party_human(auth)
}

pub(crate) async fn read_guest_declaration(
    state: &AppState,
    actor: &str,
    bot_id: &str,
    skills_revision: i64,
    skill_id: &str,
) -> AppResult<Value> {
    let (binding, agent) = guest_skills::maintainer_binding(&state.db, actor, bot_id).await?;
    let pin = guest_skills::exact_pin(&agent, skills_revision, skill_id)
        .ok_or(AppError::SkillRead(SkillReadReason::SkillNotBound))?;
    let service = state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .find_one(mongodb::bson::doc! {"slug":"ornn-api","is_active":true})
        .await?
        .ok_or(AppError::SkillRead(
            SkillReadReason::OwnerConnectionUnavailable,
        ))?;
    let path = format!(
        "/api/v1/skills/{}/versions/{}/download",
        pin.skill_id, pin.version
    );
    let standing =
        guest_skills::standing_approved(&state.db, actor, bot_id, &agent, skill_id).await?;
    let descriptor =
        crate::services::operation_descriptor::build_http_descriptor("GET", &path, None);
    if !matches!(
        crate::services::approval_service::evaluate_channel_skill_read(
            &state.db,
            actor,
            &agent.user_id,
            &service.id,
            &descriptor,
            bot_id,
            standing,
        )
        .await?,
        crate::services::approval_service::ApprovalOutcome::Allowed { .. },
    ) {
        return Err(AppError::Forbidden(
            "The attached skill read requires approval".into(),
        ));
    }
    let reader = Reader {
        state,
        person: actor,
        thread_key: None,
        scopes: Some(&agent.operation_scopes),
        chat: None,
    };
    let files = skills::pinned_files(&reader.bound_skill(&agent), pin).await?;
    let (live_binding, live) = guest_skills::maintainer_binding(&state.db, actor, bot_id).await?;
    if live_binding.id != binding.id
        || live.id != agent.id
        || guest_skills::exact_pin(&live, skills_revision, skill_id) != Some(pin)
    {
        return Err(AppError::SkillRead(SkillReadReason::SkillNotBound));
    }
    let bytes = files
        .get("nyxid-guest-access.json")
        .filter(|file| file.len() <= 16 * 1024)
        .ok_or_else(|| {
            AppError::ValidationError("Missing or oversized nyxid-guest-access.json".into())
        })?;
    serde_json::from_slice(bytes)
        .map_err(|_| AppError::ValidationError("Invalid nyxid-guest-access.json".into()))
}

pub(crate) async fn guest_skill_lookup(
    State(state): State<AppState>,
    request: Request<Body>,
) -> AppResult<Json<guest_skills::BotAuthorization>> {
    let token = request
        .headers()
        .get(http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|_| request.method() == http::Method::GET)
        .ok_or_else(|| AppError::Unauthorized("The Ornn bot capability is required".into()))?;
    Ok(Json(guest_skills::lookup(&state, token).await?))
}

struct GuestSkillReader<'a> {
    state: &'a AppState,
    chat: &'a ChatAuthority,
    root_id: &'a str,
}

#[async_trait::async_trait]
impl OrnnReader for GuestSkillReader<'_> {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        let permit = guest_skills::authorize(&self.state.db, self.chat, self.root_id, path).await?;
        let service = self
            .state
            .db
            .collection::<crate::models::downstream_service::DownstreamService>(
                crate::models::downstream_service::COLLECTION_NAME,
            )
            .find_one(mongodb::bson::doc! {"slug":"ornn-api","is_active":true})
            .await?
            .ok_or(AppError::SkillRead(
                SkillReadReason::OwnerConnectionUnavailable,
            ))?;
        let response = INTERNAL_CALLER
            .scope(
                "ornn-channel-skill",
                Box::pin(super::proxy::channel_guest_skill_download(
                    self.state,
                    service.clone(),
                    permit.clone(),
                )),
            )
            .await?;
        let status = response.status().as_u16();
        if matches!(status, 401 | 403 | 404) {
            return Err(AppError::SkillRead(SkillReadReason::OrnnPrincipalDenied));
        }
        if !response.status().is_success() {
            return Err(AppError::OAuthAuthorityUnavailable);
        }
        let bytes = to_bytes(response.into_body(), skills::MAX_ARCHIVE)
            .await
            .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
        permit.revalidate(&self.state.db).await?;
        guest_skills::revalidate_catalog(&self.state.db, &service).await?;
        permit.require_approved(&self.state.db, &service.id).await?;
        Ok(bytes.to_vec())
    }
}

pub(crate) async fn guest_tool(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> AppResult<Value> {
    crate::services::assistant_team_tools::validate_against(
        "skill_read",
        args,
        &crate::services::assistant_team_tools::skill_read_schema(true),
    )?;
    let agent = guest_skills::visible_agent(&state.db, chat).await?;
    let root = arg(args, "skill");
    if !agent.skills.iter().any(|pin| pin.skill_id == root) {
        audit_skill_read_refusal(state, &chat.user_id, "skill_not_bound");
        return Err(AppError::SkillRead(SkillReadReason::SkillNotBound));
    }
    let outline = args["section"].as_str() == Some("outline");
    if outline && !crate::services::skill_outline::enabled(&state.db, &chat.user_id).await? {
        return Err(AppError::Forbidden("Skill outlines are not enabled".into()));
    }
    let reader = GuestSkillReader {
        state,
        chat,
        root_id: root,
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        Box::pin(read_attached(&reader, &agent, args, outline)),
    )
    .await
    .map_err(|_| AppError::OAuthAuthorityUnavailable)?
}

/// Identity assertion for catalog/search/authoring reads. It retains the
/// historical signed-person requirement without granting the bound-pin
/// connection exception carried by `OrnnSkillRead`.
#[derive(Clone)]
pub(crate) struct OrnnIdentityRead;
/// Only the org skill adapter may forward its purpose-limited lookup bearer.
#[derive(Clone, Copy)]
pub(crate) struct OrnnOrgRead;
#[derive(Clone, Copy)]
pub(crate) struct OrnnSkillPublication;
/// Optional card metadata and format checks must not leave a service approval behind.
#[derive(Clone, Copy)]
pub(crate) struct OrnnSkillPreflight;
#[derive(Clone)]
pub(crate) struct Reader<'a> {
    pub(crate) state: &'a AppState,
    pub(crate) person: &'a str,
    pub(crate) thread_key: Option<&'a str>,
    pub(crate) scopes: Option<&'a crate::models::agent_operation_scope::OperationScopes>,
    pub(crate) chat: Option<std::sync::Arc<ChatAuthority>>,
}

/// A proposal owner's signed identity (no chat key), for admin-initiated
/// maintenance reads of that owner's private skills. Callers return only
/// identifiers and decision codes to the admin.
pub(crate) struct OwnerReader {
    state: AppState,
    person: String,
}

pub(crate) fn transfer_pins<'a>(
    state: &'a AppState,
    agent: &'a crate::models::assistant_agent::AssistantAgent,
    person: &'a str,
) -> futures::future::BoxFuture<'a, Vec<crate::services::ownership_transfer_service::specialist::Pin>>
{
    Box::pin(async move {
        let owner = OwnerReader::new(state, person);
        let reader = owner.reader();
        let scoped = AgentOwnerReader {
            bound_downloads: false,
            reader: &reader,
            agent,
        };
        crate::services::ownership_transfer_service::specialist::pins(agent, Some(&scoped)).await
    })
}

impl OwnerReader {
    pub(crate) fn new(state: &AppState, person: &str) -> Self {
        Self {
            state: state.clone(),
            person: person.to_owned(),
        }
    }

    fn reader(&self) -> Reader<'_> {
        Reader {
            state: &self.state,
            person: &self.person,
            thread_key: None,
            scopes: None,
            chat: None,
        }
    }
}

#[async_trait::async_trait]
impl OrnnReader for OwnerReader {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        self.reader().get(path).await
    }

    async fn classified(&self, method: http::Method, path: &str, body: Vec<u8>) -> OrnnOutcome {
        if method != http::Method::GET {
            return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::OperationNotAllowed);
        }
        self.reader().classified(method, path, body).await
    }
}

#[derive(Clone)]
enum PublicationRequest {
    CardLabel,
    ReviewedVersion,
    Upload(skills::PublicationDispatch),
}

struct OrnnFetch<'a> {
    state: &'a AppState,
    person: &'a str,
    path: &'a str,
    thread_key: Option<String>,
    scopes: crate::models::agent_operation_scope::OperationScopes,
    chat: Option<std::sync::Arc<ChatAuthority>>,
    method: http::Method,
    body: Body,
    publication_request: Option<PublicationRequest>,
    bound_skill_read: Option<BoundDownload>,
    owner_access: Option<(
        std::sync::Arc<crate::services::org_agent_service::RequestAccess>,
        crate::models::assistant_agent::AssistantAgent,
    )>,
}

/// Optional labels keep the calling thread's key, scopes and approval policy.
struct CardReader<'a>(&'a Reader<'a>);

#[async_trait::async_trait]
impl skills::OrnnReader for CardReader<'_> {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        self.0
            .classified_request(
                http::Method::GET,
                path,
                Vec::new(),
                None,
                None,
                Some(PublicationRequest::CardLabel),
            )
            .await
            .into_app_result()
    }
}

#[async_trait::async_trait]
impl skills::OrnnReader for Reader<'_> {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        self.classified_request(http::Method::GET, path, Vec::new(), None, None, None)
            .await
            .into_app_result()
    }

    async fn request(&self, method: http::Method, path: &str, body: Vec<u8>) -> AppResult<Vec<u8>> {
        self.classified_request(method, path, body, None, None, None)
            .await
            .into_app_result()
    }

    async fn classified(&self, method: http::Method, path: &str, body: Vec<u8>) -> OrnnOutcome {
        self.classified_request(method, path, body, None, None, None)
            .await
    }

    async fn version_by_name(&self, name: &str, version: &str, as_owner: bool) -> OrnnOutcome {
        let Some(path) = skills::publication_version_path(name, version) else {
            return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::InvalidPath);
        };
        self.for_publication(as_owner)
            .classified_request(
                http::Method::GET,
                &path,
                Vec::new(),
                None,
                None,
                Some(PublicationRequest::ReviewedVersion),
            )
            .await
    }

    async fn publish(
        &self,
        method: http::Method,
        path: &str,
        body: Vec<u8>,
        dispatch: skills::PublicationDispatch,
        as_owner: bool,
    ) -> OrnnOutcome {
        self.for_publication(as_owner)
            .classified_request(
                method,
                path,
                body,
                None,
                None,
                Some(PublicationRequest::Upload(dispatch)),
            )
            .await
    }

    async fn classified_as_owner(
        &self,
        method: http::Method,
        path: &str,
        body: Vec<u8>,
    ) -> OrnnOutcome {
        self.for_publication(true)
            .classified_request(method, path, body, None, None, None)
            .await
    }
}

impl Reader<'_> {
    fn for_publication(&self, as_owner: bool) -> Reader<'_> {
        if !as_owner {
            return self.clone();
        }
        Reader {
            state: self.state,
            person: self.person,
            thread_key: None,
            scopes: None,
            chat: None,
        }
    }

    fn bound_skill<'a>(
        &'a self,
        agent: &'a crate::models::assistant_agent::AssistantAgent,
    ) -> BoundSkillReader<'a> {
        BoundSkillReader {
            reader: self,
            agent,
            root: None,
            skillset: None,
            acknowledgement_id: None,
        }
    }

    async fn classified_request(
        &self,
        method: http::Method,
        path: &str,
        body: Vec<u8>,
        bound_skill_read: Option<BoundDownload>,
        owner_access: Option<(
            std::sync::Arc<crate::services::org_agent_service::RequestAccess>,
            crate::models::assistant_agent::AssistantAgent,
        )>,
        publication_request: Option<PublicationRequest>,
    ) -> OrnnOutcome {
        // A proxy request is a substantial state machine. Poll it as its own
        // task so nested native MCP dispatch does not accumulate its debug
        // stack frames. Cancellation/timeout must also cancel that task.
        let state = self.state.clone();
        let person = self.person.to_owned();
        let path = path.to_owned();
        let thread_key = self.thread_key.map(str::to_owned);
        let scopes = self.scopes.cloned().unwrap_or_default();
        let chat = self.chat.clone();
        let dispatch = match &publication_request {
            Some(PublicationRequest::Upload(dispatch)) => Some(dispatch.clone()),
            _ => None,
        };
        let mut task = tokio_util::task::AbortOnDropHandle::new(
            crate::services::shutdown::process().spawn(async move {
                Box::pin(fetch_ornn_classified(OrnnFetch {
                    state: &state,
                    person: &person,
                    path: &path,
                    thread_key,
                    scopes,
                    chat,
                    method,
                    body: Body::from(body),
                    bound_skill_read,
                    owner_access,
                    publication_request,
                }))
                .await
            }),
        );
        let outcome =
            match tokio::time::timeout(std::time::Duration::from_secs(30), &mut task).await {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(_)) => OrnnOutcome::Uncertain,
                Err(_) => {
                    task.abort();
                    // A task polling on another thread can still reach the transport
                    // until cancellation finishes. Only then can we certify no send.
                    let _ = task.await;
                    OrnnOutcome::Uncertain
                }
            };
        if dispatch.is_some_and(|dispatch| !dispatch.may_have_sent()) {
            OrnnOutcome::LocalError(AppError::Conflict(
                "NyxID refused publication before dispatch".into(),
            ))
        } else {
            outcome
        }
    }
}

/// Attached previews and bound downloads share an organization connection
/// scope. The actor remains the signed Ornn principal; an organization is never
/// substituted as the JWT subject and personal/shared readers keep their lane.
struct AgentOwnerReader<'a> {
    bound_downloads: bool,
    reader: &'a Reader<'a>,
    agent: &'a crate::models::assistant_agent::AssistantAgent,
}

impl AgentOwnerReader<'_> {
    async fn fetch(
        &self,
        method: http::Method,
        path: &str,
        body: Vec<u8>,
        bound: Option<BoundDownload>,
    ) -> OrnnOutcome {
        let access = match crate::services::org_agent_service::resolve_agent_access(
            &self.reader.state.db,
            self.reader.person,
            self.agent,
        )
        .await
        {
            Ok(access) => access.filter(|access| access.shared().is_none()),
            Err(error) => return OrnnOutcome::LocalError(error),
        };
        // A channel snapshot also carries its delegated-resource intersection.
        let access = access.map(|access| {
            self.reader
                .chat
                .as_ref()
                .and_then(|chat| chat.org_agent_access.as_ref())
                .filter(|snapshot| snapshot.channel().is_some())
                .cloned()
                .unwrap_or(access)
        });
        self.reader
            .classified_request(
                method,
                path,
                body,
                bound,
                access.map(|access| (access, self.agent.clone())),
                None,
            )
            .await
    }
}

#[async_trait::async_trait]
impl OrnnReader for AgentOwnerReader<'_> {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        if self.bound_downloads && path.ends_with("/download") {
            return BoundSkillReader {
                reader: self.reader,
                agent: self.agent,
                root: None,
                skillset: None,
                acknowledgement_id: None,
            }
            .get(path)
            .await;
        }
        self.fetch(http::Method::GET, path, Vec::new(), None)
            .await
            .into_skill_read_result()
    }
}

struct BoundDownload {
    binding: OrnnSkillRead,
    acknowledgement_id: Option<http::HeaderValue>,
}

impl BoundDownload {
    fn skillset(agent: &str, reference: crate::models::ornn_skillset::SkillsetReference) -> Self {
        Self {
            binding: OrnnSkillRead::skillset(agent, reference),
            acknowledgement_id: None,
        }
    }
}

/// Reader used only after `agent_skill_service::read` has resolved and
/// validated the agent's exact attached pin. The marker is intentionally
/// separate from `Reader` so catalog search, version previews and publication
/// never receive the bound-skill grant exception.
struct BoundSkillReader<'a> {
    reader: &'a Reader<'a>,
    agent: &'a crate::models::assistant_agent::AssistantAgent,
    root: Option<&'a crate::models::catalog_skill_revision::SkillReference>,
    skillset: Option<&'a crate::models::ornn_skillset::SkillsetReference>,
    acknowledgement_id: Option<http::HeaderValue>,
}

#[async_trait::async_trait]
impl skills::OrnnReader for BoundSkillReader<'_> {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        let outcome = self.classified(http::Method::GET, path, Vec::new()).await;
        if self.skillset.is_some() {
            crate::services::agent_skillset_service::read_result(outcome)
        } else {
            outcome.into_skill_read_result()
        }
    }

    async fn request(&self, method: http::Method, path: &str, body: Vec<u8>) -> AppResult<Vec<u8>> {
        self.classified(method, path, body)
            .await
            .into_skill_read_result()
    }

    async fn classified(&self, method: http::Method, path: &str, body: Vec<u8>) -> OrnnOutcome {
        if method != http::Method::GET || !body.is_empty() {
            return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::OperationNotAllowed);
        }
        if let Some(reference) = self.skillset {
            let (route, query) = path
                .split_once('?')
                .map_or((path, None), |(route, query)| (route, Some(query)));
            if !crate::services::agent_skillset_service::allows(
                reference,
                method.as_str(),
                route,
                query,
            ) {
                return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::OperationNotAllowed);
            }
            return AgentOwnerReader {
                bound_downloads: true,
                reader: self.reader,
                agent: self.agent,
            }
            .fetch(
                method,
                path,
                body,
                Some(BoundDownload::skillset(&self.agent.id, reference.clone())),
            )
            .await;
        }
        let root = if let Some(root) = self.root {
            if !system::allows_download(root, path) {
                return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::OperationNotAllowed);
            }
            root.clone()
        } else if let Some(root) = system::download_root(self.agent, path) {
            root.clone()
        } else {
            let system = match system::for_person(
                &self.reader.state.db,
                self.reader.person,
                self.reader.chat.as_ref().is_some_and(|chat| chat.guest),
            )
            .await
            {
                Ok(system) => system,
                Err(error) => return OrnnOutcome::LocalError(error),
            };
            let view = system::read_view(self.agent, system.as_ref());
            let Some(root) = system::download_root(&view, path) else {
                audit_skill_read_refusal(self.reader.state, self.reader.person, "skill_not_bound");
                return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::OperationNotAllowed);
            };
            root.clone()
        };
        let download = BoundDownload {
            binding: OrnnSkillRead::new(&self.agent.id, root),
            acknowledgement_id: self.acknowledgement_id.clone(),
        };
        AgentOwnerReader {
            bound_downloads: true,
            reader: self.reader,
            agent: self.agent,
        }
        .fetch(method, path, body, Some(download))
        .await
    }

    async fn classified_as_owner(
        &self,
        method: http::Method,
        path: &str,
        body: Vec<u8>,
    ) -> OrnnOutcome {
        self.classified(method, path, body).await
    }
}

async fn fetch_ornn_classified(request: OrnnFetch<'_>) -> OrnnOutcome {
    let OrnnFetch {
        state,
        person,
        path,
        thread_key,
        scopes,
        chat,
        method,
        body,
        bound_skill_read,
        owner_access,
        publication_request,
    } = request;
    let skill_binding = bound_skill_read;
    let bound_skill_read = skill_binding.is_some();
    let publication = method != http::Method::GET;
    let reviewed_version = matches!(
        publication_request,
        Some(PublicationRequest::ReviewedVersion)
    );
    if !ornn_operation_allowed(&method, path, publication, reviewed_version) {
        if bound_skill_read {
            audit_skill_read_refusal(state, person, "operation_restriction");
        }
        return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::OperationNotAllowed);
    }
    // Fixed catalog selection; no caller-supplied destination, method or headers.
    let service = match state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .find_one(mongodb::bson::doc! {"slug":"ornn-api","is_active":true})
        .await
    {
        Ok(Some(service)) => service,
        Ok(None) => {
            if bound_skill_read {
                audit_skill_read_refusal(state, person, "service_unavailable");
            }
            return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::ServiceUnavailable);
        }
        Err(error) => return OrnnOutcome::LocalError(error.into()),
    };
    let mut auth = match super::assistant_team::owner_auth(person) {
        Ok(auth) => auth,
        Err(error) => return OrnnOutcome::LocalError(error),
    };
    if let Some(key) = thread_key {
        // Native reads are agent requests, never browser-session bypasses of
        // approval policy. The key also binds live scope/guest/automation checks.
        // Authority here is limited to the adapter's fixed Ornn reads; runtime
        // package reads have already resolved an attached pin for this agent.
        auth.auth_method = crate::mw::auth::AuthMethod::ApiKey;
        auth.scope = "proxy".into();
        auth.api_key_id = Some(key);
    }
    auth.assistant_operation_scopes = scopes;
    auth.assistant_turn_fence = chat.as_ref().map(|chat| Box::new(chat.turn_fence()));
    auth.assistant_chat = chat;
    let via = if let Some((access, agent)) = owner_access {
        let connection = match crate::services::agent_skill_org_access::connection(
            &state.db,
            &access,
            &service.id,
        )
        .await
        {
            Ok(connection) => connection,
            Err(error) => {
                if bound_skill_read && matches!(error, AppError::SkillRead(_)) {
                    audit_skill_read_refusal(state, person, "owner_connection_unavailable");
                }
                return OrnnOutcome::LocalError(error);
            }
        };
        let token = match crate::services::agent_skill_org_access::issue(
            state,
            person,
            &agent,
            &connection,
            auth.assistant_chat.as_deref(),
        ) {
            Ok(token) => token,
            Err(error) => return OrnnOutcome::LocalError(error),
        };
        auth.assistant_agent_owner_id = Some(access.owner().to_owned());
        auth.org_agent_access = Some(access);
        Some((connection, token))
    } else {
        None
    };
    let uri = match &via {
        Some((connection, _)) => format!(
            "/api/v1/proxy/{}{path}{}_nyxid_via={connection}",
            service.id,
            if path.contains('?') { "&" } else { "?" }
        ),
        None => format!("/api/v1/proxy/{}{path}", service.id),
    };
    let Ok(mut request) = Request::builder().method(method).uri(uri).body(body) else {
        return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::InvalidPath);
    };
    if let Some((_, token)) = &via {
        let authorization = zeroize::Zeroizing::new(format!("Bearer {}", token.as_str()));
        let Ok(mut header) = http::HeaderValue::from_str(&authorization) else {
            return OrnnOutcome::LocalError(AppError::Internal(
                "Invalid Ornn lookup capability".into(),
            ));
        };
        header.set_sensitive(true);
        request
            .headers_mut()
            .insert(http::header::AUTHORIZATION, header);
        request.extensions_mut().insert(OrnnOrgRead);
    }
    if publication {
        request.headers_mut().insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/zip"),
        );
    }
    request
        .extensions_mut()
        .insert(super::assistant_nyxagent::SERVER_TURN_POLICY);
    request.extensions_mut().insert(OrnnIdentityRead);
    if let Some(download) = skill_binding {
        // The proxy removes this control header and checks the exact action.
        // Without it the gate resolves the server-validated continuation.
        if let Some(id) = download.acknowledgement_id {
            request
                .headers_mut()
                .insert(crate::services::assistant_service_execution::ACK_HEADER, id);
        }
        request.extensions_mut().insert(download.binding);
    }
    if matches!(publication_request, Some(PublicationRequest::CardLabel)) {
        request.extensions_mut().insert(OrnnSkillPreflight);
    }
    if publication {
        request.extensions_mut().insert(OrnnSkillPublication);
        if path.split('?').next() == Some("/api/v1/skill-format/validate") {
            request.extensions_mut().insert(OrnnSkillPreflight);
        }
    }
    let reviewed_write = matches!(publication_request, Some(PublicationRequest::Upload(_)));
    if let Some(PublicationRequest::Upload(dispatch)) = publication_request {
        request.extensions_mut().insert(dispatch);
    }
    let mut slug = String::new();
    let proxy_request = Box::pin(super::proxy::proxy_request_inner(
        state,
        &auth,
        &service.id,
        path.split('?').next().unwrap_or(path),
        request,
        &mut slug,
    ));
    let response = match INTERNAL_CALLER
        .scope("agent_skill_ornn", proxy_request)
        .await
    {
        Ok(response) => response,
        // The caller separately proves a refusal while the fence is still available.
        Err(_) if reviewed_write => return OrnnOutcome::ProxyError,
        Err(AppError::AssistantActionRefusal(refusal)) => {
            if bound_skill_read {
                let reason = if refusal["error"] == "acknowledgement_required" {
                    "acknowledgement_required"
                } else {
                    "policy_refused"
                };
                audit_skill_read_refusal(state, person, reason);
            }
            return OrnnOutcome::LocalError(AppError::AssistantActionRefusal(refusal));
        }
        Err(error @ AppError::SkillRead(_)) => return OrnnOutcome::LocalError(error),
        Err(AppError::CredentialUnavailable(_) | AppError::NotFound(_)) if via.is_some() => {
            return OrnnOutcome::LocalError(AppError::SkillRead(
                SkillReadReason::OwnerConnectionUnavailable,
            ));
        }
        Err(AppError::ApiKeyScopeForbidden(message)) => {
            if bound_skill_read {
                let reason = if message.to_ascii_lowercase().contains("operation") {
                    "operation_restriction"
                } else {
                    "grant_refused"
                };
                audit_skill_read_refusal(state, person, reason);
            }
            return OrnnOutcome::LocalRefusal(OrnnLocalRefusal::ScopeForbidden(message));
        }
        Err(AppError::Forbidden(_) | AppError::Unauthorized(_)) => {
            if bound_skill_read {
                audit_skill_read_refusal(state, person, "grant_refused");
            }
            return OrnnOutcome::ProxyError;
        }
        Err(_) => {
            if bound_skill_read {
                audit_skill_read_refusal(state, person, "proxy_error");
            }
            return OrnnOutcome::ProxyError;
        }
    };
    if !response.status().is_success() {
        let status = response.status().as_u16();
        if bound_skill_read {
            audit_skill_read_refusal(
                state,
                person,
                if matches!(status, 401 | 403) {
                    "grant_refused"
                } else {
                    "upstream_error"
                },
            );
        }
        // The status is complete once headers arrive. The problem body is
        // bounded in size and time; a slow or oversized body yields `Unknown`.
        let body = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            to_bytes(response.into_body(), 16 * 1024),
        )
        .await
        .ok()
        .and_then(Result::ok);
        let (code, rules) = body
            .as_deref()
            .map_or((OrnnCode::Unknown, Vec::new()), |bytes| {
                (
                    OrnnCode::from_problem_body(bytes),
                    skills::parse_validation_rules(bytes),
                )
            });
        return OrnnOutcome::Response {
            status,
            code,
            rules,
        };
    }
    match to_bytes(response.into_body(), skills::MAX_ARCHIVE).await {
        Ok(bytes) => OrnnOutcome::Ok(bytes.to_vec()),
        Err(_) => OrnnOutcome::Interrupted,
    }
}

fn audit_skill_read_refusal(state: &AppState, person: &str, reason: &'static str) {
    crate::services::audit_service::log_async(
        state.db.clone(),
        Some(person.to_owned()),
        "assistant_skill_read_refused".into(),
        Some(json!({"reason": reason})),
        None,
        None,
        None,
        None,
    );
}

/// Ornn routes that publish skill content without NyxID's review: create
/// (`POST /skills`, `POST /skills/pull`), new versions (`PUT /skills/{id}`,
/// `POST /skills/{id}/refresh`) and source relinking (`PUT /skills/{id}/source`).
pub(crate) fn raw_skill_publication(method: &http::Method, path: &str) -> bool {
    let route = path.split('?').next().unwrap_or(path).trim_matches('/');
    let segments: Vec<_> = route.split('/').collect();
    match segments.as_slice() {
        ["api", "v1", "skills"] | ["api", "v1", "skills", "pull"] => method == http::Method::POST,
        ["api", "v1", "skills", id] => method == http::Method::PUT && !id.is_empty(),
        ["api", "v1", "skills", id, "refresh"] => method == http::Method::POST && !id.is_empty(),
        ["api", "v1", "skills", id, "source"] => method == http::Method::PUT && !id.is_empty(),
        _ => false,
    }
}

/// The learning publisher is deliberately narrower than the general Ornn
/// catalog adapter.  A proposal can validate/create (or update) a private
/// package and then read back the exact metadata needed for integrity and
/// reconciliation; it cannot invoke sharing, permissions, deletion, or an
/// arbitrary Ornn route.
fn ornn_operation_allowed(
    method: &http::Method,
    path: &str,
    publication: bool,
    reviewed_version: bool,
) -> bool {
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let segments: Vec<_> = route.trim_start_matches('/').split('/').collect();
    if method == http::Method::GET {
        let version_query = query.starts_with("version=") && !query.contains('&');
        let search_query = route == "/api/v1/skill-search"
            && query
                .split('&')
                .filter(|part| !part.is_empty())
                .all(|part| {
                    matches!(
                        part.split_once('=').map(|(key, _)| key).unwrap_or(part),
                        "scope" | "mode" | "pageSize" | "page" | "q"
                    )
                });
        let skillset_read = segments.len() >= 4
            && segments[0] == "api"
            && segments[1] == "v1"
            && segments[2] == "skillsets"
            && segments[3].parse::<uuid::Uuid>().is_ok()
            && ((segments.len() == 4 && version_query)
                || (segments.len() == 5 && segments[4] == "closure" && version_query));
        return skillset_read
            || search_query
            || (segments.len() == 4
                && segments[0] == "api"
                && segments[1] == "v1"
                && segments[2] == "skills"
                && (segments[3].parse::<uuid::Uuid>().is_ok()
                    || (reviewed_version
                        && query
                            .strip_prefix("version=")
                            .and_then(|version| {
                                skills::publication_version_path(segments[3], version)
                            })
                            .as_deref()
                            == Some(path)))
                && version_query)
            || (segments.len() == 5
                && segments[0] == "api"
                && segments[1] == "v1"
                && segments[2] == "skills"
                && segments[3].parse::<uuid::Uuid>().is_ok()
                && ((segments[4] == "versions" && query.is_empty())
                    || (segments[4] == "closure" && version_query)))
            || (segments.len() == 7
                && segments[0] == "api"
                && segments[1] == "v1"
                && segments[2] == "skills"
                && segments[3].parse::<uuid::Uuid>().is_ok()
                && segments[4] == "versions"
                && !segments[5].is_empty()
                && segments[6] == "download"
                && query.is_empty());
    }
    publication
        && ((method == http::Method::POST
            && matches!(route, "/api/v1/skill-format/validate" | "/api/v1/skills"))
            || (method == http::Method::PUT
                && segments.len() == 4
                && segments[0] == "api"
                && segments[1] == "v1"
                && segments[2] == "skills"
                && segments[3].parse::<uuid::Uuid>().is_ok()))
}

#[derive(Deserialize)]
pub struct CatalogQuery {
    #[serde(default)]
    q: String,
    #[serde(default = "first_page")]
    page: u32,
    skill: Option<String>,
    version: Option<String>,
}
fn first_page() -> u32 {
    1
}
pub async fn catalog(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<CatalogQuery>,
) -> AppResult<Json<Value>> {
    let owner = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &owner).await?;
    let reader = Reader {
        state: &state,
        person: &owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let value = match (query.skill, query.version) {
        (Some(id), Some(version)) => {
            let preview = skills::preview(&reader, &id, &version).await?;
            // `assistant:skill-runs` adds the parsed outline and the author; a
            // failed flag lookup keeps today's response.
            if Box::pin(crate::services::skill_outline::enabled(&state.db, &owner))
                .await
                .unwrap_or(false)
            {
                let publisher = Box::pin(skills::publisher_kind(&state.db, &preview)).await;
                skills::catalog_preview(&preview, publisher)
            } else {
                json!(preview)
            }
        }
        (Some(id), None) => skills::versions(&reader, &id, query.page).await?,
        (None, _) => skills::search(&reader, &query.q, query.page).await?,
    };
    Ok(Json(value))
}
pub async fn get(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<skills::SkillsResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &owner).await?;
    Ok(Json(
        system::response(
            &state.db,
            &owner,
            team::agent(&state.db, &owner, &id).await?,
        )
        .await?,
    ))
}

pub async fn remove_skillsets(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(input): Json<crate::services::agent_skillset_service::Selection>,
) -> AppResult<Json<skills::SkillsResponse>> {
    require_skill_maintainer_session(&auth)?;
    let owner = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &owner).await?;
    let agent = team::agent(&state.db, &owner, &id).await?;
    crate::services::org_agent_service::require_maintain(&state.db, &owner, &agent).await?;
    let actor = crate::services::audit_service::AuditActor::from_auth_user(&auth);
    crate::services::agent_skillset_service::remove(&state.db, &actor, agent, input).await?;
    Ok(Json(
        system::response(
            &state.db,
            &owner,
            team::agent(&state.db, &owner, &id).await?,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewQuery {
    setup: Option<String>,
    conversation: Option<String>,
}

pub async fn template_overview(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(slug): Path<String>,
    Query(query): Query<OverviewQuery>,
) -> AppResult<Json<Value>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &owner).await?;
    tokio::time::timeout(
        crate::services::agent_skillset_service::DEADLINE,
        template_overview_inner(&state, &owner, &slug, query),
    )
    .await
    .map_err(|_| AppError::ServicePoolInfrastructureUnavailable)?
    .map(Json)
}

fn template_publisher_value(
    author: Option<&skills::OrnnAuthor>,
    publisher: Option<skills::PublisherKind>,
) -> Value {
    match publisher {
        Some(skills::PublisherKind::Organization | skills::PublisherKind::ServiceAccount) => {
            skills::publisher_value(author, publisher)
        }
        Some(skills::PublisherKind::Person) | None => Value::Null,
    }
}

async fn template_overview_inner(
    state: &AppState,
    owner: &str,
    slug: &str,
    query: OverviewQuery,
) -> AppResult<Value> {
    use crate::{
        models::{
            assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
            assistant_conversation::{AssistantConversation, GallerySkillState},
        },
        services::{
            agent_skillset_service as sets, assistant_nyxagent as engine,
            assistant_skill_templates as gallery,
        },
    };
    use mongodb::bson::doc;
    let explicit = query.conversation.is_some();
    let row = if let Some(id) = query.conversation {
        Some(
            engine::get_public(&state.db, owner, &id)
                .await
                .map_err(|error| {
                    if matches!(error, AppError::NotFound(_)) {
                        AppError::SkillRead(SkillReadReason::SkillNotBound)
                    } else {
                        error
                    }
                })?,
        )
    } else if let Some(setup) = query.setup {
        let id = gallery::conversation_id(owner, slug, &setup)?;
        match engine::get_public(&state.db, owner, &id).await {
            Ok(row) => Some(row),
            Err(AppError::NotFound(_)) => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    if (explicit || row.is_some())
        && !row.as_ref().is_some_and(|row| match gallery::launch(row) {
            Some(gallery::GalleryLaunch::Skill(v)) => v.slug == slug,
            Some(gallery::GalleryLaunch::Skillset(v)) => v.slug == slug,
            None => false,
        })
    {
        return Err(AppError::SkillRead(SkillReadReason::SkillNotBound));
    }
    // Saved launches are authoritative for their own pin, even after a slug is
    // retired or rebound. A first-launch overview uses the shared eligibility rule.
    let template = if row.is_none() {
        Some(gallery::get(&state.db, slug).await?)
    } else {
        None
    };
    let title = match row.as_ref().and_then(gallery::launch) {
        Some(gallery::GalleryLaunch::Skill(launch)) => launch.reference.name.clone(),
        Some(gallery::GalleryLaunch::Skillset(launch)) => launch.reference.name.clone(),
        None => template.as_ref().unwrap().title.clone(),
    };
    let binding_revision = template.as_ref().map(|template| template.binding_revision);
    let agent = state
        .db
        .collection::<AssistantAgent>(AGENTS)
        .find_one(doc! {"user_id":owner,"kind":"nyxbot","destroyed_at":null})
        .await?;
    let opening_cancelled = if let Some(row) = row.as_ref().filter(|row| {
        row.active_turn.is_none()
            && gallery::launch(row)
                .is_some_and(|launch| launch.state() == GallerySkillState::Admitted)
    }) {
        gallery::opening_cancelled(&state.db, row).await?
    } else {
        false
    };
    let launch = row.as_ref().map(|row: &AssistantConversation| {
        let launch = gallery::launch(row);
        let live = launch.is_some_and(|launch| {
            agent
                .as_ref()
                .is_some_and(|agent| gallery::matches_agent(launch, agent))
        });
        let state = if !live {
            "unavailable"
        } else if row.active_turn.is_some() {
            "running"
        } else {
            match launch.map(|v| v.state()) {
                Some(GallerySkillState::Queued) if gallery::queued_opening(row) => "queued",
                Some(GallerySkillState::Admitted) if opening_cancelled => "cancelled",
                Some(GallerySkillState::Admitted) => "settled",
                Some(GallerySkillState::Cancelled) => "cancelled",
                _ => "unavailable",
            }
        };
        json!({"conversation_id":row.id,"state":state})
    });
    let reader = Reader {
        state,
        person: owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let result: AppResult<Value> = async {
        if let Some(saved) = row.as_ref().and_then(|row| row.gallery_skill.as_ref()) {
            let preview = skills::preview_pinned(&reader, &saved.reference).await?;
            let publisher = skills::publisher_kind(&state.db, &preview).await;
            let mut value = skills::catalog_preview(&preview, publisher);
            value["author"] = template_publisher_value(preview.author.as_ref(), publisher);
            value["kind"] = json!("skill");
            value["template"] = json!({"slug":slug,"title":title});
            value["launch"] = json!(launch);
            return Ok(value);
        }
        if let Some(template) = template.as_ref().filter(|template| template.kind == gallery::TemplateKind::Skill) {
            let preview = skills::preview(&reader, &template.skill_id, &template.version).await?;
            template.verify(&preview.reference)?;
            let publisher = skills::publisher_kind(&state.db, &preview).await;
            let mut value = skills::catalog_preview(&preview, publisher);
            value["author"] = template_publisher_value(preview.author.as_ref(), publisher);
            value["kind"] = json!("skill");
            value["template"] = json!({"slug":slug,"title":title});
            value["description"] = json!(template.description.as_deref().unwrap_or(&preview.description));
            value["binding_revision"] = json!(binding_revision);
            value["launch"] = json!(launch);
            return Ok(value);
        }
        let frozen = row.as_ref().and_then(|row| row.gallery_skillset.as_ref()).map(|launch| &launch.reference);
        let (id, version, digest, sha) = if let Some(pin) = frozen {
            (&pin.skillset_id, &pin.version, &pin.digest, &pin.instructions_sha256)
        } else {
            let template = template.as_ref().ok_or_else(sets::mismatch)?;
            (template.skillset_id.as_ref().ok_or_else(sets::mismatch)?, &template.version,
                template.digest.as_ref().ok_or_else(sets::mismatch)?,
                template.instructions_sha256.as_ref().ok_or_else(sets::mismatch)?)
        };
        let preview = sets::preview(&reader, id, version, Some((digest, sha)), false).await?;
        let publisher = skills::publisher_kind_for_author(&state.db, preview.author.as_ref()).await;
        let attachment = if let Some(agent) = agent.as_ref() {
            match agent.skillsets.iter().find(|pin| pin.skillset_id == preview.reference.skillset_id) {
                Some(pin) if sets::same_identity(pin, &preview.reference) => "attached",
                Some(_) => "different_pin",
                None if agent.skillsets.len() >= sets::MAX_AGENT_SKILLSETS => "capacity_full",
                None => "not_attached",
            }
        } else { "not_attached" };
        let description = template.as_ref().and_then(|template| template.description.as_deref()).unwrap_or(&preview.description);
        Ok(json!({"kind":"skillset","template":{"slug":slug,"title":title},"binding_revision":binding_revision,"reference":preview.reference,"description":description,"author":template_publisher_value(preview.author.as_ref(),publisher),"outline":preview.outline,"details":preview.details,"instructions":preview.instructions,"members":preview.members,"transitive_count":preview.reference.closure.len()-preview.reference.direct_member_ids.len(),"attachment":{"state":attachment,"agent_id":agent.map(|agent|agent.id)},"launch":launch}))
    }.await;
    if result.is_err() {
        // Owner-specific authority does not change shared proof or visibility.
        let _ =
            crate::services::skill_template_catalog_service::bring_forward(&state.db, slug).await;
    }
    result
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GalleryStart {
    setup_id: String,
    observed_binding_revision: Option<i64>,
}

#[derive(Serialize)]
pub struct GalleryStarted {
    id: String,
}

pub async fn start_template(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(slug): Path<String>,
    Json(body): Json<GalleryStart>,
) -> AppResult<Json<GalleryStarted>> {
    use crate::services::{assistant_nyxagent as engine, assistant_skill_templates as gallery};

    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    let id = gallery::conversation_id(&owner, &slug, &body.setup_id)?;
    match engine::get(&state.db, &owner, &id).await {
        Ok(row) => {
            let matches = match gallery::launch(&row) {
                Some(gallery::GalleryLaunch::Skill(launch)) => launch.slug == slug,
                Some(gallery::GalleryLaunch::Skillset(launch)) => launch.slug == slug,
                None => false,
            };
            if !matches {
                return Err(AppError::SkillRead(SkillReadReason::SkillNotBound));
            }
            // Replay is deliberately read-only, including cancelled openings.
            return Ok(Json(GalleryStarted { id }));
        }
        Err(AppError::NotFound(_)) => {}
        Err(error) => return Err(error),
    }
    let template = gallery::get(&state.db, &slug).await?;
    if body.observed_binding_revision != Some(template.binding_revision) {
        return Err(crate::services::skill_template_catalog_service::changed());
    }
    crate::services::security_readiness_service::require_serving(
        &state.db,
        crate::services::skill_template_catalog_service::READINESS,
    )
    .await?;
    let reader = Reader {
        state: &state,
        person: &owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let actor = crate::services::audit_service::AuditActor::from_auth_user(&auth);
    let prepared = tokio::time::timeout(crate::services::agent_skillset_service::DEADLINE, async {
        if template.kind == gallery::TemplateKind::Skillset {
            use crate::services::agent_skillset_service as sets;
            crate::services::security_readiness_service::require_serving(
                &state.db,
                sets::READINESS,
            )
            .await?;
            let preview = match sets::preview(
                &reader,
                template.skillset_id.as_deref().ok_or_else(sets::mismatch)?,
                &template.version,
                Some((
                    template.digest.as_deref().ok_or_else(sets::mismatch)?,
                    template
                        .instructions_sha256
                        .as_deref()
                        .ok_or_else(sets::mismatch)?,
                )),
                true,
            )
            .await
            {
                Ok(preview) => preview,
                Err(error) => {
                    let _ = crate::services::skill_template_catalog_service::bring_forward(
                        &state.db, &slug,
                    )
                    .await;
                    return Err(error);
                }
            };
            gallery::prepare_skillset(
                &state.db,
                &state.encryption_keys,
                &actor,
                &id,
                &slug,
                &template,
                preview,
            )
            .await
        } else {
            let preview =
                match skills::preview(&reader, &template.skill_id, &template.version).await {
                    Ok(preview) => preview,
                    Err(error) => {
                        let _ = crate::services::skill_template_catalog_service::bring_forward(
                            &state.db, &slug,
                        )
                        .await;
                        return Err(error);
                    }
                };
            if let Err(error) = template.verify(&preview.reference) {
                let _ = crate::services::skill_template_catalog_service::bring_forward(
                    &state.db, &slug,
                )
                .await;
                return Err(error);
            }
            gallery::prepare(
                &state.db,
                &state.encryption_keys,
                &actor,
                &id,
                &slug,
                &template,
                preview,
            )
            .await
        }
    })
    .await
    .unwrap_or(Err(AppError::ServicePoolInfrastructureUnavailable));
    let created = match prepared {
        Ok(created) => created,
        Err(error) => {
            // A concurrent identical Start may have committed while this request
            // was verifying. Return it without waking a second opening.
            if engine::get(&state.db, &owner, &id).await.is_ok() {
                false
            } else {
                return Err(error);
            }
        }
    };
    if !created {
        return Ok(Json(GalleryStarted { id }));
    }
    let launch_id = id.clone();
    let background = state.clone();
    state.shutdown.spawn(async move {
        super::assistant_team::wake(&background, &owner, &launch_id).await;
    });
    Ok(Json(GalleryStarted { id }))
}

pub async fn set(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(selection): Json<skills::Selection>,
) -> AppResult<Json<skills::SkillsResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &owner).await?;
    Ok(Json(
        Box::pin(skills::set(
            &state.db,
            &Reader {
                state: &state,
                person: &owner,
                thread_key: None,
                scopes: None,
                chat: None,
            },
            &owner,
            &id,
            &selection,
            true,
        ))
        .await?,
    ))
}

pub async fn set_preload(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, skill_id)): Path<(String, String)>,
    Json(selection): Json<crate::services::agent_skill_preload::Selection>,
) -> AppResult<Json<skills::SkillsResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let actor = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &actor).await?;
    Ok(Json(
        crate::services::agent_skill_preload::set(
            &state.db,
            &Reader {
                state: &state,
                person: &actor,
                thread_key: None,
                scopes: None,
                chat: None,
            },
            &actor,
            &id,
            &skill_id,
            &selection,
        )
        .await?,
    ))
}

/// Transport adapter for automatic reads: retain the live conversation key,
/// operation restrictions and approval policy used by native skill_read.
pub(crate) fn preload_context(
    state: AppState,
) -> std::sync::Arc<dyn crate::services::agent_skill_preload::ContextProvider> {
    std::sync::Arc::new(PreloadContext(state))
}

struct PreloadContext(AppState);

#[async_trait::async_trait]
impl crate::services::agent_skill_preload::ContextProvider for PreloadContext {
    async fn prepare(
        &self,
        row: &crate::models::assistant_conversation::AssistantConversation,
        agent: &crate::models::assistant_agent::AssistantAgent,
    ) -> AppResult<String> {
        preload_for_turn(&self.0, row, agent).await
    }
}

pub(crate) async fn preload_for_turn(
    state: &AppState,
    row: &crate::models::assistant_conversation::AssistantConversation,
    agent: &crate::models::assistant_agent::AssistantAgent,
) -> AppResult<String> {
    let guest_add_on = row.guest_turn
        && row
            .active_turn
            .as_ref()
            .is_some_and(|turn| turn.channel_guest.is_some());
    if !crate::services::agent_skill_preload::enabled(agent, row.guest_turn && !guest_add_on) {
        return Ok(String::new());
    }
    let chat = acks::chat_for_conversation(&state.db, row)
        .await?
        .filter(|chat| {
            chat.turn_live
                && !chat.turn_stopped
                && chat.guest == row.guest_turn
                && chat.agent_id == agent.id
                && chat.conversation_id == row.id
                && chat.turn_id.as_deref()
                    == row.active_turn.as_ref().map(|turn| turn.turn_id.as_str())
        })
        .ok_or_else(|| {
            AppError::Forbidden("Live owner turn required for skill preloading".into())
        })?;
    if guest_add_on {
        let mut agent = guest_skills::visible_agent(&state.db, &chat).await?;
        for pin in &mut agent.skills {
            // Failure entries may identify the pin without disclosing package metadata.
            pin.name.clone_from(&pin.skill_id);
        }
        let chat = &chat;
        return Ok(
            crate::services::agent_skill_preload::instructions_by_pin(&agent, |pin| {
                Box::pin(async move {
                    let reader = GuestSkillReader {
                        state,
                        chat,
                        root_id: &pin.skill_id,
                    };
                    skills::pinned_files(&reader, pin).await
                })
            })
            .await,
        );
    }
    let reader = Reader {
        state,
        person: &row.user_id,
        thread_key: Some(&row.credential_api_key_id),
        scopes: Some(&agent.operation_scopes),
        chat: Some(std::sync::Arc::new(chat)),
    };
    Ok(crate::services::agent_skill_preload::instructions(
        &reader.bound_skill(agent),
        agent,
        row.guest_turn,
    )
    .await)
}

/// Owner-authenticated package/integrity preview of one attached pin. Runtime
/// additionally checks the live thread's key, operation scope and policy.
#[derive(Debug, Serialize)]
pub struct SkillTestResponse {
    pub skill_id: String,
    pub name: String,
    pub version: String,
    pub sha256: String,
    pub disabled: bool,
    pub description: String,
    pub size_bytes: usize,
    /// Whether this pin is enabled and readable by the signed-in owner now.
    pub readable: bool,
    /// The start of SKILL.md as the agent reads it.
    pub excerpt: String,
}

const TEST_EXCERPT_CHARS: usize = 2_000;

/// Test an attached skill: verify the exact pinned version in Ornn, then read
/// its SKILL.md through the same reader the agent's `nyxid__skill_read` uses.
pub async fn preview_attached(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, skill_id)): Path<(String, String)>,
) -> AppResult<Json<SkillTestResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &owner).await?;
    let agent = team::agent(&state.db, &owner, &id).await?;
    let system = if agent.skills.iter().any(|pin| pin.skill_id == skill_id) {
        None
    } else {
        system::for_person(&state.db, &owner, false).await?
    };
    let pin = agent
        .skills
        .iter()
        .find(|s| s.skill_id == skill_id)
        .or_else(|| system::resolve(&agent, system.as_ref(), &skill_id))
        .cloned()
        .ok_or_else(|| AppError::NotFound("Attached skill not found".into()))?;
    let reader = Reader {
        state: &state,
        person: &owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let preview = skills::preview_pinned(
        &AgentOwnerReader {
            bound_downloads: !pin.disabled,
            reader: &reader,
            agent: &agent,
        },
        &pin,
    )
    .await?;
    let (readable, excerpt) = if pin.disabled {
        (false, String::new())
    } else {
        let page = skills::read(
            &reader.bound_skill(&agent),
            &system::read_view(&agent, system.as_ref()),
            &pin.skill_id,
            None,
            "SKILL.md",
            0,
            None,
        )
        .await?;
        let text: String = page["content"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(TEST_EXCERPT_CHARS)
            .collect();
        (true, text)
    };
    Ok(Json(SkillTestResponse {
        skill_id: pin.skill_id,
        name: pin.name,
        version: pin.version,
        sha256: pin.sha256,
        disabled: pin.disabled,
        description: preview.description,
        size_bytes: preview.size_bytes,
        readable,
        excerpt,
    }))
}

pub async fn history(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<skills::HistoryResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &owner).await?;
    let agent = team::agent(&state.db, &owner, &id).await?;
    Ok(Json(skills::history(&state.db, &agent).await?))
}

/// Inspect an attached pin without entering the authoring lifecycle.
pub async fn instructions(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, skill_id)): Path<(String, String)>,
) -> AppResult<Json<skills::SkillInstructions>> {
    super::login_client_context::require_first_party_human(&auth)?;
    let person = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &person).await?;
    let agent = team::agent(&state.db, &person, &id).await?;
    let pin = agent
        .skills
        .iter()
        .find(|pin| pin.skill_id == skill_id)
        .ok_or_else(|| AppError::NotFound("Attached skill not found".into()))?;
    let reader = Reader {
        state: &state,
        person: &person,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    Ok(Json(
        skills::inspect_pinned(
            &AgentOwnerReader {
                bound_downloads: !pin.disabled,
                reader: &reader,
                agent: &agent,
            },
            pin,
        )
        .await?,
    ))
}

#[derive(Debug, Serialize)]
pub struct ImproveResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preload_drops: Option<Value>,
    pub proposal_id: String,
    pub acknowledgement_id: String,
}

/// "Edit" an attached skill: start an authored improve draft from its exact
/// pinned package. The owner edits it in the learning panel and publishes it
/// from the review card raised in NyxBot's home thread.
pub async fn improve(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, skill_id)): Path<(String, String)>,
) -> AppResult<(axum::http::StatusCode, Json<ImproveResponse>)> {
    super::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    crate::services::assistant_nyxagent::require_enabled(&state.db, &owner).await?;
    // Refuse readers who cannot maintain the agent before touching any thread.
    team::maintained_agent(&state.db, &owner, &id).await?;
    let chat = super::assistant_agent_learning::owner_chat(&state, &owner).await?;
    let reader = Reader {
        state: &state,
        person: &owner,
        thread_key: Some(&chat.api_key_id),
        scopes: None,
        chat: Some(std::sync::Arc::new(chat.clone())),
    };
    let validator = Reader {
        state: &state,
        person: &owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let result = crate::services::assistant_skill_authoring::create_improve_draft(
        &state, &chat, &id, &skill_id, &reader, &validator,
    )
    .await?;
    let text = |key: &str| result[key].as_str().unwrap_or_default().to_owned();
    Ok((
        axum::http::StatusCode::CREATED,
        Json(ImproveResponse {
            preload_drops: result.get("preload_drops").cloned(),
            proposal_id: text("proposal_id"),
            acknowledgement_id: text("acknowledgement_id"),
        }),
    ))
}

fn arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args[key].as_str().unwrap_or_default()
}

/// `skill_read` of a file, or of the NYX template outline when `outline`.
async fn read_attached(
    reader: &impl skills::OrnnReader,
    agent: &crate::models::assistant_agent::AssistantAgent,
    args: &Value,
    outline: bool,
) -> AppResult<Value> {
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    if outline {
        skills::read_outline(
            reader,
            agent,
            arg(args, "skill"),
            args["dependency"].as_str(),
            offset,
            args["outline_fingerprint"].as_str(),
        )
        .await
    } else {
        skills::read(
            reader,
            agent,
            arg(args, "skill"),
            args["dependency"].as_str(),
            args["path"].as_str().unwrap_or("SKILL.md"),
            offset,
            args["source_fingerprint"].as_str(),
        )
        .await
    }
}

pub(crate) async fn dispatch(
    state: &AppState,
    chat: &ChatAuthority,
    name: &str,
    args: &Value,
) -> AppResult<(Value, bool)> {
    if chat.guest {
        return Err(AppError::Forbidden(
            "Only owner turns may access attached skills".into(),
        ));
    }
    if let Some(work) = chat.org_agent_access.as_ref().and_then(|a| a.workspace()) {
        let unavailable = || AppError::SkillRead(SkillReadReason::SkillNotBound);
        if name != "skill_read"
            || chat.agent_id != work.agent.id
            || chat.user_id != work.agent.user_id
            || !work.payer.bound(
                &chat.conversation_id,
                chat.turn_id.as_deref().ok_or_else(unavailable)?,
                &chat.api_key_id,
            )
            || args.get("acknowledgement_id").is_some()
        {
            return Err(unavailable());
        }
        let outline = match args.get("section") {
            None => false,
            Some(section)
                if section == "outline"
                    && crate::services::skill_outline::enabled(&state.db, &chat.user_id)
                        .await? =>
            {
                true
            }
            _ => return Err(unavailable()),
        };
        let reader = Box::pin(crate::services::guild::organization::skills::reader(
            &state.db,
            work,
            arg(args, "skill"),
        ))
        .await?;
        let value = Box::pin(read_attached(&reader, &work.agent, args, outline)).await?;
        work.payer
            .validate(&state.db, &chat.user_id, &chat.user_id)
            .await?;
        return Ok((value, false));
    }
    if matches!(
        name,
        "learning_status" | "learning_list_proposals" | "learning_run_now"
    ) && !chat.is_orchestrator()
    {
        return Err(AppError::Forbidden(
            "Automatic learning is managed from the owner's NyxBot".into(),
        ));
    }
    if name == "draft_agent_skill" {
        use crate::services::assistant_skill_authoring as authoring;
        let reader = Reader {
            state,
            person: &chat.user_id,
            thread_key: Some(&chat.api_key_id),
            scopes: None,
            chat: Some(std::sync::Arc::new(chat.clone())),
        };
        let input = authoring::parse_input(args)?;
        // Template advice only; it never refuses or changes the draft.
        let warnings = if Box::pin(crate::services::skill_outline::enabled(
            &state.db,
            &chat.user_id,
        ))
        .await
        .unwrap_or(false)
        {
            crate::services::skill_outline::template_warnings(input.skill_md())
        } else {
            Vec::new()
        };
        // The pre-review format check is the agent's own Ornn request, so it
        // keeps the thread key's approval policy, turn fence and attribution.
        let mut result = Box::pin(authoring::create(state, chat, input, &reader, &reader)).await?;
        let asks = result["error"] == "acknowledgement_required";
        if !warnings.is_empty() && result.is_object() {
            result["outline_warnings"] = json!(warnings);
        }
        return Ok((result, asks));
    }
    // Ornn reads run as the thread key, so they keep its agent's operation scopes.
    let thread_scopes = team::agent(&state.db, &chat.user_id, &chat.agent_id)
        .await?
        .operation_scopes;
    let reader = Reader {
        state,
        person: &chat.user_id,
        thread_key: Some(&chat.api_key_id),
        scopes: Some(&thread_scopes),
        chat: Some(std::sync::Arc::new(chat.clone())),
    };
    let db = &state.db;
    let value = match name {
        "learning_status" | "learning_list_proposals" | "learning_run_now" => {
            let target = args["agent"].as_str().unwrap_or("nyxbot");
            let agent = if uuid::Uuid::parse_str(target).is_ok() {
                team::maintained_agent(db, &chat.user_id, target).await?
            } else {
                super::assistant_team::target_agent(state, &chat.user_id, Some(target)).await?
            };
            crate::services::org_agent_service::require_maintain(db, &chat.user_id, &agent).await?;
            crate::services::assistant_skill_authoring::enabled(db, &chat.user_id)
                .await?
                .then_some(())
                .ok_or_else(|| {
                    AppError::ValidationError("Automatic agent learning is not enabled yet".into())
                })?;
            match name {
                "learning_status" => json!(
                    crate::services::assistant_agent_learning_review::status(
                        db,
                        &chat.user_id,
                        &agent.id
                    )
                    .await?
                ),
                "learning_list_proposals" => {
                    json!({"proposals": crate::services::assistant_agent_learning_review::list(state, &chat.user_id, &agent.id, false).await?})
                }
                _ => {
                    json!({"run_id": crate::services::assistant_agent_learning::run_now(state, &chat.user_id, &agent.id).await?})
                }
            }
        }
        "search_agent_skills" => {
            skills::search(
                &reader,
                arg(args, "query"),
                args["page"].as_u64().unwrap_or(1) as u32,
            )
            .await?
        }
        "agent_skill_versions" => {
            skills::versions(
                &reader,
                arg(args, "skill"),
                args["page"].as_u64().unwrap_or(1) as u32,
            )
            .await?
        }
        "preview_agent_skill" => {
            let preview =
                skills::preview(&reader, arg(args, "skill"), arg(args, "version")).await?;
            if Box::pin(crate::services::skill_outline::enabled(db, &chat.user_id))
                .await
                .unwrap_or(false)
            {
                skills::preview_with_outline(
                    &preview,
                    args["outline_offset"]
                        .as_u64()
                        .map(|offset| offset as usize),
                    args["outline_fingerprint"].as_str(),
                )?
            } else {
                json!(preview)
            }
        }
        "skillset_read" => {
            use crate::services::agent_skillset_service as sets;
            if !sets::owner_lane(chat) {
                return Err(AppError::SkillRead(SkillReadReason::SkillNotBound));
            }
            let agent = team::agent(db, &chat.user_id, &chat.agent_id).await?;
            let reference = sets::resolve(&agent, arg(args, "skillset"))
                .ok_or(AppError::SkillRead(SkillReadReason::SkillNotBound))?;
            if let Some(turn) = chat.turn_id.as_deref() {
                crate::services::assistant_skill_templates::verify_opening_skillset(
                    db,
                    &chat.conversation_id,
                    turn,
                    &agent,
                )
                .await?;
            }
            let reader = Reader {
                state,
                person: &chat.user_id,
                thread_key: Some(&chat.api_key_id),
                scopes: Some(&agent.operation_scopes),
                chat: Some(std::sync::Arc::new(chat.clone())),
            };
            sets::read(
                &BoundSkillReader {
                    reader: &reader,
                    agent: &agent,
                    root: None,
                    skillset: Some(reference),
                    acknowledgement_id: None,
                },
                &agent,
                reference,
                args["member"].as_str(),
                args["path"].as_str(),
                args["offset"].as_u64().unwrap_or(0) as usize,
                args["source_fingerprint"].as_str(),
            )
            .await?
        }
        "skill_read" => {
            let agent = team::agent(db, &chat.user_id, &chat.agent_id).await?;
            crate::services::org_agent_service::require_use(db, &chat.user_id, &agent).await?;
            if agent.destroyed_at.is_some() {
                return Err(AppError::Forbidden("Agent is destroyed".into()));
            }
            if agent.is_nyxbot()
                && let Some(turn_id) = chat.turn_id.as_deref()
            {
                let skill = arg(args, "skill");
                Box::pin(
                    crate::services::assistant_skill_templates::verify_opening_pin(
                        db,
                        &chat.conversation_id,
                        turn_id,
                        &agent,
                        skill,
                    ),
                )
                .await?;
            }
            let reader = Reader {
                state,
                person: &chat.user_id,
                thread_key: Some(&chat.api_key_id),
                scopes: Some(&agent.operation_scopes),
                chat: Some(std::sync::Arc::new(chat.clone())),
            };
            // A UUID-shaped alias must not hide an exact built-in GUID. Exact
            // attachments and non-GUID attached aliases can skip this read.
            let selector = arg(args, "skill");
            let exact_attachment = agent.skills.iter().any(|pin| pin.skill_id == selector);
            let system = if exact_attachment
                || (uuid::Uuid::parse_str(selector).is_err()
                    && system::resolve(&agent, None, selector).is_some())
            {
                None
            } else {
                system::for_person(db, &chat.user_id, chat.guest).await?
            };
            let view = system::read_view(&agent, system.as_ref());
            let root = system::resolve(&agent, system.as_ref(), arg(args, "skill"));
            let outline = match args["section"].as_str() {
                None => false,
                Some("outline") => {
                    if !Box::pin(crate::services::skill_outline::enabled(db, &chat.user_id)).await?
                    {
                        return Err(AppError::Forbidden("Skill outlines are not enabled".into()));
                    }
                    true
                }
                Some(_) => {
                    return Err(AppError::ValidationError("section must be outline".into()));
                }
            };
            if let Some(root) = root {
                let acknowledgement_id = args["acknowledgement_id"]
                    .as_str()
                    .map(|id| {
                        http::HeaderValue::from_str(id)
                            .ok()
                            .filter(|value| value.to_str().is_ok())
                            .ok_or_else(|| {
                                AppError::ValidationError("Invalid acknowledgement_id".into())
                            })
                    })
                    .transpose()?;
                Box::pin(read_attached(
                    &BoundSkillReader {
                        reader: &reader,
                        agent: &agent,
                        root: Some(root),
                        skillset: None,
                        acknowledgement_id,
                    },
                    &view,
                    args,
                    outline,
                ))
                .await
            } else {
                audit_skill_read_refusal(state, &chat.user_id, "skill_not_bound");
                Box::pin(read_attached(&reader, &view, args, outline)).await
            }?
        }
        _ => {
            let target = args["agent"].as_str().unwrap_or("nyxbot");
            // Reject creation-capable reserved selectors before lookup. Every
            // ordinary selector still uses the established target ACL/liveness.
            if !chat.is_orchestrator() && matches!(target.trim(), "" | "nyxbot" | "NyxBot") {
                return Err(AppError::Forbidden("Specialists may read or request only their own skills; skills are managed for them".into()));
            }
            let agent = if uuid::Uuid::parse_str(target).is_ok() {
                team::agent(db, &chat.user_id, target).await?
            } else {
                super::assistant_team::target_agent(state, &chat.user_id, Some(target)).await?
            };
            if !chat.is_orchestrator() && (agent.id != chat.agent_id || name == "set_agent_skills")
            {
                return Err(AppError::Forbidden("Specialists may read or request only their own skills; skills are managed for them".into()));
            }
            if name == "get_agent_skills" {
                if let Some(id) = args["skill_id"].as_str() {
                    let id = uuid::Uuid::parse_str(id)
                        .map_err(|_| {
                            AppError::ValidationError("skill_id must be an exact GUID".into())
                        })?
                        .to_string();
                    let context = system::for_person(db, &chat.user_id, false).await?;
                    let attached = agent.skills.iter().find(|pin| pin.skill_id == id);
                    let builtin = context.as_ref().and_then(|context| {
                        context
                            .system
                            .skills
                            .iter()
                            .find(|entry| entry.reference.skill_id == id)
                    });
                    let pin = attached.or_else(|| builtin.map(|entry| &entry.reference));
                    let provenance = if attached.is_some() {
                        Some("attached")
                    } else if builtin.is_some() {
                        Some("built_in")
                    } else {
                        None
                    };
                    let status = context.as_ref().and_then(|context| {
                        system::statuses(&agent, context)
                            .into_iter()
                            .find(|status| status.skill_id == id)
                    });
                    let effective = agent.destroyed_at.is_none()
                        && match attached {
                            Some(pin) => !pin.disabled,
                            None => status.as_ref().is_some_and(|status| status.effective),
                        };
                    let mut value = json!({
                        "agent_id": agent.id, "revision": agent.skills_revision,
                        "skill_id": id, "complete": true, "pin": pin,
                        "provenance": provenance, "system_status": status,
                        "effective": effective,
                    });
                    preload::add_readback(&mut value, &agent, Some(&id));
                    if skills::wire_len(&value) > skills::PAGE_BUDGET {
                        return Err(AppError::ValidationError("This pin cannot fit the targeted readback budget; saved-state verification is incomplete.".into()));
                    }
                    return Ok((value, false));
                }
                let mut value = json!(system::response(db, &chat.user_id, agent.clone()).await?);
                preload::add_readback(&mut value, &agent, None);
                return Ok((value, false));
            }
            if name == "set_agent_skills" && target != agent.id {
                return Err(AppError::ValidationError(
                    "Use the immutable agent ID from get_agent_skills when setting skills".into(),
                ));
            }
            if agent.destroyed_at.is_some() {
                return Err(AppError::Forbidden("Agent is destroyed".into()));
            }
            if name == "request_agent_skills" && chat.is_orchestrator() {
                return Err(AppError::ValidationError(
                    "NyxBot manages skills with set_agent_skills".into(),
                ));
            }
            if name == "request_agent_skills"
                && args.get("skill").is_some()
                && args.get("selection").is_some()
            {
                return Err(AppError::ValidationError(
                    "Request a skill or a pinned selection, not both".into(),
                ));
            }
            if name == "request_agent_skills"
                && let Some(system) = system::for_person(db, &chat.user_id, chat.guest).await?
                && let Some(result) = system::already_available(&agent, &system, args)
            {
                return Ok((result, false));
            }
            if name == "request_agent_skills" && !chat.involved() {
                return missing_skill(db, chat, &agent, args).await;
            }
            if name == "request_agent_skills" && args.get("skill").is_some() {
                if let Some(result) = acks::allowed_skill_request(db, chat, args).await? {
                    return Ok((result, false));
                }
                let selector = arg(args, "skill");
                let label = Box::pin(skills::review_label(
                    &CardReader(&reader),
                    selector,
                    args["version"].as_str(),
                ))
                .await;
                // Preserve a human selector when catalog metadata is unavailable.
                // GUIDs remain hidden and the fallback never uses untrusted metadata.
                let label = if label.starts_with("Skill unavailable")
                    && uuid::Uuid::parse_str(selector).is_err()
                {
                    format!(
                        "{label} ({})",
                        crate::services::assistant_card_text::label(selector)
                    )
                } else {
                    label
                };
                let summary = format!(
                    "Skill for {}:\n{label}",
                    crate::services::assistant_card_text::label(&agent.name)
                );
                let (card, created) = Box::pin(acks::request_tracked(
                    db,
                    chat,
                    acks::Request {
                        kind: "skills",
                        service: None,
                        tool: None,
                        arguments: Some(args),
                        summary: &summary,
                        platform: false,
                    },
                ))
                .await?;
                if card.status == "allowed" {
                    return Ok((acks::allowed_skill_result(&card), false));
                }
                if created {
                    Box::pin(super::assistant_team::permission_requested(
                        state, chat, &card,
                    ))
                    .await;
                }
                return Ok((acks::refusal(&card), true));
            }
            if name == "set_agent_skills" {
                crate::services::org_agent_service::require_maintain(db, &chat.user_id, &agent)
                    .await?;
            }
            let (selection, choices) = if name == "set_agent_skills" {
                preload::Choices::parse(args["selection"].clone())?
            } else {
                let selection = serde_json::from_value(args["selection"].clone())
                    .map_err(|_| AppError::ValidationError("Invalid skill selection".into()))?;
                skills::validate(&selection)?;
                (selection, preload::Choices::default())
            };
            if name == "request_agent_skills"
                && let Some(result) =
                    acks::allowed_skill_request(db, chat, &args["selection"]).await?
            {
                return Ok((result, false));
            }
            if agent.skills_revision != selection.expected_revision {
                return Err(AppError::Conflict(
                    "Skills changed; reload the current revision".into(),
                ));
            }
            let summary = if name == "set_agent_skills" && args["acknowledgement_id"].is_string() {
                // The consumed card already has its review. Revalidate the
                // actual pins at attachment as usual.
                String::new()
            } else {
                Box::pin(choices.summary(&CardReader(&reader), &agent, &selection)).await
            };
            if name == "request_agent_skills" {
                let (card, created) = Box::pin(acks::request_tracked(
                    db,
                    chat,
                    acks::Request {
                        kind: "skills",
                        service: None,
                        tool: None,
                        arguments: Some(&args["selection"]),
                        summary: &summary,
                        platform: false,
                    },
                ))
                .await?;
                if card.status == "allowed" {
                    return Ok((acks::allowed_skill_result(&card), false));
                }
                if created {
                    Box::pin(super::assistant_team::permission_requested(
                        state, chat, &card,
                    ))
                    .await;
                }
                return Ok((acks::refusal(&card), true));
            }
            match Box::pin(skills::set_for_chat(
                db, &reader, chat, &agent, &selection, &choices, args, &summary,
            ))
            .await?
            {
                Ok(updated) => json!(updated),
                Err(refusal) => return Ok((refusal, true)),
            }
        }
    };
    Ok((value, false))
}

async fn missing_skill(
    db: &mongodb::Database,
    chat: &ChatAuthority,
    agent: &crate::models::assistant_agent::AssistantAgent,
    args: &Value,
) -> AppResult<(Value, bool)> {
    use crate::services::assistant_access_policy as policy;
    let (label, attached) = if let Some(skill) = args["skill"].as_str() {
        let version = args["version"].as_str();
        let attached = agent.skills.iter().any(|pin| {
            (pin.skill_id == skill || pin.name == skill)
                && version.is_none_or(|version| pin.version == version)
        });
        (skill.to_owned(), attached)
    } else {
        let selection: Result<skills::Selection, _> =
            serde_json::from_value(args["selection"].clone());
        match selection {
            Ok(selection) => {
                let attached = !selection.skills.is_empty()
                    && selection.skills.iter().all(|wanted| {
                        agent.skills.iter().any(|pin| {
                            pin.skill_id == wanted.skill_id && pin.version == wanted.version
                        })
                    });
                let label = selection
                    .skills
                    .iter()
                    .map(|pin| pin.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                (label, attached)
            }
            Err(_) => {
                return Err(AppError::ValidationError("Invalid skill selection".into()));
            }
        }
    };
    if attached {
        return Ok((
            json!({
                "status": "already_attached",
                "skill": label,
                "request_created": false,
                "instructions": format!(
                    "The skill {} is already attached to you: read it with nyxid__skill_read and use it. No request was created.",
                    crate::services::assistant_nyxagent::identifier(&label)
                ),
            }),
            false,
        ));
    }
    acks::audit_missing_access(db, chat, None, policy::AccessArea::Skills.scope()).await;
    Ok((
        policy::missing_access(
            policy::AccessArea::Skills,
            Some(&label),
            &agent.id,
            Some("not_attached"),
        ),
        true,
    ))
}

/// Dedicated GET /orgs callback for Ornn. Other tokens use ordinary auth; this
/// capability is never accepted by the general AuthUser extractor.
pub(crate) async fn org_membership_lookup(
    State(state): State<AppState>,
    request: Request<Body>,
) -> AppResult<axum::response::Response> {
    use axum::{extract::FromRequestParts, response::IntoResponse};
    let token = request
        .headers()
        .get(http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    // Untrusted dispatch hint only: lookup verifies signature, purpose and
    // live authority before this branch can return any membership.
    if let Some(token) = token.filter(|token| {
        jsonwebtoken::decode_header(token)
            .ok()
            .is_some_and(|header| {
                header.typ.as_deref() == Some(crate::services::agent_skill_org_access::TOKEN_TYPE)
            })
    }) {
        if request.method() != http::Method::GET {
            return Err(AppError::Forbidden("Ornn lookup requires GET".into()));
        }
        let org = crate::services::agent_skill_org_access::lookup(&state, token).await?;
        return Ok(Json(json!({"orgs":[org]})).into_response());
    }
    let (mut parts, _) = request.into_parts();
    let auth = AuthUser::from_request_parts(&mut parts, &state).await?;
    Ok(super::orgs::list_orgs(State(state), auth)
        .await?
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_skill_publication_matches_only_content_writes() {
        use http::Method;
        for (verb, path, expected) in [
            (Method::POST, "/api/v1/skills", true),
            (Method::POST, "api/v1/skills/?skip_validation=true", true),
            (Method::POST, "/api/v1/skills/pull", true),
            (
                Method::PUT,
                "/api/v1/skills/0c263626-03ee-4937-a3b5-aace86e15b30",
                true,
            ),
            (
                Method::GET,
                "/api/v1/skills/0c263626-03ee-4937-a3b5-aace86e15b30",
                false,
            ),
            (Method::POST, "/api/v1/skill-format/validate", false),
            (Method::GET, "/api/v1/skill-search", false),
            (Method::PUT, "/api/v1/skills/x/permissions", false),
            (Method::PUT, "/api/v1/skills/pull", false),
            (Method::POST, "/api/v1/skills/abc/refresh", true),
            (Method::PUT, "/api/v1/skills/abc/source", true),
            (Method::GET, "/api/v1/skills/abc/source", false),
        ] {
            assert_eq!(
                raw_skill_publication(&verb, path),
                expected,
                "{verb} {path}"
            );
        }
    }
    use crate::services::{
        agent_skill_service::OrnnReader, assistant_authority_tests::orchestrator_fixture,
    };
    use mongodb::bson::doc;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    fn authority(
        role: crate::models::assistant_conversation::AgentRole,
        guest: bool,
    ) -> ChatAuthority {
        ChatAuthority {
            guild: None,
            key_version: 0,
            turn_usage: None,
            voice_parent_conversation_id: None,
            channel_guest: None,
            platform_model_context: None,
            automation_work: None,
            execution_group_id: None,
            execution_unsupported: false,
            execution_voice_task: false,
            execution_task: None,
            execution_permission: None,
            business_system_success: false,
            collaboration_thread: false,
            channel_adapter_origin: None,
            invocation_controlled: false,
            invocation_id: None,
            platform_thread: false,
            platform_origin: None,
            report_to: None,
            with_nyxbot: false,
            org_agent_access: None,
            turn_id: None,
            turn_stopped: false,
            turn_live: true,
            machine_node_ids: vec![],
            saved_login_ids: vec![],
            conversation_id: "c".into(),
            user_id: "u".into(),
            api_key_id: "k".into(),
            role,
            agent_id: "a".into(),
            agent_name: "a".into(),
            guest,
            confirmation_policy: None,
        }
    }

    #[tokio::test]
    async fn guest_skill_mutation_is_denied_before_state_access() {
        let f = orchestrator_fixture("guest_skill_mutation").await;
        let err = super::dispatch(
            &f.state,
            &authority(
                crate::models::assistant_conversation::AgentRole::Orchestrator,
                true,
            ),
            "set_agent_skills",
            &json!({}),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("owner turns"));
        f.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn specialist_learning_mutation_is_denied() {
        let f = orchestrator_fixture("specialist_learning_mutation").await;
        let err = super::dispatch(
            &f.state,
            &authority(
                crate::models::assistant_conversation::AgentRole::Subagent,
                false,
            ),
            "learning_run_now",
            &json!({}),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("managed"));
        f.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn agent_skills_ornn_requires_live_person_identity_and_refuses_master_credentials() {
        let f = orchestrator_fixture("skill_ornn_identity").await;
        let upstream = MockServer::start().await;
        let mut service = crate::test_utils::test_auto_connected_catalog_service();
        service.slug = "ornn-api".into();
        service.base_url = upstream.uri();
        service.identity_propagation_mode = "jwt".into();
        let collection = f
            .state
            .db
            .collection::<crate::models::downstream_service::DownstreamService>(
                crate::models::downstream_service::COLLECTION_NAME,
            );
        collection.insert_one(&service).await.unwrap();
        Mock::given(path("/api/v1/skill-search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data":{"items":[],"totalPages":0}})),
            )
            .mount(&upstream)
            .await;
        let reader = Reader {
            state: &f.state,
            person: &f.owner,
            thread_key: None,
            scopes: None,
            chat: None,
        };
        assert!(skills::search(&reader, "private", 1).await.is_ok());
        let requests = upstream.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].headers.contains_key("x-nyxid-identity-token"));
        // No failure formatter ever receives the signed token.
        let token = requests[0]
            .headers
            .get("x-nyxid-identity-token")
            .unwrap()
            .to_str()
            .unwrap();
        let claims = base64::Engine::decode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            token.split('.').nth(1).unwrap(),
        )
        .unwrap();
        let claims: Value = serde_json::from_slice(&claims).unwrap();
        assert!(claims["sub"].as_str() == Some(f.owner.as_str()));
        collection
            .update_one(
                doc! {"_id":&service.id},
                doc! {"$set":{"identity_propagation_mode":"none"}},
            )
            .await
            .unwrap();
        assert!(skills::search(&reader, "private", 1).await.is_err());
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
        crate::handlers::credential_record_fixtures::set_catalog_credential(
            &f.state.encryption_keys,
            &mut service,
            b"test-only-ornn-fixture",
        )
        .await;
        collection.update_one(doc! {"_id": &service.id}, doc! {"$set": {
            "identity_propagation_mode": "jwt",
            "auth_method": "bearer",
            "service_category": "internal",
            "credential_encrypted": mongodb::bson::Binary {
                subtype: mongodb::bson::spec::BinarySubtype::Generic,
                bytes: service.credential_encrypted,
            },
            "secret_context_versions": bson::to_bson(&service.secret_context_versions).unwrap(),
        }}).await.unwrap();
        assert!(skills::search(&reader, "private", 1).await.is_err());
        assert!(matches!(
            reader
                .classified(
                    http::Method::GET,
                    "/api/v1/skill-search?scope=private&mode=keyword&pageSize=1&page=1&q=private",
                    vec![]
                )
                .await,
            OrnnOutcome::ProxyError
        ));
        assert!(matches!(
            reader.get("/api/v1/skill-search?scope=private&mode=keyword&pageSize=1&page=1&q=private").await,
            Err(AppError::Forbidden(message))
                if message == "Skill unavailable through your Ornn access; check the connection and retry"
        ));
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
        // Missing principal must never become an anonymous Ornn request.
        collection
            .update_one(
                doc! {"_id":&service.id},
                doc! {"$set":{"auth_method":"none"}},
            )
            .await
            .unwrap();
        let missing = uuid::Uuid::new_v4().to_string();
        assert!(
            Reader {
                state: &f.state,
                person: &missing,
                thread_key: None,
                scopes: None,
                chat: None,
            }
            .get("/api/v1/skill-search")
            .await
            .is_err()
        );
        // Owner identity errors keep their own status, as before classification.
        assert!(matches!(
            Reader {
                state: &f.state,
                person: "not-a-person-id",
                thread_key: None,
                scopes: None,
                chat: None,
            }
            .get("/api/v1/skill-search")
            .await,
            Err(AppError::NotFound(message)) if message == "Conversation not found"
        ));
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
        // Ornn visibility refusal is preserved without returning upstream bodies.
        upstream.reset().await;
        Mock::given(path("/api/v1/skills/128393f3-d528-4ce2-b197-f1b13cb8fd5b"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&upstream)
            .await;
        assert!(
            skills::preview(&reader, "128393f3-d528-4ce2-b197-f1b13cb8fd5b", "1.0")
                .await
                .is_err()
        );
        assert!(matches!(
            reader
                .classified(
                    http::Method::GET,
                    "/api/v1/skills/128393f3-d528-4ce2-b197-f1b13cb8fd5b?version=1.0",
                    vec![]
                )
                .await,
            OrnnOutcome::Response { status: 404, .. }
        ));
        let not_visible = |result: AppResult<Vec<u8>>| {
            matches!(result, Err(AppError::Forbidden(message))
                if message == "Skill unavailable or not visible through your Ornn access")
        };
        let version = "/api/v1/skills/128393f3-d528-4ce2-b197-f1b13cb8fd5b?version=1.0";
        assert!(not_visible(reader.get(version).await));
        assert!(matches!(
            reader
                .classified(
                    http::Method::DELETE,
                    "/api/v1/skills/128393f3-d528-4ce2-b197-f1b13cb8fd5b",
                    vec![]
                )
                .await,
            OrnnOutcome::LocalRefusal(OrnnLocalRefusal::OperationNotAllowed)
        ));
        assert!(matches!(
            reader
                .request(
                    http::Method::DELETE,
                    "/api/v1/skills/128393f3-d528-4ce2-b197-f1b13cb8fd5b",
                    vec![]
                )
                .await,
            Err(AppError::Forbidden(message))
                if message == "This Ornn operation is not available to agent learning"
        ));
        // Every non-2xx keeps the visibility refusal, including server errors
        // and oversized problem bodies; publication still sees the status.
        for response in [
            ResponseTemplate::new(500),
            ResponseTemplate::new(400).set_body_string("private detail".repeat(2000)),
        ] {
            upstream.reset().await;
            Mock::given(path("/api/v1/skills/128393f3-d528-4ce2-b197-f1b13cb8fd5b"))
                .respond_with(response)
                .mount(&upstream)
                .await;
            assert!(matches!(
                reader.classified(http::Method::GET, version, vec![]).await,
                OrnnOutcome::Response {
                    status: 400 | 500,
                    code: OrnnCode::Unknown,
                    ..
                }
            ));
            assert!(not_visible(reader.get(version).await));
        }
        upstream.reset().await;
        Mock::given(path("/api/v1/skills/128393f3-d528-4ce2-b197-f1b13cb8fd5b"))
            .respond_with(
                ResponseTemplate::new(200).set_body_bytes(vec![b'a'; skills::MAX_ARCHIVE + 1]),
            )
            .mount(&upstream)
            .await;
        assert!(matches!(
            reader.classified(http::Method::GET, version, vec![]).await,
            OrnnOutcome::Interrupted
        ));
        assert!(matches!(
            reader.get(version).await,
            Err(AppError::ValidationError(message))
                if message == "Ornn response exceeded the skill size limit or was interrupted"
        ));
        // Native reads retain runtime approvals; browser preview remains an
        // explicit human read. No upstream bytes flow before the owner decides.
        upstream.reset().await;
        Mock::given(path("/api/v1/skill-search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data":{"items":[],"totalPages":0}})),
            )
            .mount(&upstream)
            .await;
        let now = chrono::Utc::now();
        f.state
            .db
            .collection::<crate::models::service_approval_config::ServiceApprovalConfig>(
                crate::models::service_approval_config::COLLECTION_NAME,
            )
            .insert_one(
                crate::models::service_approval_config::ServiceApprovalConfig {
                    disabled: false,
                    grant_expiry_days: None,
                    approvers: Default::default(),
                    id: uuid::Uuid::new_v4().to_string(),
                    user_id: f.owner.clone(),
                    service_id: service.id.clone(),
                    service_name: service.name.clone(),
                    approval_required: true,
                    approval_mode: crate::models::service_approval_config::ApprovalMode::PerRequest,
                    rules: vec![],
                    default_effect: None,
                    created_at: now,
                    updated_at: now,
                },
            )
            .await
            .unwrap();
        assert!(skills::search(&reader, "human", 1).await.is_ok());
        let before = upstream.received_requests().await.unwrap().len();
        let id = "128393f3-d528-4ce2-b197-f1b13cb8fd5b";
        let labels = Reader {
            state: &f.state,
            person: &f.owner,
            thread_key: Some(&f.chat.api_key_id),
            scopes: None,
            chat: None,
        };
        assert_eq!(
            skills::review_label(&CardReader(&labels), id, Some("1.0")).await,
            "Skill unavailable @ 1.0"
        );
        assert_eq!(upstream.received_requests().await.unwrap().len(), before);
        assert_eq!(
            f.state
                .db
                .collection::<mongodb::bson::Document>(
                    crate::models::approval_request::COLLECTION_NAME
                )
                .count_documents(mongodb::bson::doc! {"user_id":&f.owner,"status":"pending"})
                .await
                .unwrap(),
            0
        );
        let state = f.state.clone();
        let owner = f.owner.clone();
        let key = f.chat.api_key_id.clone();
        let task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            skills::search(
                &Reader {
                    state: &state,
                    person: &owner,
                    thread_key: Some(&key),
                    scopes: None,
                    chat: None,
                },
                "native",
                1,
            )
            .await
        }));
        let pending = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(row) = f
                    .state
                    .db
                    .collection::<mongodb::bson::Document>(
                        crate::models::approval_request::COLLECTION_NAME,
                    )
                    .find_one(
                        doc! {"user_id": &f.owner, "service_id": &service.id, "status": "pending"},
                    )
                    .await
                    .unwrap()
                {
                    break row;
                }
                assert!(
                    !task.is_finished(),
                    "Native read ended before asking for approval"
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("native approval request");
        assert_eq!(pending.get_str("requester_type").unwrap(), "api_key");
        assert_eq!(upstream.received_requests().await.unwrap().len(), before);
        drop(task);
        let mut live_chat = f.chat.clone();
        live_chat.turn_id = Some(uuid::Uuid::new_v4().to_string());
        let state = f.state.clone();
        let owner = f.owner.clone();
        let key = f.chat.api_key_id.clone();
        let live = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            skills::search(
                &Reader {
                    state: &state,
                    person: &owner,
                    thread_key: Some(&key),
                    scopes: None,
                    chat: Some(std::sync::Arc::new(live_chat)),
                },
                "snapshot",
                1,
            )
            .await
        }));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let live_request = f
                    .state
                    .db
                    .collection::<mongodb::bson::Document>(
                        crate::models::approval_request::COLLECTION_NAME,
                    )
                    .find_one(doc! {
                        "_id": {"$ne": pending.get_str("_id").unwrap()},
                        "user_id": &f.owner, "service_id": &service.id, "status": "pending",
                    })
                    .await
                    .unwrap();
                if live_request.is_some() {
                    break;
                }
                assert!(
                    !live.is_finished(),
                    "Live agent read stopped waiting for approval"
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("live agent approval request");
        assert!(!live.is_finished());
        drop(live);
        assert_eq!(upstream.received_requests().await.unwrap().len(), before);
        collection
            .delete_one(doc! {"_id":&service.id})
            .await
            .unwrap();
        assert!(matches!(
            reader
                .classified(
                    http::Method::GET,
                    "/api/v1/skill-search?scope=private&mode=keyword&pageSize=1&page=1&q=private",
                    vec![]
                )
                .await,
            OrnnOutcome::LocalRefusal(OrnnLocalRefusal::ServiceUnavailable)
        ));
        assert!(matches!(
            reader.get("/api/v1/skill-search").await,
            Err(AppError::Forbidden(message))
                if message == "Ornn is unavailable; connect your Ornn access and retry"
        ));
        f.state.db.drop().await.unwrap();
    }
}

#[cfg(test)]
#[path = "agent_skills/org_owner_tests.rs"]
mod org_owner_tests;

#[cfg(test)]
#[path = "agent_skills/channel_guest_tests.rs"]
mod channel_guest_tests;

#[cfg(test)]
#[path = "agent_skillsets_tests.rs"]
mod skillset_tests;
