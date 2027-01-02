use super::*;

/// Private, borrowed authority carried all the way to the actual send/connect.
/// Credential preparation can await external services; it does not admit egress.
pub(crate) struct HttpEgressGuard<'a> {
    attachment: Option<AttachmentEgress<'a>>,
    skill_read: Option<SkillReadEgress<'a>>,
    guest_data: Option<GuestDataEgress<'a>>,
    model_request: Option<&'a crate::services::assistant_model_observer::ModelRequest>,
    authority: EgressAuthority<'a>,
}

struct SkillReadEgress<'a> {
    query: Option<&'a str>,
    db: &'a Database,
    auth: &'a crate::mw::auth::AuthUser,
    binding: &'a crate::services::agent_skill_service::OrnnSkillRead,
    connection: Option<&'a str>,
    method: &'a str,
    path: &'a str,
}

struct GuestDataEgress<'a> {
    db: &'a Database,
    chat: &'a acks::ChatAuthority,
    operation: Option<&'a crate::services::channel_guest_access::guest_tools::AuthorizedSheets>,
}

struct AttachmentEgress<'a> {
    db: &'a Database,
    service: &'a crate::services::mcp_service::McpToolService,
    endpoint: &'a crate::services::mcp_service::McpToolEndpoint,
    // IM adapters need the same live catalog fence, without a private upload binding.
    binding: Option<&'a crate::services::lark_attachment_tool::Binding>,
}

enum EgressAuthority<'a> {
    PersonalModel {
        base: Option<Box<HttpEgressGuard<'a>>>,
        request: &'a crate::services::assistant_platform_model::own::Dispatch,
        state: &'a crate::AppState,
        auth: &'a crate::mw::auth::AuthUser,
    },
    ZohoLark {
        base: Option<Box<HttpEgressGuard<'a>>>,
        request: &'a crate::services::zoho_lark_transfer::provider::ExactRequest,
        state: &'a crate::AppState,
        auth: &'a crate::mw::auth::AuthUser,
    },
    WorkspaceHook(&'a crate::services::assistant_workspaces::operations::recurring::Dispatch<'a>),
    ImagePublication(&'a crate::services::image_publication::transport::Effect<'a>),
    LarkRead(&'a crate::services::lark_base_attachment_read::Effect<'a>),
    Lark {
        guard: &'a super::LarkManagedGuard<'a>,
        row: &'a crate::models::lark_base_write::LarkBaseWrite,
        phase: crate::models::lark_base_write::WriteState,
    },
    AttachmentOnly,
    SkillReadOnly,
    ModelObservationOnly,
    Managed(
        &'a OwnedHttpEgressGuard,
        &'a crate::services::proxy_service::ProxyTarget,
    ),
    Assistant(AssistantEgressGuard<'a>),
    ExternalJob {
        db: &'a Database,
        job: &'a str,
        declared: &'a str,
    },
    AssistantCatalogJob {
        db: &'a Database,
        job: &'a str,
        catalog: &'a str,
    },
}

struct AssistantEgressGuard<'a> {
    admission: &'a Admission,
    db: &'a Database,
    keys: &'a crate::crypto::aes::EncryptionKeys,
    target: &'a crate::services::proxy_service::ProxyTarget,
    method: String,
    path: String,
    projection: Option<&'a HttpProjection>,
    route: Option<Option<&'a crate::services::node_routing_service::NodeRoute>>,
}

/// A detached managed exchange retains the exact server-issued authority while
/// owning its target and sharing the existing encryption provider.
pub(crate) struct OwnedHttpEgressGuard {
    funded_action: Option<Box<acks::FundedAction>>,
    db: Database,
    keys: std::sync::Arc<crate::crypto::aes::EncryptionKeys>,
    authority: Option<OwnedEgressAuthority>,
    catalog: Option<String>,
    resource_owner: String,
    method: String,
    path: String,
}

enum OwnedEgressAuthority {
    Assistant(Box<Admission>),
    AssistantCatalog(Box<acks::ChatAuthority>),
    ExternalJob { job: String, declared: String },
    AssistantCatalogJob { job: String, catalog: String },
}

impl OwnedHttpEgressGuard {
    pub(crate) fn for_managed(
        admission: Option<&Admission>,
        ingress: Option<&crate::services::machine_gateway_service::Ingress>,
        db: &Database,
        keys: std::sync::Arc<crate::crypto::aes::EncryptionKeys>,
        target: &crate::services::proxy_service::ProxyTarget,
        operation: (&str, &str),
        context: (
            &crate::services::billing::BillingRouteContext,
            &str,
            Option<&acks::ChatAuthority>,
        ),
    ) -> AppResult<Self> {
        let authority = if let Some(admission) = admission {
            let mut detached = admission.clone();
            detached.shared_detached = admission.shared_execution()?;
            Some(OwnedEgressAuthority::Assistant(Box::new(detached)))
        } else if let Some(ingress) = ingress {
            if let Some(job) = ingress.assistant_job_id() {
                Some(OwnedEgressAuthority::AssistantCatalogJob {
                    job: job.to_owned(),
                    catalog: target.service.id.clone(),
                })
            } else {
                ingress
                    .external_job_id()
                    .map(|job| OwnedEgressAuthority::ExternalJob {
                        job: job.to_owned(),
                        declared: ingress.declared_id.clone(),
                    })
            }
        } else {
            context
                .2
                .map(|chat| OwnedEgressAuthority::AssistantCatalog(Box::new(chat.clone())))
        };
        Ok(Self {
            funded_action: None,
            db: db.clone(),
            keys,
            authority,
            catalog: context.0.catalog_service_id.clone(),
            resource_owner: context.1.to_owned(),
            method: operation.0.to_owned(),
            path: operation.1.to_owned(),
        })
    }

    pub(crate) fn after_funding(mut self, action: Option<acks::FundedAction>) -> Self {
        self.funded_action = action.map(Box::new);
        self
    }

    pub(crate) async fn consume_funded_action(&mut self) -> AppResult<()> {
        let Some(action) = self.funded_action.take() else {
            return Ok(());
        };
        let Some(OwnedEgressAuthority::Assistant(admission)) = &self.authority else {
            return Err(AppError::AssistantTurnRequired);
        };
        if !admission
            .chat
            .org_agent_access
            .as_ref()
            .is_some_and(|a| a.workspace().is_some())
        {
            return Err(AppError::AssistantTurnRequired);
        }
        Box::pin(action.consume(&self.db, &admission.chat)).await
    }

    pub(crate) fn shared_execution(
        &self,
    ) -> Option<&crate::models::assistant_sharing::SharedExecution> {
        match &self.authority {
            Some(OwnedEgressAuthority::Assistant(admission)) => admission.shared_detached.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn borrowed<'a>(
        &'a self,
        target: &'a crate::services::proxy_service::ProxyTarget,
    ) -> HttpEgressGuard<'a> {
        HttpEgressGuard {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::Managed(self, target),
        }
    }

    fn revalidate<'a>(
        &'a self,
        target: &'a crate::services::proxy_service::ProxyTarget,
    ) -> futures::future::BoxFuture<'a, AppResult<()>> {
        Box::pin(async move {
            let catalog = self
                .catalog
                .as_deref()
                .ok_or_else(|| AppError::Conflict("Managed catalog unavailable".into()))?;
            let current = self
                .db
                .collection::<crate::models::downstream_service::DownstreamService>(
                    "downstream_services",
                )
                .find_one(doc! {"_id":catalog,"is_active":true})
                .await?
                .ok_or_else(|| AppError::NotFound("Managed service unavailable".into()))?;
            crate::services::telnyx_platform_service::validate_catalog(&current)?;
            // The exact connection's owner must remain eligible for its catalog
            // credential. The recipient's audience grant is an additional ceiling.
            let actor =
                crate::services::proxy_service::EffectiveActor::from_user_id(&self.resource_owner);
            let authorized = crate::services::proxy_service::authorize_master_credential(
                &self.db, &current, &actor,
            )
            .await?;
            let (method, key) =
                crate::services::platform_key_service::effective_auth(&self.db, &current).await?;
            if current.billing != target.service.billing
                || current.base_url.trim_end_matches('/') != target.base_url.trim_end_matches('/')
                || method != target.auth_method
                || key != target.auth_key_name
            {
                return Err(AppError::Conflict(
                    "Managed service execution changed".into(),
                ));
            }
            if let Some(shared) = self.shared_execution() {
                crate::services::proxy_service::authorize_master_credential(
                    &self.db,
                    &current,
                    &crate::services::proxy_service::EffectiveActor::from_user_id(&shared.actor),
                )
                .await?;
            }
            let credential = zeroize::Zeroizing::new(authorized.decrypt(&self.keys).await?);
            if credential.as_slice() != target.credential.as_bytes() {
                return Err(AppError::Conflict(
                    "Managed service credential changed".into(),
                ));
            }
            // KMS decryption can await a remote provider. Re-read the catalog
            // after it, then apply the live ACL before the final actor/job fence.
            let latest = self
                .db
                .collection::<crate::models::downstream_service::DownstreamService>(
                    "downstream_services",
                )
                .find_one(doc! {"_id":catalog,"is_active":true})
                .await?
                .ok_or_else(|| AppError::NotFound("Managed service unavailable".into()))?;
            crate::services::telnyx_platform_service::validate_catalog(&latest)?;
            if latest.billing != target.service.billing
                || latest.base_url.trim_end_matches('/') != target.base_url.trim_end_matches('/')
                || latest.credential_encrypted != current.credential_encrypted
                || latest.secret_context_versions != current.secret_context_versions
                || latest.auth_method != current.auth_method
                || latest.auth_key_name != current.auth_key_name
                || latest.auth_scheme != current.auth_scheme
                || latest.provider_config_id != current.provider_config_id
                || latest.proxy_operation_policy != target.service.proxy_operation_policy
            {
                return Err(AppError::Conflict(
                    "Managed service execution changed".into(),
                ));
            }
            crate::services::proxy_service::authorize_master_credential(&self.db, &latest, &actor)
                .await?;
            if let Some(shared) = self.shared_execution() {
                crate::services::proxy_service::authorize_master_credential(
                    &self.db,
                    &latest,
                    &crate::services::proxy_service::EffectiveActor::from_user_id(&shared.actor),
                )
                .await?;
            }
            let base = match &self.authority {
                Some(OwnedEgressAuthority::Assistant(admission)) => Some(
                    admission
                        .http_egress(&self.db, &self.keys, target, &self.method, &self.path)
                        .routed(None),
                ),
                Some(OwnedEgressAuthority::AssistantCatalog(chat)) => {
                    personal_authority(
                        &self.db,
                        chat,
                        "assistant.managed_catalog_egress",
                        Some(catalog),
                        true,
                    )
                    .await?;
                    None
                }
                Some(OwnedEgressAuthority::ExternalJob { job, declared }) => {
                    Some(HttpEgressGuard {
                        attachment: None,
                        skill_read: None,
                        guest_data: None,
                        model_request: None,
                        authority: EgressAuthority::ExternalJob {
                            db: &self.db,
                            job,
                            declared,
                        },
                    })
                }
                Some(OwnedEgressAuthority::AssistantCatalogJob { job, catalog }) => {
                    Some(HttpEgressGuard {
                        attachment: None,
                        skill_read: None,
                        guest_data: None,
                        model_request: None,
                        authority: EgressAuthority::AssistantCatalogJob {
                            db: &self.db,
                            job,
                            catalog,
                        },
                    })
                }
                None => None,
            };
            if let Some(base) = base {
                base.revalidate().await?;
            }
            Ok(())
        })
    }
}
impl Admission {
    pub(crate) fn http_egress<'a>(
        &'a self,
        db: &'a Database,
        keys: &'a crate::crypto::aes::EncryptionKeys,
        target: &'a crate::services::proxy_service::ProxyTarget,
        method: &str,
        path: &str,
    ) -> HttpEgressGuard<'a> {
        HttpEgressGuard {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::Assistant(AssistantEgressGuard {
                admission: self,
                db,
                keys,
                target,
                method: method.to_owned(),
                path: path.to_owned(),
                projection: None,
                route: None,
            }),
        }
    }
}
impl<'a> HttpEgressGuard<'a> {
    pub(crate) fn has_supervisor(&self) -> bool {
        matches!(&self.authority, EgressAuthority::Assistant(g) if g.admission.supervisor_write.is_some())
    }
    pub(crate) fn supervisor_occurrence(&self) -> Option<&str> {
        match &self.authority {
            EgressAuthority::Assistant(g) => g.admission.supervisor_write.as_ref()?.occurrence(),
            _ => None,
        }
    }
    pub(crate) async fn claim_supervisor(&self, request: &reqwest::Request) -> AppResult<()> {
        if let EgressAuthority::Assistant(g) = &self.authority
            && let Some(permit) = &g.admission.supervisor_write
        {
            permit.claim(g.db, request).await?;
        }
        Ok(())
    }

    pub(crate) fn is_zoho_lark_upload(&self) -> bool {
        matches!(&self.authority, EgressAuthority::ZohoLark { request, .. } if request.is_upload_all())
    }

    /// Only the fixed archive carries a durable wire barrier. Ordinary proxy
    /// guards retain their existing revalidation and dispatch behavior.
    pub(crate) fn begin_zoho_lark_dispatch(&self) -> futures::future::BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            if let EgressAuthority::ZohoLark { request, state, .. } = &self.authority {
                self.revalidate().await?;
                request.begin_dispatch(state).await?;
            }
            Ok(())
        })
    }

    pub(crate) fn with_personal_model(
        base: Option<Self>,
        request: Option<&'a crate::services::assistant_platform_model::own::Dispatch>,
        state: &'a crate::AppState,
        auth: &'a crate::mw::auth::AuthUser,
    ) -> Option<Self> {
        let Some(request) = request else { return base };
        Some(Self {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::PersonalModel {
                base: base.map(Box::new),
                request,
                state,
                auth,
            },
        })
    }
    pub(crate) fn with_zoho_lark_transfer(
        base: Option<Self>,
        request: Option<&'a crate::services::zoho_lark_transfer::provider::ExactRequest>,
        state: &'a crate::AppState,
        auth: &'a crate::mw::auth::AuthUser,
    ) -> Option<Self> {
        let Some(request) = request else {
            return base;
        };
        Some(Self {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::ZohoLark {
                base: base.map(Box::new),
                request,
                state,
                auth,
            },
        })
    }
    pub(crate) fn shared_stream(
        &self,
    ) -> AppResult<Option<crate::models::assistant_sharing::SharedExecution>> {
        match &self.authority {
            EgressAuthority::Assistant(guard) => guard.admission.shared_stream(&guard.method),
            _ => Ok(None),
        }
    }

    pub(crate) fn for_workspace_hook(
        guard: &'a crate::services::assistant_workspaces::operations::recurring::Dispatch<'a>,
    ) -> Self {
        Self {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::WorkspaceHook(guard),
        }
    }

    pub(crate) fn for_image_publication(
        guard: &'a crate::services::image_publication::transport::Effect<'a>,
    ) -> Self {
        Self {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::ImagePublication(guard),
        }
    }
    pub(super) fn for_lark(
        guard: &'a super::LarkManagedGuard<'a>,
        row: &'a crate::models::lark_base_write::LarkBaseWrite,
        phase: crate::models::lark_base_write::WriteState,
    ) -> Self {
        Self {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::Lark { guard, row, phase },
        }
    }
    pub(crate) fn for_lark_read(
        effect: &'a crate::services::lark_base_attachment_read::Effect<'a>,
    ) -> Self {
        Self {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::LarkRead(effect),
        }
    }
    pub(crate) fn with_attachment(
        base: Option<Self>,
        db: &'a Database,
        service: &'a crate::services::mcp_service::McpToolService,
        endpoint: &'a crate::services::mcp_service::McpToolEndpoint,
        binding: Option<&'a crate::services::lark_attachment_tool::Binding>,
    ) -> Option<Self> {
        if binding.is_none() && crate::services::lark_im_tool::kind(endpoint).is_none() {
            return base;
        }
        let mut guard = base.unwrap_or(Self {
            authority: EgressAuthority::AttachmentOnly,
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
        });
        guard.attachment = Some(AttachmentEgress {
            db,
            service,
            endpoint,
            binding,
        });
        Some(guard)
    }

    pub(crate) fn for_proxy(
        admission: Option<&'a Admission>,
        ingress: Option<&'a crate::services::machine_gateway_service::Ingress>,
        db: &'a Database,
        keys: &'a crate::crypto::aes::EncryptionKeys,
        target: &'a crate::services::proxy_service::ProxyTarget,
        method: &str,
        path: &str,
    ) -> Option<Self> {
        if let Some(admission) = admission {
            return Some(admission.http_egress(db, keys, target, method, path));
        }
        let ingress = ingress?;
        if let Some(job) = ingress.assistant_job_id() {
            return Some(Self {
                attachment: None,
                skill_read: None,
                guest_data: None,
                model_request: None,
                authority: EgressAuthority::AssistantCatalogJob {
                    db,
                    job,
                    catalog: &target.service.id,
                },
            });
        }
        Some(Self {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::ExternalJob {
                db,
                job: ingress.external_job_id()?,
                declared: &ingress.declared_id,
            },
        })
    }

    /// The final dispatch fence must also exist for catalog-only bound reads,
    /// which have no connection admission. Retain it on every transport attempt.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_skill_read(
        base: Option<Self>,
        db: &'a Database,
        auth: &'a crate::mw::auth::AuthUser,
        projection: &'a HttpProjection,
        connection: Option<&'a str>,
        method: &'a str,
        path: &'a str,
        query: Option<&'a str>,
    ) -> Option<Self> {
        let Some(binding) = projection.skill_read.as_ref() else {
            return base;
        };
        let mut guard = base.unwrap_or(Self {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: None,
            authority: EgressAuthority::SkillReadOnly,
        });
        guard.skill_read = Some(SkillReadEgress {
            query,
            db,
            auth,
            binding,
            connection,
            method,
            path,
        });
        Some(guard)
    }

    /// Catalog model routes can have no saved connection/admission guard.
    /// Their existing authority checks still run in the proxy; retain the
    /// dispatch observation at the actual send for these routes too.
    pub(crate) fn model_observation_only(
        request: Option<&'a crate::services::assistant_model_observer::ModelRequest>,
    ) -> Option<Self> {
        Some(Self {
            attachment: None,
            skill_read: None,
            guest_data: None,
            model_request: Some(request?),
            authority: EgressAuthority::ModelObservationOnly,
        })
    }

    /// Attach only at final model dispatch, after funding admission.
    pub(crate) fn observed(
        mut self,
        request: Option<&'a crate::services::assistant_model_observer::ModelRequest>,
    ) -> Self {
        self.model_request = request;
        self
    }

    pub(crate) fn with_channel_guest(
        base: Option<Self>,
        db: &'a Database,
        chat: Option<&'a acks::ChatAuthority>,
        operation: Option<&'a crate::services::channel_guest_access::guest_tools::AuthorizedSheets>,
    ) -> Option<Self> {
        let chat = match chat.filter(|chat| chat.channel_guest.is_some()) {
            Some(chat) => chat,
            None => return base,
        };
        let mut guard = base.unwrap_or(Self {
            attachment: None,
            guest_data: None,
            skill_read: None,
            model_request: None,
            authority: EgressAuthority::AttachmentOnly,
        });
        guard.guest_data = Some(GuestDataEgress {
            db,
            chat,
            operation,
        });
        Some(guard)
    }

    pub(crate) fn has_guest_data(&self) -> bool {
        self.guest_data
            .as_ref()
            .is_some_and(|guest| guest.operation.is_some())
    }

    pub(crate) async fn authorize_guest_request(
        &self,
        request: &reqwest::Request,
    ) -> AppResult<()> {
        use crate::services::channel_guest_access::policy::denied;
        let guest = self.guest_data.as_ref().ok_or_else(denied)?;
        let operation = guest.operation.ok_or_else(denied)?;
        operation.before_send(guest.db, guest.chat, request).await
    }

    pub(crate) fn projected(mut self, projection: &'a HttpProjection) -> Self {
        if let EgressAuthority::Assistant(guard) = &mut self.authority {
            guard.projection = Some(projection);
        }
        self
    }
    pub(crate) fn routed(
        mut self,
        route: Option<&'a crate::services::node_routing_service::NodeRoute>,
    ) -> Self {
        if let EgressAuthority::Assistant(guard) = &mut self.authority {
            guard.route = Some(route);
        }
        self
    }
    pub(crate) fn revalidate(&self) -> futures::future::BoxFuture<'_, AppResult<()>> {
        Box::pin(async move {
            match &self.authority {
                EgressAuthority::PersonalModel {
                    base,
                    request,
                    state,
                    auth,
                } => {
                    if let Some(base) = base {
                        base.revalidate().await?;
                    }
                    request.revalidate(state, auth).await
                }
                EgressAuthority::ZohoLark {
                    base,
                    request,
                    state,
                    auth,
                } => {
                    if let Some(base) = base {
                        base.revalidate().await?;
                    }
                    request.revalidate(state, auth).await
                }
                EgressAuthority::WorkspaceHook(guard) => guard.revalidate().await,
                EgressAuthority::ImagePublication(guard) => guard.revalidate().await,
                EgressAuthority::LarkRead(effect) => effect.revalidate().await,
                EgressAuthority::Lark { guard, row, phase } => {
                    guard.revalidate_effect(row, *phase).await
                }
                EgressAuthority::AttachmentOnly
                | EgressAuthority::SkillReadOnly
                | EgressAuthority::ModelObservationOnly => Ok(()),
                EgressAuthority::Managed(guard, target) => guard.revalidate(target).await,
                EgressAuthority::Assistant(guard) => guard.revalidate_inner().await,
                EgressAuthority::ExternalJob { db, job, declared } => {
                    crate::services::machine_gateway_service::validate_external_job(
                        db, job, declared,
                    )
                    .await
                }
                EgressAuthority::AssistantCatalogJob { db, job, catalog } => {
                    crate::services::assistant_job_service_use::validate_catalog(db, job, catalog)
                        .await
                }
            }?;
            if let Some(skill) = &self.skill_read {
                skill
                    .binding
                    .revalidate(
                        skill.db,
                        &skill.auth.user_id.to_string(),
                        skill.auth.assistant_chat.as_deref(),
                        skill.connection,
                        skill.method,
                        skill.path,
                        skill.query,
                    )
                    .await?;
            }
            if let Some(attachment) = &self.attachment {
                if let Some(binding) = attachment.binding {
                    crate::services::lark_attachment_tool::validate_binding(
                        attachment.db,
                        attachment.service,
                        attachment.endpoint,
                        binding,
                    )
                    .await?;
                } else {
                    crate::services::lark_attachment_tool::validate_contract(
                        attachment.db,
                        attachment.service,
                        attachment.endpoint,
                    )
                    .await?;
                }
            }
            if let Some(request) = self.model_request {
                request.dispatched().await?;
            }
            if let Some(guest) = &self.guest_data
                && guest.operation.is_none()
            {
                guest
                    .chat
                    .ensure_live_turn(guest.db, None, None, "assistant.channel_guest_egress")
                    .await?;
            }
            Ok(())
        })
    }
}

impl AssistantEgressGuard<'_> {
    async fn revalidate_inner(&self) -> AppResult<()> {
        self.target.require_credential_materialized()?;
        let projection = HttpProjection::default();
        // A server-held master with no node cannot fail either route
        // predicate. The immediately following personal model admission
        // reloads the connection, allowed nodes, active key and live turn.
        let server_model = self.admission.operation_identity["kind"] == "raw_inference"
            && self.admission.chat.org_agent_access.is_none()
            && !self.admission.chat.guest
            && self.admission.async_continuation.is_none()
            && self.admission.job_id.is_none()
            && crate::services::proxy_service::uses_server_held_master(self.target);
        // An explicit server route can use the same final projection for
        // exact actions. Absent routing information is not proof of a
        // server route. Node routes retain the dedicated verifier below.
        let direct_action = matches!(self.route, Some(None))
            && self.admission.operation_identity["kind"] != "raw_inference"
            && self.admission.job_id.is_none()
            && self.admission.async_continuation.is_none()
            && self.admission.api_key_id == self.admission.chat.api_key_id;
        if (server_model || direct_action)
            && self.route.flatten().is_none()
            && super::authority::personal_reader(&self.admission.chat)
            && !self.admission.bound_skill_read
            && self.admission.native_execution.is_none()
            && self.admission.operation_identity.get("pool_id").is_none()
        {
            // One post-materialization projection checks both the resolution
            // and the admission. This runs afresh on each side of billing.
            Box::pin(super::http::resolve_projected(
                self.db,
                self.keys,
                &self.admission.chat,
                &self.admission.connection,
                self.target,
                &self.method,
                &self.path,
                self.projection.unwrap_or(&projection),
                true,
                server_model,
                None,
                Some(self.admission),
            ))
            .await?;
            return Ok(());
        }
        super::http::verify_resolved_projected_inner(
            self.db,
            self.keys,
            &self.admission.chat,
            &self.admission.connection,
            self.target,
            &self.method,
            &self.path,
            self.projection.unwrap_or(&projection),
            self.admission.operation_identity["kind"] == "raw_inference"
                && !is_shared_chat(&self.admission.chat),
            self.admission.async_continuation.as_ref(),
        )
        .await?;
        if let Some(route) = self.route
            && (route.is_some() || !server_model)
        {
            super::node_routes::verify_route(
                self.db,
                &self.admission.chat,
                &self.admission.connection,
                route,
                self.target,
                self.admission.async_continuation.as_ref(),
            )
            .await?;
        }
        self.admission
            .revalidate(self.db, &self.admission.connection, Some(self.target))
            .await?;
        // Credential resolution above can await KMS or refresh. Keep readiness
        // and the durable stream fence at the last pre-dispatch boundary too.
        if is_shared_chat(&self.admission.chat)
            && (self.method == "CONNECT"
                || matches!(
                    self.admission.operation_identity["transport"].as_str(),
                    Some("websocket" | "connect")
                ))
        {
            if self.route.flatten().is_some() {
                return Err(AppError::Forbidden(
                    "Shared streams require server transport".into(),
                ));
            }
            let binding = self
                .admission
                .shared_stream(&self.method)?
                .ok_or_else(|| AppError::Forbidden("Shared stream admission required".into()))?;
            crate::services::shared_agent_transport::revalidate(self.db, &binding).await?;
        }
        Ok(())
    }
}
