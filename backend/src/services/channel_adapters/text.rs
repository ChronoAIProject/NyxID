//! Stateless text protocol selection, including persisted renderer compatibility.
use super::super::channel_text::{TextLimit, Units};
use crate::errors::{AppError, AppResult};

pub(crate) const SLACK_RENDERER_VERSION: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextProtocol {
    Telegram,
    Discord,
    Slack,
    WhatsApp,
    Lark,
    Messenger,
    Instagram,
    X,
    Email,
    Other,
}

impl TextProtocol {
    pub(crate) fn resolve(platform: &str) -> Self {
        match platform {
            "telegram" | "telegram-new" => Self::Telegram,
            "discord" => Self::Discord,
            "slack" => Self::Slack,
            "whatsapp" => Self::WhatsApp,
            "lark" | "feishu" => Self::Lark,
            "messenger" => Self::Messenger,
            "instagram" => Self::Instagram,
            "x" => Self::X,
            "aurinko" => Self::Email,
            _ => Self::Other,
        }
    }

    pub(crate) fn limit(self) -> TextLimit {
        let (units, budget) = match self {
            Self::Lark => (Units::JsonBytes, 30 * 1024 - r#"{"text":""}"#.len()),
            Self::Telegram => (Units::Utf16, 4096),
            Self::Discord | Self::Messenger | Self::Email | Self::Other => (Units::Utf16, 2000),
            Self::Instagram => (Units::Utf8, 1000),
            Self::Slack => (Units::Scalars, 40_000),
            Self::WhatsApp => (Units::Scalars, 4096),
            Self::X => (Units::Scalars, 10_000),
        };
        TextLimit::new(units, budget)
    }

    pub(crate) fn adapter_owned(self, target: &str) -> bool {
        self == Self::Email || (self == Self::X && super::x::is_public_conversation(target))
    }

    pub(crate) fn entities(self) -> bool {
        self == Self::Telegram
    }

    pub(crate) fn relay_renderer(self) -> bool {
        matches!(self, Self::Lark | Self::Discord)
    }

    pub(crate) fn markdown(self) -> bool {
        matches!(self, Self::Discord | Self::Slack | Self::WhatsApp)
    }

    pub(crate) fn version(self) -> Option<u32> {
        match self {
            Self::Discord | Self::WhatsApp => Some(2),
            Self::Slack => Some(SLACK_RENDERER_VERSION),
            _ => None,
        }
    }

    pub(crate) fn recorded_version(self, stored: Option<u32>) -> AppResult<Option<u32>> {
        match stored {
            None | Some(1) => Ok(None),
            Some(_) if stored == self.version() => Ok(stored),
            _ => Err(AppError::Conflict("Multipart delivery plan changed".into())),
        }
    }
}
