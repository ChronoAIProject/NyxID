use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::HeaderName,
    middleware,
    response::IntoResponse,
    routing::{delete, get, patch, post, put},
};
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};

use crate::AppState;
use crate::handlers;
use crate::mw::auth::{
    reject_api_key_tokens, reject_delegated_tokens, reject_relay_tokens,
    reject_service_account_tokens,
};

macro_rules! register_billing_routes {
    ($router:expr; $(($path:literal, $public_path:literal, $handler:literal, $method_router:expr, $policy:expr)),+ $(,)?) => {
        $router$(.route($path, $method_router.layer(axum::Extension($policy))))+
    };
}

#[cfg(test)]
macro_rules! collect_billing_route_specs {
    ($router:expr; $(($path:literal, $public_path:literal, $handler:literal, $method_router:expr, $policy:expr)),+ $(,)?) => {{
        let _ = $router;
        vec![$(
            crate::services::billing::route_inventory::BillingRouteSpec {
                handler: $handler,
                route: $public_path,
                policy: $policy,
            }
        ),+]
    }};
}

macro_rules! model_contract_metadata_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router; (
            "/platform-models/contracts", "/api/v1/admin/platform-models/contracts",
            "handlers::platform_models::certified_contracts", get(handlers::platform_models::certified_contracts),
            crate::services::billing::route_inventory::BillingRoutePolicy::Exempt("Certified contract metadata; no downstream request")
        ))
    };
}

macro_rules! llm_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/credit-eligibility", "/api/v1/llm/credit-eligibility",
                "handlers::model_credit_eligibility::observe",
                post(handlers::model_credit_eligibility::observe).route_layer(
                    DefaultBodyLimit::max(crate::services::model_credit_eligibility::MAX_BODY_SIZE)
                ),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt("Read-only funding observation; no downstream request")
            ),
            (
                "/gateway/v1/{*path}",
                "/api/v1/llm/gateway/v1/{*path}",
                "handlers::llm_gateway::gateway_request",
                // Personal subscriptions reach the direct proxy through this gateway.
                // Start the scope before the AuthUser extractor runs.
                axum::routing::any(handlers::llm_gateway::gateway_request).layer::<_, std::convert::Infallible>(
                    middleware::from_fn(|request, next: middleware::Next| {
                        crate::mw::request_trace::proxy_phases(next.run(request))
                    }),
                ),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::LlmGateway
                )
            ),
            (
                "/{provider_slug}/v1/{*path}",
                "/api/v1/llm/{provider_slug}/v1/{*path}",
                "handlers::llm_gateway::llm_proxy_request",
                axum::routing::any(handlers::llm_gateway::llm_proxy_request),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::LlmProvider
                )
            ),
            (
                "/models", "/api/v1/llm/models", "handlers::platform_models::public_list",
                get(handlers::platform_models::public_list),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt("Platform model metadata; no downstream request")
            ),
            (
                "/pools", "/api/v1/llm/pools", "handlers::llm_gateway::pool_aliases",
                get(handlers::llm_gateway::pool_aliases),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt("AI pool alias discovery; no downstream request")
            ),
            (
                "/status",
                "/api/v1/llm/status",
                "handlers::llm_gateway::llm_status",
                get(handlers::llm_gateway::llm_status),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "control-plane discovery; no downstream request"
                )
            ),
        )
    };
}

macro_rules! public_nyxbot_model_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/public-nyxbot/models/{service_id}/{*path}",
                "/api/v1/public-nyxbot/models/{service_id}/{*path}",
                "handlers::platform_public_model::dispatch",
                post(handlers::platform_public_model::dispatch),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
        )
    };
}

macro_rules! proxy_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/proxy/nyxbot-voice/{service_id}/{*path}",
                "/api/v1/proxy/nyxbot-voice/{service_id}/{*path}",
                "handlers::assistant_voice::internal::service_request",
                axum::routing::any(handlers::assistant_voice::internal::service_request),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "Voice runtime owns call usage and settlement"
                )
            ),
            (
                "/proxy/nyxbot-voice/{service_id}",
                "/api/v1/proxy/nyxbot-voice/{service_id}",
                "handlers::assistant_voice::internal::service_root",
                axum::routing::any(handlers::assistant_voice::internal::service_root),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "Voice service root has no operation"
                )
            ),
            (
                "/proxy/nyxbot-voice/{service_id}/",
                "/api/v1/proxy/nyxbot-voice/{service_id}/",
                "handlers::assistant_voice::internal::service_root",
                axum::routing::any(handlers::assistant_voice::internal::service_root),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "Voice service root has no operation"
                )
            ),
            (
                "/permission-execution/rest/{*path}",
                "/api/v1/permission-execution/rest/{*path}",
                "handlers::permission_keys::rest",
                axum::routing::any(handlers::permission_keys::rest),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/permission-execution/mcp",
                "/api/v1/permission-execution/mcp",
                "handlers::permission_keys::mcp",
                post(handlers::permission_keys::mcp),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/proxy/s/{slug}/{*path}",
                "/api/v1/proxy/s/{slug}/{*path}",
                "handlers::proxy::proxy_request_by_slug",
                axum::routing::any(handlers::proxy::proxy_request_by_slug),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/proxy/s/{slug}",
                "/api/v1/proxy/s/{slug}",
                "handlers::proxy::proxy_request_by_slug_root",
                axum::routing::any(handlers::proxy::proxy_request_by_slug_root),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                // Same root as `/proxy/s/{slug}`: a catch-all never matches an
                // empty tail, so without this the trailing-slash spelling fell
                // through to `/proxy/{service_id}/{*path}` with service "s".
                "/proxy/s/{slug}/",
                "/api/v1/proxy/s/{slug}/",
                "handlers::proxy::proxy_request_by_slug_root",
                axum::routing::any(handlers::proxy::proxy_request_by_slug_root),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/proxy/{service_id}/{*path}",
                "/api/v1/proxy/{service_id}/{*path}",
                "handlers::proxy::proxy_request",
                axum::routing::any(handlers::proxy::proxy_request),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/proxy/{service_id}",
                "/api/v1/proxy/{service_id}",
                "handlers::proxy::proxy_request_root",
                axum::routing::any(handlers::proxy::proxy_request_root),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/proxy/{service_id}/",
                "/api/v1/proxy/{service_id}/",
                "handlers::proxy::proxy_request_root",
                axum::routing::any(handlers::proxy::proxy_request_root),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/proxy/services",
                "/api/v1/proxy/services",
                "handlers::proxy::list_proxy_services",
                get(handlers::proxy::list_proxy_services),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "control-plane discovery; no downstream request"
                )
            ),
        )
    };
}

macro_rules! workspace_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/nyxagent/workspaces",
                "/api/v1/assistant/nyxagent/workspaces",
                "handlers::assistant_workspaces::change",
                get(handlers::assistant_workspaces::read)
                    .post(handlers::assistant_workspaces::change)
                    .route_layer(DefaultBodyLimit::max(96 * 1024)),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt("Personal GitHub webhook setup in Workspaces")
            )
        )
    };
}

macro_rules! assistant_direct_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/nyxagent/invocations",
                "/api/v1/assistant/nyxagent/invocations",
                "handlers::assistant_invocations::create",
                post(handlers::assistant_invocations::create),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(crate::services::billing::BillingIngress::Proxy)
            ),
            (
                "/nyxagent/turns",
                "/api/v1/assistant/nyxagent/turns",
                "handlers::assistant_nyxagent::turns",
                post(handlers::assistant_nyxagent::turns),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/nyxagent/conversations/{id}/steer",
                "/api/v1/assistant/nyxagent/conversations/{id}/steer",
                "handlers::assistant_nyxagent::steer",
                post(handlers::assistant_nyxagent::steer),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(crate::services::billing::BillingIngress::Proxy)
            ),
            (
                "/nyxagent/conversations/{id}/capabilities",
                "/api/v1/assistant/nyxagent/conversations/{id}/capabilities",
                "handlers::assistant_nyxagent::capabilities",
                get(handlers::assistant_nyxagent::capabilities),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(crate::services::billing::BillingIngress::Proxy)
            ),
            (
                "/nyxagent/models",
                "/api/v1/assistant/nyxagent/models",
                "handlers::assistant_nyxagent::models",
                get(handlers::assistant_nyxagent::models),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/nyxagent/conversations/{id}",
                "/api/v1/assistant/nyxagent/conversations/{id}",
                "handlers::assistant_nyxagent::delete",
                delete(handlers::assistant_nyxagent::delete),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/direct/completions",
                "/api/v1/assistant/direct/completions",
                "handlers::assistant_direct::completions",
                post(handlers::assistant_direct::completions),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
        )
    };
}

macro_rules! credential_check_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/providers/codex-connection/verify",
                "/api/v1/providers/codex-connection/verify",
                "handlers::codex_connection::verify",
                post(handlers::codex_connection::verify),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
            (
                "/keys/{key_id}/verify",
                "/api/v1/keys/{key_id}/verify",
                "handlers::credential_verification::check",
                post(handlers::credential_verification::check),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy
                )
            ),
        )
    };
}

macro_rules! ssh_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/ssh/{service_id}/exec",
                "/api/v1/ssh/{service_id}/exec",
                "handlers::ssh_exec::ssh_exec",
                post(handlers::ssh_exec::ssh_exec),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::SshExec
                )
            ),
            (
                "/ssh/{service_id}",
                "/api/v1/ssh/{service_id}",
                "handlers::ssh_tunnel::ssh_tunnel_ws",
                get(handlers::ssh_tunnel::ssh_tunnel_ws),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::SshTunnel
                )
            ),
            (
                "/ssh/{service_id}/terminal",
                "/api/v1/ssh/{service_id}/terminal",
                "handlers::ssh_web_terminal::ssh_web_terminal",
                get(handlers::ssh_web_terminal::ssh_web_terminal),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::SshWebTerminal
                )
            ),
            (
                "/ssh/{service_id}/certificate",
                "/api/v1/ssh/{service_id}/certificate",
                "handlers::ssh_tunnel::issue_ssh_certificate",
                post(handlers::ssh_tunnel::issue_ssh_certificate),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "credential control plane; no downstream SSH session"
                )
            ),
        )
    };
}

macro_rules! mcp_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/mcp",
                "/mcp (POST)",
                "handlers::mcp_transport::mcp_post",
                post(handlers::mcp_transport::mcp_post),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Mcp
                )
            ),
            (
                "/mcp",
                "/mcp (GET)",
                "handlers::mcp_transport::mcp_get",
                get(handlers::mcp_transport::mcp_get),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "session transport control; tool dispatch meters POST"
                )
            ),
            (
                "/mcp",
                "/mcp (DELETE)",
                "handlers::mcp_transport::mcp_delete",
                delete(handlers::mcp_transport::mcp_delete),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "session teardown; no downstream request"
                )
            ),
        )
    };
}

macro_rules! exact_service_approval_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/approvals/exact-service/requests",
                "/api/v1/approvals/exact-service/requests",
                "handlers::exact_service_approvals::create_request",
                post(handlers::exact_service_approvals::create_request),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "approval control plane; no downstream request"
                )
            ),
            (
                "/approvals/exact-service/requests/{request_id}/status",
                "/api/v1/approvals/exact-service/requests/{request_id}/status",
                "handlers::exact_service_approvals::observe_request",
                get(handlers::exact_service_approvals::observe_request),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "approval observation; no downstream request"
                )
            ),
            (
                "/approvals/exact-service/requests/{request_id}/redeem",
                "/api/v1/approvals/exact-service/requests/{request_id}/redeem",
                "handlers::exact_service_approvals::redeem_request",
                post(handlers::exact_service_approvals::redeem_request),
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Mcp
                )
            ),
        )
    };
}

macro_rules! public_proxy_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/public/s/{slug}/{*path}",
                "/public/s/{slug}/{*path}",
                "handlers::public_proxy::public_proxy_request",
                axum::routing::any(handlers::public_proxy::public_proxy_request),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "block-not-meter; billable anonymous services are invalid"
                )
            ),
            (
                "/public/s/{slug}",
                "/public/s/{slug}",
                "handlers::public_proxy::public_proxy_request_root",
                axum::routing::any(handlers::public_proxy::public_proxy_request_root),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "block-not-meter; billable anonymous services are invalid"
                )
            ),
            (
                "/public/s/{slug}/",
                "/public/s/{slug}/",
                "handlers::public_proxy::public_proxy_request_root",
                axum::routing::any(handlers::public_proxy::public_proxy_request_root),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "block-not-meter; billable anonymous services are invalid"
                )
            ),
        )
    };
}

macro_rules! public_mcp_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/public/mcp",
                "/public/mcp",
                "handlers::public_mcp::public_mcp_post",
                post(handlers::public_mcp::public_mcp_post),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "discovery-only; public tools/call never forwards"
                )
            ),
        )
    };
}

macro_rules! oracle_billing_routes {
    ($apply:ident, $router:expr) => {
        $apply!($router;
            (
                "/pools/{id_or_slug}/tasks",
                "/api/v1/oracle/pools/{id_or_slug}/tasks",
                "handlers::oracle_tasks::submit_task",
                post(handlers::oracle_tasks::submit_task),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "user-supplied browser worker capacity"
                )
            ),
            (
                "/pools/{id_or_slug}/attach",
                "/api/v1/oracle/pools/{id_or_slug}/attach",
                "handlers::oracle_tasks::attach_conversation",
                post(handlers::oracle_tasks::attach_conversation),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "user-supplied browser worker capacity"
                )
            ),
            (
                "/pools/{id_or_slug}/extract",
                "/api/v1/oracle/pools/{id_or_slug}/extract",
                "handlers::oracle_tasks::extract_url",
                post(handlers::oracle_tasks::extract_url),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "user-supplied browser worker capacity"
                )
            ),
            (
                "/pools/{id_or_slug}/status",
                "/api/v1/oracle/pools/{id_or_slug}/status",
                "handlers::oracle_tasks::pool_status",
                get(handlers::oracle_tasks::pool_status),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "relay control plane; no downstream dispatch"
                )
            ),
            (
                "/tasks/{task_id}",
                "/api/v1/oracle/tasks/{task_id}",
                "handlers::oracle_tasks::get_task",
                get(handlers::oracle_tasks::get_task),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "relay control plane; no downstream dispatch"
                )
            ),
            (
                "/tasks/{task_id}/cancel",
                "/api/v1/oracle/tasks/{task_id}/cancel",
                "handlers::oracle_tasks::cancel_task",
                post(handlers::oracle_tasks::cancel_task),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "relay control plane; no downstream dispatch"
                )
            ),
            (
                "/sessions",
                "/api/v1/oracle/sessions",
                "handlers::oracle_tasks::list_sessions",
                get(handlers::oracle_tasks::list_sessions),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "relay control plane; no downstream dispatch"
                )
            ),
            (
                "/sessions/{conversation_id}",
                "/api/v1/oracle/sessions/{conversation_id}",
                "handlers::oracle_tasks::get_session",
                get(handlers::oracle_tasks::get_session),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "relay control plane; no downstream dispatch"
                )
            ),
            (
                "/sessions/{conversation_id}/close",
                "/api/v1/oracle/sessions/{conversation_id}/close",
                "handlers::oracle_tasks::close_session",
                post(handlers::oracle_tasks::close_session),
                crate::services::billing::route_inventory::BillingRoutePolicy::Exempt(
                    "relay control plane; no downstream dispatch"
                )
            ),
        )
    };
}

#[cfg(test)]
pub(crate) fn mounted_billing_route_inventory()
-> Vec<crate::services::billing::route_inventory::BillingRouteSpec> {
    let mut routes = llm_billing_routes!(collect_billing_route_specs, ());
    routes.extend(model_contract_metadata_routes!(
        collect_billing_route_specs,
        ()
    ));
    routes.extend(credential_check_billing_routes!(
        collect_billing_route_specs,
        ()
    ));
    routes.extend(proxy_billing_routes!(collect_billing_route_specs, ()));
    routes.extend(public_nyxbot_model_billing_routes!(
        collect_billing_route_specs,
        ()
    ));
    routes.extend(workspace_billing_routes!(collect_billing_route_specs, ()));
    routes.extend(assistant_direct_billing_routes!(
        collect_billing_route_specs,
        ()
    ));
    routes.extend(ssh_billing_routes!(collect_billing_route_specs, ()));
    routes.extend(mcp_billing_routes!(collect_billing_route_specs, ()));
    routes.extend(exact_service_approval_billing_routes!(
        collect_billing_route_specs,
        ()
    ));
    routes.extend(public_proxy_billing_routes!(
        collect_billing_route_specs,
        ()
    ));
    routes.extend(public_mcp_billing_routes!(collect_billing_route_specs, ()));
    routes.extend(oracle_billing_routes!(collect_billing_route_specs, ()));
    routes
}

/// Per RFC 9207 / OAuth 2.0 for Browser-Based Apps, the token endpoint,
/// userinfo endpoint, and discovery documents MUST be accessible from any
/// origin so that public SPA clients can call them directly.
fn oauth_public_cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::any())
        .allow_methods(AllowMethods::list([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::OPTIONS,
        ]))
        .allow_headers(AllowHeaders::list([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::AUTHORIZATION,
            axum::http::header::ACCEPT,
            HeaderName::from_static("dpop"),
        ]))
}

/// NyxID's built-in oracle relay is permanently retired. Every consumer and
/// worker route under `/api/v1/oracle` answers 410 `oracle_retired` before any
/// handler runs, so a caller that still has the old API wired in learns there
/// is nothing to retry. The routes stay registered: the billing route
/// inventory, the auth layers and the handler modules are unchanged.
async fn retire_builtin_oracle(
    _request: axum::extract::Request,
    _next: middleware::Next,
) -> axum::response::Response {
    crate::errors::AppError::OracleRetired.into_response()
}

/// Build two routers: (public OAuth / .well-known, private API).
///
/// The caller must attach separate CORS layers to each before merging.
/// Public OAuth endpoints allow any origin (per RFC 9207) while private
/// API endpoints restrict origin to FRONTEND_URL.
///
/// The no-state builder remains for integration tests and compatibility
/// callers that attach application state themselves; production uses
/// `build_router_with_state` for state-aware authentication middleware.
#[allow(dead_code)]
pub fn build_router() -> (Router<AppState>, Router<AppState>) {
    build_router_internal(None)
}

/// Build the production router with state-aware authentication middleware.
pub fn build_router_with_state(state: AppState) -> (Router<AppState>, Router<AppState>) {
    build_router_internal(Some(state))
}

fn build_router_internal(router_state: Option<AppState>) -> (Router<AppState>, Router<AppState>) {
    let mfa_routes = Router::new()
        .route("/setup", post(handlers::mfa::setup))
        .route("/confirm", post(handlers::mfa::confirm))
        .route("/verify", post(handlers::mfa::verify_http))
        .route("/step-up", post(handlers::mfa::step_up))
        .route("/cancel", post(handlers::mfa::cancel))
        .route("/disable", post(handlers::mfa::disable));

    let auth_routes = Router::new()
        .route("/browser-sso/start", get(handlers::browser_sso::start))
        .route(
            "/browser-sso/callback",
            get(handlers::browser_sso::callback),
        )
        .route("/register", post(handlers::auth::register))
        .route("/login", post(handlers::auth::login_http))
        .route("/logout", post(handlers::auth::logout))
        .route("/refresh", post(handlers::auth::refresh))
        .route("/cli-token", post(handlers::auth::cli_token))
        .route(
            "/cli-code/redeem",
            post(handlers::social_auth::redeem_cli_code),
        )
        .route("/verify-email", post(handlers::auth::verify_email))
        .route(
            "/resend-verification",
            post(handlers::email_verification::resend),
        )
        .route("/forgot-password", post(handlers::auth::forgot_password))
        .route("/reset-password", post(handlers::auth::reset_password))
        .route("/password/change", post(handlers::auth::change_password))
        .route("/setup", post(handlers::auth::setup))
        .route(
            "/social/{provider}/mobile-code",
            get(handlers::social_auth::authorize_mobile_code),
        )
        .route(
            "/social/mobile-code/redeem",
            post(handlers::social_auth::redeem_mobile_code),
        )
        .route(
            "/social/continue",
            get(handlers::social_auth::continue_signup),
        )
        .route(
            "/social/{provider}",
            get(handlers::social_auth::authorize).post(handlers::social_auth::register),
        )
        .route(
            "/social/apple/callback",
            post(handlers::social_auth::apple_callback),
        )
        .route(
            "/social/{provider}/callback",
            get(handlers::social_auth::callback),
        )
        .nest("/mfa", mfa_routes);

    let user_routes = Router::new()
        .route(
            "/me/crash-reports",
            post(handlers::crash_reports::ingest)
                .layer(axum::extract::DefaultBodyLimit::max(65536)),
        )
        .route(
            "/me/analytics/events",
            post(handlers::users::capture_analytics).layer(handlers::users::analytics_body_limit()),
        )
        .route(
            "/me/preferences/analytics",
            get(handlers::users::get_analytics_consent).put(handlers::users::set_analytics_consent),
        )
        .route(
            "/me/preferences/analytics/web-pageviews",
            put(handlers::users::set_web_pageview_consent),
        )
        .route("/me/export", post(handlers::users::export_me))
        .route(
            "/me/security",
            put(handlers::users::save_security_preferences),
        )
        .route("/me", put(handlers::users::update_me))
        .route("/me", delete(handlers::users::delete_me))
        .route(
            "/me/workspaces",
            get(handlers::assistant_workspaces::deletion_preview),
        )
        .route(
            "/me/preferences/services",
            put(handlers::users::save_services_view),
        )
        .route(
            "/me/preferences/service-views",
            put(handlers::users::save_service_views),
        )
        .route(
            "/me/quick-access",
            get(handlers::users::get_quick_access)
                .put(handlers::users::save_quick_access)
                .delete(handlers::users::reset_quick_access),
        )
        // Assistant postcondition evidence. These MUST be mounted on the
        // production router: a browser journey that proves success by a 404
        // cannot distinguish "resource absent" from "route absent", so an
        // unmounted evidence route makes every absence proof vacuous.
        .route(
            "/me/authorization",
            get(handlers::users::get_account_authorization),
        )
        .route(
            "/me/onboarding/complete",
            post(handlers::users::complete_onboarding),
        )
        .route(
            "/me/broker-bindings",
            get(handlers::broker_bindings::list_my_broker_bindings),
        )
        .route(
            "/me/broker-bindings/{binding_hash}",
            delete(handlers::broker_bindings::revoke_my_broker_binding),
        )
        .route("/me/consents", get(handlers::consent::list_my_consents))
        .route(
            "/me/app-consent/prepare",
            post(handlers::oauth_app_consent::prepare),
        )
        .route(
            "/me/app-consent/allow",
            post(handlers::oauth_app_consent::allow),
        )
        .route(
            "/me/app-consent/retry",
            post(handlers::oauth_app_consent::retry),
        )
        .route(
            "/me/oauth-machine-consent-requests",
            post(handlers::oauth::prepare_machine_consent),
        )
        .route(
            "/me/consents/{client_id}/machine-grant",
            get(handlers::machine_external_grant::get_oauth)
                .put(handlers::machine_external_grant::put_oauth)
                .delete(handlers::machine_external_grant::revoke_oauth),
        )
        .route(
            "/me/oauth-consent-requests/{handle}",
            get(handlers::oauth::get_consent_request),
        )
        .route(
            "/me/consents/{client_id}/authorization",
            get(handlers::consent::get_my_consent_authorization),
        )
        .route(
            "/me/consents/{client_id}",
            delete(handlers::consent::revoke_my_consent),
        );

    let api_key_routes = Router::new()
        .route(
            "/{key_id}/machine-grant",
            get(handlers::machine_external_grant::get_key)
                .put(handlers::machine_external_grant::put_key)
                .delete(handlers::machine_external_grant::revoke_key),
        )
        .route(
            "/{key_id}/credentials",
            get(handlers::auth_agent_key::list_credentials),
        )
        .route(
            "/{key_id}/credentials/{credential_id}",
            delete(handlers::auth_agent_key::revoke_credential),
        )
        .route("/", get(handlers::api_keys::list_keys))
        .route("/", post(handlers::api_keys::create_key))
        .route("/scope-plan", post(handlers::api_keys::plan_key_scope))
        .route("/usage", get(handlers::api_keys::list_key_usage))
        .route(
            "/{key_id}",
            get(handlers::api_keys::get_key)
                .put(handlers::api_keys::update_key)
                .delete(handlers::api_keys::delete_key),
        )
        // Authorization-evidence projection of `/{key_id}`; see the note on
        // the equivalent unified-key route.
        .route(
            "/{key_id}/authorization",
            get(handlers::api_keys::get_key_authorization),
        )
        .route("/{key_id}/usage", get(handlers::api_keys::get_key_usage))
        .route("/{key_id}/rotate", post(handlers::api_keys::rotate_key))
        .route(
            "/{key_id}/durable-grants",
            get(handlers::api_keys::list_durable_grants),
        )
        .route(
            "/{key_id}/durable-grants/reauthorize",
            post(handlers::api_keys::reauthorize_durable_grants),
        )
        .route(
            "/{key_id}/durable-grants/{grant_id}/revoke",
            post(handlers::api_keys::revoke_durable_grant),
        )
        .route(
            "/{key_id}/operations",
            get(handlers::api_keys::list_key_operations),
        )
        .route(
            "/{key_id}/operations/{service_id}",
            put(handlers::api_keys::set_key_operations_http),
        )
        .route(
            "/{key_id}/bindings",
            get(handlers::agent_bindings::list_bindings)
                .post(handlers::agent_bindings::create_binding),
        )
        .route(
            "/{key_id}/bindings/by-service/{user_service_id}/authorization",
            get(handlers::agent_bindings::get_binding_authorization_by_service),
        )
        .route(
            "/{key_id}/bindings/{binding_id}/authorization",
            get(handlers::agent_bindings::get_binding_authorization),
        )
        .route(
            "/{key_id}/bindings/{binding_id}",
            delete(handlers::agent_bindings::delete_binding),
        );

    let service_routes = Router::new()
        .route(
            "/{service_id}/icon",
            post(handlers::catalog_icons::upload_tool).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/{service_id}/concurrency",
            get(handlers::service_concurrency::get).put(handlers::service_concurrency::put),
        )
        .route("/", get(handlers::services::list_services))
        .route("/", post(handlers::services::create_service_request))
        .route("/{service_id}", get(handlers::services::get_service))
        .route(
            "/{service_id}",
            put(handlers::services::update_service_request),
        )
        .route("/{service_id}", delete(handlers::services::delete_service))
        .route(
            "/{service_id}/resync-identity",
            post(handlers::services::resync_service_identity),
        )
        .route(
            "/{service_id}/oidc-credentials",
            get(handlers::services::get_oidc_credentials),
        )
        .route(
            "/{service_id}/redirect-uris",
            put(handlers::services::update_redirect_uris),
        )
        .route(
            "/{service_id}/regenerate-secret",
            post(handlers::services::regenerate_oidc_secret),
        )
        .route(
            "/{service_id}/publication",
            post(handlers::endpoints::change_publication_bulk),
        )
        .route(
            "/{service_id}/endpoints/{endpoint_id}/publication",
            post(handlers::endpoints::change_publication),
        )
        .route(
            "/{service_id}/endpoints",
            get(handlers::endpoints::list_endpoints),
        )
        .route(
            "/{service_id}/endpoints",
            post(handlers::endpoints::create_endpoint),
        )
        .route(
            "/{service_id}/endpoints/{endpoint_id}",
            put(handlers::endpoints::update_endpoint),
        )
        .route(
            "/{service_id}/endpoints/{endpoint_id}",
            delete(handlers::endpoints::delete_endpoint),
        )
        .route(
            "/{service_id}/discover-endpoints",
            post(handlers::endpoints::discover_endpoints),
        )
        .route(
            "/{service_id}/anonymous-endpoints",
            get(handlers::admin_anonymous_endpoints::list_anonymous_endpoints)
                .post(handlers::admin_anonymous_endpoints::create_anonymous_endpoint),
        )
        .route(
            "/{service_id}/anonymous-endpoints/{rule_id}",
            put(handlers::admin_anonymous_endpoints::update_anonymous_endpoint)
                .delete(handlers::admin_anonymous_endpoints::delete_anonymous_endpoint),
        )
        .route(
            "/{service_id}/requirements",
            get(handlers::service_requirements::list_requirements),
        )
        .route(
            "/{service_id}/requirements",
            post(handlers::service_requirements::add_requirement),
        )
        .route(
            "/{service_id}/requirements/{requirement_id}",
            delete(handlers::service_requirements::remove_requirement),
        );

    let session_routes = Router::new()
        .route("/", get(handlers::sessions::list_sessions))
        .route("/{id}", delete(handlers::sessions::revoke_own_session));

    let connection_routes = Router::new()
        .route("/", get(handlers::connections::list_connections))
        .route(
            "/{service_id}",
            post(handlers::connections::connect_service),
        )
        .route(
            "/{service_id}",
            delete(handlers::connections::disconnect_service),
        )
        .route(
            "/{service_id}/credential",
            put(handlers::connections::update_connection_credential),
        )
        .route(
            "/{service_id}/authorization",
            get(handlers::connections::get_connection_authorization),
        );

    let provider_routes = Router::new()
        .route(
            "/{provider_id}/icon",
            post(handlers::catalog_icons::upload).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route("/", get(handlers::providers::list_providers))
        .route("/", post(handlers::providers::create_provider))
        .route("/my-tokens", get(handlers::user_tokens::list_my_tokens))
        .route(
            "/callback",
            get(handlers::user_tokens::generic_oauth_callback)
                .post(handlers::user_tokens::generic_oauth_callback_post),
        )
        .route(
            "/callback/continuation/{id}",
            post(handlers::user_tokens::preview_connector_continuation),
        )
        .route(
            "/callback/continuation/{id}/resume",
            get(handlers::user_tokens::resume_connector_continuation),
        )
        .route(
            "/callback/continuation/{id}/confirm",
            post(handlers::user_tokens::confirm_connector_continuation),
        )
        .route(
            "/{provider_id}/services",
            get(handlers::providers::list_linked_services),
        )
        .route(
            "/{provider_id}/services/{service_id}",
            put(handlers::providers::link_service),
        )
        .route("/{provider_id}", get(handlers::providers::get_provider))
        .route("/{provider_id}", put(handlers::providers::update_provider))
        .route(
            "/{provider_id}",
            delete(handlers::providers::delete_provider),
        )
        .route(
            "/{provider_id}/connect/api-key",
            post(handlers::user_tokens::connect_api_key),
        )
        .route(
            "/{provider_id}/connect/oauth",
            get(handlers::user_tokens::initiate_oauth_connect),
        )
        .route(
            "/{provider_id}/callback",
            get(handlers::user_tokens::oauth_callback),
        )
        .route(
            "/{provider_id}/connect/device-code/initiate",
            post(handlers::user_tokens::request_device_code),
        )
        .route(
            "/{provider_id}/connect/device-code/poll",
            post(handlers::user_tokens::poll_device_code),
        )
        .route(
            "/{provider_id}/connect/telegram",
            get(handlers::user_tokens::get_telegram_connect_config),
        )
        .route(
            "/{provider_id}/connect/telegram/callback",
            post(handlers::user_tokens::telegram_callback),
        )
        .route(
            "/{provider_id}/disconnect",
            delete(handlers::user_tokens::disconnect_provider),
        )
        .route(
            "/{provider_id}/authorization",
            get(handlers::user_tokens::get_provider_token_authorization),
        )
        .route(
            "/{provider_id}/refresh",
            post(handlers::user_tokens::manual_refresh),
        )
        .route(
            "/{provider_id}/credentials",
            get(handlers::user_credentials::get_my_credentials)
                .put(handlers::user_credentials::set_my_credentials)
                .delete(handlers::user_credentials::delete_my_credentials),
        )
        .route(
            "/{provider_id}/credentials/authorization",
            get(handlers::user_credentials::get_my_credentials_authorization),
        );

    // TODO(M-7): LLM endpoints share the global rate limiter. Consider adding a
    // dedicated, more restrictive per-user rate limiter for LLM routes (e.g., 5
    // req/s per user) to prevent API quota burn and separate LLM traffic from
    // lightweight auth requests.
    let llm_routes = llm_billing_routes!(register_billing_routes, Router::new()).layer(
        middleware::from_fn(handlers::proxy::ingress::approval_wait_budget),
    );

    let sa_admin_routes = Router::new()
        .route(
            "/{sa_id}/key-read-grant",
            get(handlers::service_account_key_reads::get_grant)
                .put(handlers::service_account_key_reads::issue_grant)
                .delete(handlers::service_account_key_reads::revoke_grant),
        )
        .route(
            "/{sa_id}/curation-grant",
            post(handlers::admin_service_accounts::issue_curation_grant)
                .delete(handlers::admin_service_accounts::revoke_curation_grant),
        )
        .route(
            "/",
            get(handlers::admin_service_accounts::list_service_accounts)
                .post(handlers::admin_service_accounts::create_service_account),
        )
        .route(
            "/{sa_id}",
            get(handlers::admin_service_accounts::get_service_account)
                .put(handlers::admin_service_accounts::update_service_account)
                .delete(handlers::admin_service_accounts::delete_service_account),
        )
        .route(
            "/{sa_id}/authorization",
            get(handlers::admin_service_accounts::get_service_account_authorization),
        )
        .route(
            "/{sa_id}/rotate-secret",
            post(handlers::admin_service_accounts::rotate_secret),
        )
        .route(
            "/{sa_id}/revoke-tokens",
            post(handlers::admin_service_accounts::revoke_tokens),
        )
        .route(
            "/{sa_id}/providers",
            get(handlers::admin_sa_providers::list_sa_providers),
        )
        .route(
            "/{sa_id}/providers/{provider_id}/connect/api-key",
            post(handlers::admin_sa_providers::connect_api_key_for_sa),
        )
        // OAuth-connect on behalf of a service account is a state-mutating
        // action (creates an OAuth state row, emits an audit entry). It is
        // mounted as POST under the new route. The legacy GET form is kept
        // for one release of back-compat with older frontends/CLIs and will
        // be removed in a future release. Both methods route to the same
        // handler, which keeps `require_admin` (NOT `require_admin_or_operator`)
        // because operator is a read-only role.
        .route(
            "/{sa_id}/providers/{provider_id}/connect/oauth",
            post(handlers::admin_sa_providers::initiate_oauth_for_sa)
                .get(handlers::admin_sa_providers::initiate_oauth_for_sa),
        )
        .route(
            "/{sa_id}/providers/{provider_id}/connect/device-code/initiate",
            post(handlers::admin_sa_providers::initiate_device_code_for_sa),
        )
        .route(
            "/{sa_id}/providers/{provider_id}/connect/device-code/poll",
            post(handlers::admin_sa_providers::poll_device_code_for_sa),
        )
        .route(
            "/{sa_id}/providers/{provider_id}/disconnect",
            delete(handlers::admin_sa_providers::disconnect_sa_provider),
        )
        .route(
            "/{sa_id}/connections",
            get(handlers::admin_sa_connections::list_sa_connections),
        )
        .route(
            "/{sa_id}/connections/{service_id}",
            post(handlers::admin_sa_connections::connect_sa_service)
                .delete(handlers::admin_sa_connections::disconnect_sa_service),
        )
        .route(
            "/{sa_id}/connections/{service_id}/credential",
            put(handlers::admin_sa_connections::update_sa_connection_credential),
        );

    let admin_routes = model_contract_metadata_routes!(register_billing_routes, Router::new())
        .route(
            "/workspace-erasures",
            get(handlers::assistant_workspaces::erasures)
                .post(handlers::assistant_workspaces::manage_erasures),
        )
        .route(
            "/personal-erasure/orphans",
            post(handlers::admin_personal_erasure::orphan_sweep),
        )
        .route(
            "/personal-erasure/orphans/{job_id}",
            get(handlers::admin_personal_erasure::orphan_sweep_status),
        )
        .route(
            "/platform-models/credentials",
            get(handlers::platform_models::credentials::list)
                .post(handlers::platform_models::credentials::create_request),
        )
        .route(
            "/platform-models/credentials/{id}",
            get(handlers::platform_models::credentials::get)
                .put(handlers::platform_models::credentials::update_request),
        )
        .route(
            "/platform-models/offerings",
            get(handlers::platform_models::credentials::offerings)
                .post(handlers::platform_models::credentials::create_offering),
        )
        .route(
            "/platform-models/{id}/tariffs/{tariff_id}/retire",
            post(handlers::platform_models::retire_tariff),
        )
        .route(
            "/platform-models/{id}/tariffs",
            get(handlers::platform_models::tariffs).post(handlers::platform_models::create_tariff),
        )
        .route(
            "/platform-models",
            get(handlers::platform_models::admin_list).post(handlers::platform_models::create),
        )
        .route(
            "/platform-models/{id}",
            get(handlers::platform_models::admin_get).put(handlers::platform_models::update),
        )
        .route(
            "/platform-models/{id}/entitlements",
            put(handlers::platform_models::entitlements),
        )
        .route(
            "/platform-models/{id}/routes",
            put(handlers::platform_models::routes),
        )
        .route(
            "/platform-models/{id}/access",
            get(handlers::platform_models::explain),
        )
        .merge(if router_state.is_some() {
            Router::new()
                .route(
                    "/platform-bots/{id}/runtime",
                    get(handlers::platform_bots::get_runtime)
                        .put(handlers::platform_bots::put_runtime),
                )
                .route(
                    "/platform-bots/{id}/runtime/clear-emergency-stop",
                    post(handlers::platform_bots::clear_runtime_emergency_stop),
                )
                .route(
                    "/platform-bots/{id}/public/profiles",
                    post(handlers::platform_bots::discover_public_profiles),
                )
                .route(
                    "/platform-bots/{id}/public/readiness",
                    post(handlers::platform_bots::probe_public_readiness),
                )
        } else {
            Router::new()
        })
        .route("/channel-bots", get(handlers::channel_bots::admin_list))
        .route(
            "/channel-bots/webhook-rejections",
            get(handlers::channel_bots::admin_webhook_rejections),
        )
        .route(
            "/channel-bots/{id}/health",
            get(handlers::channel_bots::admin_health),
        )
        .route(
            "/ownership/{kind}",
            get(handlers::admin_ownership::list_resources),
        )
        .route(
            "/ownership/{kind}/{id}/preview",
            post(handlers::admin_ownership::preview),
        )
        .route(
            "/ownership/{kind}/{id}/transfer",
            post(handlers::admin_ownership::transfer),
        )
        .route(
            "/feature-flags",
            get(handlers::admin_feature_flags::list_feature_flags)
                .post(handlers::admin_feature_flags::create_feature_flag),
        )
        .route(
            "/crash-reports/summary",
            get(handlers::crash_reports::summary),
        )
        .route("/crash-reports", get(handlers::crash_reports::list))
        .route(
            "/crash-reports/releases",
            post(handlers::crash_reports::register_release),
        )
        .route("/crash-reports/{id}", get(handlers::crash_reports::detail))
        .route(
            "/security-readiness",
            get(handlers::health::security_readiness),
        )
        .route(
            "/automation-continuations/readiness",
            get(handlers::health::automation_continuations),
        )
        .route(
            "/feature-flag-access",
            get(handlers::admin_feature_flags::list_feature_flag_access),
        )
        .route(
            "/feature-flag-targets",
            get(handlers::admin_feature_flags::list_feature_flag_targets),
        )
        .route(
            "/feature-flags/{flag_key}",
            put(handlers::admin_feature_flags::set_feature_flag)
                .delete(handlers::admin_feature_flags::clear_feature_flag),
        )
        .route(
            "/feature-flags/{flag_key}/metadata",
            put(handlers::admin_feature_flags::update_feature_flag_metadata)
                .patch(handlers::admin_feature_flags::patch_feature_flag_metadata),
        )
        .route(
            "/feature-flags/nyxbot-guest-audience/pilot",
            get(handlers::admin_feature_flags::get_channel_guest_pilot)
                .put(handlers::admin_feature_flags::set_channel_guest_pilot),
        )
        .route(
            "/feature-flags/{flag_key}/history",
            get(handlers::admin_feature_flags::list_feature_flag_history),
        )
        .route(
            "/users",
            get(handlers::admin::list_users).post(handlers::admin::create_user),
        )
        .route(
            "/users/{user_id}",
            get(handlers::admin::get_user)
                .put(handlers::admin::update_user)
                .delete(handlers::admin::delete_user),
        )
        .route(
            "/users/{user_id}/analytics-dispatches",
            get(handlers::admin::analytics_dispatches),
        )
        .route(
            "/users/{user_id}/analytics-dispatches/reconcile",
            post(handlers::admin::reconcile_analytics_dispatch),
        )
        .route(
            "/users/{user_id}/erasure",
            get(handlers::admin::erasure_status),
        )
        .route(
            "/users/{user_id}/erasure/retry",
            post(handlers::admin::erasure_retry),
        )
        .route(
            "/users/{user_id}/erasure/reconcile",
            post(handlers::admin::erasure_reconcile),
        )
        .route(
            "/users/{user_id}/role",
            patch(handlers::admin::set_user_role),
        )
        .route(
            "/users/{user_id}/status",
            patch(handlers::admin::set_user_status),
        )
        .route(
            "/users/{user_id}/reset-password",
            post(handlers::admin::force_password_reset),
        )
        .route(
            "/users/{user_id}/verify-email",
            patch(handlers::admin::verify_user_email),
        )
        .route(
            "/users/{user_id}/sessions",
            get(handlers::admin::list_user_sessions).delete(handlers::admin::revoke_user_sessions),
        )
        .route(
            "/users/{user_id}/roles",
            get(handlers::admin_roles::get_user_roles),
        )
        .route(
            "/users/{user_id}/roles/{role_id}",
            post(handlers::admin_roles::assign_role).delete(handlers::admin_roles::revoke_role),
        )
        .route(
            "/users/{user_id}/groups",
            get(handlers::admin_groups::get_user_groups),
        )
        .route(
            "/roles",
            get(handlers::admin_roles::list_roles).post(handlers::admin_roles::create_role),
        )
        .route(
            "/roles/{role_id}",
            get(handlers::admin_roles::get_role)
                .put(handlers::admin_roles::update_role)
                .delete(handlers::admin_roles::delete_role),
        )
        .route(
            "/roles/{role_id}/assign-bulk",
            post(handlers::admin_roles::bulk_assign_role),
        )
        .route(
            "/groups",
            get(handlers::admin_groups::list_groups).post(handlers::admin_groups::create_group),
        )
        .route(
            "/groups/{group_id}",
            get(handlers::admin_groups::get_group)
                .put(handlers::admin_groups::update_group)
                .delete(handlers::admin_groups::delete_group),
        )
        .route(
            "/groups/{group_id}/members",
            get(handlers::admin_groups::get_members),
        )
        .route(
            "/groups/{group_id}/members/{user_id}",
            post(handlers::admin_groups::add_member).delete(handlers::admin_groups::remove_member),
        )
        .route("/nodes", get(handlers::admin_nodes::admin_list_nodes))
        .route(
            "/nodes/{node_id}",
            get(handlers::admin_nodes::admin_get_node)
                .delete(handlers::admin_nodes::admin_delete_node),
        )
        .route(
            "/nodes/{node_id}/disconnect",
            post(handlers::admin_nodes::admin_disconnect_node),
        )
        .route("/audit-log", get(handlers::admin::list_audit_log))
        .route("/audit-log/count", get(handlers::admin::count_audit_log))
        .route(
            "/telegram-managers/clear",
            post(handlers::telegram_managers::clear),
        )
        .route(
            "/telegram-managers",
            get(handlers::telegram_managers::list).post(handlers::telegram_managers::configure),
        )
        .route(
            "/platform-help",
            get(handlers::platform_help::list).post(handlers::platform_help::create),
        )
        .route(
            "/platform-help/{id}",
            axum::routing::put(handlers::platform_help::save),
        )
        .route(
            "/platform-help/{id}/publish",
            post(handlers::platform_help::publish),
        )
        .route(
            "/platform-help/{id}/history",
            get(handlers::platform_help::history),
        )
        .route(
            "/platform-bots/{id}/help-library",
            get(handlers::platform_help::assignment).put(handlers::platform_help::assign),
        )
        .route(
            "/platform-bots",
            get(handlers::platform_bots::list).post(handlers::platform_bots::convert),
        )
        .route(
            "/platform-bots/targets",
            get(handlers::platform_bots::conversion_targets),
        )
        .route(
            "/platform-bots/native/transports",
            get(handlers::platform_bots::native_transports),
        )
        .route(
            "/platform-bots/native",
            post(handlers::platform_bots::convert_native),
        )
        .route(
            "/platform-bots/native/{bot}/review",
            post(handlers::platform_bots::review_native_lifecycle),
        )
        .route(
            "/platform-bots/native/{bot}/inspect",
            post(handlers::platform_bots::inspect_native_gateway),
        )
        .route(
            "/platform-bots/{id}",
            get(handlers::platform_bots::get).delete(handlers::platform_bots::delete),
        )
        .route(
            "/platform-bots/{id}/cleanup",
            get(handlers::platform_bots::cleanup_tasks),
        )
        .route(
            "/platform-bots/{id}/cleanup/{task}/inspect",
            post(handlers::platform_bots::inspect_cleanup),
        )
        .route(
            "/platform-bots/{id}/cleanup/{task}/resolve",
            post(handlers::platform_bots::resolve_cleanup),
        )
        .route(
            "/platform-bots/{id}/guide/services",
            get(handlers::platform_bots::eligible_guide_services),
        )
        .route(
            "/platform-bots/{id}/guide/models",
            post(handlers::platform_bots::discover_guide_models),
        )
        .route(
            "/platform-bots/{id}/guide",
            axum::routing::put(handlers::platform_bots::configure_guide),
        )
        .route(
            "/platform-bots/{id}/pause",
            post(handlers::platform_bots::pause),
        )
        .route(
            "/platform-bots/{id}/verify",
            post(handlers::platform_bots::verify),
        )
        .route(
            "/platform-bots/{id}/repair",
            post(handlers::platform_bots::repair),
        )
        .route(
            "/assistant/model-usage",
            get(handlers::admin_assistant::model_usage),
        )
        .route(
            "/assistant/analytics/internal-owners",
            get(handlers::admin_assistant::internal_owners)
                .put(handlers::admin_assistant::set_internal_owners),
        )
        .route(
            "/assistant/analytics",
            get(handlers::admin_assistant::analytics),
        )
        .route(
            "/assistant/channel-media/drain",
            post(handlers::admin_assistant::drain_channel_media),
        )
        .route(
            "/assistant/feedback/{id}/thread",
            get(handlers::assistant_feedback::thread),
        )
        .route(
            "/assistant/feedback",
            get(handlers::assistant_feedback::admin),
        )
        .route("/usage", get(handlers::admin_usage::get_usage))
        .route(
            "/assistant/skill-templates",
            get(handlers::skill_template_catalog::list),
        )
        .route(
            "/assistant/skill-templates/reconcile",
            post(handlers::skill_template_catalog::reconcile)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/assistant/skill-templates/{slug}/source-preview",
            get(handlers::skill_template_catalog::preview),
        )
        .route(
            "/assistant/skill-templates/{slug}",
            put(handlers::skill_template_catalog::set).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/assistant/skill-templates/{slug}/publish",
            post(handlers::skill_template_catalog::publish).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/assistant/system-skills",
            get(handlers::assistant_system_skills::get).put(handlers::assistant_system_skills::set),
        )
        .route(
            "/assistant/system-skills/search",
            get(handlers::assistant_system_skills::search),
        )
        .route(
            "/assistant/system-skills/{id}/versions",
            get(handlers::assistant_system_skills::versions),
        )
        .route(
            "/assistant/system-skills/{id}/versions/{version}/preview",
            get(handlers::assistant_system_skills::preview),
        )
        .route(
            "/assistant/model-policy",
            get(handlers::assistant_model_policy::get_global)
                .put(handlers::assistant_model_policy::put_global),
        )
        .route(
            "/users/{user_id}/assistant/model-policy",
            get(handlers::assistant_model_policy::get_person)
                .put(handlers::assistant_model_policy::put_person)
                .delete(handlers::assistant_model_policy::delete_person),
        )
        .route(
            "/assistant/learning/publications/{proposal_id}/release-target",
            post(handlers::assistant_agent_learning::admin_release_target),
        )
        .route(
            "/assistant/learning/publications/release-stale",
            post(handlers::assistant_agent_learning::admin_release_stale),
        )
        .route("/usage/cohorts", get(handlers::admin_usage::get_cohorts))
        .route(
            "/usage/free-grants",
            get(handlers::admin_usage::get_free_grants),
        )
        .route(
            "/usage/analytics",
            get(handlers::admin_usage::get_analytics),
        )
        .route(
            "/usage/analytics/batch",
            get(handlers::admin_usage::get_analytics_batch),
        )
        .route(
            "/usage/identities",
            get(handlers::admin_usage::get_identities),
        )
        .route(
            "/usage/workspace",
            get(handlers::admin_usage::get_workspace).put(handlers::admin_usage::save_workspace),
        )
        .route(
            "/encrypted-records/censuses",
            post(handlers::admin_encrypted_census::start),
        )
        .route(
            "/encrypted-records/censuses/{id}/advance",
            post(handlers::admin_encrypted_census::advance),
        )
        .route(
            "/encrypted-records/censuses/{id}",
            get(handlers::admin_encrypted_census::status),
        )
        .route(
            "/encrypted-records/censuses/{id}/families",
            get(handlers::admin_encrypted_census::families),
        )
        .route(
            "/encrypted-records/censuses/{id}/findings",
            get(handlers::admin_encrypted_census::findings),
        )
        .route("/key-lifecycle", get(handlers::admin_key_lifecycle::status))
        .route(
            "/key-lifecycle/retirement",
            get(handlers::admin_key_lifecycle::evaluate_retirement)
                .post(handlers::admin_key_lifecycle::advance_retirement),
        )
        .route(
            "/key-lifecycle/rotation",
            post(handlers::admin_key_lifecycle::rotate),
        )
        .route(
            "/key-lifecycle/enroll",
            post(handlers::admin_key_lifecycle::enroll),
        )
        .route(
            "/key-lifecycle/dependencies",
            get(handlers::admin_key_lifecycle::dependencies),
        )
        .route(
            "/key-lifecycle/evidence",
            get(handlers::admin_key_lifecycle::history).post(handlers::admin_key_lifecycle::append),
        )
        .route("/audit-log/verify", get(handlers::admin::verify_audit_log))
        .route(
            "/encrypted-records",
            get(handlers::admin_encrypted_records::status)
                .post(handlers::admin_encrypted_records::start),
        )
        .route(
            "/encrypted-records/{generation}/advance",
            post(handlers::admin_encrypted_records::advance),
        )
        .route(
            "/encrypted-records/findings/{finding_id}/lookup",
            post(handlers::admin_encrypted_records::lookup_finding),
        )
        .route(
            "/encrypted-records/findings",
            get(handlers::admin_encrypted_records::findings),
        )
        .route(
            "/billing-ledger/verify",
            get(handlers::admin::verify_billing_ledger),
        )
        .route(
            "/billing/config",
            get(handlers::admin_billing::get_config).put(handlers::admin_billing::put_config),
        )
        .route(
            "/billing/fx-rates",
            get(handlers::admin_billing::list_fx_rates)
                .post(handlers::admin_billing::create_fx_rate),
        )
        .route(
            "/billing/fx-rates/{id}/supersede",
            post(handlers::admin_billing::supersede_fx_rate),
        )
        .route(
            "/billing/fx-snapshots/rederive",
            post(handlers::admin_billing::rederive_fx),
        )
        .route(
            "/billing/model-attempts",
            get(handlers::admin_billing::list_model_attempts),
        )
        .route(
            "/billing/model-attempts/{id}/write-off",
            post(handlers::admin_billing::write_off_model_attempt),
        )
        .route(
            "/billing/profiles/{owner_id}/release-tax-guard",
            post(handlers::admin_billing::release_profile_tax_guard),
        )
        .route(
            "/billing/country-tax/{owner_id}/reverify",
            post(handlers::admin_billing::reverify_country_tax),
        )
        .route("/billing/rates", get(handlers::admin_billing::get_rates))
        .route(
            "/billing/stripe/enroll",
            post(handlers::admin_billing::enroll_stripe_wallet),
        )
        .route(
            "/billing/stripe/purchases/{purchase_id}/reversals",
            get(handlers::admin_billing::list_stripe_reversals),
        )
        .route(
            "/billing/stripe/purchases/{purchase_id}/reversals/{provider_id}",
            post(handlers::admin_billing::resolve_stripe_reversal),
        )
        .route(
            "/billing/stripe/purchases/{purchase_id}/reversals/{provider_id}/finance-correction",
            put(handlers::admin_billing::acknowledge_stripe_finance_correction),
        )
        .route(
            "/billing/cma-rate-cards",
            get(handlers::admin_sandbox_rates::list).post(handlers::admin_sandbox_rates::publish),
        )
        .route(
            "/billing/sandbox-usage/summary",
            get(handlers::admin_billing::sandbox_usage_summary),
        )
        .route(
            "/billing/overview",
            get(handlers::admin_billing::get_overview),
        )
        .route(
            "/billing/services/{id}/resync",
            post(handlers::admin_billing::resync_service),
        )
        .route(
            "/billing/services/{id}/sandbox",
            get(handlers::admin_sandbox_settings::get).put(handlers::admin_sandbox_settings::put),
        )
        .route(
            "/billing/services/{id}/sandbox/policies",
            get(handlers::admin_sandbox_policies::list)
                .post(handlers::admin_sandbox_policies::publish),
        )
        .route(
            "/billing/services/{id}/sandbox/policies/preview",
            post(handlers::admin_sandbox_policies::preview),
        )
        .route(
            "/billing/services/{id}",
            get(handlers::admin_billing::get_service)
                .put(handlers::admin_billing::update_service_billing),
        )
        .merge(handlers::billing_offers::admin_routes())
        .route(
            "/credits/allocations/summary",
            get(handlers::billing_credits::allocation_summary),
        )
        .route(
            "/credits/allocations",
            post(handlers::billing_credits::allocate),
        )
        .route(
            "/credits/allocations/{grant_id}",
            delete(handlers::billing_credits::reclaim),
        )
        .route(
            "/credits/allocations/schedules",
            post(handlers::billing_credit_schedules::allocate_recurring),
        )
        .route(
            "/credits/allocations/schedules/{schedule_id}",
            patch(handlers::billing_credit_schedules::edit_allocation_recurring),
        )
        .route(
            "/credits/grants",
            get(handlers::billing_credits::admin_list_grants)
                .post(handlers::billing_credits::issue_grant),
        )
        .route(
            "/credits/grants/{grant_id}",
            delete(handlers::billing_credits::revoke_grant),
        )
        .route(
            "/credits/allowances",
            get(handlers::billing_credits::admin_list_allowances)
                .post(handlers::billing_credits::create_allowance),
        )
        .route(
            "/credits/allowances/bundles/{bundle_key}",
            put(handlers::billing_credits::replace_allowance_bundle)
                .patch(handlers::billing_credits::set_allowance_bundle_active),
        )
        .route(
            "/credits/allowances/{allowance_id}",
            patch(handlers::billing_credits::update_allowance),
        )
        .route(
            "/credits/schedules",
            get(handlers::billing_credit_schedules::list_schedules)
                .post(handlers::billing_credit_schedules::create_schedule),
        )
        .route(
            "/credits/schedules/{schedule_id}",
            patch(handlers::billing_credit_schedules::update_schedule),
        )
        .route(
            "/credits/schedules/{schedule_id}/seed",
            post(handlers::billing_credit_schedules::seed_schedule),
        )
        .route(
            "/chain-verification",
            get(handlers::admin::get_chain_verification),
        )
        .route(
            "/chain-verification/run",
            post(handlers::admin::run_chain_verification),
        )
        .route(
            "/settings/upload-retention",
            get(handlers::admin_upload_retention::get)
                .put(handlers::admin_upload_retention::put)
                .delete(handlers::admin_upload_retention::reset),
        )
        .route(
            "/settings/utility-inference",
            get(handlers::admin_utility_inference::get).put(handlers::admin_utility_inference::put),
        )
        .route(
            "/settings/broker",
            get(handlers::admin::get_broker_settings)
                .patch(handlers::admin::update_broker_settings),
        )
        .route(
            "/nyxbot-gateway-releases",
            get(handlers::nyxbot_gateway_releases::list),
        )
        .route(
            "/nyxbot-gateway-releases/{id}/inspect",
            post(handlers::nyxbot_gateway_releases::inspect),
        )
        .route(
            "/nyxbot-gateway-releases/{id}/resolve",
            post(handlers::nyxbot_gateway_releases::resolve),
        )
        .route(
            "/cma-sandbox-reservations",
            get(handlers::admin_cma_sandbox_reservations::list),
        )
        .route(
            "/cma-sandbox-reservations/{id}/inspect",
            post(handlers::admin_cma_sandbox_reservations::inspect),
        )
        .route(
            "/cma-sandbox-reservations/{id}/resolve",
            post(handlers::admin_cma_sandbox_reservations::resolve),
        )
        .route(
            "/cma-sandbox-reservations/{id}/release-empty-inventory",
            post(handlers::admin_cma_sandbox_reservations::release_empty_inventory),
        )
        .route(
            "/channel-platforms/{platform}/delivery",
            axum::routing::put(handlers::channel_meta::platform_delivery),
        )
        .route(
            "/platform-credentials",
            get(handlers::admin_platform_credentials::list),
        )
        .route(
            "/platform-credentials/{provider}",
            axum::routing::put(handlers::admin_platform_credentials::update)
                .patch(handlers::admin_platform_credentials::update)
                .delete(handlers::admin_platform_credentials::delete),
        )
        .route(
            "/oauth-clients",
            get(handlers::admin::list_oauth_clients).post(handlers::admin::create_oauth_client),
        )
        .route(
            "/oauth-clients/{client_id}",
            patch(handlers::admin::update_oauth_client)
                .delete(handlers::admin::delete_oauth_client),
        )
        .route(
            "/oauth-clients/{client_id}/consents",
            get(handlers::admin::list_client_consents),
        )
        .nest("/service-accounts", sa_admin_routes)
        .nest("/invite-codes", {
            Router::new()
                .route("/", get(handlers::invite_codes::list_invite_codes))
                .route("/", post(handlers::invite_codes::create_invite_code))
                .route("/{id}", patch(handlers::invite_codes::update_invite_code))
                .route(
                    "/{id}",
                    delete(handlers::invite_codes::deactivate_invite_code),
                )
        });

    let oauth_routes = Router::new()
        .route("/authorize", get(handlers::oauth::authorize))
        .route(
            "/authorize/decision",
            post(handlers::oauth::authorize_decision).layer(middleware::map_response(
                handlers::oauth_consent_response::complete_form_post,
            )),
        )
        .route(
            "/authorize/incremental/decision",
            post(handlers::oauth::authorize_incremental_decision).layer(middleware::map_response(
                handlers::oauth_consent_response::complete_form_post,
            )),
        )
        .route_layer(axum::Extension(crate::mw::auth::OAuthConsentRoute))
        .route("/par", post(handlers::oauth::pushed_authorization_request))
        .route("/token", post(handlers::oauth::token))
        .route("/browser-sso/status", post(handlers::browser_sso::status))
        .route(
            "/bindings",
            get(handlers::oauth::list_bindings_by_external_subject)
                .post(handlers::oauth::caller::create),
        )
        .route(
            "/bindings/{binding_id}",
            get(handlers::oauth::get_binding).delete(handlers::oauth::caller::delete),
        )
        .route(
            "/userinfo",
            get(handlers::oauth::userinfo).post(handlers::oauth::userinfo),
        )
        .route("/register", post(handlers::oauth::register_client))
        .route(
            "/organization-memberships",
            post(handlers::oauth::organization_memberships)
                .layer(axum::extract::DefaultBodyLimit::max(256 * 1024)),
        )
        .route("/client-keys", post(handlers::oauth::client_keys::create))
        .route(
            "/client-keys/{key_id}/renew",
            post(handlers::oauth::client_keys::renew),
        )
        .route(
            "/client-keys/{key_id}/confirm",
            post(handlers::oauth::client_keys::confirm),
        )
        .route(
            "/client-keys/{key_id}",
            axum::routing::delete(handlers::oauth::client_keys::end),
        )
        .route("/introspect", post(handlers::oauth::introspect))
        .route("/revoke", post(handlers::oauth::revoke));

    let delegation_routes = Router::new()
        .route(
            "/refresh",
            post(handlers::delegation::refresh_delegation_token),
        )
        .route(
            "/operation-catalog",
            get(handlers::delegation::get_operation_catalog),
        );

    // Notification settings (human-only)
    let notification_routes = Router::new()
        .route(
            "/settings",
            get(handlers::notifications::get_settings)
                .put(handlers::notifications::update_settings),
        )
        .route(
            "/settings/authorization",
            get(handlers::notifications::get_settings_authorization),
        )
        .route(
            "/telegram/link",
            post(handlers::notifications::telegram_link),
        )
        .route(
            "/telegram",
            delete(handlers::notifications::telegram_disconnect),
        )
        // Device token management for push notifications
        .route(
            "/devices",
            get(handlers::device_tokens::list_devices)
                .post(handlers::device_tokens::register_device),
        )
        .route(
            "/devices/current",
            delete(handlers::device_tokens::remove_current_device),
        )
        .route(
            "/devices/{device_id}",
            delete(handlers::device_tokens::remove_device),
        );

    // Approval management (human-only; status polling is in api_v1_delegated)
    let approval_routes = Router::new()
        .route(
            "/capabilities",
            get(handlers::approvals::authoring_capabilities),
        )
        .route(
            "/requests",
            get(handlers::approvals::list_requests).post(handlers::approvals::create_request),
        )
        .route(
            "/requests/{request_id}",
            get(handlers::approvals::get_request_by_id),
        )
        .route(
            "/requests/{request_id}/decide",
            post(handlers::approvals::decide_request),
        )
        .route(
            "/requests/{request_id}/execution-decision",
            post(handlers::approvals::decide_execution_request),
        )
        .route("/grants", get(handlers::approvals::list_grants))
        .route(
            "/grants/{grant_id}/authorization",
            get(handlers::approvals::get_grant_authorization),
        )
        .route(
            "/grants/{grant_id}",
            delete(handlers::approvals::revoke_grant),
        )
        .route(
            "/service-configs",
            get(handlers::approvals::list_service_configs),
        )
        .route(
            "/service-configs/{service_id}",
            put(handlers::approvals::set_service_config)
                .delete(handlers::approvals::delete_service_config),
        )
        .route(
            "/service-configs/{service_id}/approvers",
            get(handlers::approvals::get_org_approvers).put(handlers::approvals::put_org_approvers),
        )
        .route(
            "/service-configs/{service_id}/authorization",
            get(handlers::approvals::get_service_config_authorization),
        );

    let node_registration_routes = Router::new().route(
        "/register-token",
        post(handlers::node_admin::create_registration_token),
    );

    let node_routes = Router::new()
        .route("/", get(handlers::node_admin::list_nodes))
        .route(
            "/my-bindings",
            get(handlers::node_admin::list_my_bound_services),
        )
        .route("/{node_id}", get(handlers::node_admin::get_node))
        .route(
            "/{node_id}/machine-settings",
            axum::routing::put(handlers::node_admin::machine_settings),
        )
        .route(
            "/{node_id}/authorization",
            get(handlers::node_admin::get_node_authorization),
        )
        .route("/{node_id}", delete(handlers::node_admin::delete_node))
        .route(
            "/{node_id}/rotate-token",
            post(handlers::node_admin::rotate_token),
        )
        .route(
            "/{node_id}/transfer",
            post(handlers::node_admin::transfer_node),
        )
        .route(
            "/{node_id}/credentials/push",
            post(handlers::node_admin::push_pending_credential),
        )
        .route(
            "/credentials/push/fan-out",
            post(handlers::node_admin::push_pending_credential_fan_out),
        )
        .route(
            "/credentials/pending/{fanout_id}/fan-out",
            get(handlers::node_admin::get_fan_out_pending_credential),
        )
        .route(
            "/credentials/pending/{fanout_id}/fan-out/pubkeys",
            get(handlers::node_admin::get_fan_out_pending_credential_pubkeys),
        )
        .route(
            "/credentials/pending/{fanout_id}/fan-out/ciphertexts",
            post(handlers::node_admin::post_fan_out_pending_credential_ciphertexts).layer(
                DefaultBodyLimit::max(
                    crate::services::node_pending_credential_service::MAX_FAN_OUT_HTTP_BODY_BYTES,
                ),
            ),
        )
        .route(
            "/credentials/pending/{fanout_id}/fan-out/retry-failed",
            post(handlers::node_admin::retry_failed_fan_out_pending_credential),
        )
        .route(
            "/{node_id}/credentials/pending",
            get(handlers::node_admin::list_pending_credentials),
        )
        .route(
            "/{node_id}/credentials/pending/{pending_id}",
            get(handlers::node_admin::get_pending_credential_pubkey)
                .delete(handlers::node_admin::cancel_pending_credential),
        )
        .route(
            "/{node_id}/credentials/pending/{pending_id}/authorization",
            get(handlers::node_admin::get_pending_credential_authorization),
        )
        .route(
            "/{node_id}/credentials/pending/{pending_id}/remote-crypto",
            post(handlers::node_admin::init_pending_credential_remote_crypto),
        )
        .route(
            "/{node_id}/credentials/pending/{pending_id}/ciphertext",
            post(handlers::node_admin::post_pending_credential_ciphertext),
        )
        .route("/{node_id}/admins", get(handlers::node_admin::list_admins))
        .route(
            "/{node_id}/bindings",
            get(handlers::node_admin::list_bindings).post(handlers::node_admin::create_binding),
        )
        .route(
            "/{node_id}/bindings/{binding_id}",
            patch(handlers::node_admin::update_binding)
                .delete(handlers::node_admin::delete_binding),
        );

    let node_agent_routes = Router::new()
        .route(
            "/pending-credentials",
            get(handlers::node_agent::list_pending_credentials),
        )
        .route(
            "/pending-credentials/{pending_id}/consume",
            post(handlers::node_agent::consume_pending_credential),
        )
        .route(
            "/pending-credentials/{pending_id}/decline",
            post(handlers::node_agent::decline_pending_credential),
        );

    // These inventory reads retain the service-account restriction. Key GETs
    // below separately check SA scope and grants. Writes stay human-only except
    // for the CatalogEditor recommendation PUT in key_update_routes.
    let service_inventory_read_routes = Router::new()
        .route(
            "/keys/{key_id}/authorization",
            get(handlers::keys::get_key_authorization),
        )
        .route(
            "/user-services",
            get(handlers::user_services_handler::list_user_services),
        )
        .route(
            "/user-services/consent-disclosure",
            post(handlers::oauth_consent_disclosure::read),
        )
        .route("/endpoints", get(handlers::user_endpoints::list_endpoints))
        .route(
            "/endpoints/{endpoint_id}/authorization",
            get(handlers::user_endpoints::get_endpoint_authorization),
        )
        .route(
            "/endpoints/{endpoint_id}/openapi-endpoints",
            get(handlers::user_endpoints::list_openapi_endpoints),
        )
        .route(
            "/api-keys/external",
            get(handlers::user_api_keys_external::list_external_api_keys),
        )
        .route(
            "/api-keys/external/{key_id}/authorization",
            get(handlers::user_api_keys_external::get_external_api_key_authorization),
        )
        .layer(middleware::from_fn(reject_service_account_tokens));

    let unified_key_routes = Router::new()
        .route(
            "/history/archived",
            get(handlers::service_history::get_archived),
        )
        .route(
            "/{service_id}/history",
            get(handlers::service_history::get_history),
        )
        .route("/", post(handlers::keys::create_key))
        .route("/{key_id}", delete(handlers::keys::delete_key))
        .merge(
            Router::new()
                .route(
                    "/{key_id}/monitoring",
                    get(handlers::monitoring::get)
                        .put(handlers::monitoring::save)
                        .delete(handlers::monitoring::clear),
                )
                .route(
                    "/{key_id}/monitoring/validate",
                    post(handlers::monitoring::validate),
                )
                .route(
                    "/{key_id}/monitoring/probe",
                    post(handlers::monitoring::probe),
                )
                .layer(DefaultBodyLimit::max(16 * 1024)),
        );

    let service_preference_reads = Router::new()
        .route(
            "/service-preferences",
            get(handlers::service_preference::get),
        )
        .layer(middleware::from_fn(reject_service_account_tokens));
    let service_preference_writes = Router::new()
        .route(
            "/service-preferences/groups/{group}",
            put(handlers::service_preference::put_group),
        )
        .route(
            "/service-preferences/hidden",
            delete(handlers::service_preference::release_hidden),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            crate::services::service_preference_service::MAX_REQUEST_BYTES,
        ))
        .route_layer(axum::Extension(crate::mw::auth::AccountManagementRoute))
        .layer(middleware::from_fn(reject_delegated_tokens))
        .layer(middleware::from_fn(reject_api_key_tokens))
        .layer(middleware::from_fn(reject_service_account_tokens))
        .layer(middleware::from_fn(reject_relay_tokens));

    let key_update_routes = Router::new()
        .route("/keys/{key_id}", put(handlers::key_updates::update_key))
        .route_layer(axum::Extension(crate::mw::auth::AccountManagementRoute))
        .layer(middleware::from_fn(reject_delegated_tokens))
        .layer(middleware::from_fn(reject_api_key_tokens))
        .layer(middleware::from_fn(reject_relay_tokens));

    let channel_connect_link_routes = Router::new()
        .route("/", post(handlers::channel_connect_links::create))
        .route("/{id}", get(handlers::channel_connect_links::get))
        .route(
            "/{id}/cancel",
            post(handlers::channel_connect_links::cancel),
        )
        .layer(middleware::from_fn(reject_delegated_tokens))
        .layer(middleware::from_fn(reject_service_account_tokens))
        .layer(middleware::from_fn(reject_relay_tokens));

    let connect_link_routes = Router::new()
        .route("/", post(handlers::connect_links::create_hosted_link))
        .route("/{id}", get(handlers::connect_links::get_connect_link))
        .route(
            "/{id}/cancel",
            post(handlers::connect_links::cancel_connect_link),
        )
        .layer(middleware::from_fn(reject_delegated_tokens))
        .layer(middleware::from_fn(reject_service_account_tokens))
        .layer(middleware::from_fn(reject_relay_tokens));

    let trigger_routes = Router::new()
        .route("/setup/{id}", get(handlers::triggers::setup))
        .route("/preview", post(handlers::triggers::preview))
        .route("/{id}/runs", get(handlers::triggers::runs))
        .route("/{id}/runs/{run_id}", get(handlers::triggers::run_detail))
        .route("/{id}/run", post(handlers::triggers::run_now))
        .route(
            "/",
            get(handlers::triggers::list_triggers).post(handlers::triggers::create_trigger),
        )
        .route(
            "/{id}",
            get(handlers::triggers::get_trigger)
                .patch(handlers::triggers::update_trigger)
                .delete(handlers::triggers::delete_trigger),
        )
        .route(
            "/{id}/rotate-secret",
            post(handlers::triggers::rotate_trigger_secret),
        )
        .route(
            "/{id}/rotate-delivery-secret",
            post(handlers::triggers::rotate_trigger_delivery_secret),
        )
        .route(
            "/{id}/deliveries",
            get(handlers::triggers::list_trigger_deliveries),
        )
        .route(
            "/{id}/deliveries/replay",
            post(handlers::triggers::replay_trigger_delivery),
        )
        .route(
            "/{id}/deliveries/{event_id}/redeliver",
            post(handlers::triggers::redeliver_trigger_delivery),
        )
        .layer(middleware::from_fn(reject_delegated_tokens))
        .layer(middleware::from_fn(reject_service_account_tokens))
        .layer(middleware::from_fn(reject_relay_tokens));

    let user_endpoint_routes = Router::new().route(
        "/{endpoint_id}",
        put(handlers::user_endpoints::update_endpoint)
            .delete(handlers::user_endpoints::delete_endpoint),
    );

    let external_api_key_routes = Router::new()
        .route(
            "/gcp-service-account",
            post(handlers::user_api_keys_external::create_gcp_service_account_key),
        )
        .route(
            "/{key_id}",
            put(handlers::user_api_keys_external::update_external_api_key)
                .delete(handlers::user_api_keys_external::delete_external_api_key),
        );

    let user_service_routes = Router::new()
        .route(
            "/{service_id}/ssh-auth-mode",
            patch(handlers::user_services_handler::patch_user_service_ssh_auth_mode),
        )
        .route(
            "/{service_id}",
            put(handlers::user_services_handler::update_user_service)
                .delete(handlers::user_services_handler::delete_user_service),
        );

    let service_pool_routes = Router::new()
        .route(
            "/candidates",
            get(handlers::service_pools_handler::candidates),
        )
        .route(
            "/{pool_id}/candidates",
            get(handlers::service_pools_handler::pool_candidates),
        )
        .route(
            "/{pool_id}/health",
            get(handlers::service_pools_handler::health),
        )
        .route(
            "/{pool_id}/health/reset",
            post(handlers::service_pools_handler::reset_health),
        )
        .route(
            "/",
            get(handlers::service_pools_handler::list_pools)
                .post(handlers::service_pools_handler::create_pool),
        )
        .route(
            "/{pool_id}",
            get(handlers::service_pools_handler::get_pool)
                .put(handlers::service_pools_handler::update_pool)
                .delete(handlers::service_pools_handler::delete_pool),
        )
        .route(
            "/{pool_id}/members",
            put(handlers::service_pools_handler::set_members)
                .post(handlers::service_pools_handler::add_member),
        )
        .route(
            "/{pool_id}/members/{user_service_id}",
            delete(handlers::service_pools_handler::remove_member),
        );

    let billing_routes = Router::new()
        .route(
            "/funding-links",
            get(handlers::billing_funding_links::list)
                .post(handlers::billing_funding_links::create),
        )
        .route(
            "/funding-links/{id}",
            put(handlers::billing_funding_links::update),
        )
        .route(
            "/funding-links/{id}/attach",
            post(handlers::billing_funding_links::attach),
        )
        .route(
            "/funding-links/{id}/pause",
            post(handlers::billing_funding_links::pause),
        )
        .route(
            "/funding-links/{id}/resume",
            post(handlers::billing_funding_links::resume),
        )
        .route(
            "/funding-links/{id}/disconnect",
            post(handlers::billing_funding_links::disconnect),
        )
        .route(
            "/transfers/sources",
            get(handlers::billing_transfers::sources),
        )
        .route(
            "/transfers",
            get(handlers::billing_transfers::list).post(handlers::billing_transfers::create),
        )
        .route("/transfers/{id}", get(handlers::billing_transfers::detail))
        .route("/executions", get(handlers::managed_executions::list))
        .route("/executions/{id}", get(handlers::managed_executions::get))
        .route("/usage", get(handlers::billing::get_usage))
        .route("/usage/turns", get(handlers::billing::get_turn_usage))
        .route("/work-export", get(handlers::billing::work_export::export))
        .route(
            "/wallet",
            get(handlers::billing::get_wallet).post(handlers::billing::provision_wallet),
        )
        .route(
            "/profile",
            get(handlers::billing::get_profile).put(handlers::billing::put_profile),
        )
        .route("/country-tax", get(handlers::billing::get_country_tax))
        .route("/profile/sync", post(handlers::billing::sync_profile))
        .route("/wallet/view", get(handlers::billing::view_wallet))
        .route(
            "/wallet/readiness",
            get(handlers::billing::wallet_readiness),
        )
        .route("/topup", post(handlers::billing::create_topup))
        .route("/topups", get(handlers::billing::list_topups))
        .route(
            "/topups/{order_id}/document",
            get(handlers::billing::download_stripe_purchase),
        )
        .route(
            "/stripe-portal",
            post(handlers::billing::create_stripe_portal),
        )
        .route("/bill", get(handlers::billing::get_bill))
        .route("/invoices", get(handlers::billing::list_invoices))
        .route(
            "/invoices/{invoice_id}/pdf",
            get(handlers::billing::invoice_pdf),
        )
        .route("/benefits", get(handlers::billing_benefits::get))
        .merge(handlers::billing_offers::public_routes())
        .route("/grants", get(handlers::billing_credits::user_list_grants))
        .route(
            "/allowances",
            get(handlers::billing_credits::user_list_allowances),
        )
        .route(
            "/invoices/{invoice_id}/download",
            get(handlers::billing::download_invoice),
        );

    // Org metadata accepts general API keys. Handlers apply membership or
    // Direct-owner read access; service accounts remain rejected as before.
    let org_read_routes = Router::new()
        .route("/", get(handlers::agent_skills::org_membership_lookup))
        .route(
            "/ornn-channel-skill",
            get(handlers::agent_skills::guest_skill_lookup),
        )
        .route("/{org_id}", get(handlers::orgs::get_org))
        .route(
            "/{org_id}/authorization",
            get(handlers::orgs::get_org_authorization),
        )
        .route("/{org_id}/members", get(handlers::orgs::list_members))
        .route(
            "/{org_id}/members/{member_id}/authorization",
            get(handlers::orgs::get_member_authorization),
        )
        .route(
            "/{org_id}/role-scopes",
            get(handlers::org_role_scopes::list_role_scopes),
        )
        .layer(middleware::from_fn(reject_service_account_tokens));

    // Writes and invite reads stay human-only. Invites expose redeemable
    // bearer nonces, so their GET must not move to the metadata router.
    let org_routes = Router::new()
        .route(
            "/{org_id}/assistant/model-policy",
            get(handlers::assistant_model_policy::get_org)
                .put(handlers::assistant_model_policy::put_org)
                .delete(handlers::assistant_model_policy::delete_org),
        )
        .route("/", post(handlers::orgs::create_org))
        .route("/me/invitations", get(handlers::orgs::pending_invitations))
        .route(
            "/me/invitations/{id}/accept",
            post(handlers::orgs::accept_invitation),
        )
        .route(
            "/me/invitations/{id}/decline",
            post(handlers::orgs::decline_invitation),
        )
        .route("/{org_id}/leave", post(handlers::orgs::leave_org))
        .route(
            "/{org_id}/departed-members",
            get(handlers::admin_ownership::departed_members),
        )
        .route(
            "/{org_id}/departed-members/{member_id}/handovers/recipients",
            get(handlers::admin_ownership::takeover_recipients),
        )
        .route(
            "/{org_id}/departed-members/{member_id}/handovers/inventory",
            get(handlers::admin_ownership::takeover_inventory),
        )
        .route(
            "/{org_id}/departed-members/{member_id}/handovers/preview",
            post(handlers::admin_ownership::takeover_preview),
        )
        .route(
            "/{org_id}/departed-members/{member_id}/handovers",
            post(handlers::admin_ownership::takeover_offer),
        )
        .route(
            "/{org_id}/members/{member_id}/removal-impact",
            get(handlers::orgs::removal_impact),
        )
        .route(
            "/{org_id}/email-invites",
            post(handlers::orgs::invite_by_email),
        )
        .route("/join/{nonce}", post(handlers::orgs::redeem_invite))
        .route(
            "/{org_id}",
            patch(handlers::orgs::update_org).delete(handlers::orgs::delete_org),
        )
        .route("/{org_id}/members", post(handlers::orgs::add_member))
        .route(
            "/{org_id}/members/{member_id}",
            patch(handlers::orgs::update_member).delete(handlers::orgs::remove_member),
        )
        .route(
            "/{org_id}/role-scopes/{role}",
            put(handlers::org_role_scopes::set_role_scope)
                .delete(handlers::org_role_scopes::clear_role_scope),
        )
        .route(
            "/{org_id}/invites",
            get(handlers::orgs::list_invites).post(handlers::orgs::create_invite),
        )
        .route(
            "/{org_id}/invites/{invite_id}",
            delete(handlers::orgs::cancel_invite),
        );

    let tools_routes = Router::new()
        .route("/", get(handlers::tools::list))
        .route("/{slug}", get(handlers::tools::get))
        .layer(middleware::from_fn(reject_service_account_tokens));
    let catalog_routes = Router::new()
        .route("/", get(handlers::catalog::list_catalog))
        .route("/{slug}", get(handlers::catalog::get_catalog_entry))
        .route(
            "/{slug}/endpoints",
            get(handlers::catalog::list_catalog_endpoints),
        )
        .layer(middleware::from_fn(reject_service_account_tokens));

    let cli_pairing_routes = Router::new()
        .route("/", post(handlers::cli_pairings::create_pairing))
        .route("/claim", post(handlers::cli_pairings::claim_pairing))
        .route("/{id}/poll", get(handlers::cli_pairings::poll_pairing))
        .route(
            "/{id}/reserve-action",
            post(handlers::cli_pairings::reserve_action),
        )
        .route(
            "/{id}/rewind-action",
            post(handlers::cli_pairings::rewind_action),
        )
        .route(
            "/{id}/complete",
            post(handlers::cli_pairings::complete_pairing),
        )
        .route("/{id}/cancel", post(handlers::cli_pairings::cancel_pairing));

    let channel_bot_routes = Router::new()
        .route(
            "/{id}/guest-skills",
            get(handlers::agent_skills::get_guest_skills)
                .put(handlers::agent_skills::set_guest_skills),
        )
        .route(
            "/{id}/native-whatsapp/relay-verify-token",
            post(handlers::channel_whatsapp_native::rollback::replace),
        )
        .route(
            "/{id}/native-whatsapp",
            get(handlers::channel_whatsapp_native::get).put(handlers::channel_whatsapp_native::put),
        )
        .route(
            "/{id}/activities",
            get(handlers::channel_activities::bot_activities),
        )
        .route(
            "/",
            get(handlers::channel_bots::list_bots).post(handlers::channel_bots::create_bot),
        )
        .route(
            "/{id}",
            get(handlers::channel_bots::get_bot)
                .patch(handlers::channel_bots::update_bot)
                .delete(handlers::channel_bots::delete_bot),
        )
        .route("/{id}/verify", post(handlers::channel_bots::verify_bot))
        .route("/{id}/health", get(handlers::channel_bots::health))
        .route(
            "/{id}/guest-setup",
            get(handlers::channel_guest_setup::get).put(handlers::channel_guest_setup::preference),
        )
        .route(
            "/{id}/guest-setup/staging",
            get(handlers::channel_guest_setup::staging),
        )
        .route(
            "/{id}/guest-setup/prepare",
            post(handlers::channel_guest_setup::prepare),
        )
        .route(
            "/{id}/guest-setup/draft",
            put(handlers::channel_guest_setup::save_draft),
        )
        .route(
            "/{id}/guest-setup/preview",
            post(handlers::channel_guest_setup::preview),
        )
        .route(
            "/{id}/guest-setup/apply",
            post(handlers::channel_guest_setup::apply),
        )
        .route(
            "/{id}/resubscribe",
            post(handlers::channel_bots::resubscribe),
        );

    let channel_conversation_routes = Router::new()
        .route(
            "/{id}/activities",
            get(handlers::channel_activities::route_activities),
        )
        .route(
            "/{id}/activity-callback",
            get(handlers::channel_activities::callback_support)
                .put(handlers::channel_activities::enable_callback),
        )
        .route(
            "/",
            get(handlers::channel_conversations::list_conversations)
                .post(handlers::channel_conversations::create_conversation),
        )
        .route(
            "/{id}",
            get(handlers::channel_conversations::get_conversation)
                .put(handlers::channel_conversations::update_conversation)
                .delete(handlers::channel_conversations::delete_conversation),
        )
        .route(
            "/{id}/messages",
            get(handlers::channel_conversations::list_conversation_messages),
        );

    let channel_relay_routes = Router::new()
        .route(
            "/guest-tools",
            post(handlers::channel_relay::guest_tools).layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route(
            "/conversations/{id}/activity-capability",
            put(handlers::channel_activities::declare_callback),
        )
        .route(
            "/send",
            post(handlers::channel_relay::send_message).layer(DefaultBodyLimit::max(
                crate::services::channel_media_service::request_body_limit(
                    router_state
                        .as_ref()
                        .map_or(crate::config::DEFAULT_CHANNEL_MEDIA_MAX_BYTES, |state| {
                            state.config.channel_media_max_bytes
                        }),
                ),
            )),
        )
        .route(
            "/conversations",
            get(handlers::channel_relay::list_agent_conversations),
        )
        .route(
            "/reply",
            post(handlers::channel_relay_request::reply).layer(DefaultBodyLimit::max(
                handlers::channel_relay_request::request_body_limit(
                    router_state
                        .as_ref()
                        .map_or(crate::config::DEFAULT_CHANNEL_MEDIA_MAX_BYTES, |state| {
                            state.config.channel_media_max_bytes
                        }),
                ),
            )),
        )
        .route(
            "/thread-reply",
            post(handlers::channel_relay_request::thread_reply).layer(DefaultBodyLimit::max(
                handlers::channel_relay_request::request_body_limit(
                    router_state
                        .as_ref()
                        .map_or(crate::config::DEFAULT_CHANNEL_MEDIA_MAX_BYTES, |state| {
                            state.config.channel_media_max_bytes
                        }),
                ),
            )),
        )
        .route(
            "/messages/{message_id}/attachments/{index}",
            get(handlers::channel_relay::fetch_attachment),
        )
        .route("/reply/update", post(handlers::channel_relay::update_reply))
        .route(
            "/reply/commonmark",
            post(handlers::channel_relay_request::commonmark_reply).layer(DefaultBodyLimit::max(
                crate::services::channel_reply_delivery::MAX_REPLY_REQUEST_BYTES,
            )),
        )
        .route(
            "/thread-reply/commonmark",
            post(handlers::channel_relay_request::commonmark_thread_reply).layer(
                DefaultBodyLimit::max(
                    crate::services::channel_reply_delivery::MAX_REPLY_REQUEST_BYTES,
                ),
            ),
        )
        .route(
            "/reply/update/commonmark",
            post(handlers::channel_relay_request::commonmark_update),
        )
        .route(
            "/messages/{conversation_id}",
            get(handlers::channel_relay::list_messages),
        )
        .route(
            "/resolve-sender",
            get(handlers::channel_relay::resolve_sender),
        );

    let channel_event_routes = Router::new()
        .route(
            "/{conversation_id}",
            post(handlers::channel_events::post_event),
        )
        .layer(DefaultBodyLimit::max(
            router_state
                .as_ref()
                .map_or(100 * 1024 * 1024, |state| state.config.proxy_max_body_size),
        ));

    let developer_routes = Router::new()
        .route(
            "/oauth-clients",
            get(handlers::developer_apps::list_my_oauth_clients)
                .post(handlers::developer_apps::create_my_oauth_client),
        )
        .route(
            "/oauth-clients/{client_id}",
            get(handlers::developer_apps::get_my_oauth_client)
                .patch(handlers::developer_apps::update_my_oauth_client)
                .delete(handlers::developer_apps::delete_my_oauth_client),
        )
        .route(
            "/oauth-clients/{client_id}/authorization",
            get(handlers::developer_apps::get_my_oauth_client_authorization),
        )
        .route(
            "/oauth-clients/{client_id}/rotate-secret",
            post(handlers::developer_apps::rotate_my_oauth_client_secret),
        )
        .route(
            "/oauth-clients/{client_id}/connection-webhook",
            put(handlers::developer_apps::configure_connection_webhook)
                .delete(handlers::developer_apps::disable_connection_webhook),
        )
        .route(
            "/oauth-clients/{client_id}/connection-webhook/rotate-secret",
            post(handlers::developer_apps::rotate_connection_webhook_secret),
        );

    // Raw proxy handlers enforce their configured limits while buffering. Disable
    // the app-wide extractor cap so it cannot preempt them with an opaque 413.
    let proxy_passthrough_routes = proxy_billing_routes!(register_billing_routes, Router::new())
        .layer(axum::Extension(handlers::proxy::ingress::HttpIngress))
        .layer(axum::middleware::from_fn(
            handlers::proxy::ingress::callback,
        ))
        .layer(DefaultBodyLimit::disable());

    let public_passthrough_routes =
        public_proxy_billing_routes!(register_billing_routes, Router::new())
            .layer(DefaultBodyLimit::disable());

    // LLM handlers enforce LLM_MAX_BODY_SIZE while buffering.
    let llm_routes = llm_routes.layer(DefaultBodyLimit::disable());

    // Public API routes that expose non-sensitive runtime metadata.
    let device_code_public_routes = Router::new()
        .route("/request", post(handlers::devices::request_device_code))
        .route("/poll", post(handlers::devices::poll_device_code));
    let auth_device_public_routes = Router::new()
        .route(
            "/v2/request",
            post(handlers::auth_device::request_auth_device_v2),
        )
        .route("/v2/poll", post(handlers::auth_device::poll_auth_device_v2))
        .route(
            "/v2/poll-web",
            post(handlers::auth_device::poll_auth_device_web_v2),
        )
        .route(
            "/staging/receive",
            post(handlers::staging_qr::receive).layer(DefaultBodyLimit::max(12 * 1024)),
        )
        .route("/request", post(handlers::auth_device::request_auth_device))
        .route("/poll", post(handlers::auth_device::poll_auth_device))
        .route(
            "/poll-web",
            post(handlers::auth_device::poll_auth_device_web),
        )
        .route("/preview", post(handlers::auth_device::preview_auth_device));
    let device_onboard_public_routes =
        Router::new().route("/redeem", post(handlers::devices::redeem_onboard_device));

    let login_approval_routes = Router::new()
        .route("/", post(handlers::login_approval::begin))
        .route(
            "/{id}",
            get(handlers::login_approval::status).delete(handlers::login_approval::cancel),
        )
        .route("/{id}/password", post(handlers::login_approval::password))
        .route("/{id}/mfa", post(handlers::login_approval::mfa))
        .route("/{id}/app", post(handlers::login_approval::app_request))
        .route("/{id}/app/poll", post(handlers::login_approval::app_poll))
        .route("/{id}/inventory", get(handlers::login_approval::inventory))
        .route("/{id}/approve", post(handlers::login_approval::approve))
        .route("/{id}/deny", post(handlers::login_approval::deny));

    let api_v1_public = Router::new()
        .route(
            "/public/skill-templates",
            get(handlers::skill_template_catalog::public_list),
        )
        .merge(public_nyxbot_model_billing_routes!(
            register_billing_routes,
            Router::new()
        ))
        .merge(if router_state.is_some() {
            Router::new().route(
                "/platform-personal-links/preview",
                post(handlers::platform_personal_bindings::preview),
            )
        } else {
            Router::new()
        })
        .route(
            "/onboarding/link/preview",
            post(handlers::platform_binding::preview),
        )
        .route(
            "/onboarding/templates",
            get(handlers::platform_setups::templates),
        )
        .route("/tools/topics", get(handlers::catalog::tool_topics))
        .route(
            "/machines/pair/request",
            post(handlers::machine_setup::request_pair),
        )
        .route("/machines/pair/poll", post(handlers::machine_setup::poll))
        .nest("/auth/approval", login_approval_routes)
        .route(
            "/auth/agent-key/request",
            post(handlers::auth_agent_key::request),
        )
        .route("/auth/agent-key/poll", post(handlers::auth_agent_key::poll))
        .route(
            "/auth/agent-key/preview",
            post(handlers::auth_agent_key::preview),
        )
        .route(
            "/assistant/actions",
            get(handlers::assistant_actions::get_assistant_actions),
        )
        .route(
            "/runtime-config",
            get(handlers::runtime_config::get_runtime_config),
        )
        .route(
            "/catalog-specs/{spec_key}/openapi.json",
            get(handlers::docs::catalog_spec_json),
        )
        .nest("/auth/device", auth_device_public_routes)
        .route(
            "/auth/login-code/redeem",
            post(handlers::login_code::redeem),
        )
        .route(
            "/channel-connect-links/preview",
            post(handlers::channel_connect_links::preview),
        )
        .route(
            "/connect-links/preview",
            post(handlers::connect_links::preview_connect_link),
        )
        .nest("/devices/code", device_code_public_routes)
        .nest("/devices/onboard", device_onboard_public_routes);

    // Routes that ALLOW delegated tokens (proxy, LLM gateway, delegation refresh)
    // Also accessible by service accounts.
    let api_v1_delegated = Router::new()
        .route(
            "/monitoring/invocation-diagnostics",
            post(handlers::invocation_diagnostics::redeem).layer(DefaultBodyLimit::max(256)),
        )
        .route("/channel-adapters", get(handlers::call_adapters::catalog))
        .route(
            "/channel-platforms",
            get(handlers::channel_platforms::list_platforms),
        )
        .nest("/llm", llm_routes)
        .nest("/delegation", delegation_routes)
        .merge(exact_service_approval_billing_routes!(
            register_billing_routes,
            Router::new()
        ))
        .route(
            "/approvals/requests/{request_id}/status",
            get(handlers::approvals::get_request_status),
        )
        .route(
            "/proxy/services/{service_id}/docs",
            get(handlers::docs::service_docs_ui),
        )
        .route(
            "/proxy/services/{service_id}/openapi.json",
            get(handlers::docs::service_openapi_json),
        )
        .route(
            "/proxy/services/{service_id}/asyncapi.json",
            get(handlers::docs::service_asyncapi_json),
        )
        .route("/demo", get(handlers::demo::get_demo))
        .nest("/channel-relay", channel_relay_routes)
        .nest("/channel-events", channel_event_routes)
        .merge(proxy_passthrough_routes);

    // Oracle relay consumer routes: submit tasks to browser worker pools
    // and poll results. Open to users AND agent API keys (blocks delegated
    // tokens via the shared layer below). Submits can carry a PDF
    // attachment as base64, so this router gets a 16 MiB body cap instead
    // of the app-wide 1 MiB.
    let oracle_consumer_routes = oracle_billing_routes!(
        register_billing_routes,
        Router::new()
            .route(
                "/pools",
                get(handlers::oracle_pools::list_pools).post(handlers::oracle_pools::create_pool),
            )
            .route(
                "/pools/{id_or_slug}",
                get(handlers::oracle_pools::get_pool).patch(handlers::oracle_pools::update_pool).delete(handlers::oracle_pools::delete_pool),
            )
            .route("/pools/{id_or_slug}/transfer", post(handlers::oracle_pools::transfer_pool).layer(DefaultBodyLimit::max(4096))
                .layer(middleware::map_response(|mut response: axum::response::Response| async move {
                    response.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
                    response
                })))
            .route(
                "/pools/{id_or_slug}/rotate-token",
                post(handlers::oracle_pools::rotate_token),
            )
            .route(
                "/pools/{id_or_slug}/workers",
                get(handlers::oracle_workers::list_workers),
            )
            .route(
                "/pools/{id_or_slug}/workers/enroll",
                post(handlers::oracle_workers::enroll_worker)
                    .layer(DefaultBodyLimit::max(4096))
                    .layer(middleware::map_response(|mut response: axum::response::Response| async move {
                        response.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
                        response
                    })),
            )
            .route(
                "/pools/{id_or_slug}/workers/allocate",
                post(handlers::oracle_workers::allocate_worker),
            )
            .route(
                "/pools/{id_or_slug}/workers/{label}",
                get(handlers::oracle_workers::show_worker)
                    .delete(handlers::oracle_workers::forget_worker),
            )
            .route(
                "/pools/{id_or_slug}/workers/{label}/commands",
                get(handlers::oracle_workers::list_commands)
                    .post(handlers::oracle_workers::enqueue_command),
            )
            .route(
                "/pools/{id_or_slug}/workers/{label}/commands/{command_id}",
                delete(handlers::oracle_workers::cancel_command),
            )
            .route(
                "/pools/{id_or_slug}/login-snapshots",
                post(handlers::oracle_workers::upload_login_snapshot).layer(DefaultBodyLimit::max(
                    crate::services::oracle_login_snapshot_service::MAX_LOGIN_SNAPSHOT_BASE64_CHARS
                        + 4096,
                ),),
            )
            .route(
                "/pools/{id_or_slug}/login-profiles",
                get(handlers::oracle_login_profiles::list),
            )
            .route(
                "/pools/{id_or_slug}/login-profiles/{name}",
                put(handlers::oracle_login_profiles::save)
                    .delete(handlers::oracle_login_profiles::delete)
                    .layer(DefaultBodyLimit::max(
                        crate::services::oracle_login_snapshot_service::MAX_LOGIN_SNAPSHOT_BASE64_CHARS + 4096,
                    )),
            )
            .route(
                "/pools/{id_or_slug}/workers/{label}/login-profile",
                put(handlers::oracle_login_profiles::bind)
                    .delete(handlers::oracle_login_profiles::unbind),
            )
            .route(
                "/worker-bundle",
                get(handlers::oracle_worker_bundle::get_bundle),
            )
    )
    .layer(DefaultBodyLimit::max(16 * 1024 * 1024));

    // Shared management routes; individual groups retain service-account gates.
    // Delegated reads require account:read and the existing route/method policy.
    let api_v1_shared = Router::new()
        .route(
            "/service-insights",
            get(handlers::service_insights::get_insights),
        )
        .route(
            "/assistant-attachments/{id}/content",
            get(handlers::assistant_uploads::thread_image),
        )
        .route("/keys", get(handlers::service_account_key_reads::list_keys))
        .route(
            "/keys/{key_id}",
            get(handlers::service_account_key_reads::get_key),
        )
        .merge(service_inventory_read_routes)
        .merge(service_preference_reads)
        // General API keys may discover templates without proxy scope;
        // AuthUser still rejects scheduled keys. Unlike MCP discover_services,
        // catalog detail uses OwnerGrants::load, which requires a User actor
        // for membership lookup. SA subjects are SA ids, not User ids, so this
        // group retains its SA rejection rather than inheriting owner access.
        // Shared relay/delegated layers apply; exact account:read GETs retain
        // their existing delegated exception.
        .nest("/catalog", catalog_routes)
        .nest("/tools", tools_routes)
        // Like authenticate_mcp: sessions, proxy-scoped access tokens, general
        // API keys (including chat keys), and non-Curation service accounts.
        // AuthUser rejects scheduled keys and Curation SAs; the handler checks
        // proxy scope. REST discovery retains the delegated/relay rejection
        // layers below, even though the MCP transport accepts those classes.
        .route("/mcp/config", get(handlers::mcp::get_mcp_config))
        .route(
            "/auth/agent-key/self",
            get(handlers::auth_agent_key::get_self).delete(handlers::auth_agent_key::delete_self),
        )
        .nest("/connections", connection_routes)
        .nest("/providers", provider_routes)
        .nest("/nodes", node_registration_routes)
        .nest(
            "/oracle",
            oracle_consumer_routes.layer(middleware::from_fn(retire_builtin_oracle)),
        )
        .nest("/connect-links", connect_link_routes)
        .nest("/channel-connect-links", channel_connect_link_routes)
        .nest("/triggers", trigger_routes)
        .nest("/orgs", org_read_routes)
        .layer(middleware::from_fn(reject_delegated_tokens))
        .layer(middleware::from_fn(reject_relay_tokens));

    // Keep the metered NyxAgent and Direct routes under the human session boundary.
    let assistant_proxy_routes =
        assistant_direct_billing_routes!(register_billing_routes, Router::new()).route_layer(
            axum::Extension(
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy,
                ),
            ),
        );
    let assistant_routes = workspace_billing_routes!(register_billing_routes, Router::new())
        .route(
            "/nyxagent/sandboxes",
            get(handlers::assistant_cma_sandboxes::list),
        )
        .route(
            "/nyxagent/sandboxes/{id}",
            get(handlers::assistant_cma_sandboxes::detail)
                .patch(handlers::assistant_cma_sandboxes::label)
                .delete(handlers::assistant_cma_sandboxes::retire),
        )
        .route(
            "/nyxagent/sandboxes/{id}/consent",
            post(handlers::assistant_cma_sandboxes::consent).layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/nyxagent/sandboxes/{id}/commands",
            post(handlers::assistant_cma_sandboxes::commands),
        )
        .route(
            "/nyxagent/sandboxes/{id}/events",
            get(handlers::assistant_cma_sandboxes::events),
        )
        .route(
            "/nyxagent/cma-agents/{id}",
            get(handlers::assistant_cma_agents::detail),
        )
        .route(
            "/nyxagent/cma-agents/{id}/transcript",
            get(handlers::assistant_cma_agents::transcript),
        )
        .route(
            "/nyxagent/cma-agents/{id}/events/snapshot",
            get(handlers::assistant_cma_agents::snapshot),
        )
        .route(
            "/nyxagent/cma-agents/{id}/events",
            get(handlers::assistant_cma_agents::events),
        )
        .route(
            "/nyxagent/cma-agents/{id}/responses/{response_id}",
            get(handlers::assistant_cma_agents::response),
        )
        .route(
            "/nyxagent/cma-agents/{id}/responses/{response_id}/events",
            get(handlers::assistant_cma_agents::response_events),
        )
        .route(
            "/nyxagent/cma-agents/{id}/desktop",
            get(handlers::assistant_cma_agents::desktop),
        )
        .route(
            "/nyxagent/cma-agents/{id}/desktop/ws",
            get(handlers::assistant_cma_agents::desktop_ws),
        )
        .route(
            "/nyxagent/invocations/{key}",
            get(handlers::assistant_invocations::show),
        )
        .route(
            "/nyxagent/invocations/{key}/cancel",
            post(handlers::assistant_invocations::cancel),
        )
        .route(
            "/nyxagent/conversations/{id}/machine-preview-policy",
            get(handlers::machine_activity::get_preview_policy)
                .put(handlers::machine_activity::preview_policy),
        )
        .route("/nyxagent/drafts", post(handlers::assistant_uploads::draft))
        .route(
            "/nyxagent/skill-templates",
            get(handlers::skill_template_catalog::person_list),
        )
        .route(
            "/nyxagent/skill-templates/{slug}/overview",
            get(handlers::agent_skills::template_overview),
        )
        .route(
            "/nyxagent/skill-templates/{slug}/start",
            post(handlers::agent_skills::start_template)
                .layer(axum::extract::DefaultBodyLimit::max(256)),
        )
        .route(
            "/nyxagent/conversations/{id}/attachments",
            post(handlers::assistant_uploads::upload),
        )
        .route(
            "/nyxagent/groups/{id}/attachments",
            post(handlers::assistant_uploads::upload),
        )
        .route(
            "/nyxagent/groups/{id}/attachments/{attachment_id}",
            get(handlers::assistant_uploads::group_content)
                .delete(handlers::assistant_uploads::remove),
        )
        .route("/nyxagent/machines", get(handlers::machine_desktop::list))
        .route(
            "/nyxagent/machines/{node_id}/desktop",
            get(handlers::machine_desktop::upgrade),
        )
        .route(
            "/nyxagent/machines/{node_id}/contexts",
            get(handlers::machine_desktop::contexts),
        )
        .route("/nyxagent/live", get(handlers::assistant_nyxagent::live))
        .route(
            "/nyxagent/action-cards",
            get(handlers::assistant_nyxagent::action_cards),
        )
        .route("/nyxagent/cma-sessions", get(handlers::cma_sessions::list))
        .route(
            "/nyxagent/conversations",
            get(handlers::assistant_nyxagent::list),
        )
        .route(
            "/nyxagent/agents/{id}/guest-conversations",
            get(handlers::org_specialist_channels::guest_conversations),
        )
        .route(
            "/nyxagent/guest-conversations/{id}",
            get(handlers::org_specialist_channels::guest_history),
        )
        .route(
            "/nyxagent/conversations/{id}",
            get(handlers::assistant_nyxagent::localized_history)
                .patch(handlers::assistant_nyxagent::rename),
        )
        .route(
            "/nyxagent/conversations/{id}/turns/{turn_id}/events",
            get(handlers::assistant_nyxagent::resume_events),
        )
        .route(
            "/nyxagent/conversations/{id}/messages/{message_id}/recovery",
            get(handlers::assistant_nyxagent::recovery),
        )
        .route(
            "/nyxagent/conversations/{id}/messages/{message_id}/artifact-delivery",
            post(handlers::assistant_nyxagent::artifact_delivery)
                .layer(axum::extract::DefaultBodyLimit::max(0)),
        )
        .route(
            "/nyxagent/conversations/{id}/model",
            patch(handlers::assistant_nyxagent::change_model),
        )
        .route(
            "/nyxagent/conversations/{id}/context",
            get(handlers::assistant_nyxagent::context),
        )
        .route(
            "/nyxagent/conversations/{id}/context/reset",
            post(handlers::assistant_nyxagent::reset_context),
        )
        .route(
            "/nyxagent/conversations/{id}/stop",
            post(handlers::assistant_nyxagent::stop),
        )
        .route(
            "/nyxagent/conversations/{id}/messages/{message_id}/feedback",
            put(handlers::assistant_feedback::put_conversation)
                .delete(handlers::assistant_feedback::delete_conversation),
        )
        .route(
            "/nyxagent/groups/{id}/messages/{message_id}/feedback",
            put(handlers::assistant_feedback::put_group)
                .delete(handlers::assistant_feedback::delete_group),
        )
        .route(
            "/nyxagent/conversations/{id}/access-mode",
            patch(handlers::assistant_nyxagent::change_access_mode),
        )
        .route(
            "/nyxagent/grant-services",
            get(handlers::assistant_team::grant_services),
        )
        .route(
            "/nyxagent/agents",
            get(handlers::assistant_team::list_agents)
                .post(handlers::assistant_team::create_agent_http),
        )
        .route(
            "/nyxagent/agents/activity",
            get(handlers::assistant_team::list_agent_activity),
        )
        .route(
            "/nyxagent/agents/{id}",
            get(handlers::assistant_team::get_agent)
                .patch(handlers::assistant_team::update_agent)
                .delete(handlers::assistant_team::delete_agent),
        )
        .route(
            "/nyxagent/agents/{id}/org-access",
            get(handlers::assistant_team::get_org_access)
                .put(handlers::assistant_team::put_org_access),
        )
        .route(
            "/nyxagent/skills/catalog",
            get(handlers::agent_skills::catalog),
        )
        .route(
            "/nyxagent/agents/{id}/guest-readiness",
            get(handlers::assistant_team::guest_readiness),
        )
        .route(
            "/nyxagent/agents/{id}/consents",
            get(handlers::assistant_sharing::consents),
        )
        .route(
            "/nyxagent/shared-consents/{id}",
            axum::routing::post(handlers::assistant_sharing::decide_consent),
        )
        .route(
            "/nyxagent/agents/{id}/guild/{workspace}",
            axum::routing::delete(handlers::guild::withdraw_workspace),
        )
        .route(
            "/nyxagent/agents/{id}/guild",
            get(handlers::guild::selection)
                .put(handlers::guild::share)
                .delete(handlers::guild::withdraw),
        )
        .route(
            "/nyxagent/agents/{id}/sharing",
            get(handlers::assistant_sharing::get).put(handlers::assistant_sharing::update),
        )
        .route(
            "/nyxagent/agents/{id}/private-notes",
            get(handlers::assistant_sharing::private_notes)
                .put(handlers::assistant_sharing::update_notes)
                .delete(handlers::assistant_sharing::delete_notes),
        )
        .route(
            "/nyxagent/agents/{id}/shared-memory",
            get(handlers::assistant_sharing::memory)
                .put(handlers::assistant_sharing::update_memory),
        )
        .route(
            "/nyxagent/agents/{id}/system-skills/{skill_id}",
            put(handlers::assistant_system_skills::toggle),
        )
        .route(
            "/nyxagent/agents/{id}/skillsets",
            put(handlers::agent_skills::remove_skillsets),
        )
        .route(
            "/nyxagent/agents/{id}/skills",
            get(handlers::agent_skills::get).put(handlers::agent_skills::set),
        )
        .route(
            "/nyxagent/agents/{id}/skills/history",
            get(handlers::agent_skills::history),
        )
        .route(
            "/nyxagent/agents/{id}/skills/{skill_id}/preview",
            get(handlers::agent_skills::preview_attached),
        )
        .route(
            "/nyxagent/agents/{id}/skills/{skill_id}/files",
            get(handlers::agent_skills::instructions),
        )
        .route(
            "/nyxagent/agents/{id}/skills/{skill_id}/preload",
            put(handlers::agent_skills::set_preload),
        )
        .route(
            "/nyxagent/agents/{id}/skills/{skill_id}/improve",
            post(handlers::agent_skills::improve),
        )
        .route(
            "/nyxagent/agents/{id}/skills/{skill_id}/draft",
            post(handlers::agent_skill_drafts::open),
        )
        .route(
            "/nyxagent/agents/{id}/learning",
            get(handlers::assistant_agent_learning::status)
                .put(handlers::assistant_agent_learning::configure),
        )
        .route(
            "/nyxagent/agents/{id}/learning/consent",
            put(handlers::assistant_agent_learning::consent),
        )
        .route(
            "/nyxagent/agents/{id}/learning/proposals",
            get(handlers::assistant_agent_learning::list),
        )
        .route(
            "/nyxagent/agents/{id}/learning/run",
            post(handlers::assistant_agent_learning::run_now),
        )
        .route(
            "/nyxagent/agents/{id}/learning/proposals/{proposal_id}/reject",
            post(handlers::assistant_agent_learning::reject),
        )
        .route(
            "/nyxagent/agents/{id}/learning/proposals/{proposal_id}",
            get(handlers::assistant_agent_learning::authored_preview)
                .put(handlers::assistant_agent_learning::edit),
        )
        .route(
            "/nyxagent/agents/{id}/learning/proposals/{proposal_id}/validate",
            post(handlers::assistant_agent_learning::validate),
        )
        .route(
            "/nyxagent/agents/{id}/learning/proposals/{proposal_id}/draft",
            put(handlers::assistant_agent_learning::edit_draft),
        )
        .route(
            "/nyxagent/agents/{id}/learning/proposals/{proposal_id}/approve",
            post(handlers::assistant_agent_learning::approve),
        )
        .route(
            "/nyxagent/agents/{id}/learning/proposals/{proposal_id}/reprepare",
            post(handlers::assistant_agent_learning::reprepare),
        )
        .route(
            "/nyxagent/agents/{id}/machines",
            get(handlers::machine_access::get),
        )
        .route(
            "/nyxagent/agents/{id}/machines/{node_id}",
            axum::routing::put(handlers::machine_access::put),
        )
        .route(
            "/nyxagent/agents/{id}/machines/{node_id}/context-request",
            post(handlers::machine_access::request_context),
        )
        .route(
            "/nyxagent/agents/{id}/guest-operations",
            get(handlers::assistant_team::guest_operations),
        )
        .route(
            "/nyxagent/agents/{id}/guest-operations/{service_id}",
            axum::routing::put(handlers::assistant_team::set_guest_operations_http),
        )
        .route(
            "/nyxagent/agents/{id}/operations",
            get(handlers::assistant_team::agent_operations),
        )
        .route(
            "/nyxagent/agents/{id}/operations/{service_id}",
            axum::routing::put(handlers::assistant_team::set_agent_operations_http),
        )
        .route(
            "/nyxagent/agents/{id}/guest-handoff",
            get(handlers::guest_handoff::get)
                .put(handlers::guest_handoff::save)
                .delete(handlers::guest_handoff::clear),
        )
        .route(
            "/nyxagent/agents/{id}/grants",
            axum::routing::put(handlers::assistant_team::set_agent_grants),
        )
        .route(
            "/nyxagent/agents/{id}/destroy",
            post(handlers::assistant_team::destroy_agent_route),
        )
        .route(
            "/nyxagent/agents/{id}/memory",
            post(handlers::assistant_team::set_memory),
        )
        .route(
            "/nyxagent/agents/{id}/memory/{note_id}",
            delete(handlers::assistant_team::delete_memory),
        )
        .route(
            "/nyxagent/settings/organizations",
            get(handlers::assistant_team::get_organization_limits),
        )
        .route(
            "/nyxagent/settings/organizations/{org_id}",
            axum::routing::put(handlers::assistant_team::update_organization_limit),
        )
        .route(
            "/nyxagent/settings",
            get(handlers::assistant_team::get_settings)
                .put(handlers::assistant_team::update_settings),
        )
        .route(
            "/nyxagent/key-requests/{id}",
            get(handlers::assistant_key_request::review)
                .post(handlers::assistant_key_request::issue)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route(
            "/nyxagent/workspaces/cma-creations",
            get(handlers::assistant_workspaces::creation_options)
                .post(handlers::assistant_workspaces::creation_confirm)
                .layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/nyxagent/workspaces/cma-creations/places",
            get(handlers::assistant_workspaces::creation_places),
        )
        .route(
            "/nyxagent/workspaces/cma-creations/jobs",
            get(handlers::assistant_workspaces::creation_jobs),
        )
        .route(
            "/nyxagent/workspaces/cma-creations/{id}",
            get(handlers::assistant_workspaces::creation_get),
        )
        .route(
            "/nyxagent/workspaces/cma-creations/{id}/consent",
            post(handlers::assistant_workspaces::creation_allow)
                .layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/nyxagent/workspaces/cma-creations/{id}/cancel",
            post(handlers::assistant_workspaces::creation_cancel).layer(DefaultBodyLimit::max(64)),
        )
        .route(
            "/nyxagent/workspaces/cma-creations/{id}/review",
            get(handlers::assistant_workspaces::creation_review)
                .post(handlers::assistant_workspaces::creation_accept)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/nyxagent/workspaces/cma-agents",
            get(handlers::assistant_workspaces::cma_agents)
                .post(handlers::assistant_workspaces::cma_change)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/nyxagent/workspaces/cma-agents/{id}",
            get(handlers::assistant_workspaces::cma_review)
                .post(handlers::assistant_workspaces::cma_decide)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/nyxagent/workspaces/reviews",
            get(handlers::guild::pending_reviews),
        )
        .route(
            "/nyxagent/workspaces/reviews/{id}",
            get(handlers::guild::review)
                .post(handlers::guild::decide)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/nyxagent/workspaces/share-return",
            post(handlers::assistant_workspaces::share_return)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/nyxagent/workspaces/requests/{id}",
            get(handlers::assistant_workspaces::read_request),
        )
        .route(
            "/nyxagent/workspaces/requests/{id}/decide",
            post(handlers::assistant_workspaces::decide_request).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/nyxagent/workspaces/templates",
            post(handlers::assistant_workspaces::templates)
                .layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/nyxagent/workspaces/proposals",
            get(handlers::assistant_workspaces::proposals),
        )
        .route(
            "/nyxagent/workspaces/proposals/inventory",
            get(handlers::assistant_workspaces::inventory),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}",
            get(handlers::assistant_workspaces::read_proposal),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}/cma/{index}",
            get(handlers::assistant_workspaces::proposal_cma_review)
                .post(handlers::assistant_workspaces::proposal_cma_decide)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}/edit",
            post(handlers::assistant_workspaces::edit_proposal)
                .layer(axum::extract::DefaultBodyLimit::max(68 * 1024)),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}/confirm",
            post(handlers::assistant_workspaces::confirm_proposal)
                .layer(axum::extract::DefaultBodyLimit::max(68 * 1024)),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}/approve",
            post(handlers::assistant_workspaces::approve_proposal)
                .layer(axum::extract::DefaultBodyLimit::max(68 * 1024)),
        )
        .route(
            "/nyxagent/workspaces/proposals/pending",
            get(handlers::assistant_workspaces::pending),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}/create",
            post(handlers::assistant_workspaces::create_proposal)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}/resume",
            post(handlers::assistant_workspaces::resume_proposal)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}/stop",
            post(handlers::assistant_workspaces::stop_proposal)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}/remove",
            post(handlers::assistant_workspaces::remove_hires)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/nyxagent/workspaces/proposals/{id}/return",
            get(handlers::assistant_workspaces::proposal_return),
        )
        .route(
            "/nyxagent/workspaces/events",
            get(handlers::assistant_workspaces::events),
        )
        .route(
            "/nyxagent/notifications",
            get(handlers::assistant_notifications::list),
        )
        .route(
            "/nyxagent/notifications/summary",
            get(handlers::assistant_notifications::summary),
        )
        .route(
            "/nyxagent/notifications/read",
            post(handlers::assistant_notifications::read),
        )
        .route(
            "/nyxagent/onboarding",
            get(handlers::assistant_onboarding::get_onboarding)
                .put(handlers::assistant_onboarding::save_onboarding),
        )
        .route(
            "/nyxagent/onboarding/suggestions/{id}",
            get(handlers::assistant_onboarding::suggestion_setup),
        )
        .route(
            "/nyxagent/onboarding/suggestions/hide",
            post(handlers::assistant_onboarding::hide_suggestions),
        )
        .route(
            "/nyxagent/onboarding/suggestions/show",
            post(handlers::assistant_onboarding::show_suggestions),
        )
        .route(
            "/nyxagent/channels",
            get(handlers::nyxbot::list_channels).post(handlers::nyxbot::connect_channel),
        )
        .route(
            "/nyxagent/channels/preview",
            post(handlers::org_specialist_channels::preview),
        )
        .route(
            "/nyxagent/custom-event-bindings",
            get(handlers::nyxbot_event_bindings::list)
                .post(handlers::nyxbot_event_bindings::create),
        )
        .route(
            "/nyxagent/custom-event-bindings/{id}",
            get(handlers::nyxbot_event_bindings::get),
        )
        .route(
            "/nyxagent/custom-event-bindings/{id}/revoke",
            post(handlers::nyxbot_event_bindings::revoke),
        )
        .route(
            "/nyxagent/groups",
            get(handlers::assistant_group::list_groups)
                .post(handlers::assistant_group::create_group),
        )
        .route(
            "/nyxagent/groups/{id}",
            get(handlers::assistant_group::get_group)
                .patch(handlers::assistant_group::update_group)
                .delete(handlers::assistant_group::delete_group),
        )
        .route(
            "/nyxagent/groups/{id}/task-proposals/{source}/decision",
            post(handlers::assistant_group_tasks::decide_proposal),
        )
        .route(
            "/nyxagent/groups/{id}/tasks",
            get(handlers::assistant_group_tasks::list)
                .post(handlers::assistant_group_tasks::create),
        )
        .route(
            "/nyxagent/groups/{id}/tasks/{task}",
            get(handlers::assistant_group_tasks::get)
                .patch(handlers::assistant_group_tasks::update),
        )
        .route(
            "/nyxagent/groups/{id}/messages",
            get(handlers::assistant_group::list_messages)
                .post(handlers::assistant_group::post_message),
        )
        .route(
            "/nyxagent/groups/{id}/agents/{agent_id}/guest-requests",
            post(handlers::collaboration_group::request_guest_access),
        )
        .route(
            "/nyxagent/groups/{id}/agents/{agent_id}/guest-requests/{request_id}",
            delete(handlers::collaboration_group::cancel_guest_request),
        )
        .route(
            "/nyxagent/agents/{id}/group-access",
            get(handlers::collaboration_group::owned_guest_groups),
        )
        .route(
            "/nyxagent/collaboration",
            get(handlers::collaboration_group::availability),
        )
        .route(
            "/nyxagent/groups/{id}/invites",
            post(handlers::collaboration_group::invite),
        )
        .route(
            "/nyxagent/groups/{id}/invites/{invite}",
            delete(handlers::collaboration_group::cancel_invite),
        )
        .route(
            "/nyxagent/groups/{id}/participants/{person}",
            post(handlers::collaboration_group::quick_add)
                .delete(handlers::collaboration_group::remove_participant),
        )
        .route(
            "/nyxagent/groups/{id}/leave",
            post(handlers::collaboration_group::leave),
        )
        .route(
            "/nyxagent/groups/{id}/agents/{agent}/guest-access",
            put(handlers::collaboration_group::guest_access),
        )
        .route(
            "/nyxagent/groups/{id}/read",
            post(handlers::collaboration_group::mark_read),
        )
        .route(
            "/nyxagent/groups/{id}/membership",
            post(handlers::collaboration_group::membership),
        )
        .route(
            "/nyxagent/group-invites/preview",
            post(handlers::collaboration_group::preview_invite),
        )
        .route(
            "/nyxagent/group-invites/accept",
            post(handlers::collaboration_group::accept_invite),
        )
        .route(
            "/nyxagent/groups/{id}/requests/{request}/cancel",
            post(handlers::collaboration_group::cancel),
        )
        .route(
            "/nyxagent/groups/{id}/decisions/{decision}",
            post(handlers::collaboration_group::decide),
        )
        .route(
            "/nyxagent/channels/{id}",
            delete(handlers::nyxbot::disconnect_channel).patch(handlers::nyxbot::link_channel),
        )
        .route(
            "/nyxagent/agents/{id}/org-guest-grants",
            get(handlers::org_specialist_channels::adoption_preview)
                .post(handlers::org_specialist_channels::adopt_grants),
        )
        .route(
            "/nyxagent/channels/{id}/org-specialist",
            get(handlers::org_specialist_channels::get)
                .put(handlers::org_specialist_channels::update),
        )
        .route(
            "/nyxagent/channels/{id}/member-link",
            post(handlers::org_specialist_channels::issue)
                .delete(handlers::org_specialist_channels::revoke_self),
        )
        .route(
            "/nyxagent/channels/{id}/member-link/{challenge}",
            get(handlers::org_specialist_channels::challenge),
        )
        .route(
            "/nyxagent/channels/{id}/member-link/{challenge}/confirm",
            post(handlers::org_specialist_channels::confirm),
        )
        .route(
            "/nyxagent/channels/{id}/retry-native-gateway",
            post(handlers::nyxbot::gateway_retry::retry_channel),
        )
        .route(
            "/nyxagent/channels/{id}/chats/{chat_id}/threads",
            get(handlers::nyxbot::thread_controls::list_threads),
        )
        .route(
            "/nyxagent/channels/{id}/chats/{chat_id}/threads/{thread_id}/stop",
            post(handlers::nyxbot::thread_controls::stop_thread),
        )
        .route(
            "/nyxagent/channels/{id}/chats",
            get(handlers::nyxbot::list_channel_chats),
        )
        .route(
            "/nyxagent/channels/{id}/chats/{chat_id}",
            patch(handlers::nyxbot::update_channel_chat),
        )
        .route(
            "/nyxagent/conversations/{id}/acknowledgements/{ack_id}/cma-consent",
            post(handlers::assistant_nyxagent::creation_consent)
                .layer(DefaultBodyLimit::max(65536)),
        )
        .route(
            "/nyxagent/conversations/{id}/acknowledgements/{ack_id}",
            post(handlers::assistant_nyxagent::decide_acknowledgement),
        )
        .route(
            "/nyxagent/conversations/{id}/attachments/{attachment_id}",
            get(handlers::assistant_nyxagent::attachment)
                .delete(handlers::assistant_uploads::remove),
        )
        .route(
            "/readiness",
            get(handlers::assistant_readiness::get_readiness),
        )
        .route("/direct/skills", get(handlers::assistant_direct::skills))
        .route("/direct/models", get(handlers::assistant_direct::models))
        .route(
            "/nyxagent/own-models/{id}",
            axum::routing::put(handlers::assistant_platform_models::save_own_model),
        )
        .route(
            "/nyxagent/credit-notice",
            get(handlers::assistant_platform_models::credit_notice),
        )
        .route(
            "/nyxagent/platform-models",
            get(handlers::assistant_platform_models::list),
        )
        .route("/direct/efforts", get(handlers::assistant_direct::efforts))
        .route(
            "/actions/key-create",
            post(handlers::assistant_action_effects::create_key),
        )
        .route(
            "/actions/key-rotate",
            post(handlers::assistant_action_effects::rotate_key),
        )
        // Wave-2 effect families (WS-0): mounted empty so `routes.rs` stays
        // single-writer while each workstream fills its own router file.
        .nest(
            "/actions/keys",
            handlers::assistant_action_effects_keys::router(),
        )
        .nest(
            "/actions/services",
            handlers::assistant_action_effects_services::router(),
        )
        .nest(
            "/actions/endpoints",
            handlers::assistant_action_effects_endpoints::router(),
        )
        .nest(
            "/actions/nodes",
            handlers::assistant_action_effects_nodes::router(),
        )
        .nest(
            "/actions/providers",
            handlers::assistant_action_effects_providers::router(),
        )
        .nest(
            "/actions/org",
            handlers::assistant_action_effects_org::router(),
        )
        .merge(assistant_proxy_routes)
        .layer(middleware::from_fn(
            crate::mw::auth::reject_oauth_client_tokens,
        ));

    let ssh_billing_routes = ssh_billing_routes!(register_billing_routes, Router::new()).layer(
        middleware::from_fn(handlers::proxy::ingress::approval_wait_budget),
    );

    // Routes that BLOCK service account tokens (human-only endpoints)
    let api_v1_human_only = Router::new()
        .route(
            "/zoho-lark-transfers/review",
            post(handlers::zoho_lark_transfer::review).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/zoho-lark-transfers/{id}/confirm",
            post(handlers::zoho_lark_transfer::confirm).layer(DefaultBodyLimit::max(128)),
        )
        .route(
            "/triggers/{id}/runs/{run_id}/cancel",
            post(handlers::triggers::cancel_run),
        )
        .route(
            "/channel-adapter-bindings",
            get(handlers::call_adapters::list).post(handlers::call_adapters::create),
        )
        .route(
            "/channel-adapter-bindings/{id}",
            axum::routing::delete(handlers::call_adapters::remove),
        )
        .route(
            "/channel-adapter-bindings/{id}/disable",
            post(handlers::call_adapters::disable),
        )
        .route(
            "/channel-adapter-bindings/{id}/verify",
            post(handlers::call_adapters::reverify),
        )
        .route(
            "/channel-adapter-bindings/{id}/custom-llm-setup",
            post(handlers::call_adapters::custom_setup),
        )
        .route(
            "/channel-adapter-bindings/{id}/sessions",
            post(handlers::call_adapters::custom_session),
        )
        .route(
            "/admin/channel-adapter-accounts",
            get(handlers::call_adapters::accounts).post(handlers::call_adapters::account),
        )
        .route(
            "/admin/channel-adapter-allocations",
            get(handlers::call_adapters::allocations).post(handlers::call_adapters::allocate),
        )
        .route(
            "/admin/channel-adapter-accounts/{id}",
            axum::routing::delete(handlers::call_adapters::remove_account),
        )
        .route(
            "/channel-adapter-bindings/{id}/sessions/{sid}/end",
            post(handlers::call_adapters::end_custom_session),
        )
        .route(
            "/admin/channel-adapter-allocations/{id}",
            axum::routing::delete(handlers::call_adapters::revoke_allocation),
        )
        // Mobile compatibility stub: released mobile apps call GET /remote-machines
        // on every Machines inventory load to filter hosted node IDs.
        .route(
            "/remote-machines",
            get(handlers::remote_machine_compat::list_mobile_compat),
        )
        .route(
            "/machines/{node_id}/jobs",
            get(handlers::machine_external_execution::jobs),
        )
        .route(
            "/machine-confirmations",
            get(handlers::machine_external_execution::confirmations),
        )
        .route(
            "/machine-confirmations/{id}/decision",
            post(handlers::machine_external_execution::decide),
        )
        .route(
            "/onboarding/setups/{id}/binding",
            post(handlers::platform_setups::attach_binding),
        )
        .route(
            "/onboarding/link/approve",
            post(handlers::platform_binding::approve),
        )
        .route(
            "/onboarding/link/deny",
            post(handlers::platform_binding::deny),
        )
        .route(
            "/onboarding/bindings",
            get(handlers::platform_binding::list_owned),
        )
        .route(
            "/onboarding/bindings/{id}/revoke",
            post(handlers::platform_binding::revoke),
        )
        .route(
            "/onboarding/anonymous-drafts",
            get(handlers::platform_setups::anonymous_drafts),
        )
        .route(
            "/onboarding/setups/{id}/adopt",
            post(handlers::platform_setups::adopt_draft),
        )
        .route(
            "/onboarding/setups/archived",
            get(handlers::platform_setups::archived),
        )
        .route(
            "/onboarding/setups",
            get(handlers::platform_setups::list).post(handlers::platform_setups::create),
        )
        .route(
            "/onboarding/setups/{id}",
            get(handlers::platform_setups::get)
                .put(handlers::platform_setups::edit)
                .delete(handlers::platform_setups::cancel),
        )
        .route(
            "/onboarding/setups/{id}/telegram-launch",
            post(handlers::platform_setups::launch_creation),
        )
        .route(
            "/onboarding/setups/{id}/approval",
            get(handlers::platform_setups::approval).post(handlers::platform_setups::approve),
        )
        .route(
            "/onboarding/setups/{id}/child-approval",
            post(handlers::platform_setups::approve_child),
        )
        .route(
            "/onboarding/setups/{id}/review",
            post(handlers::platform_setups::review),
        )
        .route(
            "/onboarding/setups/{id}/publish",
            post(handlers::platform_setups::publish),
        )
        .route(
            "/onboarding/setups/{id}/activate",
            post(handlers::platform_setups::activate),
        )
        .route(
            "/onboarding/setups/{id}/pause",
            post(handlers::platform_setups::pause),
        )
        .route(
            "/onboarding/setups/{id}/resume",
            post(handlers::platform_setups::resume),
        )
        .route(
            "/machines/{node_id}/activity",
            get(handlers::machine_activity::list),
        )
        .route(
            "/assistant/nyxagent/agents/{id}/voice-service",
            get(handlers::assistant_voice::voice_service)
                .put(handlers::assistant_voice::publish_voice_service),
        )
        .route(
            "/assistant/nyxagent/dictation/options",
            get(handlers::assistant_voice::dictation_options),
        )
        .route(
            "/assistant/nyxagent/conversations/{id}/dictation",
            get(handlers::assistant_voice::dictation_stream),
        )
        .route(
            "/assistant/nyxagent/voice/options",
            get(handlers::assistant_voice::options),
        )
        .route(
            "/assistant/nyxagent/voice/active",
            get(handlers::assistant_voice::account_active_session),
        )
        .route(
            "/assistant/nyxagent/conversations/{id}/voice-sessions",
            post(handlers::assistant_voice::start)
                .layer(axum::extract::DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/assistant/nyxagent/conversations/{id}/voice-sessions/active",
            get(handlers::assistant_voice::active_session),
        )
        .route(
            "/assistant/nyxagent/conversations/{id}/voice-sessions/{sid}",
            get(handlers::assistant_voice::session_status),
        )
        .route(
            "/assistant/nyxagent/conversations/{id}/voice-sessions/{sid}/stream",
            get(handlers::assistant_voice::stream),
        )
        .route(
            "/assistant/nyxagent/conversations/{id}/voice-sessions/{sid}/control",
            post(handlers::assistant_voice::control),
        )
        .route(
            "/assistant/nyxagent/conversations/{id}/voice-requests/{rid}",
            get(handlers::assistant_voice::request),
        )
        .route(
            "/assistant/nyxagent/conversations/{id}/voice-requests/{rid}/cancel",
            post(handlers::assistant_voice::cancel),
        )
        .route(
            "/machines/updater-image",
            get(handlers::machine_update::updater_image),
        )
        .route("/machines/updates", get(handlers::machine_update::list))
        .route(
            "/machines/{id}/update",
            post(handlers::machine_update::start),
        )
        .route(
            "/machines/{id}/update-policy",
            put(handlers::machine_update::policy),
        )
        .route("/machines/setups", post(handlers::machine_setup::create))
        .route("/machines/setups/{id}", get(handlers::machine_setup::get))
        .route(
            "/machines/setups/{id}/token",
            post(handlers::machine_setup::mint),
        )
        .route(
            "/machines/pair/preview",
            post(handlers::machine_setup::preview),
        )
        .route(
            "/machines/pair/decide",
            post(handlers::machine_setup::decide),
        )
        .route(
            "/saved-logins",
            get(handlers::saved_logins::list).post(handlers::saved_logins::create),
        )
        .route(
            "/saved-logins/creations",
            post(handlers::saved_logins::create_keyed),
        )
        .route(
            "/saved-logins/{id}",
            axum::routing::put(handlers::saved_logins::replace)
                .delete(handlers::saved_logins::delete),
        )
        .route("/options/{option_set}", get(handlers::options::get_options))
        .merge(if router_state.is_some() {
            Router::new()
                .route(
                    "/platform-personal-links/review",
                    post(handlers::platform_personal_bindings::review),
                )
                .route(
                    "/platform-personal-links/approve",
                    post(handlers::platform_personal_bindings::approve),
                )
                .route(
                    "/platform-personal-links/deny",
                    post(handlers::platform_personal_bindings::deny),
                )
                .route(
                    "/platform-personal-links/status",
                    post(handlers::platform_personal_bindings::status),
                )
                .route(
                    "/platform-personal-bindings",
                    get(handlers::platform_personal_bindings::list),
                )
                .route(
                    "/platform-personal-bindings/{id}/revoke",
                    post(handlers::platform_personal_bindings::revoke),
                )
        } else {
            Router::new()
        })
        .route(
            "/channel-bots/telegram-new/claims/preview",
            post(handlers::telegram_new::preview_claim),
        )
        .route(
            "/channel-bots/telegram-new/claims/redeem",
            post(handlers::telegram_new::redeem_claim),
        )
        .route(
            "/channel-bots/telegram-new",
            get(handlers::telegram_new::configuration).post(handlers::telegram_new::begin),
        )
        .route(
            "/channel-bots/telegram-new/requests/{id}",
            get(handlers::telegram_new::get).delete(handlers::telegram_new::cancel),
        )
        .route(
            "/channel-bots/telegram-new/requests/{id}/launch",
            post(handlers::telegram_new::launch),
        )
        .route(
            "/channel-bots/telegram-new/requests/{id}/creation-link",
            post(handlers::telegram_new::creation_link),
        )
        .route(
            "/channel-bots/telegram-new/requests/{id}/regenerate-username",
            post(handlers::telegram_new::regenerate_username),
        )
        .route(
            "/channel-bots/telegram-new/requests/{id}/connect",
            post(handlers::telegram_new::connect),
        )
        .route(
            "/channel-bots/telegram/profile",
            post(handlers::channel_bots::telegram_bot_profile),
        )
        .route(
            "/channel-bots/{id}/delivery",
            post(handlers::channel_meta::bot_delivery),
        )
        .route(
            "/channel-bots/{id}/customer-setup",
            post(handlers::channel_meta::customer_setup),
        )
        .route(
            "/channel-bots/meta/{platform}/start",
            post(handlers::channel_meta::start),
        )
        .route(
            "/channel-bots/meta/{platform}/exchange",
            post(handlers::channel_meta::exchange),
        )
        .route(
            "/channel-bots/meta-sessions/{id}",
            get(handlers::channel_meta::progress),
        )
        .route(
            "/channel-bots/meta-sessions/{id}/finish",
            post(handlers::channel_meta::finish),
        )
        .route(
            "/channel-bots/managed-onboarding/{platform}",
            get(handlers::channel_managed::bootstrap),
        )
        .route(
            "/channel-bots/managed-onboarding/{platform}/complete",
            post(handlers::channel_managed::complete),
        )
        .route(
            "/channel-bots/managed-onboarding/{platform}/start",
            post(handlers::channel_managed::start),
        )
        .route(
            "/channel-bots/{id}/reregister",
            post(handlers::channel_managed::reregister),
        )
        .route(
            "/channel-bots/{id}/reconnect",
            post(handlers::channel_managed::reconnect),
        )
        .route(
            "/channel-bots/{id}/managed-setup/repair",
            post(handlers::channel_managed::repair),
        )
        .route(
            "/auth/agent-key/options",
            post(handlers::auth_agent_key::options),
        )
        .route(
            "/auth/agent-key/approve",
            post(handlers::auth_agent_key::approve),
        )
        .route("/auth/agent-key/deny", post(handlers::auth_agent_key::deny))
        .nest("/assistant", assistant_routes)
        .nest("/auth", auth_routes)
        .route(
            "/devices/code/approve",
            post(handlers::devices::approve_device_code),
        )
        .route(
            "/auth/device/options",
            post(handlers::auth_device::auth_device_options),
        )
        .route(
            "/auth/login-code/options",
            post(handlers::login_code::options),
        )
        .route(
            "/providers/codex-connection",
            get(handlers::codex_connection::status).post(handlers::codex_connection::import),
        )
        .merge(credential_check_billing_routes!(
            register_billing_routes,
            Router::new()
        ))
        .route("/auth/login-code", post(handlers::login_code::mint))
        .route(
            "/auth/login-code/{id}",
            get(handlers::login_code::status).delete(handlers::login_code::cancel),
        )
        .route(
            "/auth/login-code/{id}/revoke",
            post(handlers::login_code::revoke),
        )
        .route(
            "/auth/device/staging",
            post(handlers::staging_qr::forward).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/auth/device/approve",
            post(handlers::auth_device::approve_auth_device),
        )
        .route(
            "/auth/device/approve-agent-key",
            post(handlers::auth_device::approve_auth_device_agent_key),
        )
        .route(
            "/auth/device/deny",
            post(handlers::auth_device::deny_auth_device),
        )
        .route(
            "/channel-connect-links/complete",
            post(handlers::channel_connect_links::complete),
        )
        .route(
            "/channel-connect-links/decline",
            post(handlers::channel_connect_links::decline),
        )
        .route(
            "/channel-connect-links/retry",
            post(handlers::channel_connect_links::retry),
        )
        .route(
            "/channel-connect-links/managed/start",
            post(handlers::channel_connect_links::managed_start),
        )
        .route(
            "/channel-connect-links/managed/complete",
            post(handlers::channel_connect_links::managed_complete),
        )
        .route(
            "/channel-connect-links/telegram/start",
            post(handlers::channel_connect_links::telegram_start),
        )
        .route(
            "/connect-links/complete",
            post(handlers::connect_links::complete_connect_link),
        )
        .route(
            "/connect-links/cancel",
            post(handlers::connect_links::cancel_hosted_connect_link),
        )
        .route("/devices/onboard", post(handlers::devices::onboard_device))
        .route(
            "/devices/onboard/{bootstrap_id}",
            delete(handlers::devices::revoke_onboard_device),
        )
        .route(
            "/devices/onboard/{bootstrap_id}/authorization",
            get(handlers::devices::get_onboard_device_authorization),
        )
        .nest("/users", user_routes)
        .route(
            "/permission-keys",
            post(handlers::permission_keys::create)
                .layer(DefaultBodyLimit::max(nyxid_permissions::MAX_BODY_BYTES)),
        )
        .route(
            "/permission-keys/{id}",
            get(handlers::permission_keys::get)
                .patch(handlers::permission_keys::pause)
                .delete(handlers::permission_keys::revoke),
        )
        .nest("/services", service_routes)
        .nest("/api-keys", api_key_routes)
        .route("/docs", get(handlers::docs::docs_ui))
        .route("/docs/catalog", get(handlers::docs::catalog_ui))
        .route("/docs/openapi.json", get(handlers::docs::openapi_json))
        .route("/docs/asyncapi.json", get(handlers::docs::asyncapi_json))
        .merge(ssh_billing_routes)
        .nest("/sessions", session_routes)
        .nest("/developer", developer_routes)
        .nest("/admin", admin_routes)
        .nest("/notifications", notification_routes)
        .nest("/approvals", approval_routes)
        .nest("/nodes", node_routes)
        .nest("/keys", unified_key_routes)
        .nest("/endpoints", user_endpoint_routes)
        .nest("/api-keys/external", external_api_key_routes)
        .nest("/user-services", user_service_routes)
        .nest("/service-pools", service_pool_routes)
        .nest("/billing", billing_routes)
        .nest("/orgs", org_routes)
        .route(
            "/users/me/primary-org",
            patch(handlers::orgs::set_primary_org),
        )
        .nest("/cli-pairings", cli_pairing_routes)
        .nest("/channel-bots", channel_bot_routes)
        .nest("/channel-conversations", channel_conversation_routes)
        .route(
            "/integrations/openclaw/mappings",
            post(handlers::openclaw_channel::create_mapping),
        )
        .route_layer(axum::Extension(crate::mw::auth::AccountManagementRoute))
        .route("/public/config", get(handlers::health::public_config))
        .layer(middleware::from_fn(reject_delegated_tokens))
        .layer(middleware::from_fn(reject_api_key_tokens))
        .layer(middleware::from_fn(reject_service_account_tokens))
        .layer(middleware::from_fn(reject_relay_tokens));

    let ownership_routes = Router::new()
        .route(
            "/handovers/history",
            get(handlers::admin_ownership::takeover_history),
        )
        .route(
            "/handovers/{direction}/{invitation_id}",
            get(handlers::admin_ownership::handover_detail),
        )
        .route(
            "/handovers",
            post(handlers::admin_ownership::offer_handover),
        )
        .route(
            "/handovers/authorization",
            get(handlers::admin_ownership::handover_authorization),
        )
        .route(
            "/handovers/inventory",
            get(handlers::admin_ownership::handover_inventory),
        )
        .route(
            "/handovers/receipts",
            get(handlers::admin_ownership::handover_receipts),
        )
        .route(
            "/handovers/receipts/{invitation_id}/{slot}",
            get(handlers::admin_ownership::reconnect_review)
                .post(handlers::admin_ownership::reconnect_confirm),
        )
        .route(
            "/handovers/preview",
            post(handlers::admin_ownership::preview_handover),
        )
        .route(
            "/ownership/incoming",
            get(handlers::admin_ownership::incoming),
        )
        .route(
            "/ownership/incoming/{invitation_id}/accept",
            post(handlers::admin_ownership::accept),
        )
        .route(
            "/ownership/incoming/{invitation_id}/decline",
            post(handlers::admin_ownership::decline),
        )
        .route(
            "/ownership/outgoing",
            get(handlers::admin_ownership::outgoing),
        )
        .route(
            "/ownership/outgoing/{invitation_id}/withdraw",
            post(handlers::admin_ownership::withdraw),
        )
        .route(
            "/ownership/{kind}/{id}/authorization",
            get(handlers::admin_ownership::authorization),
        )
        .route(
            "/ownership/{kind}/{id}/destinations",
            get(handlers::admin_ownership::destinations),
        )
        .route(
            "/ownership/{kind}/{id}/preview",
            post(handlers::admin_ownership::preview),
        )
        .route(
            "/ownership/{kind}/{id}/transfer",
            post(handlers::admin_ownership::transfer),
        )
        .layer(middleware::from_fn(reject_delegated_tokens))
        .layer(middleware::from_fn(reject_service_account_tokens))
        .layer(middleware::from_fn(reject_relay_tokens));

    let current_identity = Router::new()
        .route("/users/me", get(handlers::current_identity::get_me))
        .route_layer(axum::Extension(crate::mw::auth::AccountManagementRoute))
        .route_layer(middleware::from_fn(reject_delegated_tokens))
        .route_layer(middleware::from_fn(reject_service_account_tokens))
        .route_layer(middleware::from_fn(reject_relay_tokens));

    let api_v1 = api_v1_public
        .route(
            "/workspace-requests",
            post(handlers::assistant_workspaces::post_request),
        )
        .route(
            "/workspace-requests/{id}",
            get(handlers::assistant_workspaces::get_request)
                .head(|| async { axum::http::StatusCode::METHOD_NOT_ALLOWED }),
        )
        .route(
            "/workspace-plans",
            post(handlers::assistant_workspaces::post_plan),
        )
        .route(
            "/workspace-plans/{id}",
            get(handlers::assistant_workspaces::get_plan),
        )
        .route(
            "/billing/credit-status",
            get(handlers::account_credit_status::get)
                .layer(middleware::from_fn(reject_api_key_tokens))
                .layer(middleware::from_fn(reject_service_account_tokens))
                .layer(middleware::from_fn(reject_relay_tokens))
                .layer(middleware::from_fn(
                    handlers::account_credit_status::no_store,
                )),
        )
        .nest("/billing/sandboxes", handlers::sandbox_billing::router())
        .nest("/catalog-curation", handlers::catalog_curation::router())
        .merge(api_v1_delegated)
        .merge(api_v1_shared)
        .merge(api_v1_human_only)
        .merge(current_identity)
        .merge(key_update_routes)
        .merge(service_preference_writes)
        .merge(ownership_routes);

    let well_known_routes = Router::new()
        .route(
            "/openid-configuration",
            get(handlers::oidc_discovery::openid_configuration),
        )
        .route(
            "/oauth-authorization-server",
            get(handlers::oidc_discovery::oauth_authorization_server_metadata),
        )
        .route("/jwks.json", get(handlers::oidc_discovery::jwks))
        .route(
            "/apex/{provider_id}/jwks.json",
            get(handlers::providers::apex_jwks),
        )
        .route(
            "/oauth-protected-resource",
            get(handlers::oidc_discovery::oauth_protected_resource),
        )
        .route(
            "/openai-apps-challenge",
            get(handlers::oidc_discovery::openai_apps_challenge),
        )
        .route(
            "/apple-app-site-association",
            get(handlers::oidc_discovery::apple_app_site_association),
        )
        .route(
            "/assetlinks.json",
            get(handlers::oidc_discovery::android_asset_links),
        );

    let public_oauth = Router::new()
        .nest("/.well-known", well_known_routes)
        .nest("/oauth", oauth_routes)
        .layer(oauth_public_cors());

    // Webhook routes -- unauthenticated (verified by secret token)
    let webhook_routes = Router::new()
        .route("/telegram", post(handlers::webhooks::telegram_webhook))
        .route("/lago", post(handlers::billing::lago_webhook))
        .route(
            "/stripe-billing",
            post(handlers::billing::stripe_billing_webhook),
        );
    let trigger_webhook_routes = Router::new()
        .route(
            "/{trigger_id}",
            post(handlers::trigger_webhooks::receive_trigger),
        )
        .layer(DefaultBodyLimit::disable());

    // Integration webhook routes -- unauthenticated (verified by HMAC signature)
    let integration_routes = Router::new().route(
        "/openclaw/channel",
        post(handlers::openclaw_channel::handle_channel_message),
    );

    let private = Router::new()
        .route("/health", get(handlers::health::health_check))
        .route("/ready", get(handlers::health::ready))
        .route("/favicon.ico", get(handlers::brand_icons::favicon_ico))
        .route("/favicon.svg", get(handlers::brand_icons::favicon_svg))
        .route("/icon-512.png", get(handlers::brand_icons::icon_png))
        .route("/catalog-icons/{id}", get(handlers::catalog_icons::serve))
        .route("/llms.txt", get(handlers::llms_txt::llms_txt))
        .route("/llms-full.txt", get(handlers::llms_txt::llms_full_txt))
        .route("/login/device", get(handlers::mobile_app_links::device_login))
        .route(
            "/nodes/{node_id}/credentials/pending/{pending_id}/accept",
            get(handlers::credential_accept::accept_page),
        )
        .route(
            "/nodes/credentials/pending/{pending_id}/fan-out/accept",
            get(handlers::credential_accept::fan_out_accept_page),
        )
        .route(
            "/credential-accept/assets/{*file}",
            get(handlers::credential_accept::asset),
        )
        .nest("/api/v1/webhooks", webhook_routes)
        .nest("/api/v1/webhooks/triggers", trigger_webhook_routes)
        // Channel bot webhook routes -- unauthenticated (per-bot signature verified)
        .route("/api/v1/webhooks/call-adapters/{id}", post(handlers::call_adapters::webhook))
        .route("/api/v1/webhooks/call-adapters/{id}/sms-receipts/{send}", post(handlers::call_adapters::sms_receipt))
        .route("/api/v1/webhooks/call-adapters/{id}/socket/{sid}", get(handlers::call_adapters::socket))
        .route("/api/v1/webhooks/call-adapters/{id}/v1/chat/completions", post(handlers::call_adapters::completions))
        .route("/api/v1/webhooks/channel/telegram-new/manager/{id}", post(handlers::telegram_new::scoped_webhook).layer(axum::extract::DefaultBodyLimit::max(256*1024)))
        .route(
            "/api/v1/webhooks/channel/telegram-new/manager",
            post(handlers::telegram_new::webhook)
                .layer(axum::extract::DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/v1/webhooks/channel/{platform}/{bot_id}",
            get(handlers::channel_webhooks::channel_subscription)
                .post(handlers::channel_webhooks::channel_webhook_with_runtime),
        )
        .route("/api/v1/webhooks/channel/{platform}/deauthorize", post(handlers::channel_meta::deauthorize).layer(axum::extract::DefaultBodyLimit::max(20*1024)))
        .route("/api/v1/webhooks/channel/{platform}/data-deletion", post(handlers::channel_meta::data_deletion).layer(axum::extract::DefaultBodyLimit::max(20*1024)))
        .route("/api/v1/webhooks/channel/{platform}/deletions/{id}", get(handlers::channel_meta::deletion_status))
        .route(
            "/api/v1/webhooks/channel/{platform}/platform",
            get(handlers::channel_webhooks::platform_subscription)
                .post(handlers::channel_webhooks::platform_webhook),
        )
        .route(
            "/webhooks/channel/{platform}/platform",
            get(handlers::channel_webhooks::platform_subscription)
                .post(handlers::channel_webhooks::platform_webhook),
        )
        .nest("/api/v1/integrations", integration_routes)
        .nest("/api/v1/node-agent", node_agent_routes)
        // Oracle worker routes -- authenticated by the pool worker token
        // (`nyx_owk_...`) inside each handler, NOT by the JWT middleware,
        // so they mount alongside node-agent rather than inside api_v1.
        // Results can carry multi-MB extracted answers: 16 MiB body cap.
        .nest(
            "/api/v1/oracle/worker",
            Router::new()
                .route("/task", get(handlers::oracle_worker::poll_task))
                .route("/heartbeat", post(handlers::oracle_worker::heartbeat))
                .route(
                    "/login-profile",
                    get(handlers::oracle_login_profiles::current)
                        .post(handlers::oracle_login_profiles::refresh)
                        .layer(DefaultBodyLimit::max(
                            crate::services::oracle_login_snapshot_service::MAX_LOGIN_SNAPSHOT_BASE64_CHARS + 4096,
                        )),
                )
                .route(
                    "/login-snapshots/{snapshot_id}",
                    get(handlers::oracle_worker::fetch_login_snapshot),
                )
                .route("/bundle", get(handlers::oracle_worker::fetch_bundle))
                .route("/ack", post(handlers::oracle_worker::ack))
                .route("/result", post(handlers::oracle_worker::submit_result))
                .route(
                    "/transcript",
                    post(handlers::oracle_worker::submit_transcript),
                )
                .route(
                    "/worker/transcript",
                    post(handlers::oracle_worker::submit_transcript),
                )
                .route("/pin-conv-url", post(handlers::oracle_worker::pin_conv_url))
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
                .layer(middleware::from_fn(retire_builtin_oracle)),
        )
        // NyxBot as the Agent Event Gateway's `nyxbot` provider, and NyxID's
        // direct relay receiver for NyxBot channels. Authenticated inside each
        // handler (the channel's agent key, or NyxID's signed relay callback),
        // NOT by the JWT middleware.
        .nest(
            "/api/v1/nyxbot",
            Router::new()
                .route("/agent-card", get(handlers::nyxbot::agent_card))
                .route(
                    "/bindings/{binding_id}",
                    axum::routing::put(handlers::nyxbot::put_binding)
                        .delete(handlers::nyxbot::delete_binding),
                )
                .route(
                    "/bindings/{binding_id}/conversations/{conversation_id}",
                    axum::routing::put(handlers::nyxbot::put_conversation)
                        .delete(handlers::nyxbot::delete_conversation),
                )
                .route(
                    "/bindings/{binding_id}/conversations/{conversation_id}/events/{event_id}",
                    get(handlers::nyxbot::get_event_context),
                )
                .route("/dispatches", get(handlers::nyxbot::dispatches::get))
                .route("/responses", post(handlers::nyxbot::responses_with_runtime))
                .route("/responses/{response_id}", get(handlers::nyxbot::native_responses::snapshot))
                .route("/responses/{response_id}/events", get(handlers::nyxbot::native_responses::events))
                .route("/relay/{channel_id}", post(handlers::nyxbot::relay_callback))
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .nest("/api/v1", api_v1)
        .merge(public_passthrough_routes)
        // WebSocket endpoint for node agents. Auth happens in-message (not middleware).
        // Rate limiting: global per-IP rate limiter covers HTTP upgrade requests.
        // Connection limiting: NodeWsManager enforces max concurrent connections.
        .route("/api/v1/nodes/ws", get(handlers::node_ws::ws_handler));

    // MCP payloads may contain proxied tool inputs. The handlers retain explicit
    // PROXY_MAX_BODY_SIZE / PUBLIC_PROXY_MAX_BODY_SIZE bounds.
    let mcp_transport_routes = mcp_billing_routes!(register_billing_routes, Router::new())
        .layer(axum::middleware::from_fn(
            handlers::proxy::ingress::callback,
        ))
        .layer(DefaultBodyLimit::disable());
    let public_mcp_routes = public_mcp_billing_routes!(register_billing_routes, Router::new())
        .layer(DefaultBodyLimit::disable());
    let private = private.merge(mcp_transport_routes).merge(public_mcp_routes);
    let private = if let Some(state) = router_state.as_ref().filter(|s| s.guild.is_some()) {
        private.route("/guild/events", handlers::guild::events(state))
    } else {
        private
    };
    let private = if let Some(state) = router_state.as_ref() {
        private.layer(axum::Extension(
            crate::services::platform_manager_transport::compose(
                state.clone(),
                crate::handlers::assistant_team::owner_turn_settled_hook(state.clone()),
                crate::handlers::agent_skills::preload_context(state.clone()),
            ),
        ))
    } else {
        private
    };

    let (public_oauth, private) = if let Some(state) = router_state.as_ref() {
        let layer =
            middleware::from_fn_with_state(state.clone(), crate::mw::cookie_domain::middleware);
        let browser =
            middleware::from_fn_with_state(state.clone(), crate::mw::browser_cookies::middleware);
        (
            {
                let public = public_oauth.layer(layer.clone()).layer(browser.clone());
                if state.config.browser_sso.isolated_cookies {
                    public.layer(middleware::from_fn_with_state(
                        state.clone(),
                        crate::mw::csrf::browser_csrf_middleware,
                    ))
                } else {
                    public
                }
            },
            private.layer(layer).layer(browser),
        )
    } else {
        (public_oauth, private)
    };

    (
        public_oauth.layer(middleware::from_fn(
            crate::services::service_history::context::middleware,
        )),
        private.layer(middleware::from_fn(
            crate::services::service_history::context::middleware,
        )),
    )
}

#[cfg(test)]
mod app_management_tests;

#[cfg(test)]
mod org_membership_tests;

#[cfg(test)]
mod remote_machine_compat_tests;

#[cfg(test)]
mod service_inventory_tests;

#[cfg(test)]
mod proxy_root_tests;

#[cfg(test)]
mod retirement_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    #[tokio::test]
    async fn platform_operation_routes_are_unmounted() {
        let Some(db) = crate::test_utils::connect_test_database("removed_operation_routes").await
        else {
            return;
        };
        let state = crate::test_utils::test_app_state(db.clone());
        let (_, private) = build_router_with_state(state.clone());
        let app = private.with_state(state);
        for (method, path) in [
            ("POST", "/api/v1/platform-ops/x-search"),
            ("POST", "/api/v1/platform-ops/speak"),
            ("POST", "/api/v1/platform-ops/call-and-say"),
            ("GET", "/api/v1/admin/platform-ops"),
            ("PUT", "/api/v1/admin/platform-ops/x_search"),
            ("GET", "/api/v1/admin/platform-ops/vendor-templates"),
            ("POST", "/api/v1/admin/platform-ops/vendor-templates"),
            (
                "PATCH",
                "/api/v1/admin/platform-ops/vendor-templates/legacy-template",
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
        }
        db.drop().await.unwrap();
    }

    /// Worker routes authenticate inside their handlers, so an anonymous call
    /// proves the retirement layer answers before any handler runs. The
    /// consumer routes, which sit behind the JWT layer, are covered by
    /// `handlers::oracle_pools::retirement_tests` with a signed-in caller.
    #[tokio::test]
    async fn builtin_oracle_worker_routes_answer_410_oracle_retired() {
        let Some(db) = crate::test_utils::connect_test_database("oracle_retired_routes").await
        else {
            return;
        };
        let state = crate::test_utils::test_app_state(db.clone());
        let (_, private) = build_router_with_state(state.clone());
        let app = private.with_state(state);
        for (method, path) in [
            ("GET", "/api/v1/oracle/worker/task?worker=w1"),
            ("POST", "/api/v1/oracle/worker/heartbeat"),
            ("GET", "/api/v1/oracle/worker/bundle"),
            ("POST", "/api/v1/oracle/worker/result"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::GONE, "{method} {path}");
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(payload["error"], "oracle_retired", "{method} {path}");
            assert_eq!(payload["error_code"], 11099, "{method} {path}");
        }
        db.drop().await.unwrap();
    }
}

#[cfg(test)]
mod machine_external_runtime_tests;

#[cfg(test)]
mod refusal_throttle_tests;

#[cfg(test)]
mod quick_access_tests;

#[cfg(test)]
mod authenticated_get_tests;

#[cfg(test)]
mod current_identity_tests;
