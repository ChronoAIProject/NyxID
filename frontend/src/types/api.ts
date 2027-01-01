import type {
  ServiceViewFilters,
  ServiceViewsPreferences,
} from "@/schemas/service-view";
import type { ProxyOperationPolicy } from "@/schemas/services";
import type {
  InferenceMetadata,
  PlatformKeyConfig,
  LanePricingView,
} from "@/schemas/platform-keys";
import type { ApiKeyRenewal } from "@/schemas/api-keys";
import type { BillingMetric } from "@/schemas/billing";

/// Resolved platform role for a user. `admin` is full read+write,
/// `operator` is read-only platform admin (issue #715), `user` is a
/// regular user with no platform admin access.
export type PlatformRole = "admin" | "operator" | "user";

export interface User {
  readonly id: string;
  readonly email: string;
  readonly display_name: string | null;
  readonly avatar_url: string | null;
  readonly email_verified: boolean;
  readonly mfa_enabled: boolean;
  /// Linked social provider ("google", "github", ...) or null when absent.
  /// Password availability is independent. Older backends omit this field.
  readonly social_provider?: string | null;
  readonly has_password?: boolean;
  readonly is_admin: boolean;
  /// Read-only platform admin. Defaults to false. When true (and `is_admin`
  /// is false) the user can hit admin GET endpoints but no writes.
  readonly is_operator?: boolean;
  /// Resolved platform role string. Older backends omit this field; callers
  /// should fall back to deriving from `is_admin` / `is_operator`.
  readonly role?: PlatformRole;
  readonly is_active: boolean;
  readonly created_at: string;
  /// User-scoped config / preferences. Older backends omit this; callers
  /// must treat `undefined` as "unknown" and fail open (never trap a user).
  readonly profile_config?: ProfileConfig;
  /// Server-owned capability flags surfaced on `GET /users/me`. Older
  /// backends omit this field; optional features must fail closed.
  readonly capabilities?: UserCapabilities;
}

/// First-run onboarding flags. Timestamps are rfc3339 strings; `null`
/// means the flow has not been completed (or skipped) yet.
export interface OnboardingState {
  readonly ai_services_completed_at: string | null;
}

/// User-scoped configuration surfaced on `GET /users/me`.
export interface SecurityPreferences {
  readonly skip_mfa_for_approved_sign_ins: boolean;
}

export interface ProfileConfig {
  /** Display state only; never enables analytics on this device. */
  readonly analytics?: { readonly prompt_seen: boolean };
  readonly security?: SecurityPreferences;
  readonly services_view?: ServiceViewFilters | null;
  readonly service_views?: ServiceViewsPreferences | null;
  readonly onboarding: OnboardingState;
}

export interface UserCapabilities {
  /** Admin, or Operator holding Tools Manager. Older backends omit it. */
  readonly manage_tools?: boolean;
  readonly read_feature_flags?: boolean;
  readonly create_feature_flags?: boolean;
  readonly manage_all_feature_flags?: boolean;
  /** Admin, or Operator holding Catalog Manager. Older backends omit it. */
  readonly manage_catalog?: boolean;
  readonly billing_available?: boolean;
  /** Admin, or Operator with the Credits Manager role. Older backends omit it. */
  readonly manage_credit_grants?: boolean;
  /**
   * Admin, Operator, or a role carrying `nyxid:admin:usage:read` (e.g. the
   * seeded Usage Viewer role). Older backends omit it.
   */
  readonly read_admin_usage?: boolean;
  /**
   * Feature-flag keys enabled for this user in the personal (non-org) context,
   * resolved server-side. Powers `useFeature(flag)` with no org. Optional so
   * older backends that omit it fail closed.
   */
  readonly enabled_features?: readonly string[];
}

export function isBillingAvailable(
  user: Pick<User, "capabilities"> | null | undefined,
): boolean {
  return user?.capabilities?.billing_available === true;
}

/// Resolve the effective platform role for a user payload returned by the
/// backend. Newer backends include the `role` string directly; older
/// backends only return `is_admin`. This helper bridges both shapes.
export function resolvePlatformRole(
  user: Pick<User, "is_admin" | "is_operator" | "role">,
): PlatformRole {
  if (user.role) return user.role;
  if (user.is_admin) return "admin";
  if (user.is_operator) return "operator";
  return "user";
}

/// True if the user has at least read-only platform admin access (admin OR
/// operator). Use this to gate admin nav and admin GET-driven UI.
export function hasAdminRead(
  user: Pick<User, "is_admin" | "is_operator" | "role"> | null | undefined,
): boolean {
  if (!user) return false;
  const role = resolvePlatformRole(user);
  return role === "admin" || role === "operator";
}

/// True only if the user has full platform admin write access (i.e. role
/// === "admin"). Use this to gate every admin write UI control: create
/// buttons, delete buttons, role-change selects, edit dialogs, status
/// toggles, etc. Operators must see read data but never see write
/// controls — both because the backend will reject the call and because a
/// disabled-but-visible button creates the impression that an operator
/// might one day be granted that power.
export function canAdminWrite(
  user: Pick<User, "is_admin" | "is_operator" | "role"> | null | undefined,
): boolean {
  if (!user) return false;
  return resolvePlatformRole(user) === "admin";
}

/// True if the user may issue and revoke one-off credit grants: every admin,
/// plus operators the backend reports as holding the Credits Manager role.
/// Allowances and schedules remain gated by `canAdminWrite`.
export function canManageCreditGrants(
  user:
    | Pick<User, "is_admin" | "is_operator" | "role" | "capabilities">
    | null
    | undefined,
): boolean {
  return (
    canAdminWrite(user) || user?.capabilities?.manage_credit_grants === true
  );
}

export function canManageCatalog(
  user:
    | Pick<User, "is_admin" | "is_operator" | "role" | "capabilities">
    | null
    | undefined,
): boolean {
  return canAdminWrite(user) || user?.capabilities?.manage_catalog === true;
}

/** Backend capability is required; role labels alone never grant Tool writes. */
export function canManageTools(
  user:
    | Pick<User, "is_admin" | "is_operator" | "role" | "capabilities">
    | null
    | undefined,
): boolean {
  return canAdminWrite(user) || user?.capabilities?.manage_tools === true;
}
export function canWriteTool(
  user: User | null | undefined,
  service: DownstreamService,
): boolean {
  return (
    canAdminWrite(user) ||
    (canManageTools(user) &&
      service.tools_manager_eligible === true &&
      service.tools_manager_created === true &&
      service.created_by === user?.id &&
      (!service.owner_user_id || service.owner_user_id === user?.id))
  );
}

/// True if the user may open the admin Usage page: everyone with admin read
/// access, plus users the backend reports as holding the usage-read
/// permission through a custom role.
export function canReadAdminUsage(
  user:
    | Pick<User, "is_admin" | "is_operator" | "role" | "capabilities">
    | null
    | undefined,
): boolean {
  return hasAdminRead(user) || user?.capabilities?.read_admin_usage === true;
}

export function canReadFeatureFlags(
  user:
    | Pick<User, "is_admin" | "is_operator" | "role" | "capabilities">
    | null
    | undefined,
): boolean {
  return hasAdminRead(user) || user?.capabilities?.read_feature_flags === true;
}

export function canCreateFeatureFlags(
  user:
    | Pick<User, "is_admin" | "is_operator" | "role" | "capabilities">
    | null
    | undefined,
): boolean {
  return (
    canAdminWrite(user) || user?.capabilities?.create_feature_flags === true
  );
}

export interface ApiKey extends Readonly<ApiKeyRenewal> {
  /** Approval CAS only; normal use may advance this version. */
  readonly state_version?: number;
  readonly purpose?: string;
  readonly assistant_conversation_id?: string | null;
  readonly id: string;
  readonly name: string;
  readonly description: string | null;
  readonly key_prefix: string;
  readonly scopes: string;
  readonly created_at: string;
  readonly last_used_at: string | null;
  readonly expires_at: string | null;
  readonly is_active: boolean;
  readonly allowed_service_ids: readonly string[];
  readonly allowed_node_ids: readonly string[];
  readonly allow_all_services: boolean;
  readonly allow_auto_connected_services?: boolean;
  readonly allow_all_nodes: boolean;
  readonly allowed_services: readonly AllowedServiceInfo[];
  readonly allowed_nodes: readonly AllowedNodeInfo[];
  readonly platform: string | null;
  readonly callback_url: string | null;
  readonly rate_limit_per_second: number | null;
  readonly rate_limit_burst: number | null;
  readonly bindings_count: number;
  /**
   * Provenance: whether this NyxID API key is owned directly by the
   * caller (Personal) or by an org the caller belongs to. Used by the
   * scope and binding pickers to filter user services to those owned by
   * the same owner. Optional for backward compatibility with backends
   * that pre-date the org model.
   */
  readonly credential_source?: import("@/schemas/orgs").CredentialSource;
}

export interface AllowedServiceInfo {
  readonly id: string;
  readonly slug: string;
  readonly label: string;
  readonly catalog_service_name: string | null;
  readonly auto_connected?: boolean;
}

export interface AllowedNodeInfo {
  readonly id: string;
  readonly name: string;
  readonly status: string;
}

export interface ApiKeyCreateResponse {
  readonly id: string;
  readonly name: string;
  readonly full_key: string;
  readonly key_prefix: string;
  readonly scopes: string;
  readonly created_at: string;
  readonly expires_at: string | null;
}

export interface ApiKeyUsageService {
  readonly service_id: string | null;
  readonly service_slug: string;
  readonly service_label: string;
  readonly request_count: number;
  readonly error_count: number;
}

export interface ApiKeyUsageBucket {
  readonly date: string;
  readonly request_count: number;
  readonly error_count: number;
}

export interface ApiKeyUsage {
  readonly api_key_id: string;
  readonly api_key_name: string;
  readonly platform: string | null;
  readonly request_count: number;
  readonly success_count: number;
  readonly error_count: number;
  readonly error_rate: number;
  readonly last_used_at: string | null;
  readonly prompt_tokens: number;
  readonly completion_tokens: number;
  readonly total_tokens: number;
  readonly reported_cost: number | null;
  readonly top_services: readonly ApiKeyUsageService[];
  readonly daily_buckets: readonly ApiKeyUsageBucket[];
  /**
   * Provenance: Personal vs Org. Optional for backward compatibility with
   * backends that pre-date NyxID#542; treat as Personal when absent.
   */
  readonly credential_source?: import("@/schemas/orgs").CredentialSource;
}

export interface ApiKeyUsageListResponse {
  readonly usage: readonly ApiKeyUsage[];
  readonly since: string;
  readonly days: number;
}

export interface OAuthClient {
  readonly token_issuer?: string | null;
  readonly available_issuers?: readonly string[];
  readonly recommended_issuer?: string;
  readonly id: string;
  readonly client_name: string;
  readonly client_type: "public" | "confidential";
  readonly redirect_uris: readonly string[];
  readonly allowed_scopes: string;
  readonly delegation_scopes: string;
  readonly broker_capability_enabled: boolean;
  readonly revocation_webhook_url: string | null;
  readonly connection_webhook_url: string | null;
  readonly connection_webhook_enabled: boolean;
  readonly is_active: boolean;
  readonly default_service_catalog_slugs: readonly string[];
  readonly client_secret: string | null;
  readonly created_at: string;
}

export interface DownstreamService {
  readonly icon_url?: string | null;
  readonly catalog_manager_created?: boolean;
  readonly tools_manager_created?: boolean;
  readonly tools_manager_eligible?: boolean;
  readonly tools_credential_frozen?: boolean;
  readonly offering_kind?: "ai_service" | "tool";
  readonly topics?: readonly string[];
  readonly supplier?: string | null;
  readonly import_source?:
    | import("zod").infer<typeof import("@/schemas/tools").importSourceSchema>
    | null;
  readonly provider_config_id?: string | null;
  readonly destination_targets?: Readonly<Record<string, string>>;
  readonly credential_configured?: boolean | null;
  readonly proxy_operation_policy?: ProxyOperationPolicy | null;
  readonly inference?: InferenceMetadata | null;
  readonly platform_key?: PlatformKeyConfig | null;
  readonly x_channel_billing?: { readonly lane: string } | null;
  /** Channel operations priceable without an endpoint, with display labels. */
  readonly declared_operations?: readonly {
    readonly operation: string;
    readonly label: string;
  }[];
  readonly id: string;
  readonly name: string;
  readonly slug: string;
  readonly description: string | null;
  readonly base_url: string;
  readonly service_type: string;
  readonly visibility: string;
  readonly auth_method: string;
  readonly auth_scheme?: string | null;
  readonly auth_type: string | null;
  readonly auth_key_name: string;
  readonly is_active: boolean;
  readonly oauth_client_id: string | null;
  readonly openapi_spec_url?: string | null;
  readonly api_spec_url: string | null;
  readonly asyncapi_spec_url?: string | null;
  readonly streaming_supported?: boolean;
  readonly ssh_config?: SshServiceConfig | null;
  readonly service_category: string;
  readonly requires_user_credential: boolean;
  readonly owner_user_id?: string;
  readonly created_by: string;
  readonly created_at: string;
  readonly updated_at: string;
  readonly identity_propagation_mode?: string;
  readonly identity_include_user_id?: boolean;
  readonly identity_include_email?: boolean;
  readonly identity_include_name?: boolean;
  readonly identity_jwt_audience?: string | null;
  readonly identity_token_issuer?: string | null;
  readonly available_issuers?: readonly string[];
  readonly recommended_issuer?: string;
  readonly forward_access_token?: boolean;
  readonly inject_delegation_token?: boolean;
  readonly delegation_token_scope?: string;
  readonly anonymous_endpoints?: readonly AnonymousEndpointRule[];
  // Rich metadata for AI agent discovery
  readonly homepage_url?: string | null;
  readonly repository_url?: string | null;
  readonly issues_url?: string | null;
  readonly capabilities?: ServiceCapabilities | null;
  readonly billing?: ServiceBilling | null;
  /** Backend-resolved unit used by service allowances and platform metering. */
  readonly effective_platform_metric: BillingMetric;
  /** Backend-accepted allowance units; absent on older replicas. */
  readonly allowance_metrics?: readonly BillingMetric[];
  readonly legacy_public_master?: boolean;
  readonly auth_notes?: string | null;
  readonly known_limitations?: string | null;
  readonly required_permissions?: readonly string[] | null;
  readonly examples_url?: string | null;
  readonly recommended_skills?: readonly string[] | null;
  readonly recommended_skill_refs?: readonly SkillReference[] | null;
  readonly skills_revision?: number;
  readonly skills_manifest_digest?: string;
  readonly developer_app_ids?: readonly string[] | null;
  /**
   * NyxID#356: admin-configured default HTTP headers injected on every
   * proxied request. `null` / `undefined` means no defaults are set.
   */
  readonly default_request_headers?: readonly DefaultRequestHeader[] | null;
  readonly ws_frame_injections?: readonly WsFrameInjection[] | null;
  /**
   * Viewer-scoped (issue #416): the current viewer's
   * `UserService.node_id` for this catalog row. Read-only mirror —
   * change via `PUT /api/v1/keys/{your_user_service_id}`.
   */
  readonly node_id?: string | null;
  /**
   * Viewer-scoped: `UserService._id` to use as the mutation target for
   * the editable Routing section. `null` when the viewer has zero or
   * multiple personal bindings (see `your_binding_count`).
   */
  readonly your_user_service_id?: string | null;
  /**
   * Viewer-scoped: number of personal `UserService` rows the viewer
   * owns for this catalog row. `0` = no binding (UI offers "Bind"
   * CTA), `1` = editable single binding, `>=2` = multiple bindings
   * (UI offers a "manage in AI Services" link).
   */
  readonly your_binding_count?: number;
  /**
   * Whether the viewer may resync connection identity for this service.
   * Sent only by `GET /services/{id}`; absent means not allowed.
   */
  readonly can_resync_identity?: boolean;
}

export interface ResyncIdentityResponse {
  readonly catalog_service_id: string;
  /** Connections to this service that were checked. */
  readonly matched_count: number;
  /** Connections whose identity settings differed and were rewritten. */
  readonly changed_count: number;
}

export interface DefaultRequestHeader {
  readonly name: string;
  readonly value: string;
  readonly overridable: boolean;
  readonly sensitive: boolean;
}

export interface AnonymousEndpointRule {
  readonly id: string;
  readonly enabled: boolean;
  readonly method:
    | "GET"
    | "POST"
    | "PUT"
    | "PATCH"
    | "DELETE"
    | "HEAD"
    | "OPTIONS";
  readonly path_pattern: string;
  readonly daily_quota: number;
}

export interface AnonymousEndpointListResponse {
  readonly endpoints: readonly AnonymousEndpointRule[];
}

export type WsFrameTrigger =
  | "first_frame_from_downstream"
  | {
      readonly json_field_equals: {
        readonly path: string;
        readonly value: unknown;
      };
    }
  | {
      readonly frame_index_from_downstream: {
        readonly index: number;
      };
    };

export interface WsFrameInjection {
  readonly trigger: WsFrameTrigger;
  readonly template: string;
  readonly frame_kind: "text" | "binary";
  readonly consume_trigger: boolean;
  readonly direction: "downstream" | "upstream";
}

export interface ServiceCapabilities {
  readonly supports_realtime_voice?: boolean;
  readonly supports_proxy_read: boolean;
  readonly supports_proxy_write: boolean;
  readonly supports_proxy_binary_upload: boolean;
  readonly supports_direct_downstream_auth: boolean;
  readonly supports_authoring_via_nyx: boolean;
  readonly supports_websocket: boolean;
  readonly supports_streaming: boolean;
}

export interface ServiceBilling {
  readonly managed_execution?: ManagedExecutionContract | null;
  readonly byok_pricing?: LanePricingView | null;
  readonly platform_key_pricing?: LanePricingView | null;
  /** Admin opt-in: only platform_billable services charge wallet credits. */
  readonly platform_billable?: boolean;
  /** Charge only NyxID master credentials and shared OAuth apps; default false. */
  readonly platform_charge_nyxid_credentials_only?: boolean;
  /** Admin-selected metering unit; unset falls back to the slug heuristic. */
  readonly platform_metric?: string;
  /** NyxID-authored price and its synchronization state in Lago. */
  readonly platform_pricing?: ServicePlatformPricing | null;
  readonly platform_pricing_cleanup_metric_code?: string | null;
  readonly resale_billable?: boolean;
  readonly resale_metric?: string;
  readonly lago_resale_metric_code?: string | null;
}

export interface ManagedExecutionContract {
  readonly model: string;
  readonly max_input_tokens: number;
  readonly max_output_tokens: number;
  readonly max_request_bytes: number;
  readonly max_response_bytes: number;
  readonly tariff_version: string;
  readonly tariff_source: string;
  readonly tariff_verified_at: { readonly $date: { readonly $numberLong: string } | string };
}

export interface ServicePlatformPricing {
  readonly credits_per_unit: string;
  readonly lago_metric_code?: string;
  readonly sync_status?: "pending" | "synced" | "failed";
  readonly sync_error?: string | null;
}

export interface SshServiceConfig {
  readonly host: string;
  readonly port: number;
  readonly ssh_auth_mode?: "cert" | "node_key" | "proxy_only";
  readonly certificate_auth_enabled: boolean;
  readonly certificate_ttl_minutes: number;
  readonly allowed_principals: readonly string[];
  readonly ca_public_key: string | null;
}

export interface SshServiceConfigInput {
  readonly host: string;
  readonly port: number;
  readonly ssh_auth_mode?: "cert" | "node_key" | "proxy_only";
  readonly certificate_auth_enabled: boolean;
  readonly certificate_ttl_minutes: number;
  readonly allowed_principals: readonly string[];
}

export type CreateServicePayload =
  | {
      readonly provider_config_id?: string;
      readonly inference?: InferenceMetadata | null;
      readonly platform_key?: PlatformKeyConfig;
      readonly billing?: ServiceBilling;
      readonly proxy_operation_policy?: ProxyOperationPolicy | null;
      readonly name: string;
      readonly description?: string;
      readonly service_type: "http";
      readonly visibility?: string;
      readonly base_url: string;
      readonly auth_type: string;
      /// Required when auth_type is "body" (e.g. "app_secret" for Lark).
      /// Also accepted as an override for other auth types.
      readonly auth_key_name?: string;
      readonly auth_scheme?: string;
      /** Write-only master credential for an internal service row. */
      readonly credential?: string;
      readonly service_category?: string;
      readonly anonymous_endpoints?: readonly AnonymousEndpointRule[];
    }
  | {
      readonly name: string;
      readonly description?: string;
      readonly service_type: "ssh";
      readonly visibility?: string;
      readonly service_category?: string;
      readonly ssh_config: SshServiceConfigInput;
    };

export type UpdateServicePayload =
  | {
      readonly offering_kind?: "ai_service" | "tool";
      readonly topics?: readonly string[];
      readonly supplier?: string | null;
      readonly proxy_operation_policy?: ProxyOperationPolicy | null;
      readonly name?: string;
      readonly description?: string;
      readonly visibility?: string;
      readonly base_url?: string;
      readonly auth_scheme?: string | null;
      readonly is_active?: boolean;
      readonly openapi_spec_url?: string;
      readonly asyncapi_spec_url?: string;
      readonly identity_propagation_mode?: string;
      readonly identity_include_user_id?: boolean;
      readonly identity_include_email?: boolean;
      readonly identity_include_name?: boolean;
      readonly identity_jwt_audience?: string;
      readonly identity_token_issuer?: string | null;
      readonly forward_access_token?: boolean;
      readonly inject_delegation_token?: boolean;
      readonly delegation_token_scope?: string;
      readonly homepage_url?: string;
      readonly repository_url?: string;
      readonly issues_url?: string;
      readonly capabilities?: ServiceCapabilities;
      readonly billing?: ServiceBilling;
      readonly inference?: InferenceMetadata | null;
      readonly platform_key?: PlatformKeyConfig;
      readonly credential?: string;
      readonly auth_notes?: string;
      readonly known_limitations?: string;
      readonly required_permissions?: readonly string[];
      readonly examples_url?: string;
      readonly recommended_skills?: readonly string[];
      readonly recommended_skill_refs?: readonly SkillReference[];
      readonly skills_revision?: number;
      readonly skills_request_id?: string;
      readonly clear_skill_refs?: boolean;
      readonly developer_app_ids?: readonly string[];
      readonly anonymous_endpoints?: readonly AnonymousEndpointRule[];
      /**
       * NyxID#356 tri-state update semantics:
       * - `undefined` (omit) leaves the existing value unchanged
       * - `null` clears the list
       * - array replaces with a validated list
       */
      readonly default_request_headers?: null | readonly DefaultRequestHeader[];
      readonly ws_frame_injections?: readonly WsFrameInjection[];
    }
  | {
      readonly name?: string;
      readonly description?: string;
      readonly visibility?: string;
      readonly is_active?: boolean;
      readonly ssh_config?: SshServiceConfigInput;
    };

export interface ServiceEndpoint {
  readonly publication?: import("@/schemas/tools").PublicationState;
  readonly data_scope?: "public" | "account" | "owned_resource" | null;
  readonly cost_class?: "free" | "metered" | "resource_backed" | null;
  readonly execution?: "http_operation" | "job_start" | "job_poll";
  readonly id: string;
  readonly service_id: string;
  readonly name: string;
  readonly description: string | null;
  readonly method: string;
  readonly path: string;
  readonly parameters: unknown | null;
  readonly request_body_schema: unknown | null;
  readonly response_description: string | null;
  readonly is_active: boolean;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface DiscoverEndpointsResponse {
  readonly endpoints: readonly ServiceEndpoint[];
  readonly message: string;
}

export interface OidcCredentials {
  readonly client_id: string;
  readonly client_secret: string;
  readonly redirect_uris: readonly string[];
  readonly allowed_scopes: string;
  readonly delegation_scopes: string;
  readonly broker_capability_enabled: boolean;
  readonly issuer: string;
  readonly authorization_endpoint: string;
  readonly token_endpoint: string;
  readonly userinfo_endpoint: string;
  readonly jwks_uri: string;
}

export interface RegenerateSecretResponse {
  readonly client_secret: string;
  readonly message: string;
}

export interface RedirectUrisResponse {
  readonly redirect_uris: readonly string[];
}

export interface UserServiceConnection {
  readonly service_id: string;
  readonly service_name: string;
  readonly service_category: string;
  readonly auth_type: string | null;
  readonly has_credential: boolean;
  readonly credential_label: string | null;
  readonly connected_at: string;
}

export interface Session {
  readonly id: string;
  readonly ip_address: string;
  readonly user_agent: string;
  readonly created_at: string;
  readonly expires_at: string;
  /** True for exactly one row — the session whose access token authorized
   *  this request. Lets the UI mark the "you are here" row + warn that
   *  revoking it logs the user out. */
  readonly is_current: boolean;
}

export interface AuditLogEntry {
  readonly id: string;
  readonly action: string;
  readonly ip_address: string;
  readonly details: string | null;
  readonly created_at: string;
}

export interface MfaSetupResponse {
  readonly factor_id: string;
  readonly secret: string;
  readonly qr_code_url: string;
}

export interface MfaConfirmResponse {
  readonly message: string;
  readonly recovery_codes: readonly string[];
}

export interface ApiErrorResponse {
  readonly error: string;
  readonly error_code: number;
  readonly message: string;
  readonly consent_url?: string;
  readonly request_id?: string;
  readonly approve_url?: string;
  readonly details?: unknown;
}

export interface LoginCredentials {
  readonly email: string;
  readonly password: string;
}

export interface RegisterCredentials {
  readonly email: string;
  readonly password: string;
  readonly display_name: string;
}

export interface LoginResponse {
  readonly user_id: string;
  readonly access_token?: string;
  readonly expires_in?: number;
  readonly refresh_token?: string;
}

export interface RegisterResponse {
  readonly user_id: string;
  readonly message: string;
  readonly email_verification_enabled?: boolean;
}

export interface MfaRequiredError {
  readonly error: string;
  readonly error_code: number;
  readonly message: string;
  readonly session_token: string;
}

export interface MfaVerifyRequest {
  readonly code: string;
  readonly mfa_token?: string;
}

export interface PublicConfig {
  readonly browser_sso_enabled?: boolean;
  readonly workspace_erasure_enabled?: boolean;
  readonly mcp_url: string;
  readonly node_ws_url: string;
  readonly version: string;
  readonly social_providers: readonly string[];
  readonly invite_code_required: boolean;
  readonly email_auth_enabled: boolean;
  readonly telemetry_dsn?: string;
  readonly telemetry_host?: string;
  readonly telemetry_share_analytics?: boolean;
  readonly crash_diagnostics_offered?: boolean;
  readonly web_pageviews_offered?: boolean;
}

export type CredentialMode = "admin" | "user" | "both";

export interface ProviderConfig {
  readonly id: string;
  readonly slug: string;
  readonly name: string;
  readonly description: string | null;
  readonly provider_type:
    | "oauth2"
    | "api_key"
    | "device_code"
    | "telegram_widget";
  readonly revocation?: ProviderRevocationConfig | null;
  readonly has_oauth_config: boolean;
  readonly authorization_url?: string | null;
  readonly token_url?: string | null;
  readonly revocation_url?: string | null;
  readonly has_client_id?: boolean;
  readonly has_client_secret?: boolean;
  readonly credential_mode: CredentialMode;
  readonly default_scopes: readonly string[] | null;
  readonly supports_oauth_scopes?: boolean;
  readonly supports_pkce: boolean;
  readonly authorization_nonce_required?: boolean;
  readonly device_code_url: string | null;
  readonly device_token_url: string | null;
  readonly device_verification_url: string | null;
  readonly hosted_callback_url: string | null;
  readonly api_key_instructions: string | null;
  readonly api_key_url: string | null;
  readonly token_endpoint_auth_method: string;
  readonly token_request_encoding?: "form" | "json" | null;
  readonly oauth_request_headers?: Readonly<Record<string, string>>;
  readonly extra_auth_params: Readonly<Record<string, string>> | null;
  readonly device_code_format: string;
  readonly client_id_param_name: string | null;
  readonly requires_gateway_url: boolean;
  readonly icon_url: string | null;
  readonly documentation_url: string | null;
  readonly is_active: boolean;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface ProviderRevocationConfig {
  readonly request_encoding?: "form" | "json";
  readonly style: "rfc7009" | "github" | "self_bearer" | "facebook_deauth";
  readonly url: string;
  readonly auth: "inherit" | "none" | "client_id" | "basic" | "post";
  readonly revokes_grant: boolean;
  readonly effect_scope?: "token_only" | "grant_wide" | "request_scoped" | null;
}

export interface UserProviderCredentials {
  readonly provider_config_id: string;
  readonly has_credentials: boolean;
  readonly label: string | null;
  readonly created_at: string | null;
  readonly updated_at: string | null;
}

export interface UserProviderToken {
  readonly provider_id: string;
  readonly provider_name: string;
  readonly provider_slug: string;
  readonly provider_type: string;
  readonly status: "active" | "expired" | "revoked" | "refresh_failed";
  readonly label: string | null;
  readonly gateway_url: string | null;
  readonly expires_at: string | null;
  readonly last_used_at: string | null;
  readonly connected_at: string;
  readonly metadata?: Readonly<Record<string, string>> | null;
}

export interface OAuthInitiateResponse {
  readonly authorization_url: string;
  readonly attempt_nonce?: string;
}

export interface DeviceCodeInitiateResponse {
  readonly user_code: string;
  readonly verification_uri: string;
  readonly state: string;
  readonly expires_in: number;
  readonly interval: number;
}

export interface DeviceCodePollRequest {
  readonly state: string;
}

export interface DeviceCodePollResponse {
  readonly status: "pending" | "slow_down" | "expired" | "denied" | "complete";
  readonly interval?: number;
}

export interface ServiceProviderRequirement {
  readonly id: string;
  readonly service_id: string;
  readonly provider_config_id: string;
  readonly provider_name: string;
  readonly provider_slug: string;
  readonly required: boolean;
  readonly scopes: readonly string[] | null;
  readonly injection_method: string;
  readonly injection_key: string | null;
}

export interface UserTokenListResponse {
  readonly tokens: readonly UserProviderToken[];
}

export interface ProviderListResponse {
  readonly providers: readonly ProviderConfig[];
}

export interface MessageResponse {
  readonly message: string;
}

export interface ProviderActionResponse {
  readonly status: string;
  readonly message: string;
  readonly upstream_revocation_scheduled?: boolean;
}

export interface LlmProviderStatus {
  readonly provider_slug: string;
  readonly provider_name: string;
  readonly status: "ready" | "not_connected" | "expired";
  readonly proxy_url: string;
}

export interface LlmStatusResponse {
  readonly providers: readonly LlmProviderStatus[];
  readonly gateway_url: string;
  readonly supported_models: readonly string[];
}

/**
 * Social Token Exchange (RFC 8693) - used by mobile apps with native SDK login.
 * Mobile apps exchange provider tokens (Google ID token, GitHub access token) for NyxID token sets
 * via POST /oauth/token with grant_type=urn:ietf:params:oauth:grant-type:token-exchange.
 */

export type SocialTokenExchangeProvider = "google" | "github" | "apple";

export interface SocialTokenExchangeRequest {
  readonly grant_type: "urn:ietf:params:oauth:grant-type:token-exchange";
  readonly subject_token: string;
  readonly subject_token_type:
    | "urn:ietf:params:oauth:token-type:id_token"
    | "urn:ietf:params:oauth:token-type:access_token";
  readonly client_id: string;
  readonly client_secret?: string;
  readonly provider: SocialTokenExchangeProvider;
}

export interface SocialTokenExchangeResponse {
  readonly access_token: string;
  readonly token_type: "Bearer";
  readonly expires_in: number;
  readonly refresh_token: string;
  readonly id_token?: string;
  readonly scope: string;
  readonly issued_token_type: string;
}

export interface TelegramWidgetConfig {
  readonly bot_username: string;
  readonly redirect_url?: string;
}

export interface TelegramLoginData {
  readonly id: number;
  readonly first_name: string;
  readonly last_name?: string;
  readonly username?: string;
  readonly photo_url?: string;
  readonly auth_date: number;
  readonly hash: string;
}

export interface SkillReference {
  readonly source: string;
  readonly skill_id: string;
  readonly name: string;
  readonly version: string;
  readonly sha256: string;
  readonly dependencies: readonly Omit<SkillReference, "dependencies">[];
}
