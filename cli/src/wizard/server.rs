//! Local axum server for the wizard.
//!
//! Serves an embedded SPA from `127.0.0.1:<ephemeral>`, handles the
//! lifecycle endpoints (heartbeat / cancel / complete / status), and
//! proxies a narrow allowlist of backend requests with the user's bearer
//! token attached server-side.

use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use axum::{
    Json, Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use rand_core::RngCore;
use reqwest::Client as ReqwestClient;
use rust_embed::RustEmbed;
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    sync::{Notify, oneshot},
};

use super::{
    ApiKeyCreateAckPayload, ApiKeyCreatePrefill, DeveloperAppCreateAckPayload,
    DeveloperAppCreatePrefill, MfaSetupAckPayload, MfaSetupPrefill, NodeRegisterAckPayload,
    NodeRegisterPrefill, ProxyContext, RotatePrefill, RotationAckPayload,
    ServiceAccountCreateAckPayload, ServiceAccountCreatePrefill, WizardOutcome, WizardPrefill,
};

/// Which flow is running. Each flow gets its own allowlist and default
/// page body. v2 shipped only `AiKey`; v3 added the two rotation
/// (DisplayOnce-shaped) flows; v3.1 added the create-side pair; v3.2
/// extends DisplayOnce coverage to service-account / developer-app
/// secret leaks and full MFA enrollment (issue #506).
#[derive(Debug, Clone, Copy)]
pub enum FlowKind {
    AiKey,
    ApiKeyRotate,
    NodeRotateToken,
    NodeRegisterToken,
    ApiKeyCreate,
    ServiceAccountCreate,
    ServiceAccountRotateSecret,
    DeveloperAppCreate,
    DeveloperAppRotateSecret,
    MfaSetup,
}

impl FlowKind {
    /// True for flows whose terminal panel renders a one-time secret.
    /// The heartbeat watchdog uses a longer dead-after window for these
    /// so users have time to alt-tab into a password manager without
    /// the CLI killing itself mid-save. (Previously named
    /// `is_rotation`; v3.1 generalized since `register-token` and
    /// `api-key create` have the same alt-tab risk despite not being
    /// rotations. v3.2 covers the service-account, developer-app, and
    /// MFA flows — same alt-tab risk applies to client_secret and
    /// recovery codes.)
    fn is_display_once(&self) -> bool {
        matches!(
            self,
            FlowKind::ApiKeyRotate
                | FlowKind::NodeRotateToken
                | FlowKind::NodeRegisterToken
                | FlowKind::ApiKeyCreate
                | FlowKind::ServiceAccountCreate
                | FlowKind::ServiceAccountRotateSecret
                | FlowKind::DeveloperAppCreate
                | FlowKind::DeveloperAppRotateSecret
                | FlowKind::MfaSetup
        )
    }

    /// String slug embedded in the served HTML's `<meta name="wizard-flow">`
    /// tag. wizard.js dispatches its top-level state machine on this.
    fn slug(&self) -> &'static str {
        match self {
            FlowKind::AiKey => "ai-key",
            FlowKind::ApiKeyRotate => "api-key-rotate",
            FlowKind::NodeRotateToken => "node-rotate-token",
            FlowKind::NodeRegisterToken => "node-register-token",
            FlowKind::ApiKeyCreate => "api-key-create",
            FlowKind::ServiceAccountCreate => "service-account-create",
            FlowKind::ServiceAccountRotateSecret => "service-account-rotate-secret",
            FlowKind::DeveloperAppCreate => "developer-app-create",
            FlowKind::DeveloperAppRotateSecret => "developer-app-rotate-secret",
            FlowKind::MfaSetup => "mfa-setup",
        }
    }
}

/// Prefill data routed into the wizard's URL query string. Per-flow
/// shapes — `WizardPrefill` for ai-key, `RotatePrefill` for the two
/// rotation flows, `NodeRegisterPrefill` for `node register-token`,
/// `ApiKeyCreatePrefill` for `api-key create`. Kept as an enum so
/// `server::run_flow`'s signature stays single-typed while each flow's
/// prefill can grow independently.
pub enum PrefillData {
    AiKey(WizardPrefill),
    Rotate(RotatePrefill),
    NodeRegister(NodeRegisterPrefill),
    ApiKeyCreate(ApiKeyCreatePrefill),
    ServiceAccountCreate(ServiceAccountCreatePrefill),
    DeveloperAppCreate(DeveloperAppCreatePrefill),
    MfaSetup(MfaSetupPrefill),
}

/// Static assets live under `src/wizard/assets/` and are baked into the binary.
#[derive(RustEmbed)]
#[folder = "src/wizard/assets/"]
struct Assets;

/// Overall ceiling. If a heartbeat is never missed but the user never
/// completes, this kills the session so a walked-away tab eventually frees.
const WIZARD_MAX_DURATION: Duration = Duration::from_secs(1800); // 30 min
/// Wait for the first browser heartbeat before arming the active watchdog.
/// The first successful beat proves the HTML loaded, the JS bundle ran, and
/// the browser can reach this local server. Keep this wide enough for slow
/// browser startup and manual URL copy/paste when auto-open fails.
const FIRST_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(30);
/// Browser pings `/api/proxy/heartbeat` every 1.2 s, but the CLI should not
/// cancel at the same cadence as the frontend's quick disconnect banner
/// (~3.6 s). A 20 s active window keeps heartbeat as the source of truth
/// while tolerating ordinary browser scheduling delays.
const HEARTBEAT_DEAD_AFTER: Duration = Duration::from_secs(20);
/// DisplayOnce flows render a one-time secret. Keep a separately named window
/// so those flows can tolerate a longer alt-tab into a password manager.
const HEARTBEAT_DEAD_AFTER_ROTATION: Duration = Duration::from_secs(60);
/// How often the CLI checks the last-heartbeat timestamp. 500 ms is
/// tight enough that a watchdog-triggered exit fires promptly after the
/// current timeout window expires.
const HEARTBEAT_CHECK_INTERVAL: Duration = Duration::from_millis(500);
/// When the browser heartbeat dies while a mutating proxy request is still
/// in flight, wait for that request to resolve before deciding the wizard
/// was cancelled. The upstream reqwest client has a 60s total timeout, so
/// this covers one slow in-flight create plus a small scheduling buffer.
const SOFT_FAILURE_IN_FLIGHT_GRACE: Duration = Duration::from_secs(65);
const SOFT_FAILURE_IN_FLIGHT_CHECK_INTERVAL: Duration = Duration::from_millis(25);

fn heartbeat_watchdog_dead(
    started_at: Instant,
    last_heartbeat: Option<Instant>,
    dead_after: Duration,
    now: Instant,
) -> bool {
    match last_heartbeat {
        Some(t) => now.saturating_duration_since(t) > dead_after,
        None => now.saturating_duration_since(started_at) > FIRST_HEARTBEAT_TIMEOUT,
    }
}

/// A single entry in the proxy allowlist. `path_template` supports literal
/// segments and `:param` placeholders (e.g. `/api/v1/catalog/:slug`). The
/// request path must have the same segment count and every non-placeholder
/// segment must match literally. Query strings are forwarded untouched.
///
/// `body_fields` is the whitelist of permitted top-level JSON keys in the
/// request body. An empty slice means "body must be empty". Any key not
/// in the whitelist causes a 400 — a second layer on top of CSP/CSRF so
/// a compromised wizard page can't smuggle extra fields (e.g.
/// `forward_access_token` or `identity_propagation_mode`) through to
/// `POST /keys`.
#[derive(Debug, Clone)]
struct ProxyRoute {
    method: Method,
    path_template: &'static str,
    body_fields: &'static [&'static str],
}

impl ProxyRoute {
    fn matches(&self, method: &Method, path: &str) -> bool {
        if self.method != method {
            return false;
        }
        let want: Vec<&str> = self
            .path_template
            .trim_start_matches('/')
            .split('/')
            .collect();
        let got: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        if want.len() != got.len() {
            return false;
        }
        for (w, g) in want.iter().zip(got.iter()) {
            if w.starts_with(':') {
                if g.is_empty() {
                    return false;
                }
                continue;
            }
            if w != g {
                return false;
            }
        }
        true
    }
}

fn allowlist_for(kind: FlowKind) -> Vec<ProxyRoute> {
    match kind {
        // AI-key flow: catalog read, SimpleKey create, plus OAuth and
        // device-code authorization + poll. Mirrors what the scripted
        // `nyxid service add` uses via cli/src/commands/service.rs.
        FlowKind::AiKey => vec![
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/orgs",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/runtime-config",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/catalog",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/catalog/:slug",
                body_fields: &[],
            },
            // Existing keys — used by the "copy OAuth client from" picker
            // in the needs-credentials phase so the user can reuse an
            // existing connection's encrypted client_id/secret instead of
            // re-pasting. Read-only; no write risk.
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/keys",
                body_fields: &[],
            },
            // Unified key creation. Fields are the intersection of what
            // the wizard UI actually sends (see `buildCreateBody` in
            // wizard.js) — NOT the full `CreateKeyRequest` surface. Keeps
            // privileged fields like `identity_*`, `forward_access_token`,
            // `inject_delegation_token`, and SSH flags out of reach of a
            // compromised wizard page.
            //
            // `node_id` is whitelisted because the shared React confirm
            // panel forwards the CLI's `via_node` prefill to the backend
            // on `nyxid service add --via-node …`. Without it the
            // wizard would create an unbound service, breaking node-only
            // / self-hosted setups.
            //
            // `target_org_id` is whitelisted intentionally for
            // `nyxid service add --org …` parity with the api-key wizard.
            // The CLI resolves the raw org slug/name to an org user id
            // before prefill, and the backend still revalidates the actor
            // has admin access to that owner via
            // `org_service::resolve_owner_access`.
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/keys",
                body_fields: &[
                    "service_slug",
                    "credential",
                    "label",
                    "endpoint_url",
                    "slug",
                    "auth_method",
                    "auth_key_name",
                    "openapi_spec_url",
                    "node_id",
                    "target_org_id",
                    // Per-Custom-App OAuth credentials for `credential_mode:
                    // "user"` providers (Lark / Feishu / Twitter). The wizard
                    // collects the App ID / App Secret and forwards them so
                    // the backend stores them on the new UserApiKey itself,
                    // letting each multi-connection add use its own Custom
                    // App instead of sharing a single row in
                    // `user_provider_credentials`. `copy_oauth_client_from`
                    // is the alternative shape — clone an existing key's
                    // encrypted creds rather than retransmit the secret.
                    "oauth_client_id",
                    "oauth_client_secret",
                    "copy_oauth_client_from",
                ],
            },
            // Needed to poll placeholder key status during OAuth/device-code.
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/keys/:key_id",
                body_fields: &[],
            },
            // NOTE: DELETE /api/v1/keys/:key_id is intentionally NOT in
            // the allowlist. Placeholder cleanup now routes through the
            // wizard-server-local `POST /api/proxy/abandon-placeholder`
            // endpoint, which performs a conditional GET-then-DELETE
            // server-side so a key that just flipped to `active` while
            // the user was abandoning can't be revoked accidentally.
            // OAuth app credentials (client_id, client_secret) stored on the
            // provider entry. Required up-front for providers whose
            // credential_mode is "user" or "both".
            //
            // Both GET and PUT are in the allowlist: the React OAuth sub-
            // flow reads existing credentials first to decide whether to
            // render the client ID/secret form, then writes them if the
            // user provides them. Without the GET entry, `user` and
            // `both` credential_mode providers can't be connected via
            // the Mode A wizard.
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/providers/:provider_id/credentials",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::PUT,
                path_template: "/api/v1/providers/:provider_id/credentials",
                body_fields: &["client_id", "client_secret", "label"],
            },
            // OAuth: GET returns { authorization_url }.
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/providers/:provider_id/connect/oauth",
                body_fields: &[],
            },
            // Device code: initiate returns { user_code, verification_uri,
            // state, interval }; poll returns status and/or access_token.
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/providers/:provider_id/connect/device-code/initiate",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/providers/:provider_id/connect/device-code/poll",
                body_fields: &["state"],
            },
        ],
        // API key rotation. Two routes only:
        //   GET  /api-keys/:id           — sanity-read for the confirm panel's
        //                                  display name + prefix.
        //   POST /api-keys/:id/rotate    — empty body. Backend's `rotate_key`
        //                                  takes no JSON body; the body
        //                                  validator rejects anything beyond
        //                                  `{}`.
        // No DELETE: rotation is server-atomic, there is no placeholder
        // to clean up. The `pending_keys` sniff at line ~656 only fires
        // on `POST /api/v1/keys` so it's inert here.
        FlowKind::ApiKeyRotate => vec![
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/api-keys/:key_id",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/api-keys/:key_id/rotate",
                body_fields: &[],
            },
        ],
        // Node token rotation. Same shape as ApiKeyRotate. The backend
        // returns BOTH `auth_token` and `signing_secret` in the rotate
        // response; the wizard.js display-once panel renders both rows
        // and the .txt download bundles both with the `nyxid node rekey
        // ...` template line.
        FlowKind::NodeRotateToken => vec![
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/nodes/:node_id",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/nodes/:node_id/rotate-token",
                body_fields: &[],
            },
        ],
        // Node registration-token creation (v3.1). One route: POST with
        // just the node `name`. Body allowlist is tight — no metadata,
        // no target_org_id, no TTL override. The response carries the
        // one-time `token` (nyx_nreg_...) which the wizard renders in
        // the DisplayOnce panel; the browser then posts back only
        // `{ acknowledged, token_id }` to `/api/proxy/complete`.
        FlowKind::NodeRegisterToken => vec![ProxyRoute {
            method: Method::POST,
            path_template: "/api/v1/nodes/register-token",
            body_fields: &["name"],
        }],
        // API key creation (v3.1). Fields mirror what the wizard's
        // scope-picker panel can emit — not the full
        // `CreateApiKeyRequest` surface. Keeps privileged extras off
        // the wire even if the wizard page were compromised. Extra
        // reads: `/orgs` for the owner picker, `/keys` and
        // `/nodes` to populate the scope multi-selects lazily (only
        // fetched when the user picks "Select specific").
        FlowKind::ApiKeyCreate => vec![
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/orgs",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/keys",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/nodes",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/api-keys",
                body_fields: &[
                    "name",
                    "scopes",
                    "expires_at",
                    "never_expires",
                    "allowed_service_ids",
                    "allowed_node_ids",
                    "allow_all_services",
                    "allow_auto_connected_services",
                    "allow_all_nodes",
                    "rate_limit_per_second",
                    "rate_limit_burst",
                    "platform",
                    "callback_url",
                    "target_org_id",
                ],
            },
        ],
        // Service account creation (v3.2, issue #506). Body allowlist
        // mirrors `CreateServiceAccountRequest` in
        // `backend/src/handlers/admin_service_accounts.rs`. `/orgs`
        // GET feeds the owner picker; service-account create is
        // admin-only at the backend so the wizard renders the form
        // at all only for users who pass that gate.
        FlowKind::ServiceAccountCreate => vec![
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/users/me",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/options/service-scope",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/orgs",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/admin/service-accounts",
                body_fields: &[
                    "name",
                    "allowed_scopes",
                    "description",
                    "rate_limit_override",
                    "role_ids",
                    "target_org_id",
                ],
            },
        ],
        // Service account secret rotation. Two routes: a sanity GET
        // for the confirm-panel display name + the rotate-secret POST.
        // Empty body — the rotate handler takes no JSON.
        FlowKind::ServiceAccountRotateSecret => vec![
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/admin/service-accounts/:sa_id",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/admin/service-accounts/:sa_id/rotate-secret",
                body_fields: &[],
            },
        ],
        // Developer app creation (confidential clients only — public
        // clients have no client_secret and never enter the wizard).
        // Body allowlist matches `CreateDeveloperOAuthClientRequest`.
        // `client_type` is kept on the allowlist so the panel can
        // assert "confidential", but `enforce_proxy_body_constraints`
        // also rejects any value other than "confidential" for this
        // kind — closing the defense-in-depth gap where a tampered
        // page could downgrade to "public" and silently dodge
        // DisplayOnce while still landing the create. The backend's
        // default for missing `client_type` is "public", so we must
        // send the field rather than omitting it.
        FlowKind::DeveloperAppCreate => vec![
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/orgs",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/developer/oauth-clients",
                body_fields: &[
                    "name",
                    "redirect_uris",
                    "client_type",
                    "allowed_scopes",
                    "delegation_scopes",
                    "broker_capability_enabled",
                    "default_service_catalog_slugs",
                    "target_org_id",
                ],
            },
        ],
        // Developer app secret rotation.
        FlowKind::DeveloperAppRotateSecret => vec![
            ProxyRoute {
                method: Method::GET,
                path_template: "/api/v1/developer/oauth-clients/:client_id",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/developer/oauth-clients/:client_id/rotate-secret",
                body_fields: &[],
            },
        ],
        // MFA TOTP enrollment. The wizard runs both halves of the
        // flow in one tab: `/auth/mfa/setup` mints the secret + QR
        // (which never leave the browser), then `/auth/mfa/confirm`
        // takes the user-typed TOTP code and reveals the recovery
        // codes for DisplayOnce. The CLI proxies both calls; only
        // the non-secret factor_id round-trips back via the ack.
        // The MFA routes are nested under `/auth` in
        // `backend/src/routes.rs` (see line 63: `.nest("/mfa",
        // mfa_routes)` inside `auth_routes`), hence the path prefix.
        FlowKind::MfaSetup => vec![
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/auth/mfa/setup",
                body_fields: &[],
            },
            ProxyRoute {
                method: Method::POST,
                path_template: "/api/v1/auth/mfa/confirm",
                body_fields: &["code"],
            },
        ],
    }
}

#[derive(Clone)]
struct ServerState {
    csrf_token: Arc<String>,
    done_tx: Arc<tokio::sync::Mutex<Option<oneshot::Sender<WizardOutcome>>>>,
    shutdown: Arc<Notify>,
    started_at: Instant,
    last_heartbeat: Arc<tokio::sync::Mutex<Option<Instant>>>,
    proxy: Arc<ProxyContext>,
    allowlist: Arc<Vec<ProxyRoute>>,
    upstream: ReqwestClient,
    flow: FlowKind,
    /// Current access token. Starts as `proxy.access_token`, but gets
    /// replaced in-place when the backend returns 401 and we refresh
    /// via the saved refresh_token (mirrors ApiClient::try_refresh_token
    /// in cli/src/api.rs). Held under a Mutex so concurrent 401s from
    /// parallel proxy requests don't race the /auth/refresh call.
    access_token: Arc<tokio::sync::Mutex<String>>,
    /// Count of in-flight mutating proxy requests (POST/PUT/PATCH/DELETE).
    /// Incremented when we enter the proxy handler for a mutator, decremented
    /// when the upstream response resolves. `handle_cancel_unload` refuses
    /// to shut the server down while this is non-zero, closing the
    /// tab-close-mid-POST race Codex flagged.
    in_flight_mutations: Arc<std::sync::atomic::AtomicUsize>,
    /// Ephemeral TCP port bound on 127.0.0.1. Used to verify the
    /// `Origin` and `Host` headers match *this* server exactly, so
    /// another local process on a different port can't bounce through
    /// our proxy even if it passes CSRF.
    bound_port: u16,
    /// IDs of placeholder keys that the proxy has observed transitioning
    /// into `pending_auth` status. Populated by sniffing successful
    /// `POST /api/v1/keys` responses; drained on shutdown so abandoned
    /// OAuth / device-code attempts don't leave stale rows even when
    /// the browser never got a chance to fire a cleanup request
    /// (e.g. tab closed while POST /keys was still in flight).
    pending_keys: Arc<tokio::sync::Mutex<HashSet<String>>>,
    /// Snapshot of the most recent successful AiKey create response
    /// (`POST /api/v1/keys` returning `status: "active"`). Captured by
    /// the proxy sniff and consumed by the soft-failure branches of the
    /// outcome select so a tab-close that beats `/api/proxy/complete`
    /// reports the actual created service instead of a misleading
    /// "wizard cancelled" (#601). Only populated for `FlowKind::AiKey`;
    /// other flows still require the explicit ack so display-once
    /// secrets are not accidentally surfaced.
    completed_ai_key: Arc<tokio::sync::Mutex<Option<serde_json::Value>>>,
    /// JSON-serialized prefill for the flow. Baked into
    /// `window.__WIZARD_BOOTSTRAP__.prefill` so the React bundle can
    /// render the right confirm panel with the right values on mount.
    /// Matches the shape of the per-kind TypeScript `*Prefill`
    /// interfaces in `frontend/src/pages/cli-pair/types.ts`.
    prefill: Arc<serde_json::Value>,
}

/// Mint a 32-byte random CSRF token, hex-encoded.
fn mint_csrf() -> String {
    let mut buf = [0u8; 32];
    rand_core::OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

/// Constant-time compare of the CSRF header against the minted token.
fn csrf_ok(headers: &HeaderMap, expected: &str) -> bool {
    let provided = match headers.get("x-wizard-csrf") {
        Some(v) => v.as_bytes(),
        None => return false,
    };
    constant_time_eq::constant_time_eq(provided, expected.as_bytes())
}

/// Strict CSP template. The nonce placeholder is substituted per
/// request so the inline `<script>` / `<style>` tags emitted by the
/// Vite single-file bundle (and the bootstrap `<script>` injected at
/// serve time) are allowed, while any script the wizard page might
/// try to inject without a nonce is still blocked.
///
/// `strict-dynamic` means "a nonce-trusted script can load further
/// scripts without them needing their own nonce". Vite's bundle runs
/// a single module script that lazily creates child modules; without
/// strict-dynamic we'd need a nonce on every transitively-loaded
/// chunk, which is impractical for a React app.
const CSP_TEMPLATE: &str = "default-src 'none'; \
     script-src 'self' 'nonce-{NONCE}' 'strict-dynamic'; \
     style-src 'self' 'nonce-{NONCE}' 'unsafe-hashes'; \
     img-src 'self' data:; \
     connect-src 'self'; \
     font-src 'self' data:; \
     form-action 'none'; \
     frame-ancestors 'none'; \
     base-uri 'none'";

fn base_security_headers_with_nonce(nonce: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    let csp = CSP_TEMPLATE.replace("{NONCE}", nonce);
    h.insert(
        "content-security-policy",
        HeaderValue::from_str(&csp).unwrap_or(HeaderValue::from_static("")),
    );
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h
}

/// Legacy non-nonce headers for non-index responses (JSON APIs, etc.)
/// where CSP doesn't apply but the other hardening still does.
fn base_security_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h
}

/// Build a proxy-error response whose body matches the shared frontend
/// `ApiErrorResponse` shape (`error` + `error_code` + `message`). The
/// shared `apiClient` parser at `frontend/src/lib/api-client.ts` reads
/// `message` into `ApiError.message`; without it, `ApiError.message`
/// is empty and the wizard confirm panels' catch blocks silently set
/// an empty error string, so no UI message is shown to the user on
/// upstream failures (NyxID#711).
///
/// `detail` is preserved for debugging but is not what the user sees;
/// the user-facing copy lives in `message`.
fn proxy_error_response(
    status: StatusCode,
    error: &str,
    message: &str,
    detail: String,
) -> Response {
    let body = json!({
        "error": error,
        "error_code": -1,
        "message": message,
        "detail": detail,
    })
    .to_string();
    let mut h = base_security_headers();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    (status, h, body).into_response()
}

/// Mint a 128-bit random nonce, base64url-encoded. Used once per
/// serve_index response to authorize the bundle's inline script +
/// style + bootstrap script tags under the strict CSP.
fn mint_nonce() -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut buf = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

async fn serve_index(State(state): State<ServerState>) -> Response {
    let raw = match Assets::get("index.html") {
        Some(a) => a,
        None => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "index.html missing").into_response();
        }
    };
    let flow_name = state.flow.slug();
    let html_raw = std::str::from_utf8(raw.data.as_ref()).unwrap_or("");

    // Per-request CSP nonce — authorizes the single Vite-bundled
    // `<script type="module">`, any inline `<style>` tags emitted by
    // the single-file plugin, and the bootstrap script we inject
    // below.
    let nonce = mint_nonce();

    // Annotate every inline `<script>` / `<style>` tag with the
    // nonce so CSP accepts them. Mode A's bundle is built
    // deterministically by `frontend/vite.wizard.config.ts`; observed
    // shapes are `<script type="module" crossorigin>...</script>`
    // and `<style rel="stylesheet" crossorigin>...</style>` (the
    // `rel` + `crossorigin` attributes come from Vite's own
    // single-file inlining). Both with-attributes and without
    // forms need the nonce so the CSP `script-src` /
    // `style-src 'nonce-…'` tokens match.
    let annotated = html_raw
        .replace("<script ", &format!("<script nonce=\"{nonce}\" "))
        .replace("<script>", &format!("<script nonce=\"{nonce}\">"))
        .replace("<style ", &format!("<style nonce=\"{nonce}\" "))
        .replace("<style>", &format!("<style nonce=\"{nonce}\">"));

    // Bootstrap payload — flow name, CSRF token, backend base URL,
    // and per-flow prefill are baked into `window.__WIZARD_BOOTSTRAP__`
    // so the React bundle can render the right panel on mount.
    // base_url_root is the NyxID origin (e.g. https://nyx-api...).
    // It's not secret — the user already knows what backend they
    // logged into — and the browser needs it. We do NOT expose the
    // bearer token here; that stays in CLI process memory and is
    // attached to proxied requests server-side.
    let bootstrap_json = serde_json::json!({
        "flow": flow_name,
        "csrf": state.csrf_token.as_str(),
        "baseUrl": state.proxy.base_url_root,
        "context": "local",
        "prefill": state.prefill.as_ref(),
    });
    // HTML-safe JSON embedding. We splice the JSON directly into an
    // inline `<script>` as an object literal, so any prefill field
    // containing `</script>` or similar HTML-special characters would
    // terminate the tag before JSON.stringify even matters — a stored-
    // XSS primitive against the user's own browser, executable against
    // `/api/proxy/*` with their bearer token.
    //
    // Fix: replace the four HTML-significant characters (`<`, `>`, `&`)
    // plus the JS line-terminator characters (U+2028, U+2029, which
    // break a JS string literal but not a JSON one) with their
    // `\uXXXX` equivalents. These are valid inside a JS string literal
    // *and* inside a JSON string, so the payload round-trips.
    //
    // Ref: https://owasp.org/www-community/attacks/xss/ "Script Tag
    // Break", https://github.com/yahoo/serialize-javascript.
    let bootstrap_safe = bootstrap_json
        .to_string()
        .replace('<', r"\u003c")
        .replace('>', r"\u003e")
        .replace('&', r"\u0026")
        .replace('\u{2028}', r"\u2028")
        .replace('\u{2029}', r"\u2029");
    let bootstrap_script = format!(
        "<script nonce=\"{nonce}\">window.__WIZARD_BOOTSTRAP__ = {bootstrap_safe};</script>",
    );

    // Inject the bootstrap BEFORE the main module script so
    // `window.__WIZARD_BOOTSTRAP__` is defined by the time the
    // React entry reads it.
    let html = if let Some(idx) = annotated.find("<script nonce=") {
        let (before, after) = annotated.split_at(idx);
        format!("{before}{bootstrap_script}{after}")
    } else {
        // No script tag found — the bundle is malformed or the
        // injection pattern drifted. Fall back to appending to head
        // rather than returning an error so the user at least sees
        // something; the NoBootstrapFallback in wizard-entry.tsx
        // surfaces the problem.
        annotated.replace("</head>", &format!("{bootstrap_script}</head>"))
    };

    let mut headers = base_security_headers_with_nonce(&nonce);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    (StatusCode::OK, headers, html).into_response()
}

fn asset_content_type(name: &str) -> &'static str {
    if name.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if name.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if name.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if name.ends_with(".svg") {
        "image/svg+xml"
    } else if name.ends_with(".ico") {
        "image/x-icon"
    } else if name.ends_with(".woff2") {
        "font/woff2"
    } else if name.ends_with(".woff") {
        "font/woff"
    } else {
        "application/octet-stream"
    }
}

fn embedded_asset_response(name: &str) -> Response {
    // Block path traversal but allow subdirectories (e.g. fonts/x.woff2).
    if name.split('/').any(|seg| seg == ".." || seg.is_empty()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let asset = match Assets::get(name) {
        Some(a) => a,
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let mut headers = base_security_headers();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(asset_content_type(name)),
    );
    (StatusCode::OK, headers, asset.data.into_owned()).into_response()
}

async fn serve_asset(axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    embedded_asset_response(&name)
}

/// Brand assets the wizard shell requests from the *root* path rather
/// than `/assets/`: the `<link rel="icon">` pair and both `NyxidLogo`
/// theme variants. The handlers are stateless, so this stays generic
/// over the app state and merges into `run_flow`'s router — one route
/// table, which tests drive directly instead of restating it.
fn brand_asset_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/nyxid-wordmark.svg",
            get(|| async { embedded_asset_response("nyxid-wordmark.svg") }),
        )
        // Responsive SVG app icon for the wizard's `<link rel="icon">`.
        // Scales for any DPR and inherits the SVG's own light/dark
        // behavior. Matches the dashboard's favicon (NyxID#706 follow-up).
        .route(
            "/nyxid-app-icon.svg",
            get(|| async { embedded_asset_response("nyxid-app-icon.svg") }),
        )
        // `NyxidLogo` in the wizard shell picks the variant by resolved
        // theme, so both must exist or the header logo 404s on one theme.
        .route(
            "/nyxid-coloured-logo.svg",
            get(|| async { embedded_asset_response("nyxid-coloured-logo.svg") }),
        )
        .route(
            "/nyxid-coloured-logo-dark.svg",
            get(|| async { embedded_asset_response("nyxid-coloured-logo-dark.svg") }),
        )
        // `NyxidIcon` on the shared "NyxID managed" OAuth-app card.
        .route(
            "/nyxid-coloured-icon.svg",
            get(|| async { embedded_asset_response("nyxid-coloured-icon.svg") }),
        )
        .route(
            "/favicon.ico",
            get(|| async { embedded_asset_response("favicon.ico") }),
        )
}

/// Validate the `Origin` header. When present it must point at *this*
/// server's exact loopback origin — not just any `127.0.0.1:*`. A
/// compromised neighbouring local process on a different port should
/// not pass the check.
///
/// Browsers frequently omit `Origin` on *same-origin GET* requests even when
/// custom headers are present (the main CSRF-defence path is the X-Wizard-CSRF
/// header, which browsers send faithfully). So we accept missing Origin on
/// GETs. On mutating methods we still require Origin + CSRF.
fn origin_matches(headers: &HeaderMap, port: u16) -> Option<bool> {
    headers.get(header::ORIGIN).map(|v| {
        let s = v.to_str().unwrap_or("");
        s == format!("http://127.0.0.1:{port}") || s == format!("http://localhost:{port}")
    })
}

/// Strict origin check for mutators: must be present AND match this port.
fn check_origin_strict(headers: &HeaderMap, port: u16) -> bool {
    origin_matches(headers, port).unwrap_or(false)
}

/// Relaxed origin check for reads: absent → allow, present → must match.
fn check_origin_relaxed(headers: &HeaderMap, port: u16) -> bool {
    origin_matches(headers, port).unwrap_or(true)
}

/// Every HTTP/1.1 browser request carries a `Host` header. Reject if
/// missing or not pointing at our exact bound port. Complements the
/// Origin check as a second layer against DNS-rebind attacks that
/// might pass Origin by forging the referring page.
fn check_host_exact(headers: &HeaderMap, port: u16) -> bool {
    let host = match headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        Some(h) => h,
        None => return false,
    };
    host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
}

/// Combined Origin + Host check for mutating endpoints. Both must
/// match *this* server's exact loopback origin.
fn check_caller_strict(headers: &HeaderMap, port: u16) -> bool {
    check_origin_strict(headers, port) && check_host_exact(headers, port)
}

/// Combined check for read-only endpoints. Host is always required
/// and must match; Origin is optional (browsers omit on same-origin
/// GET) but when present must match.
fn check_caller_relaxed(headers: &HeaderMap, port: u16) -> bool {
    check_origin_relaxed(headers, port) && check_host_exact(headers, port)
}

/// `POST /api/proxy/complete` — browser tells the CLI the user has
/// acknowledged the wizard's terminal step.
///
/// Body parsing dispatches on `state.flow`:
///   - `AiKey`: keep the historical untyped `Value` shape. Only fields
///     in the printer's allowlist (`slug`/`label`/`proxy_url`) are read
///     downstream; nothing here is secret-shaped.
///   - `ApiKeyRotate`/`NodeRotateToken`: parse into the typed
///     `RotationAckPayload` (with `deny_unknown_fields`). A buggy or
///     compromised wizard page that tries to slip `full_key` /
///     `auth_token` / `signing_secret` into the body is rejected with
///     400 BEFORE it reaches CLI process memory at all. The struct's
///     `Debug` impl can also only print fields it holds, so a future
///     `tracing::debug!` of the outcome stays safe.
async fn handle_complete(
    State(state): State<ServerState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !check_caller_strict(&headers, state.bound_port) {
        return (StatusCode::FORBIDDEN, "bad origin/host").into_response();
    }
    if !csrf_ok(&headers, &state.csrf_token) {
        return (StatusCode::FORBIDDEN, "bad csrf").into_response();
    }

    let outcome = match state.flow {
        FlowKind::AiKey => {
            // Empty body is allowed (legacy: callers sometimes posted no
            // body); fall back to Value::Null so `print_wizard_summary`
            // sees no slug and prints the generic "Wizard completed" line.
            let value: Value = if body.is_empty() {
                Value::Null
            } else {
                match serde_json::from_slice(&body) {
                    Ok(v) => v,
                    Err(e) => {
                        return (
                            StatusCode::BAD_REQUEST,
                            format!("complete: invalid JSON body: {e}"),
                        )
                            .into_response();
                    }
                }
            };
            WizardOutcome::AiKeyCompleted(value)
        }
        FlowKind::ApiKeyRotate
        | FlowKind::NodeRotateToken
        | FlowKind::ServiceAccountRotateSecret
        | FlowKind::DeveloperAppRotateSecret => {
            let payload: RotationAckPayload = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(e) => {
                    // `deny_unknown_fields` surfaces here as a serde
                    // error mentioning the offending field. We
                    // INTENTIONALLY include the serde error message in
                    // the response (it names the unknown field, never
                    // its value) so a developer debugging a wizard.js
                    // bug sees what got rejected. We do NOT echo the
                    // body bytes themselves.
                    return (
                        StatusCode::BAD_REQUEST,
                        format!("complete: invalid rotation ack payload: {e}"),
                    )
                        .into_response();
                }
            };
            // Sanity-pin: the resource_id the browser sent must be a
            // bounded UUID-ish string. Cheap defense against a buggy
            // page sending a giant string we'd then format into the
            // terminal summary.
            if payload.resource_id.is_empty()
                || payload.resource_id.len() > 64
                || !is_uuid_like(&payload.resource_id)
            {
                return (StatusCode::BAD_REQUEST, "complete: bad resource_id").into_response();
            }
            // `acknowledged: true` is required — refusing `false` makes
            // the field load-bearing instead of cosmetic. The browser
            // posts true on ack-button click; a malformed/buggy page
            // posting `false` (or omitting the field, which serde
            // rejects via `deny_unknown_fields` semantics for missing
            // required fields) gets a 400 here.
            if !payload.acknowledged {
                return (
                    StatusCode::BAD_REQUEST,
                    "complete: acknowledged must be true",
                )
                    .into_response();
            }
            WizardOutcome::RotationAcknowledged(payload)
        }
        FlowKind::NodeRegisterToken => {
            let payload: NodeRegisterAckPayload = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        format!("complete: invalid node-register ack payload: {e}"),
                    )
                        .into_response();
                }
            };
            if payload.token_id.is_empty()
                || payload.token_id.len() > 64
                || !is_uuid_like(&payload.token_id)
            {
                return (StatusCode::BAD_REQUEST, "complete: bad token_id").into_response();
            }
            if !payload.acknowledged {
                return (
                    StatusCode::BAD_REQUEST,
                    "complete: acknowledged must be true",
                )
                    .into_response();
            }
            WizardOutcome::NodeRegisterAcknowledged(payload)
        }
        FlowKind::ApiKeyCreate => {
            let payload: ApiKeyCreateAckPayload = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        format!("complete: invalid api-key-create ack payload: {e}"),
                    )
                        .into_response();
                }
            };
            if payload.api_key_id.is_empty()
                || payload.api_key_id.len() > 64
                || !is_uuid_like(&payload.api_key_id)
            {
                return (StatusCode::BAD_REQUEST, "complete: bad api_key_id").into_response();
            }
            if !payload.acknowledged {
                return (
                    StatusCode::BAD_REQUEST,
                    "complete: acknowledged must be true",
                )
                    .into_response();
            }
            WizardOutcome::ApiKeyCreateAcknowledged(payload)
        }
        FlowKind::ServiceAccountCreate => {
            let payload: ServiceAccountCreateAckPayload = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        format!("complete: invalid service-account-create ack payload: {e}"),
                    )
                        .into_response();
                }
            };
            if payload.service_account_id.is_empty()
                || payload.service_account_id.len() > 64
                || !is_uuid_like(&payload.service_account_id)
            {
                return (StatusCode::BAD_REQUEST, "complete: bad service_account_id")
                    .into_response();
            }
            if !payload.acknowledged {
                return (
                    StatusCode::BAD_REQUEST,
                    "complete: acknowledged must be true",
                )
                    .into_response();
            }
            WizardOutcome::ServiceAccountCreateAcknowledged(payload)
        }
        FlowKind::DeveloperAppCreate => {
            let payload: DeveloperAppCreateAckPayload = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        format!("complete: invalid developer-app-create ack payload: {e}"),
                    )
                        .into_response();
                }
            };
            if payload.developer_app_id.is_empty()
                || payload.developer_app_id.len() > 64
                || !is_uuid_like(&payload.developer_app_id)
            {
                return (StatusCode::BAD_REQUEST, "complete: bad developer_app_id").into_response();
            }
            if !payload.acknowledged {
                return (
                    StatusCode::BAD_REQUEST,
                    "complete: acknowledged must be true",
                )
                    .into_response();
            }
            WizardOutcome::DeveloperAppCreateAcknowledged(payload)
        }
        FlowKind::MfaSetup => {
            let payload: MfaSetupAckPayload = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        format!("complete: invalid mfa-setup ack payload: {e}"),
                    )
                        .into_response();
                }
            };
            if payload.factor_id.is_empty()
                || payload.factor_id.len() > 64
                || !is_uuid_like(&payload.factor_id)
            {
                return (StatusCode::BAD_REQUEST, "complete: bad factor_id").into_response();
            }
            if !payload.acknowledged {
                return (
                    StatusCode::BAD_REQUEST,
                    "complete: acknowledged must be true",
                )
                    .into_response();
            }
            WizardOutcome::MfaSetupAcknowledged(payload)
        }
    };
    signal_and_shutdown(state, outcome).await;
    (StatusCode::NO_CONTENT, base_security_headers()).into_response()
}

async fn handle_cancel(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if !check_caller_strict(&headers, state.bound_port) {
        return (StatusCode::FORBIDDEN, "bad origin/host").into_response();
    }
    if !csrf_ok(&headers, &state.csrf_token) {
        return (StatusCode::FORBIDDEN, "bad csrf").into_response();
    }
    signal_and_shutdown(state, WizardOutcome::Cancelled).await;
    (StatusCode::NO_CONTENT, base_security_headers()).into_response()
}

/// `navigator.sendBeacon` can't set custom headers, so the unload path is
/// treated as a soft cancel guarded only by Origin + short age. This is
/// intentionally weaker than the button-click cancel.
async fn handle_cancel_unload(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if !check_caller_strict(&headers, state.bound_port) {
        return (StatusCode::FORBIDDEN, "bad origin/host").into_response();
    }
    if state.started_at.elapsed() > WIZARD_MAX_DURATION {
        return (StatusCode::GONE, "too old").into_response();
    }
    // Don't kill the server if a mutating upstream request is currently in
    // flight. sendBeacon fires at tab-unload but an already-dispatched POST
    // to the backend will still complete server-side regardless of what we
    // do here; exiting the CLI with "cancelled" in that window creates an
    // orphan. Swallow the unload and let the in-flight request resolve
    // normally — the heartbeat watchdog will catch a truly dead tab.
    if state
        .in_flight_mutations
        .load(std::sync::atomic::Ordering::Acquire)
        > 0
    {
        return (StatusCode::CONFLICT, "busy").into_response();
    }
    signal_and_shutdown(state, WizardOutcome::Cancelled).await;
    (StatusCode::NO_CONTENT, base_security_headers()).into_response()
}

async fn handle_heartbeat(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    if !check_caller_strict(&headers, state.bound_port) {
        return (StatusCode::FORBIDDEN, "bad origin/host").into_response();
    }
    if !csrf_ok(&headers, &state.csrf_token) {
        return (StatusCode::FORBIDDEN, "bad csrf").into_response();
    }
    *state.last_heartbeat.lock().await = Some(Instant::now());
    (StatusCode::NO_CONTENT, base_security_headers()).into_response()
}

async fn handle_status(State(state): State<ServerState>, headers: HeaderMap) -> Response {
    // GET: Origin may be omitted by the browser on same-origin requests.
    if !check_caller_relaxed(&headers, state.bound_port) {
        return (StatusCode::FORBIDDEN, "bad origin/host").into_response();
    }
    let body = json!({
        "state": "running",
        "uptime_s": state.started_at.elapsed().as_secs(),
    });
    let mut h = base_security_headers();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    (StatusCode::OK, h, body.to_string()).into_response()
}

/// Outcome of inspecting a successful proxy response for /api/v1/keys
/// lifecycle signals. Pure so it can be unit-tested without spinning up
/// the full proxy.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KeysResponseSignal {
    /// `POST /keys` returned a placeholder waiting on OAuth/device-code.
    /// Caller should track `id` for cleanup if abandoned.
    PendingPlaceholder { id: String },
    /// `POST /keys` returned an active service. For AiKey flow only,
    /// caller should snapshot the full response body as the implicit
    /// completion ack so a tab-close racing `/api/proxy/complete`
    /// does not surface as a false "wizard cancelled" outcome (#601).
    ActiveCreated { id: String },
    /// `GET /keys/:id` returned a non-pending status. Caller should
    /// remove `id` from the pending-cleanup tracker.
    NoLongerPending { id: String },
    /// Not a keys lifecycle signal we care about.
    None,
}

pub(crate) fn classify_keys_response(
    method: &Method,
    backend_path: &str,
    body: &serde_json::Value,
) -> KeysResponseSignal {
    let id = body.get("id").and_then(|x| x.as_str());
    let status = body.get("status").and_then(|x| x.as_str());

    if *method == Method::POST && backend_path == "/api/v1/keys" {
        match (id, status) {
            (Some(id), Some("pending_auth")) => {
                return KeysResponseSignal::PendingPlaceholder { id: id.to_string() };
            }
            (Some(id), Some("active")) => {
                return KeysResponseSignal::ActiveCreated { id: id.to_string() };
            }
            _ => {}
        }
    } else if *method == Method::GET
        && backend_path.starts_with("/api/v1/keys/")
        && !backend_path.contains("/bindings")
        && let (Some(id), Some(s)) = (id, status)
        && s != "pending_auth"
    {
        return KeysResponseSignal::NoLongerPending { id: id.to_string() };
    }

    KeysResponseSignal::None
}

/// Per-flow VALUE constraints applied to a proxy request body AFTER
/// the field-presence allowlist accepts it. Returns `Some(Response)`
/// when the body fails a flow-specific value pin (caller forwards
/// the rejection upstream) or `None` when the body passes.
///
/// Currently the only constraint pins
/// `client_type == "confidential"` for `developer-app-create`. The
/// rest of the body shape is governed by the field allowlist
/// (`allowlist_for`) and per-handler typed acks. Keep additions here
/// narrow — value pins are easy to drift; prefer rejecting fields
/// from the allowlist whenever feasible.
///
/// Returns `Option` rather than `Result` so the large
/// `axum::Response` doesn't end up in the `Err` variant — clippy's
/// `result_large_err` flags that shape and a `Result<(), Response>`
/// adds no useful information over `Option<Response>` here.
fn enforce_proxy_body_constraints(
    flow: FlowKind,
    method: &Method,
    backend_path: &str,
    parsed: &Value,
) -> Option<Response> {
    if matches!(flow, FlowKind::DeveloperAppCreate)
        && method == Method::POST
        && backend_path == "/api/v1/developer/oauth-clients"
    {
        let ct = parsed
            .get("client_type")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if ct != "confidential" {
            return Some(
                (
                    StatusCode::BAD_REQUEST,
                    "proxy: developer-app-create wizard only mints confidential clients",
                )
                    .into_response(),
            );
        }
    }
    None
}

/// Proxy handler. The browser hits `/api/proxy/api/v1/...`; we strip the
/// `/api/proxy` prefix, check the allowlist, attach the bearer token, and
/// forward to the NyxID backend. The response body + content-type are
/// returned to the browser. Other response headers (set-cookie, auth
/// hints) are deliberately not forwarded.
async fn handle_proxy(State(state): State<ServerState>, req: Request<Body>) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let headers = req.headers().clone();

    // Per-method origin enforcement: browsers omit Origin on same-origin GET
    // so we relax for reads. Mutations keep the strict check as a second
    // layer on top of CSRF. Host is always required and must match exactly.
    let caller_ok = if matches!(method, Method::GET | Method::HEAD) {
        check_caller_relaxed(&headers, state.bound_port)
    } else {
        check_caller_strict(&headers, state.bound_port)
    };
    if !caller_ok {
        return (StatusCode::FORBIDDEN, "bad origin/host").into_response();
    }
    if !csrf_ok(&headers, &state.csrf_token) {
        return (StatusCode::FORBIDDEN, "bad csrf").into_response();
    }

    // Strip `/api/proxy` to get the backend-relative path.
    let full_path = uri.path();
    let Some(backend_path) = full_path.strip_prefix("/api/proxy") else {
        return (StatusCode::NOT_FOUND, "not a proxy path").into_response();
    };
    if backend_path.is_empty() {
        return (StatusCode::NOT_FOUND, "empty proxy path").into_response();
    }

    // Allowlist check. Resolve the matching route so we can apply its
    // body-field whitelist below.
    let route = match state
        .allowlist
        .iter()
        .find(|r| r.matches(&method, backend_path))
    {
        Some(r) => r.clone(),
        None => {
            return (
                StatusCode::FORBIDDEN,
                format!("proxy: {} {} not allowed", method, backend_path),
            )
                .into_response();
        }
    };

    // Build the upstream URL. `base_url_root` has no trailing slash.
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let upstream_url = format!("{}{}{}", state.proxy.base_url_root, backend_path, query);

    // Forward the body verbatim (M2 only has GETs so body is usually empty,
    // but the plumbing is generic).
    let body_bytes = match axum::body::to_bytes(req.into_body(), 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("reading request body: {e}"),
            )
                .into_response();
        }
    };

    // Per-route body whitelist. Defense-in-depth: CSP + CSRF already block
    // cross-origin callers, but if the wizard page itself were
    // compromised we don't want it smuggling extra JSON keys into
    // privileged endpoints (e.g. `target_org_id` on `POST /keys`). Body
    // must be empty or a JSON object whose keys are all in `body_fields`.
    if !body_bytes.is_empty() {
        let parsed: Value = match serde_json::from_slice(&body_bytes) {
            Ok(v) => v,
            Err(_) => {
                return (StatusCode::BAD_REQUEST, "body is not valid JSON").into_response();
            }
        };
        match parsed {
            Value::Object(ref obj) => {
                if route.body_fields.is_empty() && !obj.is_empty() {
                    return (
                        StatusCode::BAD_REQUEST,
                        format!("proxy: {method} {backend_path} does not accept a body"),
                    )
                        .into_response();
                }
                for key in obj.keys() {
                    if !route.body_fields.contains(&key.as_str()) {
                        return (
                            StatusCode::BAD_REQUEST,
                            format!("proxy: unexpected field '{key}' for {method} {backend_path}"),
                        )
                            .into_response();
                    }
                }
            }
            _ => {
                return (StatusCode::BAD_REQUEST, "body must be a JSON object").into_response();
            }
        }
        // Per-flow VALUE constraints, layered on top of the
        // field-presence allowlist above. Today only the
        // developer-app-create flow needs this — the panel always
        // sends `client_type: "confidential"` (mirroring the CLI gate
        // in `commands/developer_app.rs::Create`), so the proxy
        // pins the value here. Without this check, a tampered wizard
        // page could send `client_type: "public"` and silently dodge
        // the DisplayOnce step while still landing the create.
        if let Some(resp) =
            enforce_proxy_body_constraints(state.flow, &method, backend_path, &parsed)
        {
            return resp;
        }
    }

    // Track in-flight mutating requests so handle_cancel_unload can refuse
    // to shut the server down while a POST/PUT/PATCH/DELETE is mid-flight.
    let is_mutator = matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    struct InFlightGuard(Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for InFlightGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::Release);
        }
    }
    let _guard = if is_mutator {
        state
            .in_flight_mutations
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Some(InFlightGuard(state.in_flight_mutations.clone()))
    } else {
        None
    };

    // Small helper so we can rebuild the upstream request with a fresh
    // token on 401 retry. Closure captures the shared pieces (method,
    // URL, CT header, body) and just takes the bearer.
    let ct_hdr = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let body_vec = if body_bytes.is_empty() {
        None
    } else {
        Some(body_bytes.to_vec())
    };
    let build_req = |token: &str| -> reqwest::RequestBuilder {
        let mut r = state
            .upstream
            .request(method.clone(), &upstream_url)
            .bearer_auth(token);
        if let Some(ct) = ct_hdr.as_deref() {
            r = r.header(header::CONTENT_TYPE, ct);
        }
        if let Some(b) = body_vec.as_ref() {
            r = r.body(b.clone());
        }
        r
    };

    let current_token = { state.access_token.lock().await.clone() };
    let first_resp = match build_req(&current_token).send().await {
        Ok(r) => r,
        Err(e) => {
            // Distinguish timeout (504) from connection failure (502) so the
            // wizard panel can show an actionable, retry-friendly message
            // instead of bouncing the user back to an idle form (#711).
            let (status, error, message, user_line) = if e.is_timeout() {
                (
                    StatusCode::GATEWAY_TIMEOUT,
                    "upstream_timeout",
                    "The request to NyxID timed out. No changes were made — check that the NyxID backend is reachable, then try again.",
                    "request to NyxID backend timed out",
                )
            } else {
                (
                    StatusCode::BAD_GATEWAY,
                    "upstream_unreachable",
                    "Couldn't reach the NyxID backend. No changes were made — check your network and try again.",
                    "couldn't reach the NyxID backend",
                )
            };
            // Surface a user-readable line on stderr so the operator sees
            // the same situation in the terminal that the wizard banner
            // shows in the browser. Keep the diagnostic line so support
            // logs still capture the underlying transport error.
            eprintln!("⚠ wizard: {user_line} ({method} {backend_path})");
            eprintln!("   retry from the wizard tab, or press Ctrl-C to cancel");
            eprintln!("   detail: {e}");
            return proxy_error_response(status, error, message, e.to_string());
        }
    };

    // 401 → refresh access token via the saved refresh_token and retry
    // once. Mirrors ApiClient::try_refresh_token + retry pattern in
    // cli/src/api.rs::{get,post,put,patch,delete_empty}. Skipping refresh
    // (or on refresh failure) falls through to the original 401 so the
    // browser gets a real error instead of hanging.
    let upstream_resp = if first_resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        match try_refresh_access_token(&state, &current_token).await {
            Some(new_token) => match build_req(&new_token).send().await {
                Ok(retry) => retry,
                Err(_) => first_resp,
            },
            None => first_resp,
        }
    } else {
        first_resp
    };

    let status = upstream_resp.status();
    let upstream_ct = upstream_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let body = match upstream_resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            return proxy_error_response(
                StatusCode::BAD_GATEWAY,
                "upstream_body_read_failed",
                "Lost connection to the NyxID backend before the response finished. No changes were made — try again.",
                e.to_string(),
            );
        }
    };

    // Sniff key-lifecycle responses so the server can reliably clean up
    // abandoned `pending_auth` placeholders even when the browser never
    // gets the key_id back (e.g. tab closed between POST and response).
    //   - POST /api/v1/keys 2xx with status=="pending_auth" → track id.
    //   - GET /api/v1/keys/:id  2xx with status!="pending_auth" → untrack
    //     (the key is now active, failed, or revoked — cleanup no longer
    //     applies, and we must not delete an active key later).
    if status.is_success()
        && upstream_ct.starts_with("application/json")
        && let Ok(v) = serde_json::from_slice::<Value>(&body)
    {
        match classify_keys_response(&method, backend_path, &v) {
            KeysResponseSignal::PendingPlaceholder { id } => {
                state.pending_keys.lock().await.insert(id);
            }
            KeysResponseSignal::ActiveCreated { id: _ } => {
                if matches!(state.flow, FlowKind::AiKey) {
                    *state.completed_ai_key.lock().await = Some(v.clone());
                }
            }
            KeysResponseSignal::NoLongerPending { id } => {
                state.pending_keys.lock().await.remove(&id);
            }
            KeysResponseSignal::None => {}
        }
    }

    let mut out_headers = base_security_headers();
    out_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&upstream_ct)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    (
        StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
        out_headers,
        body,
    )
        .into_response()
}

/// Conditional abandon for a single placeholder key: `GET /keys/:id`, and
/// only issue `DELETE /keys/:id` if status is still `pending_auth`. Closes
/// the race where the user finished authorizing on the provider moments
/// before cancelling the wizard — an unconditional DELETE would revoke a
/// legitimately-active key. All errors are swallowed: this is best-effort
/// cleanup, and the backend TTL is the backstop.
async fn conditional_abandon_key(state: &ServerState, key_id: &str) {
    let base = state.proxy.base_url_root.trim_end_matches('/');
    let url = format!("{}/api/v1/keys/{}", base, key_id);
    let token = { state.access_token.lock().await.clone() };
    let key = match state.upstream.get(&url).bearer_auth(&token).send().await {
        Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
        _ => None,
    };
    let still_pending = key
        .as_ref()
        .and_then(|v| v.get("status"))
        .and_then(|s| s.as_str())
        == Some("pending_auth");
    if still_pending {
        let _ = state.upstream.delete(&url).bearer_auth(&token).send().await;
    }
    state.pending_keys.lock().await.remove(key_id);
}

/// Best-effort access-token refresh via the saved refresh_token for this
/// profile. Mirrors `ApiClient::try_refresh_token` in `cli/src/api.rs`:
/// POST `{base}/api/v1/auth/refresh` → `{access_token, refresh_token}`,
/// persist via `crate::auth::save_tokens_for` (so subsequent CLI
/// commands also benefit), then update this server's mutex. Returns the
/// new access token on success, or `None` on any failure (no saved
/// refresh token, refresh endpoint 4xx/5xx, network error, malformed
/// body). Callers should treat `None` as "keep the original 401".
async fn try_refresh_access_token(state: &ServerState, rejected_token: &str) -> Option<String> {
    if !state.proxy.refresh_enabled {
        return None;
    }
    // Serialize this wizard's refreshes, then join the cross-process profile
    // lock without blocking the async server's executor.
    let mut current = state.access_token.lock().await;
    let profile_owned = state.proxy.profile.clone();
    let _lock = tokio::task::spawn_blocking(move || {
        crate::auth::acquire_refresh_lock(profile_owned.as_deref())
    })
    .await
    .ok()?
    .ok()?;
    let profile = state.proxy.profile.as_deref();
    if state.proxy.login_generation != crate::auth::login_generation(profile)
        || crate::auth::agent_key::is_agent_key_profile(profile)
        || crate::auth::validate_profile_destination(profile, &state.proxy.base_url_root).is_err()
    {
        return None;
    }
    if let Some(fresh) = crate::auth::fresh_access_token_on_disk(profile)
        && fresh != *current
    {
        *current = fresh.clone();
        return Some(fresh);
    }
    if *current != rejected_token {
        return Some(current.clone());
    }
    let refresh_token = crate::auth::read_saved_refresh_token_for(profile)?;
    match crate::auth::exchange_refresh_token(
        &state.upstream,
        &state.proxy.base_url_root,
        &refresh_token,
    )
    .await
    {
        crate::auth::RefreshExchange::Renewed {
            access_token,
            refresh_token,
        } => {
            crate::auth::save_tokens_for(profile, &access_token, Some(&refresh_token)).ok()?;
            *current = access_token.clone();
            eprintln!("  [wizard] refreshed expired access token for profile {profile:?}");
            Some(access_token)
        }
        crate::auth::RefreshExchange::Rejected(_) | crate::auth::RefreshExchange::Network(_) => {
            None
        }
    }
}

/// `POST /api/proxy/abandon-placeholder` — client-triggered cleanup of a
/// pending OAuth / device-code placeholder. Replaces the direct
/// `DELETE /api/v1/keys/:id` path so the GET-then-conditional-DELETE
/// sequence runs server-side, eliminating the client-side race window
/// where the key transitions to `active` between the check and the delete.
async fn handle_abandon_placeholder(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !check_caller_strict(&headers, state.bound_port) {
        return (StatusCode::FORBIDDEN, "bad origin/host").into_response();
    }
    if !csrf_ok(&headers, &state.csrf_token) {
        return (StatusCode::FORBIDDEN, "bad csrf").into_response();
    }
    let key_id = match body.get("key_id").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() && s.len() <= 64 && is_uuid_like(s) => s.to_string(),
        _ => {
            return (StatusCode::BAD_REQUEST, "invalid key_id").into_response();
        }
    };
    conditional_abandon_key(&state, &key_id).await;
    (StatusCode::NO_CONTENT, base_security_headers()).into_response()
}

/// Cheap format gate on the key_id we'll shove into a backend URL. Backend
/// uses UUID v4 strings for key IDs, so restrict to hex + dashes. Not a
/// security boundary on its own — the bearer is attached upstream — but it
/// prevents silly inputs (path traversal, `/..`, `;`, spaces).
fn is_uuid_like(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Drain tracked placeholder keys, best-effort. Closes the
/// tab-close-before-POST-response race: even if the browser never learned
/// the key_id, we observed it in the proxy response and can still clean
/// up the `pending_auth` row server-side. Bounded timeout so a slow
/// backend can't hold the CLI open indefinitely. Called from both the
/// browser-driven shutdown path (`signal_and_shutdown`) and the
/// CLI-side abandonment paths (heartbeat watchdog, overall timeout,
/// Ctrl-C) — see issue #448.
async fn drain_pending_keys(state: &ServerState) {
    let drained: Vec<String> = {
        let mut set = state.pending_keys.lock().await;
        set.drain().collect()
    };
    if drained.is_empty() {
        return;
    }
    let cleanup = {
        let state = state.clone();
        async move {
            for key_id in drained {
                conditional_abandon_key(&state, &key_id).await;
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), cleanup).await;
}

async fn signal_and_shutdown(state: ServerState, outcome: WizardOutcome) {
    drain_pending_keys(&state).await;

    let mut guard = state.done_tx.lock().await;
    if let Some(tx) = guard.take() {
        let _ = tx.send(outcome);
    }
    state.shutdown.notify_waiters();
}

/// Resolve a soft-failure outcome (heartbeat watchdog, overall timeout)
/// preferring a previously-sniffed AiKey create as the implicit completion
/// ack (#601). Hard-cancel paths (Ctrl+C, explicit cancel button) skip
/// this helper because the user's gesture is unambiguous.
///
/// Always drains placeholder cleanup before returning.
async fn resolve_soft_failure_outcome(
    state: &ServerState,
    completion_message: &str,
    fallback_message: Option<&str>,
    fallback_outcome: WizardOutcome,
) -> WizardOutcome {
    resolve_soft_failure_outcome_with_grace(
        state,
        completion_message,
        fallback_message,
        fallback_outcome,
        SOFT_FAILURE_IN_FLIGHT_GRACE,
    )
    .await
}

async fn resolve_soft_failure_outcome_with_grace(
    state: &ServerState,
    completion_message: &str,
    fallback_message: Option<&str>,
    fallback_outcome: WizardOutcome,
    in_flight_grace: Duration,
) -> WizardOutcome {
    if let Some(value) = state.completed_ai_key.lock().await.take() {
        eprintln!("  {completion_message}");
        drain_pending_keys(state).await;
        WizardOutcome::AiKeyCompleted(value)
    } else {
        wait_for_in_flight_completion(state, in_flight_grace).await;
        if let Some(value) = state.completed_ai_key.lock().await.take() {
            eprintln!("  {completion_message}");
            drain_pending_keys(state).await;
            return WizardOutcome::AiKeyCompleted(value);
        }
        if let Some(msg) = fallback_message {
            eprintln!("  {msg}");
        }
        drain_pending_keys(state).await;
        fallback_outcome
    }
}

async fn wait_for_in_flight_completion(state: &ServerState, grace: Duration) {
    if state
        .in_flight_mutations
        .load(std::sync::atomic::Ordering::Acquire)
        == 0
    {
        return;
    }

    let deadline = Instant::now() + grace;
    loop {
        if state.completed_ai_key.lock().await.is_some() {
            return;
        }
        if state
            .in_flight_mutations
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
        {
            return;
        }

        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let remaining = deadline.saturating_duration_since(now);
        tokio::time::sleep(remaining.min(SOFT_FAILURE_IN_FLIGHT_CHECK_INTERVAL)).await;
    }
}

/// Build the query string for the initial browser URL so prefill values
/// are present on page load. Only non-empty fields are emitted. Per-flow
/// shapes — ai-key uses slug/label/via_node/endpoint_url; rotation flows
/// use resource_id + display_name.
fn prefill_query(prefill: &PrefillData) -> String {
    let mut parts = Vec::new();
    let push_opt = |parts: &mut Vec<String>, k: &str, v: &Option<String>| {
        if let Some(val) = v.as_deref()
            && !val.is_empty()
        {
            parts.push(format!("{}={}", k, urlencoding::encode(val)));
        }
    };
    let push = |parts: &mut Vec<String>, k: &str, v: &str| {
        if !v.is_empty() {
            parts.push(format!("{}={}", k, urlencoding::encode(v)));
        }
    };
    match prefill {
        PrefillData::AiKey(p) => {
            push_opt(&mut parts, "slug", &p.slug);
            push_opt(&mut parts, "label", &p.label);
            push_opt(&mut parts, "via_node", &p.via_node);
            push_opt(&mut parts, "org_id", &p.org);
            push_opt(&mut parts, "endpoint_url", &p.endpoint_url);
            // Issue #414 — custom-mode definitional fields. The SPA
            // primarily reads these out of `__WIZARD_BOOTSTRAP__.prefill`
            // (see `prefill_to_json` below); we also emit them here so
            // the URL is self-describing for any consumer that reads
            // query params (e.g. legacy wizard.js, debug tools).
            if p.custom {
                parts.push("custom=1".to_string());
            }
            push_opt(&mut parts, "custom_slug", &p.custom_slug);
            push_opt(&mut parts, "auth_method", &p.auth_method);
            push_opt(&mut parts, "auth_key_name", &p.auth_key_name);
        }
        PrefillData::Rotate(p) => {
            push(&mut parts, "resource_id", &p.resource_id);
            push(&mut parts, "display_name", &p.display_name);
        }
        PrefillData::NodeRegister(p) => {
            push_opt(&mut parts, "name", &p.name);
        }
        PrefillData::ApiKeyCreate(p) => {
            push_opt(&mut parts, "name", &p.name);
            push_opt(&mut parts, "platform", &p.platform);
            push_opt(&mut parts, "scopes", &p.scopes);
            if let Some(d) = p.expires_in_days {
                parts.push(format!("expires_in_days={d}"));
            }
            if p.allow_auto_connected_services {
                parts.push("allow_auto_connected_services=1".to_string());
            }
            if p.allow_all_services {
                parts.push("allow_all_services=1".to_string());
            }
            if p.allow_all_nodes {
                parts.push("allow_all_nodes=1".to_string());
            }
            push_opt(&mut parts, "allowed_services", &p.allowed_services_csv);
            push_opt(&mut parts, "allowed_nodes", &p.allowed_nodes_csv);
            push_opt(&mut parts, "callback_url", &p.callback_url);
            push_opt(&mut parts, "org_id", &p.org_id);
        }
        PrefillData::ServiceAccountCreate(p) => {
            push_opt(&mut parts, "name", &p.name);
            push_opt(&mut parts, "scopes", &p.scopes);
            push_opt(&mut parts, "description", &p.description);
            if let Some(rl) = p.rate_limit_override {
                parts.push(format!("rate_limit_override={rl}"));
            }
            push_opt(&mut parts, "role_ids", &p.role_ids_csv);
            push_opt(&mut parts, "org_id", &p.org_id);
        }
        PrefillData::DeveloperAppCreate(p) => {
            push_opt(&mut parts, "name", &p.name);
            // Repeated `redirect_uris` query params; the SPA reads
            // `prefill.redirect_uris` from the bootstrap JSON anyway,
            // but we mirror the format query consumers expect.
            for uri in &p.redirect_uris {
                if !uri.is_empty() {
                    parts.push(format!("redirect_uri={}", urlencoding::encode(uri)));
                }
            }
            push_opt(&mut parts, "allowed_scopes", &p.allowed_scopes);
            push_opt(&mut parts, "delegation_scopes", &p.delegation_scopes);
            if let Some(b) = p.broker_capability {
                parts.push(format!("broker_capability={}", if b { 1 } else { 0 }));
            }
            for slug in &p.default_service_catalog_slugs {
                if !slug.is_empty() {
                    parts.push(format!("default_service={}", urlencoding::encode(slug)));
                }
            }
            push_opt(&mut parts, "org_id", &p.org_id);
        }
        PrefillData::MfaSetup(_) => {
            // No prefill fields today.
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

/// Build the JSON payload baked into `window.__WIZARD_BOOTSTRAP__.prefill`.
/// Mirrors the per-kind TypeScript `*Prefill` interfaces declared in
/// `frontend/src/pages/cli-pair/types.ts` so the React bundle's
/// confirm panels can consume it unchanged. Only fields the React
/// panels actually read are emitted — keep the surface narrow.
fn prefill_to_json(prefill: &PrefillData) -> serde_json::Value {
    use serde_json::{Map, Value};
    let mut obj: Map<String, Value> = Map::new();
    let put_opt = |obj: &mut Map<String, Value>, k: &str, v: &Option<String>| {
        if let Some(val) = v.as_deref()
            && !val.is_empty()
        {
            obj.insert(k.to_string(), Value::String(val.to_string()));
        }
    };
    let put_str = |obj: &mut Map<String, Value>, k: &str, v: &str| {
        if !v.is_empty() {
            obj.insert(k.to_string(), Value::String(v.to_string()));
        }
    };
    match prefill {
        PrefillData::AiKey(p) => {
            // Local bootstrap and remote pairing must preserve the same
            // manage-scopes intent. Retain local omission of empty strings.
            let Value::Object(mut prefill) = super::pairing::prefill_ai_key(p) else {
                unreachable!("AI key prefill is an object");
            };
            prefill.retain(|_, value| value.as_str() != Some(""));
            return Value::Object(prefill);
        }
        PrefillData::Rotate(p) => {
            put_str(&mut obj, "resource_id", &p.resource_id);
            put_str(&mut obj, "display_name", &p.display_name);
        }
        PrefillData::NodeRegister(p) => {
            put_opt(&mut obj, "name", &p.name);
        }
        PrefillData::ApiKeyCreate(p) => {
            put_opt(&mut obj, "name", &p.name);
            put_opt(&mut obj, "platform", &p.platform);
            put_opt(&mut obj, "scopes", &p.scopes);
            if let Some(d) = p.expires_in_days {
                if d == 0 {
                    obj.insert("never_expires".into(), Value::Bool(true));
                }
                obj.insert(
                    "expires_in_days".to_string(),
                    Value::Number(serde_json::Number::from(d)),
                );
            }
            obj.insert(
                "allow_all_services".to_string(),
                Value::Bool(p.allow_all_services),
            );
            obj.insert(
                "allow_all_nodes".to_string(),
                Value::Bool(p.allow_all_nodes),
            );
            obj.insert(
                "allow_auto_connected_services".into(),
                Value::Bool(p.allow_auto_connected_services),
            );
            put_opt(&mut obj, "allowed_services_csv", &p.allowed_services_csv);
            put_opt(&mut obj, "allowed_nodes_csv", &p.allowed_nodes_csv);
            put_opt(&mut obj, "callback_url", &p.callback_url);
            put_opt(&mut obj, "org_id", &p.org_id);
        }
        PrefillData::ServiceAccountCreate(p) => {
            put_opt(&mut obj, "name", &p.name);
            put_opt(&mut obj, "scopes", &p.scopes);
            put_opt(&mut obj, "description", &p.description);
            if let Some(rl) = p.rate_limit_override {
                obj.insert(
                    "rate_limit_override".to_string(),
                    Value::Number(serde_json::Number::from(rl)),
                );
            }
            put_opt(&mut obj, "role_ids_csv", &p.role_ids_csv);
            put_opt(&mut obj, "org_id", &p.org_id);
        }
        PrefillData::DeveloperAppCreate(p) => {
            put_opt(&mut obj, "name", &p.name);
            if !p.redirect_uris.is_empty() {
                let arr: Vec<Value> = p
                    .redirect_uris
                    .iter()
                    .filter(|s| !s.is_empty())
                    .map(|s| Value::String(s.clone()))
                    .collect();
                if !arr.is_empty() {
                    obj.insert("redirect_uris".to_string(), Value::Array(arr));
                }
            }
            put_opt(&mut obj, "allowed_scopes", &p.allowed_scopes);
            put_opt(&mut obj, "delegation_scopes", &p.delegation_scopes);
            if let Some(b) = p.broker_capability {
                obj.insert("broker_capability".to_string(), Value::Bool(b));
            }
            if !p.default_service_catalog_slugs.is_empty() {
                obj.insert(
                    "default_service_catalog_slugs".to_string(),
                    Value::Array(
                        p.default_service_catalog_slugs
                            .iter()
                            .filter(|s| !s.is_empty())
                            .map(|s| Value::String(s.clone()))
                            .collect(),
                    ),
                );
            }
            put_opt(&mut obj, "org_id", &p.org_id);
        }
        PrefillData::MfaSetup(_) => {
            // No prefill fields today.
        }
    }
    Value::Object(obj)
}

/// Flow runner. Binds, serves, opens the browser, waits for exit. The
/// `prefill` enum carries flow-specific URL-query state — see
/// `PrefillData` and `prefill_query`.
pub async fn run_flow(
    kind: FlowKind,
    proxy: ProxyContext,
    prefill: PrefillData,
) -> Result<WizardOutcome> {
    let csrf = mint_csrf();
    let (done_tx, done_rx) = oneshot::channel::<WizardOutcome>();
    let shutdown = Arc::new(Notify::new());

    // connect_timeout caps initial TCP+TLS handshake. timeout caps the full
    // request including response body read, which was a Codex-surfaced bug:
    // without a total timeout, a slow backend strands the browser with
    // disabled buttons and the only escape is tab-close (which then races
    // with the in-flight POST — see handle_cancel_unload + busy_flag below).
    let upstream = crate::tls::client_builder()?
        .user_agent(crate::api::CLI_USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .context("building upstream HTTP client for wizard proxy")?;

    // Bind first (port is resolved before we spawn or open the browser) to
    // fix v1 gap #1 (server-spawn race). We also need the bound port inside
    // ServerState so the Origin/Host checks can validate an *exact* match.
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .context("binding wizard server to 127.0.0.1:0")?;
    let addr = listener
        .local_addr()
        .context("reading wizard server local addr")?;

    let initial_token = proxy.access_token.clone();
    let prefill_json = prefill_to_json(&prefill);
    let state = ServerState {
        csrf_token: Arc::new(csrf),
        done_tx: Arc::new(tokio::sync::Mutex::new(Some(done_tx))),
        shutdown: shutdown.clone(),
        started_at: Instant::now(),
        last_heartbeat: Arc::new(tokio::sync::Mutex::new(None)),
        proxy: Arc::new(proxy),
        allowlist: Arc::new(allowlist_for(kind)),
        upstream,
        flow: kind,
        access_token: Arc::new(tokio::sync::Mutex::new(initial_token)),
        in_flight_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        bound_port: addr.port(),
        pending_keys: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
        completed_ai_key: Arc::new(tokio::sync::Mutex::new(None)),
        prefill: Arc::new(prefill_json),
    };

    let app = Router::new()
        .route("/wizard", get(serve_index))
        .route("/", get(serve_index))
        .route("/assets/{*name}", get(serve_asset))
        .merge(brand_asset_routes())
        .route("/api/proxy/complete", post(handle_complete))
        .route("/api/proxy/cancel", post(handle_cancel))
        .route("/api/proxy/cancel-unload", post(handle_cancel_unload))
        .route("/api/proxy/heartbeat", post(handle_heartbeat))
        .route("/api/proxy/status", get(handle_status))
        .route(
            "/api/proxy/abandon-placeholder",
            post(handle_abandon_placeholder),
        )
        // Catch-all proxy: /api/proxy/<anything>. The path here MUST come
        // after the lifecycle routes so exact matches win.
        .route("/api/proxy/{*rest}", any(handle_proxy))
        .with_state(state.clone());
    let mut url = format!(
        "http://127.0.0.1:{}/wizard{}",
        addr.port(),
        prefill_query(&prefill),
    );
    // Forward NYXID_DEVICE_CODE_DEADLINE_SECS to the wizard SPA so the
    // device-code countdown / renewal paths can be exercised in seconds
    // instead of waiting ~15 min for a real provider expiry. Only takes
    // effect in the wizard's DeviceCodeFlow; ignored everywhere else
    // (NyxID#706 follow-up).
    if let Ok(secs) = std::env::var("NYXID_DEVICE_CODE_DEADLINE_SECS")
        && !secs.is_empty()
    {
        let separator = if url.contains('?') { '&' } else { '?' };
        url.push(separator);
        url.push_str("expires_in_override=");
        url.push_str(&urlencoding::encode(&secs));
    }

    let shutdown_rx = shutdown.clone();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                shutdown_rx.notified().await;
            })
            .await
    });

    // Tell the user what we're doing and open the browser.
    // `NYXID_WIZARD_NO_OPEN=1` skips the browser launch (used by
    // automated validation and CI smoke tests).
    eprintln!("→ Opening {url} … (Ctrl-C to cancel)");
    eprintln!("  Waiting for browser …");
    if std::env::var_os("NYXID_WIZARD_NO_OPEN").is_none() {
        if let Err(e) = crate::browser::open_browser(&url) {
            if crate::browser::is_wsl() {
                // WSL without `wslu`, or with interop disabled: the URL is
                // still reachable from a Windows browser, so spell out the
                // copy/paste path instead of a generic open error.
                eprintln!("  WSL detected — couldn't auto-open a Windows browser: {e}");
                eprintln!("  Copy this URL into your Windows browser to continue:");
                eprintln!("    {url}");
                eprintln!("  (installing the `wslu` package enables `wslview` auto-open)");
            } else {
                eprintln!("  Couldn't auto-open browser: {e}");
                eprintln!("  Visit the URL above manually.");
            }
        }
    } else {
        eprintln!("  (NYXID_WIZARD_NO_OPEN set — not opening a browser)");
    }

    // Heartbeat watchdog: wait for the browser's first heartbeat before
    // arming active liveness. After that, heartbeat is the source of truth,
    // but the CLI timeout is intentionally more tolerant than the frontend's
    // quick disconnect warning.
    let watchdog_state = state.clone();
    let watchdog_shutdown = shutdown.clone();
    let (watchdog_tx, watchdog_rx) = oneshot::channel::<()>();
    // Per-flow dead-after window. DisplayOnce flows render a one-time
    // secret; keep the branch explicit even though both windows are
    // currently equal.
    let dead_after = if kind.is_display_once() {
        HEARTBEAT_DEAD_AFTER_ROTATION
    } else {
        HEARTBEAT_DEAD_AFTER
    };
    let watchdog_handle = tokio::spawn(async move {
        let tx = watchdog_tx;
        loop {
            tokio::select! {
                _ = watchdog_shutdown.notified() => return,
                _ = tokio::time::sleep(HEARTBEAT_CHECK_INTERVAL) => {}
            }
            let last = *watchdog_state.last_heartbeat.lock().await;
            let dead = heartbeat_watchdog_dead(
                watchdog_state.started_at,
                last,
                dead_after,
                Instant::now(),
            );
            if dead {
                let _ = tx.send(());
                return;
            }
        }
    });

    // Wait for: completion signal, OR overall ceiling, OR watchdog (dead
    // heartbeat), OR Ctrl-C. The non-`done_rx` branches must drain
    // `pending_keys` themselves — the browser never reached `/cancel` or
    // `/cancel-unload` to call `signal_and_shutdown` for us, so without
    // this the placeholder service stays in `pending_auth` forever
    // (issue #448).
    let outcome = tokio::select! {
        v = done_rx => {
            v.map_err(|_| anyhow!("wizard completion channel closed unexpectedly"))?
        }
        _ = watchdog_rx => {
            resolve_soft_failure_outcome(
                &state,
                "Browser stopped responding (tab closed?) — using last successful create as completion.",
                Some("Browser stopped responding (tab closed?). If a request was still in flight, it may have completed on the server; run `nyxid service list` to check."),
                WizardOutcome::Cancelled,
            ).await
        }
        _ = tokio::time::sleep(WIZARD_MAX_DURATION) => {
            resolve_soft_failure_outcome(
                &state,
                "Browser idle past the wizard's max duration — using last successful create as completion.",
                None,
                WizardOutcome::TimedOut,
            ).await
        }
        _ = tokio::signal::ctrl_c() => {
            // Explicit user gesture: honor the cancel even if a create
            // succeeded. The user typed Ctrl+C; that is an unambiguous stop.
            drain_pending_keys(&state).await;
            WizardOutcome::Cancelled
        }
    };
    watchdog_handle.abort();

    // Ensure graceful shutdown fires even if we hit the timeout/ctrl-c paths.
    shutdown.notify_waiters();
    let _ = server_handle.await;

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json as AxumJson, Router,
        extract::{Path, State as AxumState},
        routing::get,
    };
    use std::sync::{
        Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    };
    use tower::ServiceExt;

    #[derive(Clone, Default)]
    struct MockBackend {
        deletes: Arc<StdMutex<Vec<String>>>,
        gets: Arc<AtomicUsize>,
    }

    async fn mock_get_key(
        AxumState(mock): AxumState<MockBackend>,
        Path(id): Path<String>,
    ) -> AxumJson<Value> {
        mock.gets.fetch_add(1, Ordering::SeqCst);
        // ID convention: anything starting with "pending-" reports as
        // pending_auth; anything else as active. Lets the test drive
        // both branches of conditional_abandon_key.
        let status = if id.starts_with("pending-") {
            "pending_auth"
        } else {
            "active"
        };
        AxumJson(json!({ "id": id, "status": status }))
    }

    async fn mock_delete_key(
        AxumState(mock): AxumState<MockBackend>,
        Path(id): Path<String>,
    ) -> StatusCode {
        mock.deletes.lock().unwrap().push(id);
        StatusCode::NO_CONTENT
    }

    /// Spin up a tiny axum mock backend. Returns (base_url, mock state).
    async fn spawn_mock() -> (String, MockBackend) {
        let mock = MockBackend::default();
        let app = Router::new()
            .route(
                "/api/v1/keys/{id}",
                get(mock_get_key).delete(mock_delete_key),
            )
            .with_state(mock.clone());
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind mock");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://127.0.0.1:{}", addr.port()), mock)
    }

    fn make_state(base_url: String, initial_keys: Vec<&str>) -> ServerState {
        let (done_tx, _done_rx) = oneshot::channel::<WizardOutcome>();
        let mut set = HashSet::new();
        for k in initial_keys {
            set.insert(k.to_string());
        }
        ServerState {
            csrf_token: Arc::new(String::from("test-csrf")),
            done_tx: Arc::new(tokio::sync::Mutex::new(Some(done_tx))),
            shutdown: Arc::new(Notify::new()),
            started_at: Instant::now(),
            last_heartbeat: Arc::new(tokio::sync::Mutex::new(None)),
            proxy: Arc::new(ProxyContext {
                base_url_root: base_url,
                access_token: "test-token".into(),
                profile: None,
                refresh_enabled: false,
                login_generation: None,
            }),
            allowlist: Arc::new(Vec::new()),
            upstream: ReqwestClient::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap(),
            flow: FlowKind::AiKey,
            access_token: Arc::new(tokio::sync::Mutex::new("test-token".into())),
            in_flight_mutations: Arc::new(AtomicUsize::new(0)),
            bound_port: 0,
            pending_keys: Arc::new(tokio::sync::Mutex::new(set)),
            completed_ai_key: Arc::new(tokio::sync::Mutex::new(None)),
            prefill: Arc::new(Value::Null),
        }
    }

    struct RefreshTestHome {
        previous: Option<std::ffi::OsString>,
        _directory: tempfile::TempDir,
        _lock: std::sync::MutexGuard<'static, ()>,
    }
    impl RefreshTestHome {
        fn new() -> Self {
            let lock = crate::test_support::env_lock().lock().unwrap();
            let directory = tempfile::tempdir().unwrap();
            let previous = std::env::var_os("HOME");
            // SAFETY: serialized with every environment-mutating CLI test.
            unsafe {
                std::env::set_var("HOME", directory.path());
            }
            Self {
                previous,
                _directory: directory,
                _lock: lock,
            }
        }
    }
    impl Drop for RefreshTestHome {
        fn drop(&mut self) {
            // SAFETY: the shared environment lock is still held.
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var("HOME", value),
                    None => std::env::remove_var("HOME"),
                }
            }
        }
    }

    #[test]
    fn wizard_refreshes_share_profile_lock_and_reread_rotated_pair() {
        use base64::Engine;
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, method, path},
        };
        let _home = RefreshTestHome::new();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let server = MockServer::start().await;
            let old = uuid::Uuid::new_v4().to_string();
            let refresh = uuid::Uuid::new_v4().to_string();
            let next = uuid::Uuid::new_v4().to_string();
            let fresh = format!(
                "e30.{}.{}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .encode(json!({"exp":chrono::Utc::now().timestamp()+3600}).to_string()),
                uuid::Uuid::new_v4()
            );
            let directory = _home._directory.path().join(".nyxid");
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("base_url"), server.uri()).unwrap();
            crate::auth::save_tokens_for(None, &old, Some(&refresh)).unwrap();
            let mut first = make_state(server.uri(), vec![]);
            Arc::make_mut(&mut first.proxy).refresh_enabled = true;
            *first.access_token.lock().await = old.clone();
            let mut second = make_state(server.uri(), vec![]);
            Arc::make_mut(&mut second.proxy).refresh_enabled = true;
            *second.access_token.lock().await = old.clone();
            Mock::given(method("POST"))
                .and(path("/api/v1/auth/refresh"))
                .and(body_json(json!({"refresh_token":refresh})))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_delay(Duration::from_millis(100))
                        .set_body_json(json!({"access_token":fresh,"refresh_token":next})),
                )
                .expect(1)
                .mount(&server)
                .await;
            let (a, b) = tokio::join!(
                try_refresh_access_token(&first, &old),
                try_refresh_access_token(&second, &old)
            );
            assert!(a.as_deref() == Some(fresh.as_str()));
            assert!(b.as_deref() == Some(fresh.as_str()));
            assert!(
                crate::auth::read_saved_refresh_token_for(None).as_deref() == Some(next.as_str())
            );
        });
    }

    #[test]
    fn wizard_refresh_never_switches_selected_identity_or_login_generation() {
        let _home = RefreshTestHome::new();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let server = wiremock::MockServer::start().await;
            let old = uuid::Uuid::new_v4().to_string();
            let directory = _home._directory.path().join(".nyxid");
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("base_url"), server.uri()).unwrap();
            crate::auth::save_tokens_for(None, &old, Some(&uuid::Uuid::new_v4().to_string()))
                .unwrap();
            let mut state = make_state(server.uri(), vec![]);
            // Explicit callers are ineligible even if saved account credentials exist.
            assert!(try_refresh_access_token(&state, &old).await.is_none());
            Arc::make_mut(&mut state.proxy).refresh_enabled = true;
            Arc::make_mut(&mut state.proxy).login_generation =
                Some(uuid::Uuid::new_v4().to_string());
            assert!(try_refresh_access_token(&state, &old).await.is_none());
            assert!(server.received_requests().await.unwrap().is_empty());
        });
    }

    /// Drives the same router `run_flow` merges, so a missing or
    /// misspelled registration fails here instead of 404ing in the
    /// browser. Every path below is requested by the shipped bundle: a
    /// 404 on `nyxid-app-icon.svg` silently downgrades the tab icon to
    /// the .ico (NyxID#706 follow-up), and a 404 on either
    /// `nyxid-coloured-logo*.svg` renders a broken image in the header, as
    /// a 404 on `nyxid-coloured-icon.svg` does on the OAuth-app card.
    #[tokio::test]
    async fn root_brand_assets_are_routed_and_typed() {
        let app: Router = brand_asset_routes();

        for (path, content_type) in [
            ("/nyxid-wordmark.svg", "image/svg+xml"),
            ("/nyxid-app-icon.svg", "image/svg+xml"),
            ("/nyxid-coloured-logo.svg", "image/svg+xml"),
            ("/nyxid-coloured-logo-dark.svg", "image/svg+xml"),
            ("/nyxid-coloured-icon.svg", "image/svg+xml"),
            ("/favicon.ico", "image/x-icon"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(path)
                        .body(Body::empty())
                        .expect("build request"),
                )
                .await
                .expect("router response");

            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok()),
                Some(content_type),
                "{path}"
            );
        }
    }

    #[test]
    fn classify_keys_response_pending_placeholder() {
        let body = json!({ "id": "abc", "status": "pending_auth" });

        assert_eq!(
            classify_keys_response(&Method::POST, "/api/v1/keys", &body),
            KeysResponseSignal::PendingPlaceholder {
                id: "abc".to_string()
            }
        );
    }

    #[test]
    fn classify_keys_response_active_created() {
        let body = json!({ "id": "abc", "status": "active" });

        assert_eq!(
            classify_keys_response(&Method::POST, "/api/v1/keys", &body),
            KeysResponseSignal::ActiveCreated {
                id: "abc".to_string()
            }
        );
    }

    #[test]
    fn classify_keys_response_get_no_longer_pending() {
        let body = json!({ "id": "abc", "status": "active" });

        assert_eq!(
            classify_keys_response(&Method::GET, "/api/v1/keys/abc", &body),
            KeysResponseSignal::NoLongerPending {
                id: "abc".to_string()
            }
        );
    }

    #[test]
    fn classify_keys_response_get_pending_returns_none() {
        let body = json!({ "id": "abc", "status": "pending_auth" });

        assert_eq!(
            classify_keys_response(&Method::GET, "/api/v1/keys/abc", &body),
            KeysResponseSignal::None
        );
    }

    #[test]
    fn ai_key_allowlist_permits_org_picker_and_target_org_id() {
        let routes = allowlist_for(FlowKind::AiKey);

        assert!(
            routes.iter().any(|route| {
                route.method == Method::GET
                    && route.path_template == "/api/v1/orgs"
                    && route.body_fields.is_empty()
            }),
            "ai-key wizard must be able to populate the owner picker",
        );

        let keys_post = routes
            .iter()
            .find(|route| route.method == Method::POST && route.path_template == "/api/v1/keys")
            .expect("POST /api/v1/keys route");
        assert!(
            keys_post.body_fields.contains(&"target_org_id"),
            "ai-key wizard create route should permit org owner passthrough",
        );
    }

    #[test]
    fn service_account_options_allowlist_is_read_only_and_set_specific() {
        let routes = allowlist_for(FlowKind::ServiceAccountCreate);
        for path in ["/api/v1/users/me", "/api/v1/options/service-scope"] {
            assert!(routes.iter().any(|route| route.method == Method::GET
                && route.path_template == path
                && route.body_fields.is_empty()));
            assert!(
                !routes
                    .iter()
                    .any(|route| route.method == Method::POST && route.path_template == path)
            );
        }
        assert!(
            !routes
                .iter()
                .any(|route| route.path_template == "/api/v1/options/:option_set")
        );
    }

    #[test]
    fn ai_key_allowlist_permits_runtime_config_for_oauth_callback_guidance() {
        let routes = allowlist_for(FlowKind::AiKey);

        let route = routes
            .iter()
            .find(|route| {
                route.method == Method::GET && route.path_template == "/api/v1/runtime-config"
            })
            .expect("GET /api/v1/runtime-config route");

        assert!(
            route.body_fields.is_empty(),
            "runtime config allowlist route must not accept a body",
        );
        assert!(route.matches(&Method::GET, "/api/v1/runtime-config"));
        assert!(!route.matches(&Method::POST, "/api/v1/runtime-config"));
        assert!(!route.matches(&Method::GET, "/api/v1/runtime-config/extra"));
    }

    #[test]
    fn classify_keys_response_ignores_bindings_path() {
        let body = json!({ "id": "abc", "status": "active" });

        assert_eq!(
            classify_keys_response(&Method::GET, "/api/v1/keys/abc/bindings", &body),
            KeysResponseSignal::None
        );
    }

    #[test]
    fn classify_keys_response_ignores_non_keys_paths() {
        let body = json!({ "id": "abc", "status": "active" });

        assert_eq!(
            classify_keys_response(&Method::POST, "/api/v1/services", &body),
            KeysResponseSignal::None
        );
    }

    #[test]
    fn classify_keys_response_missing_fields_returns_none() {
        assert_eq!(
            classify_keys_response(&Method::POST, "/api/v1/keys", &json!({})),
            KeysResponseSignal::None
        );
    }

    #[tokio::test]
    async fn resolve_soft_failure_outcome_prefers_completed_ai_key() {
        let (base_url, _mock) = spawn_mock().await;
        let state = make_state(base_url, vec![]);
        let completed = json!({ "slug": "test" });
        *state.completed_ai_key.lock().await = Some(completed.clone());

        let outcome = resolve_soft_failure_outcome(
            &state,
            "completion message",
            Some("fallback message"),
            WizardOutcome::Cancelled,
        )
        .await;

        match outcome {
            WizardOutcome::AiKeyCompleted(value) => assert_eq!(value, completed),
            other => panic!("expected AiKeyCompleted, got {other:?}"),
        }
        // Snapshot was consumed.
        assert!(state.completed_ai_key.lock().await.is_none());
    }

    #[tokio::test]
    async fn resolve_soft_failure_outcome_waits_for_in_flight_create_completion() {
        let (base_url, _mock) = spawn_mock().await;
        let state = make_state(base_url, vec![]);
        state.in_flight_mutations.fetch_add(1, Ordering::AcqRel);

        let expected = json!({ "slug": "race-won" });
        let completed_ai_key = state.completed_ai_key.clone();
        let in_flight_mutations = state.in_flight_mutations.clone();
        let completed_for_task = expected.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            *completed_ai_key.lock().await = Some(completed_for_task);
            in_flight_mutations.fetch_sub(1, Ordering::Release);
        });

        let outcome = resolve_soft_failure_outcome_with_grace(
            &state,
            "completion message",
            Some("fallback message"),
            WizardOutcome::Cancelled,
            Duration::from_secs(1),
        )
        .await;

        match outcome {
            WizardOutcome::AiKeyCompleted(value) => assert_eq!(value, expected),
            other => panic!("expected AiKeyCompleted, got {other:?}"),
        }
        assert_eq!(state.in_flight_mutations.load(Ordering::Acquire), 0);
        assert!(state.completed_ai_key.lock().await.is_none());
    }

    #[tokio::test]
    async fn resolve_soft_failure_outcome_falls_back_when_no_completion() {
        let (base_url, _mock) = spawn_mock().await;
        let state = make_state(base_url, vec![]);
        // completed_ai_key intentionally left None.

        let outcome = resolve_soft_failure_outcome(
            &state,
            "completion message",
            Some("fallback message"),
            WizardOutcome::Cancelled,
        )
        .await;

        assert!(matches!(outcome, WizardOutcome::Cancelled));
    }

    #[tokio::test]
    async fn resolve_soft_failure_outcome_supports_timeout_fallback() {
        let (base_url, _mock) = spawn_mock().await;
        let state = make_state(base_url, vec![]);

        let outcome = resolve_soft_failure_outcome(
            &state,
            "completion message",
            None,
            WizardOutcome::TimedOut,
        )
        .await;

        assert!(matches!(outcome, WizardOutcome::TimedOut));
    }

    #[test]
    fn heartbeat_watchdog_waits_for_first_heartbeat_timeout() {
        let started = Instant::now();

        assert!(
            !heartbeat_watchdog_dead(
                started,
                None,
                HEARTBEAT_DEAD_AFTER,
                started + FIRST_HEARTBEAT_TIMEOUT - Duration::from_millis(1),
            ),
            "watchdog must not enforce the active heartbeat window before the first heartbeat"
        );
        assert!(
            heartbeat_watchdog_dead(
                started,
                None,
                HEARTBEAT_DEAD_AFTER,
                started + FIRST_HEARTBEAT_TIMEOUT + Duration::from_millis(1),
            ),
            "watchdog should give up if the browser never sends an initial heartbeat"
        );
    }

    #[test]
    fn heartbeat_watchdog_uses_active_timeout_after_first_heartbeat() {
        let started = Instant::now();
        let first_heartbeat = started + Duration::from_secs(1);

        assert!(
            !heartbeat_watchdog_dead(
                started,
                Some(first_heartbeat),
                HEARTBEAT_DEAD_AFTER,
                first_heartbeat + HEARTBEAT_DEAD_AFTER - Duration::from_millis(1),
            ),
            "active heartbeat timeout should be independent of startup time"
        );
        assert!(
            heartbeat_watchdog_dead(
                started,
                Some(first_heartbeat),
                HEARTBEAT_DEAD_AFTER,
                first_heartbeat + HEARTBEAT_DEAD_AFTER + Duration::from_millis(1),
            ),
            "watchdog should cancel after the active heartbeat window is missed"
        );
    }

    /// Issue #448 fix: drain_pending_keys must empty the HashSet so a
    /// later wizard cancellation path (watchdog / timeout / Ctrl-C)
    /// can't leave behind stale `pending_auth` placeholder services.
    #[tokio::test]
    async fn drain_pending_keys_empties_the_set() {
        let (base_url, _mock) = spawn_mock().await;
        let state = make_state(base_url, vec!["pending-1", "pending-2"]);

        drain_pending_keys(&state).await;

        assert!(
            state.pending_keys.lock().await.is_empty(),
            "drain must leave pending_keys empty"
        );
    }

    /// Safety: drain must NOT delete a key that has flipped to `active`
    /// in the time between the placeholder creation and the wizard
    /// being abandoned (race where the user finished authorizing
    /// moments before closing the tab). Only `pending_auth` keys
    /// should be DELETEd.
    #[tokio::test]
    async fn drain_pending_keys_only_deletes_pending_auth() {
        let (base_url, mock) = spawn_mock().await;
        let state = make_state(
            base_url,
            vec!["pending-keep", "active-keep", "pending-other"],
        );

        drain_pending_keys(&state).await;

        let deleted: Vec<String> = {
            let mut v = mock.deletes.lock().unwrap().clone();
            v.sort();
            v
        };
        assert_eq!(
            deleted,
            vec!["pending-keep".to_string(), "pending-other".to_string()],
            "only pending_auth keys should be DELETEd; got {deleted:?}"
        );
        assert!(state.pending_keys.lock().await.is_empty());
    }

    /// Empty set is a no-op — must not call the backend at all.
    #[tokio::test]
    async fn drain_pending_keys_empty_is_noop() {
        let (base_url, mock) = spawn_mock().await;
        let state = make_state(base_url, vec![]);

        drain_pending_keys(&state).await;

        assert_eq!(mock.gets.load(Ordering::SeqCst), 0);
        assert!(mock.deletes.lock().unwrap().is_empty());
    }

    #[test]
    fn proxy_route_matches_exact_path() {
        let route = ProxyRoute {
            method: Method::GET,
            path_template: "/api/v1/catalog",
            body_fields: &[],
        };
        assert!(route.matches(&Method::GET, "/api/v1/catalog"));
        assert!(!route.matches(&Method::POST, "/api/v1/catalog"));
        assert!(!route.matches(&Method::GET, "/api/v1/catalog/extra"));
    }

    #[test]
    fn proxy_route_matches_parameterized_path() {
        let route = ProxyRoute {
            method: Method::GET,
            path_template: "/api/v1/keys/:key_id",
            body_fields: &[],
        };
        assert!(route.matches(&Method::GET, "/api/v1/keys/abc-123"));
        assert!(!route.matches(&Method::GET, "/api/v1/keys/"));
        assert!(!route.matches(&Method::GET, "/api/v1/keys/abc/extra"));
    }

    #[test]
    fn proxy_route_rejects_empty_param_segment() {
        let route = ProxyRoute {
            method: Method::GET,
            path_template: "/api/v1/catalog/:slug",
            body_fields: &[],
        };
        assert!(!route.matches(&Method::GET, "/api/v1/catalog/"));
    }

    #[test]
    fn proxy_route_multi_param_path() {
        let route = ProxyRoute {
            method: Method::POST,
            path_template: "/api/v1/:a/:b/rotate",
            body_fields: &[],
        };
        assert!(route.matches(&Method::POST, "/api/v1/abc/def/rotate"));
        assert!(!route.matches(&Method::POST, "/api/v1/abc/def/other"));
    }

    #[test]
    fn csrf_ok_returns_false_when_missing() {
        let headers = HeaderMap::new();
        assert!(!csrf_ok(&headers, "expected-token"));
    }

    #[test]
    fn csrf_ok_returns_false_when_wrong() {
        let mut headers = HeaderMap::new();
        headers.insert("x-wizard-csrf", HeaderValue::from_static("wrong"));
        assert!(!csrf_ok(&headers, "expected-token"));
    }

    #[test]
    fn csrf_ok_returns_true_when_matches() {
        let mut headers = HeaderMap::new();
        headers.insert("x-wizard-csrf", HeaderValue::from_static("abc123"));
        assert!(csrf_ok(&headers, "abc123"));
    }

    #[test]
    fn is_uuid_like_accepts_hex_dashes() {
        assert!(is_uuid_like("abc-def-0123"));
        assert!(is_uuid_like("550e8400-e29b-41d4-a716-446655440000"));
    }

    #[test]
    fn is_uuid_like_rejects_bad_chars() {
        assert!(!is_uuid_like("abc/def"));
        assert!(!is_uuid_like("abc def"));
        assert!(!is_uuid_like("abc;def"));
        assert!(!is_uuid_like("../../etc"));
    }

    #[test]
    fn asset_content_type_returns_correct_type() {
        assert_eq!(asset_content_type("style.css"), "text/css; charset=utf-8");
        assert_eq!(
            asset_content_type("app.js"),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(asset_content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(asset_content_type("logo.svg"), "image/svg+xml");
        assert_eq!(asset_content_type("favicon.ico"), "image/x-icon");
        assert_eq!(asset_content_type("font.woff2"), "font/woff2");
        assert_eq!(asset_content_type("font.woff"), "font/woff");
        assert_eq!(asset_content_type("data.bin"), "application/octet-stream");
    }

    #[test]
    fn embedded_asset_response_rejects_path_traversal() {
        let resp = embedded_asset_response("../etc/passwd");
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn embedded_asset_response_rejects_empty_segment() {
        let resp = embedded_asset_response("a//b");
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn base_security_headers_includes_required_headers() {
        let h = base_security_headers();
        assert_eq!(h.get("x-content-type-options").unwrap(), "nosniff");
        assert_eq!(h.get("x-frame-options").unwrap(), "DENY");
        assert_eq!(h.get("referrer-policy").unwrap(), "no-referrer");
        assert_eq!(h.get("cache-control").unwrap(), "no-store");
    }

    #[test]
    fn base_security_headers_with_nonce_includes_csp() {
        let nonce = mint_nonce();
        let h = base_security_headers_with_nonce(&nonce);
        let csp = h.get("content-security-policy").unwrap().to_str().unwrap();
        assert!(csp.contains(&format!("'nonce-{nonce}'")));
        assert_eq!(h.get("x-frame-options").unwrap(), "DENY");
    }

    #[test]
    fn origin_matches_returns_none_when_absent() {
        let headers = HeaderMap::new();
        assert_eq!(origin_matches(&headers, 8080), None);
    }

    #[test]
    fn origin_matches_returns_true_for_correct_port() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:8080"),
        );
        assert_eq!(origin_matches(&headers, 8080), Some(true));
    }

    #[test]
    fn origin_matches_returns_false_for_wrong_port() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:9090"),
        );
        assert_eq!(origin_matches(&headers, 8080), Some(false));
    }

    #[test]
    fn check_host_exact_rejects_missing_host() {
        let headers = HeaderMap::new();
        assert!(!check_host_exact(&headers, 8080));
    }

    #[test]
    fn check_host_exact_accepts_correct_host() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8080"));
        assert!(check_host_exact(&headers, 8080));
    }

    #[test]
    fn check_host_exact_accepts_localhost() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("localhost:8080"));
        assert!(check_host_exact(&headers, 8080));
    }

    #[test]
    fn check_host_exact_rejects_wrong_port() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:9999"));
        assert!(!check_host_exact(&headers, 8080));
    }

    #[test]
    fn check_caller_strict_requires_both_origin_and_host() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:8080"),
        );
        assert!(!check_caller_strict(&headers, 8080));
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8080"));
        assert!(check_caller_strict(&headers, 8080));
    }

    #[test]
    fn check_caller_relaxed_allows_missing_origin() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8080"));
        assert!(check_caller_relaxed(&headers, 8080));
    }

    #[test]
    fn enforce_proxy_body_constraints_rejects_public_client_type() {
        let body = serde_json::json!({"client_type": "public", "name": "test"});
        let resp = enforce_proxy_body_constraints(
            FlowKind::DeveloperAppCreate,
            &Method::POST,
            "/api/v1/developer/oauth-clients",
            &body,
        );
        assert!(resp.is_some());
    }

    #[test]
    fn enforce_proxy_body_constraints_accepts_confidential() {
        let body = serde_json::json!({"client_type": "confidential", "name": "test"});
        let resp = enforce_proxy_body_constraints(
            FlowKind::DeveloperAppCreate,
            &Method::POST,
            "/api/v1/developer/oauth-clients",
            &body,
        );
        assert!(resp.is_none());
    }

    #[test]
    fn enforce_proxy_body_constraints_ignores_other_flows() {
        let body = serde_json::json!({"client_type": "public"});
        let resp = enforce_proxy_body_constraints(
            FlowKind::AiKey,
            &Method::POST,
            "/api/v1/developer/oauth-clients",
            &body,
        );
        assert!(resp.is_none());
    }

    #[test]
    fn flow_kind_slug_round_trips() {
        for kind in [
            FlowKind::AiKey,
            FlowKind::ApiKeyRotate,
            FlowKind::NodeRotateToken,
            FlowKind::NodeRegisterToken,
            FlowKind::ApiKeyCreate,
            FlowKind::ServiceAccountCreate,
            FlowKind::ServiceAccountRotateSecret,
            FlowKind::DeveloperAppCreate,
            FlowKind::DeveloperAppRotateSecret,
            FlowKind::MfaSetup,
        ] {
            assert!(!kind.slug().is_empty());
        }
    }

    #[test]
    fn flow_kind_is_display_once_covers_all_variants() {
        assert!(!FlowKind::AiKey.is_display_once());
        assert!(FlowKind::ApiKeyRotate.is_display_once());
        assert!(FlowKind::NodeRotateToken.is_display_once());
        assert!(FlowKind::NodeRegisterToken.is_display_once());
        assert!(FlowKind::ApiKeyCreate.is_display_once());
        assert!(FlowKind::ServiceAccountCreate.is_display_once());
        assert!(FlowKind::ServiceAccountRotateSecret.is_display_once());
        assert!(FlowKind::DeveloperAppCreate.is_display_once());
        assert!(FlowKind::DeveloperAppRotateSecret.is_display_once());
        assert!(FlowKind::MfaSetup.is_display_once());
    }

    #[test]
    fn allowlist_for_each_flow_is_nonempty() {
        for kind in [
            FlowKind::AiKey,
            FlowKind::ApiKeyRotate,
            FlowKind::NodeRotateToken,
            FlowKind::NodeRegisterToken,
            FlowKind::ApiKeyCreate,
            FlowKind::ServiceAccountCreate,
            FlowKind::ServiceAccountRotateSecret,
            FlowKind::DeveloperAppCreate,
            FlowKind::DeveloperAppRotateSecret,
            FlowKind::MfaSetup,
        ] {
            assert!(
                !allowlist_for(kind).is_empty(),
                "allowlist empty for {:?}",
                kind
            );
        }
    }

    #[test]
    fn local_manage_scopes_bootstrap_preserves_remote_pairing_intent() {
        for scopes in [
            None,
            Some(vec![]),
            Some(vec![
                "repo".into(),
                "read:project".into(),
                "future:scope".into(),
            ]),
        ] {
            let prefill = WizardPrefill {
                slug: Some("api-github-2".into()),
                label: Some("GitHub".into()),
                reconnect_key_id: Some("existing-key".into()),
                scope_override: scopes,
                ..Default::default()
            };
            let local = prefill_to_json(&PrefillData::AiKey(prefill.clone()));
            assert_eq!(local["reconnect_key_id"], "existing-key");
            let expected_scopes = prefill
                .scope_override
                .as_ref()
                .map(|scopes| serde_json::json!(scopes));
            assert_eq!(local.get("scope_override"), expected_scopes.as_ref());
            assert_eq!(local, super::super::pairing::prefill_ai_key(&prefill));
        }
    }

    #[test]
    fn prefill_query_ai_key_empty_prefill() {
        let prefill = PrefillData::AiKey(WizardPrefill::default());
        assert_eq!(prefill_query(&prefill), "");
    }

    #[test]
    fn prefill_query_ai_key_with_slug() {
        let prefill = PrefillData::AiKey(WizardPrefill {
            slug: Some("openai".into()),
            ..Default::default()
        });
        assert_eq!(prefill_query(&prefill), "?slug=openai");
    }

    #[test]
    fn prefill_query_ai_key_custom_mode() {
        let prefill = PrefillData::AiKey(WizardPrefill {
            custom: true,
            custom_slug: Some("my-svc".into()),
            ..Default::default()
        });
        let q = prefill_query(&prefill);
        assert!(q.contains("custom=1"));
        assert!(q.contains("custom_slug=my-svc"));
    }

    #[test]
    fn prefill_query_rotate() {
        let prefill = PrefillData::Rotate(RotatePrefill {
            resource_id: "abc".into(),
            display_name: "test key".into(),
        });
        let q = prefill_query(&prefill);
        assert!(q.contains("resource_id=abc"));
        assert!(q.contains("display_name=test%20key"));
    }

    #[test]
    fn prefill_query_node_register() {
        let prefill = PrefillData::NodeRegister(NodeRegisterPrefill {
            name: Some("my-node".into()),
        });
        assert_eq!(prefill_query(&prefill), "?name=my-node");
    }

    #[test]
    fn prefill_query_api_key_create_with_booleans() {
        let prefill = PrefillData::ApiKeyCreate(ApiKeyCreatePrefill {
            allow_all_services: true,
            allow_auto_connected_services: true,
            allow_all_nodes: true,
            ..Default::default()
        });
        let q = prefill_query(&prefill);
        assert!(q.contains("allow_all_services=1"));
        assert!(q.contains("allow_auto_connected_services=1"));
        assert!(q.contains("allow_all_nodes=1"));
    }

    #[test]
    fn prefill_query_service_account_create() {
        let prefill = PrefillData::ServiceAccountCreate(ServiceAccountCreatePrefill {
            name: Some("sa".into()),
            rate_limit_override: Some(100),
            ..Default::default()
        });
        let q = prefill_query(&prefill);
        assert!(q.contains("name=sa"));
        assert!(q.contains("rate_limit_override=100"));
    }

    #[test]
    fn prefill_query_developer_app_create() {
        let prefill = PrefillData::DeveloperAppCreate(DeveloperAppCreatePrefill {
            name: Some("app".into()),
            redirect_uris: vec!["https://x.com/cb".into()],
            broker_capability: Some(true),
            default_service_catalog_slugs: vec!["llm-openai".into(), "api-github".into()],
            ..Default::default()
        });
        let q = prefill_query(&prefill);
        assert!(q.contains("name=app"));
        assert!(q.contains("redirect_uri="));
        assert!(q.contains("broker_capability=1"));
        assert!(q.contains("default_service=llm-openai"));
        assert!(q.contains("default_service=api-github"));
    }

    #[test]
    fn prefill_query_mfa_setup_is_empty() {
        let prefill = PrefillData::MfaSetup(MfaSetupPrefill {});
        assert_eq!(prefill_query(&prefill), "");
    }

    #[test]
    fn prefill_to_json_ai_key_has_correct_fields() {
        let prefill = PrefillData::AiKey(WizardPrefill {
            slug: Some("openai".into()),
            label: Some("test".into()),
            ..Default::default()
        });
        let json = prefill_to_json(&prefill);
        assert_eq!(json["slug"], "openai");
        assert_eq!(json["label"], "test");
    }

    #[test]
    fn prefill_to_json_rotate_has_correct_fields() {
        let prefill = PrefillData::Rotate(RotatePrefill {
            resource_id: "r1".into(),
            display_name: "key1".into(),
        });
        let json = prefill_to_json(&prefill);
        assert_eq!(json["resource_id"], "r1");
        assert_eq!(json["display_name"], "key1");
    }

    #[test]
    fn explicit_no_expiry_survives_local_prefill_and_body_allowlist() {
        let value = prefill_to_json(&PrefillData::ApiKeyCreate(ApiKeyCreatePrefill {
            expires_in_days: Some(0),
            ..Default::default()
        }));
        assert_eq!(value["never_expires"], true);
        let routes = allowlist_for(FlowKind::ApiKeyCreate);
        let route = routes
            .iter()
            .find(|route| route.method == Method::POST && route.path_template == "/api/v1/api-keys")
            .unwrap();
        assert!(route.body_fields.contains(&"never_expires"));
    }

    #[test]
    fn prefill_to_json_api_key_create_includes_bools() {
        let prefill = PrefillData::ApiKeyCreate(ApiKeyCreatePrefill {
            allow_all_services: true,
            allow_auto_connected_services: true,
            ..Default::default()
        });
        let json = prefill_to_json(&prefill);
        assert_eq!(json["allow_all_services"], true);
        assert_eq!(json["allow_auto_connected_services"], true);
        assert_eq!(json["allow_all_nodes"], false);
    }

    #[test]
    fn prefill_to_json_developer_app_create_includes_uris() {
        let prefill = PrefillData::DeveloperAppCreate(DeveloperAppCreatePrefill {
            redirect_uris: vec!["https://a.com".into()],
            default_service_catalog_slugs: vec!["llm-openai".into()],
            ..Default::default()
        });
        let json = prefill_to_json(&prefill);
        let uris = json["redirect_uris"].as_array().unwrap();
        assert_eq!(uris.len(), 1);
        assert_eq!(
            json["default_service_catalog_slugs"],
            serde_json::json!(["llm-openai"])
        );
    }

    #[test]
    fn prefill_to_json_service_account_create_includes_rate_limit() {
        let prefill = PrefillData::ServiceAccountCreate(ServiceAccountCreatePrefill {
            rate_limit_override: Some(50),
            ..Default::default()
        });
        let json = prefill_to_json(&prefill);
        assert_eq!(json["rate_limit_override"], 50);
    }

    #[test]
    fn prefill_to_json_mfa_setup_is_empty_object() {
        let prefill = PrefillData::MfaSetup(MfaSetupPrefill {});
        let json = prefill_to_json(&prefill);
        assert!(json.as_object().unwrap().is_empty());
    }

    #[test]
    fn classify_keys_response_post_unknown_status_is_none() {
        let body = json!({"id": "x", "status": "revoked"});
        assert_eq!(
            classify_keys_response(&Method::POST, "/api/v1/keys", &body),
            KeysResponseSignal::None
        );
    }

    #[test]
    fn proxy_error_response_returns_json_body() {
        let resp = proxy_error_response(StatusCode::BAD_GATEWAY, "err", "msg", "detail".into());
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    #[test]
    fn heartbeat_watchdog_dead_uses_rotation_window() {
        let started = Instant::now();
        let beat = started + Duration::from_secs(1);
        assert!(!heartbeat_watchdog_dead(
            started,
            Some(beat),
            HEARTBEAT_DEAD_AFTER_ROTATION,
            beat + HEARTBEAT_DEAD_AFTER_ROTATION - Duration::from_millis(1)
        ));
        assert!(heartbeat_watchdog_dead(
            started,
            Some(beat),
            HEARTBEAT_DEAD_AFTER_ROTATION,
            beat + HEARTBEAT_DEAD_AFTER_ROTATION + Duration::from_millis(1)
        ));
    }
}
