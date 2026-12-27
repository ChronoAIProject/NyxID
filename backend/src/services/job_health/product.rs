//! Product operations over registered routes and server-confirmed milestones.
use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

use axum::http::{Method, StatusCode};

macro_rules! labels {
    ($name:ident { $($variant:ident => $label:literal),+ $(,)? }) => {
        #[derive(Clone, Copy)]
        pub(crate) enum $name { $($variant),+ }
        impl $name {
            const ALL: &[Self] = &[$(Self::$variant),+];
            fn label(self) -> &'static str {
                match self { $(Self::$variant => $label),+ }
            }
        }
    };
}

labels!(Operation {
    Registration => "registration", Verification => "verification", Login => "login", Mfa => "mfa",
    Keys => "keys", Services => "services", Mcp => "mcp", Proxy => "proxy", Inference => "inference",
    Assistant => "assistant", Ssh => "ssh", Nodes => "nodes", Approvals => "approvals",
    Organizations => "organizations", Billing => "billing", AnalyticsRelay => "analytics_relay",
    Api => "api",
});
labels!(Outcome {
    Success => "http_2xx", Upgrade => "http_101", Redirect => "http_3xx",
    Refused => "http_4xx", RateLimited => "http_429", Failed => "http_5xx", Other => "http_other",
});
labels!(Milestone {
    Signup => "signup", EmailVerified => "email_verified", Login => "login", AgentLogin => "agent_login",
    MfaSucceeded => "mfa_succeeded", MfaFailed => "mfa_failed",
    KeyCreated => "key_created", KeyDeleted => "key_deleted",
    ServiceConnected => "service_connected", ServiceDisconnected => "service_disconnected",
    McpStarted => "mcp_started", SshOpened => "ssh_opened", NodeRegistered => "node_registered", NodeConnected => "node_connected",
    ApprovalDecided => "approval_decided", ProxyUpstreamSuccess => "proxy_upstream_success",
    ProxyError => "proxy_error",
});

impl Operation {
    pub(super) fn for_route(route: &str, method: &Method) -> Option<Self> {
        if method == Method::OPTIONS {
            return None;
        }
        let route = route.trim_end_matches('/');
        if matches!(route, "/mcp" | "/public/mcp") || route.starts_with("/mcp/") {
            return Some(Self::Mcp);
        }
        if matches!(
            route,
            "/v1/chat/completions" | "/v1/responses" | "/v1/messages" | "/v1/embeddings"
        ) {
            return Some(Self::Inference);
        }
        if route.starts_with("/public/s/") {
            return Some(Self::Proxy);
        }
        let route = route.strip_prefix("/api/v1/")?;
        if matches!(route, "auth/register" | "auth/setup")
            || (route == "auth/social/{provider}" && method == Method::POST)
        {
            return Some(Self::Registration);
        }
        if matches!(route, "auth/verify-email" | "auth/resend-verification") {
            return Some(Self::Verification);
        }
        if route == "users/me/analytics/events" {
            return Some(Self::AnalyticsRelay);
        }
        Some(match route.split('/').next()? {
            "auth" if route.starts_with("auth/mfa/") || route == "auth/approval/{id}/mfa" => {
                Self::Mfa
            }
            "auth"
                if matches!(
                    route,
                    "auth/login"
                        | "auth/browser-sso/callback"
                        | "auth/social/{provider}/callback"
                        | "auth/social/apple/callback"
                        | "auth/social/mobile-code/redeem"
                        | "auth/cli-code/redeem"
                        | "auth/cli-token"
                ) =>
            {
                Self::Login
            }
            "keys" | "api-keys" => Self::Keys,
            "services" | "user-services" | "service-pools" | "connections" | "providers"
            | "endpoints" => Self::Services,
            "proxy" | "permission-execution" => Self::Proxy,
            "llm" | "inference" => Self::Inference,
            "assistant" => Self::Assistant,
            "ssh" => Self::Ssh,
            "nodes" | "node-agent" => Self::Nodes,
            "approvals" => Self::Approvals,
            "orgs" => Self::Organizations,
            "billing" | "webhooks"
                if route.starts_with("billing")
                    || matches!(route, "webhooks/lago" | "webhooks/stripe-billing") =>
            {
                Self::Billing
            }
            _ => Self::Api,
        })
    }
}

#[derive(Default)]
pub(super) struct Operations {
    outcomes: [[AtomicU64; Outcome::ALL.len()]; Operation::ALL.len()],
    milestones: [AtomicU64; Milestone::ALL.len()],
}

impl Operations {
    pub(super) fn response(&self, operation: Operation, status: StatusCode) {
        let outcome = match status {
            StatusCode::SWITCHING_PROTOCOLS => Outcome::Upgrade,
            StatusCode::TOO_MANY_REQUESTS => Outcome::RateLimited,
            value if value.is_success() => Outcome::Success,
            value if value.is_redirection() => Outcome::Redirect,
            value if value.is_client_error() => Outcome::Refused,
            value if value.is_server_error() => Outcome::Failed,
            _ => Outcome::Other,
        };
        self.outcomes[operation as usize][outcome as usize].fetch_add(1, Relaxed);
    }

    pub(super) fn milestone(&self, milestone: Milestone) {
        self.milestones[milestone as usize].fetch_add(1, Relaxed);
    }

    #[cfg(test)]
    pub(super) fn milestone_count(&self, milestone: Milestone) -> u64 {
        self.milestones[milestone as usize].load(Relaxed)
    }

    pub(super) fn render(&self, text: &mut String) {
        writeln!(text, "# HELP nyxid_product_http_operations_total Response headers by registered operation family and outcome.\n# TYPE nyxid_product_http_operations_total counter").unwrap();
        for &operation in Operation::ALL {
            for &outcome in Outcome::ALL {
                let value = self.outcomes[operation as usize][outcome as usize].load(Relaxed);
                writeln!(text, "nyxid_product_http_operations_total{{operation=\"{}\",outcome=\"{}\"}} {value}", operation.label(), outcome.label()).unwrap();
            }
        }
        writeln!(text, "# HELP nyxid_product_milestones_total Server-confirmed milestones.\n# TYPE nyxid_product_milestones_total counter").unwrap();
        for &milestone in Milestone::ALL {
            let value = self.milestones[milestone as usize].load(Relaxed);
            writeln!(
                text,
                "nyxid_product_milestones_total{{milestone=\"{}\"}} {value}",
                milestone.label()
            )
            .unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_closed_outcomes_and_milestones_are_rendered() {
        let counters = Operations::default();
        let route = Operation::for_route("/api/v1/proxy/s/{slug}/{*path}", &Method::GET).unwrap();
        counters.response(route, StatusCode::OK);
        counters.response(route, StatusCode::TOO_MANY_REQUESTS);
        counters.milestone(Milestone::EmailVerified);
        assert!(Operation::for_route("<unmatched>", &Method::GET).is_none());
        assert!(Operation::for_route("/api/v1/auth/login", &Method::OPTIONS).is_none());
        for (path, method, expected) in [
            ("/api/v1/auth/register", Method::POST, "registration"),
            ("/api/v1/auth/login", Method::POST, "login"),
            ("/api/v1/auth/mfa/verify", Method::POST, "mfa"),
            ("/api/v1/auth/logout", Method::POST, "api"),
            ("/api/v1/auth/refresh", Method::POST, "api"),
            ("/api/v1/auth/reset-password", Method::POST, "api"),
            ("/api/v1/orgs", Method::POST, "organizations"),
            ("/api/v1/llm/gateway/v1/{*path}", Method::POST, "inference"),
            ("/mcp", Method::POST, "mcp"),
        ] {
            assert_eq!(
                Operation::for_route(path, &method).unwrap().label(),
                expected
            );
        }
        let mut text = String::new();
        counters.render(&mut text);
        assert!(text.contains("operation=\"proxy\",outcome=\"http_2xx\"} 1\n"));
        assert!(text.contains("operation=\"proxy\",outcome=\"http_429\"} 1\n"));
        assert!(text.contains("milestone=\"email_verified\"} 1\n"));
        assert!(!text.contains("slug") && !text.contains("/api/"));
    }
}
