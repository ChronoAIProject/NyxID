//! CLI field rules. Only updates with implicit Lark credentials need a platform lookup.
use super::{env_secret, resolve_optional_secret, resolve_secret, validate_platform_fields};
use anyhow::{Result, bail};
use serde_json::Value;

pub(super) struct Credentials {
    pub label: Option<String>,
    pub bot_token: Option<String>,
    pub token_env: Option<String>,
    pub app_id: Option<String>,
    pub app_secret: Option<String>,
    pub app_secret_env: Option<String>,
    pub verification_token: Option<String>,
    pub encrypt_key: Option<String>,
}

impl Credentials {
    pub(super) fn registration(
        self,
        platform: &str,
        public_key: Option<String>,
        phone_number_id: Option<String>,
        waba_id: Option<String>,
    ) -> Result<Value> {
        let Self {
            label,
            bot_token,
            token_env,
            app_id,
            app_secret,
            app_secret_env,
            verification_token,
            encrypt_key,
        } = self;
        if platform == "telegram-new" {
            bail!(
                "Telegram requires browser approval for new bot creation. Use --managed to get its creation link."
            );
        }
        let label = label.ok_or_else(|| anyhow::anyhow!("--label is required"))?;
        let token = if matches!(platform, "lark" | "feishu") {
            resolve_optional_secret(bot_token.as_deref(), token_env.as_deref())?
        } else {
            Some(resolve_secret(
                bot_token.as_deref(),
                token_env.as_deref(),
                "bot token",
            )?)
        };
        let resolved_app_secret =
            resolve_optional_secret(app_secret.as_deref(), app_secret_env.as_deref())?;
        validate_platform_fields(
            platform,
            phone_number_id.as_deref(),
            waba_id.as_deref(),
            resolved_app_secret.as_deref(),
        )?;
        let resolved_verification_token = verification_token.or_else(|| {
            matches!(platform, "lark" | "feishu")
                .then(|| env_secret("NYXID_LARK_VERIFICATION_TOKEN"))
                .flatten()
        });
        let resolved_encrypt_key = encrypt_key.or_else(|| {
            matches!(platform, "lark" | "feishu")
                .then(|| env_secret("NYXID_LARK_ENCRYPT_KEY"))
                .flatten()
        });

        if matches!(platform, "lark" | "feishu")
            && resolved_verification_token
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .is_none()
        {
            bail!(
                "--verification-token is required for Lark/Feishu (or set NYXID_LARK_VERIFICATION_TOKEN)"
            );
        }
        let mut body = serde_json::json!({
            "platform": platform,
            "label": label,
        });

        if let Some(token) = token {
            body["bot_token"] = Value::String(token);
        }
        if let Some(id) = app_id {
            body["app_id"] = Value::String(id);
        }
        if let Some(secret) = resolved_app_secret {
            body["app_secret"] = Value::String(secret);
        }
        if let Some(token) = resolved_verification_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body["verification_token"] = Value::String(token.to_string());
        }
        if let Some(key) = resolved_encrypt_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body["encrypt_key"] = Value::String(key.to_string());
        }
        if let Some(key) = public_key {
            body["public_key"] = Value::String(key);
        }
        if let Some(id) = phone_number_id {
            body["phone_number_id"] = Value::String(id);
        }
        if let Some(id) = waba_id {
            body["waba_id"] = Value::String(id);
        }
        Ok(body)
    }

    pub(super) fn update(self, x_events: Vec<String>) -> Result<Update> {
        let Self {
            label,
            bot_token,
            token_env,
            app_id,
            app_secret,
            app_secret_env,
            verification_token,
            encrypt_key,
        } = self;
        let app_secret = resolve_optional_secret(app_secret.as_deref(), app_secret_env.as_deref())?;
        let bot_token = resolve_optional_secret(bot_token.as_deref(), token_env.as_deref())?;
        let explicit_verification_token = verification_token.is_some();
        let explicit_encrypt_key = encrypt_key.is_some();
        let resolved_verification_token =
            verification_token.or_else(|| env_secret("NYXID_LARK_VERIFICATION_TOKEN"));
        let resolved_encrypt_key = match encrypt_key {
            Some(value) => Some(value),
            None => env_secret("NYXID_LARK_ENCRYPT_KEY"),
        };

        if resolved_verification_token
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
        {
            bail!("--verification-token cannot be blank");
        }

        let mut body = serde_json::json!({});
        let mut changed = false;
        if !x_events.is_empty() {
            body["x_events"] = serde_json::json!(x_events);
            changed = true;
        }
        if let Some(value) = bot_token {
            if value.trim().is_empty() {
                bail!("Bot access token cannot be blank");
            }
            body["bot_token"] = Value::String(value.trim().to_string());
            changed = true;
        }

        if let Some(value) = label
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body["label"] = Value::String(value.to_string());
            changed = true;
        }
        if let Some(value) = resolved_verification_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body["verification_token"] = Value::String(value.to_string());
            changed = true;
        }
        // encrypt_key uses three-state semantics: omitted = no change;
        // explicit empty string = clear; non-empty = set.
        // Other fields (label, verification_token, app_id, app_secret)
        // only accept non-empty values.
        if let Some(value) = resolved_encrypt_key {
            body["encrypt_key"] = Value::String(value);
            changed = true;
        }
        if let Some(value) = app_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body["app_id"] = Value::String(value.to_string());
            changed = true;
        }
        if let Some(value) = app_secret
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            body["app_secret"] = Value::String(value.to_string());
            changed = true;
        }

        if !changed {
            bail!("No update fields provided");
        }
        Ok(Update {
            body,
            explicit_verification_token,
            explicit_encrypt_key,
        })
    }
}

pub(super) struct Update {
    body: Value,
    explicit_verification_token: bool,
    explicit_encrypt_key: bool,
}

impl Update {
    pub(super) fn needs_platform(&self) -> bool {
        (!self.explicit_verification_token && self.body.get("verification_token").is_some())
            || (!self.explicit_encrypt_key && self.body.get("encrypt_key").is_some())
    }

    pub(super) fn finish(self, platform: Option<&str>) -> Result<Value> {
        let Self {
            mut body,
            explicit_verification_token,
            explicit_encrypt_key,
        } = self;
        if !matches!(platform, Some("lark" | "feishu")) {
            let fields = body.as_object_mut().expect("update body is an object");
            if !explicit_verification_token {
                fields.remove("verification_token");
            }
            if !explicit_encrypt_key {
                fields.remove("encrypt_key");
            }
            if fields.is_empty() {
                bail!("No update fields provided");
            }
        }
        Ok(body)
    }
}
