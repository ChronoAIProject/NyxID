use axum::{
    Json,
    extract::{Path, Query, State},
};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::AppState;
use crate::crypto::token::{generate_random_token, hash_token};
use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::{
    AnonymousEndpointRule, AppAccess, COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
    ProxyOperationPolicy, ServiceCapabilities, TokenExchangeConfig,
};
use crate::models::service_billing::{BillingMetric, ServiceBilling};
use crate::models::ssh_auth_mode::SshAuthMode;
use crate::models::ws_frame_injection::WsFrameInjection;
use crate::mw::auth::{AuthUser, SERVICE_DELEGATION_SCOPES};
use crate::services::url_validation::{validate_base_url, validate_optional_spec_url};
use crate::services::{
    anonymous_endpoint_service, api_docs_service, audit_service, catalog_app_access,
    catalog_identity_service, catalog_spec_sync, oauth_client_service, ssh_service,
    user_service_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};

use super::services_helpers::{
    DeleteServiceResponse, compute_viewer_routing, fetch_service, require_admin,
    require_admin_or_creator, service_to_response_with_eligibility, validate_developer_app_ids,
};

// --- Request / Response types ---

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateServiceRequest {
    pub twin_of_service_id: Option<String>,
    pub asyncapi_spec_url: Option<String>,
    pub custom_user_agent: Option<String>,
    pub offering_kind: Option<crate::models::downstream_service::OfferingKind>,
    pub topics: Option<Vec<String>>,
    pub supplier: Option<String>,
    pub import_source: Option<crate::services::catalog_import_source::CatalogImportSourceDto>,

    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub destination_targets: std::collections::BTreeMap<String, String>,
    pub provider_config_id: Option<String>,
    pub name: String,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub service_type: Option<String>,
    pub base_url: Option<String>,
    /// Accepts "auth_method" or "auth_type" from frontend
    #[serde(alias = "auth_type")]
    pub auth_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_scheme: Option<String>,
    pub auth_key_name: Option<String>,
    #[schema(value_type = Option<String>)]
    pub credential: Option<zeroize::Zeroizing<String>>,
    /// "provider", "connection", or "internal". Defaults to "connection".
    pub service_category: Option<String>,
    pub openapi_spec_url: Option<String>,
    /// "public" or "private". Defaults to "public" for HTTP, "private" for SSH.
    pub visibility: Option<String>,
    pub ssh_config: Option<SshServiceConfigRequest>,
    // Rich metadata for AI agent discovery
    pub icon_url: Option<String>,
    pub homepage_url: Option<String>,
    pub repository_url: Option<String>,
    pub issues_url: Option<String>,
    pub capabilities: Option<ServiceCapabilities>,
    pub billing: Option<ServiceBilling>,
    pub inference: Option<crate::models::downstream_service::ServiceInference>,
    pub platform_key: Option<crate::models::downstream_service::PlatformKeyConfig>,
    pub auth_notes: Option<String>,
    pub known_limitations: Option<String>,
    pub required_permissions: Option<Vec<String>>,
    pub examples_url: Option<String>,
    pub recommended_skills: Option<Vec<String>>,
    pub skills_request_id: Option<String>,
    pub recommended_skill_refs: Option<Vec<crate::models::catalog_skill_revision::SkillReference>>,
    /// Developer app (OAuth client) IDs that grant access to this service.
    /// Only relevant for private services -- users who consent to any of these
    /// apps will have the service auto-provisioned in their AI Services.
    pub developer_app_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_access: Option<AppAccess>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_app_ids: Option<Vec<String>>,
    /// Admin-only confidential OAuth clients trusted for service-bound introspection.
    /// Omit to preserve; pass [] to clear. Independent of service visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub introspection_client_ids: Option<Vec<String>>,
    /// Forward the caller's NyxID access token as Authorization: Bearer to downstream
    #[serde(default)]
    pub forward_access_token: bool,
    /// Declarative token exchange config. Required when `auth_method` is
    /// `token_exchange`; ignored for every other method. Describes how to
    /// POST the stored credential JSON, parse the token out of the
    /// response, cache it, and inject it on outbound requests.
    #[serde(default)]
    pub token_exchange_config: Option<TokenExchangeConfig>,
    /// Initial admin-configured default HTTP headers (NyxID#356). Each
    /// entry is validated against the shared denylist + length caps.
    #[serde(default)]
    pub default_request_headers:
        Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>,
    /// WebSocket frame-auth injection rules. Orthogonal to HTTP auth_method.
    #[serde(default)]
    pub ws_frame_injections: Vec<WsFrameInjection>,
    /// Admin-scoped no-auth public proxy rules.
    #[serde(default)]
    pub anonymous_endpoints: Vec<AnonymousEndpointRule>,
    /// Data-plane method + path-template operation allowlist.
    pub proxy_operation_policy: Option<ProxyOperationPolicy>,
}

impl std::fmt::Debug for CreateServiceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateServiceRequest")
            .field("name", &self.name)
            .field("slug", &self.slug)
            .field("description", &self.description)
            .field("base_url", &self.base_url)
            .field("service_type", &self.service_type)
            .field("auth_method", &self.auth_method)
            .field("auth_key_name", &self.auth_key_name)
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "[REDACTED]"),
            )
            .field("service_category", &self.service_category)
            .field("visibility", &self.visibility)
            .field("ssh_config", &self.ssh_config)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub struct SshServiceConfigRequest {
    pub host: String,
    pub port: u16,
    pub ssh_auth_mode: Option<SshAuthMode>,
    #[serde(default)]
    pub certificate_auth_enabled: bool,
    #[serde(default = "default_certificate_ttl_minutes")]
    pub certificate_ttl_minutes: u32,
    #[serde(default)]
    pub allowed_principals: Vec<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SshServiceConfigResponse {
    pub host: String,
    pub port: u16,
    pub ssh_auth_mode: SshAuthMode,
    pub certificate_auth_enabled: bool,
    pub certificate_ttl_minutes: u32,
    pub allowed_principals: Vec<String>,
    pub ca_public_key: Option<String>,
}

/// A channel operation the service can price without an endpoint row.
#[derive(Debug, Serialize, ToSchema)]
pub struct DeclaredOperationResponse {
    pub operation: String,
    pub label: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct XChannelBillingResponse {
    pub lane: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ServiceResponse {
    pub credential_verification:
        Option<crate::models::credential_verification::CredentialVerificationCheck>,
    /// Server-owned provenance marker; lets clients mirror Catalog Manager
    /// own-row field rules (for example `auth_scheme`). Not an authority grant.
    pub catalog_manager_created: bool,
    pub tools_manager_created: bool,
    /// Safe shape eligibility; never exposes token-exchange configuration.
    pub tools_manager_eligible: bool,
    pub tools_credential_frozen: bool,
    pub declared_operations: Vec<DeclaredOperationResponse>,
    pub offering_kind: crate::models::downstream_service::OfferingKind,
    pub topics: Vec<String>,
    pub supplier: Option<String>,
    pub import_source: Option<crate::services::catalog_import_source::CatalogImportSourceDto>,
    pub x_channel_billing: Option<XChannelBillingResponse>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub destination_targets: std::collections::BTreeMap<String, String>,
    pub provider_config_id: Option<String>,
    /// Admin-only inspection: false for absent/encrypted-empty material, null for
    /// unreadable material or a caller without inspection permission.
    pub credential_configured: Option<bool>,
    pub id: String,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub base_url: String,
    pub service_type: String,
    pub visibility: String,
    pub auth_method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_scheme: Option<String>,
    pub auth_type: Option<String>,
    pub auth_key_name: String,
    pub is_active: bool,
    pub oauth_client_id: Option<String>,
    pub openapi_spec_url: Option<String>,
    pub api_spec_url: Option<String>,
    pub asyncapi_spec_url: Option<String>,
    pub streaming_supported: bool,
    pub ssh_config: Option<SshServiceConfigResponse>,
    pub service_category: String,
    pub requires_user_credential: bool,
    pub identity_propagation_mode: String,
    pub identity_include_user_id: bool,
    pub identity_include_email: bool,
    pub identity_include_name: bool,
    pub identity_include_principal: bool,
    pub identity_jwt_audience: Option<String>,
    pub identity_token_issuer: Option<String>,
    pub available_issuers: Vec<String>,
    pub recommended_issuer: String,
    pub forward_access_token: bool,
    pub inject_delegation_token: bool,
    pub delegation_token_scope: String,
    // Rich metadata
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    pub homepage_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issues_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<crate::services::inference_service::ServiceCapabilitiesView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub billing: Option<ServiceBilling>,
    pub inference: Option<crate::models::downstream_service::ServiceInference>,
    pub platform_key: Option<crate::models::downstream_service::PlatformKeyConfig>,
    /// Absent configuration currently grants a public internal master credential.
    pub legacy_public_master: bool,
    /// Default allowance/display unit: BYOK lane, then platform-key lane,
    /// then legacy override or protocol/slug heuristic. Requests use their lane.
    pub effective_platform_metric: BillingMetric,
    /// Accepted allowance units, computed from current lane/fallback configuration.
    pub allowance_metrics: Vec<BillingMetric>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_limitations: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_permissions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub examples_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_skills: Option<Vec<String>>,
    pub skills_revision: i64,
    pub skills_manifest_digest: String,
    pub recommended_skill_refs: Option<Vec<crate::models::catalog_skill_revision::SkillReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_user_agent: Option<String>,
    /// Admin-configured default HTTP headers injected on every proxied
    /// request (NyxID#356).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_request_headers:
        Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>,
    /// WebSocket frame-auth injection rules. Values never contain resolved
    /// credentials; templates may include the literal `${credential}` marker.
    pub ws_frame_injections: Vec<WsFrameInjection>,
    pub anonymous_endpoints: Vec<AnonymousEndpointRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_operation_policy: Option<ProxyOperationPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub developer_app_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_access: Option<AppAccess>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_app_ids: Option<Vec<String>>,
    /// Admin-only confidential OAuth clients trusted for service-bound introspection.
    /// Omit to preserve; pass [] to clear. Independent of service visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub introspection_client_ids: Option<Vec<String>>,
    pub created_by: String,
    pub owner_user_id: String,
    pub created_at: String,
    pub updated_at: String,

    // -- Viewer-scoped routing fields (issue #416) --
    //
    // These three fields describe **the current viewer's** personal
    // `UserService` binding for this catalog row -- not a property of the
    // catalog itself. They let the admin `/services` UI render the same
    // routing UX as `/keys` without picking arbitrarily when the viewer
    // has 0 or many bindings.
    //
    // Read-only mirror; mutations go through `PUT /api/v1/keys/{id}`
    // using `your_user_service_id` as the path parameter.
    /// Viewer's current `UserService.node_id` for this catalog row, or
    /// `None` when the viewer has no personal binding (or has multiple
    /// and no single answer applies; see `your_binding_count`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// Viewer's `UserService._id` for this catalog row, used as the
    /// mutation target by the editable Routing UI. `None` when the
    /// viewer has zero or multiple personal bindings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub your_user_service_id: Option<String>,
    /// Number of personal `UserService` rows the viewer owns for this
    /// catalog row. `0` = no binding (UI offers a "Bind" CTA), `1` =
    /// editable single binding, `>=2` = multiple bindings (UI offers a
    /// "manage in AI Services" link instead of picking one silently).
    #[serde(default)]
    pub your_binding_count: u32,
    /// Whether the viewer may call `POST /services/{id}/resync-identity`.
    /// Computed only by `GET /services/{id}`; absent elsewhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_resync_identity: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ServiceListResponse {
    pub services: Vec<ServiceResponse>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ResyncIdentityResponse {
    pub catalog_service_id: String,
    /// Connections to this service that were checked.
    pub matched_count: u64,
    /// Connections whose identity settings differed and were rewritten.
    pub changed_count: u64,
    /// Same value as `changed_count`; kept for existing callers.
    #[schema(deprecated)]
    pub affected_count: u64,
}

/// Preserve additive lane settings when deployed clients send the legacy billing
/// block. Explicit null clears a lane; omission leaves that lane unchanged.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BillingUpdate {
    #[serde(flatten)]
    pub value: ServiceBilling,
    #[serde(skip)]
    byok_present: bool,
    #[serde(skip)]
    byok_components_present: bool,
    #[serde(skip)]
    platform_components_present: bool,
    #[serde(skip)]
    byok_operations_present: bool,
    #[serde(skip)]
    platform_operations_present: bool,
    #[serde(skip)]
    platform_present: bool,
    #[serde(skip)]
    present_fields: std::collections::HashSet<String>,
}
// Preserve field presence in the request fingerprint while keeping BillingUpdate's
// complete normalized serialization and flattened API schema for existing callers.
fn serialize_billing_update<S: serde::Serializer>(
    billing: &Option<BillingUpdate>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let Some(billing) = billing else {
        return serializer.serialize_none();
    };
    let mut value = serde_json::to_value(&billing.value).map_err(serde::ser::Error::custom)?;
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|key, _| billing.present_fields.contains(key));
        for key in &billing.present_fields {
            fields.entry(key.clone()).or_insert(serde_json::Value::Null);
        }
    }
    for (field, present) in [
        ("byok_pricing", billing.byok_components_present),
        ("platform_key_pricing", billing.platform_components_present),
    ] {
        if !present
            && let Some(lane) = value
                .get_mut(field)
                .and_then(serde_json::Value::as_object_mut)
        {
            lane.remove("components");
        }
    }
    for (field, present) in [
        ("byok_pricing", billing.byok_operations_present),
        ("platform_key_pricing", billing.platform_operations_present),
    ] {
        if !present
            && let Some(lane) = value
                .get_mut(field)
                .and_then(serde_json::Value::as_object_mut)
        {
            lane.remove("operations");
        }
    }
    value.serialize(serializer)
}

impl<'de> Deserialize<'de> for BillingUpdate {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        Ok(Self {
            present_fields: raw
                .as_object()
                .map(|fields| fields.keys().cloned().collect())
                .unwrap_or_default(),
            byok_operations_present: raw.pointer("/byok_pricing/operations").is_some(),
            platform_operations_present: raw.pointer("/platform_key_pricing/operations").is_some(),
            byok_components_present: raw.pointer("/byok_pricing/components").is_some(),
            platform_components_present: raw.pointer("/platform_key_pricing/components").is_some(),
            byok_present: raw.get("byok_pricing").is_some(),
            platform_present: raw.get("platform_key_pricing").is_some(),
            value: serde_json::from_value(raw).map_err(serde::de::Error::custom)?,
        })
    }
}
impl BillingUpdate {
    fn preserve_omitted_fields(&mut self, current: Option<&ServiceBilling>) {
        let Some(current) = current else {
            return;
        };
        if !self.present_fields.contains("managed_execution") {
            self.value.managed_execution = current.managed_execution.clone();
        }
        if !self
            .present_fields
            .contains("platform_charge_nyxid_credentials_only")
        {
            self.value.platform_charge_nyxid_credentials_only =
                current.platform_charge_nyxid_credentials_only;
        }
        if !self.byok_present {
            self.value.byok_pricing = current.byok_pricing.clone();
        }
        if !self.platform_present {
            self.value.platform_key_pricing = current.platform_key_pricing.clone();
        }
        for (requested, previous, present) in [
            (
                &mut self.value.byok_pricing,
                current.byok_pricing.as_ref(),
                self.byok_components_present,
            ),
            (
                &mut self.value.platform_key_pricing,
                current.platform_key_pricing.as_ref(),
                self.platform_components_present,
            ),
        ] {
            if !present && let (Some(requested), Some(previous)) = (requested, previous) {
                requested.components = previous.components.clone();
            }
        }
        for (requested, previous, present) in [
            (
                &mut self.value.byok_pricing,
                current.byok_pricing.as_ref(),
                self.byok_operations_present,
            ),
            (
                &mut self.value.platform_key_pricing,
                current.platform_key_pricing.as_ref(),
                self.platform_operations_present,
            ),
        ] {
            if !present && let (Some(requested), Some(previous)) = (requested, previous) {
                requested.operations = previous.operations.clone();
            }
        }
        // A new lane-only payload must retain its rollout fallback and resale.
        // Legacy payloads keep the historical full-block update semantics.
        if self.byok_present || self.platform_present {
            macro_rules! retain { ($($field:ident),+) => { $(
                if !self.present_fields.contains(stringify!($field)) { self.value.$field = current.$field.clone(); }
            )+ }; }
            retain!(
                platform_billable,
                platform_metric,
                platform_pricing,
                platform_pricing_cleanup_metric_code,
                resale_billable,
                resale_metric,
                lago_resale_metric_code
            );
        }
    }
}

impl std::ops::Deref for BillingUpdate {
    type Target = ServiceBilling;
    fn deref(&self) -> &Self::Target {
        &self.value
    }
}
impl std::ops::DerefMut for BillingUpdate {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.value
    }
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateServiceRequest {
    /// Platform administrator approval for the exact destination selected by this request.
    pub approve_caller_token_destination:
        Option<crate::services::caller_token_approval::ApprovalRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approve_private_destination: Option<bool>,
    /// Trusted, authenticated read-only verification operation. Null disables it.
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub credential_verification:
        Option<Option<crate::models::credential_verification::CredentialVerificationCheck>>,
    /// Omitted preserves the catalog scheme; null clears it to Bearer.
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub auth_scheme: Option<Option<String>>,
    pub service_category: Option<String>,
    pub offering_kind: Option<crate::models::downstream_service::OfferingKind>,
    pub topics: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub supplier: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub import_source:
        Option<Option<crate::services::catalog_import_source::CatalogImportSourceDto>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_targets: Option<std::collections::BTreeMap<String, String>>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub base_url: Option<String>,
    pub is_active: Option<bool>,
    /// "public" or "private"
    pub visibility: Option<String>,
    #[serde(alias = "api_spec_url")]
    pub openapi_spec_url: Option<String>,
    pub asyncapi_spec_url: Option<String>,
    pub identity_propagation_mode: Option<String>,
    pub identity_include_user_id: Option<bool>,
    pub identity_include_email: Option<bool>,
    pub identity_include_name: Option<bool>,
    /// Admin-only catalog policy, independent of connection identity snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_include_principal: Option<bool>,
    pub identity_jwt_audience: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub identity_token_issuer: Option<Option<String>>,
    pub forward_access_token: Option<bool>,
    pub inject_delegation_token: Option<bool>,
    pub delegation_token_scope: Option<String>,
    pub ssh_config: Option<SshServiceConfigRequest>,
    // Rich metadata for AI agent discovery
    pub icon_url: Option<String>,
    pub homepage_url: Option<String>,
    pub repository_url: Option<String>,
    pub issues_url: Option<String>,
    pub capabilities: Option<ServiceCapabilities>,
    #[serde(serialize_with = "serialize_billing_update")]
    pub billing: Option<BillingUpdate>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub inference: Option<Option<crate::models::downstream_service::ServiceInference>>,
    pub platform_key: Option<crate::models::downstream_service::PlatformKeyConfig>,
    /// Write-only replacement of the catalog master credential (admin only).
    #[schema(value_type = Option<String>)]
    pub credential: Option<zeroize::Zeroizing<String>>,
    /// Explicit Admin-only clear; empty credential retains its legacy no-op meaning.
    #[serde(default)]
    pub clear_credential: bool,
    pub auth_notes: Option<String>,
    pub known_limitations: Option<String>,
    pub required_permissions: Option<Vec<String>>,
    pub examples_url: Option<String>,
    pub recommended_skills: Option<Vec<String>>,
    pub skills_revision: Option<i64>,
    pub skills_request_id: Option<String>,
    #[serde(default)]
    pub clear_skill_refs: bool,
    pub recommended_skill_refs: Option<Vec<crate::models::catalog_skill_revision::SkillReference>>,
    /// Developer app (OAuth client) IDs that grant access to this service.
    /// Pass `[]` to clear. Only meaningful for private services.
    pub developer_app_ids: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub app_access: Option<Option<AppAccess>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_app_ids: Option<Vec<String>>,
    /// Admin-only confidential OAuth clients trusted for service-bound introspection.
    /// Omit to preserve; pass [] to clear. Independent of service visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub introspection_client_ids: Option<Vec<String>>,
    /// Custom User-Agent override for this service. Set to "" to clear.
    pub custom_user_agent: Option<String>,
    /// Replace the admin-configured default request headers for this
    /// service (NyxID#356). Field omitted leaves the existing value
    /// unchanged; explicit JSON `null` or `[]` clears; a non-empty array
    /// replaces with a validated list. See `nullable_field::deserialize`
    /// for why we can't just use `Option<Option<_>>` here.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub default_request_headers:
        Option<Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>>,
    /// Replace the declarative token exchange config on a `token_exchange`
    /// service. Validated through the generic helpers before being
    /// persisted so typos in the template / injection format surface at
    /// update time rather than at first proxy request.
    #[serde(default)]
    pub token_exchange_config: Option<TokenExchangeConfig>,
    /// Replace WebSocket frame-auth injection rules. Omitted leaves the
    /// existing value unchanged; an empty array clears the rules.
    #[serde(default)]
    pub ws_frame_injections: Option<Vec<WsFrameInjection>>,
    /// Replace all anonymous endpoint rules. Prefer the dedicated
    /// `/anonymous-endpoints` endpoints for single-rule edits.
    #[serde(default)]
    pub anonymous_endpoints: Option<Vec<AnonymousEndpointRule>>,
    /// Replace the data-plane operation allowlist. Empty rules deny all.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub proxy_operation_policy: Option<Option<ProxyOperationPolicy>>,
}

impl UpdateServiceRequest {
    /// A request that changes only the billing block, so the central admin
    /// billing editor shares this handler's write path and audit.
    pub(crate) fn billing_only(billing: BillingUpdate) -> Self {
        Self {
            approve_private_destination: None,
            credential_verification: None,
            auth_scheme: None,
            service_category: None,
            offering_kind: None,
            topics: None,
            supplier: None,
            import_source: None,
            destination_targets: None,
            approve_caller_token_destination: None,
            name: None,
            description: None,
            base_url: None,
            is_active: None,
            visibility: None,
            openapi_spec_url: None,
            asyncapi_spec_url: None,
            identity_propagation_mode: None,
            identity_include_user_id: None,
            identity_include_email: None,
            identity_include_name: None,
            identity_include_principal: None,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            forward_access_token: None,
            inject_delegation_token: None,
            delegation_token_scope: None,
            ssh_config: None,
            icon_url: None,
            homepage_url: None,
            repository_url: None,
            issues_url: None,
            capabilities: None,
            billing: Some(billing),
            inference: None,
            platform_key: None,
            credential: None,
            clear_credential: false,
            auth_notes: None,
            known_limitations: None,
            required_permissions: None,
            examples_url: None,
            recommended_skills: None,
            skills_revision: None,
            skills_request_id: None,
            clear_skill_refs: false,
            recommended_skill_refs: None,
            developer_app_ids: None,
            app_access: None,
            refused_app_ids: None,
            introspection_client_ids: None,
            custom_user_agent: None,
            default_request_headers: None,
            token_exchange_config: None,
            ws_frame_injections: None,
            anonymous_endpoints: None,
            proxy_operation_policy: None,
        }
    }
}

impl std::fmt::Debug for UpdateServiceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateServiceRequest")
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "[REDACTED]"),
            )
            .finish_non_exhaustive()
    }
}

fn identity_update_fields(body: &UpdateServiceRequest) -> Vec<&'static str> {
    [
        body.identity_propagation_mode
            .as_ref()
            .map(|_| "identity_propagation_mode"),
        body.identity_include_user_id
            .map(|_| "identity_include_user_id"),
        body.identity_include_email
            .map(|_| "identity_include_email"),
        body.identity_include_name.map(|_| "identity_include_name"),
        body.identity_jwt_audience
            .as_ref()
            .map(|_| "identity_jwt_audience"),
        body.identity_token_issuer
            .as_ref()
            .map(|_| "identity_token_issuer"),
        body.forward_access_token.map(|_| "forward_access_token"),
        body.inject_delegation_token
            .map(|_| "inject_delegation_token"),
        body.delegation_token_scope
            .as_ref()
            .map(|_| "delegation_token_scope"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[derive(Serialize, ToSchema)]
pub struct OidcCredentialsResponse {
    pub client_id: String,
    #[schema(value_type = String)]
    pub client_secret: zeroize::Zeroizing<String>,
    pub redirect_uris: Vec<String>,
    pub allowed_scopes: String,
    pub delegation_scopes: String,
    pub broker_capability_enabled: bool,
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
    pub jwks_uri: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateRedirectUrisRequest {
    pub redirect_uris: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RedirectUrisResponse {
    pub redirect_uris: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct RegenerateSecretResponse {
    #[schema(value_type = String)]
    pub client_secret: zeroize::Zeroizing<String>,
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct ListServicesQuery {
    pub category: Option<String>,
    pub include_inactive: Option<bool>,
}

fn default_certificate_ttl_minutes() -> u32 {
    30
}

fn normalize_service_type(service_type: Option<&str>) -> AppResult<String> {
    match service_type.unwrap_or("http") {
        "http" => Ok("http".to_string()),
        "ssh" => Ok("ssh".to_string()),
        other => Err(AppError::ValidationError(format!(
            "Invalid service_type: {other}. Must be http or ssh"
        ))),
    }
}

/// Validate a `TokenExchangeConfig` at admin create/update time.
///
/// Catches misconfiguration early (empty endpoints, unknown encodings,
/// broken templates, unknown injection formats) so admins see a clear
/// error in the API response instead of a 500 the first time anyone
/// proxies through the service.
fn validate_token_exchange_config(config: &TokenExchangeConfig) -> AppResult<()> {
    if config.endpoint.trim().is_empty() {
        return Err(AppError::ValidationError(
            "token_exchange_config.endpoint must not be empty".to_string(),
        ));
    }
    match config.request_encoding.as_str() {
        "json" | "form" => {}
        other => {
            return Err(AppError::ValidationError(format!(
                "token_exchange_config.request_encoding must be 'json' or 'form' (got '{other}')"
            )));
        }
    }
    if !matches!(&config.request_template, serde_json::Value::Object(_)) {
        return Err(AppError::ValidationError(
            "token_exchange_config.request_template must be a JSON object".to_string(),
        ));
    }
    if config.token_response_path.trim().is_empty() {
        return Err(AppError::ValidationError(
            "token_exchange_config.token_response_path must not be empty".to_string(),
        ));
    }
    if config.default_ttl_secs < 60 {
        return Err(AppError::ValidationError(
            "token_exchange_config.default_ttl_secs must be >= 60".to_string(),
        ));
    }
    // Recognised injection formats mirror apply_injection() in
    // provider_token_exchange_service. Keep these in sync when adding
    // new variants.
    let injection = config.injection.as_str();
    let injection_ok = matches!(injection, "bearer" | "bot_bearer" | "token")
        || injection
            .strip_prefix("header:")
            .is_some_and(|h| !h.trim().is_empty());
    if !injection_ok {
        return Err(AppError::ValidationError(format!(
            "token_exchange_config.injection must be 'bearer' | 'bot_bearer' | 'token' | 'header:<name>' \
             (got '{injection}')"
        )));
    }
    if config.credential_fields.is_empty() {
        return Err(AppError::ValidationError(
            "token_exchange_config.credential_fields must declare at least one field".to_string(),
        ));
    }
    // Every $field placeholder in the request template must be backed by
    // a declared credential field so clients know what to collect.
    let mut declared_names: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for spec in &config.credential_fields {
        if spec.name.trim().is_empty() {
            return Err(AppError::ValidationError(
                "token_exchange_config.credential_fields[].name must not be empty".to_string(),
            ));
        }
        if !declared_names.insert(spec.name.as_str()) {
            return Err(AppError::ValidationError(format!(
                "token_exchange_config.credential_fields contains duplicate name '{}'",
                spec.name
            )));
        }
    }
    // Walk the template and confirm every placeholder names a declared
    // field. This catches the classic "$app_secret vs $appsecret" typo.
    fn check_placeholders(
        value: &serde_json::Value,
        declared: &std::collections::HashSet<&str>,
    ) -> AppResult<()> {
        match value {
            serde_json::Value::String(s) => {
                if let Some(field) = s.strip_prefix('$')
                    && !declared.contains(field)
                {
                    return Err(AppError::ValidationError(format!(
                        "token_exchange_config.request_template references unknown \
                         credential field '${field}'"
                    )));
                }
                Ok(())
            }
            serde_json::Value::Object(map) => {
                for v in map.values() {
                    check_placeholders(v, declared)?;
                }
                Ok(())
            }
            serde_json::Value::Array(items) => {
                for v in items {
                    check_placeholders(v, declared)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    check_placeholders(&config.request_template, &declared_names)?;
    Ok(())
}

fn derive_http_service_category(
    auth_method: &str,
    service_category: Option<&str>,
) -> AppResult<String> {
    if auth_method == "oidc" {
        return Ok("provider".to_string());
    }

    if auth_method == "none" {
        return Ok("internal".to_string());
    }

    match service_category {
        Some("provider") => Err(AppError::ValidationError(
            "Only OIDC services can be categorized as provider".to_string(),
        )),
        Some("internal") => Ok("internal".to_string()),
        Some("connection") | None => Ok("connection".to_string()),
        Some(other) => Err(AppError::ValidationError(format!(
            "Invalid service_category: {other}. Must be provider, connection, or internal"
        ))),
    }
}

/// A stored (master) credential is only coherent on an internal, provider-less
/// row that does not require a user credential. OIDC's generated client secret
/// is excluded because it is not an operator-supplied downstream credential.
fn validate_master_credential_shape(
    auth_method: &str,
    credential_present: bool,
    service_category: &str,
    provider_config_id: Option<&str>,
) -> AppResult<()> {
    if !credential_present {
        return Ok(());
    }
    if auth_method == "none" {
        return Err(AppError::ValidationError(
            "A stored credential requires an auth_method; auth_method \"none\" never injects it"
                .into(),
        ));
    }
    if service_category == "connection" {
        return Err(AppError::ValidationError(
            "A stored master credential cannot be combined with a user-credential (connection) service; create an internal-category row for platform credentials".into(),
        ));
    }
    if provider_config_id.is_some() {
        return Err(AppError::ValidationError(
            "A stored master credential cannot be combined with a provider_config_id; platform rows must be provider-less".into(),
        ));
    }
    Ok(())
}

fn derive_ssh_service_category(service_category: Option<&str>) -> AppResult<String> {
    match service_category {
        Some("provider") => Err(AppError::ValidationError(
            "SSH services cannot be categorized as provider".to_string(),
        )),
        Some("connection") => Ok("connection".to_string()),
        Some("internal") | None => Ok("internal".to_string()),
        Some(other) => Err(AppError::ValidationError(format!(
            "Invalid service_category: {other}. Must be connection or internal"
        ))),
    }
}

fn derive_visibility(service_type: &str, explicit: Option<&str>) -> AppResult<String> {
    match explicit {
        Some("private") => Ok("private".to_string()),
        Some("public") => Ok("public".to_string()),
        Some(other) => Err(AppError::ValidationError(format!(
            "Invalid visibility: {other}. Must be public or private"
        ))),
        // Default: SSH services are private, HTTP services are public
        None => {
            if service_type == "ssh" {
                Ok("private".to_string())
            } else {
                Ok("public".to_string())
            }
        }
    }
}

fn docs_base_changed(service: &DownstreamService, body: &UpdateServiceRequest) -> bool {
    body.base_url.as_deref().is_some_and(|url| {
        url.trim().trim_end_matches('/') != service.base_url.trim_end_matches('/')
    })
}

fn should_refresh_openapi_url(service: &DownstreamService, body: &UpdateServiceRequest) -> bool {
    body.openapi_spec_url.as_deref().is_some_and(|url| {
        Some(url.trim()).filter(|url| !url.is_empty()) != service.openapi_spec_url.as_deref()
    }) || (docs_base_changed(service, body)
        && (service.openapi_spec_url.is_none()
            || service.openapi_spec_url.as_deref().is_some_and(|url| {
                api_docs_service::is_auto_discovered_openapi_spec_url(&service.base_url, url)
            })))
}

fn should_refresh_asyncapi_url(service: &DownstreamService, body: &UpdateServiceRequest) -> bool {
    body.asyncapi_spec_url.as_deref().is_some_and(|url| {
        Some(url.trim()).filter(|url| !url.is_empty()) != service.asyncapi_spec_url.as_deref()
    }) || (docs_base_changed(service, body)
        && (service.asyncapi_spec_url.is_none()
            || service.asyncapi_spec_url.as_deref().is_some_and(|url| {
                api_docs_service::is_auto_discovered_asyncapi_spec_url(&service.base_url, url)
            })))
}

fn resolve_spec_url_update(
    explicit_update: Option<Option<String>>,
    current_url: Option<&String>,
    discovered_url: Option<&String>,
    should_refresh: bool,
) -> Option<String> {
    if let Some(explicit_url) = explicit_update {
        explicit_url
    } else if should_refresh {
        discovered_url.cloned()
    } else {
        current_url.cloned()
    }
}

fn validate_service_billing(billing: Option<&ServiceBilling>) -> AppResult<()> {
    let Some(billing) = billing else {
        return Ok(());
    };
    crate::services::telnyx_platform_service::validate_billing(billing)?;

    if !billing.resale_billable {
        return Ok(());
    }

    let metric_code = billing
        .lago_resale_metric_code
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::ValidationError(
                "billing.lago_resale_metric_code is required when resale_billable=true".to_string(),
            )
        })?;

    if metric_code.len() > 128
        || !metric_code
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.')
    {
        return Err(AppError::ValidationError(
            "billing.lago_resale_metric_code must be 1-128 ASCII letters, numbers, '.', '_' or '-'"
                .to_string(),
        ));
    }

    Ok(())
}

// --- Handlers ---
// TODO(SEC-7): Credential endpoints (get_oidc_credentials, update_redirect_uris,
// regenerate_oidc_secret) should have stricter per-endpoint rate limiting (e.g.,
// 5 requests/minute) instead of sharing the global rate limiter. This requires
// a separate PerIpRateLimiter applied as middleware on these specific routes.

/// GET /api/v1/services
///
/// List all downstream services. Supports optional `?category=` filter.
#[utoipa::path(
    get,
    path = "/api/v1/services",
    params(
        ("category" = Option<String>, Query, description = "Optional service category filter")
    ),
    responses(
        (status = 200, description = "List of downstream services", body = ServiceListResponse),
        (status = 400, description = "Validation error", body = crate::errors::ErrorResponse)
    ),
    tag = "Services"
)]
pub async fn list_services(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<ListServicesQuery>,
) -> AppResult<Json<ServiceListResponse>> {
    let user_id_str = auth_user.user_id.to_string();

    // Private services are only visible to their creator. This applies to
    // admins too: `unified_key_service` writes a private `DownstreamService`
    // backing row for every user-created SSH service (slug `_ssh_<uuid>`,
    // visibility `private`, category `internal`). Without this scoping those
    // per-user rows leak into the admin /services list.
    let mut filter = doc! {
        "is_active": true,
        "$or": [
            { "visibility": { "$ne": "private" } },
            { "visibility": { "$exists": false } },
            { "$and": [{ "visibility": "private" }, crate::services::ownership_transfer_service::catalog_owner_filter(&user_id_str)] },
        ],
    };
    if query.include_inactive == Some(true) {
        super::login_client_context::require_first_party_human(&auth_user)?;
        let user = state
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {"_id": &user_id_str})
            .await?
            .ok_or_else(|| AppError::Forbidden("Account required".into()))?;
        let role = crate::services::role_service::resolve_platform_role(&state.db, &user).await?;
        filter.remove("is_active");
        if role.is_admin() {
            super::admin_helpers::require_privileged_session(&state, &auth_user, &user).await?;
        } else {
            let tools =
                crate::services::role_service::can_manage_tools(&state.db, &user, role).await?;
            let catalog =
                crate::services::role_service::can_manage_catalog(&state.db, &user, role).await?;
            if !tools && !catalog {
                return Err(AppError::Forbidden(
                    "Catalog or Tools Manager authority required".into(),
                ));
            }
            super::admin_helpers::require_privileged_session(&state, &auth_user, &user).await?;
            let mut visible = vec![doc! {"is_active": true}];
            if tools {
                visible.push(doc! {"offering_kind": "tool"});
            }
            if catalog {
                visible.push(doc! {"catalog_manager_created": true, "created_by": &user_id_str});
            }
            filter.insert("$and", vec![doc! {"$or": visible}]);
        }
    }
    if let Some(ref category) = query.category {
        let valid = ["provider", "connection", "internal"];
        if !valid.contains(&category.as_str()) {
            return Err(AppError::ValidationError(format!(
                "Invalid category filter: {category}. Must be one of: {}",
                valid.join(", ")
            )));
        }
        filter.insert("service_category", category.as_str());
    }

    let can_inspect = super::services_helpers::is_admin(&state, &auth_user).await?;
    if !can_inspect || super::login_client_context::require_first_party_human(&auth_user).is_err() {
        filter.insert(
            "platform_key.purpose",
            doc! {"$nin":["model_route","model_offering"]},
        );
    }
    filter.extend(crate::services::retired_service_service::exclusion_filter());
    let services: Vec<DownstreamService> = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find(filter)
        .sort(doc! { "name": 1 })
        .await?
        .try_collect()
        .await?;

    // Issue #416: batch-resolve the viewer's personal `UserService`
    // bindings for these catalog rows so the FE can render an editable
    // Routing section on the admin /services list/detail surfaces.
    let catalog_ids: Vec<&str> = services.iter().map(|s| s.id.as_str()).collect();
    let mut viewer_routing = compute_viewer_routing(&state.db, &user_id_str, &catalog_ids).await?;

    let inspection_keys = can_inspect.then_some(state.encryption_keys.as_ref());
    let eligible =
        crate::services::tools_manager_service::eligible_manager_tool_ids(&state.db, &services)
            .await?;
    let mut items = Vec::with_capacity(services.len());
    for svc in services {
        let routing = viewer_routing.remove(&svc.id);
        let can_manage = eligible.contains(&svc.id);
        items.push(
            super::services_helpers::service_to_response_with_known_eligibility(
                &state.config,
                inspection_keys,
                svc,
                routing.as_ref(),
                can_manage,
            )
            .await,
        );
    }

    Ok(Json(ServiceListResponse { services: items }))
}

#[cfg(test)]
tokio::task_local! { pub(crate) static CREATE_BEFORE_SLUG: (std::sync::Arc<tokio::sync::Barrier>, std::sync::Arc<tokio::sync::Barrier>); }

/// POST /api/v1/services
///
/// Register a new downstream service. Requires admin privileges.
#[utoipa::path(
    post,
    path = "/api/v1/services",
    request_body = CreateServiceRequest,
    responses(
        (status = 200, description = "Created downstream service", body = ServiceResponse),
        (status = 400, description = "Validation error", body = crate::errors::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::errors::ErrorResponse),
        (status = 409, description = "Conflict", body = crate::errors::ErrorResponse)
    ),
    tag = "Services"
)]
pub async fn create_service(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Json(body): Json<CreateServiceRequest>,
) -> AppResult<Json<ServiceResponse>> {
    Box::pin(create_service_inner(state, auth_user, tele, body)).await
}

pub async fn create_service_request(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Json(body): Json<serde_json::Value>,
) -> AppResult<Json<ServiceResponse>> {
    let body = crate::crypto::secret_json::SecretJson(body);
    let tool = body.get("offering_kind").is_some_and(|v| v == "tool")
        || body.get("twin_of_service_id").is_some_and(|v| !v.is_null());
    let authority =
        super::catalog_authority::require_service_creator(&state, &auth_user, tool).await?;
    let manager = authority == super::catalog_authority::CatalogAuthority::ToolsManager;
    // Validate caller input before inserting any server-owned twin defaults.
    let mut validation_body = crate::crypto::secret_json::SecretJson(body.0.clone());
    // A twin implies Tool identity. Normalize only the missing kind before
    // exhaustive caller preflight; privileged defaults still come afterwards.
    if body
        .get("twin_of_service_id")
        .is_some_and(|v| v.is_string())
        && body.get("offering_kind").is_none()
    {
        validation_body["offering_kind"] = "tool".into();
    }
    if body
        .get("twin_of_service_id")
        .is_some_and(|v| v.is_string())
        && body.get("name").is_none()
    {
        // Twins inherit the source name after caller fields are classified.
        // Supply only the missing required field for this preflight; retain
        // caller-provided values so malformed names still fail validation.
        validation_body["name"] = String::new().into();
    }
    let request: CreateServiceRequest = decode_service_request(validation_body)?;
    if manager {
        super::catalog_authority::check_tool_create(&request)?;
    }
    let caller = auth_user.user_id.to_string();
    let (prepared, inherited_headers) =
        crate::services::tool_twin_service::prepare_create_for_actor(
            &state.db,
            Some(state.encryption_keys.as_ref()),
            body,
            if manager { Some(&caller) } else { None },
        )
        .await?;
    let mut body: CreateServiceRequest = decode_service_request(prepared)?;
    if let Some(headers) = inherited_headers {
        body.default_request_headers = Some(headers);
    }
    create_service(State(state), auth_user, tele, Json(body)).await
}

/// Surface only bounded field names from unknown-field failures. Other serde
/// diagnostics can contain supplied values, including credentials or headers.
fn decode_service_request<T: serde::de::DeserializeOwned>(
    body: impl Into<crate::crypto::secret_json::SecretJson>,
) -> AppResult<T> {
    let body = body.into();
    // Borrow the guarded tree: failed decoding must not consume and discard
    // ordinary secret strings, including unknown fields and invalid variants.
    T::deserialize(&body.0).map_err(|error| {
        let detail = zeroize::Zeroizing::new(error.to_string());
        let field = detail
            .strip_prefix("unknown field `")
            .and_then(|rest| rest.split_once('`').map(|(field, _)| field))
            .filter(|field| {
                !field.is_empty()
                    && field.len() <= 80
                    && field
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            });
        AppError::ValidationError(field.map_or_else(
            || "Invalid service request fields".into(),
            |field| format!("Unknown service request field `{field}`"),
        ))
    })
}

async fn create_service_inner(
    state: AppState,
    auth_user: AuthUser,
    tele: TelemetryContext,
    mut body: CreateServiceRequest,
) -> AppResult<Json<ServiceResponse>> {
    // Keep large transaction and billing futures out of this handler's state.
    // Direct callers and debug tests must fit the default thread stack too.
    if let Some(inference) = body.inference.as_mut() {
        if let Some(voice) = &inference.voice {
            crate::services::inference_voice::validate(voice)?;
        }
        inference.realtime |= inference.voice.is_some();
    }

    let authority = super::catalog_authority::require_service_creator(
        &state,
        &auth_user,
        body.offering_kind == Some(crate::models::downstream_service::OfferingKind::Tool),
    )
    .await?;
    let tools_manager = authority == super::catalog_authority::CatalogAuthority::ToolsManager;
    if tools_manager {
        // Provenance on twins is computed by the server; it is never caller-owned.
        let provenance = body.import_source.take();
        super::catalog_authority::check_tool_create(&body)?;
        body.import_source = provenance;
        body.service_category = Some("internal".into());
        body.service_type = Some("http".into());
        body.platform_key = Some(crate::models::downstream_service::PlatformKeyConfig {
            purpose: Default::default(),
            enabled: true,
            audience: crate::models::downstream_service::PlatformKeyAudience::Restricted,
            allowed_owner_ids: Vec::new(),
        });
    }
    if authority == super::catalog_authority::CatalogAuthority::CatalogManager {
        super::catalog_authority::check_service_create(&body)?;
        if let Some(provider_id) = body.provider_config_id.as_deref() {
            super::catalog_authority::check_owned_provider(
                &state,
                &auth_user.user_id.to_string(),
                provider_id,
            )
            .await?;
        }
    }

    let create_fingerprint = crate::services::catalog_skill_service::create_fingerprint(
        &serde_json::to_value(&body).map_err(|e| AppError::Internal(e.to_string()))?,
    )?;
    let skill_request_id = body
        .skills_request_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    if let Some(created) = crate::services::catalog_skill_service::replay_create(
        &state.db,
        &auth_user.user_id.to_string(),
        &skill_request_id,
        &create_fingerprint,
    )
    .await?
    {
        Box::pin(state.billing.sync_service_price(&created)).await?;
        if catalog_spec_sync::should_auto_sync_service_endpoints(&created) {
            catalog_spec_sync::spawn_spec_endpoint_sync(state.db.clone(), created.id.clone());
        }
        return Ok(Json(
            service_to_response_with_eligibility(
                &state.config,
                &state.db,
                Some(&state.encryption_keys),
                created,
                None,
            )
            .await?,
        ));
    }
    let initial_skills = crate::services::catalog_skill_service::SkillUpdate {
        recommended_skills: body.recommended_skills.clone(),
        recommended_skill_refs: body.recommended_skill_refs.clone(),
        clear_refs: false,
    };
    crate::services::catalog_skill_service::resolve_update(&Default::default(), &initial_skills)?;

    if body.name.is_empty() {
        return Err(AppError::ValidationError("name is required".to_string()));
    }

    let service_type = normalize_service_type(body.service_type.as_deref())?;
    if body.provider_config_id.is_some()
        && (service_type != "http" || body.auth_method.as_deref() == Some("oidc"))
    {
        return Err(AppError::ValidationError(
            "Only downstream HTTP services can be linked to a provider".into(),
        ));
    }

    let has_credential = body
        .credential
        .as_ref()
        .is_some_and(|key| !key.trim().is_empty());
    if has_credential
        && (service_type != "http" || matches!(body.auth_method.as_deref(), Some("none" | "oidc")))
    {
        return Err(AppError::ValidationError(
            "This service has no downstream shared-credential injection path".into(),
        ));
    }

    // CR-18: Validate input lengths before doing work based on input
    if body.name.len() > 200 {
        return Err(AppError::ValidationError(
            "Input exceeds maximum length".to_string(),
        ));
    }

    // Derive slug from name if not provided (CR-9: collapse consecutive hyphens)
    let slug = body.slug.clone().unwrap_or_else(|| {
        body.name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-")
    });

    // CR-3: Validate slug is non-empty after derivation
    if slug.is_empty() {
        return Err(AppError::ValidationError(
            "Service name must contain at least one alphanumeric character".to_string(),
        ));
    }

    if slug.len() > 100 {
        return Err(AppError::ValidationError(
            "Slug exceeds maximum length of 100 characters".to_string(),
        ));
    }

    #[cfg(test)]
    if let Ok((read, resume)) = CREATE_BEFORE_SLUG.try_with(Clone::clone) {
        read.wait().await;
        resume.wait().await;
    }

    // Check slug uniqueness among active services
    let existing = state
        .db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "slug": &slug, "is_active": true })
        .await?;

    if existing.is_some() {
        if let Some(created) = crate::services::catalog_skill_service::replay_create(
            &state.db,
            &auth_user.user_id.to_string(),
            &skill_request_id,
            &create_fingerprint,
        )
        .await?
        {
            Box::pin(state.billing.sync_service_price(&created)).await?;
            if catalog_spec_sync::should_auto_sync_service_endpoints(&created) {
                catalog_spec_sync::spawn_spec_endpoint_sync(state.db.clone(), created.id.clone());
            }
            return Ok(Json(
                service_to_response_with_eligibility(
                    &state.config,
                    &state.db,
                    Some(&state.encryption_keys),
                    created,
                    None,
                )
                .await?,
            ));
        }
        return Err(AppError::Conflict(
            "A service with this slug already exists".to_string(),
        ));
    }

    let id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let user_id_str = auth_user.user_id.to_string();

    let visibility = derive_visibility(&service_type, body.visibility.as_deref())?;
    if body.app_access.is_some() || body.refused_app_ids.is_some() {
        let refused = body.refused_app_ids.as_deref().unwrap_or_default();
        validate_developer_app_ids(&state, &auth_user, "refused_app_ids", refused).await?;
        if body.app_access.is_some() || !refused.is_empty() {
            catalog_app_access::validate(
                &visibility,
                &service_type,
                &slug,
                body.provider_config_id.as_deref(),
                body.platform_key.is_some() || has_credential,
            )?;
            Box::pin(catalog_app_access::require_ready(&state.db)).await?;
        }
    }

    let new_issuer = state.config.issuer_url().map(str::to_owned);
    let (
        base_url,
        auth_method,
        auth_type,
        auth_key_name,
        encrypted_cred,
        oauth_client_id,
        openapi_spec_url,
        asyncapi_spec_url,
        streaming_supported,
        ssh_config,
        service_category,
        requires_user_credential,
        token_exchange_config,
    ) = if service_type == "http" {
        if body.ssh_config.is_some() {
            return Err(AppError::ValidationError(
                "ssh_config is only valid when service_type is ssh".to_string(),
            ));
        }

        let base_url = body
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                AppError::ValidationError(
                    "base_url is required when service_type is http".to_string(),
                )
            })?;
        if base_url.len() > 2048 {
            return Err(AppError::ValidationError(
                "Input exceeds maximum length".to_string(),
            ));
        }

        // Preserve the original auth_type value before mapping
        let auth_type_original = body.auth_method.clone();

        // Map frontend auth_type values to backend auth_method values
        let auth_method = match body.auth_method.as_deref() {
            Some("api_key") => "header".to_string(),
            Some("oauth2") | Some("bearer") => "bearer".to_string(),
            Some("basic") => "basic".to_string(),
            Some("none") => "none".to_string(),
            Some(other) => other.to_string(),
            None => "header".to_string(),
        };
        crate::services::catalog_auth_scheme::validate(&auth_method, body.auth_scheme.as_deref())?;

        let auth_key_name =
            body.auth_key_name
                .clone()
                .unwrap_or_else(|| match auth_method.as_str() {
                    "bearer" => "Authorization".to_string(),
                    "bot_bearer" => "Authorization".to_string(),
                    "basic" => "Authorization".to_string(),
                    "query" => "api_key".to_string(),
                    "path" => "bot".to_string(),
                    "ifttt_webhook" => "key".to_string(),
                    "ifttt_mcp" => "Authorization".to_string(),
                    "none" => String::new(),
                    _ => "X-API-Key".to_string(),
                });

        let credential = body.credential.clone().unwrap_or_default();

        let valid_methods = [
            "header",
            "bearer",
            "bot_bearer",
            "query",
            "basic",
            "body",
            "token_exchange",
            "path",
            "oidc",
            "none",
            "aws_sigv4",
            "ifttt_webhook",
            "ifttt_mcp",
        ];
        if !valid_methods.contains(&auth_method.as_str()) {
            return Err(AppError::ValidationError(format!(
                "auth_method must be one of: {}",
                valid_methods.join(", ")
            )));
        }

        if user_service_service::auth_method_requires_key_name(&auth_method)
            && auth_key_name.trim().is_empty()
        {
            return Err(AppError::ValidationError(
                user_service_service::auth_key_name_required_message(&auth_method),
            ));
        }

        // `token_exchange` requires a declarative config at create time --
        // the proxy resolves outbound requests through that config, and a
        // service without one 500s on every proxy call. Admin-provided
        // configs are validated against the generic helpers so typos in
        // the template / injection format surface here, not at runtime.
        let token_exchange_config = if auth_method == "token_exchange" {
            let config = body.token_exchange_config.clone().ok_or_else(|| {
                AppError::ValidationError(
                    "token_exchange auth_method requires token_exchange_config \
                     (endpoint, request_template, token_response_path, injection, \
                     credential_fields)"
                        .to_string(),
                )
            })?;
            validate_token_exchange_config(&config)?;
            if !credential.is_empty() {
                // Round-trip the credential through parse_credential so
                // admins see a clear error if the JSON shape doesn't
                // match the declared fields.
                crate::services::provider_token_exchange_service::parse_credential(
                    &credential,
                    &config.credential_fields,
                )?;
            }
            Some(config)
        } else {
            None
        };

        validate_base_url(base_url)?;
        if matches!(
            auth_method.as_str(),
            nyxid_service_adapters::ifttt::AUTH_METHOD
                | nyxid_service_adapters::ifttt_mcp::AUTH_METHOD
        ) {
            if auth_method == nyxid_service_adapters::ifttt_mcp::AUTH_METHOD {
                nyxid_service_adapters::ifttt_mcp::validate_destination(base_url)
                    .map_err(|error| AppError::ValidationError(error.to_string()))?;
            } else {
                nyxid_service_adapters::ifttt::validate_destination(base_url)
                    .map_err(|error| AppError::ValidationError(error.to_string()))?;
            }
            user_service_service::validate_ifttt_identity(
                &auth_method,
                "none",
                body.forward_access_token,
                false,
            )?;
            if auth_method == nyxid_service_adapters::ifttt::AUTH_METHOD && !credential.is_empty() {
                nyxid_service_adapters::ifttt::validate_credential(&credential)
                    .map_err(|error| AppError::ValidationError(error.to_string()))?;
            }
            if !body.ws_frame_injections.is_empty() {
                return Err(AppError::ValidationError(
                    "IFTTT does not support WebSocket frame injection".into(),
                ));
            }
        }

        let service_category =
            derive_http_service_category(&auth_method, body.service_category.as_deref())?;
        let requires_user_credential = service_category == "connection";
        if body.platform_key.is_none() {
            validate_master_credential_shape(
                &auth_method,
                !credential.is_empty() && auth_method != "oidc",
                &service_category,
                body.provider_config_id.as_deref(),
            )?;
        }

        let (encrypted_cred, oauth_client_id) = if auth_method == "oidc" {
            let callback_url = format!("{}/callback", base_url.trim_end_matches('/'));
            let client_name = format!("{} OIDC Client", body.name);
            let (client, raw_secret) = Box::pin(oauth_client_service::create_client_with_id(
                &state.db,
                &Uuid::new_v4().to_string(),
                &client_name,
                &[callback_url],
                "confidential",
                &user_id_str,
                "",
                oauth_client_service::DEFAULT_ALLOWED_SCOPES,
                crate::models::oauth_client::ScopeProvenance::Defaulted,
                false,
                None,
                None,
                &[],
                new_issuer.clone(),
            ))
            .await?;

            let secret_to_encrypt = zeroize::Zeroizing::new(raw_secret.unwrap_or_default());
            let enc = crate::services::catalog_credential_record_service::encrypt(
                &state.encryption_keys,
                &id,
                &user_id_str,
                secret_to_encrypt.as_bytes(),
            )
            .await?;

            (enc, Some(client.id))
        } else {
            let enc = if credential.trim().is_empty() {
                Vec::new()
            } else {
                crate::services::catalog_credential_record_service::encrypt(
                    &state.encryption_keys,
                    &id,
                    &user_id_str,
                    credential.as_bytes(),
                )
                .await?
            };
            (enc, None)
        };

        let docs_metadata = Box::pin(api_docs_service::discover_service_docs_for_category(
            &service_category,
            base_url,
            None,
            None,
        ))
        .await;

        (
            base_url.to_string(),
            auth_method,
            auth_type_original,
            auth_key_name,
            encrypted_cred,
            oauth_client_id,
            docs_metadata.openapi_spec_url,
            docs_metadata.asyncapi_spec_url,
            docs_metadata.streaming_supported,
            None,
            service_category,
            requires_user_credential,
            token_exchange_config,
        )
    } else {
        if body.base_url.is_some()
            || body.auth_scheme.is_some()
            || body.auth_method.is_some()
            || body.auth_key_name.is_some()
            || body.credential.is_some()
        {
            return Err(AppError::ValidationError(
                "HTTP-specific fields cannot be used when service_type is ssh".to_string(),
            ));
        }

        let ssh_config = body.ssh_config.as_ref().ok_or_else(|| {
            AppError::ValidationError("ssh_config is required when service_type is ssh".to_string())
        })?;
        let built_ssh_config = ssh_service::build_ssh_config(
            &state.encryption_keys,
            &id,
            None,
            ssh_service::SshConfigInput {
                host: ssh_config.host.as_str(),
                port: ssh_config.port,
                certificate_auth_enabled: ssh_config.certificate_auth_enabled,
                ssh_auth_mode: ssh_config.ssh_auth_mode,
                certificate_ttl_minutes: ssh_config.certificate_ttl_minutes,
                allowed_principals: &ssh_config.allowed_principals,
            },
        )
        .await?;
        let service_category = derive_ssh_service_category(body.service_category.as_deref())?;

        (
            ssh_service::target_base_url(&built_ssh_config.host, built_ssh_config.port),
            "none".to_string(),
            Some("ssh".to_string()),
            String::new(),
            Vec::new(),
            None,
            None,
            None,
            false,
            Some(built_ssh_config),
            service_category,
            false,
            None, // SSH services never use token_exchange
        )
    };

    let asyncapi_spec_url = body.asyncapi_spec_url.clone().or(asyncapi_spec_url);
    if let Some(url) = asyncapi_spec_url.as_deref() {
        validate_optional_spec_url(url)?;
    }
    if body.custom_user_agent.as_ref().is_some_and(|v| {
        v.len() > 512
            || v.chars().any(char::is_control)
            || reqwest::header::HeaderValue::from_str(v).is_err()
    }) {
        return Err(AppError::ValidationError(
            "Invalid custom_user_agent".into(),
        ));
    }

    if let Some(icon) = body.icon_url.as_deref() {
        validate_service_icon_url(&state, icon).await?;
    }
    // Validate metadata URL fields
    for (label, url_opt) in [
        ("homepage_url", &body.homepage_url),
        ("repository_url", &body.repository_url),
        ("issues_url", &body.issues_url),
    ] {
        if let Some(url) = url_opt.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            validate_optional_spec_url(url).map_err(|_| {
                AppError::ValidationError(format!("{label} must be a valid HTTP(S) URL"))
            })?;
        }
    }
    if let Some(ref notes) = body.auth_notes
        && notes.len() > 4096
    {
        return Err(AppError::ValidationError(
            "auth_notes must not exceed 4096 characters".to_string(),
        ));
    }
    if let Some(ref lim) = body.known_limitations
        && lim.len() > 4096
    {
        return Err(AppError::ValidationError(
            "known_limitations must not exceed 4096 characters".to_string(),
        ));
    }
    if let Some(ref perms) = body.required_permissions {
        if perms.len() > 100 {
            return Err(AppError::ValidationError(
                "required_permissions must not exceed 100 entries".to_string(),
            ));
        }
        for p in perms {
            if p.len() > 256 {
                return Err(AppError::ValidationError(
                    "Each permission must not exceed 256 characters".to_string(),
                ));
            }
        }
    }

    // developer_app_ids causes cross-user auto-provisioning -- admin only,
    // and each referenced OAuth client must exist and be active.
    // Only meaningful on private services; on public services the app scoping
    // would be a no-op since public services auto-provision for everyone.
    if let Some(ref app_ids) = body.developer_app_ids {
        if !app_ids.is_empty() && visibility != "private" {
            return Err(AppError::ValidationError(
                "developer_app_ids can only be set on private services".to_string(),
            ));
        }
        validate_developer_app_ids(&state, &auth_user, "developer_app_ids", app_ids).await?;
    }

    if let Some(ref ids) = body.introspection_client_ids {
        super::services_helpers::validate_introspection_client_ids(&state, &auth_user, ids).await?;
    }

    crate::services::provider_service::validate_seeded_header_capacity(
        &slug,
        body.default_request_headers
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|h| h.name.as_str()),
    )?;
    // Validate & normalize initial default_request_headers (NyxID#356).
    let default_request_headers = crate::services::default_header_service::encode(
        Some(state.encryption_keys.as_ref()),
        DOWNSTREAM_SERVICES,
        &id,
        &user_id_str,
        body.default_request_headers.clone().unwrap_or_default(),
    )
    .await?;
    crate::services::ws_frame_injector::validate_rules(&body.ws_frame_injections)?;
    anonymous_endpoint_service::validate_rule_list(&body.anonymous_endpoints)?;
    let proxy_operation_policy = body
        .proxy_operation_policy
        .clone()
        .map(crate::services::proxy_authorization::normalize_policy)
        .transpose()?;
    if let Some(billing) = body.billing.as_mut() {
        crate::services::billing::pricing::normalize_platform_pricing(&slug, None, billing)?;
        crate::services::billing::pricing::normalize_lane_pricing(&slug, None, billing)?;
        // A new service has no endpoint rows yet, so only declared channel
        // operations can be priced at creation.
        crate::services::billing::pricing::validate_operation_keys(
            &state.db, &id, &slug, None, billing,
        )
        .await?;
    }
    if let Some(config) = body.platform_key.as_mut() {
        if !tools_manager {
            require_admin(&state, &auth_user).await?;
        }
        crate::services::platform_key_service::validate_config(
            &state.db,
            config,
            body.provider_config_id.as_deref(),
        )
        .await?;
    }
    validate_service_billing(body.billing.as_ref())?;
    if body
        .billing
        .as_ref()
        .is_some_and(|b| b.managed_execution.is_some())
    {
        require_admin(&state, &auth_user).await?;
    }

    let destination_targets = crate::services::destination_routing::normalize_targets(
        &slug,
        &auth_method,
        &service_type,
        body.destination_targets.clone(),
        proxy_operation_policy.as_ref(),
    )?;
    let openapi_spec_url = body.openapi_spec_url.clone().or(openapi_spec_url);
    if let Some(url) = &openapi_spec_url {
        validate_optional_spec_url(url)?;
    }
    let new_service = DownstreamService {
        secret_context_versions:
            crate::services::catalog_credential_record_service::initial_versions(
                &state.encryption_keys,
                !encrypted_cred.is_empty(),
            ),
        offering_kind: body.offering_kind.unwrap_or_default(),
        topics: body.topics.clone().unwrap_or_default(),
        supplier: body.supplier.clone(),
        import_source: body
            .import_source
            .clone()
            .map(|mut source| {
                if body.twin_of_service_id.is_some() && source.imported_at.is_none() {
                    source.imported_at = Some(now.to_rfc3339());
                }
                source.into_model()
            })
            .transpose()?,
        git_http: None,
        destination_targets,
        owner_user_id: None,
        recommended_skill_refs: None,
        skills_revision: 0,
        id: id.clone(),
        name: body.name.clone(),
        slug: slug.clone(),
        description: body.description.clone(),
        base_url,
        service_type: service_type.clone(),
        visibility,
        auth_method: auth_method.clone(),
        auth_scheme: body.auth_scheme.clone(),
        auth_type,
        auth_key_name,
        credential_encrypted: encrypted_cred,
        platform_key: body
            .platform_key
            .clone()
            .or_else(|| (has_credential && auth_method != "oidc").then(Default::default)),
        openapi_spec_url,
        asyncapi_spec_url,
        streaming_supported,
        ssh_config,
        oauth_client_id: oauth_client_id.clone(),
        service_category,
        requires_user_credential,
        is_active: true,
        deactivation_cleanup_pending_at: None,
        created_by: user_id_str.clone(),
        tools_manager_created: tools_manager,
        tools_credential_frozen: body.offering_kind
            == Some(crate::models::downstream_service::OfferingKind::Tool)
            && body
                .credential
                .as_ref()
                .is_some_and(|v| !v.trim().is_empty()),
        caller_token_approved_destinations: Default::default(),
        approved_private_base_url: None,
        catalog_manager_created: authority
            == super::catalog_authority::CatalogAuthority::CatalogManager,
        identity_propagation_mode: "none".to_string(),
        identity_include_user_id: false,
        identity_include_email: false,
        identity_include_name: false,
        identity_include_principal: false,
        identity_jwt_audience: None,
        identity_token_issuer: new_issuer,
        forward_access_token: body.forward_access_token,
        inject_delegation_token: false,
        delegation_token_scope: "llm:proxy".to_string(),
        provider_config_id: body.provider_config_id.clone(),
        icon_url: body.icon_url.clone().filter(|value| !value.is_empty()),
        homepage_url: body.homepage_url.clone(),
        repository_url: body.repository_url.clone(),
        issues_url: body.issues_url.clone(),
        capabilities: body.capabilities.clone(),
        inference: body.inference.clone(),
        concurrency_policy: None,
        inference_admin_modified: body.inference.is_some(),
        credential_verification: None,
        credential_verification_admin_modified: false,
        billing: body.billing.clone(),
        auth_notes: body.auth_notes.clone(),
        known_limitations: body.known_limitations.clone(),
        required_permissions: body.required_permissions.clone(),
        examples_url: body.examples_url.clone(),
        recommended_skills: body.recommended_skills.clone(),
        custom_user_agent: body.custom_user_agent.clone(),
        default_request_headers,
        ws_frame_injections: body.ws_frame_injections.clone(),
        developer_app_ids: body.developer_app_ids.clone(),
        app_access: body.app_access,
        refused_app_ids: body.refused_app_ids.clone().unwrap_or_default(),
        introspection_client_ids: body.introspection_client_ids.clone(),
        token_exchange_config,
        anonymous_endpoints: body.anonymous_endpoints.clone(),
        proxy_operation_policy,
        created_at: now,
        updated_at: now,
    };
    crate::services::tool_topics::validate_tool_service(&new_service)?;
    crate::services::telnyx_platform_service::validate_catalog(&new_service)?;
    crate::services::platform_key_service::validate_model_purpose(&new_service)?;
    crate::services::retired_service_service::require_available(&new_service)?;
    anonymous_endpoint_service::validate_anonymous_service_runtime_safety(&new_service)?;

    crate::services::destination_routing::validate_credential_source(&new_service)?;

    let mut twin_endpoints = match body.twin_of_service_id.as_deref() {
        Some(source_id) => {
            crate::services::tool_twin_service::clone_endpoints(
                &state.db,
                source_id,
                &new_service.id,
            )
            .await?
        }
        None => Vec::new(),
    };
    if tools_manager && twin_endpoints.iter().any(|e| e.target_id.is_some()) {
        return Err(AppError::ValidationError(
            "Manager twins cannot inherit destination-bound operations".into(),
        ));
    }
    if tools_manager {
        for endpoint in &mut twin_endpoints {
            endpoint.async_operation = None;
            endpoint.execution = Default::default();
        }
    }
    let audit_actor = audit_service::AuditActor::from_auth_user(&auth_user);
    let mut create_intents = Vec::new();
    if body.platform_key.is_some() {
        create_intents.push(audit_service::required::intent_preserving_actor(
            &audit_actor,
            "service_platform_key_changed",
            Some(serde_json::json!({ "service_id": &id })),
        )?);
    }
    if body.inference.is_some() {
        create_intents.push(audit_service::required::intent_preserving_actor(
            &audit_actor,
            "service_inference_changed",
            Some(serde_json::json!({ "service_id": &id })),
        )?);
    }
    if auth_method != "oidc" && !new_service.credential_encrypted.is_empty() {
        create_intents.push(audit_service::required::intent_preserving_actor(
            &audit_actor,
            "service_credential_updated",
            Some(serde_json::json!({ "service_id": &id })),
        )?);
    }
    if let Some(billing) = new_service.billing.as_ref() {
        if billing.byok_pricing.is_some() || billing.platform_key_pricing.is_some() {
            create_intents.push(audit_service::required::intent_preserving_actor(
                &audit_actor,
                "service_lane_prices_changed",
                Some(serde_json::json!({ "service_id": &id })),
            )?);
        }
        if let Some(pricing) = billing.platform_pricing.as_ref() {
            create_intents.push(audit_service::required::intent_preserving_actor(
                &audit_actor,
                "service_platform_price_set",
                Some(serde_json::json!({
                    "service_id": &id,
                    "metric_code": pricing.lago_metric_code.as_str(),
                })),
            )?);
        }
    }
    create_intents.push(audit_service::required::intent_preserving_actor(
        &audit_actor,
        "service_created",
        Some(serde_json::json!({
            "service_id": &id,
            "name": audit_service::required::text(
                audit_service::required::TextField::DisplayName,
                &new_service.name,
            ),
        })),
    )?);
    let created_commit = Box::pin(
        crate::services::catalog_skill_service::create_with_endpoints_and_intents(
            &state.db,
            &new_service,
            &auth_user.user_id.to_string(),
            &initial_skills,
            crate::services::catalog_skill_service::CreateIntent {
                request_id: &skill_request_id,
                fingerprint: &create_fingerprint,
            },
            if body.twin_of_service_id.is_some() {
                &twin_endpoints
            } else {
                &[]
            },
            &create_intents,
        ),
    )
    .await?;
    let new_service = created_commit.service;
    let id = new_service.id.clone();

    if new_service.billing.as_ref().is_some_and(|billing| {
        billing.platform_pricing.is_some()
            || billing.byok_pricing.is_some()
            || billing.platform_key_pricing.is_some()
    }) {
        Box::pin(state.billing.sync_service_price(&new_service)).await?;
    }

    if !created_commit.replayed {
        tracing::info!(service_id = %id, name = %new_service.name, created_by = %auth_user.user_id, "Service created");

        emit_event(
            state.telemetry.as_deref(),
            &auth_user.user_id.to_string(),
            auth_user.api_key_id.as_deref(),
            &tele,
            TelemetryEvent::AdminServiceCreated {
                slug: new_service.slug.clone(),
            },
        )
        .await;
    }

    // Auto-run endpoint discovery when the new service already carries a
    // spec URL so MCP tools and workflow operations appear without a
    // manual discover-endpoints call (#1290 follow-up).
    if catalog_spec_sync::should_auto_sync_service_endpoints(&new_service) {
        catalog_spec_sync::spawn_spec_endpoint_sync(state.db.clone(), id.clone());
    }

    // Brand-new catalog row -- no `UserService` can reference it yet,
    // so the viewer-routing fields default to "no binding" without a
    // lookup query.
    let created = fetch_service(&state, &id).await?;
    Ok(Json(
        service_to_response_with_eligibility(
            &state.config,
            &state.db,
            Some(&state.encryption_keys),
            created,
            None,
        )
        .await?,
    ))
}

/// DELETE /api/v1/services/:service_id
///
/// Deactivate a downstream service. Requires admin or service creator.
#[utoipa::path(
    delete,
    path = "/api/v1/services/{service_id}",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    responses(
        (status = 200, description = "Service deactivated", body = DeleteServiceResponse),
        (status = 403, description = "Forbidden", body = crate::errors::ErrorResponse),
        (status = 404, description = "Service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Services"
)]
pub async fn delete_service(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Json<DeleteServiceResponse>> {
    // CR-4: Use shared require_admin_or_creator helper instead of inline check
    let service = fetch_service(&state, &service_id).await?;
    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
        super::login_client_context::require_first_party_human(&auth_user)?;
        require_admin(&state, &auth_user).await?;
    } else {
        require_admin_or_creator(&state, &auth_user, &service).await?;
        super::catalog_authority::require_public_row_writer(&state, &auth_user, &service).await?;
    }

    let now = Utc::now();
    let actor = audit_service::AuditActor::from_auth_user(&auth_user);
    let delete_intent = audit_service::required::intent_preserving_actor(
        &actor,
        "service_deleted",
        Some(serde_json::json!({ "service_id": &service_id })),
    )?;
    let authority = crate::services::catalog_mutation_service::Authority {
        catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
        catalog_base_url: state.config.base_url.clone(),
        actor,
        first_party_human: super::login_client_context::require_first_party_human(&auth_user)
            .is_ok(),
        privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
        admin_required: service.offering_kind
            == crate::models::downstream_service::OfferingKind::Tool
            || super::services_helpers::is_admin(&state, &auth_user).await?,
    };
    let committed = Box::pin(
        crate::services::catalog_mutation_service::commit_deactivation(
            &state.db,
            &service,
            &authority,
            now,
            state.audit_chain_hmac_key.as_ref().as_ref(),
            &delete_intent,
        ),
    )
    .await?;

    if let Some(client_id) = committed.deactivated_oauth_client_id.as_deref() {
        tracing::info!(
            service_id = %service_id,
            oauth_client_id = %client_id,
            "OIDC OAuth client deactivated alongside service"
        );
    }

    // SEC-M2: Drain active legacy `user_service_connections` in bounded batches
    // using the durable marker committed with deactivation; any interrupted
    // drain is recovered automatically by the periodic lifecycle cleanup worker.
    if let Some(marker) = committed.cleanup_marker {
        crate::services::catalog_deactivation_service::drain_service(
            &state.db,
            &service_id,
            marker,
        )
        .await?;
    }

    if !committed.already_inactive {
        tracing::info!(service_id = %service_id, deactivated_by = %auth_user.user_id, "Service deactivated");
    }

    // CR-16: Use typed response struct
    Ok(Json(DeleteServiceResponse {
        message: "Service deactivated".to_string(),
    }))
}

/// GET /api/v1/services/{service_id}
///
/// Get a single service by ID. Requires authentication.
#[utoipa::path(
    get,
    path = "/api/v1/services/{service_id}",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    responses(
        (status = 200, description = "Downstream service", body = ServiceResponse),
        (status = 404, description = "Service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Services"
)]
pub async fn get_service(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Json<ServiceResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    let viewer_id = auth_user.user_id.to_string();
    if crate::services::platform_key_service::model_only(&service) {
        super::login_client_context::require_first_party_human(&auth_user)?;
        super::admin_helpers::require_admin_or_operator(
            &state,
            &auth_user,
            "admin.platform_models.credential_metadata",
        )
        .await?;
    } else {
        crate::services::catalog_service::enforce_catalog_read_access(
            &state.db, &viewer_id, &service,
        )
        .await?;
    }
    // Issue #416: surface the viewer's own routing for this catalog row
    // so /services/$id can render the editable Routing section.
    let mut viewer_routing =
        compute_viewer_routing(&state.db, &viewer_id, &[service.id.as_str()]).await?;
    let routing = viewer_routing.remove(&service.id);
    let can_inspect = super::services_helpers::is_admin(&state, &auth_user).await?;
    let can_resync_identity = can_resync_identity(&state, &auth_user, &service).await?;
    let mut response = service_to_response_with_eligibility(
        &state.config,
        &state.db,
        can_inspect.then_some(state.encryption_keys.as_ref()),
        service,
        routing.as_ref(),
    )
    .await?;
    response.can_resync_identity = Some(can_resync_identity);
    Ok(Json(response))
}

/// PUT /api/v1/services/{service_id}
///
/// Update a downstream service. Requires admin or original creator.
#[utoipa::path(
    put,
    path = "/api/v1/services/{service_id}",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    request_body = UpdateServiceRequest,
    responses(
        (status = 200, description = "Updated downstream service", body = ServiceResponse),
        (status = 400, description = "Validation error", body = crate::errors::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::errors::ErrorResponse),
        (status = 404, description = "Service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Services"
)]
pub async fn update_service(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(service_id): Path<String>,
    Json(body): Json<UpdateServiceRequest>,
) -> AppResult<Json<ServiceResponse>> {
    Box::pin(update_service_inner(
        state, auth_user, tele, service_id, body,
    ))
    .await
}

/// Raw ingress retains the typed handler's authorization and mutation path,
/// while preventing serde's type/enum errors from echoing request values.
pub async fn update_service_request(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(service_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> AppResult<Json<ServiceResponse>> {
    update_service(
        State(state),
        auth_user,
        tele,
        Path(service_id),
        Json(decode_service_request(body)?),
    )
    .await
}

pub(crate) async fn update_service_inner(
    state: AppState,
    auth_user: AuthUser,
    tele: TelemetryContext,
    service_id: String,
    body: UpdateServiceRequest,
) -> AppResult<Json<ServiceResponse>> {
    update_service_at_revision(state, auth_user, tele, service_id, body, None).await
}

/// Optional caller revision uses the existing catalog transaction's update predicate.
/// Ordinary catalog callers retain their existing behavior.
pub(crate) async fn update_service_at_revision(
    state: AppState,
    auth_user: AuthUser,
    tele: TelemetryContext,
    service_id: String,
    mut body: UpdateServiceRequest,
    expected_updated_at: Option<chrono::DateTime<Utc>>,
) -> AppResult<Json<ServiceResponse>> {
    // Keep large transaction and billing futures out of this handler's state.
    // Direct callers and debug tests must fit the default thread stack too.
    super::login_client_context::require_first_party_human(&auth_user)?;
    if let Some(inference) = body.inference.as_mut().and_then(Option::as_mut) {
        if let Some(voice) = &inference.voice {
            crate::services::inference_voice::validate(voice)?;
        }
        inference.realtime |= inference.voice.is_some();
    }

    if body.offering_kind == Some(crate::models::downstream_service::OfferingKind::Tool) {
        super::login_client_context::require_first_party_human(&auth_user)?;
    }
    let skill_fingerprint_input = crate::crypto::secret_json::SecretJson(
        serde_json::to_value(&body)
            .map_err(|_| AppError::Internal("Cannot fingerprint service update".into()))?,
    );
    let service = fetch_service(&state, &service_id).await?;
    if expected_updated_at.is_some_and(|expected| {
        expected.timestamp_millis() != service.updated_at.timestamp_millis()
    }) {
        return Err(AppError::Conflict(
            "Credential changed; reload before retrying".into(),
        ));
    }
    let ingress_admin = super::services_helpers::is_admin(&state, &auth_user).await?;
    if crate::services::platform_key_service::model_only(&service) {
        super::login_client_context::require_first_party_human(&auth_user)?;
        require_admin(&state, &auth_user).await?;
    }
    let row_authority = super::catalog_authority::require_service_update_authority(
        &state, &auth_user, &service, &body,
    )
    .await?;
    let tools_manager =
        row_authority == Some(super::catalog_authority::CatalogAuthority::ToolsManager);
    if tools_manager {
        if body
            .credential
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            return Err(AppError::Forbidden(
                "Only an Admin may clear a shared credential".into(),
            ));
        }
        if body.credential.is_some()
            && (service.tools_credential_frozen
                || !service.credential_encrypted.is_empty()
                || service.auth_method == "none")
        {
            return Err(AppError::Forbidden(
                "Only an Admin may replace a credential".into(),
            ));
        }
        if body
            .base_url
            .as_ref()
            .is_some_and(|v| v != &service.base_url)
            && (body.credential.is_some()
                || service.tools_credential_frozen
                || !service.credential_encrypted.is_empty())
        {
            return Err(AppError::Forbidden(
                "Credential destination is frozen; ask an Admin".into(),
            ));
        }
        if body.base_url.as_ref() == Some(&service.base_url) {
            body.base_url = None;
        }
    } else if row_authority == Some(super::catalog_authority::CatalogAuthority::CatalogManager) {
        if body.is_active.is_some() && service.created_by != auth_user.user_id.to_string() {
            return Err(AppError::Forbidden("A Catalog Manager can only deactivate or reactivate services they created; ask an Admin".into()));
        }
        super::catalog_authority::check_destination_change(
            &state,
            &auth_user.user_id.to_string(),
            &service,
            body.base_url.as_deref(),
        )
        .await?;
    }

    if body.destination_targets.is_some() {
        require_admin(&state, &auth_user).await?;
    }
    let skill_update = crate::services::catalog_skill_service::SkillUpdate {
        recommended_skills: body.recommended_skills.clone(),
        recommended_skill_refs: body.recommended_skill_refs.clone(),
        clear_refs: body.clear_skill_refs,
    };
    if skill_update.is_present()
        && let Some(request_id) = &body.skills_request_id
        && crate::services::catalog_skill_service::has_human_operation(
            &state.db,
            &auth_user.user_id.to_string(),
            request_id,
        )
        .await?
    {
        let result = Box::pin(crate::services::catalog_skill_service::commit_with_audit(
            &state.db,
            &service_id,
            &crate::services::catalog_skill_service::SkillActor::Human {
                id: auth_user.user_id.to_string(),
            },
            &skill_update,
            body.skills_revision.unwrap_or(0),
            request_id,
            &bson::Document::new(),
            &bson::Document::new(),
            None,
            Some(&skill_fingerprint_input),
            Some((
                &audit_service::AuditActor::from_auth_user(&auth_user),
                state.audit_chain_hmac_key.as_ref().as_ref(),
            )),
            None, // Durable receipt replay does not perform a new mutation.
        ))
        .await?;
        return Box::pin(complete_replayed_skill_update(
            &state,
            &auth_user,
            &result.service,
            &body,
        ))
        .await;
    }
    if body.inference.is_some()
        || body.platform_key.is_some()
        || (body.credential.is_some() && !tools_manager)
        || body.proxy_operation_policy.is_some()
        || body.clear_credential
    {
        require_admin(&state, &auth_user).await?;
    }
    if body.platform_key.is_none()
        && service.platform_key.is_none()
        && body
            .credential
            .as_ref()
            .is_some_and(|key| !key.trim().is_empty())
        && !crate::services::platform_key_service::legacy_master_credential(&service)
    {
        body.platform_key = Some(Default::default());
    }
    if let Some(config) = body.platform_key.as_mut() {
        crate::services::platform_key_service::validate_config(
            &state.db,
            config,
            service.provider_config_id.as_deref(),
        )
        .await?;
    }
    if crate::services::platform_key_service::model_only(&service)
        && body.platform_key.as_ref().is_some_and(|next| {
            service
                .platform_key
                .as_ref()
                .is_some_and(|old| old.purpose != next.purpose)
        })
    {
        return Err(AppError::ValidationError("Model-only credential purpose cannot be changed; create a separate ordinary catalog record".into()));
    }
    let mut lane_price_changed = false;
    let mut platform_price_changed = false;
    if let Some(billing) = body.billing.as_mut() {
        billing.preserve_omitted_fields(service.billing.as_ref());
        if billing.byok_present
            || billing.platform_present
            || billing.present_fields.contains("managed_execution")
        {
            require_admin(&state, &auth_user).await?;
        }
        crate::services::billing::pricing::normalize_lane_pricing(
            &service.slug,
            service.billing.as_ref(),
            billing,
        )?;
        crate::services::billing::pricing::validate_operation_keys(
            &state.db,
            &service.id,
            &service.slug,
            service.billing.as_ref(),
            billing,
        )
        .await?;
        lane_price_changed = billing.byok_pricing
            != service
                .billing
                .as_ref()
                .and_then(|b| b.byok_pricing.clone())
            || billing.platform_key_pricing
                != service
                    .billing
                    .as_ref()
                    .and_then(|b| b.platform_key_pricing.clone());

        let current_pricing = service
            .billing
            .as_ref()
            .and_then(|current| current.platform_pricing.as_ref());
        platform_price_changed = billing
            .platform_pricing
            .as_ref()
            .map(|pricing| pricing.credits_per_unit.trim())
            != current_pricing.map(|pricing| pricing.credits_per_unit.as_str());
        if platform_price_changed {
            require_admin(&state, &auth_user).await?;
            crate::services::billing::pricing::normalize_platform_pricing(
                &service.slug,
                service.billing.as_ref(),
                billing,
            )?;
        } else {
            // Sync state and Lago metric identity are server-owned. Preserve
            // them when ordinary service edits echo an unchanged price.
            billing.platform_pricing = current_pricing.cloned();
            billing.platform_pricing_cleanup_metric_code = service
                .billing
                .as_ref()
                .and_then(|current| current.platform_pricing_cleanup_metric_code.clone());
        }
    }

    // Build the $set document with only provided fields
    if matches!(
        service.auth_method.as_str(),
        nyxid_service_adapters::ifttt::AUTH_METHOD | nyxid_service_adapters::ifttt_mcp::AUTH_METHOD
    ) {
        let base_url = body.base_url.as_deref().unwrap_or(&service.base_url);
        if service.auth_method == nyxid_service_adapters::ifttt_mcp::AUTH_METHOD {
            nyxid_service_adapters::ifttt_mcp::validate_destination(base_url)
                .map_err(|error| AppError::ValidationError(error.to_string()))?;
        } else {
            nyxid_service_adapters::ifttt::validate_destination(base_url)
                .map_err(|error| AppError::ValidationError(error.to_string()))?;
        }
        user_service_service::validate_ifttt_identity(
            &service.auth_method,
            body.identity_propagation_mode
                .as_deref()
                .unwrap_or(&service.identity_propagation_mode),
            body.forward_access_token
                .unwrap_or(service.forward_access_token),
            body.inject_delegation_token
                .unwrap_or(service.inject_delegation_token),
        )?;
        if !body
            .ws_frame_injections
            .as_deref()
            .unwrap_or(&service.ws_frame_injections)
            .is_empty()
        {
            return Err(AppError::ValidationError(
                "IFTTT does not support WebSocket frame injection".into(),
            ));
        }
    }
    if body.service_category.is_some() {
        require_admin(&state, &auth_user).await?;
    }
    let mut proposed = service.clone();
    if let Some(scheme) = &body.auth_scheme {
        proposed.auth_scheme = scheme.clone();
    }
    crate::services::catalog_auth_scheme::validate(
        &proposed.auth_method,
        proposed.auth_scheme.as_deref(),
    )?;
    if let Some(category) = &body.service_category {
        proposed.service_category =
            derive_http_service_category(&service.auth_method, Some(category))?;
        proposed.requires_user_credential = proposed.service_category == "connection";
    }
    if let Some(kind) = body.offering_kind {
        proposed.offering_kind = kind;
    }
    if let Some(topics) = &body.topics {
        proposed.topics = topics.clone();
    }
    if let Some(supplier) = &body.supplier {
        proposed.supplier = supplier.clone();
    }
    if let Some(source) = &body.import_source {
        proposed.import_source = source
            .clone()
            .map(crate::services::catalog_import_source::CatalogImportSourceDto::into_model)
            .transpose()?;
    }
    if body
        .credential
        .as_ref()
        .is_some_and(|c| !c.trim().is_empty())
    {
        proposed.credential_encrypted = vec![1];
    }
    if let Some(config) = &body.platform_key {
        proposed.platform_key = Some(config.clone());
    }
    crate::services::tool_topics::validate_tool_service(&proposed)?;
    let mut set_doc = doc! {};
    if body.auth_scheme.is_some() {
        set_doc.insert(
            "auth_scheme",
            bson::to_bson(&proposed.auth_scheme).map_err(|e| AppError::Internal(e.to_string()))?,
        );
    }
    if body.clear_credential {
        if body.credential.is_some() {
            return Err(AppError::ValidationError(
                "clear_credential conflicts with credential".into(),
            ));
        }
        set_doc.insert(
            "secret_context_versions",
            crate::services::catalog_credential_record_service::version_update(
                &state.encryption_keys,
                false,
            )?,
        );
        set_doc.insert(
            "credential_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: vec![],
            },
        );
    }
    if body.service_category.is_some() {
        set_doc.insert("service_category", &proposed.service_category);
        set_doc.insert(
            "requires_user_credential",
            proposed.requires_user_credential,
        );
    }
    if body.offering_kind.is_some() {
        set_doc.insert(
            "offering_kind",
            bson::to_bson(&proposed.offering_kind)
                .map_err(|e| AppError::Internal(e.to_string()))?,
        );
    }
    if body.topics.is_some() {
        set_doc.insert("topics", &proposed.topics);
    }
    if body.supplier.is_some() {
        set_doc.insert("supplier", &proposed.supplier);
    }
    if body.import_source.is_some() {
        set_doc.insert(
            "import_source",
            bson::to_bson(&proposed.import_source)
                .map_err(|e| AppError::Internal(e.to_string()))?,
        );
    }
    if let Some(credential) = body
        .credential
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        if service.service_type != "http" || service.auth_method == "oidc" {
            return Err(AppError::ValidationError(
                "This service does not accept a downstream master credential".into(),
            ));
        }
        if service.auth_method == "none" {
            crate::services::platform_key_service::effective_auth(&state.db, &service).await?;
        }
        if service.platform_key.is_none() && body.platform_key.is_none() {
            validate_master_credential_shape(
                &service.auth_method,
                true,
                &service.service_category,
                service.provider_config_id.as_deref(),
            )?;
        }
        if service.auth_method == "token_exchange" {
            let config = body
                .token_exchange_config
                .as_ref()
                .or(service.token_exchange_config.as_ref())
                .ok_or_else(|| {
                    AppError::ValidationError("token_exchange_config is required".into())
                })?;
            crate::services::provider_token_exchange_service::parse_credential(
                credential,
                &config.credential_fields,
            )?;
        }
        if service.auth_method == nyxid_service_adapters::ifttt::AUTH_METHOD {
            nyxid_service_adapters::ifttt::validate_credential(credential)
                .map_err(|error| AppError::ValidationError(error.to_string()))?;
        }
        let encrypted = crate::services::catalog_credential_record_service::encrypt(
            &state.encryption_keys,
            &service.id,
            crate::services::catalog_credential_record_service::owner(&service)?,
            credential.as_bytes(),
        )
        .await?;
        set_doc.insert(
            "secret_context_versions",
            crate::services::catalog_credential_record_service::version_update(
                &state.encryption_keys,
                true,
            )?,
        );
        set_doc.insert(
            "credential_encrypted",
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: encrypted,
            },
        );
    }
    if let Some(check) = &body.credential_verification {
        if let Some(check) = check {
            crate::services::credential_verification::validate_declaration(check)?;
        }
        set_doc.insert("credential_verification_admin_modified", true);
        set_doc.insert(
            "credential_verification",
            bson::to_bson(check)
                .map_err(|_| AppError::Internal("Verification metadata encoding failed".into()))?,
        );
    }
    if let Some(inference) = &body.inference {
        set_doc.insert("inference_admin_modified", true);
        set_doc.insert(
            "inference",
            bson::to_bson(inference).map_err(|e| AppError::Internal(e.to_string()))?,
        );
    }
    if let Some(platform_key) = &body.platform_key {
        set_doc.insert(
            "platform_key",
            bson::to_bson(platform_key).map_err(|e| AppError::Internal(e.to_string()))?,
        );
    }
    let mut http_docs_refresh: Option<api_docs_service::ServiceDocumentationMetadata> = None;
    let mut explicit_openapi_spec_url: Option<Option<String>> = None;
    let mut explicit_asyncapi_spec_url: Option<Option<String>> = None;

    if let Some(ref name) = body.name {
        if name.is_empty() || name.len() > 200 {
            return Err(AppError::ValidationError(
                "name must be between 1 and 200 characters".to_string(),
            ));
        }
        set_doc.insert("name", name.as_str());
    }

    if let Some(ref description) = body.description {
        if description.len() > 500 {
            return Err(AppError::ValidationError(
                "description must not exceed 500 characters".to_string(),
            ));
        }
        set_doc.insert("description", description.as_str());
    }

    if let Some(is_active) = body.is_active {
        set_doc.insert("is_active", is_active);
    }

    if let Some(ref visibility) = body.visibility {
        match visibility.as_str() {
            "public" | "private" => {
                // Reject changing to public if the service has developer_app_ids
                // (unless they're being cleared in this same request).
                if visibility == "public" {
                    let clearing_app_ids = body
                        .developer_app_ids
                        .as_ref()
                        .is_some_and(|ids| ids.is_empty());
                    let has_app_ids = service
                        .developer_app_ids
                        .as_ref()
                        .is_some_and(|ids| !ids.is_empty());
                    if has_app_ids && !clearing_app_ids {
                        return Err(AppError::ValidationError(
                            "Cannot change visibility to public while developer_app_ids is set. \
                             Clear developer_app_ids first."
                                .to_string(),
                        ));
                    }
                }
                set_doc.insert("visibility", visibility.as_str());
            }
            other => {
                return Err(AppError::ValidationError(format!(
                    "Invalid visibility: {other}. Must be public or private"
                )));
            }
        }
    }

    match service.service_type.as_str() {
        "http" => {
            if body.ssh_config.is_some() {
                return Err(AppError::ValidationError(
                    "ssh_config is only valid for SSH services".to_string(),
                ));
            }

            let refresh_openapi_url = should_refresh_openapi_url(&service, &body);
            let refresh_asyncapi_url = should_refresh_asyncapi_url(&service, &body);

            let openapi_spec_url = body
                .openapi_spec_url
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            let asyncapi_spec_url = body
                .asyncapi_spec_url
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);

            if let Some(ref base_url) = body.base_url {
                validate_base_url(base_url)?;
                if base_url.len() > 2048 {
                    return Err(AppError::ValidationError(
                        "base_url must not exceed 2048 characters".to_string(),
                    ));
                }
                set_doc.insert("base_url", base_url.as_str());
            }

            // Track explicit spec URL values for resolve_spec_url_update,
            // but don't insert into set_doc here -- the http_docs_refresh block
            // below handles the final insert to avoid duplicate BSON keys.
            if body.openapi_spec_url.is_some() {
                explicit_openapi_spec_url = Some(openapi_spec_url.clone());
                if let Some(ref url) = openapi_spec_url {
                    validate_optional_spec_url(url)?;
                }
            }

            if body.asyncapi_spec_url.is_some() {
                explicit_asyncapi_spec_url = Some(asyncapi_spec_url.clone());
                if let Some(ref url) = asyncapi_spec_url {
                    validate_optional_spec_url(url)?;
                }
            }

            if let Some(ref mode) = body.identity_propagation_mode {
                let valid_modes = ["none", "headers", "jwt", "both"];
                if !valid_modes.contains(&mode.as_str()) {
                    return Err(AppError::ValidationError(format!(
                        "identity_propagation_mode must be one of: {}",
                        valid_modes.join(", ")
                    )));
                }
                set_doc.insert("identity_propagation_mode", mode.as_str());
            }
            if let Some(include_uid) = body.identity_include_user_id {
                set_doc.insert("identity_include_user_id", include_uid);
            }
            if let Some(include_email) = body.identity_include_email {
                set_doc.insert("identity_include_email", include_email);
            }
            if let Some(include_name) = body.identity_include_name {
                set_doc.insert("identity_include_name", include_name);
            }
            if let Some(include) = body.identity_include_principal {
                set_doc.insert("identity_include_principal", include);
            } else if service.identity_include_principal
                && (body
                    .base_url
                    .as_ref()
                    .is_some_and(|url| url != &service.base_url)
                    || body
                        .destination_targets
                        .as_ref()
                        .is_some_and(|targets| targets != &service.destination_targets))
            {
                // A new recipient needs an explicit disclosure decision.
                set_doc.insert("identity_include_principal", false);
            }
            if let Some(issuer) = &body.identity_token_issuer {
                state.config.validate_token_issuer(issuer.as_deref())?;
                set_doc.insert(
                    "identity_token_issuer",
                    issuer.as_deref().map_or(bson::Bson::Null, bson::Bson::from),
                );
            }
            if let Some(ref audience) = body.identity_jwt_audience {
                if audience.len() > 2048 {
                    return Err(AppError::ValidationError(
                        "identity_jwt_audience must not exceed 2048 characters".to_string(),
                    ));
                }
                set_doc.insert("identity_jwt_audience", audience.as_str());
            }
            if let Some(forward) = body.forward_access_token {
                set_doc.insert("forward_access_token", forward);
            }
            if let Some(inject) = body.inject_delegation_token {
                set_doc.insert("inject_delegation_token", inject);
            }
            if let Some(ref scope) = body.delegation_token_scope {
                let scope = if scope.is_empty() {
                    "llm:proxy"
                } else {
                    scope.as_str()
                };

                for s in scope.split_whitespace() {
                    if !SERVICE_DELEGATION_SCOPES.contains(&s) {
                        return Err(AppError::ValidationError(format!(
                            "Invalid delegation_token_scope '{}'. Must be one of: {}",
                            s,
                            SERVICE_DELEGATION_SCOPES.join(", ")
                        )));
                    }
                }

                set_doc.insert("delegation_token_scope", scope);
            }

            // Replace the declarative token exchange config. Only meaningful
            // on services whose `auth_method` is already `token_exchange`;
            // rejected otherwise so admins don't silently attach config to
            // services that will never read it.
            if let Some(ref new_config) = body.token_exchange_config {
                if service.auth_method != "token_exchange" {
                    return Err(AppError::ValidationError(
                        "token_exchange_config can only be set on services with \
                         auth_method = 'token_exchange'"
                            .to_string(),
                    ));
                }
                validate_token_exchange_config(new_config)?;
                set_doc.insert(
                    "token_exchange_config",
                    bson::to_bson(new_config).map_err(|e| {
                        AppError::Internal(format!("BSON serialization error: {e}"))
                    })?,
                );
            }

            let docs_base_url = body.base_url.as_deref().unwrap_or(&service.base_url);
            let explicit_openapi = if body.openapi_spec_url.is_some() {
                openapi_spec_url.clone()
            } else if refresh_openapi_url {
                None
            } else {
                service.openapi_spec_url.clone()
            };
            let explicit_asyncapi = if body.asyncapi_spec_url.is_some() {
                asyncapi_spec_url.clone()
            } else if refresh_asyncapi_url {
                None
            } else {
                service.asyncapi_spec_url.clone()
            };
            http_docs_refresh = if !(refresh_openapi_url || refresh_asyncapi_url) {
                None
            } else {
                Some(
                    Box::pin(api_docs_service::discover_service_docs(
                        docs_base_url,
                        explicit_openapi,
                        explicit_asyncapi,
                    ))
                    .await,
                )
            };
        }
        "ssh" => {
            let has_http_only_updates = body.base_url.is_some()
                || body.openapi_spec_url.is_some()
                || body.asyncapi_spec_url.is_some()
                || body.identity_propagation_mode.is_some()
                || body.identity_include_user_id.is_some()
                || body.identity_include_email.is_some()
                || body.identity_include_name.is_some()
                || body.identity_include_principal.is_some()
                || body.identity_jwt_audience.is_some()
                || body.identity_token_issuer.is_some()
                || body.forward_access_token.is_some()
                || body.inject_delegation_token.is_some()
                || body.delegation_token_scope.is_some();
            if has_http_only_updates {
                return Err(AppError::ValidationError(
                    "HTTP-specific fields cannot be updated on SSH services".to_string(),
                ));
            }

            if let Some(ref ssh_config) = body.ssh_config {
                let updated_ssh_config = ssh_service::build_ssh_config(
                    &state.encryption_keys,
                    &service_id,
                    service.ssh_config.as_ref(),
                    ssh_service::SshConfigInput {
                        host: ssh_config.host.as_str(),
                        port: ssh_config.port,
                        certificate_auth_enabled: ssh_config.certificate_auth_enabled,
                        ssh_auth_mode: ssh_config.ssh_auth_mode,
                        certificate_ttl_minutes: ssh_config.certificate_ttl_minutes,
                        allowed_principals: &ssh_config.allowed_principals,
                    },
                )
                .await?;
                set_doc.insert(
                    "ssh_config",
                    bson::to_bson(&updated_ssh_config).map_err(|e| {
                        AppError::Internal(format!("BSON serialization error: {e}"))
                    })?,
                );
                set_doc.insert(
                    "base_url",
                    ssh_service::target_base_url(&updated_ssh_config.host, updated_ssh_config.port),
                );
            }
        }
        other => {
            return Err(AppError::Internal(format!(
                "Unsupported service type: {other}"
            )));
        }
    }

    // Rich metadata fields (apply to all service types).
    // Empty strings clear the field (set to null), matching openapi_spec_url pattern.
    if let Some(ref icon) = body.icon_url {
        validate_service_icon_url(&state, icon).await?;
        set_doc.insert(
            "icon_url",
            if icon.is_empty() {
                bson::Bson::Null
            } else {
                bson::Bson::String(icon.clone())
            },
        );
    }
    if body.homepage_url.is_some() {
        let val = body
            .homepage_url
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let Some(url) = val {
            validate_optional_spec_url(url)?;
            set_doc.insert("homepage_url", url);
        } else {
            set_doc.insert("homepage_url", bson::Bson::Null);
        }
    }
    if body.repository_url.is_some() {
        let val = body
            .repository_url
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let Some(url) = val {
            validate_optional_spec_url(url)?;
            set_doc.insert("repository_url", url);
        } else {
            set_doc.insert("repository_url", bson::Bson::Null);
        }
    }
    if body.issues_url.is_some() {
        let val = body
            .issues_url
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let Some(url) = val {
            validate_optional_spec_url(url)?;
            set_doc.insert("issues_url", url);
        } else {
            set_doc.insert("issues_url", bson::Bson::Null);
        }
    }
    if let Some(ref caps) = body.capabilities {
        let bson_caps = bson::to_bson(caps)
            .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?;
        set_doc.insert("capabilities", bson_caps);
    }
    let mut next_resale_billable: Option<bool> = None;
    let mut next_billing_for_audit: Option<ServiceBilling> = None;
    if body.billing.is_some() {
        validate_service_billing(body.billing.as_deref())?;
        let next_billing = body.billing.clone().filter(|billing| {
            billing.platform_billable
                || billing.managed_execution.is_some()
                || billing.platform_charge_nyxid_credentials_only
                || billing.platform_metric.is_some()
                || billing.platform_pricing.is_some()
                || billing.platform_pricing_cleanup_metric_code.is_some()
                || billing.byok_pricing.is_some()
                || billing.platform_key_pricing.is_some()
                || billing.byok_pricing_cleanup_metric_code.is_some()
                || billing.platform_key_pricing_cleanup_metric_code.is_some()
                || !billing.component_cleanup_metric_codes.is_empty()
                || billing.resale_billable
                || billing.lago_resale_metric_code.is_some()
        });
        next_resale_billable = Some(
            next_billing
                .as_ref()
                .is_some_and(|billing| billing.resale_billable),
        );
        next_billing_for_audit = next_billing.as_ref().map(|billing| billing.value.clone());
        set_doc.insert(
            "billing",
            match next_billing {
                Some(billing) => bson::to_bson(&billing.value)
                    .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?,
                None => bson::Bson::Null,
            },
        );
    }
    if body.auth_notes.is_some() {
        let val = body
            .auth_notes
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let Some(notes) = val {
            if notes.len() > 4096 {
                return Err(AppError::ValidationError(
                    "auth_notes must not exceed 4096 characters".to_string(),
                ));
            }
            set_doc.insert("auth_notes", notes);
        } else {
            set_doc.insert("auth_notes", bson::Bson::Null);
        }
    }
    if body.known_limitations.is_some() {
        let val = body
            .known_limitations
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let Some(lim) = val {
            if lim.len() > 4096 {
                return Err(AppError::ValidationError(
                    "known_limitations must not exceed 4096 characters".to_string(),
                ));
            }
            set_doc.insert("known_limitations", lim);
        } else {
            set_doc.insert("known_limitations", bson::Bson::Null);
        }
    }
    if let Some(ref perms) = body.required_permissions {
        if perms.len() > 100 {
            return Err(AppError::ValidationError(
                "required_permissions must not exceed 100 entries".to_string(),
            ));
        }
        for p in perms {
            if p.len() > 256 {
                return Err(AppError::ValidationError(
                    "Each permission must not exceed 256 characters".to_string(),
                ));
            }
        }
        let bson_perms = bson::to_bson(perms)
            .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?;
        set_doc.insert("required_permissions", bson_perms);
    }
    if body.examples_url.is_some() {
        let val = body
            .examples_url
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let Some(url) = val {
            validate_optional_spec_url(url)?;
            set_doc.insert("examples_url", url);
        } else {
            set_doc.insert("examples_url", bson::Bson::Null);
        }
    }
    if let Some(ref app_ids) = body.developer_app_ids {
        // Effective visibility: use the value being set in this request,
        // or fall back to the service's current visibility.
        let effective_visibility = body.visibility.as_deref().unwrap_or(&service.visibility);
        if !app_ids.is_empty() && effective_visibility != "private" {
            return Err(AppError::ValidationError(
                "developer_app_ids can only be set on private services".to_string(),
            ));
        }
        validate_developer_app_ids(&state, &auth_user, "developer_app_ids", app_ids).await?;
        let bson_ids = bson::to_bson(app_ids)
            .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?;
        set_doc.insert("developer_app_ids", bson_ids);
    }
    if body.app_access.is_some() || body.refused_app_ids.is_some() {
        validate_developer_app_ids(
            &state,
            &auth_user,
            "refused_app_ids",
            body.refused_app_ids.as_deref().unwrap_or_default(),
        )
        .await?;
        if let Some(access) = body.app_access {
            set_doc.insert(
                "app_access",
                bson::to_bson(&access).map_err(|e| AppError::Internal(e.to_string()))?,
            );
        }
        if let Some(ids) = &body.refused_app_ids {
            set_doc.insert("refused_app_ids", ids.clone());
        }
    }
    if let Some(ref ids) = body.introspection_client_ids {
        super::services_helpers::validate_introspection_client_ids(&state, &auth_user, ids).await?;
        let values = bson::to_bson(ids)
            .map_err(|error| AppError::Internal(format!("BSON serialization error: {error}")))?;
        set_doc.insert("introspection_client_ids", values);
    }
    if let Some(ref ua) = body.custom_user_agent {
        match crate::services::user_service_service::validate_custom_user_agent_update(ua)? {
            None => {
                set_doc.insert("custom_user_agent", bson::Bson::Null);
            }
            Some(trimmed) => {
                set_doc.insert("custom_user_agent", trimmed);
            }
        }
    }

    // default_request_headers (NyxID#356):
    //   None         => leave unchanged
    //   Some(None)   => explicit clear (Bson::Null)
    //   Some(Some()) => reconcile redaction placeholders against the
    //                    currently stored list, validate, then replace
    let default_headers_changed = body.default_request_headers.is_some();
    let default_headers_payload_names: Vec<String> = match &body.default_request_headers {
        Some(Some(list)) => list.iter().map(|h| h.name.clone()).collect(),
        _ => Vec::new(),
    };
    let mut header_source_filter = None;
    if let Some(drh) = body.default_request_headers.clone() {
        crate::services::provider_service::validate_seeded_header_capacity(
            &service.slug,
            drh.as_deref()
                .unwrap_or_default()
                .iter()
                .map(|h| h.name.as_str()),
        )?;
        let owner = crate::services::ownership_transfer_service::catalog_owner(&service);
        header_source_filter = Some(
            crate::services::default_header_service::source_filter(
                &state.db,
                DOWNSTREAM_SERVICES,
                &service.id,
                if service.owner_user_id.is_some() {
                    "owner_user_id"
                } else {
                    "created_by"
                },
                owner,
                service.default_request_headers.as_deref(),
            )
            .await?,
        );
        let prepared = crate::services::default_header_service::prepare_update(
            Some(state.encryption_keys.as_ref()),
            DOWNSTREAM_SERVICES,
            &service.id,
            owner,
            drh.unwrap_or_default(),
            service.default_request_headers.as_deref(),
        )
        .await?;
        set_doc.insert(
            "default_request_headers",
            bson::to_bson(&prepared)
                .map_err(|_| AppError::Internal("Header storage encoding failed".into()))?,
        );
    }

    if let Some(ref rules) = body.ws_frame_injections {
        crate::services::ws_frame_injector::validate_rules(rules)?;
        set_doc.insert(
            "ws_frame_injections",
            bson::to_bson(rules)
                .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?,
        );
    }

    let mut next_anonymous_rules: Option<Vec<AnonymousEndpointRule>> = None;
    if let Some(ref rules) = body.anonymous_endpoints {
        anonymous_endpoint_service::validate_rule_list(rules)?;
        next_anonymous_rules = Some(rules.clone());
        set_doc.insert(
            "anonymous_endpoints",
            bson::to_bson(rules)
                .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?,
        );
    }

    let mut destination_service = service.clone();
    destination_service.destination_targets = body
        .destination_targets
        .clone()
        .unwrap_or_else(|| service.destination_targets.clone());
    if let Some(config) = &body.platform_key {
        destination_service.platform_key = Some(config.clone());
    }
    let destination_auth = if !destination_service.destination_targets.is_empty() {
        crate::services::destination_routing::effective_catalog_auth(
            &state.db,
            &destination_service,
        )
        .await?
    } else {
        service.auth_method.clone()
    };
    let next_targets = crate::services::destination_routing::normalize_targets(
        &service.slug,
        &destination_auth,
        &service.service_type,
        destination_service.destination_targets,
        body.proxy_operation_policy
            .as_ref()
            .map(Option::as_ref)
            .unwrap_or(service.proxy_operation_policy.as_ref()),
    )?;
    if body.destination_targets.is_some() {
        set_doc.insert(
            "destination_targets",
            bson::to_bson(&next_targets).map_err(|error| AppError::Internal(error.to_string()))?,
        );
    }
    if let Some(policy) = body.proxy_operation_policy.clone() {
        let normalized = policy
            .map(crate::services::proxy_authorization::normalize_policy)
            .transpose()?;
        set_doc.insert(
            "proxy_operation_policy",
            bson::to_bson(&normalized)
                .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?,
        );
    }

    anonymous_endpoint_service::validate_service_update_anonymous_compatibility(
        &service,
        body.identity_propagation_mode.as_deref(),
        body.forward_access_token,
        body.inject_delegation_token,
        next_anonymous_rules.as_deref(),
        next_resale_billable,
    )?;

    crate::services::caller_token_approval::prepare_update(
        &service,
        &mut set_doc,
        body.approve_caller_token_destination.as_ref(),
    )?;
    let effective_base = set_doc
        .get_str("base_url")
        .unwrap_or(&service.base_url)
        .to_owned();
    if let Some(approve) = body.approve_private_destination {
        if approve
            && (service.owner_user_id.is_some()
                || !crate::services::catalog_endpoint_service::catalog_owns_url(
                    &state.db, &service,
                )
                .await?
                || !crate::services::proxy_destination::approvable_url(&effective_base))
        {
            return Err(AppError::ValidationError(
                "Private destination approval requires a catalog-owned HTTP base URL".into(),
            ));
        }
        set_doc.insert(
            "approved_private_base_url",
            approve.then_some(effective_base),
        );
    } else if service.approved_private_base_url.is_some() && effective_base != service.base_url {
        set_doc.insert("approved_private_base_url", bson::Bson::Null);
    }

    // Addresses of API descriptions reach `set_doc` only after the refresh below.
    let addresses = body.openapi_spec_url.is_some() || body.asyncapi_spec_url.is_some();
    if set_doc.is_empty() && !addresses && !skill_update.is_present() {
        if body
            .credential
            .as_ref()
            .is_some_and(|value| value.trim().is_empty())
        {
            return get_service(State(state), auth_user, Path(service_id)).await;
        }
        return Err(AppError::ValidationError(
            "At least one field must be provided for update".to_string(),
        ));
    }

    // Validate the complete effective contract, including fields outside the
    // billing patch (destination, credentials and identity forwarding).
    let mut managed_proposed =
        bson::to_document(&service).map_err(|e| AppError::Internal(e.to_string()))?;
    managed_proposed.extend(set_doc.clone());
    let managed_proposed: DownstreamService =
        bson::from_document(managed_proposed).map_err(|e| AppError::Internal(e.to_string()))?;
    crate::services::telnyx_platform_service::validate_catalog(&managed_proposed)?;
    catalog_app_access::validate_with_provider(
        &managed_proposed,
        managed_proposed.provider_config_id.as_deref(),
    )?;
    if body.app_access.flatten().is_some()
        || body
            .refused_app_ids
            .as_ref()
            .is_some_and(|ids| !ids.is_empty())
    {
        Box::pin(catalog_app_access::require_ready(&state.db)).await?;
    }
    crate::services::platform_key_service::validate_model_purpose(&managed_proposed)?;

    let identity_fields = identity_update_fields(&body);
    let identity_changed = !identity_fields.is_empty();
    let mut now = Utc::now();
    if (identity_changed || expected_updated_at.is_some())
        && now.timestamp_millis() <= service.updated_at.timestamp_millis()
    {
        now = service.updated_at + chrono::Duration::milliseconds(1);
    }
    set_doc.insert("updated_at", bson::DateTime::from_chrono(now));
    if identity_changed {
        set_doc.insert(
            crate::models::catalog_identity_reconciliation::FIELD_NAME,
            catalog_identity_service::pending_reconciliation_marker(now, &identity_fields),
        );
    }
    if let Some(docs_metadata) = http_docs_refresh {
        let refresh_openapi_url = should_refresh_openapi_url(&service, &body);
        let refresh_asyncapi_url = should_refresh_asyncapi_url(&service, &body);
        let next_openapi_spec_url = resolve_spec_url_update(
            explicit_openapi_spec_url,
            service.openapi_spec_url.as_ref(),
            docs_metadata.openapi_spec_url.as_ref(),
            refresh_openapi_url,
        );
        let next_asyncapi_spec_url = resolve_spec_url_update(
            explicit_asyncapi_spec_url,
            service.asyncapi_spec_url.as_ref(),
            docs_metadata.asyncapi_spec_url.as_ref(),
            refresh_asyncapi_url,
        );
        if refresh_openapi_url {
            set_doc.insert(
                "openapi_spec_url",
                next_openapi_spec_url
                    .clone()
                    .map_or(bson::Bson::Null, bson::Bson::String),
            );
        }
        if refresh_asyncapi_url {
            set_doc.insert(
                "asyncapi_spec_url",
                next_asyncapi_spec_url
                    .clone()
                    .map_or(bson::Bson::Null, bson::Bson::String),
            );
        }
        if refresh_openapi_url || refresh_asyncapi_url {
            set_doc.insert("streaming_supported", docs_metadata.streaming_supported);
        }
    }

    // Always unset the legacy api_spec_url alias to prevent duplicate-field
    // deserialization errors on documents created before the field was renamed.
    let mut catalog_filter = doc! { "_id": &service_id };
    if let Some(expected) = expected_updated_at {
        catalog_filter.insert("updated_at", bson::DateTime::from_chrono(expected));
    }

    if body.platform_key.is_some() {
        // Fence a stale ordinary update against a concurrent route-only cutover.
        let purpose = service
            .platform_key
            .as_ref()
            .map(|c| c.purpose)
            .unwrap_or_default();
        catalog_filter.insert(
            "platform_key.purpose",
            if purpose == crate::models::downstream_service::PlatformKeyPurpose::Ordinary {
                bson::Bson::Document(
                    doc! {"$in":[bson::Bson::Null,bson::Bson::String("ordinary".into())]},
                )
            } else {
                bson::to_bson(&purpose)
                    .map_err(|_| AppError::Internal("Invalid credential purpose".into()))?
            },
        );
    }
    if let Some(filter) = header_source_filter {
        catalog_filter.extend(filter);
    }
    if identity_changed {
        // Serialize identity transitions and keep an unresolved reconciliation
        // from being overwritten by a concurrent edit or retry.
        catalog_filter.insert(
            "updated_at",
            bson::DateTime::from_chrono(service.updated_at),
        );
        catalog_filter.insert(
            crate::models::catalog_identity_reconciliation::FIELD_NAME,
            doc! { "$exists": false },
        );
    }
    if (service.offering_kind == crate::models::downstream_service::OfferingKind::Tool
        || proposed.offering_kind == crate::models::downstream_service::OfferingKind::Tool)
        && (body
            .credential
            .as_ref()
            .is_some_and(|v| !v.trim().is_empty())
            || !service.credential_encrypted.is_empty())
    {
        set_doc.insert("tools_credential_frozen", true);
    }
    let mutation_authority = crate::services::catalog_mutation_service::Authority {
        catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
        catalog_base_url: state.config.base_url.clone(),
        actor: audit_service::AuditActor::from_auth_user(&auth_user),
        first_party_human: super::login_client_context::require_first_party_human(&auth_user)
            .is_ok(),
        privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
        admin_required: ingress_admin
            || body.app_access.is_some()
            || body.refused_app_ids.is_some()
            || body.approve_caller_token_destination.is_some()
            || body.identity_include_principal.is_some()
            || (!tools_manager
                && (service.offering_kind
                    == crate::models::downstream_service::OfferingKind::Tool
                    || proposed.offering_kind
                        == crate::models::downstream_service::OfferingKind::Tool)),
    };
    let audit_actor = mutation_authority.actor.clone();
    let mut update_intents = Vec::new();
    if set_doc.contains_key("credential_encrypted") {
        update_intents.push(audit_service::required::intent_preserving_actor(
            &audit_actor,
            "service_credential_updated",
            Some(serde_json::json!({ "service_id": &service_id })),
        )?);
    }
    if body.inference.is_some() {
        update_intents.push(audit_service::required::intent_preserving_actor(
            &audit_actor,
            "service_inference_changed",
            Some(serde_json::json!({
                "service_id": &service_id,
                "configured": body.inference.as_ref().and_then(Option::as_ref).is_some(),
            })),
        )?);
    }
    if lane_price_changed {
        update_intents.push(audit_service::required::intent_preserving_actor(
            &audit_actor,
            "service_lane_prices_changed",
            Some(serde_json::json!({ "service_id": &service_id })),
        )?);
    }
    if body.platform_key.is_some() {
        update_intents.push(audit_service::required::intent_preserving_actor(
            &audit_actor,
            "service_platform_key_changed",
            Some(serde_json::json!({ "service_id": &service_id })),
        )?);
    }
    if platform_price_changed {
        let has_price = next_billing_for_audit
            .as_ref()
            .and_then(|billing| billing.platform_pricing.as_ref())
            .is_some();
        let metric_code = next_billing_for_audit.as_ref().and_then(|billing| {
            billing
                .platform_pricing
                .as_ref()
                .map(|pricing| pricing.lago_metric_code.as_str())
                .or(billing.platform_pricing_cleanup_metric_code.as_deref())
        });
        update_intents.push(audit_service::required::intent_preserving_actor(
            &audit_actor,
            if has_price {
                "service_platform_price_set"
            } else {
                "service_platform_price_cleared"
            },
            Some(serde_json::json!({
                "service_id": &service_id,
                "metric_code": metric_code,
            })),
        )?);
    }
    // Field NAMES only, never values — a service row carries credential-shaped
    // config and the audit store is not the place for it. `updated_at` is
    // stamped on every update and carries no signal about what was touched.
    let mut changed_fields: Vec<String> = set_doc
        .keys()
        .filter(|field| field.as_str() != "updated_at")
        .cloned()
        .collect();
    changed_fields.sort_unstable();
    let mut updated_data =
        audit_service::required::identifier_list("changed_fields", &changed_fields);
    updated_data.insert("service_id".into(), serde_json::json!(&service_id));
    update_intents.push(audit_service::required::intent_preserving_actor(
        &audit_actor,
        "service_updated",
        Some(serde_json::Value::Object(updated_data)),
    )?);
    if default_headers_changed {
        let mut headers_data = audit_service::required::identifier_list(
            "header_names",
            &default_headers_payload_names,
        );
        headers_data.insert("service_id".into(), serde_json::json!(&service_id));
        update_intents.push(audit_service::required::intent_preserving_actor(
            &audit_actor,
            "service_default_headers_updated",
            Some(serde_json::Value::Object(headers_data)),
        )?);
    }

    let committed_service = if skill_update.is_present() {
        let request_id = body
            .skills_request_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let result = Box::pin(crate::services::catalog_skill_service::commit_with_intents(
            &state.db,
            &service_id,
            &crate::services::catalog_skill_service::SkillActor::Human {
                id: auth_user.user_id.to_string(),
            },
            &skill_update,
            body.skills_revision.unwrap_or(0),
            &request_id,
            &set_doc,
            &catalog_filter,
            None,
            Some(&skill_fingerprint_input),
            Some((&audit_actor, state.audit_chain_hmac_key.as_ref().as_ref())),
            Some((&service, &mutation_authority)),
            Some(crate::services::catalog_skill_service::SkillAudit {
                actor: &audit_actor,
                extra_intents: &update_intents,
            }),
        ))
        .await?;
        if result.replayed {
            return Box::pin(complete_replayed_skill_update(
                &state,
                &auth_user,
                &result.service,
                &body,
            ))
            .await;
        }
        if !result.mutated {
            let mut routing = compute_viewer_routing(
                &state.db,
                &auth_user.user_id.to_string(),
                &[result.service.id.as_str()],
            )
            .await?;
            let viewer = routing.remove(&result.service.id);
            let can_inspect = super::services_helpers::is_admin(&state, &auth_user).await?;
            return Ok(Json(
                service_to_response_with_eligibility(
                    &state.config,
                    &state.db,
                    can_inspect.then_some(state.encryption_keys.as_ref()),
                    result.service,
                    viewer.as_ref(),
                )
                .await?,
            ));
        }
        result.service
    } else {
        Box::pin(
            crate::services::catalog_mutation_service::commit_update_with_intents(
                &state.db,
                &service,
                &mutation_authority,
                &set_doc,
                &catalog_filter,
                state.audit_chain_hmac_key.as_ref().as_ref(),
                &update_intents,
            ),
        )
        .await?
    };

    crate::services::catalog_endpoint_service::propagate_spec_change(
        &state.db,
        &service,
        &committed_service,
    );
    if body.base_url.is_some()
        || body.openapi_spec_url.is_some()
        || service.base_url != committed_service.base_url
        || service.openapi_spec_url != committed_service.openapi_spec_url
    {
        crate::services::catalog_endpoint_service::spawn_reconcile(
            state.db.clone(),
            Some(service_id.clone()),
        );
    }

    if lane_price_changed {
        Box::pin(state.billing.sync_service_price(&committed_service)).await?;
    }
    if platform_price_changed {
        Box::pin(state.billing.sync_service_price(&committed_service)).await?;
    }

    if identity_changed {
        Box::pin(catalog_identity_service::propagate_catalog_update(
            &state.db,
            &audit_service::AuditActor::from_auth_user(&auth_user),
            &service_id,
            catalog_identity_service::CatalogIdentityState::from_service(&service),
            catalog_identity_service::CatalogIdentityState::from_service(&committed_service),
        ))
        .await?;
    }

    // If base_url changed and service has an OIDC client, update default redirect URI
    if service.service_type == "http"
        && let (Some(new_base_url), Some(oauth_client_id)) =
            (&body.base_url, &service.oauth_client_id)
    {
        let new_callback = format!("{}/callback", new_base_url.trim_end_matches('/'));
        oauth_client_service::update_redirect_uris(&state.db, oauth_client_id, &[new_callback])
            .await?;
    }

    tracing::info!(service_id = %service_id, updated_by = %auth_user.user_id, "Service updated");

    // Re-fetch the updated service to return fresh data
    let updated = fetch_service(&state, &service_id).await?;

    // Auto-run endpoint discovery when the service now carries a spec URL
    // but has no endpoint rows yet (zero-row guard lives inside the sync),
    // so setting openapi_spec_url is enough to surface MCP tools and
    // workflow operations without a manual discover-endpoints call
    // (#1290 follow-up).
    if should_refresh_openapi_url(&service, &body)
        && catalog_spec_sync::should_auto_sync_service_endpoints(&updated)
    {
        catalog_spec_sync::spawn_spec_endpoint_sync(state.db.clone(), service_id.clone());
    }

    emit_event(
        state.telemetry.as_deref(),
        &auth_user.user_id.to_string(),
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::AdminServiceUpdated {
            slug: updated.slug.clone(),
        },
    )
    .await;

    // Issue #416: include the actor's own routing for response shape
    // parity with GET / list (the actor may already have a personal
    // binding for this catalog row).
    let actor_id = auth_user.user_id.to_string();
    let mut viewer_routing =
        compute_viewer_routing(&state.db, &actor_id, &[updated.id.as_str()]).await?;
    let routing = viewer_routing.remove(&updated.id);
    let can_inspect = super::services_helpers::is_admin(&state, &auth_user).await?;
    Ok(Json(
        service_to_response_with_eligibility(
            &state.config,
            &state.db,
            can_inspect.then_some(state.encryption_keys.as_ref()),
            updated,
            routing.as_ref(),
        )
        .await?,
    ))
}

async fn complete_replayed_skill_update(
    state: &AppState,
    auth: &AuthUser,
    current: &DownstreamService,
    body: &UpdateServiceRequest,
) -> AppResult<Json<ServiceResponse>> {
    if body.base_url.is_some() || body.openapi_spec_url.is_some() {
        crate::services::catalog_endpoint_service::spawn_reconcile(
            state.db.clone(),
            Some(current.id.clone()),
        );
    }
    if body.billing.is_some() {
        Box::pin(state.billing.sync_service_price(current)).await?;
    }
    if current.service_type == "http"
        && body.base_url.is_some()
        && let Some(client_id) = &current.oauth_client_id
    {
        let callback = format!("{}/callback", current.base_url.trim_end_matches('/'));
        oauth_client_service::update_redirect_uris(&state.db, client_id, &[callback]).await?;
    }
    if catalog_spec_sync::should_auto_sync_service_endpoints(current) {
        catalog_spec_sync::spawn_spec_endpoint_sync(state.db.clone(), current.id.clone());
    }
    let row = state
        .db
        .collection::<bson::Document>(DOWNSTREAM_SERVICES)
        .find_one(doc! {"_id": &current.id})
        .await?
        .ok_or_else(|| AppError::NotFound("Service not found".into()))?;
    if row.contains_key(crate::models::catalog_identity_reconciliation::FIELD_NAME) {
        return Err(AppError::Conflict(
            "The update committed but identity reconciliation is unresolved; run identity resync"
                .into(),
        ));
    }
    let latest = fetch_service(state, &current.id).await?;
    let mut routing =
        compute_viewer_routing(&state.db, &auth.user_id.to_string(), &[latest.id.as_str()]).await?;
    let viewer = routing.remove(&latest.id);
    let can_inspect = super::services_helpers::is_admin(state, auth).await?;
    Ok(Json(
        service_to_response_with_eligibility(
            &state.config,
            &state.db,
            can_inspect.then_some(state.encryption_keys.as_ref()),
            latest,
            viewer.as_ref(),
        )
        .await?,
    ))
}

/// POST /api/v1/services/{service_id}/resync-identity
///
/// Force every user-service instance back to the catalog's current identity
/// settings, including customized ones. Rows that already match are left
/// untouched. Allowed to the people who may change this row's identity fields
/// through `PUT /services/{service_id}`, from a first-party human session.
#[utoipa::path(
    post,
    path = "/api/v1/services/{service_id}/resync-identity",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    responses(
        (status = 200, description = "Identity settings resynchronized", body = ResyncIdentityResponse),
        (status = 400, description = "HTTP service required", body = crate::errors::ErrorResponse),
        (status = 403, description = "Admin or service creator access required", body = crate::errors::ErrorResponse),
        (status = 404, description = "Service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Services"
)]
pub async fn resync_service_identity(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Json<ResyncIdentityResponse>> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    let service = fetch_service(&state, &service_id).await?;
    let admin = require_identity_resync_authority(&state, &auth_user, &service).await?;
    super::services_helpers::require_http_service(&service)?;
    let outcome = catalog_identity_service::force_resync(
        &state.db,
        &crate::services::catalog_mutation_service::Authority {
            catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
            catalog_base_url: state.config.base_url.clone(),
            actor: audit_service::AuditActor::from_auth_user(&auth_user),
            first_party_human: super::login_client_context::require_first_party_human(&auth_user)
                .is_ok(),
            privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
            admin_required: admin,
        },
        &service,
        state.audit_chain_hmac_key.as_ref().as_ref(),
    )
    .await?;

    Ok(Json(ResyncIdentityResponse {
        catalog_service_id: service_id,
        matched_count: outcome.matched_count,
        changed_count: outcome.changed_count,
        affected_count: outcome.changed_count,
    }))
}

/// Resync rewrites every identity field on every connection, so it is allowed
/// exactly when `PUT /services/{id}` would accept a body changing all of them.
/// Returns whether the caller acts as Admin (otherwise as the plain creator).
async fn require_identity_resync_authority(
    state: &AppState,
    auth_user: &AuthUser,
    service: &DownstreamService,
) -> AppResult<bool> {
    use super::catalog_authority::CatalogAuthority;
    match super::catalog_authority::require_service_update_authority(
        state,
        auth_user,
        service,
        &identity_resync_probe(),
    )
    .await?
    {
        Some(CatalogAuthority::Admin) => Ok(true),
        None => Ok(false),
        // The manager field classifiers refuse identity fields.
        Some(CatalogAuthority::CatalogManager | CatalogAuthority::ToolsManager) => Err(
            AppError::Forbidden("Only an Admin or the service creator can resync identity".into()),
        ),
    }
}

/// Whether the caller may resync this service's connection identity. Policy
/// denials read as `false`; database errors stay errors.
async fn can_resync_identity(
    state: &AppState,
    auth_user: &AuthUser,
    service: &DownstreamService,
) -> AppResult<bool> {
    if service.service_type != "http"
        || super::login_client_context::require_first_party_human(auth_user).is_err()
    {
        return Ok(false);
    }
    match require_identity_resync_authority(state, auth_user, service).await {
        Ok(_) => Ok(true),
        Err(error) if super::services_helpers::is_capability_denial(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// A `PUT /services/{id}` body that sets every identity field. Only presence
/// matters to the authority checks it is passed to.
fn identity_resync_probe() -> UpdateServiceRequest {
    serde_json::from_value(serde_json::json!({
        "identity_propagation_mode": "none",
        "identity_include_user_id": false,
        "identity_include_email": false,
        "identity_include_name": false,
        "identity_jwt_audience": "",
        "identity_token_issuer": null,
        "forward_access_token": false,
        "inject_delegation_token": false,
        "delegation_token_scope": "",
    }))
    .expect("the identity probe is a valid service update")
}

/// GET /api/v1/services/{service_id}/oidc-credentials
///
/// Retrieve OIDC client credentials. Admin only.
#[utoipa::path(
    get,
    path = "/api/v1/services/{service_id}/oidc-credentials",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    responses(
        (status = 200, description = "OIDC client credentials", body = OidcCredentialsResponse),
        (status = 400, description = "Service is not an OIDC service", body = crate::errors::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::errors::ErrorResponse),
        (status = 404, description = "Service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Services"
)]
pub async fn get_oidc_credentials(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Json<OidcCredentialsResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    require_admin_or_creator(&state, &auth_user, &service).await?;

    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool
        || service.auth_method != "oidc"
    {
        return Err(AppError::BadRequest(
            "Service is not an OIDC service".to_string(),
        ));
    }

    crate::services::platform_key_service::require_ordinary_use(&service)?;

    let oauth_client_id = service
        .oauth_client_id
        .clone()
        .ok_or_else(|| AppError::Internal("OIDC service missing oauth_client_id".to_string()))?;

    let client_secret =
        crate::services::catalog_credential_record_service::text(&state.encryption_keys, &service)
            .await?;

    // Fetch the OAuth client for redirect URIs and scopes
    let oauth_client = oauth_client_service::get_client(&state.db, &oauth_client_id).await?;

    // CR-7: redirect_uris is now Vec<String> on the model, no deserialization needed
    let redirect_uris = oauth_client.redirect_uris;

    let issuer = state.config.token_issuer(
        "oauth_client",
        &oauth_client.id,
        oauth_client.token_issuer.as_deref(),
    );
    // The endpoints belong to the address that announces this issuer.
    let base = state
        .config
        .issuer_url()
        .filter(|address| *address == issuer)
        .unwrap_or(&state.config.base_url)
        .trim_end_matches('/');

    tracing::info!(
        service_id = %service_id,
        accessed_by = %auth_user.user_id,
        "OIDC credentials accessed"
    );

    // CR-1/SEC-4: Audit log for credential access
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "oidc_credentials_accessed",
        Some(serde_json::json!({ "service_id": &service_id })),
    );

    Ok(Json(OidcCredentialsResponse {
        client_id: oauth_client_id,
        client_secret,
        redirect_uris,
        allowed_scopes: oauth_client.allowed_scopes,
        delegation_scopes: oauth_client.delegation_scopes,
        broker_capability_enabled: oauth_client.broker_capability_enabled,
        issuer: issuer.to_owned(),
        authorization_endpoint: crate::mw::browser_cookies::authorize_url(&state.config),
        token_endpoint: format!("{base}/oauth/token"),
        userinfo_endpoint: format!("{base}/oauth/userinfo"),
        jwks_uri: format!("{base}/.well-known/jwks.json"),
    }))
}

/// PUT /api/v1/services/{service_id}/redirect-uris
///
/// Update redirect URIs for an OIDC service. Admin only.
#[utoipa::path(
    put,
    path = "/api/v1/services/{service_id}/redirect-uris",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    request_body = UpdateRedirectUrisRequest,
    responses(
        (status = 200, description = "Updated redirect URIs", body = RedirectUrisResponse),
        (status = 400, description = "Validation error", body = crate::errors::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::errors::ErrorResponse),
        (status = 404, description = "Service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Services"
)]
pub async fn update_redirect_uris(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
    Json(body): Json<UpdateRedirectUrisRequest>,
) -> AppResult<Json<RedirectUrisResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    require_admin_or_creator(&state, &auth_user, &service).await?;

    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool
        || service.auth_method != "oidc"
    {
        return Err(AppError::BadRequest(
            "Service is not an OIDC service".to_string(),
        ));
    }

    if body.redirect_uris.is_empty() {
        return Err(AppError::ValidationError(
            "At least one redirect URI is required".to_string(),
        ));
    }

    // CR-13/SEC-8: Limit count and length of redirect URIs
    if body.redirect_uris.len() > 10 {
        return Err(AppError::ValidationError(
            "Maximum 10 redirect URIs allowed".to_string(),
        ));
    }

    // Validate each URI (SEC-1: restrict to http/https schemes)
    for uri in &body.redirect_uris {
        if uri.len() > 2048 {
            return Err(AppError::ValidationError(
                "Redirect URI exceeds max length of 2048 characters".to_string(),
            ));
        }
        let parsed = url::Url::parse(uri)
            .map_err(|_| AppError::ValidationError(format!("Invalid redirect URI: {uri}")))?;
        let scheme = parsed.scheme();
        if scheme != "https" && scheme != "http" {
            return Err(AppError::ValidationError(format!(
                "Redirect URI must use https or http scheme: {uri}"
            )));
        }
    }

    let now = bson::DateTime::from_chrono(Utc::now());
    crate::services::catalog_mutation_service::commit_oidc_update(
        &state.db,
        &service,
        &crate::services::catalog_mutation_service::Authority {
            catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
            catalog_base_url: state.config.base_url.clone(),
            actor: audit_service::AuditActor::from_auth_user(&auth_user),
            first_party_human: super::login_client_context::require_first_party_human(&auth_user)
                .is_ok(),
            privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
            admin_required: super::services_helpers::is_admin(&state, &auth_user).await?,
        },
        &doc! {"redirect_uris": &body.redirect_uris, "updated_at":now},
        &doc! {"updated_at":now},
        "redirect_uris_updated",
        state.audit_chain_hmac_key.as_ref().as_ref(),
    )
    .await?;

    tracing::info!(
        service_id = %service_id,
        updated_by = %auth_user.user_id,
        "Redirect URIs updated"
    );

    Ok(Json(RedirectUrisResponse {
        redirect_uris: body.redirect_uris,
    }))
}

/// POST /api/v1/services/{service_id}/regenerate-secret
///
/// Regenerate the OIDC client secret. Admin only.
#[utoipa::path(
    post,
    path = "/api/v1/services/{service_id}/regenerate-secret",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    responses(
        (status = 200, description = "Regenerated OIDC client secret", body = RegenerateSecretResponse),
        (status = 400, description = "Service is not an OIDC service", body = crate::errors::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::errors::ErrorResponse),
        (status = 404, description = "Service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Services"
)]
pub async fn regenerate_oidc_secret(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Json<RegenerateSecretResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    require_admin_or_creator(&state, &auth_user, &service).await?;

    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool
        || service.auth_method != "oidc"
    {
        return Err(AppError::BadRequest(
            "Service is not an OIDC service".to_string(),
        ));
    }

    // Generate a new secret
    let new_secret = zeroize::Zeroizing::new(generate_random_token());
    let new_hash = hash_token(&new_secret);

    let encrypted = crate::services::catalog_credential_record_service::encrypt(
        &state.encryption_keys,
        &service.id,
        crate::services::catalog_credential_record_service::owner(&service)?,
        new_secret.as_bytes(),
    )
    .await?;
    let now = bson::DateTime::from_chrono(Utc::now());
    crate::services::catalog_mutation_service::commit_oidc_update(
        &state.db, &service,
        &crate::services::catalog_mutation_service::Authority {
            catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
            catalog_base_url: state.config.base_url.clone(),
            actor: audit_service::AuditActor::from_auth_user(&auth_user),
            first_party_human: super::login_client_context::require_first_party_human(&auth_user).is_ok(),
            privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
            admin_required: super::services_helpers::is_admin(&state, &auth_user).await?,
        },
        &doc! {"client_secret_hash":&new_hash,"updated_at":now},
        &doc! {"credential_encrypted":bson::Binary {subtype:bson::spec::BinarySubtype::Generic,bytes:encrypted},"secret_context_versions":crate::services::catalog_credential_record_service::version_update(&state.encryption_keys,true)?,"updated_at":now},
        "oidc_secret_regenerated", state.audit_chain_hmac_key.as_ref().as_ref(),
    ).await?;

    tracing::info!(
        service_id = %service_id,
        regenerated_by = %auth_user.user_id,
        "OIDC client secret regenerated"
    );

    Ok(Json(RegenerateSecretResponse {
        client_secret: new_secret,
        message: "Previous secret is now invalidated. Store this secret securely.".to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        CreateServiceRequest, UpdateServiceRequest, create_service, derive_http_service_category,
        derive_ssh_service_category, derive_visibility, identity_update_fields,
        normalize_service_type, resolve_spec_url_update, resync_service_identity, update_service,
        validate_master_credential_shape,
    };
    use crate::errors::{AppError, AppResult};
    use crate::handlers::credential_record_fixtures::{
        LEGACY_EMPTY_CATALOG, LEGACY_PRIVATE_MASTER, set_catalog_credential,
    };
    use crate::models::audit_log::COLLECTION_NAME as AUDIT_LOGS;
    use crate::models::billing_rate_cache::BillingRateCache;
    use crate::models::catalog_identity_reconciliation::{
        CatalogIdentityReconciliation, CatalogIdentityReconciliationStatus,
        FIELD_NAME as RECONCILIATION_FIELD,
    };
    use crate::models::downstream_service::test_helpers::dummy_service;
    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
    };
    use crate::models::service_billing::{
        BillingMetric, PricingSyncStatus, ServiceBilling, ServicePlatformPricing,
    };
    use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
    use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
    use crate::services::billing::lago_client::{
        Entitlement, LagoAck, LagoApi, LagoError, LagoEvent, LagoUsage, OwnerProvisionInput,
    };
    use crate::services::billing::reconcile::BillingReconciler;
    use crate::services::role_service;
    use crate::test_utils::{
        connect_test_database, test_app_config, test_app_state, test_app_state_with_config,
        test_auth_user, test_user, test_user_service,
    };
    use async_trait::async_trait;
    use axum::Json;
    use axum::extract::{Path, State};
    use futures::TryStreamExt;
    use mongodb::bson::{self, doc};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use uuid::Uuid;

    async fn enable_catalog_app_access(db: &mongodb::Database, admin: &str) {
        use crate::services::{feature_flag_service as flags, security_readiness_service};
        security_readiness_service::ready_test_replica(db).await;
        flags::set_platform_override(
            db,
            flags::APP_TOKEN_MANAGEMENT_FLAG_KEY,
            &flags::FlagTarget::Global,
            true,
            admin,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn catalog_app_access_admin_can_configure_and_remove_only_on_private_rows_without_platform_keys()
     {
        let db =
            crate::test_utils::connect_transaction_test_database("catalog_app_access_admin").await;
        let admin = seed_user(&db, true).await;
        enable_catalog_app_access(&db, &admin).await;
        let state = test_app_state(db.clone());
        crate::test_utils::insert_catalog_app(&db, &admin, "blocked", None).await;
        let mut row = crate::test_utils::test_auto_connected_catalog_service();
        row.service_category = "internal".into();
        row.auth_method = "bearer".into();
        row.visibility = "private".into();
        row.created_by = admin.clone();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&row)
            .await
            .unwrap();
        let update = |payload| {
            update_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Path(row.id.clone()),
                Json(serde_json::from_value(payload).unwrap()),
            )
        };
        use serde_json::json;
        let result = update(json!({"app_access":"people_choose","refused_app_ids":["blocked"]}))
            .await
            .unwrap();
        let value = serde_json::to_value(result.0).unwrap();
        assert_eq!(value["app_access"], "people_choose");
        assert_eq!(value["refused_app_ids"], json!(["blocked"]));
        for patch in [
            json!({"visibility":"public"}),
            json!({"refused_app_ids":["unknown"]}),
            json!({"platform_key":{}}),
        ] {
            assert!(matches!(
                update(patch).await,
                Err(AppError::ValidationError(_))
            ));
        }
        let _ = update(json!({"app_access":"closed"})).await.unwrap();
        let _ = update(json!({"app_access":null,"refused_app_ids":[]}))
            .await
            .unwrap();
        let stored = db
            .collection::<bson::Document>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id":&row.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!stored.contains_key("app_access"));
        assert!(!stored.contains_key("refused_app_ids"));
        let _ = update(json!({"refused_app_ids":["blocked"]}))
            .await
            .unwrap();
        for key in [json!({"platform_key":{}}), json!({"credential":"fixture"})] {
            assert!(
                matches!(update(key).await, Err(AppError::ValidationError(message)) if message.contains("platform_key"))
            );
        }
        let _ = update(json!({"refused_app_ids":[]})).await.unwrap();
        let _ = update(json!({"platform_key":{}})).await.unwrap();
        assert!(matches!(
            update(json!({"refused_app_ids":["blocked"]})).await,
            Err(AppError::ValidationError(message)) if message.contains("platform_key")
        ));
        assert!(matches!(
            update(json!({"app_access":"people_choose"})).await,
            Err(AppError::ValidationError(_))
        ));
    }

    #[tokio::test]
    async fn catalog_app_access_rejects_combined_platform_configuration_at_creation() {
        let db =
            crate::test_utils::connect_transaction_test_database("catalog_app_access_create").await;
        let admin = seed_user(&db, true).await;
        enable_catalog_app_access(&db, &admin).await;
        crate::test_utils::insert_catalog_app(&db, &admin, "blocked", None).await;
        let state = test_app_state(db);
        let create = |payload| {
            create_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Json(serde_json::from_value(payload).unwrap()),
            )
        };
        let (url, server) = spawn_empty_docs_server().await;
        let mut request = serde_json::json!({"name":"Private service", "base_url":url,
            "visibility":"private","auth_type":"none","app_access":"closed","platform_key":{}});
        assert!(matches!(
            create(request.clone()).await,
            Err(AppError::ValidationError(_))
        ));
        let mut refused = request.clone();
        refused.as_object_mut().unwrap().remove("app_access");
        refused["refused_app_ids"] = serde_json::json!(["blocked"]);
        assert!(
            matches!(create(refused.clone()).await, Err(AppError::ValidationError(message)) if message.contains("platform_key"))
        );
        refused.as_object_mut().unwrap().remove("platform_key");
        refused["auth_type"] = "bearer".into();
        refused["service_category"] = "internal".into();
        refused["credential"] = "fixture".into();
        assert!(
            matches!(create(refused).await, Err(AppError::ValidationError(message)) if message.contains("platform_key"))
        );
        request.as_object_mut().unwrap().remove("platform_key");
        let row = create(request).await.unwrap();
        server.abort();
        assert_eq!(serde_json::to_value(row.0).unwrap()["app_access"], "closed");
    }

    #[tokio::test]
    async fn catalog_app_access_requires_global_management_and_every_serving_replica() {
        use crate::services::{
            catalog_app_access::READINESS, feature_flag_service as flags,
            security_readiness_service as fleet,
        };
        use serde_json::json;
        let db = crate::test_utils::connect_transaction_test_database("catalog_app_rollout").await;
        let admin = seed_user(&db, true).await;
        crate::test_utils::insert_catalog_app(&db, &admin, "blocked", None).await;
        let state = test_app_state(db.clone());
        let (url, server) = spawn_empty_docs_server().await;
        let create = |payload| {
            create_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Json(serde_json::from_value(payload).unwrap()),
            )
        };
        let request = json!({"name":"Private service","base_url":url,"visibility":"private","auth_type":"none","app_access":"closed"});
        assert!(
            matches!(create(request.clone()).await, Err(AppError::ValidationError(message)) if message.contains(flags::APP_TOKEN_MANAGEMENT_FLAG_KEY))
        );
        enable_catalog_app_access(&db, &admin).await;
        let row = create(request).await.unwrap().0;
        server.abort();
        let update = |payload| {
            update_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Path(row.id.clone()),
                Json(serde_json::from_value(payload).unwrap()),
            )
        };
        let _ = update(json!({"refused_app_ids":["blocked"]}))
            .await
            .unwrap();
        let other = fleet::overlapping_test_replica(&db).await;
        fleet::remove_test_replica_capability(&db, &other, READINESS).await;
        for patch in [
            json!({"app_access":"people_choose"}),
            json!({"refused_app_ids":["blocked"]}),
        ] {
            assert!(
                matches!(update(patch).await, Err(AppError::ValidationError(message)) if message.contains(READINESS))
            );
        }
        flags::set_platform_override(
            &db,
            flags::APP_TOKEN_MANAGEMENT_FLAG_KEY,
            &flags::FlagTarget::Global,
            false,
            &admin,
        )
        .await
        .unwrap();
        let _ = update(json!({"app_access":null})).await.unwrap();
        let _ = update(json!({"refused_app_ids":[]})).await.unwrap();
        assert!(
            matches!(update(json!({"refused_app_ids":["blocked"]})).await, Err(AppError::ValidationError(message)) if message.contains(flags::APP_TOKEN_MANAGEMENT_FLAG_KEY))
        );
    }

    #[tokio::test]
    async fn catalog_app_access_only_on_private_http_outside_the_llm_gateway() {
        use super::super::providers::{create_provider, link_service};
        use crate::services::llm_gateway_service::resolve_llm_service_by_slug;
        use serde_json::json;
        let db = crate::test_utils::connect_transaction_test_database("catalog_app_routes").await;
        let admin = seed_user(&db, true).await;
        enable_catalog_app_access(&db, &admin).await;
        crate::test_utils::insert_catalog_app(&db, &admin, "blocked", None).await;
        let state = test_app_state(db.clone());
        let Json(provider) = create_provider(
            State(state.clone()),
            test_auth_user(&admin),
            Json(oauth_provider_request("fixture")),
        )
        .await
        .unwrap();
        let (url, server) = spawn_empty_docs_server().await;
        let create = |payload| {
            create_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Json(serde_json::from_value(payload).unwrap()),
            )
        };
        let ssh = json!({"name":"SSH","service_type":"ssh","visibility":"private","ssh_config":{
            "host":"host.example.test","port":22,"certificate_auth_enabled":false,"certificate_ttl_minutes":30,"allowed_principals":[]
        }});
        let mut gateway = json!({"name":"Provider","base_url":url,"visibility":"private","auth_type":"bearer","slug":"llm-fixture","provider_config_id":provider.id});
        for plain in [ssh, gateway.clone()] {
            let mut configured = plain.clone();
            configured["app_access"] = "closed".into();
            assert!(
                matches!(create(configured).await, Err(AppError::ValidationError(message)) if message.contains("app_access"))
            );
            let row = create(plain).await.unwrap_or_else(|e| panic!("{e}")).0;
            if row.provider_config_id.is_some() {
                let (resolved, _) = resolve_llm_service_by_slug(&db, "fixture").await.unwrap();
                assert_eq!(resolved.id, row.id);
            }
            let update = |payload| {
                update_service(
                    State(state.clone()),
                    test_auth_user(&admin),
                    Default::default(),
                    Path(row.id.clone()),
                    Json(serde_json::from_value(payload).unwrap()),
                )
            };
            assert!(
                matches!(update(json!({"refused_app_ids":["blocked"]})).await, Err(AppError::ValidationError(message)) if message.contains("refused_app_ids"))
            );
            db.collection::<bson::Document>(DOWNSTREAM_SERVICES)
                .update_one(doc! {"_id":&row.id}, doc! {"$set":{"app_access":"closed"}})
                .await
                .unwrap();
            assert!(
                matches!(update(json!({"description":"updated"})).await, Err(AppError::ValidationError(message)) if message.contains("app_access"))
            );
            let _ = update(json!({"app_access":null})).await.unwrap();
        }
        gateway["app_access"] = "closed".into();
        gateway["slug"] = "linked".into();
        let _ = create(gateway.clone()).await.unwrap();
        gateway["slug"] = "llm-unlinked".into();
        gateway["provider_config_id"] = json!(null);
        let Json(unlinked) = create(gateway).await.unwrap();
        server.abort();
        let link = link_service(
            State(state.clone()),
            test_auth_user(&admin),
            Path((provider.id, unlinked.id.clone())),
        )
        .await;
        assert!(
            matches!(link, Err(AppError::ValidationError(message)) if message.contains("app_access"))
        );
        let stored = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id":unlinked.id})
            .await
            .unwrap()
            .unwrap();
        assert!(stored.provider_config_id.is_none());
    }

    #[tokio::test]
    async fn proxy_destination_authorized_catalog_update_and_revocation_are_chained() {
        let db = crate::test_utils::connect_transaction_test_database(
            "proxy_destination_catalog_update",
        )
        .await;
        let admin = seed_user(&db, true).await;
        let creator = seed_user(&db, false).await;
        let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
        catalog.created_by = creator.clone();
        catalog.base_url = "http://catalog.internal/api".into();
        catalog.provider_config_id = None;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let update = |actor: &str, allow: bool| {
            update_service(
                State(state.clone()),
                test_auth_user(actor),
                Default::default(),
                Path(catalog.id.clone()),
                Json(
                    serde_json::from_value(
                        serde_json::json!({"approve_private_destination":allow}),
                    )
                    .unwrap(),
                ),
            )
        };
        assert!(matches!(
            update(&creator, true).await,
            Err(crate::errors::AppError::Forbidden(_))
        ));
        for allow in [true, false] {
            let _ = update(&admin, allow).await.unwrap();
            let row = db
                .collection::<bson::Document>(DOWNSTREAM_SERVICES)
                .find_one(doc! {"_id":&catalog.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                row.get_str("approved_private_base_url").ok(),
                allow.then_some(catalog.base_url.as_str())
            );
            let event = db.collection::<bson::Document>(AUDIT_LOGS)
                .find_one(doc!{"event_type":"catalog_private_destination_changed","event_data.approved":allow}).await.unwrap().unwrap();
            assert!(event.get_str("entry_hash").is_ok());
        }
    }

    #[tokio::test]
    async fn workspace_admin_writes_reject_unsafe_destination_recipients() {
        let db = connect_test_database("workspace_admin_targets")
            .await
            .unwrap();
        crate::services::destination_routing::tests::seed_legacy(&db).await;
        let owner = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let service = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"slug":"api-google-workspace"})
            .await
            .unwrap()
            .unwrap();
        for origin in [
            "http://docs.googleapis.com",
            "https://outside.test",
            "https://evil.googleapis.com",
        ] {
            let body: super::UpdateServiceRequest =
                serde_json::from_value(serde_json::json!({"destination_targets":{"docs":origin}}))
                    .unwrap();
            let error = super::update_service(
                State(state.clone()),
                test_auth_user(&owner),
                Default::default(),
                Path(service.id.clone()),
                Json(body),
            )
            .await
            .unwrap_err();
            assert!(matches!(error, AppError::ValidationError(_)), "{error:?}");
        }
        assert!(
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .find_one(doc! {"_id":service.id})
                .await
                .unwrap()
                .unwrap()
                .destination_targets
                .is_empty()
        );
    }

    #[derive(Default)]
    struct PriceRemovalLago {
        removals: AtomicUsize,
    }

    #[async_trait]
    impl LagoApi for PriceRemovalLago {
        async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String> {
            Ok(owner.external_customer_id.clone())
        }

        async fn ensure_subscription(
            &self,
            customer_id: &str,
            plan_code: &str,
        ) -> AppResult<String> {
            Ok(format!("{customer_id}:{plan_code}"))
        }

        async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError> {
            Ok(LagoAck {
                transaction_id: event.transaction_id.clone(),
            })
        }

        async fn record_events_batch(
            &self,
            events: &[LagoEvent],
        ) -> Result<Vec<LagoAck>, LagoError> {
            Ok(events
                .iter()
                .map(|event| LagoAck {
                    transaction_id: event.transaction_id.clone(),
                })
                .collect())
        }

        async fn current_usage(
            &self,
            customer_id: &str,
            subscription_id: &str,
        ) -> AppResult<LagoUsage> {
            crate::services::billing::lago_client::require_subscription_id(subscription_id)?;
            Ok(LagoUsage {
                customer_id: customer_id.to_string(),
                subscription_id: subscription_id.to_string(),
                raw: serde_json::json!({}),
            })
        }

        async fn wallet_balance(&self, _customer_id: &str) -> AppResult<i64> {
            Ok(0)
        }

        async fn entitlements(&self, _subscription_id: &str) -> AppResult<Vec<Entitlement>> {
            Ok(Vec::new())
        }

        async fn remove_standard_charge(
            &self,
            plan_code: &str,
            metric_code: &str,
        ) -> AppResult<()> {
            assert_eq!(plan_code, "standard");
            assert_eq!(metric_code, "platform_svc_cleanup-only");
            self.removals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    async fn seed_user(db: &mongodb::Database, is_admin: bool) -> String {
        role_service::seed_system_roles(db)
            .await
            .expect("seed platform roles");

        let id = Uuid::new_v4().to_string();
        let mut user = test_user(&id, UserType::Person);
        if is_admin {
            let role_ids = role_service::get_platform_role_ids(db)
                .await
                .expect("platform role ids");
            user.role_ids.push(role_ids.admin);
        }

        db.collection::<User>(USERS)
            .insert_one(&user)
            .await
            .expect("insert test user");
        id
    }

    async fn spawn_empty_docs_server() -> (String, tokio::task::JoinHandle<()>) {
        let app = axum::Router::new().fallback(|| async { axum::http::StatusCode::NOT_FOUND });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test docs server");
        let addr = listener.local_addr().expect("test docs server addr");
        let handle = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve test docs server");
        });
        (format!("http://{addr}"), handle)
    }

    fn create_http_service_request(
        name: &str,
        slug: &str,
        base_url: String,
    ) -> CreateServiceRequest {
        CreateServiceRequest {
            twin_of_service_id: None,
            asyncapi_spec_url: None,
            custom_user_agent: None,
            offering_kind: None,
            topics: None,
            supplier: None,
            import_source: None,
            openapi_spec_url: None,
            destination_targets: Default::default(),
            recommended_skill_refs: None,
            skills_request_id: None,
            provider_config_id: None,
            name: name.to_string(),
            slug: Some(slug.to_string()),
            description: None,
            service_type: Some("http".to_string()),
            base_url: Some(base_url),
            auth_method: Some("none".to_string()),
            auth_scheme: None,
            auth_key_name: None,
            credential: None,
            platform_key: None,
            service_category: None,
            visibility: None,
            ssh_config: None,
            icon_url: None,
            homepage_url: None,
            repository_url: None,
            issues_url: None,
            capabilities: None,
            inference: None,
            billing: None,
            auth_notes: None,
            known_limitations: None,
            required_permissions: None,
            examples_url: None,
            recommended_skills: None,
            developer_app_ids: None,
            app_access: None,
            refused_app_ids: None,
            introspection_client_ids: None,
            forward_access_token: false,
            token_exchange_config: None,
            default_request_headers: None,
            ws_frame_injections: vec![],
            anonymous_endpoints: vec![],
            proxy_operation_policy: None,
        }
    }

    #[tokio::test]
    async fn linked_shared_service_preserves_secrets_and_policy_and_enforces_admin_access() {
        let Some(db) = connect_test_database("admin_shared_service").await else {
            return;
        };
        let admin_id = seed_user(&db, true).await;
        let person_id = seed_user(&db, false).await;
        let state = test_app_state(db.clone());
        crate::services::provider_service::seed_default_providers(&db, &state.encryption_keys)
            .await
            .unwrap();
        let provider = db
            .collection::<crate::models::provider_config::ProviderConfig>(
                crate::models::provider_config::COLLECTION_NAME,
            )
            .find_one(doc! { "slug": "telnyx" })
            .await
            .unwrap()
            .unwrap();
        crate::services::provider_service::seed_default_services(&db, &state.encryption_keys)
            .await
            .unwrap();
        let seeded = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "slug": "api-telnyx" })
            .await
            .unwrap()
            .unwrap();
        // Legacy create encrypted an absent credential. Status uses the crypto
        // API without rewriting the record or its legacy access configuration.
        for visibility in ["public", "private"] {
            let mut legacy = dummy_service();
            legacy.id = uuid::Uuid::new_v4().to_string();
            legacy.slug = format!("legacy-empty-{visibility}");
            legacy.visibility = visibility.into();
            legacy.service_category = "internal".into();
            legacy.provider_config_id = None;
            legacy.platform_key = None;
            legacy.credential_encrypted = hex::decode(LEGACY_EMPTY_CATALOG).unwrap();
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&legacy)
                .await
                .unwrap();
            let Json(response) = super::get_service(
                State(state.clone()),
                test_auth_user(&admin_id),
                Path(legacy.id.clone()),
            )
            .await
            .unwrap();
            assert_eq!(response.credential_configured, Some(false));
            assert!(response.platform_key.is_none());
            let unchanged = super::fetch_service(&state, &legacy.id).await.unwrap();
            assert_eq!(unchanged.credential_encrypted, legacy.credential_encrypted);
        }
        let mut no_auth = dummy_service();
        no_auth.id = uuid::Uuid::new_v4().to_string();
        no_auth.auth_method = "none".into();
        no_auth.provider_config_id = None;
        no_auth.credential_encrypted.clear();
        no_auth.platform_key = None;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&no_auth)
            .await
            .unwrap();
        let request = serde_json::from_value(
            serde_json::json!({ "credential": "rejected-fixture", "platform_key": {} }),
        )
        .unwrap();
        assert!(matches!(
            update_service(
                State(state.clone()),
                test_auth_user(&admin_id),
                Default::default(),
                Path(no_auth.id),
                Json(request)
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
        let request = serde_json::from_value(serde_json::json!({ "name": "No auth", "base_url": "https://example.com", "auth_type": "none", "credential": "rejected-fixture", "platform_key": {} })).unwrap();
        assert!(matches!(
            create_service(
                State(state.clone()),
                test_auth_user(&admin_id),
                Default::default(),
                Json(request)
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
        let mut legacy_private = dummy_service();
        legacy_private.id = uuid::Uuid::new_v4().to_string();
        legacy_private.slug = "legacy-private-master".into();
        legacy_private.service_category = "internal".into();
        legacy_private.visibility = "private".into();
        legacy_private.provider_config_id = None;
        legacy_private.platform_key = None;
        legacy_private.auth_method = "bearer".into();
        legacy_private.requires_user_credential = false;
        legacy_private.credential_encrypted = hex::decode(LEGACY_PRIVATE_MASTER).unwrap();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&legacy_private)
            .await
            .unwrap();
        for payload in [
            serde_json::json!({ "name": "Private label" }),
            serde_json::json!({ "credential": "private-rotated-fixture" }),
        ] {
            let request = serde_json::from_value(payload).unwrap();
            let Json(updated) = update_service(
                State(state.clone()),
                test_auth_user(&admin_id),
                Default::default(),
                Path(legacy_private.id.clone()),
                Json(request),
            )
            .await
            .unwrap();
            assert!(updated.platform_key.is_none());
            assert_eq!(updated.visibility, "private");
            assert_eq!(updated.credential_configured, Some(true));
        }
        assert!(seeded.platform_key.is_none());
        let Json(unconfigured) = super::get_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Path(seeded.id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(unconfigured.credential_configured, Some(false));
        assert_eq!(
            seeded.provider_config_id.as_deref(),
            Some(provider.id.as_str())
        );
        assert!(seeded.requires_user_credential);
        assert_eq!(seeded.service_category, "connection");
        let staged_secret = "  staged-fixture  ";
        let staged: UpdateServiceRequest =
            serde_json::from_value(serde_json::json!({ "credential": staged_secret })).unwrap();
        let Json(staged) = update_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Default::default(),
            Path(seeded.id.clone()),
            Json(staged),
        )
        .await
        .unwrap();
        assert_eq!(staged.credential_configured, Some(true));
        assert_eq!(staged.provider_config_id, seeded.provider_config_id);
        assert!(staged.requires_user_credential);
        assert_eq!(staged.service_category, "connection");
        assert!(!staged.platform_key.as_ref().unwrap().enabled);
        assert!(
            staged
                .platform_key
                .as_ref()
                .unwrap()
                .allowed_owner_ids
                .is_empty()
        );
        let stored_staged = super::fetch_service(&state, &seeded.id).await.unwrap();
        assert_eq!(stored_staged.provider_config_id, seeded.provider_config_id);
        assert!(stored_staged.requires_user_credential);
        assert_eq!(stored_staged.service_category, "connection");
        assert_eq!(stored_staged.auth_method, seeded.auth_method);
        assert_eq!(
            stored_staged.platform_key,
            Some(crate::models::downstream_service::PlatformKeyConfig {
                purpose: Default::default(),
                enabled: false,
                audience: crate::models::downstream_service::PlatformKeyAudience::Restricted,
                allowed_owner_ids: vec![],
            })
        );
        let decrypted = zeroize::Zeroizing::new(
            crate::services::catalog_credential_record_service::bytes(
                &state.encryption_keys,
                &stored_staged,
            )
            .await
            .unwrap(),
        );
        assert!(decrypted.as_slice() == staged_secret.as_bytes());
        assert_ne!(
            stored_staged.credential_encrypted.as_slice(),
            staged_secret.as_bytes()
        );
        assert_eq!(
            db.collection::<bson::Document>(
                crate::models::service_provider_requirement::COLLECTION_NAME
            )
            .count_documents(doc! { "service_id": &seeded.id })
            .await
            .unwrap(),
            0
        );
        let delegated = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "provider_config_id": { "$ne": null }, "auth_method": "none" })
            .await
            .unwrap()
            .unwrap();
        let request =
            serde_json::from_value(serde_json::json!({ "credential": "delegated-fixture" }))
                .unwrap();
        let Json(staged_delegated) = update_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Default::default(),
            Path(delegated.id),
            Json(request),
        )
        .await
        .unwrap();
        assert_eq!(staged_delegated.credential_configured, Some(true));
        assert!(!staged_delegated.platform_key.unwrap().enabled);
        let (base_url, server) = spawn_empty_docs_server().await;
        let request: CreateServiceRequest = serde_json::from_value(serde_json::json!({
            "name": "Shared Telnyx", "base_url": base_url, "auth_type": "bearer", "service_category": "connection",
            "provider_config_id": provider.id, "credential": "first-fixture", "platform_key": {},
            "proxy_operation_policy": { "rules": [{ "method": "GET", "path_template": "/models" }] }
        })).unwrap();
        let Json(response) = create_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Default::default(),
            Json(request),
        )
        .await
        .unwrap();
        server.abort();
        assert!(response.requires_user_credential);
        assert_eq!(
            response.provider_config_id.as_deref(),
            Some(provider.id.as_str())
        );
        assert!(!response.platform_key.as_ref().unwrap().enabled);
        assert_eq!(response.credential_configured, Some(true));
        let json = serde_json::to_value(&response).unwrap();
        assert!(json.get("credential").is_none() && json.get("credential_encrypted").is_none());
        let load = || async {
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .find_one(doc! { "_id": &response.id })
                .await
                .unwrap()
                .unwrap()
        };
        let before_noop = load().await;
        let original = before_noop.credential_encrypted.clone();
        let request: UpdateServiceRequest =
            serde_json::from_value(serde_json::json!({ "credential": "  " })).unwrap();
        let Json(unchanged) = update_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Default::default(),
            Path(response.id.clone()),
            Json(request),
        )
        .await
        .unwrap();
        assert_eq!(load().await.credential_encrypted, original);
        assert_eq!(load().await.updated_at, before_noop.updated_at);
        assert_eq!(unchanged.credential_configured, Some(true));
        assert_eq!(
            unchanged.proxy_operation_policy,
            before_noop.proxy_operation_policy
        );
        assert!(matches!(
            update_service(
                State(state.clone()),
                test_auth_user(&admin_id),
                Default::default(),
                Path(response.id.clone()),
                Json(serde_json::from_value(serde_json::json!({})).unwrap())
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
        let request: UpdateServiceRequest = serde_json::from_value(serde_json::json!({ "credential": "second-fixture", "platform_key": { "enabled": true, "audience": "restricted", "allowed_owner_ids": [person_id] } })).unwrap();
        let _ = update_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Default::default(),
            Path(response.id.clone()),
            Json(request),
        )
        .await
        .unwrap();
        let stored = load().await;
        assert_ne!(stored.credential_encrypted, original);
        let Json(non_admin_view) = super::get_service(
            State(state.clone()),
            test_auth_user(&person_id),
            Path(response.id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(non_admin_view.credential_configured, None);
        assert!(!non_admin_view.tools_credential_frozen);
        assert!(
            crate::services::platform_key_service::available(&db, &stored, &person_id)
                .await
                .unwrap()
        );
        assert!(stored.proxy_operation_policy.is_some());
        let path = crate::services::proxy_authorization::CanonicalPath::from_mcp_literal("/models")
            .unwrap();
        assert!(
            crate::services::proxy_authorization::authorize_proxy_operation(&stored, "GET", &path)
                .is_ok()
        );
        assert!(
            crate::services::proxy_authorization::authorize_proxy_operation(&stored, "POST", &path)
                .is_err()
        );
        let request: UpdateServiceRequest = serde_json::from_value(serde_json::json!({ "platform_key": { "enabled": true, "audience": "restricted", "allowed_owner_ids": [] }, "proxy_operation_policy": null })).unwrap();
        let _ = update_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Default::default(),
            Path(response.id.clone()),
            Json(request),
        )
        .await
        .unwrap();
        assert!(
            !crate::services::platform_key_service::available(&db, &load().await, &person_id)
                .await
                .unwrap()
        );
        assert!(load().await.proxy_operation_policy.is_none());
        let denied = super::super::providers::link_service(
            State(state.clone()),
            test_auth_user(&person_id),
            Path((provider.id.clone(), response.id.clone())),
        )
        .await;
        assert!(matches!(denied, Err(AppError::Forbidden(_))));
        let denied = super::super::providers::list_linked_services(
            State(state.clone()),
            test_auth_user(&person_id),
            Path(provider.id.clone()),
        )
        .await;
        assert!(matches!(denied, Err(AppError::Forbidden(_))));
        let request: CreateServiceRequest = serde_json::from_value(serde_json::json!({ "name": "No orphan", "base_url": "https://example.com", "auth_type": "oidc", "provider_config_id": provider.id })).unwrap();
        let before = db
            .collection::<bson::Document>(crate::models::oauth_client::COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap();
        assert!(
            create_service(
                State(state),
                test_auth_user(&admin_id),
                Default::default(),
                Json(request)
            )
            .await
            .is_err()
        );
        assert_eq!(
            db.collection::<bson::Document>(crate::models::oauth_client::COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            before
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn create_service_rejects_non_admin_without_writing_service() {
        let Some(db) = connect_test_database("h_services_create_non_admin").await else {
            eprintln!("skipping create_service non-admin test: no local MongoDB available");
            return;
        };
        let user_id = seed_user(&db, false).await;
        let state = test_app_state(db.clone());
        let auth = test_auth_user(&user_id);
        let (base_url, server) = spawn_empty_docs_server().await;

        let err = create_service(
            State(state),
            auth,
            crate::telemetry::TelemetryContext::default(),
            Json(create_http_service_request(
                "Non Admin Service",
                "non-admin-service",
                base_url,
            )),
        )
        .await
        .expect_err("non-admin should be rejected");
        server.abort();

        assert!(matches!(err, AppError::Forbidden(_)));
        let service_count = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .count_documents(doc! {})
            .await
            .expect("count downstream services");
        assert_eq!(service_count, 0);
    }

    #[tokio::test]
    async fn admin_response_exposes_computed_allowance_metrics_without_storing_them() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.billing = Some(serde_json::from_value(serde_json::json!({
            "byok_pricing": {"metric": "input_tokens", "credits_per_unit": "1",
                "sync_status": "synced", "components": [
                    {"metric": "output_tokens", "credits_per_unit": "1", "sync_status": "pending"}
                ]}
        })).unwrap());
        assert!(
            !bson::to_document(&service)
                .unwrap()
                .contains_key("allowance_metrics")
        );
        let response = crate::handlers::services_helpers::service_to_response_with_viewer(
            None,
            service.clone(),
            None,
        )
        .await;
        assert_eq!(
            response.effective_platform_metric,
            BillingMetric::InputTokens
        );
        assert_eq!(
            serde_json::to_value(&response).unwrap()["allowance_metrics"],
            serde_json::json!(["input_tokens", "output_tokens"])
        );
        service
            .billing
            .as_mut()
            .unwrap()
            .byok_pricing
            .as_mut()
            .unwrap()
            .sync_status = crate::models::service_billing::PricingSyncStatus::Pending;
        let response =
            crate::handlers::services_helpers::service_to_response_with_viewer(None, service, None)
                .await;
        assert_eq!(
            response.allowance_metrics,
            vec![
                BillingMetric::InputTokens,
                BillingMetric::OutputTokens,
                BillingMetric::Requests
            ]
        );
    }

    #[tokio::test]
    async fn two_issuers_new_services_use_the_issuer_address() {
        let db = crate::test_utils::connect_transaction_test_database("issuer_create").await;
        let admin = seed_user(&db, true).await;
        let (url, server) = spawn_empty_docs_server().await;
        for (index, issuer) in [None, Some("https://auth.example")].into_iter().enumerate() {
            let mut state = test_app_state(db.clone());
            if let Some(issuer) = issuer {
                state.config.domain_aliases.base_urls = vec![issuer.into()];
                state.config.domain_aliases.issuer_url = Some(issuer.into());
            }
            let expected = issuer.map(str::to_owned);
            let body = serde_json::json!({"name":"Example","client_type":"public",
                "redirect_uris":["https://app.example/callback"],"token_issuer":"ignored"});
            let Json(app) = crate::handlers::admin::create_oauth_client(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Json(serde_json::from_value(body).unwrap()),
            )
            .await
            .unwrap();
            assert!(app.token_issuer.is_none());
            let mut request =
                create_http_service_request("Service", &format!("oidc-{index}"), url.clone());
            request.auth_method = Some("oidc".into());
            let Json(created) = Box::pin(create_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Json(request),
            ))
            .await
            .unwrap();
            let client = crate::services::oauth_client_service::get_client(
                &db,
                created.oauth_client_id.as_deref().unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(client.token_issuer, expected);
            assert_eq!(created.identity_token_issuer, expected);
            assert_eq!(created.available_issuers, app.available_issuers);
            assert_eq!(created.recommended_issuer, app.recommended_issuer);
            let Json(shown) = super::get_oidc_credentials(
                State(state.clone()),
                test_auth_user(&admin),
                Path(created.id.clone()),
            )
            .await
            .unwrap();
            assert_eq!(shown.issuer, issuer.unwrap_or(&state.config.jwt_issuer));
            let base = issuer.unwrap_or(state.config.base_url.trim_end_matches('/'));
            assert_eq!(shown.token_endpoint, format!("{base}/oauth/token"));
        }
        server.abort();
    }

    #[tokio::test]
    async fn create_service_allows_admin() {
        let Some(db) = connect_test_database("h_services_create_admin").await else {
            eprintln!("skipping create_service admin test: no local MongoDB available");
            return;
        };
        let admin_id = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let auth = test_auth_user(&admin_id);
        let (base_url, server) = spawn_empty_docs_server().await;

        let Json(response) = create_service(
            State(state),
            auth,
            crate::telemetry::TelemetryContext::default(),
            Json(create_http_service_request(
                "Admin Service",
                "admin-service",
                base_url,
            )),
        )
        .await
        .expect("admin should create service");
        server.abort();

        assert_eq!(response.name, "Admin Service");
        assert_eq!(response.slug, "admin-service");
        assert_eq!(response.visibility, "public");
        assert_eq!(response.effective_platform_metric, BillingMetric::Requests);
        assert_eq!(response.allowance_metrics, vec![BillingMetric::Requests]);
        let service_count = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .count_documents(doc! { "_id": &response.id })
            .await
            .expect("count created downstream service");
        assert_eq!(service_count, 1);
    }

    fn requests_lane(operations: serde_json::Value) -> serde_json::Value {
        serde_json::json!({"metric": "requests", "credits_per_unit": "1", "operations": operations})
    }

    /// Lanes rejected before any endpoint lookup, with their messages.
    fn invalid_operation_lanes() -> Vec<(serde_json::Value, &'static str)> {
        vec![
            (
                requests_lane(serde_json::json!([
                    {"operation": "search", "credits_per_unit": "1"},
                    {"operation": "search", "credits_per_unit": "2"},
                ])),
                "Operation prices must have unique operation keys",
            ),
            (
                requests_lane(serde_json::json!([
                    {"operation": "Search-Items", "credits_per_unit": "1"},
                    {"operation": "search_items", "credits_per_unit": "2"},
                ])),
                "Operation prices must have unique metric codes",
            ),
            (
                requests_lane(
                    serde_json::json!([{"operation": "search", "credits_per_unit": "0.0000000000001"}]),
                ),
                "billing.platform_pricing.credits_per_unit must be a non-negative decimal with at most 12 fractional digits",
            ),
            (
                serde_json::json!({"metric": "tokens", "credits_per_unit": "1", "operations": [
                    {"operation": "search", "credits_per_unit": "1"}
                ]}),
                "Operation prices require a requests primary metric",
            ),
            (
                requests_lane(
                    serde_json::json!([{"operation": "k".repeat(240), "credits_per_unit": "1"}]),
                ),
                "Operation price key is too long for a Lago metric code",
            ),
        ]
    }

    fn validation_message(result: AppResult<Json<super::ServiceResponse>>) -> String {
        match result {
            Err(AppError::ValidationError(message)) => message,
            Err(_) => panic!("expected a validation error"),
            Ok(_) => panic!("expected the request to be rejected"),
        }
    }

    #[tokio::test]
    async fn operation_prices_are_validated_when_services_are_created() {
        let db = connect_test_database("h_services_operation_create")
            .await
            .expect("MongoDB required");
        let admin_id = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let (base_url, server) = spawn_empty_docs_server().await;
        let create = |slug: &str, lane: serde_json::Value| {
            let state = state.clone();
            let admin_id = admin_id.clone();
            let mut request = create_http_service_request("Priced", slug, base_url.clone());
            request.billing =
                Some(serde_json::from_value(serde_json::json!({ "byok_pricing": lane })).unwrap());
            async move {
                create_service(
                    State(state),
                    test_auth_user(&admin_id),
                    crate::telemetry::TelemetryContext::default(),
                    Json(request),
                )
                .await
            }
        };
        // A new service has no endpoints; only declared channel operations exist.
        let mut rejected = vec![(
            "ops-unknown",
            requests_lane(serde_json::json!([{"operation": "search", "credits_per_unit": "1"}])),
            "Operation prices must reference an active endpoint or a declared channel operation of this service",
        )];
        rejected.extend(
            invalid_operation_lanes()
                .into_iter()
                .map(|(lane, expected)| ("api-twitter", lane, expected)),
        );
        for (slug, lane, expected) in rejected {
            let message = validation_message(create(slug, lane).await);
            assert!(message == expected, "unexpected validation for {slug}");
        }
        assert_eq!(
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );

        let Json(created) = create(
            "api-twitter",
            requests_lane(
                serde_json::json!([{"operation": "channel_dm_send", "credits_per_unit": "0.250"}]),
            ),
        )
        .await
        .expect("declared channel operations are priceable at creation");
        server.abort();
        let operation = &created.billing.unwrap().byok_pricing.unwrap().operations[0];
        assert_eq!(operation.credits_per_unit, "0.25");
        assert_eq!(
            operation.lago_metric_code,
            "platform_svc_api-twitter_byok_op_channel_dm_send"
        );
        assert_eq!(operation.sync_status, PricingSyncStatus::Pending);
        // Shared catalog operations keep their endpoint names as labels.
        assert_eq!(
            created
                .declared_operations
                .iter()
                .map(|declared| (declared.operation.as_str(), declared.label.as_str()))
                .collect::<Vec<_>>(),
            [
                ("get_me", "get_me"),
                ("create_tweet", "create_tweet"),
                ("channel_dm_send", "Channel direct message sent"),
                ("channel_dm_received", "Channel direct message received"),
                ("channel_chat_received", "Channel chat message received"),
                ("channel_post_received", "Channel post received"),
            ]
        );
    }

    #[tokio::test]
    async fn operation_prices_are_validated_against_active_endpoints_on_update() {
        use crate::models::service_endpoint::COLLECTION_NAME as ENDPOINTS;
        let db = connect_test_database("h_services_operation_update")
            .await
            .expect("MongoDB required");
        let admin_id = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let mut service = dummy_service();
        service.slug = "ops-update".into();
        service.created_by = admin_id.clone();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let search =
            crate::test_utils::test_service_endpoint(&service.id, "search", "GET", "/search");
        let mut retired =
            crate::test_utils::test_service_endpoint(&service.id, "retired", "GET", "/retired");
        retired.is_active = false;
        db.collection::<crate::models::service_endpoint::ServiceEndpoint>(ENDPOINTS)
            .insert_many([&search, &retired])
            .await
            .unwrap();
        let update = |billing: serde_json::Value| {
            let state = state.clone();
            let admin_id = admin_id.clone();
            let id = service.id.clone();
            async move {
                update_service(
                    State(state),
                    test_auth_user(&admin_id),
                    crate::telemetry::TelemetryContext::default(),
                    Path(id),
                    Json(
                        serde_json::from_value(serde_json::json!({ "billing": billing })).unwrap(),
                    ),
                )
                .await
            }
        };
        let priced = |operation: &str, base: &str| {
            serde_json::json!({"byok_pricing": {"metric": "requests", "credits_per_unit": base,
                "operations": [{"operation": operation, "credits_per_unit": "2"}]}})
        };
        for operation in ["retired", "channel_dm_send", "unknown"] {
            let message = validation_message(update(priced(operation, "1")).await);
            assert!(
                message
                    == "Operation prices must reference an active endpoint or a declared channel operation of this service",
                "unexpected validation for {operation}"
            );
        }
        for (index, (lane, expected)) in invalid_operation_lanes().into_iter().enumerate() {
            let message =
                validation_message(update(serde_json::json!({ "byok_pricing": lane })).await);
            assert!(
                message == expected,
                "unexpected validation for case {index}"
            );
        }
        let Json(updated) = update(priced("search", "1"))
            .await
            .expect("active endpoint names are priceable");
        assert_eq!(
            updated.billing.unwrap().byok_pricing.unwrap().operations[0].lago_metric_code,
            "platform_svc_ops-update_byok_op_search"
        );

        // Deactivating a priced endpoint never blocks later lane edits; the
        // omitted operations are preserved and only new keys are validated.
        db.collection::<bson::Document>(ENDPOINTS)
            .update_one(
                doc! {"_id": &search.id},
                doc! {"$set": {"is_active": false}},
            )
            .await
            .unwrap();
        let Json(updated) = update(serde_json::json!({
            "byok_pricing": {"metric": "requests", "credits_per_unit": "3"}
        }))
        .await
        .expect("a base price edit keeps the existing operation price");
        let lane = updated.billing.unwrap().byok_pricing.unwrap();
        assert_eq!(lane.credits_per_unit, "3");
        assert_eq!(lane.operations.len(), 1);
        let Json(cleared) = update(serde_json::json!({
            "byok_pricing": {"metric": "requests", "credits_per_unit": "3", "operations": null}
        }))
        .await
        .expect("an explicit null clears operation prices");
        let billing = cleared.billing.unwrap();
        assert!(billing.byok_pricing.unwrap().operations.is_empty());
        assert_eq!(
            billing.component_cleanup_metric_codes,
            ["platform_svc_ops-update_byok_op_search"]
        );
    }

    #[tokio::test]
    async fn credential_charge_restriction_survives_admin_update_without_charging_enabled() {
        let db = connect_test_database("service_credential_charge")
            .await
            .expect("MongoDB required");
        let admin_id = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let mut service = dummy_service();
        service.created_by = admin_id.clone();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let request: UpdateServiceRequest = serde_json::from_value(serde_json::json!({
            "billing": { "platform_charge_nyxid_credentials_only": true }
        }))
        .unwrap();
        let Json(response) = update_service(
            State(state),
            test_auth_user(&admin_id),
            crate::telemetry::TelemetryContext::default(),
            Path(service.id.clone()),
            Json(request),
        )
        .await
        .unwrap();
        let billing = response.billing.unwrap();
        assert!(billing.platform_charge_nyxid_credentials_only);
        assert!(!billing.platform_billable);
        let saved = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": service.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.billing, Some(billing));
    }

    #[tokio::test]
    async fn clearing_only_price_retains_cleanup_marker_until_reconcile_removes_charge() {
        let Some(db) = connect_test_database("h_services_price_cleanup_marker").await else {
            return;
        };
        let admin_id = seed_user(&db, true).await;
        let mut config = test_app_config();
        config.billing_enabled = true;
        config.lago_plan_code = "standard".to_string();
        let state = test_app_state_with_config(db.clone(), config.clone());
        let metric_code = "platform_svc_cleanup-only";
        let mut service = dummy_service();
        service.id = "cleanup-only-service".to_string();
        service.slug = "cleanup-only".to_string();
        service.created_by = admin_id.clone();
        service.billing = Some(ServiceBilling {
            platform_pricing: Some(ServicePlatformPricing {
                credits_per_unit: "0.125".to_string(),
                lago_metric_code: metric_code.to_string(),
                sync_status: PricingSyncStatus::Synced,
                sync_error: None,
            }),
            ..Default::default()
        });
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert priced service");
        db.collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
            .insert_one(BillingRateCache {
                id: BillingRateCache::cache_id(metric_code, None),
                lago_metric_code: metric_code.to_string(),
                model: None,
                credits_per_unit_micros: 125_000,
                credits_per_unit_pico: None,
                synced_at: chrono::Utc::now(),
                retired_at: None,
            })
            .await
            .expect("insert service rate");

        let body: UpdateServiceRequest =
            serde_json::from_value(serde_json::json!({ "billing": {} }))
                .expect("parse price clear");
        let Json(_) = update_service(
            State(state),
            test_auth_user(&admin_id),
            crate::telemetry::TelemetryContext::default(),
            Path(service.id.clone()),
            Json(body),
        )
        .await
        .expect("clear service price while Lago is unavailable");

        let pending = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": &service.id })
            .await
            .expect("find pending cleanup service")
            .expect("pending cleanup service exists");
        assert_eq!(
            pending
                .billing
                .as_ref()
                .and_then(|billing| billing.platform_pricing_cleanup_metric_code.as_deref()),
            Some(metric_code),
            "an otherwise-empty billing block must retain its cleanup marker"
        );

        let lago = std::sync::Arc::new(PriceRemovalLago::default());
        let stats =
            BillingReconciler::new(db.clone(), Some(lago.clone()), std::sync::Arc::new(config))
                .run_once()
                .await
                .expect("reconcile pending price removal");

        let cleaned = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": &service.id })
            .await
            .expect("find cleaned service")
            .expect("cleaned service exists");
        assert_eq!(stats.service_price_syncs, 1);
        assert_eq!(lago.removals.load(Ordering::SeqCst), 1);
        assert!(
            cleaned
                .billing
                .as_ref()
                .is_some_and(|billing| billing.platform_pricing_cleanup_metric_code.is_none())
        );
        let rate = db
            .collection::<BillingRateCache>(crate::models::billing_rate_cache::COLLECTION_NAME)
            .find_one(doc! { "lago_metric_code": metric_code })
            .await
            .expect("find removed rate")
            .expect("removed rate is retained for historical usage");
        assert!(rate.retired_at.is_some());
    }

    #[test]
    fn non_identity_update_does_not_request_propagation() {
        let body: UpdateServiceRequest =
            serde_json::from_str(r#"{"name":"Renamed"}"#).expect("parse update");
        assert!(identity_update_fields(&body).is_empty());

        let body: UpdateServiceRequest =
            serde_json::from_str(r#"{"name":"Renamed","forward_access_token":true}"#)
                .expect("parse identity update");
        assert_eq!(identity_update_fields(&body), ["forward_access_token"]);
    }

    #[test]
    fn identity_resync_probe_sets_every_identity_field() {
        assert_eq!(
            identity_update_fields(&super::identity_resync_probe()),
            [
                "identity_propagation_mode",
                "identity_include_user_id",
                "identity_include_email",
                "identity_include_name",
                "identity_jwt_audience",
                "identity_token_issuer",
                "forward_access_token",
                "inject_delegation_token",
                "delegation_token_scope",
            ]
        );
    }

    fn api_key_auth_user(user_id: &str) -> crate::mw::auth::AuthUser {
        let mut auth = test_auth_user(user_id);
        auth.auth_method = crate::mw::auth::AuthMethod::ApiKey;
        auth.api_key_id = Some(Uuid::new_v4().to_string());
        auth
    }

    async fn insert_resync_catalog(
        db: &mongodb::Database,
        id: &str,
        created_by: &str,
        configure: impl FnOnce(&mut DownstreamService),
    ) {
        let mut catalog = dummy_service();
        catalog.id = id.to_string();
        catalog.slug = id.to_string();
        catalog.created_by = created_by.to_string();
        catalog.identity_propagation_mode = "jwt".to_string();
        catalog.forward_access_token = true;
        catalog.delegation_token_scope = "account:read".to_string();
        configure(&mut catalog);
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .expect("insert catalog service");
    }

    async fn insert_customized_instance(db: &mongodb::Database, id: &str, catalog_id: &str) {
        let mut instance = test_user_service(id, "owner", id, id, Some(catalog_id), None);
        instance.identity_propagation_mode = "both".to_string();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&instance)
            .await
            .expect("insert user service");
    }

    async fn resync_audit(db: &mongodb::Database, actor: &str) -> serde_json::Value {
        let audit = db
            .collection::<crate::models::audit_log::AuditLog>(AUDIT_LOGS)
            .find_one(doc! {"event_type": "catalog_identity_resync_succeeded", "user_id": actor})
            .await
            .expect("find resync audit")
            .expect("resync audit exists");
        audit.event_data.expect("resync audit data")
    }

    async fn resync_flag(
        state: &crate::AppState,
        auth: crate::mw::auth::AuthUser,
        service_id: &str,
    ) -> Option<bool> {
        let Json(response) =
            super::get_service(State(state.clone()), auth, Path(service_id.to_string()))
                .await
                .expect("get service");
        response.can_resync_identity
    }

    /// Resync follows the identity-field rule of `PUT /services/{id}`: Admins
    /// and the row's plain creator; never Catalog Managers, Tools Managers,
    /// other people, or non-human credentials.
    #[tokio::test]
    async fn two_issuers_service_authority_validation_audit_and_resync() {
        let db = crate::test_utils::connect_transaction_test_database("service_issuer").await;
        let new = "https://auth.example";
        let mut state = test_app_state(db.clone());
        state.config.domain_aliases.issuer_url = Some(new.into());
        let admin = seed_user(&db, true).await;
        let creator = seed_user(&db, false).await;
        let manager = seed_operator(&db, true).await;
        let (base, server) = spawn_empty_docs_server().await;
        insert_resync_catalog(&db, "managed", &manager, |s| {
            s.base_url = base.clone();
            s.catalog_manager_created = true;
        })
        .await;
        insert_resync_catalog(&db, "legacy", &creator, |s| s.base_url = base).await;
        let change = |id: &str, actor: &str, issuer: Option<&str>| {
            let body = serde_json::from_value(serde_json::json!({"identity_token_issuer":issuer}))
                .unwrap();
            update_service(
                State(state.clone()),
                test_auth_user(actor),
                Default::default(),
                Path(id.into()),
                Json(body),
            )
        };
        for (id, actor) in [
            ("managed", &manager),
            ("legacy", &manager),
            ("managed", &creator),
        ] {
            assert!(
                change(id, actor, Some(new))
                    .await
                    .unwrap_err()
                    .is_forbidden()
            );
            assert!(change(id, actor, None).await.unwrap_err().is_forbidden());
        }
        assert!(matches!(
            change("legacy", &admin, Some("https://unknown.example")).await,
            Err(AppError::ValidationError(_))
        ));
        for (id, actor) in [("legacy", &creator), ("managed", &admin)] {
            let Json(updated) = change(id, actor, Some(new)).await.unwrap();
            assert_eq!(updated.identity_token_issuer.as_deref(), Some(new));
            let _ = resync_service_identity(
                State(state.clone()),
                test_auth_user(actor),
                Path(id.into()),
            )
            .await
            .unwrap();
            let audit = resync_audit(&db, actor).await;
            assert!(
                audit["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f == "identity_token_issuer")
            );
            let Json(reset) = change(id, actor, None).await.unwrap();
            assert!(reset.identity_token_issuer.is_none());
            let row = db
                .collection::<bson::Document>(DOWNSTREAM_SERVICES)
                .find_one(doc! {"_id":id})
                .await
                .unwrap()
                .unwrap();
            assert!(!row.contains_key("identity_token_issuer"));
        }
        server.abort();
    }

    #[tokio::test]
    async fn resync_identity_authority_matches_service_update_identity_rule() {
        let db = connect_test_database("h_services_resync_authority")
            .await
            .expect("MongoDB required");
        let state = test_app_state(db.clone());
        let admin = seed_user(&db, true).await;
        let creator = seed_user(&db, false).await;
        let stranger = seed_user(&db, false).await;
        let manager = seed_operator(&db, true).await;

        // Shared catalog row someone else created: only the Admin may resync.
        insert_resync_catalog(&db, "shared", "seed", |_| {}).await;
        insert_customized_instance(&db, "shared-instance", "shared").await;
        // Legacy row created by a plain user: creator rule applies.
        insert_resync_catalog(&db, "legacy", &creator, |_| {}).await;
        insert_customized_instance(&db, "legacy-instance", "legacy").await;
        // Row a Catalog Manager created: identity stays Admin-only.
        insert_resync_catalog(&db, "managed", &manager, |row| {
            row.catalog_manager_created = true;
        })
        .await;
        // Owned private row: Admin only, even for its creator.
        insert_resync_catalog(&db, "owned", &creator, |row| {
            row.owner_user_id = Some(creator.clone());
            row.visibility = "private".to_string();
        })
        .await;
        insert_resync_catalog(&db, "ssh", &creator, |row| {
            row.service_type = "ssh".to_string();
        })
        .await;

        let refused = [
            ("manager", test_auth_user(&manager), "shared"),
            ("manager", test_auth_user(&manager), "managed"),
            ("stranger", test_auth_user(&stranger), "shared"),
            ("stranger", test_auth_user(&stranger), "legacy"),
            ("creator", test_auth_user(&creator), "shared"),
            ("creator", test_auth_user(&creator), "owned"),
            ("creator key", api_key_auth_user(&creator), "legacy"),
            ("admin key", api_key_auth_user(&admin), "shared"),
        ];
        for (role, auth, service_id) in refused {
            let error =
                resync_service_identity(State(state.clone()), auth, Path(service_id.into()))
                    .await
                    .expect_err("resync should be refused");
            assert!(error.is_forbidden(), "{role} on {service_id}: {error:?}");
        }
        let unchanged = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! {"_id": "shared-instance"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.identity_propagation_mode, "both");

        let Json(by_admin) = resync_service_identity(
            State(state.clone()),
            test_auth_user(&admin),
            Path("shared".into()),
        )
        .await
        .expect("admin resync");
        assert_eq!((by_admin.matched_count, by_admin.changed_count), (1, 1));
        assert_eq!(resync_audit(&db, &admin).await["authority"], "admin");

        let Json(by_creator) = resync_service_identity(
            State(state.clone()),
            test_auth_user(&creator),
            Path("legacy".into()),
        )
        .await
        .expect("legacy creator resync");
        assert_eq!((by_creator.matched_count, by_creator.changed_count), (1, 1));
        let audit = resync_audit(&db, &creator).await;
        assert_eq!(audit["authority"], "creator");
        assert_eq!(audit["catalog_service_id"], "legacy");
        assert_eq!(audit["changed_count"], 1);
        let synced = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! {"_id": "legacy-instance"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(synced.identity_propagation_mode, "jwt");

        let error = resync_service_identity(
            State(state.clone()),
            test_auth_user(&admin),
            Path("ssh".into()),
        )
        .await
        .expect_err("SSH services have no identity forwarding");
        assert!(matches!(error, AppError::BadRequest(_)), "{error:?}");

        let flags = [
            ("admin", test_auth_user(&admin), "shared", true),
            ("admin", test_auth_user(&admin), "managed", true),
            ("admin", test_auth_user(&admin), "owned", true),
            ("admin", test_auth_user(&admin), "ssh", false),
            ("creator", test_auth_user(&creator), "legacy", true),
            ("creator", test_auth_user(&creator), "shared", false),
            ("creator", test_auth_user(&creator), "owned", false),
            ("creator", test_auth_user(&creator), "ssh", false),
            ("manager", test_auth_user(&manager), "shared", false),
            ("manager", test_auth_user(&manager), "managed", false),
            ("stranger", test_auth_user(&stranger), "legacy", false),
            ("admin key", api_key_auth_user(&admin), "shared", false),
            ("creator key", api_key_auth_user(&creator), "legacy", false),
        ];
        for (role, auth, service_id, expected) in flags {
            assert_eq!(
                resync_flag(&state, auth, service_id).await,
                Some(expected),
                "{role} on {service_id}"
            );
        }
    }

    /// The owning Tools Manager may edit their Tool, but not its identity
    /// fields, so only an Admin may resync it.
    #[tokio::test]
    async fn resync_identity_tools_manager_cannot_resync_own_tool() {
        let db = connect_test_database("h_services_resync_tool")
            .await
            .expect("MongoDB required");
        let state = test_app_state(db.clone());
        let admin = seed_user(&db, true).await;
        let manager = seed_operator(&db, false).await;
        let role = db
            .collection::<crate::models::role::Role>(crate::models::role::COLLECTION_NAME)
            .find_one(doc! {"slug": crate::models::role::TOOLS_MANAGER_ROLE_SLUG})
            .await
            .unwrap()
            .expect("tools manager role is seeded");
        role_service::assign_role_to_user(&db, &manager, &role.id)
            .await
            .expect("assign tools manager");
        // A shape the owning Tools Manager is eligible to edit.
        insert_resync_catalog(&db, "tool", &manager, |row| {
            row.offering_kind = crate::models::downstream_service::OfferingKind::Tool;
            row.tools_manager_created = true;
            row.service_category = "internal".to_string();
            row.identity_propagation_mode = "none".to_string();
            row.forward_access_token = false;
        })
        .await;
        let tool = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id": "tool"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            super::super::catalog_authority::require_tool_writer(
                &state,
                &test_auth_user(&manager),
                Some(&tool),
            )
            .await
            .expect("owning Tools Manager may write the Tool"),
            super::super::catalog_authority::CatalogAuthority::ToolsManager
        );

        let error = resync_service_identity(
            State(state.clone()),
            test_auth_user(&manager),
            Path("tool".into()),
        )
        .await
        .expect_err("Tools Managers cannot change identity");
        assert!(error.is_forbidden(), "{error:?}");
        assert_eq!(
            resync_flag(&state, test_auth_user(&manager), "tool").await,
            Some(false)
        );
        assert_eq!(
            resync_flag(&state, test_auth_user(&admin), "tool").await,
            Some(true)
        );
        let Json(response) =
            resync_service_identity(State(state), test_auth_user(&admin), Path("tool".into()))
                .await
                .expect("admin resyncs a Tool");
        assert_eq!((response.matched_count, response.changed_count), (0, 0));
    }

    #[tokio::test]
    async fn resync_identity_rewrites_only_rows_that_differ() {
        let db = connect_test_database("h_services_resync_drift")
            .await
            .expect("MongoDB required");
        let state = test_app_state(db.clone());
        let admin = seed_user(&db, true).await;
        insert_resync_catalog(&db, "drift", &admin, |_| {}).await;
        let catalog = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id": "drift"})
            .await
            .unwrap()
            .unwrap();
        let effective =
            crate::services::catalog_identity_service::effective_identity_config(&catalog);
        let earlier = chrono::Utc::now() - chrono::Duration::days(3);
        let mut synced = test_user_service("synced", "owner-a", "a", "a", Some("drift"), None);
        synced.identity_propagation_mode = effective.identity_propagation_mode.clone();
        synced.identity_include_user_id = effective.identity_include_user_id;
        synced.identity_include_email = effective.identity_include_email;
        synced.identity_include_name = effective.identity_include_name;
        synced.identity_jwt_audience = effective.identity_jwt_audience.clone();
        synced.forward_access_token = effective.forward_access_token;
        synced.inject_delegation_token = effective.inject_delegation_token;
        synced.delegation_token_scope = effective.delegation_token_scope.clone();
        synced.updated_at = earlier;
        let mut customized = synced.clone();
        customized.id = "customized".to_string();
        customized.user_id = "owner-b".to_string();
        customized.slug = "b".to_string();
        customized.forward_access_token = false;
        db.collection::<UserService>(USER_SERVICES)
            .insert_many([&synced, &customized])
            .await
            .unwrap();

        let resync = || async {
            resync_service_identity(
                State(state.clone()),
                test_auth_user(&admin),
                Path("drift".into()),
            )
            .await
            .expect("admin resync")
            .0
        };
        let first = resync().await;
        assert_eq!((first.matched_count, first.changed_count), (2, 1));
        assert_eq!(first.affected_count, first.changed_count);
        let row = |id: &'static str| {
            let db = db.clone();
            async move {
                db.collection::<UserService>(USER_SERVICES)
                    .find_one(doc! {"_id": id})
                    .await
                    .unwrap()
                    .unwrap()
            }
        };
        assert_eq!(
            row("synced").await.updated_at.timestamp_millis(),
            earlier.timestamp_millis()
        );
        let rewritten = row("customized").await;
        assert!(rewritten.forward_access_token);
        assert!(rewritten.updated_at > earlier);

        let second = resync().await;
        assert_eq!((second.matched_count, second.changed_count), (2, 0));
        assert_eq!(second.affected_count, 0);
        assert_eq!(
            row("customized").await.updated_at.timestamp_millis(),
            rewritten.updated_at.timestamp_millis()
        );
    }

    #[tokio::test]
    async fn update_service_propagates_inherited_value_and_skips_customized_value() {
        let Some(db) = connect_test_database("h_services_identity_update").await else {
            eprintln!("skipping service identity update test: no local MongoDB available");
            return;
        };
        let admin_id = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let auth = test_auth_user(&admin_id);
        let catalog_id = "catalog-update";
        let (base_url, server) = spawn_empty_docs_server().await;
        let mut catalog = dummy_service();
        catalog.id = catalog_id.to_string();
        catalog.created_by = admin_id.clone();
        catalog.base_url = base_url;
        catalog.delegation_token_scope = "llm:proxy".to_string();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .expect("insert catalog service");

        let inherited = test_user_service(
            "inherited",
            "owner-a",
            "service-a",
            "endpoint-a",
            Some(catalog_id),
            None,
        );
        let mut customized = test_user_service(
            "customized",
            "owner-b",
            "service-b",
            "endpoint-b",
            Some(catalog_id),
            None,
        );
        customized.forward_access_token = true;
        let customized_updated_at = customized.updated_at.timestamp_millis();
        db.collection::<UserService>(USER_SERVICES)
            .insert_many([&inherited, &customized])
            .await
            .expect("insert user services");

        let body: UpdateServiceRequest =
            serde_json::from_str(r#"{"forward_access_token":true}"#).expect("parse update");
        let Json(_) = update_service(
            State(state.clone()),
            auth.clone(),
            crate::telemetry::TelemetryContext::default(),
            Path(catalog_id.to_string()),
            Json(body),
        )
        .await
        .expect("update catalog identity");

        let inherited_after = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "inherited" })
            .await
            .expect("find inherited service")
            .expect("inherited service exists");
        let customized_after = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "customized" })
            .await
            .expect("find customized service")
            .expect("customized service exists");
        assert!(inherited_after.forward_access_token);
        assert!(customized_after.forward_access_token);
        assert_eq!(
            customized_after.updated_at.timestamp_millis(),
            customized_updated_at,
            "a customized field must not be rewritten"
        );

        let inherited_updated_at = inherited_after.updated_at.timestamp_millis();
        let customized_updated_at = customized_after.updated_at.timestamp_millis();
        let body: UpdateServiceRequest =
            serde_json::from_str(r#"{"name":"Renamed catalog"}"#).expect("parse update");
        let Json(_) = update_service(
            State(state),
            auth,
            crate::telemetry::TelemetryContext::default(),
            Path(catalog_id.to_string()),
            Json(body),
        )
        .await
        .expect("update non-identity catalog field");
        server.abort();

        let rows: Vec<UserService> = db
            .collection::<UserService>(USER_SERVICES)
            .find(doc! { "catalog_service_id": catalog_id })
            .await
            .expect("find user services")
            .try_collect()
            .await
            .expect("collect user services");
        assert_eq!(rows.len(), 2);
        for row in rows {
            let expected = if row.id == "inherited" {
                inherited_updated_at
            } else {
                customized_updated_at
            };
            assert_eq!(
                row.updated_at.timestamp_millis(),
                expected,
                "a non-identity catalog update must not write user_services"
            );
        }
    }

    #[tokio::test]
    async fn update_service_keeps_durable_failure_when_propagation_and_audit_fail() {
        let Some(db) = connect_test_database("h_services_identity_durable_failure").await else {
            eprintln!("skipping durable identity failure test: no local MongoDB available");
            return;
        };
        let admin_id = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let catalog_id = "catalog-durable-failure";
        let (base_url, server) = spawn_empty_docs_server().await;
        let mut catalog = dummy_service();
        catalog.id = catalog_id.to_string();
        catalog.created_by = admin_id.clone();
        catalog.base_url = base_url;
        catalog.delegation_token_scope = "llm:proxy".to_string();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .expect("insert catalog service");
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                "user-service",
                "owner",
                "service",
                "endpoint",
                Some(catalog_id),
                None,
            ))
            .await
            .expect("insert user service");

        db.create_collection(AUDIT_LOGS)
            .await
            .expect("create audit collection");
        db.run_command(doc! {
            "collMod": AUDIT_LOGS,
            "validator": { "_id": { "$exists": false } },
            "validationLevel": "strict",
            "validationAction": "error",
        })
        .await
        .expect("install rejecting audit validator");
        db.run_command(doc! {
            "collMod": USER_SERVICES,
            "validator": { "forward_access_token": { "$ne": true } },
            "validationLevel": "strict",
            "validationAction": "error",
        })
        .await
        .expect("install rejecting user-service validator");

        let body: UpdateServiceRequest =
            serde_json::from_str(r#"{"forward_access_token":true}"#).expect("parse update");
        let error = update_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            crate::telemetry::TelemetryContext::default(),
            Path(catalog_id.to_string()),
            Json(body),
        )
        .await
        .expect_err("propagation should fail");
        assert!(matches!(error, AppError::DatabaseError(_)));

        let persisted = db
            .collection::<mongodb::bson::Document>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": catalog_id })
            .await
            .expect("find catalog service")
            .expect("catalog service exists");
        let marker_document = persisted
            .get_document(RECONCILIATION_FIELD)
            .expect("durable reconciliation marker")
            .clone();
        let marker: CatalogIdentityReconciliation = bson::from_document(marker_document.clone())
            .expect("deserialize reconciliation marker");
        assert_eq!(marker.status, CatalogIdentityReconciliationStatus::Failed);
        assert_eq!(marker.fields, ["forward_access_token"]);
        assert_eq!(
            marker.failure_stage.as_deref(),
            Some("user_services_update")
        );
        assert!(marker.failed_at.is_some());
        assert_eq!(marker.matched_count, Some(0));

        let retry_body: UpdateServiceRequest =
            serde_json::from_str(r#"{"forward_access_token":true}"#).expect("parse retry");
        let retry_error = update_service(
            State(state),
            test_auth_user(&admin_id),
            crate::telemetry::TelemetryContext::default(),
            Path(catalog_id.to_string()),
            Json(retry_body),
        )
        .await
        .expect_err("retry must not overwrite unresolved reconciliation");
        server.abort();
        assert!(matches!(retry_error, AppError::Conflict(_)));

        let after_retry = db
            .collection::<mongodb::bson::Document>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": catalog_id })
            .await
            .expect("find catalog service after retry")
            .expect("catalog service exists after retry");
        assert_eq!(
            after_retry
                .get_document(RECONCILIATION_FIELD)
                .expect("reconciliation marker after retry"),
            &marker_document,
            "a retry must preserve the unresolved reconciliation generation"
        );
        let stale_instance = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "user-service" })
            .await
            .expect("find user service after retry")
            .expect("user service exists after retry");
        assert!(!stale_instance.forward_access_token);
        assert_eq!(
            db.collection::<mongodb::bson::Document>(AUDIT_LOGS)
                .count_documents(doc! {})
                .await
                .expect("count audit rows"),
            0,
            "the durable marker must not depend on audit persistence"
        );
    }

    #[tokio::test]
    async fn resync_identity_allows_admin_and_force_aligns_instances() {
        let Some(db) = connect_test_database("h_services_resync_admin").await else {
            eprintln!("skipping resync admin test: no local MongoDB available");
            return;
        };
        let admin_id = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let catalog_id = "catalog-resync";
        let mut catalog = dummy_service();
        catalog.id = catalog_id.to_string();
        catalog.created_by = admin_id.clone();
        catalog.identity_propagation_mode = "jwt".to_string();
        catalog.forward_access_token = true;
        catalog.delegation_token_scope = "account:read".to_string();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&catalog)
            .await
            .expect("insert catalog service");
        let mut customized = test_user_service(
            "customized",
            "owner",
            "service",
            "endpoint",
            Some(catalog_id),
            None,
        );
        customized.identity_propagation_mode = "both".to_string();
        customized.delegation_token_scope = "owner:scope".to_string();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&customized)
            .await
            .expect("insert user service");

        let Json(response) = resync_service_identity(
            State(state),
            test_auth_user(&admin_id),
            Path(catalog_id.to_string()),
        )
        .await
        .expect("admin resync should succeed");
        assert_eq!(response.catalog_service_id, catalog_id);
        assert_eq!(response.affected_count, 1);

        let after = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "customized" })
            .await
            .expect("find user service")
            .expect("user service exists");
        assert_eq!(after.identity_propagation_mode, "jwt");
        assert!(after.forward_access_token);
        assert_eq!(after.delegation_token_scope, "account:read");
    }

    // Three wire shapes on the update request need to stay distinguishable
    // so the admin can clear the field without an empty-array workaround:
    //   omitted   -> None                 (leave unchanged)
    //   null      -> Some(None)           (explicit clear)
    //   array     -> Some(Some(vec![...]))(replace)
    // A plain `Option<Option<_>>` collapses omitted and null to None, so
    // we rely on `nullable_field::deserialize` for the outer layer.
    #[test]
    fn update_service_default_request_headers_tri_state_deser() {
        let omitted: UpdateServiceRequest = serde_json::from_str("{}").expect("parse");
        assert!(omitted.default_request_headers.is_none());

        let null_body: UpdateServiceRequest =
            serde_json::from_str(r#"{"default_request_headers": null}"#).expect("parse");
        assert_eq!(null_body.default_request_headers, Some(None));

        let array_body: UpdateServiceRequest = serde_json::from_str(
            r#"{"default_request_headers": [{"name":"x-scope","value":"a","overridable":false,"sensitive":false}]}"#,
        )
        .expect("parse");
        match array_body.default_request_headers {
            Some(Some(list)) => {
                assert_eq!(list.len(), 1);
                assert_eq!(list[0].name, "x-scope");
                assert_eq!(list[0].value.as_str(), "a");
            }
            other => panic!("expected Some(Some(_)), got {other:?}"),
        }

        let empty_body: UpdateServiceRequest =
            serde_json::from_str(r#"{"default_request_headers": []}"#).expect("parse");
        match empty_body.default_request_headers {
            Some(Some(list)) => assert!(list.is_empty()),
            other => panic!("expected Some(Some([])), got {other:?}"),
        }
    }

    #[test]
    fn resolve_spec_url_update_prefers_explicit_url() {
        let current = "https://current.example/openapi.json".to_string();
        let discovered = "https://discovered.example/openapi.json".to_string();

        assert_eq!(
            resolve_spec_url_update(
                Some(Some("https://admin.example/openapi.json".to_string())),
                Some(&current),
                Some(&discovered),
                true,
            ),
            Some("https://admin.example/openapi.json".to_string())
        );
    }

    #[test]
    fn resolve_spec_url_update_respects_explicit_clear() {
        let current = "https://current.example/openapi.json".to_string();
        let discovered = "https://discovered.example/openapi.json".to_string();

        assert_eq!(
            resolve_spec_url_update(Some(None), Some(&current), Some(&discovered), true),
            None
        );
    }

    #[test]
    fn resolve_spec_url_update_uses_discovered_url_for_refreshes() {
        let current = "https://current.example/openapi.json".to_string();
        let discovered = "https://discovered.example/openapi.json".to_string();

        assert_eq!(
            resolve_spec_url_update(None, Some(&current), Some(&discovered), true),
            Some("https://discovered.example/openapi.json".to_string())
        );
    }

    // ─── validate_token_exchange_config ──────────────────────────────

    use super::validate_token_exchange_config;
    use crate::models::downstream_service::{CredentialFieldSpec, TokenExchangeConfig};

    fn lark_config() -> TokenExchangeConfig {
        TokenExchangeConfig {
            endpoint: "{base_url}/open-apis/auth/v3/tenant_access_token/internal".to_string(),
            request_encoding: "json".to_string(),
            request_template: serde_json::json!({
                "app_id": "$app_id",
                "app_secret": "$app_secret",
            }),
            token_response_path: "tenant_access_token".to_string(),
            ttl_response_path: Some("expire".to_string()),
            default_ttl_secs: 7200,
            injection: "bearer".to_string(),
            error_code_path: Some("code".to_string()),
            error_message_path: Some("msg".to_string()),
            credential_fields: vec![
                CredentialFieldSpec {
                    name: "app_id".to_string(),
                    label: "App ID".to_string(),
                    placeholder: None,
                    secret: false,
                },
                CredentialFieldSpec {
                    name: "app_secret".to_string(),
                    label: "App Secret".to_string(),
                    placeholder: None,
                    secret: true,
                },
            ],
        }
    }

    #[test]
    fn validate_token_exchange_config_accepts_lark() {
        validate_token_exchange_config(&lark_config()).expect("lark config must be valid");
    }

    #[test]
    fn validate_token_exchange_config_rejects_empty_endpoint() {
        let mut config = lark_config();
        config.endpoint = "".to_string();
        assert!(validate_token_exchange_config(&config).is_err());
    }

    #[test]
    fn validate_token_exchange_config_rejects_unknown_encoding() {
        let mut config = lark_config();
        config.request_encoding = "xml".to_string();
        assert!(validate_token_exchange_config(&config).is_err());
    }

    #[test]
    fn validate_token_exchange_config_rejects_non_object_template() {
        let mut config = lark_config();
        config.request_template = serde_json::json!("not an object");
        assert!(validate_token_exchange_config(&config).is_err());
    }

    #[test]
    fn validate_token_exchange_config_rejects_unknown_injection() {
        let mut config = lark_config();
        config.injection = "weird".to_string();
        assert!(validate_token_exchange_config(&config).is_err());
    }

    #[test]
    fn validate_token_exchange_config_accepts_custom_header_injection() {
        let mut config = lark_config();
        config.injection = "header:X-Api-Key".to_string();
        validate_token_exchange_config(&config).expect("custom header must be valid");
    }

    #[test]
    fn validate_token_exchange_config_rejects_empty_header_name() {
        let mut config = lark_config();
        config.injection = "header:".to_string();
        assert!(validate_token_exchange_config(&config).is_err());
    }

    #[test]
    fn validate_token_exchange_config_rejects_empty_token_path() {
        let mut config = lark_config();
        config.token_response_path = "".to_string();
        assert!(validate_token_exchange_config(&config).is_err());
    }

    #[test]
    fn validate_token_exchange_config_rejects_too_short_ttl() {
        let mut config = lark_config();
        config.default_ttl_secs = 30;
        assert!(validate_token_exchange_config(&config).is_err());
    }

    #[test]
    fn validate_token_exchange_config_rejects_empty_credential_fields() {
        let mut config = lark_config();
        config.credential_fields = vec![];
        assert!(validate_token_exchange_config(&config).is_err());
    }

    #[test]
    fn validate_token_exchange_config_rejects_duplicate_field_names() {
        let mut config = lark_config();
        config.credential_fields = vec![
            CredentialFieldSpec {
                name: "app_id".to_string(),
                label: "App ID".to_string(),
                placeholder: None,
                secret: false,
            },
            CredentialFieldSpec {
                name: "app_id".to_string(),
                label: "App ID again".to_string(),
                placeholder: None,
                secret: false,
            },
        ];
        assert!(validate_token_exchange_config(&config).is_err());
    }

    #[test]
    fn validate_token_exchange_config_rejects_undeclared_template_placeholder() {
        // Regression: a typo like `$app_scret` should fail admin validation
        // rather than producing a runtime 500 on every proxy call.
        let mut config = lark_config();
        config.request_template = serde_json::json!({
            "app_id": "$app_id",
            "app_secret": "$app_scret", // typo!
        });
        let err = validate_token_exchange_config(&config).unwrap_err();
        assert!(err.to_string().contains("app_scret"));
    }

    #[test]
    fn normalize_service_type_defaults_to_http() {
        assert_eq!(normalize_service_type(None).unwrap(), "http");
        assert_eq!(normalize_service_type(Some("http")).unwrap(), "http");
        assert_eq!(normalize_service_type(Some("ssh")).unwrap(), "ssh");
    }

    #[test]
    fn normalize_service_type_rejects_invalid() {
        assert!(normalize_service_type(Some("grpc")).is_err());
    }

    #[test]
    fn derive_http_service_category_oidc_is_always_provider() {
        assert_eq!(
            derive_http_service_category("oidc", None).unwrap(),
            "provider"
        );
        assert_eq!(
            derive_http_service_category("oidc", Some("connection")).unwrap(),
            "provider"
        );
    }

    #[test]
    fn derive_http_service_category_none_is_internal() {
        assert_eq!(
            derive_http_service_category("none", None).unwrap(),
            "internal"
        );
    }

    #[test]
    fn derive_http_service_category_rejects_provider_for_non_oidc() {
        assert!(derive_http_service_category("bearer", Some("provider")).is_err());
    }

    #[test]
    fn master_credential_shape_allows_internal_credentialed_row() {
        assert!(validate_master_credential_shape("bearer", true, "internal", None).is_ok());
    }

    #[test]
    fn master_credential_shape_rejects_user_credential_category() {
        let error = validate_master_credential_shape("bearer", true, "connection", None)
            .expect_err("connection rows must not store master credentials");
        assert!(matches!(
            error,
            AppError::ValidationError(message)
                if message.contains("user-credential (connection) service")
        ));
    }

    #[test]
    fn master_credential_shape_rejects_provider_linked_row() {
        let error = validate_master_credential_shape("bearer", true, "internal", Some("prov-id"))
            .expect_err("provider-linked rows must not store master credentials");
        assert!(matches!(
            error,
            AppError::ValidationError(message)
                if message.contains("provider_config_id")
        ));
    }

    #[test]
    fn master_credential_shape_rejects_credential_without_auth() {
        let error = validate_master_credential_shape("none", true, "internal", None)
            .expect_err("none-auth rows cannot store an injected credential");
        assert!(matches!(
            error,
            AppError::ValidationError(message)
                if message.contains("requires an auth_method")
        ));
    }

    #[test]
    fn master_credential_shape_ignores_absent_credential() {
        assert!(validate_master_credential_shape("bearer", false, "connection", None).is_ok());
        assert!(validate_master_credential_shape("none", false, "internal", None).is_ok());
    }

    #[test]
    fn derive_ssh_service_category_defaults_to_internal() {
        assert_eq!(derive_ssh_service_category(None).unwrap(), "internal");
    }

    #[test]
    fn derive_ssh_service_category_rejects_provider() {
        assert!(derive_ssh_service_category(Some("provider")).is_err());
    }

    #[test]
    fn derive_visibility_defaults_based_on_service_type() {
        assert_eq!(derive_visibility("http", None).unwrap(), "public");
        assert_eq!(derive_visibility("ssh", None).unwrap(), "private");
    }

    #[test]
    fn derive_visibility_accepts_explicit_values() {
        assert_eq!(
            derive_visibility("http", Some("private")).unwrap(),
            "private"
        );
        assert_eq!(derive_visibility("ssh", Some("public")).unwrap(), "public");
    }

    #[test]
    fn derive_visibility_rejects_invalid() {
        assert!(derive_visibility("http", Some("hidden")).is_err());
    }

    #[test]
    fn validate_token_exchange_config_checks_placeholders_in_nested_template() {
        // The walker must recurse into nested objects and arrays.
        let mut config = lark_config();
        config.request_template = serde_json::json!({
            "top": {
                "nested_array": ["$missing"],
            }
        });
        config.credential_fields = vec![CredentialFieldSpec {
            name: "top".to_string(),
            label: "top".to_string(),
            placeholder: None,
            secret: false,
        }];
        let err = validate_token_exchange_config(&config).unwrap_err();
        assert!(err.to_string().contains("missing"));
    }
    #[tokio::test]
    async fn platform_keys_and_destination_maps_are_rejected_on_admin_create_and_update() {
        use crate::services::{destination_routing, google_workspace::GoogleProduct};
        let db = crate::test_utils::connect_transaction_test_database("platform_destination_admin")
            .await;
        let admin = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let mut body = create_http_service_request(
            "Multi-origin",
            "multi-origin",
            "https://www.googleapis.com".into(),
        );
        body.auth_method = Some("bearer".into());
        body.platform_key = Some(crate::models::downstream_service::PlatformKeyConfig {
            purpose: Default::default(),
            enabled: true,
            ..Default::default()
        });
        body.destination_targets = destination_routing::workspace_targets();
        body.proxy_operation_policy = Some(GoogleProduct::Workspace.operation_policy().unwrap());
        let result = create_service(
            State(state.clone()),
            test_auth_user(&admin),
            Default::default(),
            Json(body),
        )
        .await;
        assert!(
            matches!(result, Err(AppError::ValidationError(message)) if message == "Destination targets do not support platform keys")
        );
        assert_eq!(
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .count_documents(doc! {"slug": "multi-origin"})
                .await
                .unwrap(),
            0
        );
        let mut service = dummy_service();
        service.id = Uuid::new_v4().to_string();
        service.created_by = admin.clone();
        service.auth_method = "bearer".into();
        service.requires_user_credential = true;
        service.destination_targets = destination_routing::workspace_targets();
        service.proxy_operation_policy = Some(GoogleProduct::Workspace.operation_policy().unwrap());
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let result = update_service(State(state), test_auth_user(&admin), Default::default(), Path(service.id.clone()),
            Json(serde_json::from_value(serde_json::json!({"platform_key":{"enabled":true,"audience":"public","allowed_owner_ids":[]}})).unwrap())).await;
        assert!(
            matches!(result, Err(AppError::ValidationError(message)) if message == "Destination targets do not support platform keys")
        );
        let stored = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id": &service.id})
            .await
            .unwrap()
            .unwrap();
        assert!(stored.platform_key.is_none());
        assert_eq!(stored.destination_targets, service.destination_targets);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn destination_policy_clear_requires_clearing_targets_in_the_same_update() {
        use crate::services::{destination_routing, google_workspace::GoogleProduct};

        let db =
            crate::test_utils::connect_transaction_test_database("destination_policy_clear").await;
        let admin = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let mut service = dummy_service();
        service.id = Uuid::new_v4().to_string();
        service.created_by = admin.clone();
        service.auth_method = "bearer".into();
        service.requires_user_credential = true;
        service.destination_targets = destination_routing::workspace_targets();
        service.proxy_operation_policy = Some(GoogleProduct::Workspace.operation_policy().unwrap());
        service.identity_include_principal = true;
        let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        services.insert_one(&service).await.unwrap();

        let update = |body| {
            update_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Path(service.id.clone()),
                Json(serde_json::from_value(body).unwrap()),
            )
        };
        let result = update(serde_json::json!({ "proxy_operation_policy": null })).await;
        assert!(matches!(result, Err(AppError::ValidationError(message))
            if message == "Destination targets require an operation policy"));
        let unchanged = services
            .find_one(doc! { "_id": &service.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.destination_targets, service.destination_targets);
        assert_eq!(
            unchanged.proxy_operation_policy,
            service.proxy_operation_policy
        );

        let Json(renamed_response) = update(serde_json::json!({ "name": "Renamed workspace" }))
            .await
            .unwrap();
        assert_eq!(renamed_response.name, "Renamed workspace");
        assert!(renamed_response.identity_include_principal);
        let renamed = services
            .find_one(doc! { "_id": &service.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renamed.name, "Renamed workspace");
        assert_eq!(renamed.destination_targets, service.destination_targets);
        assert_eq!(
            renamed.proxy_operation_policy,
            service.proxy_operation_policy
        );

        let Json(cleared_response) = update(serde_json::json!({
            "proxy_operation_policy": null,
            "destination_targets": {}
        }))
        .await
        .unwrap();
        assert!(cleared_response.destination_targets.is_empty());
        assert!(!cleared_response.identity_include_principal);
        assert!(cleared_response.proxy_operation_policy.is_none());
        let cleared = services
            .find_one(doc! { "_id": &service.id })
            .await
            .unwrap()
            .unwrap();
        assert!(cleared.destination_targets.is_empty());
        assert!(cleared.proxy_operation_policy.is_none());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn ifttt_catalog_update_preserves_blank_credentials_and_validates_replacements() {
        let db =
            crate::test_utils::connect_transaction_test_database("ifttt_catalog_credential").await;
        let admin = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let mut service = dummy_service();
        service.id = Uuid::new_v4().to_string();
        service.created_by = admin.clone();
        service.auth_method = nyxid_service_adapters::ifttt::AUTH_METHOD.into();
        service.base_url = "https://maker.ifttt.com".into();
        service.service_category = "internal".into();
        set_catalog_credential(&state.encryption_keys, &mut service, b"original-fixture").await;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let load = || async {
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .find_one(doc! { "_id": &service.id })
                .await
                .unwrap()
                .unwrap()
        };
        let original = load().await;
        for credential in ["", "  \t\n"] {
            let Json(response) = update_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Path(service.id.clone()),
                Json(
                    serde_json::from_value(serde_json::json!({ "credential": credential }))
                        .unwrap(),
                ),
            )
            .await
            .unwrap();
            let stored = load().await;
            assert_eq!(stored.credential_encrypted, original.credential_encrypted);
            assert_eq!(stored.updated_at, original.updated_at);
            assert_eq!(response.credential_configured, Some(true));
        }
        for credential in [
            "https://maker.ifttt.com/trigger/event/with/key/fixture",
            " invalid-key ",
        ] {
            let result = update_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Path(service.id.clone()),
                Json(
                    serde_json::from_value(serde_json::json!({ "credential": credential }))
                        .unwrap(),
                ),
            )
            .await;
            assert!(matches!(result, Err(AppError::ValidationError(_))));
            let stored = load().await;
            assert_eq!(stored.credential_encrypted, original.credential_encrypted);
            assert_eq!(stored.updated_at, original.updated_at);
        }
        let _ = update_service(
            State(state.clone()),
            test_auth_user(&admin),
            Default::default(),
            Path(service.id.clone()),
            Json(
                serde_json::from_value(
                    serde_json::json!({ "name": "IFTTT renamed", "credential": "" }),
                )
                .unwrap(),
            ),
        )
        .await
        .unwrap();
        let renamed = load().await;
        assert_eq!(renamed.name, "IFTTT renamed");
        assert_eq!(renamed.credential_encrypted, original.credential_encrypted);
        let _ = update_service(
            State(state.clone()),
            test_auth_user(&admin),
            Default::default(),
            Path(service.id.clone()),
            Json(
                serde_json::from_value(serde_json::json!({ "credential": "replacement-fixture" }))
                    .unwrap(),
            ),
        )
        .await
        .unwrap();
        let rotated = load().await;
        assert_ne!(rotated.credential_encrypted, original.credential_encrypted);
        let decrypted = zeroize::Zeroizing::new(
            crate::services::catalog_credential_record_service::bytes(
                &state.encryption_keys,
                &rotated,
            )
            .await
            .unwrap(),
        );
        assert_eq!(decrypted.as_slice(), b"replacement-fixture");
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn catalog_put_replaces_master_ciphertext_for_ui_and_cli_without_echo() {
        let db =
            crate::test_utils::connect_transaction_test_database("review_catalog_credential").await;
        let admin = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let mut service = dummy_service();
        service.id = Uuid::new_v4().to_string();
        service.created_by = admin.clone();
        service.auth_method = "bearer".into();
        service.service_category = "internal".into();
        service.requires_user_credential = false;
        set_catalog_credential(&state.encryption_keys, &mut service, b"original").await;
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        let mut previous = service.credential_encrypted.clone();
        for (secret, payload) in [
            (
                "ui-secret",
                serde_json::json!({"name":"UI save","credential":"ui-secret","platform_key":{"enabled":true,"audience":"public","allowed_owner_ids":[]}}),
            ),
            ("cli-secret", serde_json::json!({"credential":"cli-secret"})),
        ] {
            let body: UpdateServiceRequest = serde_json::from_value(payload).unwrap();
            assert!(!format!("{body:?}").contains(secret));
            let Json(response) = update_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Path(service.id.clone()),
                Json(body),
            )
            .await
            .unwrap();
            let json = serde_json::to_value(&response).unwrap();
            assert!(json.get("credential").is_none());
            assert!(json.get("credential_encrypted").is_none());
            assert!(!json.to_string().contains(secret));
            let stored = db
                .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .find_one(doc! {"_id": &service.id})
                .await
                .unwrap()
                .unwrap();
            assert_ne!(stored.credential_encrypted, previous);
            assert_eq!(
                crate::services::catalog_credential_record_service::bytes(
                    &state.encryption_keys,
                    &stored
                )
                .await
                .unwrap()
                .as_slice(),
                secret.as_bytes()
            );
            previous = stored.credential_encrypted;
        }
        crate::services::security_effect_service::ensure_indexes(&db)
            .await
            .unwrap();
        crate::services::security_effect_service::sweep(&db, &state.encryption_keys)
            .await
            .unwrap();
        assert_eq!(
            db.collection::<bson::Document>(AUDIT_LOGS)
                .count_documents(doc! {"event_type":"service_credential_updated"})
                .await
                .unwrap(),
            2
        );
        let rows: Vec<bson::Document> = db
            .collection::<bson::Document>(AUDIT_LOGS)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        for row in rows {
            let text = format!("{row:?}");
            assert!(!text.contains("ui-secret") && !text.contains("cli-secret"));
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn admin_edits_personal_model_key_eligibility() {
        let db = crate::test_utils::connect_transaction_test_database("admin_own_keys").await;
        let admin = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let (url, server) = spawn_empty_docs_server().await;
        let body = create_http_service_request("Chrono", "chrono-llm", url);
        let Json(created) = create_service(
            State(state.clone()),
            test_auth_user(&admin),
            Default::default(),
            Json(body),
        )
        .await
        .unwrap();
        server.abort();
        for accepts in [false, true] {
            let update = serde_json::from_value(serde_json::json!({"inference":{
                "wire_protocol":"openai_completions", "accepts_own_keys":accepts
            }}))
            .unwrap();
            let Json(edited) = update_service(
                State(state.clone()),
                test_auth_user(&admin),
                Default::default(),
                Path(created.id.clone()),
                Json(update),
            )
            .await
            .unwrap();
            assert_eq!(edited.inference.unwrap().accepts_own_keys, accepts);
            crate::services::inference_service::backfill(&db)
                .await
                .unwrap();
            let stored = db
                .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .find_one(doc! {"_id": &created.id})
                .await
                .unwrap()
                .unwrap();
            assert!(stored.inference_admin_modified);
            assert_eq!(stored.inference.unwrap().accepts_own_keys, accepts);
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn inference_admin_clear_survives_backfill_and_metadata_changes_are_audited() {
        let db =
            crate::test_utils::connect_transaction_test_database("review_inference_clear").await;
        let admin = seed_user(&db, true).await;
        let state = test_app_state(db.clone());
        let (url, server) = spawn_empty_docs_server().await;
        let mut body = create_http_service_request("Chrono", "chrono-llm", url);
        body.inference = crate::services::inference_service::default_inference("chrono-llm");
        body.platform_key = Some(Default::default());
        let Json(created) = create_service(
            State(state.clone()),
            test_auth_user(&admin),
            Default::default(),
            Json(body),
        )
        .await
        .unwrap();
        server.abort();
        let Json(cleared) = update_service(
            State(state.clone()),
            test_auth_user(&admin),
            Default::default(),
            Path(created.id.clone()),
            Json(serde_json::from_value(serde_json::json!({"inference":null})).unwrap()),
        )
        .await
        .unwrap();
        assert!(cleared.inference.is_none());
        crate::services::inference_service::backfill(&db)
            .await
            .unwrap();
        let stored = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! {"_id": &created.id})
            .await
            .unwrap()
            .unwrap();
        assert!(stored.inference.is_none() && stored.inference_admin_modified);
        crate::services::security_effect_service::ensure_indexes(&db)
            .await
            .unwrap();
        crate::services::security_effect_service::sweep(&db, &state.encryption_keys)
            .await
            .unwrap();
        let events: Vec<bson::Document> = db
            .collection::<bson::Document>(AUDIT_LOGS)
            .find(doc! {"event_type":{"$in":["service_inference_changed","service_platform_key_changed"]}})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(events.len(), 3);
        for event in events {
            let json = format!("{event:?}");
            assert!(!json.contains("allowed_owner_ids") && !json.contains("credential"));
        }
        db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn admin_form_name_patch_never_refreshes_specs() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let db = connect_test_database("admin_form_spec_preserve")
            .await
            .expect("Mongo required");
        let admin = seed_user(&db, true).await;
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let app = axum::Router::new().fallback(move || { let count = count.clone(); async move {
            count.fetch_add(1, Ordering::SeqCst);
            axum::Json(serde_json::json!({ "openapi": "3.0.0", "info": { "title": "Discovered", "version": "1" }, "paths": {} }))
        }});
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for configured in [false, true] {
            if configured {
                server.abort();
            }
            let mut service = dummy_service();
            service.id = Uuid::new_v4().to_string();
            service.slug = format!("spec-preserve-{}", service.id);
            service.created_by = admin.clone();
            service.base_url = base.clone();
            service.openapi_spec_url = configured.then(|| format!("{base}/openapi.json"));
            service.asyncapi_spec_url = configured.then(|| format!("{base}/asyncapi.json"));
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .unwrap();
            let request: UpdateServiceRequest =
                serde_json::from_value(serde_json::json!({ "name": "Renamed" })).unwrap();
            assert!(!super::should_refresh_openapi_url(&service, &request));
            assert!(!super::should_refresh_asyncapi_url(&service, &request));
            let Json(response) = update_service(
                State(test_app_state(db.clone())),
                test_auth_user(&admin),
                crate::telemetry::TelemetryContext::default(),
                Path(service.id.clone()),
                Json(request),
            )
            .await
            .unwrap();
            assert_eq!(response.id, service.id);
            assert_eq!(response.name, "Renamed");
            let stored = db
                .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .find_one(doc! { "_id": &service.id })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.openapi_spec_url, service.openapi_spec_url);
            assert_eq!(stored.asyncapi_spec_url, service.asyncapi_spec_url);
        }
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        server.abort();
    }

    #[tokio::test]
    async fn an_api_description_address_can_change_alone() {
        let db = connect_test_database("spec_address_alone")
            .await
            .expect("Mongo required");
        let admin = seed_user(&db, true).await;
        let old = "https://example.com/old.json";
        for (field, sent, kept) in [
            ("openapi_spec_url", "https://example.com/new.json", true),
            ("asyncapi_spec_url", "https://example.com/new.json", true),
            ("openapi_spec_url", old, true),
            ("openapi_spec_url", "", false),
        ] {
            let mut service = dummy_service();
            service.id = Uuid::new_v4().to_string();
            service.slug = format!("spec-alone-{}", service.id);
            service.created_by = admin.clone();
            service.base_url = "http://127.0.0.1:9".into();
            service.openapi_spec_url = Some(old.into());
            service.asyncapi_spec_url = Some(old.into());
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(&service)
                .await
                .unwrap();
            let _ = update_service(
                State(test_app_state(db.clone())),
                test_auth_user(&admin),
                crate::telemetry::TelemetryContext::default(),
                Path(service.id.clone()),
                Json(serde_json::from_value(serde_json::json!({ field: sent })).unwrap()),
            )
            .await
            .unwrap_or_else(|error| panic!("{field}={sent:?}: {error}"));
            let stored = db
                .collection::<mongodb::bson::Document>(DOWNSTREAM_SERVICES)
                .find_one(doc! { "_id": &service.id })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.get_str(field).ok(), kept.then_some(sent), "{field}");
        }
        db.drop().await.unwrap();
    }

    #[test]
    fn admin_form_spec_refresh_requires_actual_relevant_changes() {
        let mut service = dummy_service();
        service.base_url = "https://example.com".into();
        service.openapi_spec_url = Some("https://example.com/openapi.json".into());
        for value in [
            serde_json::json!({"name":"New"}),
            serde_json::json!({"base_url":"https://example.com"}),
            serde_json::json!({"openapi_spec_url":"https://example.com/openapi.json"}),
        ] {
            let request = serde_json::from_value(value).unwrap();
            assert!(!super::should_refresh_openapi_url(&service, &request));
        }
        for value in [
            serde_json::json!({"base_url":"https://new.example.com"}),
            serde_json::json!({"openapi_spec_url":""}),
        ] {
            assert!(super::should_refresh_openapi_url(
                &service,
                &serde_json::from_value(value).unwrap()
            ));
        }
    }

    async fn seed_operator(db: &mongodb::Database, catalog_manager: bool) -> String {
        role_service::seed_system_roles(db)
            .await
            .expect("seed platform roles");
        let role_ids = role_service::get_platform_role_ids(db)
            .await
            .expect("platform role ids");
        let id = Uuid::new_v4().to_string();
        let mut user = test_user(&id, UserType::Person);
        user.role_ids.push(role_ids.operator);
        db.collection::<User>(USERS)
            .insert_one(&user)
            .await
            .expect("insert operator");
        if catalog_manager {
            let role = db
                .collection::<crate::models::role::Role>(crate::models::role::COLLECTION_NAME)
                .find_one(doc! { "slug": crate::models::role::CATALOG_MANAGER_ROLE_SLUG })
                .await
                .unwrap()
                .expect("catalog manager role is seeded");
            role_service::assign_role_to_user(db, &id, &role.id)
                .await
                .expect("assign catalog manager");
        }
        id
    }

    fn oauth_provider_request(slug: &str) -> super::super::providers::CreateProviderRequest {
        serde_json::from_value(serde_json::json!({
            "name": slug,
            "slug": slug,
            "provider_type": "oauth2",
            // Admin mode needs its client at creation; `both`, like the seeded
            // connectors, starts without one.
            "credential_mode": "both",
            "authorization_url": "https://accounts.example.com/oauth/v2/auth",
            "token_url": "https://accounts.example.com/oauth/v2/token",
            "default_scopes": ["Mail.messages.READ"],
            "extra_auth_params": { "access_type": "offline", "prompt": "consent" },
            "token_endpoint_auth_method": "client_secret_post",
            "supports_pkce": false,
        }))
        .unwrap()
    }

    fn provider_update(
        value: serde_json::Value,
    ) -> Json<super::super::providers::UpdateProviderRequest> {
        Json(serde_json::from_value(value).unwrap())
    }

    #[tokio::test]
    async fn catalog_manager_builds_owned_provider_and_service_within_limits() {
        use super::super::providers::{create_provider, delete_provider, update_provider};
        let Some(db) = connect_test_database("h_catalog_manager_flow").await else {
            eprintln!("skipping catalog manager test: no local MongoDB available");
            return;
        };
        let admin_id = seed_user(&db, true).await;
        let manager_id = seed_operator(&db, true).await;
        let plain_operator_id = seed_operator(&db, false).await;
        let state = test_app_state(db.clone());
        let manager = || test_auth_user(&manager_id);
        fn forbidden<T>(result: AppResult<T>) -> bool {
            matches!(result, Err(AppError::Forbidden(_)))
        }

        // Operators without the role keep read-only authority.
        assert!(forbidden(
            create_provider(
                State(state.clone()),
                test_auth_user(&plain_operator_id),
                Json(oauth_provider_request("plain-operator")),
            )
            .await
        ));

        // Own provider: created without a client, then the client is set.
        let Json(own) = create_provider(
            State(state.clone()),
            manager(),
            Json(oauth_provider_request("zoho-mail-test")),
        )
        .await
        .expect("catalog manager creates provider");
        assert!(!own.has_client_id);
        let Json(own) = update_provider(
            State(state.clone()),
            manager(),
            Path(own.id.clone()),
            provider_update(serde_json::json!({
                "client_id": "zoho-client-id",
                "client_secret": "zoho-client-secret",
            })),
        )
        .await
        .expect("catalog manager sets client on own provider");
        assert!(own.has_client_id && own.has_client_secret && own.has_oauth_config);

        // Someone else's provider without a client: settings and the first client.
        let Json(foreign) = create_provider(
            State(state.clone()),
            test_auth_user(&admin_id),
            Json(oauth_provider_request("admin-owned")),
        )
        .await
        .expect("admin creates provider");
        let foreign_update = |value: serde_json::Value| {
            update_provider(
                State(state.clone()),
                manager(),
                Path(foreign.id.clone()),
                provider_update(value),
            )
        };
        let Json(configured) = foreign_update(serde_json::json!({
            "authorization_url": "https://accounts.example.com/oauth/v2/authorize",
            "default_scopes": ["Mail.messages.READ", "Mail.folders.READ"],
            "credential_mode": "both",
        }))
        .await
        .expect("settings on a provider without a client");
        assert_eq!(
            configured.authorization_url.as_deref(),
            Some("https://accounts.example.com/oauth/v2/authorize")
        );
        assert!(forbidden(
            foreign_update(serde_json::json!({ "is_active": false })).await
        ));
        let partial = foreign_update(serde_json::json!({ "client_id": "only-id" })).await;
        assert!(matches!(partial, Err(AppError::ValidationError(_))));
        let Json(foreign_with_client) = foreign_update(serde_json::json!({
            "client_id": "first-id",
            "client_secret": "first-secret",
        }))
        .await
        .expect("first client on a provider without one");
        assert!(foreign_with_client.has_client_id && foreign_with_client.has_client_secret);

        // Once a client exists, settings that decide where it is sent need
        // the current client re-entered; replacing or clearing it stays Admin.
        assert!(forbidden(
            foreign_update(serde_json::json!({
                "token_url": "https://attacker.example.com/token",
            }))
            .await
        ));
        assert!(forbidden(
            foreign_update(serde_json::json!({
                "token_url": "https://attacker.example.com/token",
                "client_id": "first-id",
                "client_secret": "guessed-secret",
            }))
            .await
        ));
        assert!(forbidden(
            foreign_update(serde_json::json!({
                "client_id": "replacement-id",
                "client_secret": "replacement-secret",
            }))
            .await
        ));
        assert!(forbidden(
            foreign_update(serde_json::json!({ "clear_client_credentials": true })).await
        ));
        let Json(moved) = foreign_update(serde_json::json!({
            "token_url": "https://accounts.example.com/oauth/v2/token-v2",
            "client_id": "first-id",
            "client_secret": "first-secret",
        }))
        .await
        .expect("settings change with the current client re-entered");
        assert_eq!(
            moved.token_url.as_deref(),
            Some("https://accounts.example.com/oauth/v2/token-v2")
        );
        let _ = foreign_update(serde_json::json!({ "default_scopes": ["Mail.messages.READ"] }))
            .await
            .expect("scopes stay editable while a client exists");
        assert!(forbidden(
            delete_provider(State(state.clone()), manager(), Path(own.id.clone())).await
        ));

        // Services: own provider only, descriptive fields only.
        let (base_url, server) = spawn_empty_docs_server().await;
        let service_request = |slug: &str, provider: &str| {
            let mut request = create_http_service_request(slug, slug, base_url.clone());
            request.provider_config_id = Some(provider.to_string());
            request.auth_method = Some("bearer".to_string());
            request
        };
        assert!(forbidden(
            create_service(
                State(state.clone()),
                manager(),
                Default::default(),
                Json(service_request("borrowed-client", &foreign.id)),
            )
            .await
        ));
        let mut with_credential = service_request("shared-key", &own.id);
        with_credential.credential = Some(zeroize::Zeroizing::new("platform-secret".to_string()));
        let denied = create_service(
            State(state.clone()),
            manager(),
            Default::default(),
            Json(with_credential),
        )
        .await;
        assert!(
            matches!(denied, Err(AppError::Forbidden(ref message)) if message.contains("credential"))
        );
        let Json(service) = create_service(
            State(state.clone()),
            manager(),
            Default::default(),
            Json(service_request("api-zoho-mail-test", &own.id)),
        )
        .await
        .expect("catalog manager creates linked service");
        server.abort();
        assert_eq!(service.provider_config_id.as_deref(), Some(own.id.as_str()));
        assert_eq!(service.created_by, manager_id);

        let update = |value: serde_json::Value| {
            update_service(
                State(state.clone()),
                manager(),
                Default::default(),
                Path(service.id.clone()),
                Json(serde_json::from_value(value).unwrap()),
            )
        };
        let Json(edited) = update(serde_json::json!({ "description": "Zoho Mail (US)" }))
            .await
            .expect("descriptive edit");
        assert_eq!(edited.description.as_deref(), Some("Zoho Mail (US)"));
        assert!(forbidden(
            update(serde_json::json!({ "forward_access_token": true })).await
        ));
        assert!(forbidden(
            update(serde_json::json!({ "identity_propagation_mode": "jwt" })).await
        ));

        // Tool twins stay Admin-only.
        assert!(forbidden(
            super::create_service_request(
                State(state.clone()),
                manager(),
                Default::default(),
                Json(serde_json::json!({ "name": "Twin", "twin_of_service_id": service.id })),
            )
            .await
        ));

        // Linking: own provider to own service only.
        let Json(linked) = super::super::providers::link_service(
            State(state.clone()),
            manager(),
            Path((own.id.clone(), service.id.clone())),
        )
        .await
        .expect("own provider to own service");
        assert_eq!(linked.provider_config_id.as_deref(), Some(own.id.as_str()));
        let (admin_base_url, admin_server) = spawn_empty_docs_server().await;
        let Json(admin_service) = create_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Default::default(),
            Json(create_http_service_request(
                "admin-svc",
                "admin-svc",
                admin_base_url,
            )),
        )
        .await
        .expect("admin creates service");
        admin_server.abort();
        assert!(forbidden(
            super::super::providers::link_service(
                State(state.clone()),
                manager(),
                Path((own.id.clone(), admin_service.id.clone())),
            )
            .await
        ));

        // Once an Admin links someone else's provider to a manager's row, its
        // destination is fixed for the manager so those users' tokens cannot be
        // redirected.
        let (draft_base_url, draft_server) = spawn_empty_docs_server().await;
        let mut draft = create_http_service_request("draft-svc", "draft-svc", draft_base_url);
        draft.auth_method = Some("bearer".to_string());
        let Json(draft) = create_service(
            State(state.clone()),
            manager(),
            Default::default(),
            Json(draft),
        )
        .await
        .expect("manager creates an unlinked service");
        draft_server.abort();
        let Json(linked_by_admin) = super::super::providers::link_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Path((foreign.id.clone(), draft.id.clone())),
        )
        .await
        .expect("admin links a foreign provider");
        assert_eq!(
            linked_by_admin.provider_config_id.as_deref(),
            Some(foreign.id.as_str())
        );
        let update_draft = |value: serde_json::Value| {
            update_service(
                State(state.clone()),
                manager(),
                Default::default(),
                Path(draft.id.clone()),
                Json(serde_json::from_value(value).unwrap()),
            )
        };
        let moved =
            update_draft(serde_json::json!({ "base_url": "https://elsewhere.example.com" })).await;
        assert!(
            matches!(moved, Err(AppError::Forbidden(ref message)) if message.contains("base_url"))
        );
        let Json(still) = update_draft(serde_json::json!({ "description": "still editable" }))
            .await
            .expect("descriptive edits remain");
        assert_eq!(still.description.as_deref(), Some("still editable"));
        // On a row carrying only their own provider, the destination stays theirs.
        let Json(own_moved) =
            update(serde_json::json!({ "base_url": "https://moved.example.com" }))
                .await
                .expect("own provider rows keep an editable destination");
        assert_eq!(own_moved.base_url, "https://moved.example.com");

        // Losing the role removes write access to public rows they created.
        let role = db
            .collection::<crate::models::role::Role>(crate::models::role::COLLECTION_NAME)
            .find_one(doc! { "slug": crate::models::role::CATALOG_MANAGER_ROLE_SLUG })
            .await
            .unwrap()
            .unwrap();
        role_service::revoke_role_from_user(&db, &manager_id, &role.id)
            .await
            .unwrap();
        assert!(forbidden(
            update(serde_json::json!({ "description": "after revoke" })).await
        ));
        assert!(forbidden(
            super::delete_service(State(state.clone()), manager(), Path(service.id.clone())).await
        ));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn catalog_manager_completes_seeded_rows() {
        use super::super::endpoints::{
            CreateEndpointRequest, PublicationRequest, change_publication, create_endpoint,
        };
        use super::super::providers::{create_provider, update_provider};
        let Some(db) = connect_test_database("h_catalog_manager_seeded").await else {
            eprintln!("skipping catalog manager test: no local MongoDB available");
            return;
        };
        let admin_id = seed_user(&db, true).await;
        let manager_id = seed_operator(&db, true).await;
        let plain_operator_id = seed_operator(&db, false).await;
        let state = test_app_state(db.clone());
        let manager = || test_auth_user(&manager_id);
        fn forbidden<T>(result: AppResult<T>) -> bool {
            matches!(result, Err(AppError::Forbidden(_)))
        }

        // A seeded provider and service, as startup creates them.
        let Json(provider) = create_provider(
            State(state.clone()),
            test_auth_user(&admin_id),
            Json(oauth_provider_request("seeded-connector")),
        )
        .await
        .expect("provider");
        db.collection::<crate::models::provider_config::ProviderConfig>(
            crate::models::provider_config::COLLECTION_NAME,
        )
        .update_one(
            doc! { "_id": &provider.id },
            doc! { "$set": { "created_by": "system" } },
        )
        .await
        .unwrap();
        let (base_url, server) = spawn_empty_docs_server().await;
        let mut request = create_http_service_request("api-seeded", "api-seeded", base_url);
        request.provider_config_id = Some(provider.id.clone());
        request.auth_method = Some("bearer".to_string());
        let Json(service) = create_service(
            State(state.clone()),
            test_auth_user(&admin_id),
            Default::default(),
            Json(request),
        )
        .await
        .expect("service");
        server.abort();
        db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &service.id },
                doc! { "$set": { "created_by": "system" } },
            )
            .await
            .unwrap();

        // Provider: settings, first client and icon.
        let _ = update_provider(
            State(state.clone()),
            manager(),
            Path(provider.id.clone()),
            provider_update(serde_json::json!({
                "default_scopes": ["read"],
                "authorization_url": "https://accounts.example.com/oauth/v2/authorize",
                "client_id": "seeded-id",
                "client_secret": "seeded-secret",
            })),
        )
        .await
        .expect("seeded provider settings with its first client");
        let _ = super::super::catalog_icons::upload(
            State(state.clone()),
            manager(),
            Path(provider.id.clone()),
            Json(super::super::catalog_icons::Upload {
                svg: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16" fill="#123456"/></svg>"##.to_string(),
            }),
        )
        .await
        .expect("icon on a seeded provider");

        // Once anyone has connected, their own clients and tokens follow the
        // provider's URLs, so re-entering the platform client is not enough.
        db.collection::<mongodb::bson::Document>(
            crate::models::user_provider_token::COLLECTION_NAME,
        )
        .insert_one(doc! {
            "_id": Uuid::new_v4().to_string(),
            "user_id": &plain_operator_id,
            "provider_config_id": &provider.id,
        })
        .await
        .unwrap();
        let connected = update_provider(
            State(state.clone()),
            manager(),
            Path(provider.id.clone()),
            provider_update(serde_json::json!({
                "token_url": "https://attacker.example.com/token",
                "client_id": "seeded-id",
                "client_secret": "seeded-secret",
            })),
        )
        .await;
        assert!(
            matches!(connected, Err(AppError::Forbidden(ref message)) if message.contains("connected"))
        );
        let _ = update_provider(
            State(state.clone()),
            manager(),
            Path(provider.id.clone()),
            provider_update(serde_json::json!({ "default_scopes": ["read", "write"] })),
        )
        .await
        .expect("scopes stay editable after people connect");

        // A write checked against one version never lands on a newer one.
        let stale = crate::services::provider_service::update_provider_if_unchanged(
            &db,
            &state.encryption_keys,
            &provider.id,
            Default::default(),
            Some(chrono::Utc::now() - chrono::Duration::days(1)),
        )
        .await;
        assert!(matches!(stale, Err(AppError::Conflict(_))));

        // Service: descriptive fields and operations, not Admin-only fields.
        let update = |value: serde_json::Value| {
            update_service(
                State(state.clone()),
                manager(),
                Default::default(),
                Path(service.id.clone()),
                Json(serde_json::from_value(value).unwrap()),
            )
        };
        let _ = update(serde_json::json!({ "auth_notes": "Read-only scopes." }))
            .await
            .expect("descriptive edit on a seeded row");
        assert!(forbidden(
            update(serde_json::json!({ "forward_access_token": true })).await
        ));
        assert!(forbidden(
            update(serde_json::json!({ "is_active": false })).await
        ));
        let endpoint_request = || -> CreateEndpointRequest {
            serde_json::from_value(serde_json::json!({
                "name": "list_items", "method": "GET", "path": "/items"
            }))
            .unwrap()
        };
        assert!(forbidden(
            create_endpoint(
                State(state.clone()),
                test_auth_user(&plain_operator_id),
                Path(service.id.clone()),
                Json(endpoint_request()),
            )
            .await
        ));
        let Json(endpoint) = create_endpoint(
            State(state.clone()),
            manager(),
            Path(service.id.clone()),
            Json(endpoint_request()),
        )
        .await
        .expect("operation on a seeded row");
        let Json(paused) = change_publication(
            State(state.clone()),
            manager(),
            Path((service.id.clone(), endpoint.id.clone())),
            Json(PublicationRequest {
                state: crate::models::service_endpoint::PublicationState::Paused,
            }),
        )
        .await
        .expect("pause an operation on a seeded row");
        assert!(!paused.is_active);
        let Json(listed) = super::super::endpoints::list_endpoints(
            State(state.clone()),
            manager(),
            Path(service.id.clone()),
        )
        .await
        .expect("list operations");
        assert!(
            listed.endpoints.iter().any(|row| row.id == endpoint.id),
            "a Catalog Manager sees the operation they paused"
        );
        let Json(public_listing) = super::super::endpoints::list_endpoints(
            State(state.clone()),
            test_auth_user(&plain_operator_id),
            Path(service.id.clone()),
        )
        .await
        .expect("list operations");
        assert!(
            public_listing
                .endpoints
                .iter()
                .all(|row| row.id != endpoint.id)
        );
        assert!(forbidden(
            change_publication(
                State(state.clone()),
                test_auth_user(&plain_operator_id),
                Path((service.id.clone(), endpoint.id.clone())),
                Json(PublicationRequest {
                    state: crate::models::service_endpoint::PublicationState::Published,
                }),
            )
            .await
        ));

        // Deleting a seeded row stays Admin-only, and private rows are not shared.
        assert!(forbidden(
            super::delete_service(State(state.clone()), manager(), Path(service.id.clone())).await
        ));
        db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &service.id },
                doc! { "$set": { "visibility": "private" } },
            )
            .await
            .unwrap();
        assert!(forbidden(
            update(serde_json::json!({ "auth_notes": "private" })).await
        ));
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn catalog_manager_operation_lifecycle_and_row_exclusions() {
        use super::super::endpoints::{
            CreateEndpointRequest, change_publication_bulk, create_endpoint, delete_endpoint,
            discover_endpoints, update_endpoint,
        };
        use super::super::providers::{create_provider, update_provider};
        let Some(db) = connect_test_database("h_catalog_manager_lifecycle").await else {
            eprintln!("skipping catalog manager test: no local MongoDB available");
            return;
        };
        let admin_id = seed_user(&db, true).await;
        let manager_id = seed_operator(&db, true).await;
        let plain_operator_id = seed_operator(&db, false).await;
        let state = test_app_state(db.clone());
        let manager = || test_auth_user(&manager_id);
        let plain = || test_auth_user(&plain_operator_id);
        fn forbidden<T>(result: AppResult<T>) -> bool {
            matches!(result, Err(AppError::Forbidden(_)))
        }
        let services =
            db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME);
        let seeded_service = |slug: &'static str, auth_method: &'static str| {
            let state = state.clone();
            let services = services.clone();
            let admin_id = admin_id.clone();
            async move {
                let (base_url, server) = spawn_empty_docs_server().await;
                // Bearer rows are connectors; no-auth rows are `internal`.
                let mut request = create_http_service_request(slug, slug, base_url);
                request.auth_method = Some(auth_method.to_string());
                let Json(service) = create_service(
                    State(state),
                    test_auth_user(&admin_id),
                    Default::default(),
                    Json(request),
                )
                .await
                .expect("service");
                server.abort();
                services
                    .update_one(
                        doc! { "_id": &service.id },
                        doc! { "$set": { "created_by": "system" } },
                    )
                    .await
                    .unwrap();
                service
            }
        };
        let endpoint_request = |name: &str| -> CreateEndpointRequest {
            serde_json::from_value(serde_json::json!({
                "name": name, "method": "GET", "path": format!("/{name}")
            }))
            .unwrap()
        };

        // Operation lifecycle on a seeded row.
        let service = seeded_service("api-seeded-ops", "bearer").await;
        let mut ids = Vec::new();
        for name in ["list_items", "get_item"] {
            let Json(endpoint) = create_endpoint(
                State(state.clone()),
                manager(),
                Path(service.id.clone()),
                Json(endpoint_request(name)),
            )
            .await
            .expect("add operation");
            ids.push(endpoint.id);
        }
        let update_body = || -> super::super::endpoints::UpdateEndpointRequest {
            serde_json::from_value(serde_json::json!({ "description": "Read items" })).unwrap()
        };
        assert!(forbidden(
            update_endpoint(
                State(state.clone()),
                plain(),
                Path((service.id.clone(), ids[0].clone())),
                Json(update_body()),
            )
            .await
        ));
        let _ = update_endpoint(
            State(state.clone()),
            manager(),
            Path((service.id.clone(), ids[0].clone())),
            Json(update_body()),
        )
        .await
        .expect("update operation on a seeded row");
        let bulk = || -> super::super::endpoints::BulkPublicationRequest {
            serde_json::from_value(serde_json::json!({
                "state": "paused", "endpoint_names": ["list_items", "get_item"]
            }))
            .unwrap()
        };
        assert!(forbidden(
            change_publication_bulk(
                State(state.clone()),
                plain(),
                Path(service.id.clone()),
                Json(bulk()),
            )
            .await
        ));
        let Json(paused) = change_publication_bulk(
            State(state.clone()),
            manager(),
            Path(service.id.clone()),
            Json(bulk()),
        )
        .await
        .expect("bulk pause on a seeded row");
        assert_eq!(paused.endpoints.len(), 2);
        assert!(paused.endpoints.iter().all(|row| !row.is_active));
        assert!(forbidden(
            delete_endpoint(
                State(state.clone()),
                plain(),
                Path((service.id.clone(), ids[1].clone())),
            )
            .await
        ));
        let _ = delete_endpoint(
            State(state.clone()),
            manager(),
            Path((service.id.clone(), ids[1].clone())),
        )
        .await
        .expect("delete operation on a seeded row");
        // Discovery passes the permission gate and then needs a spec URL.
        assert!(forbidden(
            discover_endpoints(State(state.clone()), plain(), Path(service.id.clone())).await
        ));
        let discovered =
            discover_endpoints(State(state.clone()), manager(), Path(service.id.clone())).await;
        assert!(
            matches!(discovered, Err(AppError::BadRequest(ref message)) if message.contains("openapi_spec_url"))
        );

        // Tool offerings and internal rows are not shared catalog rows. Tool
        // writes are Admin-only before the row gate, so prove the exclusion
        // where it matters: a Catalog Manager does not see a Tool row's
        // unpublished operations.
        let tool = seeded_service("tool-seeded", "bearer").await;
        services
            .update_one(
                doc! { "_id": &tool.id },
                doc! { "$set": { "offering_kind": "tool" } },
            )
            .await
            .unwrap();
        let Json(tool_operation) = create_endpoint(
            State(state.clone()),
            test_auth_user(&admin_id),
            Path(tool.id.clone()),
            Json(endpoint_request("tool_op")),
        )
        .await
        .expect("admin adds a Tool operation");
        assert!(
            !tool_operation.is_active,
            "new Tool operations start as drafts"
        );
        let Json(tool_listing) = super::super::endpoints::list_endpoints(
            State(state.clone()),
            manager(),
            Path(tool.id.clone()),
        )
        .await
        .expect("list Tool operations");
        assert!(
            tool_listing
                .endpoints
                .iter()
                .all(|row| row.id != tool_operation.id)
        );
        assert!(forbidden(
            create_endpoint(
                State(state.clone()),
                manager(),
                Path(tool.id.clone()),
                Json(endpoint_request("tool_op_2")),
            )
            .await
        ));
        let internal = seeded_service("internal-seeded", "none").await;
        assert_eq!(internal.service_category, "internal");
        assert!(forbidden(
            update_service(
                State(state.clone()),
                manager(),
                Default::default(),
                Path(internal.id.clone()),
                Json(serde_json::from_value(serde_json::json!({ "auth_notes": "x" })).unwrap()),
            )
            .await
        ));
        assert!(forbidden(
            create_endpoint(
                State(state.clone()),
                manager(),
                Path(internal.id.clone()),
                Json(endpoint_request("internal_op")),
            )
            .await
        ));

        // A connection held as a user API key also locks client-bound
        // settings, while display fields stay editable.
        let Json(provider) = create_provider(
            State(state.clone()),
            test_auth_user(&admin_id),
            Json(oauth_provider_request("seeded-keyed")),
        )
        .await
        .expect("provider");
        db.collection::<crate::models::provider_config::ProviderConfig>(
            crate::models::provider_config::COLLECTION_NAME,
        )
        .update_one(
            doc! { "_id": &provider.id },
            doc! { "$set": { "created_by": "system" } },
        )
        .await
        .unwrap();
        db.collection::<mongodb::bson::Document>(crate::models::user_api_key::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": Uuid::new_v4().to_string(),
                "user_id": &plain_operator_id,
                "provider_config_id": &provider.id,
            })
            .await
            .unwrap();
        let provider_change = |value: serde_json::Value| {
            update_provider(
                State(state.clone()),
                manager(),
                Path(provider.id.clone()),
                provider_update(value),
            )
        };
        let locked = provider_change(serde_json::json!({
            "token_url": "https://attacker.example.com/token",
        }))
        .await;
        assert!(
            matches!(locked, Err(AppError::Forbidden(ref message)) if message.contains("connected"))
        );
        let Json(described) = provider_change(serde_json::json!({
            "api_key_instructions": "Create a key under Settings > API.",
            "documentation_url": "https://docs.example.com/api",
        }))
        .await
        .expect("display fields stay editable after people connect");
        assert_eq!(
            described.api_key_instructions.as_deref(),
            Some("Create a key under Settings > API.")
        );
        for field in ["api_key_url", "documentation_url", "icon_url"] {
            let rejected = provider_change(serde_json::json!({
                field: "javascript:alert(document.cookie)",
            }))
            .await;
            assert!(
                matches!(rejected, Err(AppError::ValidationError(_))),
                "{field} must be an http(s) URL"
            );
        }
        db.drop().await.unwrap();
    }
}

#[cfg(test)]
mod platform_key_request_tests {
    use super::*;
    #[test]
    fn first_party_service_payloads_keep_the_strict_request_contract() {
        for (caller, payload) in [
            (
                "frontend HTTP",
                serde_json::json!({"name":"Mail","description":"Mail","service_type":"http","visibility":"public","base_url":"https://mail.example.test","auth_type":"bearer","auth_key_name":"Authorization","auth_scheme":"Zoho-oauthtoken","provider_config_id":null,"inference":null,"platform_key":{"enabled":false,"audience":"restricted","allowed_owner_ids":[]},"proxy_operation_policy":null,"billing":{"byok_pricing":null,"platform_key_pricing":null},"service_category":"connection"}),
            ),
            (
                "frontend SSH",
                serde_json::json!({"name":"SSH","service_type":"ssh","visibility":"private","ssh_config":{"host":"host.example.test","port":22,"certificate_auth_enabled":true,"certificate_ttl_minutes":30,"allowed_principals":[]}}),
            ),
            (
                "service CLI/catalog-admin and twin script",
                serde_json::json!({"slug":"tools-example","name":"Example","twin_of_service_id":"api-example","offering_kind":"tool","topics":["web-search"],"supplier":"Local","credential":"local-only"}),
            ),
            (
                "Catalog manifest API fields",
                serde_json::json!({"slug":"api-mail","name":"Mail","base_url":"https://mail.example.test","auth_method":"bearer","auth_scheme":"Zoho-oauthtoken","provider_config_id":"provider","homepage_url":"https://mail.example.test","auth_notes":"Documented scheme","known_limitations":"One region"}),
            ),
            (
                "Tools manifest API fields",
                serde_json::json!({"slug":"tools-example","name":"Example","base_url":"https://api.example.test","auth_method":"bearer","offering_kind":"tool","service_category":"internal","openapi_spec_url":"https://api.example.test/openapi.json","topics":["web-search"],"supplier":"Example"}),
            ),
            (
                "API documentation create",
                serde_json::json!({"name":"Internal API","slug":"internal-api","base_url":"https://api.example.test","auth_type":"bearer","credential":"local-only","service_category":"internal"}),
            ),
        ] {
            assert!(
                decode_service_request::<CreateServiceRequest>(payload).is_ok(),
                "{caller}"
            );
        }
        for (caller, payload) in [
            (
                "frontend HTTP patch",
                serde_json::json!({"name":"Mail","description":"Mail","visibility":"public","base_url":"https://mail.example.test","auth_scheme":null,"offering_kind":"ai_service","topics":[],"supplier":null,"openapi_spec_url":"","asyncapi_spec_url":"","identity_propagation_mode":"none","identity_include_user_id":false,"identity_include_email":false,"identity_include_name":false,"identity_jwt_audience":"","forward_access_token":false,"inject_delegation_token":false,"delegation_token_scope":"","homepage_url":"","repository_url":"","issues_url":"","auth_notes":"","known_limitations":"","required_permissions":[],"examples_url":"","developer_app_ids":[],"inference":null,"platform_key":null,"billing":{"byok_pricing":null,"platform_key_pricing":null},"ws_frame_injections":[],"default_request_headers":null,"proxy_operation_policy":null}),
            ),
            (
                "service CLI/catalog-admin",
                serde_json::json!({"name":"Renamed","base_url":"https://api.example.test","is_active":true,"platform_key":{"enabled":true,"audience":"restricted","allowed_owner_ids":[]},"billing":{"byok_pricing":{"metric":"requests","credits_per_unit":"0.1"}}}),
            ),
            (
                "Catalog manifest drift",
                serde_json::json!({"description":"Read mail","auth_scheme":"Zoho-oauthtoken","auth_notes":"Vendor scheme","homepage_url":"https://mail.example.test"}),
            ),
            (
                "Tools manifest drift",
                serde_json::json!({"description":"Search","topics":["web-search"],"supplier":"Local","custom_user_agent":"Local/1","credential":"local-only"}),
            ),
            (
                "API documentation update/legacy spec alias",
                serde_json::json!({"name":"Updated API","description":"Updated description","base_url":"https://api.example.test","api_spec_url":"https://api.example.test/openapi.json"}),
            ),
        ] {
            assert!(
                decode_service_request::<UpdateServiceRequest>(payload).is_ok(),
                "{caller}"
            );
        }
    }
    #[test]
    fn old_admin_payloads_leave_new_metadata_and_lanes_absent() {
        let request: UpdateServiceRequest =
            serde_json::from_value(serde_json::json!({"billing": {"platform_billable": true}}))
                .unwrap();
        assert!(request.inference.is_none());
        assert!(request.platform_key.is_none());
        let billing = request.billing.unwrap();
        assert!(!billing.byok_present);
        assert!(!billing.platform_present);
        let request: UpdateServiceRequest = serde_json::from_value(serde_json::json!({"inference": null, "billing": {"byok_pricing": null, "platform_key_pricing": {"metric":"tokens", "credits_per_unit":"0.01"}}})).unwrap();
        assert_eq!(request.inference, Some(None));
        let billing = request.billing.unwrap();
        assert!(billing.byok_present && billing.platform_present);
        assert!(billing.byok_pricing.is_none());
        assert_eq!(
            billing.platform_key_pricing.as_ref().unwrap().metric,
            BillingMetric::Tokens
        );
    }

    #[test]
    fn legacy_billing_edits_preserve_managed_contract_until_explicitly_cleared() {
        let current = ServiceBilling {
            managed_execution: Some(crate::models::service_billing::ManagedExecutionContract {
                model: "verified/model".into(),
                max_input_tokens: 8192,
                max_output_tokens: 512,
                max_request_bytes: 4096,
                max_response_bytes: 65536,
                tariff_version: "v1".into(),
                tariff_source: "https://api.telnyx.com/v2/pricing/products/inference".into(),
                tariff_verified_at: Utc::now(),
            }),
            ..Default::default()
        };
        let mut omitted: BillingUpdate =
            serde_json::from_value(serde_json::json!({"platform_billable":true})).unwrap();
        omitted.preserve_omitted_fields(Some(&current));
        assert_eq!(omitted.managed_execution, current.managed_execution);
        let mut clear: BillingUpdate =
            serde_json::from_value(serde_json::json!({"managed_execution":null})).unwrap();
        clear.preserve_omitted_fields(Some(&current));
        assert!(clear.managed_execution.is_none());
    }
    #[test]
    fn component_updates_preserve_omissions_clear_explicit_values_and_validate_units() {
        let current: ServiceBilling = serde_json::from_value(serde_json::json!({"byok_pricing": {
            "metric":"input_tokens","credits_per_unit":"0.000000250001", "components":[
                {"metric":"output_tokens","credits_per_unit":"0.000001000001"}
            ]
        }}))
        .unwrap();
        for value in [
            serde_json::json!({"metric":"input_tokens","credits_per_unit":"0.000000250001"}),
            serde_json::json!({"metric":"input_tokens","credits_per_unit":"0.000000250001","components":null}),
            serde_json::json!({"metric":"input_tokens","credits_per_unit":"0.000000250001","components":[]}),
        ] {
            let clear = value.get("components").is_some();
            let mut request: UpdateServiceRequest =
                serde_json::from_value(serde_json::json!({"billing":{"byok_pricing":value}}))
                    .unwrap();
            let billing = request.billing.as_mut().unwrap();
            billing.preserve_omitted_fields(Some(&current));
            crate::services::billing::pricing::normalize_lane_pricing(
                "test",
                Some(&current),
                billing,
            )
            .unwrap();
            assert_eq!(
                billing.byok_pricing.as_ref().unwrap().components.len(),
                usize::from(!clear)
            );
        }
        for value in [
            serde_json::json!({"platform_metric":"images"}),
            serde_json::json!({"resale_metric":"input_tokens"}),
            serde_json::json!({"byok_pricing":{"metric":"images","credits_per_unit":"1","components":[{"metric":"images","credits_per_unit":"2"}]}}),
        ] {
            let mut billing: ServiceBilling = serde_json::from_value(value).unwrap();
            assert!(matches!(
                crate::services::billing::pricing::normalize_lane_pricing(
                    "test",
                    None,
                    &mut billing
                ),
                Err(AppError::ValidationError(_))
            ));
        }
    }

    #[test]
    fn lane_only_update_preserves_legacy_fallback_and_resale() {
        let current = ServiceBilling {
            platform_billable: true,
            platform_charge_nyxid_credentials_only: true,
            platform_metric: Some(BillingMetric::Tokens),
            resale_billable: true,
            lago_resale_metric_code: Some("resale_tokens".into()),
            ..Default::default()
        };
        let mut request: UpdateServiceRequest = serde_json::from_value(serde_json::json!({"billing": {"byok_pricing": {"metric":"requests", "credits_per_unit":"0.1"}}})).unwrap();
        let billing = request.billing.as_mut().unwrap();
        billing.preserve_omitted_fields(Some(&current));
        assert!(billing.platform_billable && billing.resale_billable);
        assert!(billing.platform_charge_nyxid_credentials_only);
        assert_eq!(billing.platform_metric, Some(BillingMetric::Tokens));
        assert_eq!(
            billing.lago_resale_metric_code.as_deref(),
            Some("resale_tokens")
        );
        let mut request: UpdateServiceRequest = serde_json::from_value(
            serde_json::json!({"billing": {"byok_pricing": null, "platform_billable": false}}),
        )
        .unwrap();
        let billing = request.billing.as_mut().unwrap();
        billing.preserve_omitted_fields(Some(&current));
        assert!(!billing.platform_billable);
        assert!(billing.resale_billable);
        let mut request: UpdateServiceRequest =
            serde_json::from_value(serde_json::json!({"billing": {"platform_billable": false}}))
                .unwrap();
        let billing = request.billing.as_mut().unwrap();
        billing.preserve_omitted_fields(Some(&current));
        assert!(
            !billing.resale_billable,
            "old payload retains full-block semantics"
        );
    }

    #[test]
    fn invalid_platform_audience_and_inference_protocol_are_rejected() {
        assert!(
            serde_json::from_value::<UpdateServiceRequest>(
                serde_json::json!({"inference":{"wire_protocol":"cohere"}})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<UpdateServiceRequest>(
                serde_json::json!({"platform_key":{"audience":"anyone"}})
            )
            .is_err()
        );
    }
}

async fn validate_service_icon_url(state: &AppState, value: &str) -> AppResult<()> {
    if value.is_empty() {
        return Ok(());
    }
    let id = crate::services::catalog_icon_service::asset_id_with_aliases(
        &state.config.base_url,
        &state.config.domain_aliases.base_urls,
        value,
    )?;
    crate::services::catalog_icon_service::require_asset(&state.db, id, None).await
}

impl std::fmt::Debug for OidcCredentialsResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcCredentialsResponse")
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for RegenerateSecretResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegenerateSecretResponse")
            .finish_non_exhaustive()
    }
}
