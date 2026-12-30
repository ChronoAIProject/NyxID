use crate::models::service_billing::{BillingMetric, ResaleSpec, ServiceBilling};
use crate::models::usage_meter::CredentialClass;

use super::route_inventory::BillingIngress;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BillingLane {
    Byok,
    PlatformKey,
}

impl BillingLane {
    pub fn for_credential(class: CredentialClass) -> Option<Self> {
        match class {
            CredentialClass::NyxidPlatformOauthApp
            | CredentialClass::UserOwned
            | CredentialClass::AgentOverrideUserOwned
            | CredentialClass::NodeManaged => Some(Self::Byok),
            CredentialClass::NyxidManagedMaster => Some(Self::PlatformKey),
            CredentialClass::NoAuth => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Byok => "Your own key (BYOK)",
            Self::PlatformKey => "NyxID platform key",
        }
    }

    fn pricing(
        self,
        billing: &ServiceBilling,
    ) -> Option<&crate::models::service_billing::LanePricing> {
        match self {
            Self::Byok => billing.byok_pricing.as_ref(),
            Self::PlatformKey => billing.platform_key_pricing.as_ref(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeIntent {
    Direct,
    Node,
    NodeWithFallback,
}

#[derive(Clone, Debug)]
pub struct BillingRouteContext {
    pub(crate) cleanup: Option<crate::services::async_service_operation::WorkspaceCleanup>,
    pub(crate) workspace: Option<std::sync::Arc<crate::services::guild::organization::Payer>>,
    pub(crate) model_tariff: Option<Box<super::model_tariffs::SelectedTariff>>,
    pub(crate) org_channel_guest: Option<crate::services::org_channel_service::GuestPayer>,
    pub ingress: BillingIngress,
    pub pool_attempt: Option<crate::models::usage_meter::PoolAttemptAccounting>,
    pub machine_usage: Option<crate::models::usage_meter::MachineUsageAttribution>,
    /// An internal durable public call reservation; never accepted from HTTP.
    pub(crate) public_admission: Option<PublicBillingAdmission>,
    /// Internal readiness probe uses the same durable funding transaction.
    pub(crate) public_probe: bool,
    pub(crate) managed_admission: Option<ManagedBillingAdmission>,
    pub(crate) managed_billing: Option<ServiceBilling>,
    pub billing_request_id: String,
    pub billing_owner_id: String,
    pub actor_user_id: String,
    pub api_key_id: Option<String>,
    pub(crate) turn_usage: Option<Box<crate::models::usage_meter::TurnUsageIdentity>>,
    pub(crate) requested_model_label: Option<String>,
    direct_model_execution: bool,
    pub(crate) assistant_source: Option<String>,
    pub user_service_id: Option<String>,
    pub catalog_service_id: Option<String>,
    pub service_slug: Option<String>,
    pub node_intent: NodeIntent,
    pub auth_method: String,
    pub credential_class: CredentialClass,
    pub platform_metric: BillingMetric,
    pub platform_lago_metric_code: String,
    /// Operation key whose price replaced the primary request rate.
    pub operation: Option<String>,
    /// Synced operation prices of the selected, synced Requests lane:
    /// `(operation key, Lago metric code)`.
    operation_prices: Vec<(String, String)>,
    pub resale: Option<ResaleSpec>,
    /// Additional platform rows, each with independent funding and Lago identity.
    pub platform_components: Vec<ResaleSpec>,
    pub capture_tokens: bool,
    pub request_bytes: i64,
    /// Purpose-confined public text execution reserves its bounded full response.
    native_text_bound: Option<(i64, i64, i64)>,
    llm_token_bound: Option<super::llm_bound::LlmTokenBound>,
    model_invocation_bound: bool,
    pub requested_images: i64,
    /// Duration reserved before forwarding a voice window. Ordinary routes use zero.
    pub requested_voice_seconds: i64,
    pub voice_initial_window: bool,
    /// Admin opt-in from the service's billing config: only services
    /// explicitly marked platform_billable charge the platform layer.
    pub(crate) service_platform_billable: bool,
    lane_pricing_configured: bool,
    pub(crate) platform_metered: bool,
    pub(crate) platform_billable: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PublicBillingAdmission {
    pub call_id: String,
    pub model_id: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug)]
pub(crate) struct ManagedBillingAdmission {
    pub execution_id: String,
    pub route_digest: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

impl BillingRouteContext {
    /// Platform inference is funded at the inner gateway. Keep distinct non-token
    /// orchestration prices, but never charge the outer copy of model usage.
    pub(crate) fn with_platform_model_orchestration(
        mut self,
        _proof: &crate::services::assistant_platform_model::Orchestration,
    ) -> Self {
        if self.platform_metric.is_token_family() || self.platform_metric == BillingMetric::Images {
            self.platform_billable = false;
            self.service_platform_billable = false;
        }
        self.platform_components
            .retain(|c| !c.metric.is_token_family() && c.metric != BillingMetric::Images);
        self
    }

    /// Called after normal resource authorization/payer resolution, before
    /// reservation. Personal-agent guests consume their owner's budget even
    /// for org connections; the typed org-channel guest instead retains its
    /// verified org payer and exact binding budget. The chat authority
    /// comes from the live thread key, never a channel sender or request body.
    pub(crate) fn with_assistant_payer(
        mut self,
        chat: Option<&crate::services::assistant_acknowledgement_service::ChatAuthority>,
    ) -> Self {
        self.workspace = chat
            .and_then(|c| c.org_agent_access.as_ref())
            .and_then(|a| a.workspace())
            .map(|w| w.payer.clone());
        self.org_channel_guest = chat
            .and_then(|c| c.org_agent_access.as_ref())
            .and_then(|a| a.channel())
            .and_then(|c| c.guest_payer());
        if self.org_channel_guest.is_none()
            && let Some(chat) = chat.filter(|c| c.guest)
        {
            self.billing_owner_id.clone_from(&chat.user_id);
        }
        if let Some(chat) = chat.filter(|c| c.user_id == self.billing_owner_id) {
            self.turn_usage.clone_from(&chat.turn_usage);
        }
        self
    }

    pub(crate) fn with_assistant_provenance(
        mut self,
        verified: bool,
        orchestration: bool,
        model_execution: bool,
    ) -> Self {
        self.direct_model_execution = model_execution && !verified && !orchestration;
        self.assistant_source = Some(
            if orchestration {
                "orchestration"
            } else if verified {
                if model_execution { "model" } else { "tool" }
            } else {
                "other"
            }
            .into(),
        );
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        ingress: BillingIngress,
        billing_request_id: String,
        billing_owner_id: String,
        actor_user_id: String,
        api_key_id: Option<String>,
        user_service_id: Option<String>,
        catalog_service_id: Option<String>,
        service_slug: Option<String>,
        node_intent: NodeIntent,
        auth_method: String,
        credential_class: CredentialClass,
        platform_metric: BillingMetric,
        service_billing: Option<&ServiceBilling>,
        resale_enabled: bool,
    ) -> Self {
        let resale = resale_enabled
            .then(|| {
                service_billing
                    .and_then(ServiceBilling::active_resale_spec)
                    .filter(|_| credential_class == CredentialClass::NyxidManagedMaster)
            })
            .flatten();
        let mut service_platform_billable =
            service_billing.is_some_and(|billing| billing.platform_billable);
        let legacy_metric_code = super::meter::platform_metric_code(platform_metric);
        let mut platform_lago_metric_code = service_billing
            .map(|billing| billing.active_platform_metric_code(legacy_metric_code))
            .unwrap_or(legacy_metric_code)
            .to_string();

        let mut platform_components = Vec::new();
        let mut operation_prices = Vec::new();
        let mut platform_metric = platform_metric;
        if let Some(billing) =
            service_billing.filter(|b| b.byok_pricing.is_some() || b.platform_key_pricing.is_some())
        {
            let lane = BillingLane::for_credential(credential_class)
                .and_then(|lane| lane.pricing(billing));
            if let Some(lane) = lane {
                use crate::models::service_billing::PricingSyncStatus;
                // Until the primary syncs, the entire lane uses legacy billing.
                // Once synced, extra components never re-enable the fallback.
                if lane.sync_status == PricingSyncStatus::Synced {
                    service_platform_billable = true;
                    platform_metric = lane.metric;
                    platform_lago_metric_code = lane.lago_metric_code.clone();
                    platform_components = lane
                        .components
                        .iter()
                        .filter(|component| component.sync_status == PricingSyncStatus::Synced)
                        .map(|component| ResaleSpec {
                            metric: component.metric,
                            lago_metric_code: component.lago_metric_code.clone(),
                        })
                        .collect();
                    if lane.metric == BillingMetric::Requests {
                        operation_prices = lane
                            .operations
                            .iter()
                            .filter(|price| price.sync_status == PricingSyncStatus::Synced)
                            .map(|price| (price.operation.clone(), price.lago_metric_code.clone()))
                            .collect();
                    }
                }
            } else {
                service_platform_billable = false;
            }
        }
        // Apply the opt-in after lane selection so a BYOK lane cannot bypass it.
        if service_billing.is_some_and(|billing| billing.platform_charge_nyxid_credentials_only)
            && !matches!(
                credential_class,
                CredentialClass::NyxidManagedMaster | CredentialClass::NyxidPlatformOauthApp
            )
        {
            service_platform_billable = false;
        }
        Self {
            public_admission: None,
            public_probe: false,
            managed_admission: None,
            managed_billing: service_billing
                .filter(|billing| billing.managed_execution.is_some())
                .cloned(),
            ingress,
            pool_attempt: None,
            machine_usage: None,
            billing_request_id,
            billing_owner_id,
            actor_user_id,
            api_key_id,
            assistant_source: Some("other".into()),
            turn_usage: None,
            requested_model_label: None,
            direct_model_execution: false,
            org_channel_guest: None,
            cleanup: None,
            workspace: None,
            user_service_id,
            catalog_service_id,
            service_slug,
            node_intent,
            auth_method,
            credential_class,
            platform_metric,
            platform_lago_metric_code,
            operation: None,
            operation_prices,
            resale,
            platform_components,
            capture_tokens: platform_metric.is_token_family()
                || platform_metric == BillingMetric::Images
                || service_billing.is_some_and(|billing| {
                    [
                        billing.byok_pricing.as_ref(),
                        billing.platform_key_pricing.as_ref(),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|lane| {
                        lane.metric.is_token_family()
                            || lane.metric == BillingMetric::Images
                            || lane.components.iter().any(|c| {
                                c.metric.is_token_family() || c.metric == BillingMetric::Images
                            })
                    })
                }),
            model_tariff: None,
            request_bytes: 0,
            native_text_bound: None,
            llm_token_bound: None,
            model_invocation_bound: false,
            requested_images: 1,
            requested_voice_seconds: 0,
            voice_initial_window: false,
            service_platform_billable,
            lane_pricing_configured: service_billing
                .is_some_and(|b| b.byok_pricing.is_some() || b.platform_key_pricing.is_some()),
            platform_metered: false,
            platform_billable: false,
        }
    }

    /// A validated model replaces the complete lane. No base/operation/resale
    /// price survives. Finite per-code bounds are reserved without estimates.
    pub fn with_model_tariff(
        mut self,
        selected: super::model_tariffs::SelectedTariff,
    ) -> crate::errors::AppResult<Self> {
        let t = selected.tariff();
        if self.catalog_service_id.as_deref() != Some(&t.service_id)
            || self.resale.is_some()
            || self.pool_attempt.is_some()
            || self.public_admission.is_some()
            || self.managed_admission.is_some()
            || !matches!(
                (BillingLane::for_credential(self.credential_class), t.lane),
                (
                    Some(BillingLane::Byok),
                    crate::models::platform_model_tariff::TariffLane::Byok
                ) | (
                    Some(BillingLane::PlatformKey),
                    crate::models::platform_model_tariff::TariffLane::PlatformKey
                )
            )
        {
            return Err(super::model_tariffs::unavailable("incompatible_route"));
        }
        let first = t
            .components
            .first()
            .ok_or_else(|| super::model_tariffs::unavailable("empty_tariff"))?;
        self.platform_metric = first.metric;
        self.platform_lago_metric_code = first.lago_metric_code.clone();
        self.platform_components = t
            .components
            .iter()
            .skip(1)
            .map(|c| ResaleSpec {
                metric: c.metric,
                lago_metric_code: c.lago_metric_code.clone(),
            })
            .collect();
        self.operation = None;
        self.operation_prices.clear();
        self.capture_tokens = t.contract.tokens;
        self.service_platform_billable = selected.paid();
        self.lane_pricing_configured = true;
        self.platform_metered = true;
        self.platform_billable = selected.paid();
        self.model_tariff = Some(Box::new(selected));
        Ok(self)
    }

    /// Whether the selected lane prices any operation, so callers resolve
    /// the request's operation only when it can change the charge.
    pub fn prices_operations(&self) -> bool {
        !self.operation_prices.is_empty()
    }

    /// Synced operation prices of the selected lane: `(operation, Lago metric code)`.
    pub(crate) fn operation_prices(&self) -> &[(String, String)] {
        &self.operation_prices
    }

    /// Replaces the primary request rate with the operation's synced price.
    /// Unpriced, pending and failed operations keep the primary rate.
    pub fn with_operation(mut self, operation: Option<&str>) -> Self {
        if let Some(operation) = operation
            && let Some((key, code)) = self
                .operation_prices
                .iter()
                .find(|(key, _)| key == operation)
        {
            self.platform_lago_metric_code = code.clone();
            self.operation = Some(key.clone());
        }
        self
    }

    pub(crate) fn require_platform_price(&self) -> crate::errors::AppResult<()> {
        if self.service_platform_billable {
            return Ok(());
        }
        let slug = self.service_slug.as_deref().unwrap_or("unknown");
        let lane = BillingLane::for_credential(self.credential_class)
            .map_or("None (meter only)", BillingLane::label);
        let traffic = if self.credential_class == CredentialClass::NyxidPlatformOauthApp {
            " used by shared-app channel traffic"
        } else {
            ""
        };
        let cause = if self.lane_pricing_configured {
            format!(
                "has no synced price on the {lane} lane{traffic}; configure a Requests price there"
            )
        } else {
            format!(
                "has no lane prices and legacy platform billing is disabled; enable legacy Requests billing or configure a synced Requests price on the {lane} lane{traffic}"
            )
        };
        Err(crate::errors::AppError::BillingNotConfigured(format!(
            "The service ({slug}) {cause}"
        )))
    }

    pub(crate) fn set_requested_model(&mut self, model: Option<&str>) {
        if self.direct_model_execution && self.turn_usage.is_none() {
            self.requested_model_label = model
                .filter(|s| crate::services::llm_usage_service::valid_model_identifier(s))
                .map(str::to_owned);
        }
    }

    pub(crate) fn capture_requested_model(&mut self, body: &[u8]) {
        #[derive(serde::Deserialize)]
        struct Selection<'a> {
            model: &'a str,
        }
        if self.direct_model_execution {
            let selection = serde_json::from_slice::<Selection<'_>>(body).ok();
            self.set_requested_model(selection.map(|s| s.model));
        }
    }

    pub fn with_request_body(mut self, body: Option<&[u8]>) -> Self {
        self.request_bytes = body.map_or(0, |b| i64::try_from(b.len()).unwrap_or(i64::MAX));
        self.requested_images = if self
            .platform_specs()
            .any(|(metric, _)| metric == BillingMetric::Images)
        {
            body.and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
                .and_then(|value| value.get("n").and_then(serde_json::Value::as_i64))
                .unwrap_or(1)
                .max(1)
        } else {
            1
        };
        self
    }

    /// Ordinary text ingress opts in explicitly; dedicated execution keeps its own bounds.
    pub(crate) fn with_llm_request_bound(
        mut self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        content_length: Option<u64>,
        body_limit: usize,
    ) -> Self {
        let Some(protocol) = super::llm_bound::protocol(method, path) else {
            return self.with_request_body(body);
        };
        let (bound, images) =
            super::llm_bound::estimate(protocol, body, content_length, body_limit);
        self.request_bytes = body.map_or(0, |b| i64::try_from(b.len()).unwrap_or(i64::MAX));
        self.llm_token_bound = Some(bound);
        self.requested_images = if self
            .platform_specs()
            .any(|(m, _)| m == BillingMetric::Images)
        {
            images
        } else {
            1
        };
        self
    }

    pub(crate) fn has_llm_token_bound(&self, metric: BillingMetric) -> bool {
        self.llm_token_bound.is_some()
            && matches!(
                metric,
                BillingMetric::Tokens | BillingMetric::InputTokens | BillingMetric::OutputTokens
            )
    }

    /// Only the validated stateless gateway executes one candidate and one invocation.
    pub(crate) fn with_model_invocation_bound(mut self) -> Self {
        self.model_invocation_bound = true;
        self
    }

    pub(crate) fn model_component_ceiling(
        &self,
        component: &crate::models::platform_model_tariff::TariffComponent,
    ) -> i64 {
        use crate::models::platform_model_tariff::Selector;
        let Some(selected) = self
            .model_tariff
            .as_ref()
            .filter(|_| self.model_invocation_bound)
        else {
            return component.max_quantity;
        };
        let bounds = &selected.tariff().bounds;
        let ceiling = match component.selector {
            Selector::Output
            | Selector::Reasoning
            | Selector::ImageOutput
            | Selector::AudioOutput => bounds.max_output_tokens,
            Selector::Images => bounds.max_images,
            Selector::Requests => 1,
            _ => bounds.max_input_tokens,
        };
        component.max_quantity.min(ceiling)
    }

    /// The tariff may cover more candidates or invocations than this route reserved.
    pub(crate) fn model_usage(
        &self,
        evidence: &super::model_usage::Evidence,
    ) -> crate::errors::AppResult<crate::models::service_billing::PlatformUsage> {
        let selected = self
            .model_tariff
            .as_ref()
            .ok_or_else(|| super::model_tariffs::unavailable("missing_tariff"))?;
        let usage = selected.usage(evidence)?;
        let vector = usage
            .model_charges
            .as_ref()
            .ok_or_else(|| super::model_tariffs::unavailable("missing_usage_evidence"))?;
        if selected.tariff().components.iter().any(|c| {
            vector
                .quantities
                .get(&c.lago_metric_code)
                .is_none_or(|n| *n < 0 || *n > self.model_component_ceiling(c))
        }) {
            return Err(super::model_tariffs::unavailable("invalid_usage_evidence"));
        }
        Ok(usage)
    }

    pub fn platform_specs(&self) -> impl Iterator<Item = (BillingMetric, &str)> {
        std::iter::once((
            self.platform_metric,
            self.platform_lago_metric_code.as_str(),
        ))
        .chain(
            self.platform_components
                .iter()
                .map(|c| (c.metric, c.lago_metric_code.as_str())),
        )
    }

    pub(crate) fn with_native_text_bound(
        mut self,
        input: i64,
        output: i64,
        response_bytes: i64,
    ) -> Self {
        self.native_text_bound = Some((input.max(1), output.max(1), response_bytes.max(1)));
        self
    }

    pub(crate) fn has_native_text_bound(&self) -> bool {
        self.native_text_bound.is_some()
    }

    pub fn estimated_quantity(&self, metric: BillingMetric) -> i64 {
        if let Some((input, output, response_bytes)) = self.native_text_bound {
            return match metric {
                BillingMetric::Tokens => input.saturating_add(output),
                BillingMetric::InputTokens
                | BillingMetric::CacheReadTokens
                | BillingMetric::CacheWriteTokens => input,
                BillingMetric::OutputTokens => output,
                BillingMetric::Requests => 1,
                BillingMetric::Bytes => self.request_bytes.saturating_add(response_bytes),
                BillingMetric::Images | BillingMetric::VoiceSeconds => 0,
                // Machine runtime is reserved only by dedicated admission.
                BillingMetric::ReasoningTokens
                | BillingMetric::ImageInputTokens
                | BillingMetric::ImageOutputTokens
                | BillingMetric::AudioInputTokens
                | BillingMetric::AudioOutputTokens
                | BillingMetric::MachineRunningSeconds
                | BillingMetric::SandboxCpuMillisSeconds
                | BillingMetric::SandboxMemoryMibSeconds
                | BillingMetric::SandboxDiskGibSeconds => 0,
            };
        }
        if let Some(bound) = self.llm_token_bound {
            match metric {
                BillingMetric::Tokens => return bound.input.saturating_add(bound.output),
                BillingMetric::InputTokens => return bound.input,
                BillingMetric::OutputTokens => return bound.output,
                _ => {}
            }
        }
        if self.requested_voice_seconds > 0 {
            return match metric {
                BillingMetric::VoiceSeconds => self.requested_voice_seconds,
                BillingMetric::Requests => i64::from(self.voice_initial_window),
                _ => 0,
            };
        }
        match metric {
            BillingMetric::Tokens | BillingMetric::InputTokens | BillingMetric::OutputTokens => {
                crate::services::llm_usage_service::estimate_tokens_from_bytes(self.request_bytes)
            }
            BillingMetric::Images => self.requested_images,
            BillingMetric::VoiceSeconds => self.requested_voice_seconds.max(0),
            // Dedicated Machine admission reserves a finite runtime window.
            BillingMetric::ReasoningTokens
            | BillingMetric::ImageInputTokens
            | BillingMetric::ImageOutputTokens
            | BillingMetric::AudioInputTokens
            | BillingMetric::AudioOutputTokens
            | BillingMetric::MachineRunningSeconds
            | BillingMetric::SandboxCpuMillisSeconds
            | BillingMetric::SandboxMemoryMibSeconds
            | BillingMetric::SandboxDiskGibSeconds => 0,
            // Cache quantities are already covered by the input estimate.
            BillingMetric::CacheReadTokens
            | BillingMetric::CacheWriteTokens
            | BillingMetric::Requests
            | BillingMetric::Bytes => 1,
        }
    }

    pub(crate) fn with_platform_metering(mut self, platform_billable: bool) -> Self {
        self.platform_metered = true;
        self.platform_billable = platform_billable;
        self
    }

    pub(crate) fn platform_metered(&self) -> bool {
        self.platform_metered
    }

    pub(crate) fn has_billable_layers(&self) -> bool {
        self.platform_billable || self.resale.is_some()
    }

    pub fn is_metered(&self) -> bool {
        self.platform_metered || self.resale.is_some()
    }
}

#[cfg(test)]
mod tests {
    use crate::models::service_billing::{BillingMetric, ServiceBilling};
    use crate::models::usage_meter::CredentialClass;
    use crate::services::billing::route_context::{BillingRouteContext, NodeIntent};
    use crate::services::billing::route_inventory::BillingIngress;

    #[test]
    fn guest_1995_payer_is_agent_owner_and_owner_resource_billing_is_unchanged() {
        use crate::services::assistant_acknowledgement_service::ChatAuthority;
        let mut chat = ChatAuthority {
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
            org_agent_access: None,
            turn_id: Some("turn".into()),
            turn_stopped: false,
            turn_live: true,
            machine_node_ids: vec![],
            saved_login_ids: vec![],
            conversation_id: "thread".into(),
            user_id: "actor-1".into(),
            api_key_id: "api-key-1".into(),
            role: crate::models::assistant_conversation::AgentRole::Subagent,
            agent_id: "agent".into(),
            agent_name: "specialist".into(),
            guest: false,
            confirmation_policy: None,
            report_to: None,
            with_nyxbot: false,
        };
        for credential in [
            CredentialClass::NyxidManagedMaster,
            CredentialClass::UserOwned,
        ] {
            let resolved = context_for(credential);
            assert_eq!(
                resolved.clone().with_assistant_payer(None).billing_owner_id,
                "owner-1"
            );
            chat.guest = false;
            assert_eq!(
                resolved
                    .clone()
                    .with_assistant_payer(Some(&chat))
                    .billing_owner_id,
                "owner-1"
            );
            chat.guest = true;
            for ingress in [
                BillingIngress::Proxy,
                BillingIngress::LlmGateway,
                BillingIngress::LlmProvider,
                BillingIngress::Mcp,
            ] {
                let mut guest = resolved.clone();
                guest.ingress = ingress;
                let guest = guest.with_assistant_payer(Some(&chat));
                let row = crate::services::billing::meter::reserved_row(
                    &guest,
                    crate::models::usage_meter::BillingLayer::Platform,
                    BillingMetric::Requests,
                    "requests".into(),
                    None,
                    None,
                );
                assert_eq!(row.billing_owner_id, chat.user_id);
                assert_eq!(row.actor_user_id, resolved.actor_user_id);
                assert_eq!(row.credential_class, credential);
                assert_eq!(row.user_service_id, resolved.user_service_id);
            }
        }
    }

    #[test]
    fn shared_recipient_never_uses_guest_owner_payer_override() {
        use crate::services::assistant_acknowledgement_service::ChatAuthority;
        let chat = ChatAuthority {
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
            org_agent_access: None,
            turn_id: Some("turn".into()),
            turn_stopped: false,
            turn_live: true,
            machine_node_ids: vec![],
            saved_login_ids: vec![],
            conversation_id: "thread".into(),
            user_id: "recipient-1".into(),
            api_key_id: "api-key-1".into(),
            role: crate::models::assistant_conversation::AgentRole::Subagent,
            agent_id: "agent".into(),
            agent_name: "specialist".into(),
            guest: false,
            confirmation_policy: None,
            report_to: None,
            with_nyxbot: false,
        };
        for ingress in [
            BillingIngress::Proxy,
            BillingIngress::LlmGateway,
            BillingIngress::LlmProvider,
            BillingIngress::Mcp,
        ] {
            let mut context = context_for(CredentialClass::UserOwned);
            context.ingress = ingress;
            assert_eq!(
                context.with_assistant_payer(Some(&chat)).billing_owner_id,
                "owner-1",
                "shared recipients must use the resolver's caller payer"
            );
        }
    }

    #[test]
    fn nyxbot_provenance_uses_trusted_context_and_keeps_orchestration_separate() {
        for (verified, parent, execution, expected) in [
            (true, false, true, "model"),
            (true, false, false, "tool"),
            (false, true, true, "orchestration"),
            (false, false, true, "other"),
        ] {
            let ctx = context_for(CredentialClass::UserOwned)
                .with_assistant_provenance(verified, parent, execution);
            let row = crate::services::billing::meter::reserved_row(
                &ctx,
                crate::models::usage_meter::BillingLayer::Platform,
                BillingMetric::Requests,
                "requests".into(),
                None,
                None,
            );
            assert_eq!(row.assistant_source.as_deref(), Some(expected));
        }
    }
    #[test]
    fn model_readout_accepts_only_a_direct_callers_selected_identifier() {
        for (verified, outer, execution, expected) in [
            (true, false, true, None),
            (false, true, true, None),
            (false, false, false, None),
            (false, false, true, Some("chosen-name")),
        ] {
            let mut ctx = context_for(CredentialClass::UserOwned)
                .with_assistant_provenance(verified, outer, execution);
            ctx.capture_requested_model(br#"{"model":"chosen-name"}"#);
            assert_eq!(ctx.requested_model_label.as_deref(), expected);
            ctx.capture_requested_model(br#"{"response":{"model":"reported-name"}}"#);
            assert!(ctx.requested_model_label.is_none());
        }
    }

    fn context_for(credential_class: CredentialClass) -> BillingRouteContext {
        let billing = ServiceBilling {
            managed_execution: None,
            platform_billable: false,
            platform_charge_nyxid_credentials_only: false,
            platform_metric: None,
            platform_pricing: None,
            platform_pricing_cleanup_metric_code: None,
            byok_pricing: None,
            platform_key_pricing: None,
            byok_pricing_cleanup_metric_code: None,
            platform_key_pricing_cleanup_metric_code: None,
            component_cleanup_metric_codes: Vec::new(),
            resale_billable: true,
            resale_metric: BillingMetric::Tokens,
            lago_resale_metric_code: Some("resale_tokens".to_string()),
        };
        BillingRouteContext::new(
            BillingIngress::Proxy,
            "request-1".to_string(),
            "owner-1".to_string(),
            "actor-1".to_string(),
            Some("api-key-1".to_string()),
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("llm-test".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            credential_class,
            BillingMetric::Requests,
            Some(&billing),
            true,
        )
    }

    #[test]
    fn required_price_reports_lane_and_legacy_configuration() {
        use crate::errors::AppError;
        for (class, label) in [
            (
                CredentialClass::NyxidPlatformOauthApp,
                "Your own key (BYOK)",
            ),
            (CredentialClass::NyxidManagedMaster, "NyxID platform key"),
        ] {
            let mut ctx = context_for(class);
            ctx.service_slug = Some("api-twitter".into());
            for lane_mode in [false, true] {
                ctx.lane_pricing_configured = lane_mode;
                let Err(AppError::BillingNotConfigured(message)) = ctx.require_platform_price()
                else {
                    panic!("missing price must fail closed");
                };
                assert!(message.contains("api-twitter"));
                assert!(message.contains(label));
                assert!(message.contains("Requests"));
                assert_eq!(
                    message.contains("no lane prices and legacy platform billing is disabled"),
                    !lane_mode
                );
            }
            ctx.service_platform_billable = true;
            assert!(ctx.require_platform_price().is_ok());
        }
    }

    #[test]
    fn lane_selection_uses_final_credential_and_supersedes_legacy() {
        use crate::models::service_billing::{LanePricing, PricingSyncStatus};
        let lane = |metric, code: &str| LanePricing {
            model_prices: Vec::new(),
            components: Vec::new(),
            operations: Vec::new(),
            metric,
            credits_per_unit: "0.125".into(),
            lago_metric_code: code.into(),
            sync_status: PricingSyncStatus::Synced,
            sync_error: None,
        };
        for credential in [
            CredentialClass::NyxidPlatformOauthApp,
            CredentialClass::UserOwned,
            CredentialClass::AgentOverrideUserOwned,
            CredentialClass::NodeManaged,
            CredentialClass::NyxidManagedMaster,
            CredentialClass::NoAuth,
        ] {
            for restricted in [false, true] {
                for byok in [false, true] {
                    for platform in [false, true] {
                        let billing = ServiceBilling {
                            platform_billable: true,
                            platform_charge_nyxid_credentials_only: restricted,
                            byok_pricing: byok.then(|| lane(BillingMetric::Requests, "byok")),
                            platform_key_pricing: platform
                                .then(|| lane(BillingMetric::Tokens, "pk")),
                            ..Default::default()
                        };
                        let ctx = BillingRouteContext::new(
                            BillingIngress::Proxy,
                            "req".into(),
                            "owner".into(),
                            "owner".into(),
                            None,
                            None,
                            None,
                            None,
                            NodeIntent::Direct,
                            "bearer".into(),
                            credential,
                            BillingMetric::Bytes,
                            Some(&billing),
                            false,
                        );
                        let expected = match credential {
                            CredentialClass::NyxidManagedMaster if platform => {
                                Some((BillingMetric::Tokens, "pk"))
                            }
                            CredentialClass::NyxidPlatformOauthApp
                            | CredentialClass::UserOwned
                            | CredentialClass::AgentOverrideUserOwned
                            | CredentialClass::NodeManaged
                                if byok =>
                            {
                                Some((BillingMetric::Requests, "byok"))
                            }
                            _ => None,
                        };
                        let eligible = !restricted
                            || matches!(
                                credential,
                                CredentialClass::NyxidManagedMaster
                                    | CredentialClass::NyxidPlatformOauthApp
                            );
                        if let Some((metric, code)) = expected {
                            assert_eq!(ctx.service_platform_billable, eligible);
                            assert_eq!(ctx.platform_metric, metric);
                            assert_eq!(ctx.platform_lago_metric_code, code);
                        } else {
                            assert_eq!(
                                ctx.service_platform_billable,
                                !byok && !platform && eligible
                            );
                        }
                    }
                }
            }
        }
        let mut billing = ServiceBilling {
            platform_billable: true,
            byok_pricing: Some(lane(BillingMetric::Requests, "byok")),
            ..Default::default()
        };
        for status in [PricingSyncStatus::Pending, PricingSyncStatus::Failed] {
            billing.byok_pricing.as_mut().unwrap().sync_status = status;
            let ctx = BillingRouteContext::new(
                BillingIngress::Proxy,
                "req".into(),
                "owner".into(),
                "owner".into(),
                None,
                None,
                None,
                None,
                NodeIntent::Direct,
                "bearer".into(),
                CredentialClass::UserOwned,
                BillingMetric::Bytes,
                Some(&billing),
                false,
            );
            assert!(ctx.service_platform_billable);
            assert_eq!(ctx.platform_lago_metric_code, "platform_bytes");
        }
    }

    #[test]
    fn primary_sync_selects_components_or_legacy_without_additive_fallback() {
        use crate::models::service_billing::{LanePricing, PricingSyncStatus};
        let mut billing: ServiceBilling = serde_json::from_value(serde_json::json!({
            "platform_billable": true,
            "byok_pricing": {"metric":"input_tokens", "credits_per_unit":"0.01", "lago_metric_code":"primary", "sync_status":"synced", "components":[
                {"metric":"output_tokens", "credits_per_unit":"0.02", "lago_metric_code":"output", "sync_status":"synced"},
                {"metric":"images", "credits_per_unit":"1", "lago_metric_code":"images", "sync_status":"pending"},
                {"metric":"cache_read_tokens", "credits_per_unit":"0.001", "lago_metric_code":"cache", "sync_status":"failed"}
            ]}
        })).unwrap();
        let context = |billing: &ServiceBilling| {
            BillingRouteContext::new(
                BillingIngress::Proxy,
                "request".into(),
                "owner".into(),
                "actor".into(),
                None,
                None,
                None,
                None,
                NodeIntent::Direct,
                "bearer".into(),
                CredentialClass::UserOwned,
                BillingMetric::Requests,
                Some(billing),
                false,
            )
            .with_request_body(Some(br#"{"n":3}"#))
        };
        let ctx = context(&billing);
        assert_eq!(
            ctx.platform_specs().collect::<Vec<_>>(),
            vec![
                (BillingMetric::InputTokens, "primary"),
                (BillingMetric::OutputTokens, "output")
            ]
        );
        assert_eq!(ctx.requested_images, 1); // Unsynced image prices do not parse n.
        assert!(ctx.estimated_quantity(BillingMetric::CacheReadTokens) > 0);
        assert!(ctx.capture_tokens);
        billing.platform_billable = false;
        assert_eq!(context(&billing).platform_specs().count(), 2);
        let LanePricing { components, .. } = billing.byok_pricing.as_mut().unwrap();
        for component in components {
            component.sync_status = PricingSyncStatus::Synced;
        }
        assert_eq!(context(&billing).platform_specs().count(), 4);
        assert_eq!(context(&billing).requested_images, 3);
        for legacy_enabled in [false, true] {
            billing.platform_billable = legacy_enabled;
            for status in [PricingSyncStatus::Pending, PricingSyncStatus::Failed] {
                billing.byok_pricing.as_mut().unwrap().sync_status = status;
                let ctx = context(&billing);
                assert_eq!(ctx.service_platform_billable, legacy_enabled);
                assert_eq!(
                    ctx.platform_specs().collect::<Vec<_>>(),
                    vec![(BillingMetric::Requests, "platform_requests")]
                );
                assert_eq!(ctx.requested_images, 1);
                assert!(ctx.capture_tokens);
            }
        }
        billing.byok_pricing.as_mut().unwrap().sync_status = PricingSyncStatus::Synced;
        assert!(
            context(&billing)
                .platform_specs()
                .all(|(metric, _)| metric != BillingMetric::Tokens)
        );
    }

    #[test]
    fn component_estimates_do_not_reserve_the_prompt_again_for_caches() {
        let ctx = context_for(CredentialClass::UserOwned).with_request_body(Some(&[b'x'; 400]));
        assert_eq!(ctx.request_bytes, 400);
        for metric in [
            BillingMetric::Tokens,
            BillingMetric::InputTokens,
            BillingMetric::OutputTokens,
        ] {
            assert_eq!(ctx.estimated_quantity(metric), 100);
        }
        for metric in [
            BillingMetric::CacheReadTokens,
            BillingMetric::CacheWriteTokens,
            BillingMetric::Requests,
            BillingMetric::Bytes,
            BillingMetric::Images,
        ] {
            assert_eq!(ctx.estimated_quantity(metric), 1);
        }
    }

    #[test]
    fn native_text_bound_does_not_reserve_machine_runtime() {
        let ctx = context_for(CredentialClass::UserOwned).with_request_body(Some(&[b'x'; 400]));
        assert_eq!(
            ctx.estimated_quantity(BillingMetric::MachineRunningSeconds),
            0
        );
        let ctx = ctx.with_native_text_bound(320, 64, 4096);
        for (metric, expected) in [
            (BillingMetric::Tokens, 384),
            (BillingMetric::InputTokens, 320),
            (BillingMetric::OutputTokens, 64),
            (BillingMetric::CacheReadTokens, 320),
            (BillingMetric::CacheWriteTokens, 320),
            (BillingMetric::Requests, 1),
            (BillingMetric::Bytes, 4496),
            (BillingMetric::Images, 0),
            (BillingMetric::VoiceSeconds, 0),
            (BillingMetric::MachineRunningSeconds, 0),
        ] {
            assert_eq!(ctx.estimated_quantity(metric), expected, "{metric:?}");
        }
    }

    #[test]
    fn request_image_count_is_only_read_when_an_active_spec_prices_images() {
        let ctx = context_for(CredentialClass::UserOwned);
        assert_eq!(
            ctx.clone()
                .with_request_body(Some(br#"{"n":9}"#))
                .requested_images,
            1
        );
        let mut images = ctx;
        images
            .platform_components
            .push(crate::models::service_billing::ResaleSpec {
                metric: BillingMetric::Images,
                lago_metric_code: "images".into(),
            });
        for (body, expected) in [
            (br#"{"n":9}"#.as_slice(), 9),
            (br#"{"n":0}"#.as_slice(), 1),
            (br#"{"n":-1}"#.as_slice(), 1),
            (br#"{"n":"invalid"}"#.as_slice(), 1),
            (b"not json".as_slice(), 1),
        ] {
            let ctx = images.clone().with_request_body(Some(body));
            assert_eq!(ctx.request_bytes, body.len() as i64);
            assert_eq!(ctx.estimated_quantity(BillingMetric::Images), expected);
        }
        assert_eq!(images.with_request_body(None).requested_images, 1);
    }

    #[test]
    fn platform_charge_restriction_is_opt_in_for_every_credential_class() {
        for platform_billable in [false, true] {
            for restricted in [false, true] {
                for (class, nyxid_supplied) in [
                    (CredentialClass::NyxidManagedMaster, true),
                    (CredentialClass::NyxidPlatformOauthApp, true),
                    (CredentialClass::UserOwned, false),
                    (CredentialClass::AgentOverrideUserOwned, false),
                    (CredentialClass::NodeManaged, false),
                    (CredentialClass::NoAuth, false),
                ] {
                    let billing = ServiceBilling {
                        platform_billable,
                        platform_charge_nyxid_credentials_only: restricted,
                        ..Default::default()
                    };
                    let ctx = BillingRouteContext::new(
                        BillingIngress::Proxy,
                        "request".into(),
                        "owner".into(),
                        "actor".into(),
                        None,
                        Some("service".into()),
                        Some("catalog".into()),
                        Some("api-twitter".into()),
                        NodeIntent::Direct,
                        "bearer".into(),
                        class,
                        BillingMetric::Requests,
                        Some(&billing),
                        true,
                    );
                    let expected = platform_billable && (!restricted || nyxid_supplied);
                    assert_eq!(
                        ctx.service_platform_billable, expected,
                        "{class:?}, restricted={restricted}"
                    );
                    let ctx = ctx.with_platform_metering(expected);
                    assert!(ctx.is_metered());
                    assert_eq!(ctx.has_billable_layers(), expected);
                    assert!(ctx.resale.is_none());
                }
            }
        }
    }

    #[test]
    fn resale_requires_final_nyxid_managed_master_credential() {
        assert!(
            context_for(CredentialClass::NyxidManagedMaster)
                .resale
                .is_some()
        );
        assert!(
            context_for(CredentialClass::NyxidPlatformOauthApp)
                .resale
                .is_none()
        );
        assert!(context_for(CredentialClass::UserOwned).resale.is_none());
        assert!(
            context_for(CredentialClass::AgentOverrideUserOwned)
                .resale
                .is_none()
        );
        assert!(context_for(CredentialClass::NodeManaged).resale.is_none());
        assert!(context_for(CredentialClass::NoAuth).resale.is_none());
    }

    #[test]
    fn resale_requires_operator_flag() {
        let billing = ServiceBilling {
            managed_execution: None,
            platform_billable: false,
            platform_charge_nyxid_credentials_only: false,
            platform_metric: None,
            platform_pricing: None,
            platform_pricing_cleanup_metric_code: None,
            byok_pricing: None,
            platform_key_pricing: None,
            byok_pricing_cleanup_metric_code: None,
            platform_key_pricing_cleanup_metric_code: None,
            component_cleanup_metric_codes: Vec::new(),
            resale_billable: true,
            resale_metric: BillingMetric::Tokens,
            lago_resale_metric_code: Some("resale_tokens".to_string()),
        };
        let ctx = BillingRouteContext::new(
            BillingIngress::Proxy,
            "request-1".to_string(),
            "owner-1".to_string(),
            "actor-1".to_string(),
            Some("api-key-1".to_string()),
            Some("user-service-1".to_string()),
            Some("catalog-1".to_string()),
            Some("llm-test".to_string()),
            NodeIntent::Direct,
            "bearer".to_string(),
            CredentialClass::NyxidManagedMaster,
            BillingMetric::Requests,
            Some(&billing),
            false,
        );

        assert!(ctx.resale.is_none());
        assert!(!ctx.has_billable_layers());
    }
}
