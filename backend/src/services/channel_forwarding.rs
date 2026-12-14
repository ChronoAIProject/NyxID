//! The receiver verifies the provider's original signature. No service credentials
//! or reconstructed payload may cross this boundary.
use crate::{
    crypto::aes::EncryptionKeys,
    errors::{AppError, AppResult},
    models::channel_bot::{COLLECTION_NAME, ChannelBot},
};
use bson::{Document, doc};
use mongodb::Database;
use reqwest::header::HeaderMap;
use std::time::Duration;

const FIELD: &str = "forward_url_encrypted";

#[derive(Debug, thiserror::Error)]
#[error("Channel event forwarding failed")]
pub(crate) struct Failed;

pub(crate) fn display(bot: &ChannelBot) -> Option<String> {
    bot.forward_origin
        .as_deref()
        .and_then(|s| url::Url::parse(s).ok())
        .map(|url| format!("{}/…", url.origin().ascii_serialization()))
}

pub(crate) fn audit_metadata(bot_id: &str, actor: &str, origin: Option<&str>) -> serde_json::Value {
    let host = origin
        .and_then(|s| url::Url::parse(s).ok())
        .and_then(|u| u.host_str().map(str::to_owned));
    serde_json::json!({"actor":actor,"bot_id":bot_id,"host":host})
}

fn parse(raw: &str) -> AppResult<url::Url> {
    let invalid = || {
        AppError::ValidationError(
            "Use a public HTTPS forward URL without credentials or fragments".into(),
        )
    };
    if raw.len() > 4096 {
        return Err(invalid());
    }
    let url = url::Url::parse(raw).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.host().is_none()
    {
        return Err(invalid());
    }
    Ok(url)
}

pub(crate) async fn configure(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &str,
    bot: &ChannelBot,
    raw: &str,
) -> AppResult<ChannelBot> {
    super::channel_listening::require_ready(db).await?;
    let mut set = doc! {"updated_at":bson::DateTime::now()};
    let mut unset = doc! {"diagnostics.forward_last_success_at":"","diagnostics.forward_last_failure":"","diagnostics.forward_consecutive_failures":""};
    let version = format!("secret_context_versions.{FIELD}");
    if raw.is_empty() {
        unset.insert(FIELD, "");
        unset.insert("forward_origin", "");
        unset.insert(version, "");
    } else {
        let url = parse(raw)?;
        let normalized = zeroize::Zeroizing::new(
            super::webhook_delivery_service::validate_webhook_url(raw, "forward_url").await?,
        );
        let bytes =
            super::channel_bot_record::encrypt(keys, &bot.id, &bot.user_id, FIELD, &normalized)
                .await?;
        set.insert(
            FIELD,
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes,
            },
        );
        set.insert("forward_origin", url.origin().ascii_serialization());
        if keys.contextual_record_writes() {
            set.insert(version, 3);
        } else {
            unset.insert(version, "");
        }
    }
    let update = doc! {"$set":set,"$unset":unset};
    super::transaction_service::run_db_only(db,&(db,actor,bot,&update),|tx,&(db,actor,bot,update)|Box::pin(async move{
        super::channel_bot_service::fence_owner_management(db,tx,actor,&bot.user_id).await?;
        if db.collection::<Document>(crate::models::nyxbot_channel::COLLECTION_NAME)
            .find_one(doc!{"channel_bot_id":&bot.id,"gateway_source":{"$ne":null},"status":{"$in":["pending","active"]}})
            .session(&mut *tx).await?.is_some(){
            return Err(AppError::ValidationError("Forwarding is available only on relay bots. Native bots receive events at the gateway.".into()))
        }
        db.collection::<ChannelBot>(COLLECTION_NAME).find_one_and_update(doc!{"_id":&bot.id,"user_id":&bot.user_id,"platform":&bot.platform},update.clone())
            .return_document(mongodb::options::ReturnDocument::After).session(tx).await?
            .ok_or_else(||AppError::ChannelBotNotFound(bot.id.clone()))
    })).await
}

async fn post(
    keys: &EncryptionKeys,
    bot: &ChannelBot,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), &'static str> {
    let bytes = super::channel_bot_record::plaintext(keys, bot, FIELD)
        .await
        .map_err(|_| "configuration")?
        .ok_or("configuration")?;
    let raw = std::str::from_utf8(&bytes).map_err(|_| "configuration")?;
    #[cfg(test)]
    let fixture = super::resource_adapter::test_media_origin(raw).is_some();
    #[cfg(not(test))]
    let fixture = false;
    if !fixture {
        parse(raw).map_err(|_| "destination_refused")?;
    }
    let (url, client) =
        super::proxy_destination::http::signed_webhook(raw).map_err(|_| "destination_refused")?;
    let mut request = client.post(url);
    for key in [
        "content-type",
        "x-lark-request-timestamp",
        "x-lark-request-nonce",
        "x-lark-signature",
    ] {
        if let Some(value) = headers.get(key) {
            request = request.header(key, value.clone());
        }
    }
    let response = request
        .body(body.to_vec())
        .send()
        .await
        .map_err(|_| "transport")?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err("http_error")
    }
}

pub(crate) async fn deliver(
    db: &Database,
    keys: &EncryptionKeys,
    bot: &ChannelBot,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), Failed> {
    let outcome = tokio::time::timeout(Duration::from_millis(2500), post(keys, bot, headers, body))
        .await
        .unwrap_or(Err("timeout"));
    let change = match outcome {
        Ok(()) => {
            doc! {"$set":{"diagnostics.forward_last_success_at":bson::DateTime::now(),"diagnostics.forward_consecutive_failures":0_i64}}
        }
        Err(code) => {
            doc! {"$set":{"diagnostics.forward_last_failure":code},"$inc":{"diagnostics.forward_consecutive_failures":1_i64}}
        }
    };
    if let Some(bytes) = &bot.forward_url_encrypted {
        let filter = doc! {"_id":&bot.id,"user_id":&bot.user_id,FIELD:bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:bytes.clone()}};
        let collection = db.collection::<Document>(COLLECTION_NAME);
        let _ = tokio::time::timeout(Duration::from_millis(100), async {
            collection.update_one(filter, change).await
        })
        .await;
    }
    outcome.map_err(|_| Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lark_forward_rejects_unsafe_urls_and_redacts_secrets() {
        for url in [
            "http://example.org",
            "https://name:secret@example.org",
            "https://example.org/#key",
            "bad",
        ] {
            assert!(parse(url).is_err());
        }
        for url in [
            "https://127.0.0.1/hook",
            "https://[::1]/",
            "https://169.254.169.254/",
        ] {
            assert!(
                crate::services::webhook_delivery_service::validate_webhook_url(url, "forward_url")
                    .await
                    .is_err()
            );
        }
        let url = parse("https://hooks.example.org:8443/secret?token=private").unwrap();
        assert_eq!(
            audit_metadata("bot", "actor", Some(url.as_str())),
            serde_json::json!({"bot_id":"bot","actor":"actor","host":"hooks.example.org"})
        );
        assert_eq!(
            url.origin().ascii_serialization(),
            "https://hooks.example.org:8443"
        );
    }
}
