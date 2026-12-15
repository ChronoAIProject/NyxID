import type { InferenceView, LanePricingView } from "@/schemas/platform-keys";
import type { CredentialSource } from "@/schemas/orgs";
import type { DefaultRequestHeader } from "@/schemas/default-request-headers";
import type { WsFrameInjection } from "@/schemas/services";

export type { DefaultRequestHeader } from "@/schemas/default-request-headers";

export interface KeyInfo {
  readonly credential_verification?: import("@/schemas/credential-verification").CredentialVerification | null;
  readonly offering_kind?: "ai_service" | "tool";
  readonly can_edit_configuration?: boolean;
  readonly preference_rank?: number | null;
  readonly preference_position?: number | null;
  readonly inference?: InferenceView | null;
  readonly capabilities?: import("./api").ServiceCapabilities | null;
  readonly authorship?: import("@/schemas/service-history").ServiceAuthorship;
  readonly credential_binding?: "platform" | "user";
  readonly platform_key_available?: boolean;
  readonly platform_key_pricing?: LanePricingView | null;
  readonly byok_pricing?: LanePricingView | null;
  readonly id: string;
  readonly name?: string;
  readonly label: string;
  readonly slug: string;
  readonly description?: string | null;
  readonly service_category?: string;
  /** Omitted when the service endpoint is managed by the platform. */
  readonly endpoint_url?: string;
  readonly endpoint_id: string;
  readonly api_key_id?: string | null;
  /** The service references a credential row that no longer exists. */
  readonly credential_missing?: boolean;
  readonly credential_type: string;
  /** Public identifier of the connection's supplied OAuth developer app. */
  readonly oauth_client_id?: string | null;
  /** Per-connection OAuth record; present on modern multi-connection rows. */
  readonly connection_id?: string | null;
  /** Resolved OAuth app source, including supported legacy connections. */
  readonly oauth_app_source?: "platform" | "byo" | null;
  readonly auth_method: string;
  readonly auth_key_name: string;
  readonly status: string;
  readonly connection_status?: "active" | "expired" | null;
  readonly catalog_service_id: string | null;
  /**
   * Slug of the catalog `DownstreamService` this key was provisioned
   * from, when applicable. Distinct from `slug` above: `slug` is the
   * user-facing proxy path which can diverge from the catalog entry
   * (custom labels, auto-suffixing). Use this field — never `slug` —
   * when joining against `CatalogEntry` rows.
   */
  readonly catalog_service_slug: string | null;
  /** User-selected image URL; takes precedence over the built-in glyph. */
  readonly icon_url?: string | null;
  /** The catalog service's icon (uploaded provider or Tool icon), used when
   * there is no override. */
  readonly catalog_icon_url?: string | null;
  readonly catalog_service_name: string | null;
  readonly revocation?: RevocationCapability | null;
  readonly node_id: string | null;
  readonly node_priority: number;
  readonly node_status?: string | null;
  /** Advisory availability; does not limit configuring durable grants. */
  readonly execution_unavailable_reason?: string | null;
  readonly node_last_heartbeat_at?: string | null;
  readonly connected?: boolean;
  readonly requires_connection?: boolean;
  readonly has_node_binding?: boolean;
  readonly proxy_url?: string;
  readonly proxy_url_slug?: string;
  readonly docs_url?: string | null;
  readonly openapi_url?: string | null;
  readonly asyncapi_url?: string | null;
  readonly streaming_supported?: boolean;
  readonly websocket_supported?: boolean;
  readonly source?: "catalog" | "custom";
  readonly is_active: boolean;
  readonly admin_only?: boolean;
  readonly custom_user_agent?: string | null;
  /**
   * NyxID#356: per-user default request headers attached to this
   * service. Admin catalog-level defaults are surfaced separately via
   * the catalog response.
   */
  readonly default_request_headers?: readonly DefaultRequestHeader[] | null;
  readonly ws_frame_injections: readonly WsFrameInjection[];
  readonly auto_connected: boolean;
  readonly source_app_id?: string | null;
  readonly source_app_name?: string | null;
  readonly expires_at: string | null;
  readonly last_used_at: string | null;
  /** Advances only after a fresh OAuth authorization callback succeeds. */
  readonly last_authorized_at?: string | null;
  readonly error_message: string | null;
  readonly created_at: string;
  readonly service_type: string;
  readonly ssh_host: string | null;
  readonly ssh_port: number | null;
  readonly ssh_ca_public_key: string | null;
  readonly ssh_auth_mode?: "cert" | "node_key" | "proxy_only";
  readonly ssh_allowed_principals: readonly string[] | null;
  readonly ssh_certificate_ttl_minutes: number | null;
  /**
   * Optional OpenAPI spec URL stored on the underlying user endpoint. When
   * present, AI agent surfaces (MCP, `/endpoints/{id}/openapi-endpoints`)
   * expose concrete operations parsed from the spec instead of only a
   * generic proxy tool.
   */
  readonly openapi_spec_url?: string | null;
  readonly recommended_skills?: readonly string[] | null;
  /**
   * Provenance of the credential backing this key. Personal items are owned
   * directly; org items are inherited from an org membership. When undefined
   * (older backends without the org model) consumers should assume
   * `{ type: "personal" }`. When the user is a viewer of the owning org,
   * `credential_source.allowed` is `false` and the UI must render the item
   * as read-only.
   */
  readonly credential_source?: CredentialSource;
  /**
   * Lark / Feishu only: deep link to the developer console permissions
   * page for this key's underlying app, with the catalog's required
   * scopes pre-selected. `null` for non-Lark services or when no
   * `app_id` could be derived from the stored credential.
   */
  readonly permission_setup_url?: string | null;
  /** Scope keys encoded in `permission_setup_url`. */
  readonly permission_setup_scopes?: readonly string[] | null;
  /**
   * Scopes currently granted on this OAuth connection (NyxID#917 follow-up),
   * parsed from the backing token. Used to pre-select and lock the existing
   * grant when adding scopes to an existing connection (append-only edit).
   * `null`/absent for non-OAuth keys or connections that never authorized.
   */
  readonly granted_scopes?: readonly string[] | null;
}

export interface KeyListResponse {
  readonly keys: readonly KeyInfo[];
}

export interface ExternalApiKeyInfo {
  readonly id: string;
  readonly label: string;
  readonly credential_type: string;
  readonly status: string;
  readonly provider_config_id: string | null;
  readonly expires_at: string | null;
  readonly last_used_at: string | null;
  readonly error_message: string | null;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface ExternalApiKeyListResponse {
  readonly api_keys: readonly ExternalApiKeyInfo[];
}

/** Credential field declared by a `token_exchange` catalog service.
 *  Drives the dynamic multi-field credential form. */
export interface CredentialFieldSpec {
  readonly name: string;
  readonly label: string;
  readonly placeholder?: string | null;
  readonly secret: boolean;
}

/** One curated, selectable OAuth scope for a provider (NyxID#917). Mirrors the
 *  backend `scope_catalog::ScopeCatalogEntry`. Rendered as a pill in the
 *  connect UIs; `sensitive` marks write/admin/DM-grade scopes for emphasis. */
export interface ScopeCatalogEntry {
  readonly scope: string;
  readonly label: string;
  readonly description: string;
  readonly sensitive?: boolean;
  readonly required?: boolean;
}

export interface CatalogEntry {
  readonly billing?: import("./api").ServiceBilling | null;
  readonly inference?: InferenceView | null;
  readonly platform_key?: {
    readonly available: boolean;
    readonly pricing?: LanePricingView | null;
  };
  readonly byok_pricing?: LanePricingView | null;
  readonly slug: string;
  readonly resource_uri: string;
  readonly name: string;
  readonly description: string | null;
  readonly base_url: string;
  readonly auth_method: string;
  readonly auth_key_name: string;
  readonly provider_config_id: string | null;
  readonly provider_type: string | null;
  readonly revocation?: RevocationCapability | null;
  readonly requires_gateway_url: boolean;
  readonly credential_mode: string | null;
  readonly api_key_instructions: string | null;
  readonly api_key_url: string | null;
  readonly icon_url: string | null;
  readonly documentation_url: string | null;
  readonly service_type: string;
  readonly ssh_host: string | null;
  readonly ssh_port: number | null;
  readonly ssh_ca_public_key: string | null;
  readonly ssh_auth_mode?: "cert" | "node_key" | "proxy_only";
  readonly ssh_allowed_principals: readonly string[] | null;
  readonly ssh_certificate_ttl_minutes: number | null;
  readonly authorization_url: string | null;
  readonly token_url: string | null;
  readonly device_code_url: string | null;
  readonly default_scopes: readonly string[] | null;
  readonly supports_oauth_scopes?: boolean;
  readonly token_request_encoding?: "form" | "json";
  readonly oauth_request_headers?: Readonly<Record<string, string>>;
  /**
   * Curated menu of notable available scopes for this provider (NyxID#917).
   * The connect UIs render these as selectable pills (defaults pre-selected)
   * alongside a free-form custom-scope field. `null`/absent when the provider
   * has no curated catalog — the UI then shows free-form entry only.
   */
  readonly scope_catalog?: readonly ScopeCatalogEntry[] | null;
  /**
   * How safely granted scopes can be removed from an existing connection to
   * this provider (NyxID#917 follow-up). `unsupported` → the Permissions panel
   * keeps granted scopes locked (re-auth can't narrow, e.g. GitHub);
   * `auto`/`manual` → removal is allowed. `null`/absent for non-OAuth entries.
   */
  readonly scope_removal?: "auto" | "manual" | "unsupported" | null;
  readonly supports_pkce: boolean | null;
  /** "rfc8628" (default) or "openai". Determines whether a device-code
   *  provider accepts a `scope` parameter. OpenAI-format providers do not. */
  readonly device_code_format: string | null;
  readonly oauth_client_id: string | null;
  readonly client_id_param_name: string | null;
  /**
   * The platform ships OAuth app credentials for this provider (ciphertext
   * presence only — not proof the flow works end-to-end). With
   * `credential_mode: "both"` this drives the one-click connect path: the
   * dialog skips the BYO Custom-App form and goes straight to the provider
   * hand-off. Absent (older backend) → treated as false, BYO form shown.
   */
  readonly has_platform_oauth_credentials?: boolean;
  /**
   * Scopes the shared platform OAuth app is permitted to request. On the
   * one-click path the picker disables any scope not in this list (they need
   * "your own OAuth app"). Absent when no platform allowlist is curated.
   */
  readonly platform_scope_allowlist?: readonly string[] | null;
  readonly requires_credential: boolean;
  /** Declared credential fields for `token_exchange` services. When set,
   *  the dialog renders one input per field (text vs password depending on
   *  `secret`) and composes a JSON object from the values before submit. */
  readonly token_exchange_credential_fields?:
    | readonly CredentialFieldSpec[]
    | null;
  /**
   * NyxID#356: admin-configured catalog-level default request headers.
   * Present when the backend catalog handler is upgraded to surface them;
   * when absent, the per-user key page simply skips the catalog-defaults
   * read-only section.
   */
  readonly default_request_headers?: readonly DefaultRequestHeader[] | null;
  readonly token_endpoint_auth_method?: string | null;
}

export interface RevocationCapability {
  readonly revokes_grant: boolean;
  readonly effect_scope?: "token_only" | "grant_wide" | "request_scoped" | null;
}

export interface CatalogListResponse {
  readonly entries: readonly CatalogEntry[];
  readonly next_cursor?: string;
}

export interface UserEndpointInfo {
  readonly id: string;
  readonly label: string;
  /** Omitted when the endpoint belongs to an auto-connected service. */
  readonly url?: string;
  readonly auto_connected: boolean;
  readonly catalog_service_id: string | null;
  readonly created_at: string;
  readonly updated_at: string;
}

export interface UserServiceInfo {
  readonly id: string;
  readonly slug: string;
  readonly resource_uri: string;
  readonly endpoint_id: string;
  readonly api_key_id?: string | null;
  readonly auth_method: string;
  readonly auth_key_name: string;
  readonly catalog_service_id: string | null;
  readonly icon_url?: string | null;
  readonly node_id: string | null;
  readonly node_priority: number;
  readonly is_active: boolean;
  readonly admin_only?: boolean;
  readonly ws_frame_injections: readonly WsFrameInjection[];
  readonly ssh_auth_mode?: "cert" | "node_key" | "proxy_only";
  readonly created_at: string;
  readonly updated_at: string;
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

export interface NyxIdApiKeyInfo {
  readonly id: string;
  readonly name: string;
  readonly description: string | null;
  readonly key_prefix: string;
  readonly scopes: string;
  readonly last_used_at: string | null;
  readonly expires_at: string | null;
  readonly is_active: boolean;
  readonly created_at: string;
  readonly allowed_service_ids: readonly string[];
  readonly allowed_node_ids: readonly string[];
  readonly allow_all_services: boolean;
  readonly allow_auto_connected_services?: boolean;
  readonly allow_all_nodes: boolean;
  readonly allowed_services: readonly AllowedServiceInfo[];
  readonly allowed_nodes: readonly AllowedNodeInfo[];
  readonly platform: string | null;
  readonly rate_limit_per_second: number | null;
  readonly rate_limit_burst: number | null;
  readonly bindings_count: number;
  /**
   * Provenance: whether this NyxID API key is owned directly by the caller
   * (Personal) or by an org the caller belongs to (Org). Used by the
   * scope and binding pickers to filter user services to those owned by
   * the same owner -- a personal API key only binds to personal services,
   * an org API key only binds to that org's services.
   */
  readonly credential_source?: import("@/schemas/orgs").CredentialSource;
}

export interface AgentServiceBinding {
  readonly id: string;
  readonly api_key_id: string;
  readonly user_service_id: string;
  readonly user_api_key_id: string;
  readonly service_slug: string;
  readonly service_label: string;
  readonly credential_label: string;
  readonly created_at: string;
  readonly updated_at: string;
  /**
   * True when the binding references a missing/inactive service or a
   * deleted credential. The backend cascade-deletes bindings on delete
   * of either side, so this should only ever be true for pre-existing
   * orphan rows — the UI shows them as invalid and invites manual
   * cleanup.
   */
  readonly is_invalid?: boolean;
  /**
   * Short reason when `is_invalid` is true. One of
   * `missing_service`, `inactive_service`, or `missing_credential`.
   */
  readonly invalid_reason?: string;
}

export interface AgentServiceBindingListResponse {
  readonly bindings: readonly AgentServiceBinding[];
}
