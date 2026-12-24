//! Closed web pageview input and server-issued analytics session proofs.
use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use uuid::{Uuid, Variant, Version};

use crate::crypto::hmac_keys::HmacKeyInit;
use crate::errors::{AppError, AppResult};
use crate::mw::auth::{AuthMethod, AuthUser};

use super::{TelemetryContext, scrub};

const MAX_SESSION_AGE: TimeDelta = TimeDelta::hours(24);
const MAX_FUTURE_SKEW: TimeDelta = TimeDelta::seconds(30);

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebRoute {
    Dashboard,
    Activity,
    Assistant,
    AssistantLearn,
    AssistantPlugins,
    AssistantApprovals,
    AssistantAutomations,
    AssistantMachines,
    AssistantSandboxes,
    AssistantSandbox,
    AssistantCmaAgent,
    Keys,
    Key,
    ApiKey,
    ServiceGroup,
    Tools,
    Services,
    Service,
    ServiceEdit,
    Providers,
    ProvidersManage,
    Provider,
    ProviderEdit,
    Models,
    Settings,
    Consents,
    DeveloperApps,
    DeveloperApp,
    Triggers,
    Nodes,
    Node,
    Billing,
    ApprovalHistory,
    ApprovalGrants,
    ChannelBots,
    ChannelBot,
    ChannelConversation,
    Orgs,
    Org,
    Guide,
    IntegrationGuide,
    Privacy,
    Terms,
    DataDeletion,
    PublicHome,
    PublicNyxbot,
    PublicSolutions,
    PublicHowItWorks,
    PublicSecurity,
    PublicAgents,
    PublicPricing,
    PublicIntegrations,
    PublicBlog,
    PublicContact,
    PublicSolutionsRestaurantManager,
    PublicSolutionsHelpDesk,
    PublicSolutionsAppointmentBooker,
    PublicSolutionsCallbackQueue,
    PublicSolutionsStockAnalyst,
    PublicSolutionsNewsAggregator,
    PublicSolutionsDeskResearcher,
    PublicSolutionsXLeadCatcher,
    PublicSolutionsBackOfficeClerk,
    Docs,
}

impl WebRoute {
    fn path(self) -> &'static str {
        match self {
            Self::Dashboard => "/dashboard",
            Self::Activity => "/activity",
            Self::Assistant => "/assistant",
            Self::AssistantLearn => "/assistant/learn",
            Self::AssistantPlugins => "/assistant/plugins",
            Self::AssistantApprovals => "/assistant/approvals",
            Self::AssistantAutomations => "/assistant/automations",
            Self::AssistantMachines => "/assistant/machines",
            Self::AssistantSandboxes => "/assistant/sandboxes",
            Self::AssistantSandbox => "/assistant/sandboxes/:id",
            Self::AssistantCmaAgent => "/assistant/cma-agents/:id",
            Self::Keys => "/keys",
            Self::Key => "/keys/:id",
            Self::ApiKey => "/keys/api-key/:id",
            Self::ServiceGroup => "/keys/services/:id",
            Self::Tools => "/tools",
            Self::Services => "/services",
            Self::Service => "/services/:id",
            Self::ServiceEdit => "/services/:id/edit",
            Self::Providers => "/providers",
            Self::ProvidersManage => "/providers/manage",
            Self::Provider => "/providers/:id",
            Self::ProviderEdit => "/providers/:id/edit",
            Self::Models => "/models",
            Self::Settings => "/settings",
            Self::Consents => "/settings/consents",
            Self::DeveloperApps => "/developer/apps",
            Self::DeveloperApp => "/developer/apps/:id",
            Self::Triggers => "/triggers",
            Self::Nodes => "/nodes",
            Self::Node => "/nodes/:id",
            Self::Billing => "/billing",
            Self::ApprovalHistory => "/approvals/history",
            Self::ApprovalGrants => "/approvals/grants",
            Self::ChannelBots => "/channel-bots",
            Self::ChannelBot => "/channel-bots/:id",
            Self::ChannelConversation => "/channel-bots/:id/conversations/:id",
            Self::Orgs => "/orgs",
            Self::Org => "/orgs/:id",
            Self::Guide => "/guide",
            Self::IntegrationGuide => "/integration-guide",
            Self::Privacy => "/privacy",
            Self::Terms => "/terms",
            Self::DataDeletion => "/data-deletion",
            Self::PublicHome => "/",
            Self::PublicNyxbot => "/nyxbot",
            Self::PublicSolutions => "/solutions",
            Self::PublicHowItWorks => "/how-it-works",
            Self::PublicSecurity => "/security",
            Self::PublicAgents => "/agents",
            Self::PublicPricing => "/pricing",
            Self::PublicIntegrations => "/integrations",
            Self::PublicBlog => "/blog",
            Self::PublicContact => "/contact",
            Self::PublicSolutionsRestaurantManager => "/solutions/restaurant-manager",
            Self::PublicSolutionsHelpDesk => "/solutions/help-desk",
            Self::PublicSolutionsAppointmentBooker => "/solutions/appointment-booker",
            Self::PublicSolutionsCallbackQueue => "/solutions/callback-queue",
            Self::PublicSolutionsStockAnalyst => "/solutions/stock-analyst",
            Self::PublicSolutionsNewsAggregator => "/solutions/news-aggregator",
            Self::PublicSolutionsDeskResearcher => "/solutions/desk-researcher",
            Self::PublicSolutionsXLeadCatcher => "/solutions/x-lead-catcher",
            Self::PublicSolutionsBackOfficeClerk => "/solutions/back-office-clerk",
            Self::Docs => "/docs",
        }
    }

    fn is_public(self) -> bool {
        matches!(
            self,
            Self::PublicHome
                | Self::PublicNyxbot
                | Self::PublicSolutions
                | Self::PublicHowItWorks
                | Self::PublicSecurity
                | Self::PublicAgents
                | Self::PublicPricing
                | Self::PublicIntegrations
                | Self::PublicBlog
                | Self::PublicContact
                | Self::PublicSolutionsRestaurantManager
                | Self::PublicSolutionsHelpDesk
                | Self::PublicSolutionsAppointmentBooker
                | Self::PublicSolutionsCallbackQueue
                | Self::PublicSolutionsStockAnalyst
                | Self::PublicSolutionsNewsAggregator
                | Self::PublicSolutionsDeskResearcher
                | Self::PublicSolutionsXLeadCatcher
                | Self::PublicSolutionsBackOfficeClerk
                | Self::Docs
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Locale {
    En,
    Zh,
}

#[derive(Deserialize)]
pub enum WebPageviewName {
    #[serde(rename = "web.page_view")]
    PageView,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebPageviewEvent {
    #[serde(rename = "name")]
    _name: WebPageviewName,
    pub props: WebPageviewInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebPageviewInput {
    route: WebRoute,
    locale: Option<Locale>,
    session: String,
    pub pageview_revision: String,
}

impl WebPageviewInput {
    pub fn validate(&self) -> AppResult<()> {
        if self.route.is_public() != self.locale.is_some()
            || matches!(
                (self.route, self.locale),
                (WebRoute::Docs, Some(Locale::Zh))
            )
            || Uuid::try_parse(&self.pageview_revision).is_err()
            || split_session(&self.session).is_none()
        {
            return Err(invalid_pageview());
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub struct SessionOffer {
    token: String,
    epoch: String,
}

type HmacSha256 = Hmac<Sha256>;

/// Uses the existing deployment key with a separate domain and binds proofs
/// to the authoritative cookie session, person and account-consent revision.
pub struct SessionAuthority(HmacSha256);

impl SessionAuthority {
    pub fn for_request(
        auth: &AuthUser,
        context: &TelemetryContext,
        account: &str,
        revision: &str,
        pageview_revision: &str,
        deployment_key: &[u8],
    ) -> Option<Self> {
        if auth.auth_method != AuthMethod::Session
            || context.surface != "ui"
            || !context.analytics_allowed
            || context.analytics_account.as_deref() != Some(account)
        {
            return None;
        }
        let auth_session = auth.session_id?;
        let mut mac = HmacSha256::new_from_slice(deployment_key).expect("valid HMAC key");
        mac.update(b"nyxid:web-pageview-session:v2");
        mac.update(auth.user_id.as_bytes());
        mac.update(auth_session.as_bytes());
        mac.update(revision.as_bytes());
        mac.update(b"\0");
        mac.update(pageview_revision.as_bytes());
        Some(Self(mac))
    }

    pub fn offer(&self, at: DateTime<Utc>) -> SessionOffer {
        let id = Uuid::new_v7(uuid::Timestamp::from_unix(
            uuid::NoContext,
            at.timestamp() as u64,
            at.timestamp_subsec_nanos(),
        ));
        let epoch = hex::encode(self.0.clone().finalize().into_bytes());
        let mut mac = self.0.clone();
        // The separator is outside the ASCII consent revision alphabet.
        mac.update(b"\0");
        mac.update(id.as_bytes());
        let token = format!("{id}.{}", hex::encode(mac.finalize().into_bytes()));
        SessionOffer { token, epoch }
    }

    pub fn verify(
        self,
        input: &WebPageviewInput,
        origin: &str,
        at: DateTime<Utc>,
    ) -> AppResult<Option<VerifiedPageview>> {
        let (id, tag) = split_session(&input.session).ok_or_else(invalid_pageview)?;
        let (seconds, nanos) = id.get_timestamp().ok_or_else(invalid_pageview)?.to_unix();
        let started_at =
            DateTime::from_timestamp(seconds as i64, nanos).ok_or_else(invalid_pageview)?;
        let mut mac = self.0;
        mac.update(b"\0");
        mac.update(id.as_bytes());
        if !valid_at(started_at, at) || mac.verify_slice(&tag).is_err() {
            return Err(invalid_pageview());
        }
        Ok(VerifiedPageview::new(input, origin, id, started_at))
    }
}

fn invalid_pageview() -> AppError {
    AppError::ValidationError("Invalid web pageview".into())
}

fn split_session(token: &str) -> Option<(Uuid, [u8; 32])> {
    let (id, signature) = token.split_once('.')?;
    if id.len() != 36 || signature.len() != 64 {
        return None;
    }
    let id = Uuid::try_parse(id).ok()?;
    if id.get_version() != Some(Version::SortRand) || id.get_variant() != Variant::RFC4122 {
        return None;
    }
    let mut tag = [0u8; 32];
    hex::decode_to_slice(signature, &mut tag).ok()?;
    Some((id, tag))
}

fn valid_at(started_at: DateTime<Utc>, at: DateTime<Utc>) -> bool {
    (-MAX_FUTURE_SKEW..MAX_SESSION_AGE).contains(&(at - started_at))
}

#[derive(Clone, Debug)]
pub struct VerifiedPageview {
    url: String,
    host: String,
    path: String,
    session_id: Uuid,
    started_at: DateTime<Utc>,
}

impl VerifiedPageview {
    fn new(
        input: &WebPageviewInput,
        origin: &str,
        session_id: Uuid,
        started_at: DateTime<Utc>,
    ) -> Option<Self> {
        let origin = url::Url::parse(origin).ok()?;
        if !matches!(origin.scheme(), "http" | "https")
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.path() != "/"
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            return None;
        }
        let host = origin.host_str()?.to_owned();
        let path = match (input.locale, input.route.path()) {
            (Some(Locale::Zh), "/") => "/zh".to_owned(),
            (Some(Locale::Zh), path) => format!("/zh{path}"),
            (_, path) => path.to_owned(),
        };
        let url = format!("{}{path}", origin.origin().ascii_serialization());
        Some(Self {
            url,
            host,
            path,
            session_id,
            started_at,
        })
    }

    pub(super) fn properties(&self, at: DateTime<Utc>) -> Option<(Value, DateTime<Utc>)> {
        if !valid_at(self.started_at, at) {
            return None;
        }
        let mut properties = json!({
            "$current_url": self.url,
            "$host": self.host,
            "$pathname": self.path,
        });
        // Apply the ordinary scrubber to URL metadata. If a deployment origin
        // is redacted, drop the pageview to keep URL and host usable together.
        let original = properties.clone();
        scrub::scrub_value(&mut properties);
        if properties != original {
            return None;
        }
        // The generic scrubber removes UUIDs. Only this server-minted and
        // verified UUIDv7 can be added after that pass.
        properties["$session_id"] = json!(self.session_id);
        // PostHog requires the event to be at or after the UUIDv7 timestamp,
        // including when another replica issued the session slightly ahead.
        Some((properties, at.max(self.started_at)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(route: &str, locale: Option<&str>, token: &str) -> WebPageviewInput {
        serde_json::from_value(json!({ "route": route, "locale": locale, "session": token, "pageview_revision": "11111111-1111-4111-8111-111111111111" }))
            .unwrap()
    }

    #[test]
    fn only_minted_uuidv7_is_exported_for_the_matching_authority_and_event_time() {
        let account = Uuid::new_v4().to_string();
        let mut auth = crate::test_utils::test_auth_user(&account);
        auth.session_id = Some(Uuid::new_v4());
        let mut context = TelemetryContext {
            surface: "ui",
            analytics_account: Some(account.clone()),
            analytics_allowed: true,
            ..Default::default()
        };
        let authority = |auth: &AuthUser, context: &TelemetryContext, rev: &str| {
            SessionAuthority::for_request(
                auth,
                context,
                &account,
                rev,
                "11111111-1111-4111-8111-111111111111",
                &[7; 32],
            )
        };
        let now = Utc::now();
        let origin = "https://studio.example.test:8443";
        let offered = authority(&auth, &context, "epoch").unwrap().offer(now);
        let event = input("assistant_sandbox", None, &offered.token);
        event.validate().unwrap();
        let pageview = authority(&auth, &context, "epoch")
            .unwrap()
            .verify(&event, origin, now)
            .unwrap()
            .unwrap();

        let (props, timestamp) = pageview.properties(now).unwrap();
        let (id, _) = split_session(&offered.token).unwrap();
        assert_eq!(timestamp, now);
        assert_ne!(Some(id), auth.session_id);
        assert_eq!(
            props,
            json!({
                "$session_id": id,
                "$current_url": "https://studio.example.test:8443/assistant/sandboxes/:id",
                "$host": "studio.example.test",
                "$pathname": "/assistant/sandboxes/:id"
            })
        );
        let forged = input(
            "assistant",
            None,
            &format!("{}.{}", Uuid::now_v7(), &offered.token[37..]),
        );
        assert!(
            authority(&auth, &context, "epoch")
                .unwrap()
                .verify(&forged, origin, Utc::now())
                .is_err()
        );
        assert!(
            authority(&auth, &context, "regrant")
                .unwrap()
                .verify(&event, origin, now)
                .is_err()
        );
        let mut next_login = auth.clone();
        next_login.session_id = Some(Uuid::new_v4());
        assert!(
            authority(&next_login, &context, "epoch")
                .unwrap()
                .verify(&event, origin, now)
                .is_err()
        );

        let other = Uuid::new_v4().to_string();
        let mut other_auth = crate::test_utils::test_auth_user(&other);
        other_auth.session_id = auth.session_id;
        context.analytics_account = Some(other.clone());
        assert!(
            SessionAuthority::for_request(
                &other_auth,
                &context,
                &other,
                "epoch",
                "11111111-1111-4111-8111-111111111111",
                &[7; 32]
            )
            .unwrap()
            .verify(&event, origin, now)
            .is_err()
        );
        assert!(authority(&auth, &context, "epoch").is_none());

        context.analytics_account = Some(account.clone());
        context.analytics_allowed = false;
        assert!(authority(&auth, &context, "epoch").is_none());
        context.analytics_allowed = true;
        context.surface = "mobile";
        assert!(authority(&auth, &context, "epoch").is_none());
        context.surface = "ui";
        auth.auth_method = AuthMethod::AccessToken;
        assert!(authority(&auth, &context, "epoch").is_none());
    }

    #[test]
    fn signed_sessions_have_the_same_clock_skew_and_age_bounds_at_verify_and_capture() {
        let started_at = DateTime::from_timestamp_millis(1_800_000_000_000).unwrap();
        let authority = || SessionAuthority(HmacSha256::new_from_slice(&[7; 32]).unwrap());
        let offer = authority().offer(started_at);
        let input = input("assistant", None, &offer.token);
        let verify = |at| authority().verify(&input, "https://studio.example.test", at);
        let pageview = verify(started_at).unwrap().unwrap();
        let one_ms = TimeDelta::milliseconds(1);

        for at in [
            started_at - TimeDelta::seconds(30),
            started_at - one_ms,
            started_at,
            started_at + one_ms,
            started_at + TimeDelta::hours(24) - one_ms,
        ] {
            assert!(verify(at).unwrap().is_some(), "verify at {at}");
            let (_, timestamp) = pageview.properties(at).expect("capture in range");
            assert_eq!(timestamp, started_at.max(at));
        }
        for at in [
            started_at - TimeDelta::seconds(30) - one_ms,
            started_at + TimeDelta::hours(24),
            started_at + TimeDelta::hours(24) + one_ms,
        ] {
            assert!(verify(at).is_err(), "verify at {at}");
            assert!(pageview.properties(at).is_none(), "capture at {at}");
        }
    }

    #[test]
    fn trusted_origin_and_finite_public_paths_stay_intact_after_scrubbing() {
        let now = Utc::now();
        let mut mac = HmacSha256::new_from_slice(&[7; 32]).unwrap();
        mac.update(b"test");
        let offer = SessionAuthority(mac.clone()).offer(now);
        let event = input("public_solutions_help_desk", Some("zh"), &offer.token);
        let verify = |origin| {
            SessionAuthority(mac.clone())
                .verify(&event, origin, now)
                .unwrap()
        };
        let (props, _) = verify("https://studio.example.test")
            .unwrap()
            .properties(now)
            .unwrap();
        assert_eq!(props["$pathname"], "/zh/solutions/help-desk");
        assert_eq!(
            props["$current_url"],
            "https://studio.example.test/zh/solutions/help-desk"
        );
        for invalid in [
            "https://studio.example.test/extra",
            "https://studio.example.test/?query=private",
            "https://user:pass@studio.example.test",
            "https://studio.example.test/#fragment",
            "file:///tmp",
        ] {
            assert!(verify(invalid).is_none());
        }
        assert!(
            verify("https://nyxid_sensitive.example.test")
                .unwrap()
                .properties(now)
                .is_none()
        );
    }
}
