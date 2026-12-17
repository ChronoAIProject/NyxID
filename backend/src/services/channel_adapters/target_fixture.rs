use crate::errors::AppResult;
use crate::models::channel_bot::ChannelBot;
use crate::services::channel_platform::{
    BotCredentials, BotIdentity, ChannelCapabilities, InboundMessage, MediaCapabilities,
    OutboundCapabilities, OutboundReply, PlatformAdapter, PlatformVerifySecrets,
};

pub(super) const PLATFORM: &str = "test-targets";

pub(super) fn target_test_adapter() -> Box<dyn PlatformAdapter> {
    Box::new(TargetAdapter)
}

struct TargetAdapter;

#[async_trait::async_trait]
impl PlatformAdapter for TargetAdapter {
    fn platform_id(&self) -> &str {
        PLATFORM
    }

    fn outbound_capabilities(&self) -> OutboundCapabilities {
        OutboundCapabilities {
            initiated_send: true,
            ..OutboundCapabilities::NONE
        }
    }

    fn media_capabilities(&self) -> MediaCapabilities {
        MediaCapabilities::ALL
    }

    fn conversation_capabilities(&self, target: &str) -> ChannelCapabilities {
        let mut caps = self.platform_capabilities();
        if target == "text-only" {
            caps.outbound.initiated_send = false;
            caps.media.outbound = &[];
        }
        caps
    }

    async fn send_reply(
        &self,
        _http: &reqwest::Client,
        credentials: &BotCredentials<'_>,
        target: &str,
        reply: &OutboundReply,
    ) -> AppResult<Option<String>> {
        assert_eq!(credentials.token, "bot-token");
        assert!(target == "chat_123" || (target == "text-only" && reply.attachments.is_empty()));
        Ok(Some("accepted-123".into()))
    }

    async fn verify_webhook(
        &self,
        _bot: &ChannelBot,
        _secrets: Option<&PlatformVerifySecrets>,
        _headers: &axum::http::HeaderMap,
        _body: &[u8],
    ) -> AppResult<()> {
        unreachable!()
    }

    async fn parse_inbound(&self, _body: &[u8]) -> AppResult<Vec<InboundMessage>> {
        unreachable!()
    }

    async fn register_webhook(
        &self,
        _http: &reqwest::Client,
        _token: &str,
        _url: &str,
        _secret: &str,
    ) -> AppResult<()> {
        unreachable!()
    }

    async fn verify_bot_token(
        &self,
        _http: &reqwest::Client,
        _credentials: &BotCredentials<'_>,
    ) -> AppResult<BotIdentity> {
        unreachable!()
    }
}
