use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use comfy_table::{Table, presets::UTF8_FULL_CONDENSED};
use serde::Deserialize;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::api::ApiClient;
use crate::cli::{ChannelBotCommands, ChannelRouteCommands, OutputFormat};
use crate::commands::lark_permission::print_permission_block;
use crate::org_resolver::resolve_org_id;

#[derive(Deserialize)]
struct CreatedConnectLink {
    id: String,
    connect_url: String,
    expires_at: String,
    webhook_signing_key_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_signing_secret")]
    webhook_signing_secret: Option<Zeroizing<String>>,
}

fn deserialize_signing_secret<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Zeroizing<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(|value| value.map(Zeroizing::new))
}

fn open_webhook_secret_file(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .context("Cannot create webhook signing secret file; choose a new writable path")
}

fn connect_link_output(result: &CreatedConnectLink, secret_file: Option<&Path>) -> Value {
    serde_json::json!({
        "id": result.id,
        "connect_url": result.connect_url,
        "expires_at": result.expires_at,
        "webhook_signing_key_id": result.webhook_signing_key_id,
        "webhook_signing_secret_file": secret_file,
    })
}

async fn delete_bot_result(api: &mut ApiClient, id: &str) -> Result<Value> {
    if let Some(result) = api
        .delete_optional::<Value>(&format!("/channel-bots/{id}"))
        .await?
    {
        let cleanup = result["webhook_cleanup"]
            .as_str()
            .filter(|value| matches!(*value, "removed" | "failed"))
            .ok_or_else(|| anyhow::anyhow!("Invalid channel bot deletion cleanup response"))?;
        let mut output = serde_json::json!({"ok": true, "webhook_cleanup": cleanup});
        if result["local_delivery_stopped"] == true {
            output["local_delivery_stopped"] = Value::Bool(true);
        }
        Ok(output)
    } else {
        Ok(serde_json::json!({"ok": true}))
    }
}

pub async fn run(command: ChannelBotCommands) -> Result<()> {
    match command {
        ChannelBotCommands::Delivery {
            id,
            suspend,
            resume,
            auth,
        } => {
            if suspend == resume {
                bail!("Choose exactly one of --suspend or --resume");
            }
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result: Value = api
                .post(
                    &format!("/channel-bots/{}/delivery", urlencoding::encode(&id)),
                    &serde_json::json!({"enabled":resume}),
                )
                .await?;
            match auth.output {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&result)?),
                OutputFormat::Table => println!(
                    "Inbox {id}: {}",
                    if resume {
                        "verified and resumed"
                    } else {
                        "delivery suspended"
                    }
                ),
            }
            Ok(())
        }
        ChannelBotCommands::PlatformDelivery {
            platform,
            suspend,
            resume,
            auth,
        } => {
            if suspend == resume {
                bail!("Choose exactly one of --suspend or --resume");
            }
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result: Value = api
                .put(
                    &format!(
                        "/admin/channel-platforms/{}/delivery",
                        urlencoding::encode(&platform)
                    ),
                    &serde_json::json!({"enabled":resume}),
                )
                .await?;
            match auth.output {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&result)?),
                OutputFormat::Table => println!(
                    "Platform {platform}: {}",
                    if resume {
                        "gate restored; verify affected inboxes before resuming them"
                    } else {
                        "dispatch and replies suspended"
                    }
                ),
            }
            Ok(())
        }
        ChannelBotCommands::ConnectLink {
            platform,
            label,
            org,
            callback_url,
            webhook_url,
            webhook_signing_secret_file,
            expires_in,
            requested_by,
            auth,
        } => {
            if webhook_url.is_some() != webhook_signing_secret_file.is_some() {
                bail!("Use --webhook-url and --webhook-signing-secret-file together");
            }
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let owner = match org {
                Some(org) => Some(resolve_org_id(&mut api, &org).await?),
                None => None,
            };
            let mut secret_file = webhook_signing_secret_file
                .as_deref()
                .map(open_webhook_secret_file)
                .transpose()?;
            let response: Result<CreatedConnectLink> = api
                .post(
                    "/channel-connect-links",
                    &serde_json::json!({
                        "platform": platform, "label": label, "target_org_id": owner,
                        "callback_url": callback_url, "webhook_url": webhook_url,
                        "expires_in": expires_in, "requested_by": requested_by,
                    }),
                )
                .await;
            let result = match response {
                Ok(result) => result,
                Err(error) => {
                    drop(secret_file);
                    if let Some(path) = &webhook_signing_secret_file {
                        let _ = std::fs::remove_file(path);
                    }
                    return Err(error);
                }
            };
            if let Some(file) = &mut secret_file {
                let secret = result
                    .webhook_signing_secret
                    .as_deref()
                    .filter(|value| !value.is_empty())
                    .context("The server did not return a webhook signing secret")?;
                file.write_all(secret.as_bytes())
                    .and_then(|()| file.sync_all())
                    .with_context(|| {
                        format!(
                            "Could not save the signing secret; cancel connection request {} and create a new one",
                            result.id
                        )
                    })?;
            }
            let output = connect_link_output(&result, webhook_signing_secret_file.as_deref());
            if matches!(auth.output, OutputFormat::Json) {
                println!("{}", serde_json::to_string_pretty(&output)?);
            } else {
                println!("Connection request: {}", result.id);
                println!("Open: {}", result.connect_url);
                println!("Expires: {}", result.expires_at);
                if let Some(path) = webhook_signing_secret_file {
                    println!(
                        "Webhook signing key ID: {}",
                        result.webhook_signing_key_id.as_deref().unwrap_or("-")
                    );
                    println!("Webhook signing secret saved to: {}", path.display());
                }
            }
            Ok(())
        }
        ChannelBotCommands::CancelConnectLink { id, auth } => {
            uuid::Uuid::parse_str(&id).map_err(|_| anyhow::anyhow!("Link ID must be a UUID"))?;
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result: Value = api
                .post(
                    &format!("/channel-connect-links/{id}/cancel"),
                    &serde_json::json!({}),
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        ChannelBotCommands::ConnectLinkStatus { id, auth } => {
            uuid::Uuid::parse_str(&id).map_err(|_| anyhow::anyhow!("Link ID must be a UUID"))?;
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result: Value = api.get(&format!("/channel-connect-links/{id}")).await?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        ChannelBotCommands::Platforms { auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result: Value = api.get("/channel-platforms").await?;
            match auth.output {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&result)?),
                OutputFormat::Table => {
                    let mut table = Table::new();
                    table.load_preset(UTF8_FULL_CONDENSED);
                    table.set_header([
                        "Platform",
                        "Enabled",
                        "Ingestion",
                        "Required fields",
                        "Media in",
                        "Media out",
                        "Edit",
                    ]);
                    for p in result["platforms"].as_array().into_iter().flatten() {
                        let joined = |values: &Value| {
                            values
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        let required = p["registration"]["fields"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|f| f["required"] == true)
                            .filter_map(|f| f["name"].as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        table.add_row([
                            p["platform"].as_str().unwrap_or("-").to_string(),
                            p["enabled"].to_string(),
                            p["ingestion"]["mode"].as_str().unwrap_or("-").to_string(),
                            required,
                            joined(&p["capabilities"]["media"]["inbound"]),
                            joined(&p["capabilities"]["media"]["outbound"]),
                            p["capabilities"]["edit"].to_string(),
                        ]);
                    }
                    println!("{table}");
                }
            }
            Ok(())
        }

        ChannelBotCommands::Send {
            conversation,
            text,
            idempotency_key,
            auth,
        } => {
            uuid::Uuid::parse_str(&conversation)
                .map_err(|_| anyhow::anyhow!("--conversation must be a UUID"))?;
            if text.trim().is_empty() {
                bail!("--text must not be empty");
            }
            if idempotency_key
                .as_ref()
                .is_some_and(|key| key.is_empty() || key.chars().count() > 128)
            {
                bail!("--idempotency-key must contain 1 to 128 characters");
            }
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result: Value = api.post("/channel-relay/send", &serde_json::json!({
                "conversation_id": conversation, "message": { "text": text }, "idempotency_key": idempotency_key,
            })).await?;
            match auth.output {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&result)?),
                OutputFormat::Table => println!(
                    "Platform accepted message {} (receipt: {}).",
                    result["message_id"].as_str().unwrap_or("-"),
                    result["platform_message_id"]
                        .as_str()
                        .unwrap_or("unavailable")
                ),
            }
            Ok(())
        }

        ChannelBotCommands::Register {
            platform,
            managed,
            bot_token,
            token_env,
            label,
            app_id,
            app_secret,
            app_secret_env,
            verification_token,
            encrypt_key,
            public_key,
            phone_number_id,
            waba_id,
            org,
            auth,
        } => {
            if managed {
                if [
                    bot_token.as_ref(),
                    token_env.as_ref(),
                    app_id.as_ref(),
                    app_secret.as_ref(),
                    app_secret_env.as_ref(),
                    verification_token.as_ref(),
                    encrypt_key.as_ref(),
                    public_key.as_ref(),
                    phone_number_id.as_ref(),
                    waba_id.as_ref(),
                ]
                .iter()
                .any(|value| value.is_some())
                {
                    bail!("--managed cannot be combined with credential flags");
                }
                let mut api = ApiClient::from_auth_checked(&auth).await?;
                let bootstrap_path = if platform == "telegram-new" {
                    "/channel-bots/telegram-new".to_string()
                } else {
                    format!(
                        "/channel-bots/managed-onboarding/{}",
                        urlencoding::encode(&platform)
                    )
                };
                let bootstrap: Value = api.get(&bootstrap_path).await?;
                if bootstrap["available"] != true {
                    bail!(
                        "Managed onboarding is not supported or not configured for this platform"
                    );
                }
                let frontend = crate::auth::fetch_frontend_url(
                    &auth.resolved_base_url()?,
                    auth.profile.as_deref(),
                )
                .await?;
                let mut url = reqwest::Url::parse(&format!("{frontend}/channel-bots"))?;
                url.query_pairs_mut().append_pair("connect", &platform);
                if let Some(label) = label {
                    url.query_pairs_mut().append_pair("label", &label);
                }
                if let Some(org) = org {
                    let mut api = ApiClient::from_auth_checked(&auth).await?;
                    let id = resolve_org_id(&mut api, &org).await?;
                    url.query_pairs_mut().append_pair("target_org_id", &id);
                }
                match auth.output {
                    OutputFormat::Json => println!(
                        "{}",
                        serde_json::json!({ "connect_url": url.as_str(), "browser_required": true })
                    ),
                    OutputFormat::Table => {
                        println!("{url}");
                        if platform == "telegram-new" {
                            eprintln!(
                                "Open this URL, sign in to NyxID, and choose Telegram. Create and approve your bot in Telegram, then return to connect it."
                            );
                        } else {
                            eprintln!(
                                "Open this URL, sign in to NyxID, and complete the account connection in your browser."
                            );
                        }
                    }
                }
                return Ok(());
            }
            if platform == "telegram-new" {
                bail!(
                    "Telegram requires browser approval for new bot creation. Use --managed to get its creation link."
                );
            }
            let label = label.ok_or_else(|| anyhow::anyhow!("--label is required"))?;
            let token = if matches!(platform.as_str(), "lark" | "feishu") {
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
                &platform,
                phone_number_id.as_deref(),
                waba_id.as_deref(),
                resolved_app_secret.as_deref(),
            )?;
            let resolved_verification_token = verification_token.or_else(|| {
                matches!(platform.as_str(), "lark" | "feishu")
                    .then(|| env_secret("NYXID_LARK_VERIFICATION_TOKEN"))
                    .flatten()
            });
            let resolved_encrypt_key = encrypt_key.or_else(|| {
                matches!(platform.as_str(), "lark" | "feishu")
                    .then(|| env_secret("NYXID_LARK_ENCRYPT_KEY"))
                    .flatten()
            });

            if matches!(platform.as_str(), "lark" | "feishu")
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

            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let org = match org {
                Some(raw) => Some(resolve_org_id(&mut api, &raw).await?),
                None => None,
            };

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
            if let Some(ref org_id) = org {
                body["target_org_id"] = Value::String(org_id.clone());
            }

            let result: Value = api.post("/channel-bots", &body).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    write_register_summary(&mut std::io::stderr(), &platform, &result)?;
                    print_webhook_setup(&result);
                    print_permission_block(&result);
                }
            }
            Ok(())
        }

        ChannelBotCommands::Update {
            x_events,
            bot_token,
            token_env,
            app_secret_env,
            id,
            label,
            verification_token,
            encrypt_key,
            app_id,
            app_secret,
            auth,
        } => {
            let app_secret =
                resolve_optional_secret(app_secret.as_deref(), app_secret_env.as_deref())?;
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

            let mut api = ApiClient::from_auth_checked(&auth).await?;
            if (!explicit_verification_token && body.get("verification_token").is_some())
                || (!explicit_encrypt_key && body.get("encrypt_key").is_some())
            {
                let bot: Value = api.get(&format!("/channel-bots/{id}")).await?;
                if !matches!(bot["platform"].as_str(), Some("lark" | "feishu")) {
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
            }
            let result: Value = api.patch(&format!("/channel-bots/{id}"), &body).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    eprintln!("Bot updated.");
                    eprintln!("ID:       {}", result["id"].as_str().unwrap_or(&id));
                    eprintln!("Platform: {}", result["platform"].as_str().unwrap_or("-"));
                    eprintln!("Label:    {}", result["label"].as_str().unwrap_or("-"));
                    eprintln!("Status:   {}", result["status"].as_str().unwrap_or("-"));
                    print_permission_block(&result);
                }
            }
            Ok(())
        }

        ChannelBotCommands::List { org, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let org = match org {
                Some(raw) => Some(resolve_org_id(&mut api, &raw).await?),
                None => None,
            };
            let path = match org.as_deref() {
                Some(id) => format!("/channel-bots?org_id={}", urlencoding::encode(id)),
                None => "/channel-bots".to_string(),
            };
            let bots: Value = api.get(&path).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&bots)?);
                }
                OutputFormat::Table => {
                    let items = bots
                        .get("bots")
                        .and_then(|v| v.as_array())
                        .or_else(|| bots.as_array());

                    if let Some(items) = items {
                        if items.is_empty() {
                            eprintln!("No bots registered.");
                            return Ok(());
                        }

                        let mut table = Table::new();
                        table.load_preset(UTF8_FULL_CONDENSED);
                        table.set_header([
                            "ID", "Platform", "Username", "Label", "Status", "Webhook",
                        ]);

                        for bot in items {
                            let id = bot["id"].as_str().unwrap_or("-");
                            let short_id = crate::commands::short_id(id);
                            let platform = bot["platform"].as_str().unwrap_or("-");
                            let username = bot["platform_bot_username"].as_str().unwrap_or("-");
                            let label = bot["label"].as_str().unwrap_or("-");
                            let status = bot["status"].as_str().unwrap_or("-");
                            let webhook = if bot["webhook_registered"].as_bool().unwrap_or(false) {
                                "yes"
                            } else {
                                "no"
                            };
                            table.add_row([short_id, platform, username, label, status, webhook]);
                        }
                        eprintln!("{table}");
                    }
                }
            }
            Ok(())
        }

        ChannelBotCommands::Show { id, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let bot: Value = api.get(&format!("/channel-bots/{id}")).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&bot)?);
                }
                OutputFormat::Table => {
                    let bot_id = bot["id"].as_str().unwrap_or(&id);
                    let platform = bot["platform"].as_str().unwrap_or("-");
                    let label = bot["label"].as_str().unwrap_or("-");
                    let bot_user_id = bot["platform_bot_id"].as_str().unwrap_or("-");
                    let username = bot["platform_bot_username"].as_str().unwrap_or("-");
                    let status = bot["status"].as_str().unwrap_or("-");
                    let webhook = if bot["webhook_registered"].as_bool().unwrap_or(false) {
                        "yes"
                    } else {
                        "no"
                    };
                    let active = if bot["is_active"].as_bool().unwrap_or(false) {
                        "yes"
                    } else {
                        "no"
                    };
                    let conversations = bot["conversations_count"]
                        .as_u64()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "-".to_string());
                    let created = bot["created_at"].as_str().unwrap_or("-");
                    let updated = bot["updated_at"].as_str().unwrap_or("-");

                    eprintln!("ID:             {bot_id}");
                    eprintln!("Platform:       {platform}");
                    eprintln!(
                        "Credentials:    {}",
                        bot["credential_source"].as_str().unwrap_or("-")
                    );
                    eprintln!("Label:          {label}");
                    eprintln!("Bot ID:         {bot_user_id}");
                    eprintln!("Username:       {username}");
                    eprintln!("Status:         {status}");
                    if let Some(events) = bot["x_events"].as_array() {
                        let names = events.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                        eprintln!("Events:         {}", names.join(", "));
                    }
                    if bot["webhook_ingestion"] == false {
                        eprintln!("Ingestion:      polling");
                        for (field, label) in [
                            ("connection_id", "Connection"),
                            ("last_polled_at", "Last polled"),
                            ("last_poll_notice", "Last poll notice"),
                            ("next_poll_at", "Next poll"),
                            ("poll_cursor", "Cursor"),
                            ("poll_backoff_until", "Backoff until"),
                        ] {
                            eprintln!("{label}: {}", bot[field].as_str().unwrap_or("-"));
                        }
                        eprintln!(
                            "Poll errors: {}",
                            bot["poll_error_count"].as_u64().unwrap_or(0)
                        );
                    } else {
                        eprintln!("Webhook:        {webhook}");
                    }
                    if let Some(error) = bot["error"].as_str() {
                        eprintln!("Error: {error}");
                    }
                    eprintln!("Active:         {active}");
                    eprintln!("Conversations:  {conversations}");
                    eprintln!("Created:        {created}");
                    eprintln!("Updated:        {updated}");
                    print_permission_block(&bot);
                    // The detail response carries no diagnostics; Health owns them.
                    match api
                        .get::<Value>(&format!("/channel-bots/{bot_id}/health"))
                        .await
                    {
                        Ok(health) => {
                            eprintln!("Health:");
                            write_health_lines(&mut std::io::stderr(), &health)?;
                        }
                        Err(error) => eprintln!("Health:         unavailable ({error})"),
                    }
                }
            }
            Ok(())
        }

        ChannelBotCommands::Health { id, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let health: Value = api.get(&format!("/channel-bots/{id}/health")).await?;
            match auth.output {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&health)?),
                OutputFormat::Table => write_health_lines(&mut std::io::stderr(), &health)?,
            }
            Ok(())
        }

        ChannelBotCommands::Repair { id, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let setup: Value = api
                .post(
                    &format!("/channel-bots/{id}/managed-setup/repair"),
                    &serde_json::json!({}),
                )
                .await?;
            match auth.output {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&setup)?),
                OutputFormat::Table => {
                    for field in ["subscription", "webhook_override", "registration"] {
                        eprintln!("{field}: {}", setup[field].as_str().unwrap_or("-"));
                    }
                }
            }
            Ok(())
        }

        ChannelBotCommands::Delete { id, yes, auth } => {
            if !yes {
                eprint!(
                    "Delete bot {id} and all its routes? For a manually configured Messenger or Instagram inbox, this also erases its guest conversations, message records and delivery history after unsubscribe. [y/N] "
                );
                std::io::stderr().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !answer.trim().eq_ignore_ascii_case("y") {
                    eprintln!("Cancelled.");
                    return Ok(());
                }
            }

            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result = delete_bot_result(&mut api, &id).await?;
            if result["webhook_cleanup"] == "failed" {
                if result["local_delivery_stopped"] == true {
                    eprintln!(
                        "Inbox delivery stopped. NyxID will retry removing the subscription."
                    );
                } else {
                    eprintln!(
                        "Bot deleted locally. Remove its remaining subscription in the Aurinko dashboard."
                    );
                }
            }
            match auth.output {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&result)?),
                OutputFormat::Table if result["local_delivery_stopped"] == true => {
                    if result["webhook_cleanup"] == "removed" {
                        eprintln!(
                            "Inbox delivery stopped. Subscription cleanup for this inbox is complete."
                        );
                    }
                }
                OutputFormat::Table => eprintln!("Bot deleted."),
            }
            Ok(())
        }

        ChannelBotCommands::Verify { id, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result: Value = api
                .post(
                    &format!("/channel-bots/{id}/verify"),
                    &serde_json::json!({}),
                )
                .await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    let status = result["status"].as_str().unwrap_or("-");
                    let webhook = if result["webhook_registered"].as_bool().unwrap_or(false) {
                        "yes"
                    } else {
                        "no"
                    };
                    eprintln!("Verification complete.");
                    eprintln!("Status:  {status}");
                    eprintln!("Webhook: {webhook}");
                }
            }
            Ok(())
        }

        ChannelBotCommands::Route { command } => run_route(command).await,
    }
}

async fn run_route(command: ChannelRouteCommands) -> Result<()> {
    match command {
        ChannelRouteCommands::Create {
            bot_id,
            agent_key_id,
            conversation_id,
            conversation_type,
            sender_id,
            default_agent,
            allow_agent_initiated,
            org,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let org = match org {
                Some(raw) => Some(resolve_org_id(&mut api, &raw).await?),
                None => None,
            };

            let mut body = serde_json::json!({
                "channel_bot_id": bot_id,
                "agent_api_key_id": agent_key_id,
            });

            if let Some(conv_id) = &conversation_id {
                body["platform_conversation_id"] = Value::String(conv_id.clone());
            }
            if let Some(conv_type) = &conversation_type {
                body["platform_conversation_type"] = Value::String(conv_type.clone());
            }
            if let Some(sid) = &sender_id {
                body["platform_sender_id"] = Value::String(sid.clone());
            }
            if allow_agent_initiated {
                body["allow_agent_initiated"] = Value::Bool(true);
            }
            if default_agent {
                body["default_agent"] = Value::Bool(true);
            }
            if let Some(ref org_id) = org {
                body["target_org_id"] = Value::String(org_id.clone());
            }

            let result: Value = api.post("/channel-conversations", &body).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    let id = result["id"].as_str().unwrap_or("-");
                    let platform = result["platform"].as_str().unwrap_or("-");
                    let conv_id = result["platform_conversation_id"].as_str().unwrap_or("*");
                    let is_default = result["default_agent"].as_bool().unwrap_or(false);

                    eprintln!("Route created.");
                    eprintln!();
                    eprintln!("ID:              {id}");
                    eprintln!("Platform:        {platform}");
                    eprintln!("Conversation:    {conv_id}");
                    eprintln!("Agent Key:       {agent_key_id}");
                    eprintln!("Default Agent:   {}", if is_default { "yes" } else { "no" });
                }
            }
            Ok(())
        }

        ChannelRouteCommands::List { bot_id, org, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let org = match org {
                Some(raw) => Some(resolve_org_id(&mut api, &raw).await?),
                None => None,
            };
            let mut params: Vec<String> = Vec::new();
            if let Some(id) = &bot_id {
                params.push(format!("bot_id={}", urlencoding::encode(id)));
            }
            if let Some(org_id) = &org {
                params.push(format!("org_id={}", urlencoding::encode(org_id)));
            }
            let path = if params.is_empty() {
                "/channel-conversations".to_string()
            } else {
                format!("/channel-conversations?{}", params.join("&"))
            };
            let routes: Value = api.get(&path).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&routes)?);
                }
                OutputFormat::Table => {
                    let items = routes
                        .get("conversations")
                        .and_then(|v| v.as_array())
                        .or_else(|| routes.as_array());

                    if let Some(items) = items {
                        if items.is_empty() {
                            eprintln!("No conversation routes.");
                            return Ok(());
                        }

                        let mut table = Table::new();
                        table.load_preset(UTF8_FULL_CONDENSED);
                        table.set_header([
                            "ID",
                            "Bot ID",
                            "Platform",
                            "Conversation",
                            "Agent Key",
                            "Default",
                            "Active",
                        ]);

                        for route in items {
                            let id = route["id"].as_str().unwrap_or("-");
                            let short_id = crate::commands::short_id(id);
                            let bot = route["channel_bot_id"].as_str().unwrap_or("-");
                            let short_bot = crate::commands::short_id(bot);
                            let platform = route["platform"].as_str().unwrap_or("-");
                            let conv_id = route["platform_conversation_id"].as_str().unwrap_or("*");
                            let agent_key = route["agent_api_key_id"].as_str().unwrap_or("-");
                            let short_key = crate::commands::short_id(agent_key);
                            let is_default = if route["default_agent"].as_bool().unwrap_or(false) {
                                "yes"
                            } else {
                                "no"
                            };
                            let active = if route["is_active"].as_bool().unwrap_or(false) {
                                "yes"
                            } else {
                                "no"
                            };
                            table.add_row([
                                short_id, short_bot, platform, conv_id, short_key, is_default,
                                active,
                            ]);
                        }
                        eprintln!("{table}");
                    }
                }
            }
            Ok(())
        }

        ChannelRouteCommands::Update {
            id,
            agent_key_id,
            default_agent,
            allow_agent_initiated,
            active,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;

            let mut body = serde_json::Map::new();

            if let Some(key_id) = agent_key_id {
                body.insert("agent_api_key_id".into(), Value::String(key_id));
            }
            if let Some(v) = default_agent {
                body.insert("default_agent".into(), Value::Bool(v));
            }
            if let Some(v) = allow_agent_initiated {
                body.insert("allow_agent_initiated".into(), Value::Bool(v));
            }
            if let Some(v) = active {
                body.insert("is_active".into(), Value::Bool(v));
            }

            if body.is_empty() {
                bail!(
                    "No update fields provided. Use --agent-key-id, --default-agent, --allow-agent-initiated, or --active."
                );
            }

            let result: Value = api
                .put(&format!("/channel-conversations/{id}"), &body)
                .await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    eprintln!("Route {id} updated.");
                }
            }
            Ok(())
        }

        ChannelRouteCommands::Delete { id, yes, auth } => {
            if !yes {
                eprint!("Delete conversation route {id}? [y/N] ");
                std::io::stderr().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !answer.trim().eq_ignore_ascii_case("y") {
                    eprintln!("Cancelled.");
                    return Ok(());
                }
            }

            let mut api = ApiClient::from_auth_checked(&auth).await?;
            api.delete_empty(&format!("/channel-conversations/{id}"))
                .await?;
            match auth.output {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({ "ok": true }))?
                ),
                OutputFormat::Table => eprintln!("Route deleted."),
            }
            Ok(())
        }
    }
}

fn validate_platform_fields(
    platform: &str,
    phone_number_id: Option<&str>,
    waba_id: Option<&str>,
    app_secret: Option<&str>,
) -> Result<()> {
    if platform == "aurinko" && app_secret.is_none_or(|secret| secret.trim().is_empty()) {
        bail!(
            "--app-secret-env is required for Aurinko (application signing secret, distinct from the account access token)"
        );
    }
    if platform == "whatsapp" {
        let phone_number_id = phone_number_id.ok_or_else(|| {
            anyhow::anyhow!("--phone-number-id is required for WhatsApp Cloud API")
        })?;
        for (label, value) in [
            ("--phone-number-id", Some(phone_number_id)),
            ("--waba-id", waba_id),
        ] {
            if let Some(value) = value
                && (value.is_empty()
                    || value.len() > 32
                    || !value.bytes().all(|byte| byte.is_ascii_digit()))
            {
                bail!("{label} must be a numeric Meta identifier");
            }
        }
        if app_secret.is_none_or(|secret| secret.trim().is_empty()) {
            bail!("--app-secret-env is required for WhatsApp (Meta App Secret)");
        }
    } else if phone_number_id.is_some() || waba_id.is_some() {
        bail!("--phone-number-id and --waba-id are only supported for WhatsApp");
    }
    Ok(())
}

fn print_webhook_setup(result: &Value) {
    if let Some(url) = result["webhook_url"].as_str() {
        eprintln!("Callback URL: {url}");
    }
    // The one-time dashboard verification value is intentionally shown to the
    // operator once (same posture as API-key and client-secret creation output).
    if let Some(dashboard_value) = result["webhook_secret"].as_str() {
        let label = result["webhook_secret_label"]
            .as_str()
            .unwrap_or("Webhook secret");
        eprintln!("{label} (shown once): {dashboard_value}");
    }
    for instruction in result["setup_instructions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        eprintln!("  {instruction}");
    }
}

#[cfg(test)]
mod whatsapp_tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn channel_whatsapp_registration_requires_phone_and_secret() {
        assert!(
            validate_platform_fields("whatsapp", Some("123456"), Some("654321"), Some("secret"))
                .is_ok()
        );
        assert!(validate_platform_fields("whatsapp", None, None, Some("secret")).is_err());
        assert!(validate_platform_fields("whatsapp", Some("123456"), None, Some(" ")).is_err());
        assert!(
            validate_platform_fields("whatsapp", Some("+1 555"), None, Some("secret")).is_err()
        );
        assert!(
            validate_platform_fields("whatsapp", Some("123456"), Some("../bad"), Some("secret"))
                .is_err()
        );
        assert!(validate_platform_fields("telegram", Some("123456"), None, None).is_err());
    }

    #[test]
    fn channel_whatsapp_cli_accepts_registration_and_rotation_flags() {
        assert!(
            crate::cli::Cli::try_parse_from([
                "nyxid",
                "channel-bot",
                "register",
                "--platform",
                "whatsapp",
                "--label",
                "Support",
                "--token-env",
                "WHATSAPP_ACCESS_TOKEN",
                "--phone-number-id",
                "123456",
                "--app-secret-env",
                "META_APP_SECRET",
                "--waba-id",
                "654321",
            ])
            .is_ok()
        );
        assert!(
            crate::cli::Cli::try_parse_from([
                "nyxid",
                "channel-bot",
                "update",
                "bot-id",
                "--token-env",
                "WHATSAPP_ACCESS_TOKEN",
                "--app-secret-env",
                "META_APP_SECRET",
            ])
            .is_ok()
        );
    }
}

/// Resolve a required secret from an inline value, an environment variable, or
/// an interactive prompt.
fn resolve_secret(inline: Option<&str>, env_var: Option<&str>, label: &str) -> Result<String> {
    if let Some(val) = inline {
        return Ok(val.to_string());
    }
    if let Some(var) = env_var {
        return std::env::var(var)
            .map_err(|_| anyhow::anyhow!("Environment variable {var} is not set"));
    }
    eprint!("Enter {label}: ");
    std::io::stderr().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let trimmed = input.trim().to_string();
    if trimmed.is_empty() {
        bail!("{label} is required");
    }
    Ok(trimmed)
}

/// Resolve an optional secret from an inline value or an environment variable.
fn resolve_optional_secret(inline: Option<&str>, env_var: Option<&str>) -> Result<Option<String>> {
    if let Some(val) = inline {
        return Ok(Some(val.to_string()));
    }
    if let Some(var) = env_var {
        let val = std::env::var(var)
            .map_err(|_| anyhow::anyhow!("Environment variable {var} is not set"))?;
        return Ok(Some(val));
    }
    Ok(None)
}

fn env_secret(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Human-readable registration summary for `channel-bot register`.
fn write_register_summary(out: &mut dyn Write, platform: &str, result: &Value) -> Result<()> {
    let id = result["id"].as_str().unwrap_or("-");
    let username = result["platform_bot_username"].as_str().unwrap_or("-");
    let status = result["status"].as_str().unwrap_or("-");
    writeln!(out, "Bot registered.")?;
    writeln!(out)?;
    writeln!(out, "ID:       {id}")?;
    writeln!(out, "Platform: {platform}")?;
    writeln!(out, "Username: {username}")?;
    writeln!(out, "Status:   {status}")?;
    if let Some(warning) = result["setup_warning"]
        .as_str()
        .filter(|value| !value.is_empty())
    {
        writeln!(out)?;
        writeln!(out, "Warning:  {warning}")?;
    }
    Ok(())
}

/// Human-readable channel health, shared by `channel-bot show` and `health`.
fn write_health_lines(out: &mut dyn Write, health: &Value) -> Result<()> {
    let text = |value: &Value| value.as_str().unwrap_or("-").to_string();
    if health["can_write"] == false {
        writeln!(out, "{:<19} {}", "Mode:", text(&health["mode"]))?;
        writeln!(out, "{:<19} {}", "Status:", text(&health["status"]))?;
        return Ok(());
    }
    let error = |value: &Value| {
        if value.is_null() {
            "-".to_string()
        } else {
            format!(
                "{} at {}",
                value["reason"]
                    .as_str()
                    .unwrap_or_else(|| value["code"].as_str().unwrap_or("-")),
                text(&value["at"])
            )
        }
    };
    let d = &health["diagnostics"];
    let subscription = &d["subscription_state"];
    let subscription = if subscription.is_null() {
        "not checked".to_string()
    } else if subscription["registered"] == true {
        format!("registered (checked {})", text(&subscription["checked_at"]))
    } else {
        format!(
            "missing: {} (checked {})",
            text(&subscription["last_error"]),
            text(&subscription["checked_at"])
        )
    };
    let rows = [
        ("Mode", text(&health["mode"])),
        ("Status", text(&health["status"])),
        (
            "Last inbound",
            format!(
                "{} ({})",
                text(&d["last_inbound_at"]),
                text(&d["last_inbound_source"])
            ),
        ),
        ("Last reply sent", text(&d["last_outbound_at"])),
        ("Last reply error", error(&d["last_outbound_error"])),
        ("Last webhook", text(&d["last_webhook_at"])),
        ("Last webhook error", error(&d["last_webhook_error"])),
        ("Subscription", subscription),
        ("Failure", text(&d["failure_reason"])),
        (
            "Consecutive errors",
            d["consecutive_errors"].as_u64().unwrap_or(0).to_string(),
        ),
        ("Next poll", text(&health["next_poll_at"])),
        (
            "Action",
            format!(
                "{}: {}",
                text(&health["recommended_action"]),
                text(&health["recommended_action_text"])
            ),
        ),
    ];
    for (label, value) in rows {
        writeln!(out, "{:<19} {value}", format!("{label}:"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{env_lock, mock_auth, mock_auth_with_output};
    use wiremock::matchers::{body_partial_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ORG_UUID: &str = "00000000-0000-0000-0000-0000000000bb";

    #[test]
    fn health_output_for_a_member_does_not_invent_diagnostics() {
        let health = serde_json::json!({"mode": "webhook", "status": "failed", "can_write": false});
        let mut out = Vec::new();
        super::write_health_lines(&mut out, &health).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Mode:               webhook\nStatus:             failed\n"
        );
    }

    #[test]
    fn health_output_prints_every_diagnostic_and_the_action() {
        let health = serde_json::json!({
            "mode": "webhook", "status": "active", "next_poll_at": null,
            "recommended_action": "wait_rate_limit",
            "recommended_action_text": "X rate-limited the last reply. Later replies resume automatically.",
            "diagnostics": {
                "last_inbound_at": "2026-10-12T08:00:00+00:00", "last_inbound_source": "webhook",
                "last_outbound_at": "2026-10-12T08:01:00+00:00",
                "last_outbound_error": {"code": "10005", "reason": "rate_limited", "at": "2026-10-12T09:00:00+00:00"},
                "last_webhook_at": "2026-10-12T08:00:00+00:00", "last_webhook_error": null,
                "subscription_state": {"registered": false, "checked_at": "2026-10-12T09:30:00+00:00", "last_error": "subscription_missing"},
                "consecutive_errors": 2, "failure_reason": "subscription_missing"
            }
        });
        let mut out = Vec::new();
        super::write_health_lines(&mut out, &health).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\
Mode:               webhook
Status:             active
Last inbound:       2026-10-12T08:00:00+00:00 (webhook)
Last reply sent:    2026-10-12T08:01:00+00:00
Last reply error:   rate_limited at 2026-10-12T09:00:00+00:00
Last webhook:       2026-10-12T08:00:00+00:00
Last webhook error: -
Subscription:       missing: subscription_missing (checked 2026-10-12T09:30:00+00:00)
Failure:            subscription_missing
Consecutive errors: 2
Next poll:          -
Action:             wait_rate_limit: X rate-limited the last reply. Later replies resume automatically.
"
        );
    }

    #[test]
    fn health_output_handles_a_never_checked_bot() {
        let health = serde_json::json!({"mode": "poll", "status": "failed", "recommended_action": "reconnect",
            "recommended_action_text": "Reconnect.", "diagnostics": {"consecutive_errors": 0, "subscription_state": null,
            "last_outbound_error": null, "last_webhook_error": null}});
        let mut out = Vec::new();
        super::write_health_lines(&mut out, &health).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("Subscription:       not checked\n"), "{out}");
        assert!(out.contains("Last reply error:   -\n"), "{out}");
        assert!(
            out.contains("Action:             reconnect: Reconnect.\n"),
            "{out}"
        );
    }

    #[test]
    fn register_3176_prints_setup_warning_when_api_returns_one() {
        let with_warning = serde_json::json!({
            "id": "bot-1",
            "platform_bot_username": "discord_bot",
            "status": "pending_webhook",
            "setup_warning": "Message Content Intent is off for this Discord application. For bot chat, open Discord Developer Portal > Bot > Privileged Gateway Intents, enable Message Content Intent and save your changes. Verified apps need Discord approval."
        });
        let mut out = Vec::new();
        super::write_register_summary(&mut out, "discord", &with_warning).unwrap();
        let rendered = String::from_utf8(out).unwrap();
        assert!(rendered.contains("Warning:"), "{rendered}");
        assert!(
            rendered.contains("Message Content Intent")
                && rendered.contains("Discord Developer Portal > Bot > Privileged Gateway Intents"),
            "{rendered}"
        );

        let without_warning = serde_json::json!({
            "id": "bot-2",
            "platform_bot_username": "discord_bot",
            "status": "pending_webhook",
        });
        let mut out = Vec::new();
        super::write_register_summary(&mut out, "discord", &without_warning).unwrap();
        let rendered = String::from_utf8(out).unwrap();
        assert!(!rendered.contains("Warning:"), "{rendered}");
    }

    #[tokio::test]
    async fn connect_link_cancel_uses_bot_route_and_validates_uuid() {
        use clap::Parser;
        let id = "00000000-0000-4000-8000-000000000001";
        crate::cli::Cli::try_parse_from(["nyxid", "channel-bot", "cancel-connect-link", id])
            .unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("/api/v1/channel-connect-links/{id}/cancel")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"id": id, "status": "cancelled"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        run(ChannelBotCommands::CancelConnectLink {
            id: id.into(),
            auth: mock_auth(server.uri()),
        })
        .await
        .unwrap();
        assert!(
            run(ChannelBotCommands::CancelConnectLink {
                id: "invalid/id".into(),
                auth: mock_auth(server.uri())
            })
            .await
            .is_err()
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn connect_link_creates_once_without_polling_or_using_connector_routes() {
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory.path().join("webhook.key");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-connect-links"))
            .and(body_partial_json(serde_json::json!({"platform": "discord", "label": "Support", "webhook_url": "https://example.com/events", "expires_in": 600})))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "00000000-0000-4000-8000-000000000001", "connect_url": "https://nyxid.example/connect/bot/one-time",
                "expires_at": "2026-09-30T00:00:00Z", "webhook_signing_secret": "test-one-time-secret", "webhook_signing_key_id": "test-key-id"
            })))
            .expect(1).mount(&server).await;
        run(ChannelBotCommands::ConnectLink {
            platform: "discord".into(),
            label: "Support".into(),
            org: None,
            callback_url: None,
            webhook_url: Some("https://example.com/events".into()),
            webhook_signing_secret_file: Some(secret_path.clone()),
            expires_in: Some(600),
            requested_by: None,
            auth: mock_auth(server.uri()),
        })
        .await
        .unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        assert_eq!(
            std::fs::read_to_string(&secret_path).unwrap(),
            "test-one-time-secret"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&secret_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn connect_link_output_never_contains_the_signing_secret() {
        let result: CreatedConnectLink = serde_json::from_value(serde_json::json!({
            "id": "link-id", "connect_url": "https://nyxid.example/connect/bot/token",
            "expires_at": "2026-09-30T00:00:00Z", "webhook_signing_key_id": "key-id",
            "webhook_signing_secret": "private-test-key"
        }))
        .unwrap();
        let output = connect_link_output(&result, Some(Path::new("webhook.key")));
        assert!(output.get("webhook_signing_secret").is_none());
        assert!(!output.to_string().contains("private-test-key"));
        assert_eq!(output["webhook_signing_secret_file"], "webhook.key");
        assert_eq!(output["webhook_signing_key_id"], "key-id");
        assert_eq!(output["connect_url"], result.connect_url);
    }

    #[test]
    fn connect_link_webhook_requires_an_explicit_secret_file() {
        use clap::Parser;
        let args = [
            "nyxid",
            "channel-bot",
            "connect-link",
            "discord",
            "--label",
            "Support",
        ];
        assert!(crate::cli::Cli::try_parse_from(args).is_ok());
        for extra in [
            vec!["--webhook-url", "https://example.com/events"],
            vec!["--webhook-signing-secret-file", "webhook.key"],
        ] {
            assert!(crate::cli::Cli::try_parse_from(args.into_iter().chain(extra)).is_err());
        }
        assert!(
            crate::cli::Cli::try_parse_from(args.into_iter().chain([
                "--webhook-url",
                "https://example.com/events",
                "--webhook-signing-secret-file",
                "webhook.key",
                "--output",
                "json"
            ]))
            .is_ok()
        );
    }

    #[tokio::test]
    async fn connect_link_rejects_an_existing_secret_file_before_creating_a_request() {
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory.path().join("existing.key");
        std::fs::write(&secret_path, "existing-content").unwrap();
        let server = MockServer::start().await;
        let error = run(ChannelBotCommands::ConnectLink {
            platform: "discord".into(),
            label: "Support".into(),
            org: None,
            callback_url: None,
            webhook_url: Some("https://example.com/events".into()),
            webhook_signing_secret_file: Some(secret_path.clone()),
            expires_in: None,
            requested_by: None,
            auth: mock_auth(server.uri()),
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("choose a new writable path"));
        assert_eq!(
            std::fs::read_to_string(secret_path).unwrap(),
            "existing-content"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn connect_link_secret_file_rejects_symlinks() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target.key");
        let link = directory.path().join("symlink.key");
        std::fs::write(&target, "existing-content").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_webhook_secret_file(&link).is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "existing-content");
    }

    #[tokio::test]
    async fn connect_link_removes_the_empty_secret_file_when_creation_fails() {
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory.path().join("webhook.key");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-connect-links"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({"message":"Invalid webhook"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let error = run(ChannelBotCommands::ConnectLink {
            platform: "discord".into(),
            label: "Support".into(),
            org: None,
            callback_url: None,
            webhook_url: Some("https://example.com/events".into()),
            webhook_signing_secret_file: Some(secret_path.clone()),
            expires_in: None,
            requested_by: None,
            auth: mock_auth(server.uri()),
        })
        .await
        .unwrap_err();
        assert!(!error.to_string().contains("private-test-key"));
        assert!(!secret_path.exists());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn platforms_fetches_authoritative_catalog_in_both_output_modes() {
        let server = MockServer::start().await;
        Mock::given(method("GET")).and(path("/api/v1/channel-platforms"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"platforms":[{
                "platform":"telegram","enabled":true,"ingestion":{"mode":"webhook"},
                "registration":{"fields":[{"name":"bot_token","required":true}]},
                "capabilities":{"edit":true,"media":{"inbound":["image","file"],"outbound":["image","file"]}}
            }]}))).expect(2).mount(&server).await;
        for output in [OutputFormat::Json, OutputFormat::Table] {
            let mut auth = mock_auth(server.uri());
            auth.output = output;
            run(ChannelBotCommands::Platforms { auth }).await.unwrap();
        }
    }

    #[tokio::test]
    async fn x_managed_arguments_bootstrap_and_show_are_generic() {
        use clap::Parser;
        crate::cli::Cli::try_parse_from([
            "nyxid",
            "channel-bot",
            "register",
            "--platform",
            "x",
            "--managed",
        ])
        .unwrap();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-bots/managed-onboarding/x"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"available": true, "flow": "oauth_connection"}),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/public/config"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"frontend_url": "https://nyxid.example"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path("/api/v1/channel-bots/x-bot"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "x-bot", "platform": "x", "webhook_ingestion": false,
                "credential_source": "connection", "connection_id": "connection", "poll_cursor": "100", "poll_error_count": 5,
                "last_polled_at": "2026-09-08T00:00:00Z", "next_poll_at": null, "status": "failed", "error": "Reconnect the channel account."})))
            .expect(1).mount(&server).await;
        let mut command = register(server.uri(), "x", None, None);
        if let ChannelBotCommands::Register { managed, .. } = &mut command {
            *managed = true;
        }
        run(command).await.unwrap();
        run(ChannelBotCommands::Show {
            id: "x-bot".into(),
            auth: mock_auth(server.uri()),
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn managed_signup_discovers_browser_url_without_posting_credentials() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-bots/managed-onboarding/whatsapp"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "available": true })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-bots/managed-onboarding/telegram"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "available": false })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/public/config"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "frontend_url": "https://nyxid.example" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut command = register(server.uri(), "whatsapp", None, None);
        if let ChannelBotCommands::Register { managed, label, .. } = &mut command {
            *managed = true;
            *label = None;
        }
        run(command).await.unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
        let mut command = register(server.uri(), "telegram", None, None);
        if let ChannelBotCommands::Register { managed, .. } = &mut command {
            *managed = true;
        }
        assert!(
            run(command)
                .await
                .unwrap_err()
                .to_string()
                .contains("not supported")
        );
    }

    #[tokio::test]
    async fn telegram_new_signup_discovers_browser_url_without_requesting_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-bots/telegram-new"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"available": true})),
            )
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v1/public/config"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "frontend_url": "https://nyxid.example" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut command = register(server.uri(), "telegram-new", None, None);
        if let ChannelBotCommands::Register { managed, label, .. } = &mut command {
            *managed = true;
            *label = None;
        }
        run(command).await.unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
        let command = register(server.uri(), "telegram-new", None, None);
        assert!(
            run(command)
                .await
                .unwrap_err()
                .to_string()
                .contains("--managed")
        );
    }

    fn register(
        uri: String,
        platform: &str,
        bot_token: Option<&str>,
        verification_token: Option<&str>,
    ) -> ChannelBotCommands {
        ChannelBotCommands::Register {
            phone_number_id: None,
            managed: false,
            waba_id: None,
            platform: platform.to_string(),
            bot_token: bot_token.map(str::to_string),
            token_env: None,
            label: Some("support".to_string()),
            app_id: None,
            app_secret: None,
            app_secret_env: None,
            verification_token: verification_token.map(str::to_string),
            encrypt_key: None,
            public_key: None,
            org: None,
            auth: mock_auth(uri),
        }
    }

    #[tokio::test]
    async fn register_telegram_posts_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-bots"))
            .and(body_partial_json(serde_json::json!({
                "platform": "telegram", "bot_token": "tok-123", "label": "support"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "bot-1", "status": "active"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(register(server.uri(), "telegram", Some("tok-123"), None))
            .await
            .expect("telegram register should succeed");
    }

    #[tokio::test]
    async fn channel_whatsapp_registration_and_rotation_use_separate_credentials() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-bots"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "platform": "whatsapp", "bot_token": "meta-token", "label": "support",
                "phone_number_id": "123456", "waba_id": "654321", "app_secret": "meta-secret"
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "bot-1", "status": "pending_webhook", "webhook_secret": "verify-token",
                "webhook_secret_label": "Verify Token"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let mut command = register(server.uri(), "whatsapp", Some("meta-token"), None);
        if let ChannelBotCommands::Register {
            phone_number_id,
            waba_id,
            app_secret,
            ..
        } = &mut command
        {
            *phone_number_id = Some("123456".to_string());
            *waba_id = Some("654321".to_string());
            *app_secret = Some("meta-secret".to_string());
        }
        run(command).await.unwrap();
        Mock::given(method("PATCH"))
            .and(path("/api/v1/channel-bots/bot-1"))
            .and(wiremock::matchers::body_json(
                serde_json::json!({"bot_token": "new-token", "app_secret": "new-secret"}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"id": "bot-1", "platform": "whatsapp"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        run(ChannelBotCommands::Update {
            x_events: vec![],
            bot_token: Some("new-token".to_string()),
            token_env: None,
            app_secret_env: None,
            id: "bot-1".to_string(),
            label: None,
            verification_token: None,
            encrypt_key: None,
            app_id: None,
            app_secret: Some("new-secret".to_string()),
            auth: mock_auth(server.uri()),
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn register_lark_and_feishu_without_bot_token() {
        for platform in ["lark", "feishu"] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/api/v1/channel-bots"))
                .and(wiremock::matchers::body_json(serde_json::json!({
                    "platform": platform,
                    "label": "support",
                    "app_id": "cli_app",
                    "app_secret": "app-secret",
                    "verification_token": "vtok"
                })))
                .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "id": "bot-2", "status": "active"
                })))
                .expect(1)
                .mount(&server)
                .await;
            let mut command = register(server.uri(), platform, None, Some("vtok"));
            if let ChannelBotCommands::Register {
                app_id, app_secret, ..
            } = &mut command
            {
                *app_id = Some("cli_app".to_string());
                *app_secret = Some("app-secret".to_string());
            }
            run(command).await.unwrap();
        }
    }

    #[tokio::test]
    async fn register_lark_includes_verification_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-bots"))
            .and(body_partial_json(serde_json::json!({
                "platform": "lark", "verification_token": "vtok"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "bot-2", "status": "pending_webhook"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(register(server.uri(), "lark", Some("tok"), Some("vtok")))
            .await
            .expect("lark register should succeed");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn register_lark_without_verification_token_fails() {
        let _guard = env_lock().lock().unwrap_or_else(|err| err.into_inner());
        let server = MockServer::start().await;
        // SAFETY: env mutation serialized by env_lock.
        unsafe {
            std::env::remove_var("NYXID_LARK_VERIFICATION_TOKEN");
        }
        let result = run(register(server.uri(), "lark", Some("tok"), None)).await;
        assert!(
            result.is_err(),
            "lark without a verification token must be rejected"
        );
    }

    #[tokio::test]
    async fn update_sends_changed_label() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/channel-bots/bot-1"))
            .and(body_partial_json(serde_json::json!({ "label": "renamed" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "bot-1", "label": "renamed"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Update {
            x_events: vec![],
            bot_token: None,
            token_env: None,
            app_secret_env: None,
            id: "bot-1".to_string(),
            label: Some("renamed".to_string()),
            verification_token: None,
            encrypt_key: None,
            app_id: None,
            app_secret: None,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("update should succeed");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn update_with_no_fields_fails() {
        let _guard = env_lock().lock().unwrap_or_else(|err| err.into_inner());
        let server = MockServer::start().await;
        // SAFETY: env mutation serialized by env_lock.
        unsafe {
            std::env::remove_var("NYXID_LARK_VERIFICATION_TOKEN");
            std::env::remove_var("NYXID_LARK_ENCRYPT_KEY");
        }
        let result = run(ChannelBotCommands::Update {
            x_events: vec![],
            bot_token: None,
            token_env: None,
            app_secret_env: None,
            id: "bot-1".to_string(),
            label: None,
            verification_token: None,
            encrypt_key: None,
            app_id: None,
            app_secret: None,
            auth: mock_auth(server.uri()),
        })
        .await;
        assert!(result.is_err(), "empty update must be rejected");
    }

    #[tokio::test]
    async fn list_fetches_bots() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-bots"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "bots": [{"id": "bot-1", "platform": "telegram", "status": "active"}]
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::List {
            org: None,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("list should succeed");
    }

    #[tokio::test]
    async fn verify_posts_to_verify_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-bots/bot-1/verify"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "active", "webhook_registered": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Verify {
            id: "bot-1".to_string(),
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("verify should succeed");
    }

    #[tokio::test]
    async fn delete_with_yes_deletes() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/channel-bots/bot-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Delete {
            id: "bot-1".to_string(),
            yes: true,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("delete should succeed");
    }

    #[tokio::test]
    async fn channel_delete_json_preserves_meta_aurinko_and_legacy_outcomes() {
        for (outcome, meta) in [
            (Some("removed"), true),
            (Some("failed"), true),
            (Some("removed"), false),
            (Some("failed"), false),
            (None, false),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(403))
                .expect(0)
                .mount(&server)
                .await;
            let response = match outcome {
                Some(value) if meta => ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"webhook_cleanup":value,"local_delivery_stopped":true}),
                ),
                Some(value) => ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"webhook_cleanup":value})),
                None => ResponseTemplate::new(204),
            };
            Mock::given(method("DELETE"))
                .and(path("/api/v1/channel-bots/bot-1"))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
            let mut api = ApiClient::from_auth_checked(&mock_auth(server.uri()))
                .await
                .unwrap();
            let json_output = delete_bot_result(&mut api, "bot-1").await.unwrap();
            let expected = match outcome {
                Some(value) if meta => {
                    serde_json::json!({"ok":true,"webhook_cleanup":value,"local_delivery_stopped":true})
                }
                Some(value) => serde_json::json!({"ok":true, "webhook_cleanup":value}),
                None => serde_json::json!({"ok":true}),
            };
            assert_eq!(json_output, expected);
        }
    }

    #[tokio::test]
    async fn repair_posts_to_managed_setup_and_reports_errors() {
        for status in [200, 403, 429] {
            let server = MockServer::start().await;
            Mock::given(method("POST")).and(path("/api/v1/channel-bots/bot-1/managed-setup/repair"))
                .respond_with(ResponseTemplate::new(status).set_body_json(if status == 200 {
                    serde_json::json!({ "subscription": "subscribed", "webhook_override": "configured", "registration": "registered" })
                } else { serde_json::json!({ "error": "forbidden", "error_code": 1003, "message": "Request denied" }) }))
                .expect(1).mount(&server).await;
            let result = run(ChannelBotCommands::Repair {
                id: "bot-1".into(),
                auth: mock_auth(server.uri()),
            })
            .await;
            assert_eq!(result.is_ok(), status == 200);
        }
    }

    #[test]
    fn repair_cli_requires_bot_id() {
        use clap::Parser;
        assert!(crate::cli::Cli::try_parse_from(["nyxid", "channel-bot", "repair"]).is_err());
        assert!(
            matches!(crate::cli::Cli::try_parse_from(["nyxid", "channel-bot", "repair", "bot-1"]).unwrap().command,
            crate::cli::Commands::ChannelBot { command: ChannelBotCommands::Repair { id, .. } } if id == "bot-1")
        );
    }

    // --- Route subcommands ---

    #[tokio::test]
    async fn route_create_posts_conversation() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-conversations"))
            .and(body_partial_json(serde_json::json!({
                "channel_bot_id": "bot-1", "agent_api_key_id": "key-1"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "route-1", "platform": "telegram"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Route {
            command: ChannelRouteCommands::Create {
                bot_id: "bot-1".to_string(),
                agent_key_id: "key-1".to_string(),
                conversation_id: None,
                conversation_type: None,
                sender_id: None,
                default_agent: false,
                allow_agent_initiated: false,
                org: None,
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("route create should succeed");
        let requests = server.received_requests().await.unwrap();
        let body: Value = requests[0].body_json().unwrap();
        assert!(body.get("allow_agent_initiated").is_none());
    }

    #[tokio::test]
    async fn route_update_with_no_fields_fails() {
        let server = MockServer::start().await;
        let result = run(ChannelBotCommands::Route {
            command: ChannelRouteCommands::Update {
                id: "route-1".to_string(),
                agent_key_id: None,
                default_agent: None,
                allow_agent_initiated: None,
                active: None,
                auth: mock_auth(server.uri()),
            },
        })
        .await;
        assert!(result.is_err(), "empty route update must be rejected");
    }

    #[tokio::test]
    async fn route_delete_with_yes_deletes() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/channel-conversations/route-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Route {
            command: ChannelRouteCommands::Delete {
                id: "route-1".to_string(),
                yes: true,
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("route delete should succeed");
    }

    // --- Pure secret resolvers ---

    #[test]
    fn resolve_secret_returns_inline_value() {
        assert_eq!(
            resolve_secret(Some("tok"), None, "bot token").expect("ok"),
            "tok"
        );
    }

    #[test]
    fn resolve_optional_secret_none_when_absent() {
        assert!(resolve_optional_secret(None, None).expect("ok").is_none());
    }

    #[test]
    fn resolve_secret_reads_env_var() {
        let _guard = env_lock().lock().unwrap_or_else(|err| err.into_inner());
        // SAFETY: env mutation serialized by env_lock.
        unsafe {
            std::env::set_var("NYXID_TEST_BOT_TOKEN", "from-env");
        }
        let got = resolve_secret(None, Some("NYXID_TEST_BOT_TOKEN"), "bot token").expect("ok");
        unsafe {
            std::env::remove_var("NYXID_TEST_BOT_TOKEN");
        }
        assert_eq!(got, "from-env");
    }

    // --- Register: optional fields + table output ---

    #[tokio::test]
    async fn register_lark_includes_all_optional_fields() {
        let server = MockServer::start().await;
        // app_id / app_secret / encrypt_key / public_key are each added to
        // the body only when present — assert they all round-trip.
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-bots"))
            .and(body_partial_json(serde_json::json!({
                "platform": "lark",
                "app_id": "cli_app",
                "app_secret": "secret-x",
                "verification_token": "vtok",
                "encrypt_key": "ekey",
                "public_key": "pkey"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "bot-3", "status": "pending_webhook"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Register {
            phone_number_id: None,
            managed: false,
            waba_id: None,
            platform: "lark".to_string(),
            bot_token: Some("tok".to_string()),
            token_env: None,
            label: Some("support".to_string()),
            app_id: Some("cli_app".to_string()),
            app_secret: Some("secret-x".to_string()),
            app_secret_env: None,
            verification_token: Some("vtok".to_string()),
            encrypt_key: Some("ekey".to_string()),
            public_key: Some("pkey".to_string()),
            org: None,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("lark full register should succeed");
    }

    #[tokio::test]
    async fn register_with_org_sets_target_org_id() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-bots"))
            .and(body_partial_json(
                serde_json::json!({ "target_org_id": ORG_UUID }),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "id": "bot-4", "status": "active" })),
            )
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Register {
            phone_number_id: None,
            managed: false,
            waba_id: None,
            platform: "telegram".to_string(),
            bot_token: Some("tok".to_string()),
            token_env: None,
            label: Some("support".to_string()),
            app_id: None,
            app_secret: None,
            app_secret_env: None,
            verification_token: None,
            encrypt_key: None,
            public_key: None,
            org: Some(ORG_UUID.to_string()),
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("org-scoped register should succeed");
    }

    // --- Update: per-field branches + blank guard + table output ---

    #[tokio::test]
    async fn update_sends_all_changed_fields() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/channel-bots/bot-1"))
            .and(body_partial_json(serde_json::json!({
                "verification_token": "vtok2",
                "encrypt_key": "ekey2",
                "app_id": "cli_app2",
                "app_secret": "secret2"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "bot-1", "label": "support"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Update {
            x_events: vec![],
            bot_token: None,
            token_env: None,
            app_secret_env: None,
            id: "bot-1".to_string(),
            label: None,
            verification_token: Some("vtok2".to_string()),
            encrypt_key: Some("ekey2".to_string()),
            app_id: Some("cli_app2".to_string()),
            app_secret: Some("secret2".to_string()),
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("update with all fields should succeed");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn update_blank_verification_token_is_rejected() {
        let _guard = env_lock().lock().unwrap_or_else(|err| err.into_inner());
        let server = MockServer::start().await;
        // SAFETY: env mutation serialized by env_lock.
        unsafe {
            std::env::remove_var("NYXID_LARK_VERIFICATION_TOKEN");
        }
        let result = run(ChannelBotCommands::Update {
            x_events: vec![],
            bot_token: None,
            token_env: None,
            app_secret_env: None,
            id: "bot-1".to_string(),
            label: None,
            verification_token: Some("   ".to_string()),
            encrypt_key: None,
            app_id: None,
            app_secret: None,
            auth: mock_auth(server.uri()),
        })
        .await;
        assert!(result.is_err(), "blank verification token must be rejected");
    }

    // --- List: table + empty + org-scoped ---

    #[tokio::test]
    async fn list_with_org_scopes_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-bots"))
            .and(query_param("org_id", ORG_UUID))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "bots": [] })),
            )
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::List {
            org: Some(ORG_UUID.to_string()),
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("org-scoped list should succeed");
    }

    // --- Show (was entirely untested) ---

    #[tokio::test]
    async fn show_fetches_bot() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-bots/bot-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "bot-1", "platform": "telegram", "status": "active"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Show {
            id: "bot-1".to_string(),
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("show should succeed");
    }

    #[tokio::test]
    async fn show_table_renders_detail() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-bots/bot-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "bot-1", "platform": "telegram", "label": "support",
                "platform_bot_username": "supportbot", "status": "active",
                "webhook_registered": true, "is_active": true, "conversations_count": 3,
                "created_at": "2026-05-20T00:00:00Z", "updated_at": "2026-05-20T01:00:00Z"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Show {
            id: "bot-1".to_string(),
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("show table should succeed");
    }

    #[tokio::test]
    async fn show_accepts_telegram_manager_credentials_and_readiness_in_both_formats() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-bots/manager-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "manager-1", "platform": "telegram", "label": "Public manager",
                "credential_source": "telegram_manager", "status": "failed",
                "platform_bot_username": "ManagerBot", "webhook_registered": false,
                "is_active": true, "conversations_count": 1,
                "error": "Telegram manager is not ready. Check Admin Platform Credentials."
            })))
            .expect(2)
            .mount(&server)
            .await;

        for output in [OutputFormat::Json, OutputFormat::Table] {
            run(ChannelBotCommands::Show {
                id: "manager-1".to_string(),
                auth: mock_auth_with_output(server.uri(), output),
            })
            .await
            .expect("show should accept manager credentials and readiness without secrets");
        }
    }

    // --- Verify table output ---

    #[tokio::test]
    async fn verify_table_output() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-bots/bot-1/verify"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "active", "webhook_registered": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Verify {
            id: "bot-1".to_string(),
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("verify table should succeed");
    }

    #[tokio::test]
    async fn delete_table_output() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/channel-bots/bot-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Delete {
            id: "bot-1".to_string(),
            yes: true,
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("delete table should succeed");
    }

    // --- Route: create options + table, list, update ---

    #[tokio::test]
    async fn route_create_with_all_options() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/channel-conversations"))
            .and(body_partial_json(serde_json::json!({
                "channel_bot_id": "bot-1",
                "agent_api_key_id": "key-1",
                "platform_conversation_id": "conv-9",
                "platform_conversation_type": "group",
                "platform_sender_id": "user-9",
                "default_agent": true,
                "allow_agent_initiated": true,
                "target_org_id": ORG_UUID
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "route-1", "platform": "telegram", "default_agent": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Route {
            command: ChannelRouteCommands::Create {
                bot_id: "bot-1".to_string(),
                agent_key_id: "key-1".to_string(),
                conversation_id: Some("conv-9".to_string()),
                conversation_type: Some("group".to_string()),
                sender_id: Some("user-9".to_string()),
                default_agent: true,
                allow_agent_initiated: true,
                org: Some(ORG_UUID.to_string()),
                auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
            },
        })
        .await
        .expect("route create with options should succeed");
    }

    #[tokio::test]
    async fn route_list_renders_rows() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-conversations"))
            .and(query_param("bot_id", "bot-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "conversations": [{
                    "id": "route-abcdef12", "channel_bot_id": "bot-abcdef12",
                    "platform": "telegram", "platform_conversation_id": "conv-9",
                    "agent_api_key_id": "key-abcdef12", "default_agent": true, "is_active": true
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Route {
            command: ChannelRouteCommands::List {
                bot_id: Some("bot-1".to_string()),
                org: None,
                auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
            },
        })
        .await
        .expect("route list should succeed");
    }

    #[tokio::test]
    async fn route_list_handles_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/channel-conversations"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "conversations": [] })),
            )
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Route {
            command: ChannelRouteCommands::List {
                bot_id: None,
                org: None,
                auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
            },
        })
        .await
        .expect("empty route list should succeed");
    }

    #[tokio::test]
    async fn route_update_sets_fields() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/channel-conversations/route-1"))
            .and(body_partial_json(serde_json::json!({
                "agent_api_key_id": "key-2", "default_agent": true, "is_active": false
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;

        run(ChannelBotCommands::Route {
            command: ChannelRouteCommands::Update {
                id: "route-1".to_string(),
                agent_key_id: Some("key-2".to_string()),
                default_agent: Some(true),
                allow_agent_initiated: None,
                active: Some(false),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("route update should succeed");
    }
    #[tokio::test]
    async fn send_posts_target_text_and_idempotency_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).and(path("/api/v1/channel-relay/send"))
            .and(body_partial_json(serde_json::json!({ "conversation_id": ORG_UUID, "message": { "text": "hello" }, "idempotency_key": "job-done" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "message_id": "message", "platform_message_id": "receipt" })))
            .expect(1).mount(&server).await;
        run(ChannelBotCommands::Send {
            conversation: ORG_UUID.into(),
            text: "hello".into(),
            idempotency_key: Some("job-done".into()),
            auth: mock_auth(server.uri()),
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn route_update_can_enable_and_disable_initiated_messages_alone() {
        for enabled in [true, false] {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path("/api/v1/channel-conversations/route"))
                .and(body_partial_json(
                    serde_json::json!({ "allow_agent_initiated": enabled }),
                ))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "route" })),
                )
                .expect(1)
                .mount(&server)
                .await;
            run(ChannelBotCommands::Route {
                command: ChannelRouteCommands::Update {
                    id: "route".into(),
                    agent_key_id: None,
                    default_agent: None,
                    allow_agent_initiated: Some(enabled),
                    active: None,
                    auth: mock_auth(server.uri()),
                },
            })
            .await
            .unwrap();
        }
    }

    #[test]
    fn initiated_flags_parse_for_create_update_and_send() {
        use clap::Parser;
        for args in [
            vec![
                "nyxid",
                "channel-bot",
                "route",
                "create",
                "--bot-id",
                "bot",
                "--agent-key-id",
                "key",
                "--allow-agent-initiated",
            ],
            vec![
                "nyxid",
                "channel-bot",
                "route",
                "update",
                "route",
                "--allow-agent-initiated",
            ],
            vec![
                "nyxid",
                "channel-bot",
                "route",
                "update",
                "route",
                "--allow-agent-initiated",
                "false",
            ],
            vec![
                "nyxid",
                "channel-bot",
                "send",
                "--conversation",
                ORG_UUID,
                "--text",
                "hello",
            ],
        ] {
            assert!(crate::cli::Cli::try_parse_from(args).is_ok());
        }
    }
}

#[cfg(test)]
mod aurinko_tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn aurinko_registration_and_rotation_accept_account_token_and_signing_secret() {
        assert!(validate_platform_fields("aurinko", None, None, Some("signing-secret")).is_ok());
        assert!(validate_platform_fields("aurinko", None, None, None).is_err());
        assert!(
            crate::cli::Cli::try_parse_from([
                "nyxid",
                "channel-bot",
                "register",
                "--platform",
                "aurinko",
                "--label",
                "Mailbox",
                "--token-env",
                "AURINKO_ACCOUNT_TOKEN",
                "--app-secret-env",
                "AURINKO_SIGNING_SECRET"
            ])
            .is_ok()
        );
        assert!(
            crate::cli::Cli::try_parse_from([
                "nyxid",
                "channel-bot",
                "update",
                "bot-id",
                "--token-env",
                "AURINKO_ACCOUNT_TOKEN",
                "--app-secret-env",
                "AURINKO_SIGNING_SECRET"
            ])
            .is_ok()
        );
    }
}

#[cfg(test)]
mod x_events_tests {
    use super::*;
    use clap::Parser;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };

    #[tokio::test]
    async fn x_event_flags_validate_and_send_the_selected_subscription_set() {
        for value in ["likes", "dm,unknown", ""] {
            assert!(
                crate::cli::Cli::try_parse_from([
                    "nyxid",
                    "channel-bot",
                    "update",
                    "bot",
                    "--x-events",
                    value
                ])
                .is_err()
            );
        }
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/channel-bots/bot"))
            .and(body_json(
                serde_json::json!({"x_events": ["dm", "chat", "mentions", "replies", "posts"]}),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "bot"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let parsed = crate::cli::Cli::try_parse_from([
            "nyxid",
            "channel-bot",
            "update",
            "bot",
            "--x-events",
            "dm,chat,mentions,replies,posts",
        ])
        .unwrap();
        if let crate::cli::Commands::ChannelBot {
            command: ChannelBotCommands::Update { x_events, .. },
        } = parsed.command
        {
            run(ChannelBotCommands::Update {
                x_events,
                bot_token: None,
                token_env: None,
                app_secret_env: None,
                id: "bot".into(),
                label: None,
                verification_token: None,
                encrypt_key: None,
                app_id: None,
                app_secret: None,
                auth: crate::cli::AuthArgs {
                    base_url: Some(server.uri()),
                    access_token: Some("test-key".into()),
                    access_token_env: "NYXID_X_EVENTS_TEST_TOKEN".into(),
                    profile: None,
                    output: OutputFormat::Json,
                },
            })
            .await
            .unwrap();
        } else {
            panic!("expected X event update");
        }
    }
}

#[cfg(test)]
mod meta_delivery_tests {
    use super::*;
    use clap::Parser;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };

    #[tokio::test]
    async fn meta_delivery_commands_use_owner_and_admin_endpoints_and_explicit_direction() {
        for (command, verb, endpoint, target) in [
            (
                "delivery",
                "POST",
                "/api/v1/channel-bots/bot/delivery",
                "bot",
            ),
            (
                "platform-delivery",
                "PUT",
                "/api/v1/admin/channel-platforms/instagram/delivery",
                "instagram",
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method(verb))
                .and(path(endpoint))
                .and(body_json(serde_json::json!({"enabled":false})))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"enabled":false})),
                )
                .expect(1)
                .mount(&server)
                .await;
            let cli = crate::cli::Cli::try_parse_from([
                "nyxid",
                "channel-bot",
                command,
                target,
                "--suspend",
                "--base-url",
                &server.uri(),
                "--access-token",
                "test-key",
                "--output",
                "json",
            ])
            .unwrap();
            let crate::cli::Commands::ChannelBot { command: parsed } = cli.command else {
                panic!("channel command")
            };
            run(parsed).await.unwrap();
            assert!(
                crate::cli::Cli::try_parse_from(["nyxid", "channel-bot", command, target]).is_err()
            );
            assert!(
                crate::cli::Cli::try_parse_from([
                    "nyxid",
                    "channel-bot",
                    command,
                    target,
                    "--suspend",
                    "--resume"
                ])
                .is_err()
            );
            server.verify().await;
        }
    }
}
