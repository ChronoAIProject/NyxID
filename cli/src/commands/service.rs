pub(crate) mod catalog_admin;
use std::io::{IsTerminal, Write};

use anyhow::{Context, Result, bail};
use comfy_table::{Table, presets::UTF8_FULL_CONDENSED};
use serde_json::Value;

use crate::api::ApiClient;
use crate::cli::{OutputFormat, ServiceCommands, ServicePreferenceCommands};
use crate::commands::display_endpoint;
use crate::commands::lark_permission::print_permission_block;
use crate::commands::node_credential::RciCliHintLines;
use crate::org_resolver::resolve_org_id;

/// One status word for a service row from `GET /keys`.
///
/// `status` on the row is the CREDENTIAL's status, and a disabled service
/// keeps a perfectly healthy credential — so rendering `status` alone printed
/// "active" for a service the proxy would refuse. `is_active: false` therefore
/// wins over everything else.
///
/// This only became reachable when `/keys` started returning disabled services
/// so they could be re-enabled; before that a disabled row never reached any
/// listing. Node health still outranks the credential status for active rows,
/// as it did before.
pub(crate) fn display_status(svc: &Value) -> &'static str {
    if svc["is_active"].as_bool() == Some(false) {
        return "disabled";
    }
    let credential_status = match svc["status"].as_str() {
        Some("expired") => "expired",
        Some("revoked") => "revoked",
        Some("failed") => "failed",
        Some("refresh_failed") => "refresh_failed",
        Some("pending_auth") => "pending_auth",
        _ => "active",
    };
    if svc["node_id"].is_string() {
        return match svc["node_status"].as_str() {
            Some("unknown") => "node_deleted",
            Some("inaccessible") => "inaccessible",
            Some("offline") => "offline",
            Some("draining") => "draining",
            _ => credential_status,
        };
    }
    credential_status
}

/// Render the service policy reported by `GET /keys` without deriving it
/// from the caller's current execution permission. Organization members must
/// still be able to identify an admin-only service even though its
/// `credential_source.allowed` value is false for them.
pub(crate) fn display_access_policy(svc: &Value) -> &'static str {
    if svc["admin_only"].as_bool().unwrap_or(false) {
        "admin-only"
    } else {
        "members"
    }
}

/// Parse one or more `--default-header NAME=VALUE[:overridable]` flag values
/// into a JSON-shaped list that the backend `validate_headers` helper will
/// then normalize and persist. NyxID#356.
///
/// - The separator is the *first* `=` in the raw argument, so values may
///   themselves contain `=` characters.
/// - The optional `:overridable` suffix must be the literal tail of the
///   trimmed value. Anything else after the final `:` is treated as part
///   of the value (e.g. URLs with ports still round-trip).
pub(crate) fn parse_default_headers(raw: &[String]) -> Result<Vec<serde_json::Value>> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let (name, rest) = entry.split_once('=').ok_or_else(|| {
            anyhow::anyhow!("--default-header must be in NAME=VALUE form (got: {entry})")
        })?;

        let name = name.trim().to_string();
        if name.is_empty() {
            bail!("--default-header has empty name: {entry}");
        }

        // Detect `:overridable` / `:sensitive` suffix flags. Keep the
        // check conservative — require the suffix to be exactly one of
        // the known tokens so values containing colons (URLs, scoped
        // tokens, etc.) are not clipped. Multiple flags can be chained
        // via repeated `:` suffixes.
        let mut value = rest.to_string();
        let mut overridable = false;
        let mut sensitive = false;
        loop {
            if let Some(stripped) = value.strip_suffix(":overridable") {
                overridable = true;
                value = stripped.to_string();
            } else if let Some(stripped) = value.strip_suffix(":sensitive") {
                sensitive = true;
                value = stripped.to_string();
            } else {
                break;
            }
        }

        out.push(serde_json::json!({
            "name": name,
            "value": value,
            "overridable": overridable,
            "sensitive": sensitive,
        }));
    }
    Ok(out)
}

fn validate_service_slug(slug: &str) -> Result<()> {
    if slug.is_empty() || slug.len() > 80 {
        bail!("Service slug must be between 1 and 80 characters");
    }

    let valid = slug
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--");
    if !valid {
        bail!(
            "Service slug must contain only lowercase letters, digits, and single hyphens (no leading, trailing, or consecutive hyphens)"
        );
    }

    Ok(())
}

// Backend `UpdateUserServiceRequest::node_id` semantics:
//   ""        -> clear node_id (switch to direct routing)
//   Some(id)  -> set node_id
//   null/None -> leave unchanged
// Sending `null` for --direct silently leaves stale node routing in place.
fn build_route_body(direct: bool, node: Option<&str>) -> Result<Value> {
    let node_value = if direct {
        Value::String(String::new())
    } else if let Some(node_id) = node {
        Value::String(node_id.to_string())
    } else {
        bail!("Specify --node <NODE_ID> or --direct");
    };
    Ok(serde_json::json!({ "node_id": node_value }))
}

struct AddSshBody<'a> {
    label: &'a str,
    host: &'a str,
    port: u16,
    cert_auth: bool,
    ssh_auth_mode: &'a str,
    principals: &'a str,
    ttl: u32,
    via_node: &'a str,
    target_org_id: Option<&'a str>,
    admin_only: bool,
}

fn build_add_ssh_body(input: AddSshBody<'_>) -> serde_json::Map<String, Value> {
    let mut body = serde_json::Map::new();
    body.insert("label".into(), Value::String(input.label.to_string()));
    body.insert("ssh_host".into(), Value::String(input.host.to_string()));
    body.insert("ssh_port".into(), serde_json::json!(input.port));
    body.insert("ssh_certificate_auth".into(), Value::Bool(input.cert_auth));
    body.insert(
        "ssh_auth_mode".into(),
        Value::String(input.ssh_auth_mode.to_string()),
    );
    body.insert(
        "ssh_principals".into(),
        Value::String(input.principals.to_string()),
    );
    body.insert(
        "ssh_certificate_ttl_minutes".into(),
        serde_json::json!(input.ttl),
    );
    body.insert("node_id".into(), Value::String(input.via_node.to_string()));
    if let Some(org_id) = input.target_org_id {
        body.insert("target_org_id".into(), Value::String(org_id.to_string()));
    }
    if input.admin_only {
        body.insert("admin_only".into(), Value::Bool(true));
    }
    body
}

async fn resolve_user_service_for_ssh_mode(
    api: &mut ApiClient,
    id_or_slug: &str,
) -> Result<(String, String, Option<String>, Option<String>, Option<u16>)> {
    let direct = api.get_value(&format!("/keys/{id_or_slug}")).await.ok();
    let service = match direct {
        Some(value) => value,
        None => {
            let resp: Value = api.get("/keys").await?;
            resp.get("keys")
                .and_then(|v| v.as_array())
                .and_then(|items| {
                    items.iter().find(|item| {
                        item.get("id").and_then(|v| v.as_str()) == Some(id_or_slug)
                            || item.get("_id").and_then(|v| v.as_str()) == Some(id_or_slug)
                            || item.get("slug").and_then(|v| v.as_str()) == Some(id_or_slug)
                            || item.get("service_slug").and_then(|v| v.as_str()) == Some(id_or_slug)
                    })
                })
                .cloned()
                .with_context(|| format!("Could not find SSH service '{id_or_slug}'"))?
        }
    };

    let id = service
        .get("id")
        .or_else(|| service.get("_id"))
        .and_then(|v| v.as_str())
        .with_context(|| format!("Service '{id_or_slug}' response did not include an id"))?
        .to_string();
    let slug = service
        .get("slug")
        .or_else(|| service.get("service_slug"))
        .and_then(|v| v.as_str())
        .unwrap_or(id_or_slug)
        .to_string();
    let principal_hint = service
        .get("ssh_allowed_principals")
        .and_then(|v| v.as_array())
        .and_then(|items| items.first())
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let host = service
        .get("ssh_host")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let port = service
        .get("ssh_port")
        .and_then(|v| v.as_u64())
        .and_then(|v| u16::try_from(v).ok());

    Ok((id, slug, principal_hint, host, port))
}

fn home_assistant_ws_frame_rules() -> Value {
    serde_json::json!([{
        "trigger": {
            "json_field_equals": {
                "path": "$.type",
                "value": "auth_required"
            }
        },
        "template": "{\"type\":\"auth\",\"access_token\":\"${credential}\"}",
        "frame_kind": "text",
        "consume_trigger": true,
        "direction": "downstream"
    }])
}

fn build_ws_frame_injections_body(preset: Option<&str>, clear: bool) -> Result<Option<Value>> {
    if clear {
        return Ok(Some(Value::Array(Vec::new())));
    }

    let Some(name) = preset else {
        return Ok(None);
    };

    match name {
        "home-assistant" => Ok(Some(home_assistant_ws_frame_rules())),
        other => bail!("Unsupported --ws-frame-preset '{other}'. Supported value: home-assistant"),
    }
}

pub async fn run(command: ServiceCommands) -> Result<()> {
    match command {
        ServiceCommands::ArchiveZohoAttachment { selection, auth } => {
            super::zoho_lark_transfer::run(selection, auth).await
        }
        ServiceCommands::Preference { command } => run_service_preference(command).await,
        ServiceCommands::Add {
            catalog,
            platform_key,
            slug,
            custom,
            custom_slug,
            twin_of,
            oauth,
            device_code,
            via_node,
            endpoint_url,
            label,
            auth_method,
            auth_key_name,
            credential,
            credential_env,
            credential_file,
            scopes,
            oauth_client_id,
            oauth_client_secret,
            oauth_client_secret_env,
            copy_oauth_client_from,
            org,
            admin_only,
            openapi_spec_url,
            ws_frame_preset,
            ws_frame_clear,
            terminal,
            no_wait,
            auth,
        } => {
            if catalog.is_requested() {
                if platform_key
                    || custom
                    || oauth
                    || device_code
                    || via_node.is_some()
                    || org.is_some()
                {
                    bail!("Catalog administration cannot be combined with connection options");
                }
                catalog_admin::validate_creation_source(
                    endpoint_url.as_deref(),
                    twin_of.as_deref(),
                )?;
                if catalog.clear_supplier {
                    bail!("--clear-supplier is only supported for catalog updates");
                }
                let mut api = ApiClient::from_auth_checked(&auth).await?;
                let slug = slug
                    .as_deref()
                    .or(custom_slug.as_deref())
                    .ok_or_else(|| anyhow::anyhow!("Catalog creation requires a slug"))?;
                let mut body =
                    serde_json::json!({ "slug": slug, "name": label.as_deref().unwrap_or(slug) });
                if let Some(source) = twin_of.as_ref() {
                    body["twin_of_service_id"] = source.clone().into();
                }
                if let Some(url) = endpoint_url.as_deref() {
                    body["base_url"] = url.into();
                    body["auth_method"] = auth_method.as_deref().unwrap_or("bearer").into();
                    body["auth_key_name"] =
                        auth_key_name.as_deref().unwrap_or("Authorization").into();
                } else if auth_method.is_some() || auth_key_name.is_some() {
                    bail!("Transport configuration requires --endpoint-url");
                }
                let secret =
                    catalog_admin::credential_from_env(credential_env.as_deref())?.or(credential);
                if let Some(secret) = secret {
                    body["credential"] = Value::String(secret);
                }
                if let Some(url) = openapi_spec_url {
                    body["openapi_spec_url"] = url.into();
                }
                catalog.apply(&mut api, &mut body).await?;
                let result: Value = api.post("/services", &body).await?;
                catalog_admin::print_result(&result, auth.output)?;
                return Ok(());
            }
            if platform_key {
                let mut api = ApiClient::from_auth_checked(&auth).await?;
                let slug = slug
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("--platform-key requires a catalog slug"))?;
                return catalog_admin::connect_platform(
                    &mut api,
                    slug,
                    label.as_deref(),
                    custom_slug.as_deref(),
                    org.as_deref(),
                    admin_only,
                    auth.output,
                )
                .await;
            }
            // Wizard dispatch (docs/CLI_WIZARD_V2.md §3.1): route to
            // the browser flow when the invocation isn't "scripted-
            // complete". Flags compatible with prefill (slug, label,
            // via-node, endpoint-url, `--org`, plus `--custom`
            // definitional fields per issue #414) just seed the form.
            // Flags that declare a specific scripted flow (--credential,
            // --credential-env, --oauth, --device-code, --output json)
            // fall through to the existing non-interactive path so
            // scripted behavior for existing users is unchanged.
            //
            // Issue #414 — `--custom` and its companion flags
            // (`--auth-method`, `--auth-key-name`, `--slug` in the
            // override sense) are *not* scripted markers; they're
            // definitional values for the wizard's custom-service
            // form. The exception: when `--auth-method` /
            // `--auth-key-name` / `--slug` are passed WITHOUT
            // `--custom`, they're acting as *overrides* on a catalog
            // entry — that's the existing scripted-override use case
            // and stays scripted.
            //
            // `--org` used to be treated as an advanced scripted-only
            // flag. It now behaves like the api-key wizard: the CLI
            // resolves the slug/name to a canonical org owner id before
            // dispatch and the browser pre-selects that owner.
            //
            // Headless contexts (SSH sessions, no local display on
            // Linux, AI-agent bash tool) NO LONGER fall through to the
            // stdin-prompt path by default — `run_ai_key_wizard` picks
            // the remote-pairing transport for them (prints a code +
            // URL the user opens on another device). Set
            // `NYXID_NO_WIZARD=1` to restore the pre-wizard stdin
            // prompt path for CI jobs or scripts that rely on it.
            let mut api = if org.is_some() {
                Some(ApiClient::from_auth_checked(&auth).await?)
            } else {
                None
            };
            let org = match org {
                Some(raw) => Some(
                    resolve_org_id(api.as_mut().expect("api initialized for org"), &raw)
                        .await
                        .with_context(|| format!("Could not resolve org '{raw}'"))?,
                ),
                None => None,
            };
            let interactive_output = matches!(auth.output, OutputFormat::Table);
            let explicit_scripted = is_explicit_scripted(
                credential.is_some() || credential_file.is_some(),
                credential_env.is_some(),
                oauth,
                device_code,
                custom,
                custom_slug.is_some(),
                auth_method.is_some(),
                auth_key_name.is_some(),
                !scopes.is_empty(),
                openapi_spec_url.is_some(),
                ws_frame_preset.is_some(),
                ws_frame_clear,
                admin_only,
            );
            // `--no-wait` forces the pairing variant even when a local
            // browser is available and wins over `--output json`
            // (agent wrappers use JSON specifically to automate the
            // pairing handoff). Only `--terminal` and explicit
            // scripted flags override it.
            if !explicit_scripted
                && !terminal
                && (no_wait || (interactive_output && crate::wizard::is_browser_flow_eligible()))
            {
                let prefill = crate::wizard::WizardPrefill {
                    slug: slug.clone(),
                    label: label.clone(),
                    via_node: via_node.clone(),
                    org: org.clone(),
                    endpoint_url: endpoint_url.clone(),
                    // Issue #414 — definitional fields for custom mode.
                    // When `--custom` is set, the SPA skips the catalog
                    // grid and renders a custom-service form pre-
                    // populated with auth_method / auth_key_name /
                    // custom_slug (all optional, with sensible defaults
                    // applied SPA-side).
                    custom,
                    custom_slug: custom_slug.clone(),
                    auth_method: auth_method.clone(),
                    auth_key_name: auth_key_name.clone(),
                    // `service add` always creates a new connection; the
                    // manage-scopes (re-auth existing) path is `service scopes`.
                    reconnect_key_id: None,
                    // Add-flow scopes are carried via `additional_scopes`
                    // (the `--scope` flag), not the manage-scopes override.
                    scope_override: None,
                };
                return crate::wizard::run_ai_key_wizard(&auth, prefill, no_wait).await;
            }

            let mut api = match api {
                Some(api) => api,
                None => ApiClient::from_auth_checked(&auth).await?,
            };

            // Resolve `--via-node <ID_OR_NAME>` to a node ID up-front so that
            // node names shown by `nyxid node list` and in the docs (e.g.
            // `--via-node my-laptop`) work the same as node UUIDs.
            let via_node = match via_node {
                Some(raw) => Some(
                    crate::commands::node::resolve_node_id(&mut api, &raw)
                        .await
                        .with_context(|| format!("Could not resolve node '{raw}'"))?,
                ),
                None => None,
            };
            // Normalize --scope inputs: split each entry on comma/whitespace so
            // users can write `--scope a,b --scope "c d"` or `--scope a --scope b`.
            let additional_scopes = super::normalize_oauth_scopes(&scopes);

            // `--scope` is forwarded only on the OAuth and device-code flows.
            // Other paths accept the flag for symmetry (e.g. a user adding a
            // custom endpoint that they will later connect via OAuth), but
            // we warn that the scopes are not recorded anywhere yet.
            let scope_flow_unsupported = !additional_scopes.is_empty() && !oauth && !device_code;
            if scope_flow_unsupported {
                if custom {
                    eprintln!(
                        "warning: --scope has no effect on --custom endpoints \
                         (custom endpoints use direct credentials, not OAuth). \
                         Use --oauth or --device-code with a catalog slug to request additional scopes."
                    );
                } else {
                    bail!(
                        "--scope is only supported with --oauth or --device-code \
                         (use one of those flags, or --custom to create a direct-credential endpoint)"
                    );
                }
            }

            if let Some(ref custom_slug) = custom_slug {
                validate_service_slug(custom_slug)?;
            }

            let ws_frame_injections =
                build_ws_frame_injections_body(ws_frame_preset.as_deref(), ws_frame_clear)?;

            // Resolve `--oauth-client-secret` / `--oauth-client-secret-env`
            // to plaintext exactly once, before dispatching so the flag-
            // shape error is reported up front.
            //  - Both supplied  -> reject (ambiguous).
            //  - Neither supplied with `--oauth-client-id` -> reject.
            //  - Env var unset -> reject with a clear message.
            let resolved_oauth_client_secret = match (
                oauth_client_secret.as_deref(),
                oauth_client_secret_env.as_deref(),
            ) {
                (Some(_), Some(_)) => {
                    bail!(
                        "--oauth-client-secret and --oauth-client-secret-env are mutually exclusive"
                    );
                }
                (Some(value), None) => Some(value.to_string()),
                (None, Some(env_var)) => {
                    let raw = std::env::var(env_var)
                        .with_context(|| format!("Environment variable {env_var} not set"))?;
                    // Empty-but-set env vars (`LARK_SECRET=` in the parent
                    // shell) would pass through and surface as a generic
                    // backend ValidationError. Fail at the CLI boundary so
                    // the error message points the user at the offending
                    // env var name.
                    if raw.trim().is_empty() {
                        bail!("Environment variable {env_var} is set but empty");
                    }
                    Some(raw)
                }
                (None, None) => None,
            };
            if oauth_client_id.is_some() && resolved_oauth_client_secret.is_none() {
                bail!(
                    "--oauth-client-id requires --oauth-client-secret or --oauth-client-secret-env"
                );
            }
            if oauth_client_id.is_none() && resolved_oauth_client_secret.is_some() {
                bail!(
                    "--oauth-client-secret / --oauth-client-secret-env requires --oauth-client-id"
                );
            }
            // BYO Custom App credentials are incompatible with `--via-node`.
            // Node-routed services run their OAuth flow on the node itself
            // (`nyxid node credentials setup`); the central CLI's `POST /keys`
            // for a node-routed add mints a `node_managed` placeholder that
            // would discard the BYO fields silently. Reject up front so the
            // user gets a clear error instead of an unusable connection that
            // refresh would later fail to recover.
            if (oauth_client_id.is_some() || copy_oauth_client_from.is_some()) && via_node.is_some()
            {
                bail!(
                    "--oauth-client-id / --copy-oauth-client-from are not supported with \
                     --via-node (node-routed services manage their own Custom App credentials \
                     via `nyxid node credentials setup`)"
                );
            }
            // Device-code providers today are all `credential_mode: "admin"`
            // (codex / ChatGPT) — the backend rejects BYO for them with a
            // generic 400. Fail at the CLI boundary instead so the user
            // sees a more actionable message tied to the flag combination
            // they actually typed.
            if device_code && oauth_client_id.is_some() {
                bail!(
                    "--oauth-client-id / --oauth-client-secret are only used with --oauth \
                     (device-code providers use admin-configured credentials)"
                );
            }
            if copy_oauth_client_from.is_some() && oauth_client_id.is_some() {
                bail!("--copy-oauth-client-from and --oauth-client-id are mutually exclusive");
            }
            if copy_oauth_client_from.is_some() && !oauth {
                bail!("--copy-oauth-client-from is only used with --oauth");
            }

            // OAuth flow
            if oauth {
                return run_oauth_add(
                    &mut api,
                    slug,
                    CatalogAddFlowOptions {
                        custom_slug: custom_slug.as_deref(),
                        via_node: via_node.as_deref(),
                        additional_scopes: &additional_scopes,
                        target_org_id: org.as_deref(),
                        openapi_spec_url: openapi_spec_url.as_deref(),
                        ws_frame_injections: ws_frame_injections.as_ref(),
                        oauth_client_id: oauth_client_id.as_deref(),
                        oauth_client_secret: resolved_oauth_client_secret.as_deref(),
                        copy_oauth_client_from: copy_oauth_client_from.as_deref(),
                    },
                    &auth,
                )
                .await;
            }

            // Device code flow
            if device_code {
                return run_device_code_add(
                    &mut api,
                    slug,
                    CatalogAddFlowOptions {
                        custom_slug: custom_slug.as_deref(),
                        via_node: via_node.as_deref(),
                        additional_scopes: &additional_scopes,
                        target_org_id: org.as_deref(),
                        openapi_spec_url: openapi_spec_url.as_deref(),
                        ws_frame_injections: ws_frame_injections.as_ref(),
                        // Device-code providers today are all `credential_mode:
                        // "admin"` (codex / ChatGPT), so BYO doesn't apply.
                        // We still thread the resolved fields here so a future
                        // BYO device-code provider Just Works without another
                        // patch — the backend already supports the same input
                        // shape on the `device-code/initiate` path.
                        oauth_client_id: oauth_client_id.as_deref(),
                        oauth_client_secret: resolved_oauth_client_secret.as_deref(),
                        copy_oauth_client_from: None,
                    },
                    &auth,
                )
                .await;
            }

            let mut body = serde_json::Map::new();
            // Effective auth method + key name used to generate a
            // context-aware credential prompt (e.g. "Enter app_secret:" for
            // Lark bot body auth instead of a generic "API key" label).
            // Assigned in both the `custom` and catalog branches below.
            let effective_auth_method: String;
            let effective_auth_key_name: String;
            // Token exchange credential field specs from the catalog entry
            // (only populated in the catalog branch for `token_exchange`
            // services). Drives the dynamic multi-field credential prompt.
            let mut catalog_token_exchange_fields: Option<Vec<TokenExchangeField>> = None;

            if custom {
                let label_val = match label {
                    Some(l) => l,
                    None => prompt_line("Label: ", "label")?,
                };
                let endpoint = match endpoint_url {
                    Some(u) => u,
                    None => prompt_line("Endpoint URL: ", "endpoint-url")?,
                };
                let method = match auth_method {
                    Some(m) => m,
                    None => prompt_line_default(
                        "Auth method [bearer/header/query/path/basic/body/bot_bearer/ifttt_webhook/none]: ",
                        "bearer",
                        "auth-method",
                    )?,
                };
                // Default key name depends on method; `body` wants `app_secret`,
                // header wants `X-API-Key`, etc. `bot_bearer` is a fixed
                // `Authorization: Bot <token>` format so we don't prompt.
                let key_name = if requires_auth_key_name_prompt(&method, auth_key_name.is_some()) {
                    match auth_key_name {
                        Some(k) => k,
                        None => {
                            let default_key = default_auth_key_name(&method);
                            let label = if method == "body" {
                                "Body field name: "
                            } else {
                                "Auth key name: "
                            };
                            prompt_line_default(
                                &format!("{label}[{default_key}] "),
                                default_key,
                                "auth-key-name",
                            )?
                        }
                    }
                } else {
                    auth_key_name.unwrap_or_else(|| "Authorization".to_string())
                };

                body.insert("label".into(), Value::String(label_val));
                if let Some(ref custom_slug) = custom_slug {
                    body.insert("slug".into(), Value::String(custom_slug.clone()));
                }
                body.insert("endpoint_url".into(), Value::String(endpoint));
                body.insert("auth_method".into(), Value::String(method.clone()));
                body.insert("auth_key_name".into(), Value::String(key_name.clone()));

                effective_auth_method = method;
                effective_auth_key_name = key_name;
            } else {
                let slug = slug.ok_or_else(|| {
                    anyhow::anyhow!("Provide a catalog slug or use --custom for a custom endpoint")
                })?;
                body.insert("service_slug".into(), Value::String(slug.clone()));
                if let Some(ref custom_slug) = custom_slug {
                    body.insert("slug".into(), Value::String(custom_slug.clone()));
                }

                // Fetch catalog entry to validate slug and pull defaults
                // (name, auth method, auth key name, token_exchange credential
                // fields) so later prompts can adapt to what the service
                // actually expects.
                let catalog_entry = api.get_value(&format!("/catalog/{slug}")).await;
                if (terminal || std::io::stdin().is_terminal())
                    && !oauth
                    && !device_code
                    && oauth_client_id.is_none()
                    && oauth_client_secret.is_none()
                    && oauth_client_secret_env.is_none()
                    && copy_oauth_client_from.is_none()
                    && scopes.is_empty()
                    && openapi_spec_url.is_none()
                    && ws_frame_preset.is_none()
                    && !ws_frame_clear
                    && credential.is_none()
                    && credential_env.is_none()
                    && credential_file.is_none()
                    && via_node.is_none()
                    && endpoint_url.is_none()
                    && auth_method.is_none()
                    && auth_key_name.is_none()
                    && catalog_entry
                        .as_ref()
                        .is_ok_and(|entry| entry["platform_key"]["available"] == true)
                    && prompt_line_default(
                        &catalog_admin::binding_prompt(
                            catalog_entry.as_ref().expect("available catalog entry"),
                        ),
                        "y",
                        "--platform-key",
                    )?
                    .eq_ignore_ascii_case("y")
                {
                    return catalog_admin::connect_platform(
                        &mut api,
                        &slug,
                        label.as_deref(),
                        custom_slug.as_deref(),
                        org.as_deref(),
                        admin_only,
                        auth.output,
                    )
                    .await;
                }
                let (catalog_name, catalog_auth_method, catalog_auth_key_name) =
                    match &catalog_entry {
                        Ok(entry) => {
                            catalog_token_exchange_fields = parse_token_exchange_fields(
                                &entry["token_exchange_credential_fields"],
                            );
                            (
                                entry["name"].as_str().map(|s| s.to_string()),
                                entry["auth_method"].as_str().map(|s| s.to_string()),
                                entry["auth_key_name"].as_str().map(|s| s.to_string()),
                            )
                        }
                        Err(_) => (None, None, None),
                    };

                if catalog_name.is_none() {
                    eprintln!("Service '{slug}' not found in catalog.");
                    eprintln!();
                    eprintln!("Available options:");
                    eprintln!("  nyxid catalog list              # browse available services");
                    eprintln!("  nyxid service add --custom      # add a custom endpoint");
                    eprintln!("  nyxid service add-ssh            # add an SSH service");
                    bail!(
                        "Catalog service '{slug}' not found. Use --custom for a custom endpoint."
                    );
                }

                let lbl = label.unwrap_or_else(|| catalog_name.unwrap_or_else(|| slug.clone()));
                body.insert("label".into(), Value::String(lbl));

                if let Some(url) = endpoint_url {
                    body.insert("endpoint_url".into(), Value::String(url));
                }
                if let Some(ref method) = auth_method {
                    body.insert("auth_method".into(), Value::String(method.clone()));
                }
                if let Some(ref key_name) = auth_key_name {
                    body.insert("auth_key_name".into(), Value::String(key_name.clone()));
                }

                // Effective values: flag override wins, otherwise inherit
                // from the catalog entry we just fetched.
                effective_auth_method = auth_method
                    .clone()
                    .or(catalog_auth_method)
                    .unwrap_or_default();
                effective_auth_key_name = auth_key_name
                    .clone()
                    .or(catalog_auth_key_name)
                    .unwrap_or_default();
            }

            if let Some(ref node) = via_node {
                body.insert("node_id".into(), Value::String(node.clone()));
            }

            // Resolve credential: --credential flag > --credential-env > interactive prompt
            // Skip if routing through a node (credentials live on the node)
            if requires_credential_prompt(&effective_auth_method, body.contains_key("node_id")) {
                let token_exchange_fields = if !custom && effective_auth_method == "token_exchange"
                {
                    catalog_token_exchange_fields.clone()
                } else {
                    None
                };
                let cred_value = if let Some(c) = credential {
                    c
                } else if let Some(env_var) = &credential_env {
                    std::env::var(env_var)
                        .with_context(|| format!("Environment variable {env_var} not set"))?
                } else if let Some(path) = credential_file.as_deref() {
                    read_credential_file(path)?
                } else if let Some(fields) = token_exchange_fields.as_ref() {
                    // Declarative token_exchange services advertise their
                    // credential fields via the catalog. Prompt for each
                    // field in order and compose a JSON object so the
                    // proxy can parse it back out at request time.
                    prompt_token_exchange_credential(fields)?
                } else {
                    let prompt =
                        credential_prompt_label(&effective_auth_method, &effective_auth_key_name);
                    prompt_password(&prompt, "credential")?
                };
                if cred_value.is_empty() {
                    bail!(
                        "Credential is required. Pass --credential, --credential-env, --credential-file, or enter interactively."
                    );
                }
                body.insert("credential".into(), Value::String(cred_value));
            }

            // Org-scoped creation: the caller must be an admin of the target
            // org. The backend enforces this via resolve_owner_access.
            if let Some(ref org_id) = org {
                body.insert("target_org_id".into(), Value::String(org_id.clone()));
            }
            if admin_only {
                body.insert("admin_only".into(), Value::Bool(true));
            }

            // Forward three-state openapi_spec_url verbatim. Backend treats
            // absent as "inherit catalog default", empty string as "opt out",
            // and a non-empty URL as an explicit override.
            if let Some(ref url) = openapi_spec_url {
                body.insert("openapi_spec_url".into(), Value::String(url.clone()));
            }
            if let Some(ref rules) = ws_frame_injections {
                body.insert("ws_frame_injections".into(), rules.clone());
            }

            let result: Value = api.post("/keys", &body).await?;
            print_add_result(&api, &result, auth.output)?;
            if let Some(node_id) = via_node.as_deref() {
                let result_slug = result["slug"]
                    .as_str()
                    .or(result["service_slug"].as_str())
                    .unwrap_or("-");
                eprintln!();
                for line in RciCliHintLines::rci_service_hint_lines(Some(node_id), result_slug) {
                    eprintln!("{line}");
                }
                eprintln!();
                eprintln!("Legacy node-side path (SSH to the node-agent machine):");
                if custom {
                    eprintln!("  nyxid node credentials add ... --service {result_slug}");
                } else {
                    eprintln!("  nyxid node credentials setup --service {result_slug}");
                }
                eprintln!(
                    "  `nyxid node credentials` is node-side only, not available on the user-side CLI."
                );
            }
            Ok(())
        }

        ServiceCommands::AddSsh {
            label,
            host,
            port,
            cert_auth,
            node_key,
            principals,
            ttl,
            via_node,
            org,
            admin_only,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;

            // Accept either a node ID or a node name (from `nyxid node list`).
            let via_node = crate::commands::node::resolve_node_id(&mut api, &via_node)
                .await
                .with_context(|| format!("Could not resolve node '{via_node}'"))?;

            let org = match org {
                Some(raw) => Some(
                    resolve_org_id(&mut api, &raw)
                        .await
                        .with_context(|| format!("Could not resolve org '{raw}'"))?,
                ),
                None => None,
            };

            let principals_str = principals.as_deref().unwrap_or("");
            let principal_list: Vec<&str> = principals_str
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();

            let body = build_add_ssh_body(AddSshBody {
                label: &label,
                host: &host,
                port,
                cert_auth,
                ssh_auth_mode: if node_key {
                    "node_key"
                } else if cert_auth {
                    "cert"
                } else {
                    "proxy_only"
                },
                principals: principals_str,
                ttl,
                via_node: &via_node,
                target_org_id: org.as_deref(),
                admin_only,
            });

            let result: Value = api.post("/keys", &body).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    let slug = result["slug"]
                        .as_str()
                        .or(result["service_slug"].as_str())
                        .unwrap_or("-");
                    let svc_id = result["id"]
                        .as_str()
                        .or(result["_id"].as_str())
                        .unwrap_or("-");

                    eprintln!("SSH service added!");
                    eprintln!();
                    eprintln!("Slug:       {slug}");
                    eprintln!("ID:         {svc_id}");
                    eprintln!("Host:       {host}:{port}");
                    eprintln!("Node:       {via_node}");
                    if let Some(ref org_id) = org {
                        eprintln!("Org:        {org_id}");
                    }
                    if admin_only {
                        eprintln!("Access:     Admin only");
                    }
                    if node_key {
                        eprintln!();
                        eprintln!("SSH node-key setup:");
                        eprintln!(
                            "  nyxid node ssh-credentials add --service {slug} --principal {} \\",
                            principal_list.first().unwrap_or(&"ubuntu")
                        );
                        eprintln!("    --key-file ~/.ssh/id_ed25519 --host {host} --port {port}");
                    } else if cert_auth {
                        eprintln!();
                        eprintln!("SSH Setup Instructions:");
                        eprintln!("  1. Download the CA public key:");
                        eprintln!("     nyxid ssh issue-cert --service-id {svc_id} \\");
                        eprintln!("       --public-key-file ~/.ssh/id_ed25519.pub \\");
                        eprintln!(
                            "       --principal {} \\",
                            principal_list.first().unwrap_or(&"ubuntu")
                        );
                        eprintln!("       --certificate-file ~/.ssh/id_ed25519-cert.pub \\");
                        eprintln!("       --ca-public-key-file /tmp/nyxid_ca.pub");
                        eprintln!();
                        eprintln!("  2. On the target server, add to /etc/ssh/sshd_config:");
                        eprintln!("     TrustedUserCAKeys /etc/ssh/nyxid_ca.pub");
                        eprintln!();
                        eprintln!("  3. Copy the CA public key to the server:");
                        eprintln!("     scp /tmp/nyxid_ca.pub {host}:/etc/ssh/nyxid_ca.pub");
                        eprintln!();
                        eprintln!("  4. Restart sshd on the target server");
                    }
                }
            }
            Ok(())
        }

        ServiceCommands::ConvertSsh {
            slug,
            to_node_key,
            to_cert,
            to_proxy_only,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let mode = match (to_node_key, to_cert, to_proxy_only) {
                (true, false, false) => "node_key",
                (false, true, false) => "cert",
                (false, false, true) => "proxy_only",
                _ => bail!("Specify exactly one of --to-node-key, --to-cert, or --to-proxy-only"),
            };
            let (service_id, service_slug, principal_hint, host, port) =
                resolve_user_service_for_ssh_mode(&mut api, &slug).await?;
            let body = serde_json::json!({ "mode": mode });
            let result: Value = api
                .patch(&format!("/user-services/{service_id}/ssh-auth-mode"), &body)
                .await?;

            match auth.output {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&result)?),
                OutputFormat::Table => {
                    eprintln!("SSH auth mode updated.");
                    eprintln!("Service: {service_slug}");
                    eprintln!("Mode:    {mode}");
                    match mode {
                        "node_key" => {
                            eprintln!();
                            eprintln!("Next step on the node:");
                            eprintln!(
                                "  nyxid node ssh-credentials add --service {service_slug} --principal {} \\",
                                principal_hint.as_deref().unwrap_or("<principal>")
                            );
                            eprintln!(
                                "    --key-file ~/.ssh/id_ed25519 --host {} --port {}",
                                host.as_deref().unwrap_or("<host>"),
                                port.unwrap_or(22)
                            );
                        }
                        "cert" | "proxy_only" => {
                            eprintln!();
                            eprintln!("Node-local SSH keys for this service are now stale.");
                            eprintln!("Prune them on the node with:");
                            eprintln!("  nyxid node ssh-credentials prune --stale");
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        }

        ServiceCommands::List { auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let resp: Value = api.get("/keys").await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&resp)?);
                }
                OutputFormat::Table => {
                    let items = resp.get("keys").and_then(|v| v.as_array());
                    if let Some(items) = items {
                        if items.is_empty() {
                            eprintln!("No services configured.");
                            eprintln!(
                                "Use `nyxid service add <slug>` or `nyxid catalog list` to get started."
                            );
                            return Ok(());
                        }

                        let mut table = Table::new();
                        table.load_preset(UTF8_FULL_CONDENSED);
                        table.set_header([
                            "ID", "Slug", "Label", "Endpoint", "Status", "Access", "Node", "Key",
                            "Pref",
                        ]);

                        for svc in items {
                            let id = svc["id"].as_str().or(svc["_id"].as_str()).unwrap_or("-");
                            let slug = svc["slug"]
                                .as_str()
                                .or(svc["service_slug"].as_str())
                                .unwrap_or("-");
                            let label = svc["label"].as_str().unwrap_or("-");
                            let endpoint = display_endpoint(svc, "endpoint_url", None);
                            let status = display_status(svc);
                            let access = display_access_policy(svc);
                            let node = svc["node_id"].as_str().unwrap_or("--");
                            let preference = display_preference(svc);
                            table.add_row([
                                id,
                                slug,
                                label,
                                endpoint,
                                status,
                                access,
                                node,
                                credential_binding(svc),
                                preference.as_str(),
                            ]);
                        }
                        eprintln!("{table}");
                        for line in format_node_managed_list_hint_lines(items) {
                            eprintln!("{line}");
                        }
                    }
                }
            }
            Ok(())
        }

        ServiceCommands::Show {
            id,
            catalog_admin,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let svc: Value = if catalog_admin {
                catalog_admin::fetch_catalog_service(&mut api, &id).await?
            } else {
                api.get(&format!("/keys/{id}")).await?
            };

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&svc)?);
                }
                OutputFormat::Table => {
                    if catalog_admin {
                        eprintln!(
                            "Platform key: {}",
                            catalog_admin::platform_config_label(&svc)
                        );
                    }
                    let name = svc["label"]
                        .as_str()
                        .or(svc["name"].as_str())
                        .unwrap_or("-");
                    let slug = svc["slug"]
                        .as_str()
                        .or(svc["service_slug"].as_str())
                        .unwrap_or("-");
                    let svc_id = svc["id"].as_str().or(svc["_id"].as_str()).unwrap_or(&id);
                    let status = if svc["node_id"].is_string() {
                        match svc["node_status"].as_str() {
                            Some("unknown") => "node_deleted",
                            Some("inaccessible") => "inaccessible",
                            Some("offline") => "offline",
                            Some("draining") => "draining",
                            Some("online") => svc["status"].as_str().unwrap_or("active"),
                            _ => svc["status"].as_str().unwrap_or("active"),
                        }
                    } else {
                        svc["status"].as_str().unwrap_or("active")
                    };
                    let endpoint = display_endpoint(&svc, "endpoint_url", None);
                    let auth_method = svc["auth_method"].as_str().unwrap_or("-");
                    let auth_key = svc["auth_key_name"].as_str().unwrap_or("-");
                    let node = svc["node_id"].as_str().unwrap_or("-- (direct)");
                    let svc_type = svc["service_type"].as_str().unwrap_or("http");
                    let is_active = svc["is_active"].as_bool().unwrap_or(true);

                    eprintln!("Service: {name} ({slug})");
                    eprintln!("ID:         {svc_id}");
                    eprintln!("Type:       {svc_type}");
                    eprintln!("Status:     {status}");
                    eprintln!("Active:     {is_active}");
                    eprintln!("Access:     {}", display_access_policy(&svc));
                    eprintln!();
                    eprintln!("Endpoint:   {endpoint}");
                    eprintln!("Auth:       {auth_method} / {auth_key}");
                    eprintln!("Key:        {}", credential_binding(&svc));
                    eprintln!("Node:       {node}");
                    let credential_type = svc["credential_type"].as_str().unwrap_or("direct");
                    let node_id = svc["node_id"].as_str();
                    for line in format_credential_lines(credential_type, node_id, slug) {
                        eprintln!("{line}");
                    }

                    if svc["node_id"].is_string() {
                        match svc["node_status"].as_str() {
                            Some("unknown") => {
                                eprintln!(
                                    "WARNING: Bound node {node} was not found on the server. The binding is broken."
                                );
                                eprintln!(
                                    "         Use `nyxid service route` to re-bind this service to a valid node."
                                );
                            }
                            Some("inaccessible") => {
                                eprintln!(
                                    "HINT: Binding points at a node you do not have permission to introspect."
                                );
                                eprintln!(
                                    "      The proxy connection may still function normally."
                                );
                            }
                            Some("offline") => {
                                eprintln!(
                                    "WARNING: Bound node {node} is offline or has a stale heartbeat."
                                );
                                eprintln!(
                                    "         Use `nyxid service route` to re-bind this service to an online node."
                                );
                            }
                            Some("draining") => {
                                eprintln!("WARNING: Bound node {node} is draining.");
                                eprintln!(
                                    "         Use `nyxid service route` to re-bind this service to an online node."
                                );
                            }
                            _ => {}
                        }
                    }

                    if let Some(spec) = svc["openapi_spec_url"].as_str() {
                        eprintln!("OpenAPI:    {spec}");
                    }

                    // SSH-specific fields
                    if svc_type == "ssh" {
                        let ssh_host = svc["ssh_host"].as_str().unwrap_or("-");
                        let ssh_port = svc["ssh_port"].as_u64().unwrap_or(22);
                        let cert_auth = svc["ssh_ca_public_key"].is_string();
                        let ttl = svc["ssh_certificate_ttl_minutes"].as_u64().unwrap_or(30);
                        let principals = svc["ssh_allowed_principals"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_else(|| "-".to_string());

                        eprintln!();
                        eprintln!("SSH Host:       {ssh_host}:{ssh_port}");
                        eprintln!("Cert Auth:      {cert_auth}");
                        eprintln!("Principals:     {principals}");
                        eprintln!("Cert TTL:       {ttl} min");
                    }

                    eprintln!();
                    eprintln!("Proxy URL:  {}/api/v1/proxy/s/{slug}/", api.base_url_root());
                    print_permission_block(&svc);
                }
            }
            Ok(())
        }

        ServiceCommands::Scopes {
            id,
            set_scopes,
            no_wait,
            auth,
        } => {
            // Resolve the existing connection (by id or slug) and confirm it's
            // a manageable OAuth connection before launching the wizard.
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let svc: Value = match api.get_value(&format!("/keys/{id}")).await {
                Ok(v) => v,
                Err(_) => {
                    let resp: Value = api.get("/keys").await?;
                    resp.get("keys")
                        .and_then(|v| v.as_array())
                        .and_then(|items| {
                            items.iter().find(|item| {
                                item.get("id").and_then(|v| v.as_str()) == Some(id.as_str())
                                    || item.get("slug").and_then(|v| v.as_str())
                                        == Some(id.as_str())
                            })
                        })
                        .cloned()
                        .with_context(|| format!("Could not find connection '{id}'"))?
                }
            };

            let key_id = svc
                .get("id")
                .or_else(|| svc.get("_id"))
                .and_then(|v| v.as_str())
                .with_context(|| format!("Connection '{id}' response did not include an id"))?
                .to_string();
            let slug = svc
                .get("slug")
                .or_else(|| svc.get("service_slug"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let label = svc
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let credential_type = svc
                .get("credential_type")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let status = svc
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or_default();

            if credential_type != "oauth2" {
                anyhow::bail!(
                    "'{id}' is not an OAuth connection (credential type: {credential_type}). \
                     Scope management is only available for OAuth services."
                );
            }
            if status != "active" {
                anyhow::bail!(
                    "Connection '{id}' is {status}, not active. Reconnect it first \
                     (the dashboard's Reconnect button), then manage its scopes."
                );
            }

            // Normalize --set inputs the same way `service add --scope` does:
            // split each entry on comma/whitespace and dedupe. An empty result
            // (flag not passed) leaves the picker seeded from the current grant.
            let mut seen = std::collections::HashSet::new();
            let desired: Vec<String> = set_scopes
                .iter()
                .flat_map(|raw| {
                    raw.split(|c: char| c == ',' || c.is_whitespace())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .filter(|s| seen.insert(s.clone()))
                .collect();

            let prefill = crate::wizard::WizardPrefill {
                slug,
                label,
                reconnect_key_id: Some(key_id),
                scope_override: if desired.is_empty() {
                    None
                } else {
                    Some(desired)
                },
                ..Default::default()
            };
            return crate::wizard::run_ai_key_wizard(&auth, prefill, no_wait).await;
        }

        ServiceCommands::Delete {
            id,
            yes,
            cascade_grant,
            keep_upstream,
            auth,
        } => {
            if !yes {
                eprint!("Delete service {id}? [y/N] ");
                std::io::stderr().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !answer.trim().eq_ignore_ascii_case("y") {
                    eprintln!("Cancelled.");
                    return Ok(());
                }
            }

            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let path = crate::commands::grant_cascade::append_revocation_query(
                format!("/keys/{id}"),
                cascade_grant,
                keep_upstream,
            );
            if let Err(error) = api.delete_empty(&path).await {
                crate::commands::grant_cascade::report_if_confirmation_required(
                    &error,
                    auth.output,
                );
                return Err(error);
            }
            match auth.output {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({ "ok": true }))?
                ),
                OutputFormat::Table => eprintln!("Service deleted."),
            }
            Ok(())
        }

        ServiceCommands::Update {
            catalog,
            use_platform_key,
            use_own_key,
            credential_env,
            id,
            label,
            endpoint_url,
            openapi_spec_url,
            recommended_skill,
            clear_recommended_skills,
            node_id,
            no_node,
            active,
            inactive,
            admin_only,
            member_access,
            identity_propagation_mode,
            identity_jwt_audience,
            identity_token_issuer,
            clear_identity_token_issuer,
            forward_access_token,
            inject_delegation_token,
            delegation_token_scope,
            default_header,
            clear_default_headers,
            ws_frame_preset,
            ws_frame_clear,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;

            if catalog.is_requested()
                || identity_token_issuer.is_some()
                || clear_identity_token_issuer
            {
                if use_platform_key
                    || use_own_key
                    || node_id.is_some()
                    || no_node
                    || admin_only
                    || member_access
                    || identity_propagation_mode.is_some()
                    || identity_jwt_audience.is_some()
                    || forward_access_token.is_some()
                    || inject_delegation_token.is_some()
                    || delegation_token_scope.is_some()
                {
                    bail!("Catalog administration cannot be combined with connection options");
                }
                let current = catalog_admin::fetch_catalog_service(&mut api, &id).await?;
                let id = current["id"].as_str().unwrap_or(&id);
                let mut body = serde_json::json!({});
                if clear_identity_token_issuer {
                    body["identity_token_issuer"] = Value::Null;
                } else if let Some(issuer) = identity_token_issuer {
                    body["identity_token_issuer"] = Value::String(issuer);
                }
                if let Some(value) = label {
                    body["name"] = value.into();
                }
                if let Some(value) = endpoint_url {
                    body["base_url"] = value.into();
                }
                if let Some(value) = openapi_spec_url {
                    body["openapi_spec_url"] = value.into();
                }
                if active || inactive {
                    body["is_active"] = active.into();
                }
                if let Some(secret) = catalog_admin::credential_from_env(credential_env.as_deref())?
                {
                    body["credential"] = secret.into();
                }
                catalog.apply_update(&mut api, &current, &mut body).await?;
                let result: Value = api
                    .put(&format!("/services/{id}"), &body)
                    .await
                    .map_err(catalog_admin::catalog_error)?;
                catalog_admin::print_result(&result, auth.output)?;
                return Ok(());
            }

            let mut body = serde_json::Map::new();
            if use_platform_key || use_own_key {
                body.insert("use_platform_key".into(), Value::Bool(use_platform_key));
            }
            if let Some(secret) = catalog_admin::credential_from_env(credential_env.as_deref())? {
                body.insert("credential".into(), Value::String(secret));
            }
            let mut user_service_body = serde_json::Map::new();
            let ws_frame_injections =
                build_ws_frame_injections_body(ws_frame_preset.as_deref(), ws_frame_clear)?;

            if let Some(l) = label {
                body.insert("label".into(), Value::String(l));
            }
            if let Some(url) = endpoint_url {
                body.insert("endpoint_url".into(), Value::String(url));
            }
            // Three-state recommended_skills: absent = leave, [] = clear,
            // non-empty = replace.
            if clear_recommended_skills {
                body.insert("recommended_skills".into(), Value::Array(Vec::new()));
            } else if !recommended_skill.is_empty() {
                body.insert(
                    "recommended_skills".into(),
                    Value::Array(
                        recommended_skill
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                );
            }
            // PUT /keys/{id} treats empty string as "clear" for openapi_spec_url.
            if let Some(url) = openapi_spec_url {
                body.insert("openapi_spec_url".into(), Value::String(url));
            }
            if no_node {
                body.insert("node_id".into(), Value::String(String::new()));
            } else if let Some(nid) = node_id {
                // Accept either a node ID or a node name (from `nyxid node list`).
                let resolved = crate::commands::node::resolve_node_id(&mut api, &nid)
                    .await
                    .with_context(|| format!("Could not resolve node '{nid}'"))?;
                body.insert("node_id".into(), Value::String(resolved));
            }
            if active {
                body.insert("is_active".into(), Value::Bool(true));
            } else if inactive {
                body.insert("is_active".into(), Value::Bool(false));
            }
            if admin_only {
                body.insert("admin_only".into(), Value::Bool(true));
            } else if member_access {
                body.insert("admin_only".into(), Value::Bool(false));
            }
            if let Some(value) = identity_propagation_mode {
                user_service_body.insert("identity_propagation_mode".into(), Value::String(value));
            }
            if let Some(value) = identity_jwt_audience {
                user_service_body.insert("identity_jwt_audience".into(), Value::String(value));
            }
            if let Some(value) = forward_access_token {
                user_service_body.insert("forward_access_token".into(), Value::Bool(value));
            }
            if let Some(value) = inject_delegation_token {
                user_service_body.insert("inject_delegation_token".into(), Value::Bool(value));
            }
            if let Some(value) = delegation_token_scope {
                user_service_body.insert("delegation_token_scope".into(), Value::String(value));
            }

            // NyxID#356: default_request_headers.
            //   --clear-default-headers     -> null (clears)
            //   any --default-header flags  -> replace with parsed list
            //   neither                     -> field omitted (no change)
            if clear_default_headers {
                body.insert("default_request_headers".into(), Value::Null);
            } else if !default_header.is_empty() {
                let parsed = parse_default_headers(&default_header)?;
                body.insert(
                    "default_request_headers".into(),
                    serde_json::to_value(parsed)?,
                );
            }

            if let Some(rules) = ws_frame_injections {
                user_service_body
                    .insert("ws_frame_injections".into(), serde_json::to_value(rules)?);
            }

            let has_user_service_update = !user_service_body.is_empty();
            let mut result: Value = if body.is_empty() && has_user_service_update {
                api.get(&format!("/keys/{id}")).await?
            } else {
                api.put(&format!("/keys/{id}"), &Value::Object(body))
                    .await?
            };

            if has_user_service_update {
                let service_id = result["id"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("Could not resolve user_service_id"))?
                    .to_string();
                let _: Value = api
                    .put(
                        &format!("/user-services/{service_id}"),
                        &Value::Object(user_service_body),
                    )
                    .await?;
                result = api.get(&format!("/keys/{id}")).await?;
            }

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    eprintln!("Service updated.");
                    print_permission_block(&result);
                }
            }
            Ok(())
        }

        ServiceCommands::RotateCredential {
            id,
            credential_env,
            credential,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;

            // Fetch service to get the external api_key_id
            let svc: Value = api.get(&format!("/keys/{id}")).await?;
            let api_key_id = svc["api_key_id"]
                .as_str()
                .or(svc["external_key_id"].as_str())
                .ok_or_else(|| anyhow::anyhow!("No external credential found for this service"))?;
            if svc["credential_type"].as_str() == Some("node_managed") {
                bail!("This service is node-managed. Update the credential on the node instead.");
            }

            let credential = if let Some(c) = credential {
                c
            } else if let Some(env_var) = &credential_env {
                std::env::var(env_var)
                    .with_context(|| format!("Environment variable {env_var} not set"))?
            } else {
                prompt_password("New credential: ", "credential")?
            };
            if credential.is_empty() {
                bail!("Credential is required");
            }

            let body = serde_json::json!({ "credential": credential });
            let _: Value = api
                .put(&format!("/api-keys/external/{api_key_id}"), &body)
                .await?;

            eprintln!("Credential rotated for service {id}.");
            Ok(())
        }

        ServiceCommands::Route {
            id,
            node,
            direct,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;

            // Accept either a node ID or a node name (from `nyxid node list`).
            let node = match node {
                Some(raw) => Some(
                    crate::commands::node::resolve_node_id(&mut api, &raw)
                        .await
                        .with_context(|| format!("Could not resolve node '{raw}'"))?,
                ),
                None => None,
            };

            let svc: Value = api.get(&format!("/keys/{id}")).await?;
            let service_id = svc["user_service_id"]
                .as_str()
                .or(svc["id"].as_str())
                .or(svc["_id"].as_str())
                .ok_or_else(|| anyhow::anyhow!("Could not resolve user_service_id"))?;

            let body = build_route_body(direct, node.as_deref())?;
            let _: Value = api
                .put(&format!("/user-services/{service_id}"), &body)
                .await?;

            if direct {
                eprintln!("Service {id} set to direct routing.");
            } else {
                eprintln!("Service {id} routed through node.");
            }
            Ok(())
        }

        ServiceCommands::Credentials {
            slug,
            client_id_env,
            client_id,
            client_secret_env,
            client_secret,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;

            // Fetch catalog entry to get provider_id
            let catalog: Value = api.get(&format!("/catalog/{slug}")).await?;
            let provider_id = catalog["provider_config_id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Could not find provider_id for slug: {slug}"))?;

            let client_id = if let Some(c) = client_id {
                c
            } else if let Some(env_var) = &client_id_env {
                std::env::var(env_var)
                    .with_context(|| format!("Environment variable {env_var} not set"))?
            } else {
                let mut input = String::new();
                eprint!("OAuth client ID: ");
                std::io::stderr().flush()?;
                std::io::stdin().read_line(&mut input)?;
                input.trim().to_string()
            };
            if client_id.is_empty() {
                bail!("Client ID is required");
            }

            let client_secret = if let Some(c) = client_secret {
                c
            } else if let Some(env_var) = &client_secret_env {
                std::env::var(env_var)
                    .with_context(|| format!("Environment variable {env_var} not set"))?
            } else {
                prompt_password("OAuth client secret: ", "client-secret")?
            };
            if client_secret.is_empty() {
                bail!("Client secret is required");
            }

            let body = serde_json::json!({
                "client_id": client_id,
                "client_secret": client_secret,
            });

            let result: Value = api
                .put(&format!("/providers/{provider_id}/credentials"), &body)
                .await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    eprintln!("OAuth credentials set for {slug}.");
                }
            }
            Ok(())
        }
    }
}

// ---- OAuth add flow (I21) ----

async fn run_oauth_add(
    api: &mut ApiClient,
    slug: Option<String>,
    options: CatalogAddFlowOptions<'_>,
    auth: &crate::cli::AuthArgs,
) -> Result<()> {
    let slug = slug.ok_or_else(|| anyhow::anyhow!("Catalog slug is required for --oauth"))?;

    // Fetch catalog to get provider info and create a placeholder unified key first.
    let catalog: Value = api.get(&format!("/catalog/{slug}")).await?;
    let label = catalog["name"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| slug.clone());

    let mut key_body = serde_json::Map::new();
    key_body.insert("service_slug".into(), Value::String(slug.clone()));
    key_body.insert("label".into(), Value::String(label));
    if let Some(custom_slug) = options.custom_slug {
        key_body.insert("slug".into(), Value::String(custom_slug.to_string()));
    }
    if let Some(node_id) = options.via_node {
        key_body.insert("node_id".into(), Value::String(node_id.to_string()));
    }
    if let Some(org_id) = options.target_org_id {
        key_body.insert("target_org_id".into(), Value::String(org_id.to_string()));
    }
    // Forward the three-state spec URL as-is: `None` omits the field so the
    // catalog default applies; `Some("")` opts out; `Some(url)` overrides.
    if let Some(url) = options.openapi_spec_url {
        key_body.insert("openapi_spec_url".into(), Value::String(url.to_string()));
    }
    if let Some(rules) = options.ws_frame_injections {
        key_body.insert("ws_frame_injections".into(), rules.clone());
    }
    // Multi-connection BYO: include the user-supplied Custom App
    // credentials so the new `UserApiKey` carries its own encrypted
    // copy. The dispatch layer guarantees both halves are present or
    // neither — see the validation block in `run` above.
    if let (Some(client_id), Some(client_secret)) =
        (options.oauth_client_id, options.oauth_client_secret)
    {
        key_body.insert(
            "oauth_client_id".into(),
            Value::String(client_id.to_string()),
        );
        key_body.insert(
            "oauth_client_secret".into(),
            Value::String(client_secret.to_string()),
        );
    } else if let Some(source) = options.copy_oauth_client_from {
        // The backend expects a `user_api_keys._id`. The CLI flag
        // advertises KEY_ID_OR_SLUG for ergonomics. If the value
        // looks like a UUID we pass it through; otherwise we resolve
        // the slug to its api_key_id via GET /keys.
        let api_key_id = if uuid::Uuid::try_parse(source).is_ok() {
            source.to_string()
        } else {
            let keys_resp: Value = api.get("/keys").await?;
            let keys = keys_resp["keys"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("Unexpected /keys response shape"))?;
            let matched = keys
                .iter()
                .find(|k| {
                    k["slug"].as_str() == Some(source) && k["status"].as_str() == Some("active")
                })
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "No active service with slug '{source}' found for --copy-oauth-client-from"
                    )
                })?;
            matched["api_key_id"]
                .as_str()
                .ok_or_else(|| {
                    anyhow::anyhow!("Service '{source}' has no api_key_id (no credential attached)")
                })?
                .to_string()
        };
        key_body.insert("copy_oauth_client_from".into(), Value::String(api_key_id));
    }
    let key_result: Value = api.post("/keys", &Value::Object(key_body)).await?;
    let key_id = key_result["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Created key response did not include an id"))?;

    if options.via_node.is_some() {
        // For node-routed services the OAuth flow runs on the node itself, so
        // we can't kick off the browser here. Print a copy-paste friendly
        // next-step command that includes any --scope values the caller
        // passed, so the node-side `credentials setup` picks up the same
        // extra scopes (see `cli/src/node/agent.rs::cmd_credentials_setup`).
        print_add_result(api, &key_result, auth.output)?;
        eprintln!();
        for line in RciCliHintLines::rci_service_hint_lines(options.via_node, &slug) {
            eprintln!("{line}");
        }
        eprintln!();
        eprintln!("Legacy node-side OAuth setup (SSH to the node-agent machine):");
        let scope_suffix = format_scope_suffix(options.additional_scopes);
        eprintln!("  nyxid node credentials setup --service {slug}{scope_suffix}");
        eprintln!(
            "  `nyxid node credentials` is node-side only, not available on the user-side CLI."
        );
        return Ok(());
    }

    let provider_id = catalog["provider_config_id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("No provider found for slug: {slug}"))?;
    let initiate_path = oauth_initiate_path(
        provider_id,
        key_id,
        options.additional_scopes,
        options.target_org_id,
    );
    let initiate: Value = api.get(&initiate_path).await?;
    let authorization_url = initiate["authorization_url"].as_str().ok_or_else(|| {
        anyhow::anyhow!("OAuth initiate response did not include authorization_url")
    })?;

    eprintln!("Opening browser for OAuth authorization...");
    eprintln!();
    eprintln!("If the browser does not open, visit:");
    eprintln!("  {authorization_url}");
    eprintln!();

    let _ = crate::browser::open_browser(authorization_url);

    let final_key = wait_for_authorized_key(api, key_id).await?;
    print_add_result(api, &final_key, auth.output)?;

    Ok(())
}

/// Builds the OAuth initiate request for a CLI-created placeholder.
///
/// `flow=wz` sends the provider callback to NyxID's standalone completion
/// page, as a connect link's return page is, instead of the web app.
/// `redirect_path` stays as the destination for servers that predate it.
fn oauth_initiate_path(
    provider_id: &str,
    key_id: &str,
    additional_scopes: &[String],
    target_org_id: Option<&str>,
) -> String {
    let redirect_path = format!("/keys/{key_id}");
    let mut initiate_path = format!(
        "/providers/{provider_id}/connect/oauth?redirect_path={}&flow=wz",
        urlencoding::encode(&redirect_path)
    );
    // Multi-connection: thread the placeholder's id into the initiate
    // URL so the backend's OAuth-state insert reads its `connection_id`
    // (off the placeholder's `UserApiKey`) and stamps it onto the new
    // `OAuthState`. The eventual callback then writes the tokens
    // straight onto THIS `UserApiKey` instead of taking the legacy
    // `user_provider_tokens` path. Omitting this leaves the placeholder
    // stuck in `pending_auth` while the token aliases onto the legacy
    // single-tenant row — the exact silent-failure mode the
    // multi-connection branch is meant to prevent.
    initiate_path.push_str(&format!("&key_id={}", urlencoding::encode(key_id)));
    if !additional_scopes.is_empty() {
        initiate_path.push_str(&format!(
            "&scope={}",
            urlencoding::encode(&additional_scopes.join(","))
        ));
    }
    // Org-targeted OAuth: the provider token must be stored under the org's
    // user_id so `sync_provider_token_to_api_keys` picks up the placeholder
    // UserApiKey we just created under the same org id. Without this query
    // param, the token would land on the admin's personal scope and the
    // org-owned UserApiKey would stay pending_auth forever.
    if let Some(org_id) = target_org_id {
        initiate_path.push_str(&format!("&target_org_id={}", urlencoding::encode(org_id)));
    }
    initiate_path
}

// ---- Device code add flow (I22) ----

fn parse_device_code_deadline(initiate: &Value) -> std::time::Instant {
    use chrono::DateTime;

    // Test hook: clamp the client-side deadline so QA can exercise the
    // expiry → renew-prompt / non-TTY-bail paths in seconds instead of
    // waiting ~15 min for a real provider expiry. No effect when unset;
    // production code never reads it. NyxID#706 verification.
    if let Ok(s) = std::env::var("NYXID_DEVICE_CODE_DEADLINE_SECS")
        && let Ok(secs) = s.parse::<u64>()
    {
        return std::time::Instant::now() + std::time::Duration::from_secs(secs);
    }

    if let Some(s) = initiate["expires_at"].as_str()
        && let Ok(at) = DateTime::parse_from_rfc3339(s)
    {
        let secs = (at.timestamp() - chrono::Utc::now().timestamp()).max(0) as u64;
        return std::time::Instant::now() + std::time::Duration::from_secs(secs);
    }

    if let Some(secs) = initiate["expires_in"]
        .as_u64()
        .or_else(|| initiate["expires_in"].as_str().and_then(|s| s.parse().ok()))
    {
        return std::time::Instant::now() + std::time::Duration::from_secs(secs);
    }

    std::time::Instant::now() + std::time::Duration::from_secs(15 * 60)
}

/// Single in-flight device-code session. A new one is minted on every renewal
/// so the user always sees a fresh `user_code` + deadline.
struct DeviceCodeSession {
    state: String,
    deadline: std::time::Instant,
    interval: u64,
    user_code: String,
    verification_uri: String,
}

/// Terminal outcome of one round of polling. The caller decides whether to
/// renew (Expired in TTY mode) or bail (everything else).
enum PollOutcome {
    Authorized,
    Expired,
    Denied,
}

async fn run_device_code_add(
    api: &mut ApiClient,
    slug: Option<String>,
    options: CatalogAddFlowOptions<'_>,
    auth: &crate::cli::AuthArgs,
) -> Result<()> {
    let slug = slug.ok_or_else(|| anyhow::anyhow!("Catalog slug is required for --device-code"))?;

    // Fetch catalog to get provider info and create a placeholder unified key first.
    let catalog: Value = api.get(&format!("/catalog/{slug}")).await?;
    let label = catalog["name"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| slug.clone());
    let mut key_body = serde_json::Map::new();
    key_body.insert("service_slug".into(), Value::String(slug.clone()));
    key_body.insert("label".into(), Value::String(label));
    if let Some(custom_slug) = options.custom_slug {
        key_body.insert("slug".into(), Value::String(custom_slug.to_string()));
    }
    if let Some(node_id) = options.via_node {
        key_body.insert("node_id".into(), Value::String(node_id.to_string()));
    }
    if let Some(org_id) = options.target_org_id {
        key_body.insert("target_org_id".into(), Value::String(org_id.to_string()));
    }
    if let Some(url) = options.openapi_spec_url {
        key_body.insert("openapi_spec_url".into(), Value::String(url.to_string()));
    }
    if let Some(rules) = options.ws_frame_injections {
        key_body.insert("ws_frame_injections".into(), rules.clone());
    }
    // Multi-connection BYO: see `run_oauth_add` for the rationale.
    // No device-code provider today uses BYO (codex is provider-owned),
    // but we forward the inputs so a future BYO device-code provider
    // works without an additional patch.
    if let (Some(client_id), Some(client_secret)) =
        (options.oauth_client_id, options.oauth_client_secret)
    {
        key_body.insert(
            "oauth_client_id".into(),
            Value::String(client_id.to_string()),
        );
        key_body.insert(
            "oauth_client_secret".into(),
            Value::String(client_secret.to_string()),
        );
    }
    let key_result: Value = api.post("/keys", &Value::Object(key_body)).await?;
    let key_id: String = key_result["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Created key response did not include an id"))?
        .to_string();

    if options.via_node.is_some() {
        print_add_result(api, &key_result, auth.output)?;
        eprintln!();
        for line in RciCliHintLines::rci_service_hint_lines(options.via_node, &slug) {
            eprintln!("{line}");
        }
        eprintln!();
        eprintln!("Legacy node-side device-code setup (SSH to the node-agent machine):");
        let scope_suffix = format_scope_suffix(options.additional_scopes);
        eprintln!("  nyxid node credentials setup --service {slug}{scope_suffix}");
        eprintln!(
            "  `nyxid node credentials` is node-side only, not available on the user-side CLI."
        );
        return Ok(());
    }

    let provider_id: String = catalog["provider_config_id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("No provider found for slug: {slug}"))?
        .to_string();

    // Race the device-code flow against SIGINT so a ctrl+C while the user is
    // staring at an unredeemed code (or just gave up) routes through the
    // single cleanup path below instead of orphaning the `pending_auth`
    // placeholder (NyxID#706).
    let flow_outcome = tokio::select! {
        biased;
        _ = tokio::signal::ctrl_c() => {
            clear_status_line(std::io::stderr().is_terminal());
            eprintln!("Cancelled. Cleaning up...");
            Err(anyhow::anyhow!("Device code authorization cancelled"))
        }
        r = run_device_code_flow(
            api,
            &provider_id,
            &key_id,
            options.additional_scopes,
            options.target_org_id,
        ) => r,
    };

    match flow_outcome {
        Ok(()) => {
            eprintln!("Authorization successful!");
            eprintln!();
            let key_result: Value = api.get(&format!("/keys/{key_id}")).await?;
            match auth.output {
                crate::cli::OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&key_result)?);
                }
                crate::cli::OutputFormat::Table => {
                    print_add_result(api, &key_result, auth.output)?;
                }
            }
            Ok(())
        }
        Err(e) => {
            cleanup_pending_key(api, &key_id).await;
            Err(e)
        }
    }
}

/// Drives one or more device-code sessions until the user either authorizes,
/// is denied, declines renewal, or runs out of attempts. The placeholder
/// `UserApiKey` is reused across renewals — only the `OAuthState` is fresh
/// each iteration.
async fn run_device_code_flow(
    api: &mut ApiClient,
    provider_id: &str,
    key_id: &str,
    additional_scopes: &[String],
    target_org_id: Option<&str>,
) -> Result<()> {
    let is_tty = std::io::stderr().is_terminal();
    let mut iteration = 0_u8;

    loop {
        let session =
            issue_device_code(api, provider_id, key_id, additional_scopes, target_org_id).await?;

        if iteration == 0 {
            eprintln!("Device Code Authorization");
        } else {
            eprintln!();
            eprintln!("Requesting a new device code...");
        }
        iteration = iteration.saturating_add(1);
        eprintln!();
        eprintln!("  Code: {}", session.user_code);
        eprintln!("  URL:  {}", session.verification_uri);
        eprintln!();
        eprintln!("Enter the code at the URL above, then wait for authorization...");

        let _ = crate::browser::open_browser(&session.verification_uri);

        match poll_device_code_loop(api, provider_id, &session, is_tty).await? {
            PollOutcome::Authorized => return Ok(()),
            PollOutcome::Expired => {
                clear_status_line(is_tty);
                if !is_tty {
                    bail!(
                        "Device code authorization expired before completion. \
                         Re-run the command to start a new authorization."
                    );
                }
                let renew = tokio::task::spawn_blocking(prompt_renew_blocking)
                    .await
                    .context("renewal prompt task panicked")??;
                if !renew {
                    bail!("Device code authorization aborted.");
                }
                // Loop iterates with a fresh code.
            }
            PollOutcome::Denied => {
                clear_status_line(is_tty);
                bail!("Device code authorization was denied on the provider side.");
            }
        }
    }
}

/// POST the device-code initiate endpoint and pack the response into a
/// session. Threads `key_id` through so the eventual completion writes onto
/// THIS `UserApiKey` (multi-connection path) instead of aliasing onto the
/// legacy `user_provider_tokens` row.
async fn issue_device_code(
    api: &mut ApiClient,
    provider_id: &str,
    key_id: &str,
    additional_scopes: &[String],
    target_org_id: Option<&str>,
) -> Result<DeviceCodeSession> {
    let mut initiate_path = format!("/providers/{provider_id}/connect/device-code/initiate");
    let mut first_param = true;
    let mut append = |path: &mut String, key: &str, val: &str| {
        path.push(if first_param { '?' } else { '&' });
        first_param = false;
        path.push_str(key);
        path.push('=');
        path.push_str(&urlencoding::encode(val));
    };
    append(&mut initiate_path, "key_id", key_id);
    if !additional_scopes.is_empty() {
        append(&mut initiate_path, "scope", &additional_scopes.join(","));
    }
    if let Some(org_id) = target_org_id {
        append(&mut initiate_path, "target_org_id", org_id);
    }
    let initiate: Value = api.post(&initiate_path, &serde_json::json!({})).await?;

    let user_code = initiate["user_code"].as_str().unwrap_or("-").to_string();
    let verification_uri = initiate["verification_uri"]
        .as_str()
        .or(initiate["verification_url"].as_str())
        .unwrap_or("-")
        .to_string();
    let state = initiate["state"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Device code initiate response did not include state"))?
        .to_string();
    let interval = initiate["interval"]
        .as_u64()
        .or_else(|| initiate["interval"].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(5);
    let deadline = parse_device_code_deadline(&initiate);

    Ok(DeviceCodeSession {
        state,
        deadline,
        interval,
        user_code,
        verification_uri,
    })
}

async fn poll_device_code_loop(
    api: &mut ApiClient,
    provider_id: &str,
    session: &DeviceCodeSession,
    is_tty: bool,
) -> Result<PollOutcome> {
    let poll_body = serde_json::json!({ "state": &session.state });
    let poll_path = format!("/providers/{provider_id}/connect/device-code/poll");
    let mut interval_secs = session.interval;
    let mut consecutive_poll_errors = 0_u8;
    // Inner loop redraws the countdown every second so the MM:SS readout
    // visibly ticks down; the HTTP poll is throttled separately to honor
    // the provider's `interval` (5s+ for Codex / RFC 8628). Without the
    // decoupling, redraws happened only after each poll RTT and the timer
    // appeared to jump 5–8 seconds at a time (NyxID#706 follow-up).
    let mut next_poll_at =
        std::time::Instant::now() + std::time::Duration::from_secs(interval_secs);

    loop {
        if std::time::Instant::now() >= session.deadline {
            return Ok(PollOutcome::Expired);
        }
        redraw_status_line(is_tty, session.deadline);

        tokio::time::sleep(std::time::Duration::from_secs(1)).await;

        if std::time::Instant::now() < next_poll_at {
            continue;
        }
        next_poll_at = std::time::Instant::now() + std::time::Duration::from_secs(interval_secs);

        match api.post::<Value, _>(&poll_path, &poll_body).await {
            Ok(result) => {
                consecutive_poll_errors = 0;
                let status = result["status"].as_str().unwrap_or("");
                if status == "complete"
                    || status == "authorized"
                    || result["access_token"].is_string()
                {
                    clear_status_line(is_tty);
                    return Ok(PollOutcome::Authorized);
                }
                if status == "expired" {
                    return Ok(PollOutcome::Expired);
                }
                if status == "denied" {
                    return Ok(PollOutcome::Denied);
                }
                if status == "slow_down" {
                    interval_secs = result["interval"]
                        .as_u64()
                        .or_else(|| result["interval"].as_str().and_then(|s| s.parse().ok()))
                        .unwrap_or(interval_secs + 5);
                    next_poll_at =
                        std::time::Instant::now() + std::time::Duration::from_secs(interval_secs);
                }
                // Still pending — loop continues; redraw refreshes next tick.
            }
            Err(_) => {
                consecutive_poll_errors += 1;
                if consecutive_poll_errors >= 30 {
                    clear_status_line(is_tty);
                    bail!("device code polling failed repeatedly — check your network and re-run");
                }
                // Transient network blip — loop continues silently.
            }
        }
    }
}

/// Redraw the countdown status line in-place via `\r` so it doesn't accumulate
/// dots across hundreds of polls. No-op in non-TTY to avoid garbling piped
/// output (CI logs, fixtures).
fn redraw_status_line(is_tty: bool, deadline: std::time::Instant) {
    if !is_tty {
        return;
    }
    let remaining = deadline
        .saturating_duration_since(std::time::Instant::now())
        .as_secs();
    let mins = remaining / 60;
    let secs = remaining % 60;
    eprint!("\rWaiting for authorization... (expires in {mins}:{secs:02})\x1b[K");
    let _ = std::io::stderr().flush();
}

/// Move the cursor back to column 0 and clear the line so the next output
/// starts fresh instead of overwriting the redraw line's tail.
fn clear_status_line(is_tty: bool) {
    if !is_tty {
        return;
    }
    eprint!("\r\x1b[K");
    let _ = std::io::stderr().flush();
}

/// Blocking Y/n prompt for renewal (`stdin().read_line` would otherwise pin
/// the tokio runtime). Default-Y on empty input so a user who hit return out
/// of habit keeps going. Runs inside `spawn_blocking`.
///
/// Note on ctrl+C while at this prompt: `spawn_blocking` is not cancellable,
/// so the read-line thread remains parked on stdin until the OS reaps it on
/// process exit. The outer `tokio::select!` in `run_device_code_add` still
/// wins the race and drives cleanup; the orphaned thread is cosmetic and
/// disappears with the process.
fn prompt_renew_blocking() -> Result<bool> {
    eprint!("Device code expired. Request a new one? [Y/n] ");
    std::io::stderr().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let trimmed = input.trim().to_lowercase();
    Ok(trimmed.is_empty() || trimmed == "y" || trimmed == "yes")
}

/// Best-effort cleanup of a `pending_auth` placeholder on any terminal-failure
/// path. The `?only_if_pending=true` guard at `backend/src/handlers/keys.rs`
/// makes this race-safe: if the user happened to complete authorization
/// concurrently the placeholder is already `active` and the call returns
/// `deleted: false` (200) without touching the row.
async fn cleanup_pending_key(api: &mut ApiClient, key_id: &str) {
    if let Err(e) = api
        .delete_empty(&format!("/keys/{key_id}?only_if_pending=true"))
        .await
    {
        // Don't surface to the user — the lazy reconciler in the backend
        // will catch the placeholder on the next `GET /keys/{id}` poll.
        // Log at debug so a 5xx during cleanup is distinguishable from a
        // successful no-op when triaging support tickets.
        tracing::debug!(key_id = %key_id, error = %e, "device-code: best-effort placeholder cleanup failed");
    }
}

async fn wait_for_authorized_key(api: &mut ApiClient, key_id: &str) -> Result<Value> {
    const MAX_ATTEMPTS: usize = 150;
    const POLL_INTERVAL_SECS: u64 = 2;

    eprintln!("Waiting for authorization to complete...");

    for _ in 0..MAX_ATTEMPTS {
        tokio::time::sleep(std::time::Duration::from_secs(POLL_INTERVAL_SECS)).await;
        let key: Value = api.get(&format!("/keys/{key_id}")).await?;
        let status = key["status"].as_str().unwrap_or("");
        match status {
            "pending_auth" => {
                eprint!(".");
                std::io::stderr().flush()?;
            }
            "active" => {
                eprintln!();
                return Ok(key);
            }
            "failed" => {
                // The backend stores an actionable reason on the credential
                // (issue #651, e.g. an account-mismatch message). Surface it
                // verbatim instead of swallowing it under a generic status
                // string -- issue #695.
                eprintln!();
                let msg = key["error_message"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("OAuth authorization failed");
                bail!("{msg}");
            }
            other => {
                eprintln!();
                bail!("OAuth flow finished with unexpected key status: {other}");
            }
        }
    }

    eprintln!();
    bail!("Timed out waiting for OAuth authorization to complete")
}

/// Format user-supplied extra scopes as a trailing ` --scope "a,b,c"` suffix
/// for a copy-paste friendly next-step hint shown after `service add --oauth
/// --via-node`. Returns an empty string when there are no extras, so the
/// pre-existing hint format is unchanged in the common case.
fn format_scope_suffix(additional_scopes: &[String]) -> String {
    if additional_scopes.is_empty() {
        String::new()
    } else {
        format!(" --scope \"{}\"", additional_scopes.join(","))
    }
}

fn print_add_result(api: &ApiClient, result: &Value, output: OutputFormat) -> Result<()> {
    match output {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(result)?);
        }
        OutputFormat::Table => {
            let slug = result["slug"]
                .as_str()
                .or(result["service_slug"].as_str())
                .unwrap_or("-");
            let endpoint = display_endpoint(result, "endpoint_url", None);
            let status = result["status"].as_str().unwrap_or("active");

            eprintln!("Service added successfully!");
            eprintln!();
            eprintln!("Slug:      {slug}");
            eprintln!("Endpoint:  {endpoint}");
            eprintln!("Status:    {status}");
            eprintln!();
            eprintln!("Proxy URL: {}/api/v1/proxy/s/{slug}/", api.base_url_root());
            print_permission_block(result);
        }
    }
    Ok(())
}

fn ensure_stdin_is_tty(flag: &str) -> Result<()> {
    if std::io::stdin().is_terminal() {
        Ok(())
    } else {
        bail!("stdin is not a TTY; pass --{flag} or run from an interactive shell");
    }
}

fn prompt_line(prompt: &str, flag: &str) -> Result<String> {
    ensure_stdin_is_tty(flag)?;
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let trimmed = input.trim().to_string();
    if trimmed.is_empty() {
        bail!("Input is required");
    }
    Ok(trimmed)
}

fn prompt_line_default(prompt: &str, default: &str, flag: &str) -> Result<String> {
    ensure_stdin_is_tty(flag)?;
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let trimmed = input.trim();
    if trimmed.is_empty() {
        Ok(default.to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

fn prompt_password(prompt: &str, flag: &str) -> Result<String> {
    ensure_stdin_is_tty(flag)?;
    Ok(rpassword::prompt_password(prompt)?)
}

/// Read credential bytes from `path`, or from stdin when `path == "-"`.
///
/// Used for multi-field credential payloads (aws_sigv4 access-key JSON)
/// where typing into rpassword would be
/// error-prone. Trims surrounding whitespace so a trailing newline from
/// the file doesn't produce a JSON-parse error on the server. Also
/// strips a UTF-8 BOM if present (Codex review NIT 3) — JSON parsers
/// reject U+FEFF in leading position.
fn read_credential_file(path: &str) -> Result<String> {
    use std::io::Read;
    let raw = if path == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("Reading credential from stdin")?;
        buf
    } else {
        std::fs::read_to_string(path).with_context(|| format!("Reading credential file {path}"))?
    };
    let without_bom = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let trimmed = without_bom.trim();
    if trimmed.is_empty() {
        if path == "-" {
            bail!("Credential read from stdin is empty");
        } else {
            bail!("Credential file {path} is empty");
        }
    }
    Ok(trimmed.to_string())
}

/// Returns true when the CLI is running somewhere we can't reasonably
/// open a local browser for the wizard. In those cases `service add`
/// falls through to the pre-wizard rpassword path so SSH / CI / remote
/// dev users keep the old in-terminal credential prompt.
///
/// Checks, in order:
/// - `NYXID_NO_WIZARD` set to anything → explicit opt-out
/// - `SSH_CONNECTION` / `SSH_TTY` set → SSH session (no local display)
/// - Linux-only: both `DISPLAY` and `WAYLAND_DISPLAY` unset → no X/Wayland,
///   *unless* running under WSL, which bridges to the Windows browser
///
/// We intentionally skip this detection on macOS / Windows when not in
/// SSH — there's always a GUI available, so the wizard should run.
/// Retained (behind `#[cfg(test)]`) because the headless-detection
/// tests at the bottom of this file still exercise the exact same
/// logic that `wizard::is_wizard_eligible` encodes canonically. The
/// tests guard against a regression where the two predicates drift;
/// if `is_wizard_eligible` changes rules, these tests fail first.
#[cfg(test)]
fn is_headless_environment() -> bool {
    if std::env::var_os("NYXID_NO_WIZARD").is_some() {
        return true;
    }
    if std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        if !crate::browser::is_wsl()
            && std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
        {
            return true;
        }
    }
    false
}

fn requires_auth_key_name_prompt(method: &str, auth_key_name_provided: bool) -> bool {
    !auth_key_name_provided
        && method != "bot_bearer"
        && method != "ifttt_webhook"
        && method != "none"
}

fn requires_credential_prompt(method: &str, has_node: bool) -> bool {
    !has_node && method != "none"
}

/// Issue #414: should `service add` route to the wizard, or fall
/// through to the legacy scripted path? `true` = scripted (the
/// existing user-facing semantics, where the CLI either reads from
/// stdin or prints "Next step:" instructions).
///
/// Caller hands in pre-resolved booleans for each gating flag —
/// pure inputs → pure boolean keeps this unit-testable.
///
/// The nuance is `auth_method` / `auth_key_name` / `custom_slug`:
/// these are *override* flags on a catalog entry (existing scripted
/// use case), but *definitional* values for `--custom` (issue #414's
/// new wizard form). They only mark the call as scripted when used
/// WITHOUT `--custom`.
//
// One bool per CLI flag is the simplest mapping for this decision —
// extracting a struct would just relocate the same set of fields and
// obscure which flag drives which arm. Allow the long signature.
#[allow(clippy::too_many_arguments)]
fn is_explicit_scripted(
    has_credential: bool,
    has_credential_env: bool,
    oauth: bool,
    device_code: bool,
    custom: bool,
    has_custom_slug: bool,
    has_auth_method: bool,
    has_auth_key_name: bool,
    has_scopes: bool,
    has_openapi_spec_url: bool,
    has_ws_frame_preset: bool,
    ws_frame_clear: bool,
    admin_only: bool,
) -> bool {
    has_credential
        || has_credential_env
        || oauth
        || device_code
        || (has_auth_method && !custom)
        || (has_auth_key_name && !custom)
        || (has_custom_slug && !custom)
        || has_scopes
        || has_openapi_spec_url
        || has_ws_frame_preset
        || ws_frame_clear
        || admin_only
}

/// Default auth key name for a given auth method. Mirrors the frontend
/// defaults in `add-key-dialog.tsx` so CLI and UI stay in sync.
fn default_auth_key_name(method: &str) -> &'static str {
    match method {
        "header" => "X-API-Key",
        "query" => "key",
        "path" => "bot",
        "ifttt_webhook" => "",
        "body" => "app_secret",
        _ => "Authorization",
    }
}

/// Derive a credential input prompt from the auth method and key name so
/// users know what value they're entering (e.g. "Enter app_secret:" for
/// Lark body auth instead of a generic "API key/credential" label).
fn credential_prompt_label(auth_method: &str, auth_key_name: &str) -> String {
    match auth_method {
        "bot_bearer" => "Enter bot token: ".to_string(),
        "ifttt_webhook" => "Enter raw IFTTT Webhooks key (not URL): ".to_string(),
        "basic" => "Enter username:password: ".to_string(),
        "body" => {
            let field = auth_key_name.trim();
            if field.is_empty() {
                "Enter credential: ".to_string()
            } else {
                format!("Enter {field}: ")
            }
        }
        _ => "Enter API key/credential: ".to_string(),
    }
}

/// Credential field metadata pulled from the catalog entry. Drives the
/// dynamic multi-field prompt for `token_exchange` services so the CLI
/// doesn't need per-provider knowledge.
#[derive(Debug, Clone)]
struct TokenExchangeField {
    name: String,
    label: String,
    placeholder: Option<String>,
    secret: bool,
}

struct CatalogAddFlowOptions<'a> {
    custom_slug: Option<&'a str>,
    via_node: Option<&'a str>,
    additional_scopes: &'a [String],
    target_org_id: Option<&'a str>,
    openapi_spec_url: Option<&'a str>,
    ws_frame_injections: Option<&'a Value>,
    /// User-provided OAuth Custom App `client_id`. Resolved from
    /// `--oauth-client-id`. Only meaningful for `--oauth` adds against
    /// `credential_mode: "user"` providers.
    oauth_client_id: Option<&'a str>,
    /// Companion secret for `oauth_client_id`. Resolved at parse time
    /// from `--oauth-client-secret` / `--oauth-client-secret-env`.
    oauth_client_secret: Option<&'a str>,
    /// Clone encrypted OAuth client credentials from an existing key
    /// instead of re-pasting raw credentials. Mutually exclusive with
    /// `oauth_client_id` / `oauth_client_secret`.
    copy_oauth_client_from: Option<&'a str>,
}

/// Parse the `token_exchange_credential_fields` array out of a raw catalog
/// JSON response. Returns `None` when the field is missing / null / not an
/// array, and filters out malformed entries.
fn parse_token_exchange_fields(value: &Value) -> Option<Vec<TokenExchangeField>> {
    let arr = value.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let fields: Vec<TokenExchangeField> = arr
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.to_string();
            let label = item
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or(&name)
                .to_string();
            let placeholder = item
                .get("placeholder")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let secret = item
                .get("secret")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Some(TokenExchangeField {
                name,
                label,
                placeholder,
                secret,
            })
        })
        .collect();
    if fields.is_empty() {
        None
    } else {
        Some(fields)
    }
}

/// Interactive prompt for `token_exchange` services. Walks the
/// catalog-declared credential fields in order, prompting for each one
/// (visible input for public fields like `app_id`, hidden input for
/// `secret: true` fields like `app_secret`), then returns a compact JSON
/// object ready for the `credential` field on the create-key API.
///
/// For non-interactive flows, callers can pass the same JSON via
/// `--credential` or `--credential-env`.
fn prompt_token_exchange_credential(fields: &[TokenExchangeField]) -> Result<String> {
    eprintln!("Provider credentials (stored encrypted, never exposed):");
    let mut payload = serde_json::Map::with_capacity(fields.len());
    for field in fields {
        let prompt_label = match &field.placeholder {
            Some(ph) => format!("{} (e.g. {ph}): ", field.label),
            None => format!("{}: ", field.label),
        };
        let value = if field.secret {
            prompt_password(&prompt_label, "credential")?
        } else {
            prompt_line(&prompt_label, "credential")?
        };
        let trimmed = value.trim();
        if trimmed.is_empty() {
            bail!("{} is required", field.name);
        }
        payload.insert(field.name.clone(), Value::String(trimmed.to_string()));
    }
    Ok(Value::Object(payload).to_string())
}

fn format_credential_lines(
    credential_type: &str,
    node_id: Option<&str>,
    slug: &str,
) -> Vec<String> {
    if credential_type == "node_managed" {
        let node_id_val = node_id.filter(|s| !s.is_empty()).unwrap_or("—");
        let mut lines = vec![format!(
            "Credential: node_managed (lives on node {node_id_val})"
        )];
        lines.extend(
            RciCliHintLines::rci_service_hint_lines(node_id, slug)
                .into_iter()
                .map(|line| format!("            {line}")),
        );
        lines.push(format!(
            "            Legacy node-side path: nyxid node credentials setup --service {slug}"
        ));
        lines
    } else {
        vec![format!("Credential: {credential_type}")]
    }
}

fn format_node_managed_list_hint_lines(items: &[Value]) -> Vec<String> {
    if !items
        .iter()
        .any(|svc| svc["credential_type"].as_str() == Some("node_managed"))
    {
        return Vec::new();
    }

    let service_lines = RciCliHintLines::rci_service_hint_lines(None, "<slug>");
    let push = service_lines
        .iter()
        .find(|line| line.starts_with("Create metadata:"))
        .expect("RCI service hint includes push command");
    let inject = service_lines
        .iter()
        .find(|line| line.starts_with("Complete pending:"))
        .expect("RCI service hint includes pending inject command");

    vec![
        "Node-managed credential hint: remote injection is available.".to_string(),
        format!("  {push}"),
        format!("  {inject}"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_initiate_path_requests_the_cli_completion_page() {
        let path = oauth_initiate_path(
            "provider-1",
            "key-1",
            &["repo".to_string(), "read:org".to_string()],
            Some("org-1"),
        );
        let (route, query) = path.split_once('?').expect("query string");
        assert_eq!(route, "/providers/provider-1/connect/oauth");
        let params: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(
            params,
            [
                ("redirect_path", "/keys/key-1"),
                ("flow", "wz"),
                ("key_id", "key-1"),
                ("scope", "repo,read:org"),
                ("target_org_id", "org-1"),
            ]
            .map(|(name, value)| (name.to_string(), value.to_string()))
        );
    }

    /// A disabled service must not print as "active".
    ///
    /// Its credential stays healthy while it is disabled, so the row's
    /// `status` field alone says "active" for something the proxy will refuse
    /// with a 404. This became reachable when `/keys` started returning
    /// disabled services so they could be re-enabled.
    #[test]
    fn display_status_reports_disabled_over_a_healthy_credential() {
        let disabled = serde_json::json!({ "is_active": false, "status": "active" });
        assert_eq!(display_status(&disabled), "disabled");

        // Disabled wins over node health too — the service is off regardless
        // of whether the node behind it happens to be online.
        let disabled_on_node = serde_json::json!({
            "is_active": false,
            "status": "active",
            "node_id": "node-1",
            "node_status": "online",
        });
        assert_eq!(display_status(&disabled_on_node), "disabled");
    }

    #[test]
    fn display_status_preserves_pre_existing_reporting_for_active_rows() {
        let active = serde_json::json!({ "is_active": true, "status": "active" });
        assert_eq!(display_status(&active), "active");

        let expired = serde_json::json!({ "is_active": true, "status": "expired" });
        assert_eq!(display_status(&expired), "expired");

        // A row with no `is_active` at all (older server) is treated as active.
        let legacy = serde_json::json!({ "status": "revoked" });
        assert_eq!(display_status(&legacy), "revoked");

        // Node health still outranks the credential status for active rows.
        let offline = serde_json::json!({
            "is_active": true,
            "status": "active",
            "node_id": "node-1",
            "node_status": "offline",
        });
        assert_eq!(display_status(&offline), "offline");

        let node_deleted = serde_json::json!({
            "is_active": true,
            "status": "active",
            "node_id": "node-1",
            "node_status": "unknown",
        });
        assert_eq!(display_status(&node_deleted), "node_deleted");
    }

    #[test]
    fn access_policy_exposes_both_admin_only_states() {
        let member_access = serde_json::json!({
            "admin_only": false,
            "credential_source": {
                "type": "org",
                "role": "member",
                "allowed": true,
            },
        });
        assert_eq!(display_access_policy(&member_access), "members");

        let admin_only = serde_json::json!({
            "admin_only": true,
            "credential_source": {
                "type": "org",
                "role": "member",
                "allowed": false,
            },
        });
        assert_eq!(display_access_policy(&admin_only), "admin-only");
    }

    #[test]
    fn test_format_credential_lines() {
        let lines1 = format_credential_lines("node_managed", Some("abc-123"), "home-assistant");
        assert_eq!(
            lines1[0],
            "Credential: node_managed (lives on node abc-123)"
        );
        let rendered1 = lines1.join("\n");
        assert!(
            rendered1.contains(
                "nyxid node-credential push abc-123 --slug home-assistant --injection-method <header|query-param|path-prefix> --field-name <name> [--target-url <url>] [--label <label>]"
            ),
            "{rendered1}"
        );
        assert!(
            rendered1.contains(
                "nyxid node-credential inject abc-123 --pending <pending-id> [--browser | --secret-env VAR] [--verify-fingerprint <32 lowercase hex> | --yes] [--org <ID|SLUG|NAME>]"
            ),
            "{rendered1}"
        );
        assert!(!rendered1.contains("nyxid node-credential inject --pending"));
        assert!(!rendered1.contains("--fingerprint"));
        assert!(!rendered1.contains("body"));

        let lines2 = format_credential_lines("node_managed", None, "home-assistant");
        assert_eq!(lines2[0], "Credential: node_managed (lives on node —)");
        let rendered2 = lines2.join("\n");
        assert!(rendered2.contains("nyxid node-credential push <node-id> --slug home-assistant"));

        let lines3 = format_credential_lines("direct", Some("abc"), "x");
        assert_eq!(lines3.len(), 1);
        assert_eq!(lines3[0], "Credential: direct");

        let lines4 = format_credential_lines("oauth", None, "x");
        assert_eq!(lines4.len(), 1);
        assert_eq!(lines4[0], "Credential: oauth");
    }

    #[test]
    fn node_managed_list_hint_prints_once_only_when_needed() {
        let direct_or_oauth = vec![
            serde_json::json!({"credential_type": "direct"}),
            serde_json::json!({"credential_type": "oauth"}),
        ];
        assert!(format_node_managed_list_hint_lines(&direct_or_oauth).is_empty());

        let mixed = vec![
            serde_json::json!({"credential_type": "direct"}),
            serde_json::json!({"credential_type": "node_managed"}),
            serde_json::json!({"credential_type": "node_managed"}),
        ];
        let lines = format_node_managed_list_hint_lines(&mixed);
        let rendered = lines.join("\n");
        assert_eq!(rendered.matches("remote injection is available").count(), 1);
        assert!(
            rendered.contains(
                "nyxid node-credential push <node-id> --slug <slug> --injection-method <header|query-param|path-prefix> --field-name <name>"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "nyxid node-credential inject <node-id> --pending <pending-id> [--browser | --secret-env VAR] [--verify-fingerprint <32 lowercase hex> | --yes]"
            ),
            "{rendered}"
        );
    }

    #[test]
    fn none_auth_skips_auth_key_name_and_credential_prompts() {
        assert!(!requires_auth_key_name_prompt("none", false));
        assert!(!requires_credential_prompt("none", false));
    }

    #[test]
    fn bearer_without_overrides_requires_auth_key_name_and_credential_prompts() {
        assert!(requires_auth_key_name_prompt("bearer", false));
        assert!(requires_credential_prompt("bearer", false));
    }

    #[test]
    fn bot_bearer_skips_auth_key_name_prompt_but_still_requires_credential() {
        assert!(!requires_auth_key_name_prompt("bot_bearer", false));
        assert!(requires_credential_prompt("bot_bearer", false));
    }

    #[test]
    fn node_routing_skips_credential_prompt_regardless_of_method() {
        assert!(!requires_credential_prompt("bearer", true));
        assert!(!requires_credential_prompt("none", true));
    }

    #[test]
    fn parse_device_code_deadline_uses_expires_at() {
        let future = chrono::Utc::now() + chrono::Duration::seconds(600);
        let v = serde_json::json!({ "expires_at": future.to_rfc3339() });
        let deadline = parse_device_code_deadline(&v);
        let secs = deadline.duration_since(std::time::Instant::now()).as_secs();
        assert!((550..=650).contains(&secs), "got {secs}s");
    }

    #[test]
    fn parse_device_code_deadline_uses_expires_in() {
        let v = serde_json::json!({ "expires_in": 600 });
        let deadline = parse_device_code_deadline(&v);
        let secs = deadline.duration_since(std::time::Instant::now()).as_secs();
        assert!((550..=650).contains(&secs), "got {secs}s");
    }

    #[test]
    fn parse_device_code_deadline_falls_back_to_default() {
        let v = serde_json::json!({});
        let deadline = parse_device_code_deadline(&v);
        let secs = deadline.duration_since(std::time::Instant::now()).as_secs();
        assert!((850..=900).contains(&secs), "got {secs}s");
    }

    // ── Issue #414: explicit_scripted dispatch nuance ─────────────────

    /// Test helper: build a clean "no flags" baseline so each test
    /// can flip the one bit it cares about without restating thirteen
    /// `false` arguments.
    #[allow(clippy::too_many_arguments)]
    fn scripted(
        custom: bool,
        has_credential: bool,
        has_credential_env: bool,
        oauth: bool,
        device_code: bool,
        has_custom_slug: bool,
        has_auth_method: bool,
        has_auth_key_name: bool,
    ) -> bool {
        is_explicit_scripted(
            has_credential,
            has_credential_env,
            oauth,
            device_code,
            custom,
            has_custom_slug,
            has_auth_method,
            has_auth_key_name,
            false, // has_scopes
            false, // has_openapi_spec_url
            false, // has_ws_frame_preset
            false, // ws_frame_clear
            false, // admin_only
        )
    }

    #[test]
    fn issue_414_no_flags_routes_to_wizard() {
        // `nyxid service add` with no flags falls through to the
        // wizard (catalog grid). Existing behavior, preserved.
        assert!(!scripted(
            false, false, false, false, false, false, false, false
        ));
    }

    #[test]
    fn issue_414_custom_alone_routes_to_wizard() {
        // `service add --custom` — was scripted (stdin prompts) before
        // issue #414, now routes to wizard so user lands on the
        // custom-service form.
        assert!(!scripted(
            true, false, false, false, false, false, false, false
        ));
    }

    #[test]
    fn issue_414_custom_with_definitional_flags_routes_to_wizard() {
        // The exact issue repro: `--custom --auth-method bearer
        // --auth-key-name Authorization --slug X`. All three flags
        // are *definitional* values for the wizard form when paired
        // with `--custom`.
        assert!(!scripted(
            true, // custom
            false, false, false, false, true, // has_custom_slug
            true, // has_auth_method
            true, // has_auth_key_name
        ));
    }

    #[test]
    fn issue_414_credential_always_keeps_scripted() {
        // `--credential foo` is the canonical "I'm scripting this"
        // marker — must stay scripted regardless of --custom. The
        // existing scripted-with-credential users shouldn't see any
        // behavior change.
        assert!(scripted(
            false, true, false, false, false, false, false, false
        ));
        assert!(scripted(
            true, true, false, false, false, false, false, false
        ));
    }

    #[test]
    fn issue_414_credential_env_always_keeps_scripted() {
        assert!(scripted(
            false, false, true, false, false, false, false, false
        ));
        assert!(scripted(
            true, false, true, false, false, false, false, false
        ));
    }

    #[test]
    fn issue_414_oauth_and_device_code_always_keep_scripted() {
        assert!(scripted(
            false, false, false, true, false, false, false, false
        ));
        assert!(scripted(
            false, false, false, false, true, false, false, false
        ));
    }

    #[test]
    fn issue_414_auth_method_alone_is_a_catalog_override_and_stays_scripted() {
        // `service add openai-chat --auth-method bearer` is the
        // existing "override the catalog entry's auth method" case.
        // Has been scripted forever; must stay scripted (no --custom
        // means it's an override, not a definitional value).
        assert!(scripted(
            false, false, false, false, false, false, true, false
        ));
    }

    #[test]
    fn issue_414_auth_key_name_alone_is_a_catalog_override_and_stays_scripted() {
        assert!(scripted(
            false, false, false, false, false, false, false, true
        ));
    }

    #[test]
    fn issue_414_custom_slug_alone_is_a_catalog_override_and_stays_scripted() {
        // `service add openai-chat --slug my-openai` — slug override
        // on a catalog entry. Stays scripted.
        assert!(scripted(
            false, false, false, false, false, true, false, false
        ));
    }

    #[test]
    fn org_scope_alone_routes_to_wizard() {
        // `--org` is resolved before this heuristic and then carried
        // as wizard prefill. It no longer forces the legacy scripted
        // terminal path.
        assert!(!scripted(
            false, false, false, false, false, false, false, false
        ));
    }

    #[test]
    fn issue_414_advanced_flags_keep_scripted() {
        // --scope / --openapi-spec-url / --ws-frame-preset /
        // --ws-frame-clear / --admin-only are advanced flags we don't
        // want to expose in the wizard form. They keep their existing
        // scripted semantics.
        for (scopes, spec_url, ws_preset, ws_clear, admin_only) in [
            (true, false, false, false, false),
            (false, true, false, false, false),
            (false, false, true, false, false),
            (false, false, false, true, false),
            (false, false, false, false, true),
        ] {
            assert!(
                is_explicit_scripted(
                    false, false, false, false, false, false, false, false, scopes, spec_url,
                    ws_preset, ws_clear, admin_only,
                ),
                "expected scripted with scopes={scopes} spec_url={spec_url} \
                 ws_preset={ws_preset} ws_clear={ws_clear} admin_only={admin_only}",
            );
        }
    }

    #[test]
    fn default_auth_key_name_maps_known_methods() {
        assert_eq!(default_auth_key_name("bearer"), "Authorization");
        assert_eq!(default_auth_key_name("bot_bearer"), "Authorization");
        assert_eq!(default_auth_key_name("header"), "X-API-Key");
        assert_eq!(default_auth_key_name("query"), "key");
        assert_eq!(default_auth_key_name("path"), "bot");
        assert_eq!(default_auth_key_name("body"), "app_secret");
        assert_eq!(default_auth_key_name("unknown"), "Authorization");
    }

    #[test]
    fn credential_prompt_reflects_auth_method() {
        assert_eq!(
            credential_prompt_label("bearer", "Authorization"),
            "Enter API key/credential: "
        );
        assert_eq!(
            credential_prompt_label("bot_bearer", "Authorization"),
            "Enter bot token: "
        );
        assert_eq!(
            credential_prompt_label("basic", "Authorization"),
            "Enter username:password: "
        );
    }

    #[test]
    fn credential_prompt_body_uses_key_name() {
        assert_eq!(
            credential_prompt_label("body", "app_secret"),
            "Enter app_secret: "
        );
        assert_eq!(
            credential_prompt_label("body", "client_secret"),
            "Enter client_secret: "
        );
    }

    #[test]
    fn credential_prompt_body_without_key_name_falls_back() {
        assert_eq!(credential_prompt_label("body", ""), "Enter credential: ");
        assert_eq!(credential_prompt_label("body", "   "), "Enter credential: ");
    }

    #[test]
    fn custom_service_slug_validator_accepts_valid_slugs() {
        for slug in ["custom-service", "api2", "service-2026"] {
            validate_service_slug(slug)
                .unwrap_or_else(|e| panic!("expected '{slug}' to validate: {e}"));
        }
    }

    #[test]
    fn custom_service_slug_validator_rejects_invalid_slugs() {
        let too_long = "a".repeat(81);
        for slug in [
            "",
            "Bad-Slug",
            "-leading",
            "trailing-",
            "double--hyphen",
            "with_underscore",
            too_long.as_str(),
        ] {
            assert!(
                validate_service_slug(slug).is_err(),
                "expected '{slug}' to be rejected"
            );
        }
    }

    #[test]
    fn token_exchange_credential_json_shape() {
        // Round-trip check: the payload we build for a token_exchange
        // service must parse as a JSON object with the declared fields
        // so the backend's parse_credential succeeds.
        let sample = serde_json::json!({
            "app_id": "cli_test",
            "app_secret": "secret_value",
        })
        .to_string();
        let parsed: serde_json::Value = serde_json::from_str(&sample).unwrap();
        assert_eq!(parsed["app_id"], "cli_test");
        assert_eq!(parsed["app_secret"], "secret_value");
    }

    #[test]
    fn parse_token_exchange_fields_extracts_declared_fields() {
        let value = serde_json::json!([
            {
                "name": "app_id",
                "label": "App ID",
                "placeholder": "cli_xxx",
                "secret": false,
            },
            {
                "name": "app_secret",
                "label": "App Secret",
                "secret": true,
            },
        ]);
        let fields = parse_token_exchange_fields(&value).expect("fields");
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].name, "app_id");
        assert_eq!(fields[0].placeholder.as_deref(), Some("cli_xxx"));
        assert!(!fields[0].secret);
        assert_eq!(fields[1].name, "app_secret");
        assert!(fields[1].secret);
        assert!(fields[1].placeholder.is_none());
    }

    #[test]
    fn parse_token_exchange_fields_returns_none_for_missing_or_empty() {
        assert!(parse_token_exchange_fields(&serde_json::Value::Null).is_none());
        assert!(parse_token_exchange_fields(&serde_json::json!([])).is_none());
        assert!(parse_token_exchange_fields(&serde_json::json!("not an array")).is_none());
    }

    #[test]
    fn add_ssh_body_with_org_includes_ssh_fields_and_target_org_id() {
        let body = Value::Object(build_add_ssh_body(AddSshBody {
            label: "prod-bastion",
            host: "bastion.internal",
            port: 2222,
            cert_auth: true,
            ssh_auth_mode: "cert",
            principals: "ubuntu,admin",
            ttl: 45,
            via_node: "node-123",
            target_org_id: Some("org-user-id"),
            admin_only: false,
        }));

        assert_eq!(
            body,
            serde_json::json!({
                "label": "prod-bastion",
                "ssh_host": "bastion.internal",
                "ssh_port": 2222,
                "ssh_certificate_auth": true,
                "ssh_auth_mode": "cert",
                "ssh_principals": "ubuntu,admin",
                "ssh_certificate_ttl_minutes": 45,
                "node_id": "node-123",
                "target_org_id": "org-user-id",
            })
        );
    }

    #[test]
    fn add_ssh_body_without_org_omits_target_org_id() {
        let body = Value::Object(build_add_ssh_body(AddSshBody {
            label: "prod-bastion",
            host: "bastion.internal",
            port: 22,
            cert_auth: false,
            ssh_auth_mode: "proxy_only",
            principals: "",
            ttl: 30,
            via_node: "node-123",
            target_org_id: None,
            admin_only: false,
        }));

        assert_eq!(
            body,
            serde_json::json!({
                "label": "prod-bastion",
                "ssh_host": "bastion.internal",
                "ssh_port": 22,
                "ssh_certificate_auth": false,
                "ssh_auth_mode": "proxy_only",
                "ssh_principals": "",
                "ssh_certificate_ttl_minutes": 30,
                "node_id": "node-123",
            })
        );
    }

    // Regression for issue #327: --direct must send "" so the backend
    // actually clears node_id. null is interpreted as "leave unchanged".
    #[test]
    fn route_direct_sends_empty_string_to_clear_node_id() {
        let body = build_route_body(true, None).unwrap();
        assert_eq!(body, serde_json::json!({ "node_id": "" }));
    }

    #[test]
    fn route_direct_sends_empty_string_even_when_node_is_provided() {
        let body = build_route_body(true, Some("node-a")).unwrap();
        assert_eq!(body, serde_json::json!({ "node_id": "" }));
    }

    #[test]
    fn route_via_node_sends_node_id() {
        let body = build_route_body(false, Some("node-a")).unwrap();
        assert_eq!(body, serde_json::json!({ "node_id": "node-a" }));
    }

    #[test]
    fn route_without_node_or_direct_errors() {
        assert!(build_route_body(false, None).is_err());
    }

    // Headless detection is env-sensitive, so these tests stash and
    // restore the relevant variables. We can't run them in parallel with
    // other env-touching tests, but the helper is pure enough that
    // serialising inside a single test is fine.
    #[test]
    fn headless_env_flags_recognised() {
        struct Guard {
            keys: Vec<&'static str>,
            original: Vec<(&'static str, Option<std::ffi::OsString>)>,
        }
        impl Guard {
            fn new(keys: &[&'static str]) -> Self {
                let original = keys
                    .iter()
                    .map(|k| (*k, std::env::var_os(k)))
                    .collect::<Vec<_>>();
                for k in keys {
                    // SAFETY: tests run single-threaded via the helper
                    // itself calling is_headless_environment(); we
                    // restore originals on drop.
                    unsafe {
                        std::env::remove_var(k);
                    }
                }
                Guard {
                    keys: keys.to_vec(),
                    original,
                }
            }
            fn set(&self, k: &str, v: &str) {
                unsafe {
                    std::env::set_var(k, v);
                }
            }
            fn unset(&self, k: &str) {
                unsafe {
                    std::env::remove_var(k);
                }
            }
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                for (k, v) in &self.original {
                    unsafe {
                        match v {
                            Some(val) => std::env::set_var(k, val),
                            None => std::env::remove_var(k),
                        }
                    }
                }
                let _ = &self.keys;
            }
        }

        let guard = Guard::new(&[
            "NYXID_NO_WIZARD",
            "SSH_CONNECTION",
            "SSH_TTY",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "WSL_INTEROP",
            "WSL_DISTRO_NAME",
        ]);

        // Explicit opt-out wins.
        guard.set("NYXID_NO_WIZARD", "1");
        assert!(is_headless_environment());
        guard.unset("NYXID_NO_WIZARD");

        // SSH session markers.
        guard.set("SSH_CONNECTION", "10.0.0.1 22 10.0.0.2 34567");
        assert!(is_headless_environment());
        guard.unset("SSH_CONNECTION");

        guard.set("SSH_TTY", "/dev/pts/0");
        assert!(is_headless_environment());
        guard.unset("SSH_TTY");

        // Linux-only: no display at all means headless. On non-Linux
        // we don't gate on display vars (macOS always has a GUI, Windows
        // similar), so just assert the fallback. WSL is also exempt — it
        // bridges to the Windows browser — and `is_wsl` reads `/proc`,
        // which env stashing can't neutralize, so skip there.
        #[cfg(target_os = "linux")]
        {
            if !crate::browser::is_wsl() {
                assert!(is_headless_environment());
                guard.set("DISPLAY", ":0");
                assert!(!is_headless_environment());
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert!(!is_headless_environment());
        }
    }

    #[test]
    fn parse_default_header_simple_pair() {
        let parsed =
            parse_default_headers(&["x-openclaw-scopes=operator.read".to_string()]).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0]["name"], "x-openclaw-scopes");
        assert_eq!(parsed[0]["value"], "operator.read");
        assert_eq!(parsed[0]["overridable"], serde_json::Value::Bool(false));
        assert_eq!(parsed[0]["sensitive"], serde_json::Value::Bool(false));
    }

    #[test]
    fn parse_default_header_with_overridable_suffix() {
        let parsed = parse_default_headers(&["x-api-version=v2:overridable".to_string()]).unwrap();
        assert_eq!(parsed[0]["value"], "v2");
        assert_eq!(parsed[0]["overridable"], serde_json::Value::Bool(true));
    }

    #[test]
    fn parse_default_header_value_may_contain_equals_and_commas() {
        let parsed = parse_default_headers(&["x-scopes=a,b=c,d".to_string()]).unwrap();
        assert_eq!(parsed[0]["value"], "a,b=c,d");
    }

    #[test]
    fn parse_default_header_value_may_contain_url_with_port() {
        // Colons inside the value must survive; the suffix detector only
        // strips `:overridable` / `:sensitive` exact tails.
        let parsed =
            parse_default_headers(&["x-origin=https://example.com:8443".to_string()]).unwrap();
        assert_eq!(parsed[0]["value"], "https://example.com:8443");
        assert_eq!(parsed[0]["overridable"], serde_json::Value::Bool(false));
    }

    #[test]
    fn parse_default_header_rejects_missing_equals() {
        assert!(parse_default_headers(&["x-no-value".to_string()]).is_err());
    }

    #[test]
    fn parse_default_header_rejects_empty_name() {
        assert!(parse_default_headers(&["=v".to_string()]).is_err());
    }

    #[test]
    fn parse_default_header_accepts_empty_value() {
        // Backend will validate final shape; the parser itself does not
        // reject empty values — admin might legitimately want to emit an
        // empty header.
        let parsed = parse_default_headers(&["x-empty=".to_string()]).unwrap();
        assert_eq!(parsed[0]["value"], "");
    }

    #[test]
    fn ws_frame_home_assistant_preset_matches_backend_shape() {
        let payload = build_ws_frame_injections_body(Some("home-assistant"), false)
            .unwrap()
            .expect("preset should produce rules");

        assert_eq!(payload[0]["trigger"]["json_field_equals"]["path"], "$.type");
        assert_eq!(
            payload[0]["trigger"]["json_field_equals"]["value"],
            "auth_required"
        );
        assert_eq!(
            payload[0]["template"],
            "{\"type\":\"auth\",\"access_token\":\"${credential}\"}"
        );
        assert_eq!(payload[0]["frame_kind"], "text");
        assert_eq!(payload[0]["consume_trigger"], true);
        assert_eq!(payload[0]["direction"], "downstream");
    }

    #[test]
    fn ws_frame_clear_builds_empty_rule_list() {
        let payload = build_ws_frame_injections_body(None, true)
            .unwrap()
            .expect("clear should produce an explicit payload");

        assert_eq!(payload.as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn ws_frame_unknown_preset_is_rejected() {
        assert!(build_ws_frame_injections_body(Some("other"), false).is_err());
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;
    use crate::test_support::{mock_auth, mock_auth_with_output};
    use wiremock::matchers::{body_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn auto_connected_service_endpoint_is_platform_managed() {
        let omitted = serde_json::json!({
            "id": "svc-auto",
            "auto_connected": true,
        });
        assert_eq!(
            display_endpoint(&omitted, "endpoint_url", None),
            "platform managed"
        );

        let legacy = serde_json::json!({
            "id": "svc-auto",
            "auto_connected": true,
            "endpoint_url": "https://platform.internal.example/v1",
        });
        let rendered = display_endpoint(&legacy, "endpoint_url", None);
        assert_eq!(rendered, "platform managed");
        assert!(!rendered.contains("platform.internal.example"));
    }

    #[tokio::test]
    async fn list_fetches_services_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "keys": [
                    {"id": "svc-1", "slug": "openai", "label": "OpenAI", "endpoint_url": "https://api.openai.com"}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::List {
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("list should succeed");
    }

    #[tokio::test]
    async fn list_empty_table_is_ok() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "keys": [] })),
            )
            .mount(&server)
            .await;

        run(ServiceCommands::List {
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("empty list should succeed");
    }

    #[tokio::test]
    async fn list_table_accepts_visible_admin_only_org_service() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "keys": [{
                    "id": "svc-org",
                    "slug": "org-service",
                    "label": "Org Service",
                    "endpoint_url": "https://org.example.test",
                    "admin_only": true,
                    "credential_source": {
                        "type": "org",
                        "role": "member",
                        "allowed": false
                    }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::List {
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("admin-only org service should remain listable");
    }

    #[tokio::test]
    async fn show_fetches_service() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "slug": "openai", "label": "OpenAI",
                "endpoint_url": "https://api.openai.com", "auth_method": "bearer"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Show {
            catalog_admin: false,
            id: "svc-1".to_string(),
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("show should succeed");
    }

    #[tokio::test]
    async fn delete_with_yes_issues_delete() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Delete {
            id: "svc-1".to_string(),
            yes: true,
            cascade_grant: false,
            keep_upstream: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("delete should succeed");
    }

    #[tokio::test]
    async fn delete_with_cascade_grant_sets_query_param() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/keys/svc-1"))
            .and(query_param("cascade_grant", "true"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Delete {
            id: "svc-1".to_string(),
            yes: true,
            cascade_grant: true,
            keep_upstream: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("cascade delete should succeed");
    }

    #[tokio::test]
    async fn two_issuers_catalog_update_and_clear() {
        use crate::cli::{Cli, Commands};
        use clap::Parser;
        for issuer in [Some("https://new.example"), None] {
            let server = MockServer::start().await;
            for verb in ["GET", "PUT"] {
                let mut request = Mock::given(method(verb)).and(path("/api/v1/services/svc-1"));
                if verb == "PUT" {
                    request = request.and(body_json(
                        serde_json::json!({"identity_token_issuer": issuer}),
                    ));
                }
                request
                    .respond_with(
                        ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"svc-1"})),
                    )
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            let flag = issuer
                .map(|s| format!("--identity-token-issuer={s}"))
                .unwrap_or_else(|| "--clear-identity-token-issuer".into());
            let cli = Cli::try_parse_from(["nyxid", "service", "update", "svc-1", &flag]).unwrap();
            let Commands::Service { mut command } = cli.command else {
                panic!("service expected")
            };
            let ServiceCommands::Update { auth, .. } = &mut command else {
                panic!("update expected")
            };
            *auth = mock_auth(server.uri());
            run(command).await.unwrap();
        }
    }

    #[tokio::test]
    async fn update_sends_changed_label() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/keys/svc-1"))
            .and(body_json(serde_json::json!({ "label": "Renamed" })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "svc-1" })),
            )
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Update {
            catalog: Default::default(),
            use_platform_key: false,
            use_own_key: false,
            credential_env: None,
            id: "svc-1".to_string(),
            label: Some("Renamed".to_string()),
            endpoint_url: None,
            openapi_spec_url: None,
            recommended_skill: Vec::new(),
            clear_recommended_skills: false,
            node_id: None,
            no_node: false,
            active: false,
            inactive: false,
            admin_only: false,
            member_access: false,
            identity_propagation_mode: None,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            clear_identity_token_issuer: false,
            forward_access_token: None,
            inject_delegation_token: None,
            delegation_token_scope: None,
            default_header: vec![],
            clear_default_headers: false,
            ws_frame_preset: None,
            ws_frame_clear: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("update should succeed");
    }

    #[tokio::test]
    async fn identity_only_update_resolves_and_updates_user_service() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/key-alpha"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "user-service-bravo"
            })))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/user-services/user-service-bravo"))
            .and(body_json(serde_json::json!({
                "identity_propagation_mode": "jwt",
                "identity_jwt_audience": "https://example.com",
                "forward_access_token": true,
                "inject_delegation_token": true,
                "delegation_token_scope": "proxy:* sandbox:execute"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "user-service-bravo"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Update {
            catalog: Default::default(),
            use_platform_key: false,
            use_own_key: false,
            credential_env: None,
            id: "key-alpha".to_string(),
            label: None,
            endpoint_url: None,
            openapi_spec_url: None,
            recommended_skill: Vec::new(),
            clear_recommended_skills: false,
            node_id: None,
            no_node: false,
            active: false,
            inactive: false,
            admin_only: false,
            member_access: false,
            identity_propagation_mode: Some("jwt".into()),
            identity_jwt_audience: Some("https://example.com".into()),
            identity_token_issuer: None,
            clear_identity_token_issuer: false,
            forward_access_token: Some(true),
            inject_delegation_token: Some(true),
            delegation_token_scope: Some("proxy:* sandbox:execute".to_string()),
            default_header: vec![],
            clear_default_headers: false,
            ws_frame_preset: None,
            ws_frame_clear: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("identity update should succeed");
    }

    #[tokio::test]
    async fn add_custom_posts_to_keys() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/keys"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "slug": "my-custom"
            })))
            .expect(1)
            .mount(&server)
            .await;

        // custom + auth_method=none + terminal forces the scripted path:
        // no catalog lookup, no credential prompt, straight to POST /keys.
        run(ServiceCommands::Add {
            catalog: Default::default(),
            platform_key: false,
            slug: None,
            custom: true,
            custom_slug: Some("my-custom".to_string()),
            twin_of: None,
            oauth: false,
            device_code: false,
            via_node: None,
            endpoint_url: Some("https://api.example.com".to_string()),
            label: Some("My Custom".to_string()),
            auth_method: Some("none".to_string()),
            auth_key_name: None,
            credential: None,
            credential_env: None,
            credential_file: None,
            scopes: vec![],
            oauth_client_id: None,
            oauth_client_secret: None,
            oauth_client_secret_env: None,
            copy_oauth_client_from: None,
            org: None,
            admin_only: false,
            openapi_spec_url: None,
            ws_frame_preset: None,
            ws_frame_clear: false,
            terminal: true,
            no_wait: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("custom add should succeed");
    }

    #[tokio::test]
    async fn show_table_renders() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "slug": "openai", "label": "OpenAI", "service_type": "http",
                "endpoint_url": "https://api.openai.com", "auth_method": "bearer",
                "auth_key_name": "Authorization", "status": "active", "is_active": true,
                "openapi_spec_url": "https://api.openai.com/openapi.json"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Show {
            catalog_admin: false,
            id: "svc-1".to_string(),
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("show table should succeed");
    }

    #[tokio::test]
    async fn rotate_credential_puts_external_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "api_key_id": "ext-1"
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/api-keys/external/ext-1"))
            .and(body_json(serde_json::json!({ "credential": "new-secret" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::RotateCredential {
            id: "svc-1".to_string(),
            credential_env: None,
            credential: Some("new-secret".to_string()),
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("rotate credential should succeed");
    }

    #[tokio::test]
    async fn route_direct_clears_node() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "user_service_id": "us-1"
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/user-services/us-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Route {
            id: "svc-1".to_string(),
            node: None,
            direct: true,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("route direct should succeed");
    }

    #[tokio::test]
    async fn credentials_sets_oauth_client() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/catalog/lark"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "slug": "lark", "provider_config_id": "prov-1"
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/providers/prov-1/credentials"))
            .and(body_json(serde_json::json!({
                "client_id": "cid", "client_secret": "csecret"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Credentials {
            slug: "lark".to_string(),
            client_id_env: None,
            client_id: Some("cid".to_string()),
            client_secret_env: None,
            client_secret: Some("csecret".to_string()),
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("credentials should succeed");
    }

    #[tokio::test]
    async fn convert_ssh_patches_auth_mode() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/myssh"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-9", "slug": "myssh", "service_type": "ssh",
                "ssh_host": "10.0.0.1", "ssh_port": 22, "ssh_allowed_principals": ["ubuntu"]
            })))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/user-services/svc-9/ssh-auth-mode"))
            .and(body_json(serde_json::json!({ "mode": "cert" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::ConvertSsh {
            slug: "myssh".to_string(),
            to_node_key: false,
            to_cert: true,
            to_proxy_only: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("convert ssh should succeed");
    }

    #[tokio::test]
    async fn update_active_with_default_header() {
        let server = MockServer::start().await;
        // Loose body match: parse_default_headers' exact JSON shape is
        // already covered by the pure-helper tests; here we just exercise
        // the Update handler's is_active + default_request_headers branches.
        Mock::given(method("PUT"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "svc-1" })),
            )
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Update {
            catalog: Default::default(),
            use_platform_key: false,
            use_own_key: false,
            credential_env: None,
            id: "svc-1".to_string(),
            label: None,
            endpoint_url: None,
            openapi_spec_url: None,
            recommended_skill: Vec::new(),
            clear_recommended_skills: false,
            node_id: None,
            no_node: false,
            active: true,
            inactive: false,
            admin_only: false,
            member_access: false,
            identity_propagation_mode: None,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            clear_identity_token_issuer: false,
            forward_access_token: None,
            inject_delegation_token: None,
            delegation_token_scope: None,
            default_header: vec!["x-api-version=v2".to_string()],
            clear_default_headers: false,
            ws_frame_preset: None,
            ws_frame_clear: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("update should succeed");
    }

    #[tokio::test]
    async fn add_ssh_posts_to_keys() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/keys"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-ssh", "slug": "ssh-box"
            })))
            .expect(1)
            .mount(&server)
            .await;

        // via_node as a UUID → resolve_node_id returns it without an API call.
        run(ServiceCommands::AddSsh {
            label: "SSH Box".to_string(),
            host: "10.0.0.1".to_string(),
            port: 22,
            cert_auth: true,
            node_key: false,
            principals: Some("ubuntu".to_string()),
            ttl: 30,
            via_node: "11111111-1111-1111-1111-111111111111".to_string(),
            org: None,
            admin_only: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("add-ssh should succeed");
    }
}

#[cfg(test)]
mod branch_tests {
    use super::*;
    use crate::test_support::{env_lock, mock_auth, mock_auth_with_output};
    use wiremock::matchers::{body_json, body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const NODE_UUID: &str = "11111111-1111-1111-1111-111111111111";

    fn catalog_add(uri: String, slug: &str, credential: Option<&str>) -> ServiceCommands {
        ServiceCommands::Add {
            catalog: Default::default(),
            platform_key: false,
            slug: Some(slug.to_string()),
            custom: false,
            custom_slug: None,
            twin_of: None,
            oauth: false,
            device_code: false,
            via_node: None,
            endpoint_url: None,
            label: None,
            auth_method: None,
            auth_key_name: None,
            credential: credential.map(str::to_string),
            credential_env: None,
            credential_file: None,
            scopes: vec![],
            oauth_client_id: None,
            oauth_client_secret: None,
            oauth_client_secret_env: None,
            copy_oauth_client_from: None,
            org: None,
            admin_only: false,
            openapi_spec_url: None,
            ws_frame_preset: None,
            ws_frame_clear: false,
            terminal: true,
            no_wait: false,
            auth: mock_auth(uri),
        }
    }

    #[tokio::test]
    async fn catalog_add_fetches_catalog_then_posts() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/catalog/openai"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "name": "OpenAI", "auth_method": "bearer", "auth_key_name": "Authorization"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/keys"))
            .and(body_partial_json(serde_json::json!({
                "service_slug": "openai", "credential": "sk-test"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "slug": "openai"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(catalog_add(server.uri(), "openai", Some("sk-test")))
            .await
            .expect("catalog add should succeed");
    }

    #[tokio::test]
    async fn catalog_add_rejects_unknown_slug() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/catalog/unknown"))
            .respond_with(ResponseTemplate::new(404).set_body_string("nope"))
            .mount(&server)
            .await;

        let result = run(catalog_add(server.uri(), "unknown", None)).await;
        assert!(result.is_err(), "unknown catalog slug must be rejected");
    }

    #[tokio::test]
    async fn rotate_credential_rejects_node_managed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "api_key_id": "ext-1", "credential_type": "node_managed"
            })))
            .mount(&server)
            .await;

        let result = run(ServiceCommands::RotateCredential {
            id: "svc-1".to_string(),
            credential_env: None,
            credential: Some("x".to_string()),
            auth: mock_auth(server.uri()),
        })
        .await;
        assert!(result.is_err(), "node-managed service must be rejected");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn rotate_credential_reads_env_var() {
        let _guard = env_lock().lock().unwrap_or_else(|err| err.into_inner());
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "id": "svc-1", "api_key_id": "ext-1" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/api-keys/external/ext-1"))
            .and(body_json(serde_json::json!({ "credential": "env-secret" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;

        // SAFETY: env mutation serialized by env_lock above.
        unsafe {
            std::env::set_var("NYXID_TEST_ROTATE_CRED", "env-secret");
        }
        let result = run(ServiceCommands::RotateCredential {
            id: "svc-1".to_string(),
            credential_env: Some("NYXID_TEST_ROTATE_CRED".to_string()),
            credential: None,
            auth: mock_auth(server.uri()),
        })
        .await;
        unsafe {
            std::env::remove_var("NYXID_TEST_ROTATE_CRED");
        }
        result.expect("rotate via env should succeed");
    }

    #[tokio::test]
    async fn route_via_node_sets_node_id() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "id": "svc-1", "user_service_id": "us-1" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/user-services/us-1"))
            .and(body_partial_json(
                serde_json::json!({ "node_id": NODE_UUID }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Route {
            id: "svc-1".to_string(),
            node: Some(NODE_UUID.to_string()),
            direct: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("route via node should succeed");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn credentials_reads_env_vars() {
        let _guard = env_lock().lock().unwrap_or_else(|err| err.into_inner());
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/catalog/lark"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "slug": "lark", "provider_config_id": "prov-1" }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/providers/prov-1/credentials"))
            .and(body_json(serde_json::json!({
                "client_id": "cid-env", "client_secret": "csecret-env"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;

        // SAFETY: env mutation serialized by env_lock above.
        unsafe {
            std::env::set_var("NYXID_TEST_CID", "cid-env");
            std::env::set_var("NYXID_TEST_CSECRET", "csecret-env");
        }
        let result = run(ServiceCommands::Credentials {
            slug: "lark".to_string(),
            client_id_env: Some("NYXID_TEST_CID".to_string()),
            client_id: None,
            client_secret_env: Some("NYXID_TEST_CSECRET".to_string()),
            client_secret: None,
            auth: mock_auth(server.uri()),
        })
        .await;
        unsafe {
            std::env::remove_var("NYXID_TEST_CID");
            std::env::remove_var("NYXID_TEST_CSECRET");
        }
        result.expect("credentials via env should succeed");
    }

    #[tokio::test]
    async fn service_preference_set_sends_version_and_reports_conflict() {
        const CATALOG: &str = "aaaaaaaa-aaaa-5aaa-8aaa-aaaaaaaaaaaa";
        const GROUP: &str = "catalog:aaaaaaaa-aaaa-5aaa-8aaa-aaaaaaaaaaaa";
        const ACTIVE: &str = "11111111-1111-4111-8111-111111111111";
        const OLD: &str = "22222222-2222-4222-8222-222222222222";
        for status in [200, 409] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v1/service-preferences"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!({"groups":[],"version":7,"updated_at":null}),
                    ),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET")).and(path("/api/v1/keys"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"keys":[{"id":OLD,"catalog_service_id":CATALOG,"slug":"same","is_active":false},{"id":ACTIVE,"catalog_service_id":CATALOG,"slug":"same","is_active":true}]}))).expect(1).mount(&server).await;
            Mock::given(method("PUT"))
                .and(path(format!("/api/v1/service-preferences/groups/{GROUP}")))
                .and(body_json(
                    serde_json::json!({"ordered":[ACTIVE],"expected_version":7}),
                ))
                .respond_with(ResponseTemplate::new(status).set_body_json(
                    serde_json::json!({"groups":[{"group":GROUP,"ordered":[ACTIVE]}],"version":8,"updated_at":null}),
                ))
                .expect(1)
                .mount(&server)
                .await;
            let result = run(ServiceCommands::Preference {
                command: ServicePreferenceCommands::Set {
                    group: GROUP.into(),
                    services: vec!["same".into()],
                    auth: mock_auth(server.uri()),
                },
            })
            .await;
            if status == 409 {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("preference order changed elsewhere; re-run")
                );
            } else {
                result.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn update_resolves_node_and_clears_openapi() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/keys/svc-1"))
            .and(body_partial_json(serde_json::json!({
                "endpoint_url": "https://new",
                "openapi_spec_url": "",
                "node_id": NODE_UUID
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "svc-1" })),
            )
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::Update {
            catalog: Default::default(),
            use_platform_key: false,
            use_own_key: false,
            credential_env: None,
            id: "svc-1".to_string(),
            label: None,
            endpoint_url: Some("https://new".to_string()),
            openapi_spec_url: Some(String::new()),
            recommended_skill: Vec::new(),
            clear_recommended_skills: false,
            node_id: Some(NODE_UUID.to_string()),
            no_node: false,
            active: false,
            inactive: false,
            admin_only: false,
            member_access: false,
            identity_propagation_mode: None,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            clear_identity_token_issuer: false,
            forward_access_token: None,
            inject_delegation_token: None,
            delegation_token_scope: None,
            default_header: vec![],
            clear_default_headers: false,
            ws_frame_preset: None,
            ws_frame_clear: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("update should succeed");
    }

    #[tokio::test]
    async fn convert_ssh_falls_back_to_service_list() {
        let server = MockServer::start().await;
        // Direct GET /keys/{slug} 404s → resolve via the /keys list.
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/myssh"))
            .respond_with(ResponseTemplate::new(404).set_body_string("nope"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "keys": [{"id": "svc-9", "slug": "myssh", "service_type": "ssh", "ssh_host": "h", "ssh_port": 22}]
            })))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/user-services/svc-9/ssh-auth-mode"))
            .and(body_json(serde_json::json!({ "mode": "proxy_only" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .expect(1)
            .mount(&server)
            .await;

        run(ServiceCommands::ConvertSsh {
            slug: "myssh".to_string(),
            to_node_key: false,
            to_cert: false,
            to_proxy_only: true,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("convert ssh via list fallback should succeed");
    }

    #[tokio::test]
    async fn show_table_ssh_service() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-ssh"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-ssh", "slug": "myssh", "label": "SSH Box",
                "service_type": "ssh", "endpoint_url": "-",
                "auth_method": "none", "auth_key_name": "-",
                "status": "active", "is_active": true,
                "ssh_host": "10.0.0.5", "ssh_port": 22,
                "ssh_ca_public_key": "ssh-rsa AAAA",
                "ssh_certificate_ttl_minutes": 30,
                "ssh_allowed_principals": ["ubuntu", "admin"]
            })))
            .mount(&server)
            .await;

        run(ServiceCommands::Show {
            catalog_admin: false,
            id: "svc-ssh".to_string(),
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("show ssh table should succeed");
    }

    #[tokio::test]
    async fn show_table_node_offline_warning() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "slug": "openai", "label": "OpenAI",
                "service_type": "http", "endpoint_url": "https://api.openai.com",
                "auth_method": "bearer", "auth_key_name": "Authorization",
                "status": "active", "is_active": true,
                "node_id": "node-123", "node_status": "offline",
                "credential_type": "node_managed"
            })))
            .mount(&server)
            .await;

        run(ServiceCommands::Show {
            catalog_admin: false,
            id: "svc-1".to_string(),
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("show with offline node should succeed");
    }

    #[tokio::test]
    async fn show_table_node_unknown_warning() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys/svc-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "slug": "openai", "label": "OpenAI",
                "service_type": "http", "endpoint_url": "https://api.openai.com",
                "auth_method": "bearer", "status": "active",
                "node_id": "node-123", "node_status": "unknown"
            })))
            .mount(&server)
            .await;

        run(ServiceCommands::Show {
            catalog_admin: false,
            id: "svc-1".to_string(),
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("show with unknown node should succeed");
    }

    #[tokio::test]
    async fn list_table_with_node_status_columns() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/keys"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "keys": [
                    {"id": "svc-1", "slug": "a", "label": "A", "endpoint_url": "u",
                     "node_id": "n1", "node_status": "online", "status": "active"},
                    {"id": "svc-2", "slug": "b", "label": "B", "endpoint_url": "u",
                     "node_id": "n2", "node_status": "offline"},
                    {"id": "svc-3", "slug": "c", "label": "C", "endpoint_url": "u",
                     "node_id": "n3", "node_status": "draining"},
                    {"id": "svc-4", "slug": "d", "label": "D", "endpoint_url": "u",
                     "node_id": "n4", "node_status": "unknown"},
                    {"id": "svc-5", "slug": "e", "label": "E", "endpoint_url": "u",
                     "node_id": "n5", "node_status": "inaccessible"}
                ]
            })))
            .mount(&server)
            .await;

        run(ServiceCommands::List {
            auth: mock_auth_with_output(server.uri(), OutputFormat::Table),
        })
        .await
        .expect("list with node statuses should succeed");
    }

    #[tokio::test]
    async fn update_clear_default_headers() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/keys/svc-1"))
            .and(body_partial_json(
                serde_json::json!({ "default_request_headers": null }),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "svc-1" })),
            )
            .mount(&server)
            .await;

        run(ServiceCommands::Update {
            catalog: Default::default(),
            use_platform_key: false,
            use_own_key: false,
            credential_env: None,
            id: "svc-1".to_string(),
            label: None,
            endpoint_url: None,
            openapi_spec_url: None,
            recommended_skill: Vec::new(),
            clear_recommended_skills: false,
            node_id: None,
            no_node: false,
            active: false,
            inactive: false,
            admin_only: false,
            member_access: false,
            identity_propagation_mode: None,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            clear_identity_token_issuer: false,
            forward_access_token: None,
            inject_delegation_token: None,
            delegation_token_scope: None,
            default_header: vec![],
            clear_default_headers: true,
            ws_frame_preset: None,
            ws_frame_clear: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("clear headers should succeed");
    }

    #[tokio::test]
    async fn update_no_node_sends_empty_string() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/keys/svc-1"))
            .and(body_partial_json(serde_json::json!({ "node_id": "" })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "svc-1" })),
            )
            .mount(&server)
            .await;

        run(ServiceCommands::Update {
            catalog: Default::default(),
            use_platform_key: false,
            use_own_key: false,
            credential_env: None,
            id: "svc-1".to_string(),
            label: None,
            endpoint_url: None,
            openapi_spec_url: None,
            recommended_skill: Vec::new(),
            clear_recommended_skills: false,
            node_id: None,
            no_node: true,
            active: false,
            inactive: false,
            admin_only: false,
            member_access: false,
            identity_propagation_mode: None,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            clear_identity_token_issuer: false,
            forward_access_token: None,
            inject_delegation_token: None,
            delegation_token_scope: None,
            default_header: vec![],
            clear_default_headers: false,
            ws_frame_preset: None,
            ws_frame_clear: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("no-node should succeed");
    }

    #[tokio::test]
    async fn update_inactive_flag() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/keys/svc-1"))
            .and(body_partial_json(serde_json::json!({ "is_active": false })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "svc-1" })),
            )
            .mount(&server)
            .await;

        run(ServiceCommands::Update {
            catalog: Default::default(),
            use_platform_key: false,
            use_own_key: false,
            credential_env: None,
            id: "svc-1".to_string(),
            label: None,
            endpoint_url: None,
            openapi_spec_url: None,
            recommended_skill: Vec::new(),
            clear_recommended_skills: false,
            node_id: None,
            no_node: false,
            active: false,
            inactive: true,
            admin_only: false,
            member_access: false,
            identity_propagation_mode: None,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            clear_identity_token_issuer: false,
            forward_access_token: None,
            inject_delegation_token: None,
            delegation_token_scope: None,
            default_header: vec![],
            clear_default_headers: false,
            ws_frame_preset: None,
            ws_frame_clear: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("inactive should succeed");
    }

    #[tokio::test]
    async fn update_admin_only_flag() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/keys/svc-1"))
            .and(body_partial_json(serde_json::json!({ "admin_only": true })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "svc-1" })),
            )
            .mount(&server)
            .await;

        run(ServiceCommands::Update {
            catalog: Default::default(),
            use_platform_key: false,
            use_own_key: false,
            credential_env: None,
            id: "svc-1".to_string(),
            label: None,
            endpoint_url: None,
            openapi_spec_url: None,
            recommended_skill: Vec::new(),
            clear_recommended_skills: false,
            node_id: None,
            no_node: false,
            active: false,
            inactive: false,
            admin_only: true,
            member_access: false,
            identity_propagation_mode: None,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            clear_identity_token_issuer: false,
            forward_access_token: None,
            inject_delegation_token: None,
            delegation_token_scope: None,
            default_header: vec![],
            clear_default_headers: false,
            ws_frame_preset: None,
            ws_frame_clear: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("admin-only update should succeed");
    }

    #[tokio::test]
    async fn add_with_org_includes_target_org_id() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/keys"))
            .and(body_partial_json(
                serde_json::json!({ "target_org_id": NODE_UUID, "admin_only": true }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "svc-1", "slug": "my-custom"
            })))
            .expect(1)
            .mount(&server)
            .await;

        // org as a UUID -> resolve_org_id returns it without an API call;
        // custom + auth_method=none + terminal forces the scripted path.
        run(ServiceCommands::Add {
            catalog: Default::default(),
            platform_key: false,
            slug: None,
            custom: true,
            custom_slug: Some("my-custom".to_string()),
            twin_of: None,
            oauth: false,
            device_code: false,
            via_node: None,
            endpoint_url: Some("https://api.example.com".to_string()),
            label: Some("My Custom".to_string()),
            auth_method: Some("none".to_string()),
            auth_key_name: None,
            credential: None,
            credential_env: None,
            credential_file: None,
            scopes: vec![],
            oauth_client_id: None,
            oauth_client_secret: None,
            oauth_client_secret_env: None,
            copy_oauth_client_from: None,
            org: Some(NODE_UUID.to_string()),
            admin_only: true,
            openapi_spec_url: None,
            ws_frame_preset: None,
            ws_frame_clear: false,
            terminal: true,
            no_wait: false,
            auth: mock_auth(server.uri()),
        })
        .await
        .expect("org add should succeed");
    }
}

pub(crate) fn credential_binding(service: &Value) -> &str {
    service["credential_binding"].as_str().unwrap_or_else(|| {
        if service["auto_connected"] == true && service["api_key_id"].is_null() {
            "platform"
        } else {
            "user"
        }
    })
}

fn display_preference(service: &Value) -> String {
    if service["is_active"] == false
        && let Some(position) = service["preference_position"].as_u64()
    {
        return format!("saved:{position}");
    }
    service["preference_rank"]
        .as_u64()
        .map_or_else(|| "-".into(), |rank| rank.to_string())
}

fn resolve_preference_ids(items: &[Value], requested: &[String]) -> Result<Vec<String>> {
    requested
        .iter()
        .map(|name| {
            let row = items
                .iter()
                .find(|row| row["id"].as_str() == Some(name))
                .or_else(|| {
                    items.iter().find(|row| {
                        row["slug"].as_str() == Some(name)
                            && row["is_active"].as_bool() == Some(true)
                    })
                })
                .or_else(|| items.iter().find(|row| row["slug"].as_str() == Some(name)))
                .with_context(|| format!("Unknown service '{name}'"))?;
            Ok(row["id"].as_str().context("Service has no id")?.to_string())
        })
        .collect()
}

async fn run_service_preference(command: ServicePreferenceCommands) -> Result<()> {
    let (auth, change, release) = match command {
        ServicePreferenceCommands::Show { auth, group } => {
            (auth, group.map(|group| (group, None)), false)
        }
        ServicePreferenceCommands::Set {
            auth,
            group,
            services,
        } => (auth, Some((group, Some(services))), false),
        ServicePreferenceCommands::Reset { auth, group } => {
            (auth, Some((group, Some(vec![]))), false)
        }
        ServicePreferenceCommands::ReleaseHidden { auth, yes } => {
            if !yes {
                if !std::io::stdin().is_terminal() {
                    bail!(
                        "Use --yes to confirm releasing unavailable preferences. Orders must be set again if access returns."
                    );
                }
                eprint!(
                    "Release unavailable preferences? Orders must be set again if access returns. [y/N] "
                );
                std::io::stderr().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                    bail!("Release cancelled");
                }
            }
            (auth, None, true)
        }
    };
    let mut api = if release {
        ApiClient::from_auth_with_credential_transport(&auth)?
    } else {
        ApiClient::from_auth_checked(&auth).await?
    };
    let current: Value = api.get("/service-preferences").await?;
    let inventory: Value = api.get("/keys").await?;
    let items = inventory["keys"]
        .as_array()
        .context("Invalid service inventory")?;
    let version = current["version"]
        .as_i64()
        .context("Invalid preference version")?;
    let result = if let Some((group, requested)) = change {
        let group = resolve_preference_group(items, &group)?;
        let catalog = validate_preference_group(&group)?;
        let group_items: Vec<_> = items
            .iter()
            .filter(|row| row["catalog_service_id"].as_str() == Some(catalog))
            .cloned()
            .collect();
        if requested.is_none() {
            let mut selected = current.clone();
            selected["groups"] = Value::Array(
                current["groups"]
                    .as_array()
                    .context("Invalid preference groups")?
                    .iter()
                    .filter(|row| row["group"] == group)
                    .cloned()
                    .collect(),
            );
            return print_preference(&auth.output, &selected, items);
        }
        let ids = resolve_preference_ids(&group_items, &requested.unwrap())?;
        let body = serde_json::json!({"ordered": ids, "expected_version": version});
        preference_write_result(
            api.put::<Value, _>(&format!("/service-preferences/groups/{group}"), &body)
                .await,
        )?
    } else if release {
        preference_write_result(
            api.delete_with_body::<Value, _>(
                "/service-preferences/hidden",
                &serde_json::json!({"expected_version": version}),
            )
            .await,
        )?
    } else {
        current
    };
    print_preference(&auth.output, &result, items)
}

fn print_preference(output: &OutputFormat, result: &Value, items: &[Value]) -> Result<()> {
    match output {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&result)?),
        OutputFormat::Table => {
            let mut table = Table::new();
            table.load_preset(UTF8_FULL_CONDENSED).set_header([
                "Group",
                "Position",
                "Discovery",
                "Slug",
                "Label",
                "ID",
                "Enabled",
            ]);
            for group in result["groups"]
                .as_array()
                .context("Invalid preference groups")?
            {
                let mut discovery_rank = 0;
                for (index, id) in group["ordered"]
                    .as_array()
                    .context("Invalid group order")?
                    .iter()
                    .enumerate()
                {
                    if let Some(row) = items.iter().find(|row| row["id"] == *id) {
                        let discovery = if row["is_active"] == false {
                            format!("saved:{}", index + 1)
                        } else if row["is_active"] == true && row["service_type"] == "http" {
                            discovery_rank += 1;
                            discovery_rank.to_string()
                        } else {
                            "-".to_string()
                        };
                        table.add_row([
                            group["group"].as_str().unwrap_or("-").to_string(),
                            (index + 1).to_string(),
                            discovery,
                            row["slug"].as_str().unwrap_or("-").into(),
                            row["label"].as_str().unwrap_or("-").into(),
                            id.as_str().unwrap_or("-").into(),
                            row["is_active"].as_bool().unwrap_or(false).to_string(),
                        ]);
                    }
                }
            }
            eprintln!("{table}");
        }
    }
    Ok(())
}

fn resolve_preference_group(items: &[Value], value: &str) -> Result<String> {
    if value.starts_with("catalog:") {
        return Ok(value.to_string());
    }
    let mut catalogs: Vec<_> = items
        .iter()
        .filter(|row| row["catalog_service_slug"].as_str() == Some(value))
        .filter_map(|row| row["catalog_service_id"].as_str())
        .collect();
    catalogs.sort_unstable();
    catalogs.dedup();
    if catalogs.len() != 1 {
        bail!("Unknown or ambiguous catalog group '{value}'; use catalog:<UUID>");
    }
    Ok(format!("catalog:{}", catalogs[0]))
}

fn validate_preference_group(group: &str) -> Result<&str> {
    let catalog = group
        .strip_prefix("catalog:")
        .context("Use --group catalog:<UUID>")?;
    let uuid = uuid::Uuid::parse_str(catalog).context("Use a canonical catalog group UUID")?;
    if uuid.to_string() != catalog
        || uuid.get_variant() != uuid::Variant::RFC4122
        || !(1..=8).contains(&uuid.get_version_num())
    {
        bail!("Use a canonical RFC-variant catalog UUID with version 1–8");
    }
    Ok(catalog)
}

fn preference_write_result(result: Result<Value>) -> Result<Value> {
    match result {
        Err(error)
            if error
                .downcast_ref::<crate::api::ApiError>()
                .is_some_and(|error| error.status() == reqwest::StatusCode::CONFLICT) =>
        {
            bail!("preference order changed elsewhere; re-run")
        }
        result => result,
    }
}

#[cfg(test)]
mod service_preference_tests {
    use super::*;
    #[test]
    fn service_preference_catalog_uuid_contract() {
        for id in [
            "00000000-0000-0000-0000-000000000000",
            "ffffffff-ffff-ffff-ffff-ffffffffffff",
            "aaaaaaaa-aaaa-9aaa-8aaa-aaaaaaaaaaaa",
            "aaaaaaaa-aaaa-4aaa-1aaa-aaaaaaaaaaaa",
            "AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA",
        ] {
            assert!(
                validate_preference_group(&format!("catalog:{id}")).is_err(),
                "{id}"
            );
        }
        for version in 1..=8 {
            let id = format!("aaaaaaaa-aaaa-{version}aaa-8aaa-aaaaaaaaaaaa");
            assert_eq!(
                validate_preference_group(&format!("catalog:{id}")).unwrap(),
                id
            );
        }
    }
    #[test]
    fn service_preference_resolves_active_slug_and_displays_rank() {
        let items = vec![
            serde_json::json!({"id":"old", "slug":"same", "is_active":false}),
            serde_json::json!({"id":"new", "slug":"same", "is_active":true, "preference_rank":2}),
        ];
        assert_eq!(
            resolve_preference_ids(&items, &["same".into(), "old".into()]).unwrap(),
            vec!["new", "old"]
        );
        assert!(resolve_preference_ids(&items, &["missing".into()]).is_err());
        assert_eq!(display_preference(&items[0]), "-");
        assert_eq!(display_preference(&items[1]), "2");
    }
}
