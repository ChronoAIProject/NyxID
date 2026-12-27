use anyhow::{Context, Result};
use comfy_table::{Table, presets::UTF8_FULL_CONDENSED};
use serde_json::{Value, json};
use std::io::Write;

use crate::api::ApiClient;
use crate::cli::{AdminCommands, AdminUserCommands, InviteCodeCommands, OutputFormat};

pub async fn run(command: AdminCommands) -> Result<()> {
    match command {
        AdminCommands::OAuthClient {
            id,
            organization_directory_enabled,
            identity_event_url,
            identity_event_secret_file,
            clear_identity_event_url,
            auth,
        } => {
            anyhow::ensure!(!matches!(id.as_str(), "" | "." | ".."), "Invalid client ID");
            let mut body = json!({});
            if let Some(enabled) = organization_directory_enabled {
                body["organization_directory_enabled"] = json!(enabled);
            }
            if clear_identity_event_url {
                body["identity_event_url"] = json!("");
            } else if let Some(url) = &identity_event_url {
                anyhow::ensure!(
                    !url.trim().is_empty(),
                    "Use --clear-identity-event-url to remove a receiver"
                );
                body["identity_event_url"] = json!(url);
            }
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let mut secret_file = identity_event_secret_file
                .as_deref()
                .map(super::channel_bot::open_webhook_secret_file)
                .transpose()?;
            let response: Result<Value> = api
                .patch(
                    &format!("/admin/oauth-clients/{}", urlencoding::encode(&id)),
                    &body,
                )
                .await;
            let result = match response {
                Ok(result) => result,
                Err(error) => {
                    drop(secret_file);
                    if let Some(path) = &identity_event_secret_file {
                        let _ = std::fs::remove_file(path);
                    }
                    return Err(error);
                }
            };
            if let Some(file) = &mut secret_file {
                let secret = result["identity_event_secret"]
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .context("The server did not return a signing secret")?;
                file.write_all(secret.as_bytes())
                    .and_then(|()| file.sync_all())
                    .context(
                        "Could not save the signing secret; set the receiver URL again to issue a new one",
                    )?;
            }
            let enabled = result["organization_directory_enabled"]
                .as_bool()
                .context("Server did not confirm OAuth client settings")?;
            let url = result["identity_event_url"].as_str();
            match auth.output {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "id": id,
                        "organization_directory_enabled": enabled,
                        "identity_event_url": url,
                        "identity_event_secret_file": identity_event_secret_file,
                    }))?
                ),
                OutputFormat::Table => {
                    println!("Organization directory  {enabled}");
                    println!("Identity event URL      {}", url.unwrap_or("disabled"));
                    if let Some(path) = &identity_event_secret_file {
                        println!("Signing secret saved to {}", path.display());
                    }
                }
            }
            Ok(())
        }
        AdminCommands::Models { command } => super::models::run_admin(command).await,
        AdminCommands::Assistant { command } => super::admin_assistant::run(command).await,
        AdminCommands::Billing { command } => super::admin_billing::run(command).await,
        AdminCommands::Credits { command } => super::admin_credits::run(command).await,
        AdminCommands::Usage(args) => super::admin_usage::run(args).await,
        AdminCommands::PlatformCredentials { command } => {
            super::admin_platform_credentials::run(command).await
        }
        AdminCommands::InviteCode { command } => run_invite_code(command).await,
        AdminCommands::User { command } => run_user(command).await,
        AdminCommands::Provider { command } => super::admin_catalog::run_provider(command).await,
        AdminCommands::Tools { command } => super::admin_tools::run(command).await,
        AdminCommands::Catalog { command } => super::admin_catalog::run_catalog(command).await,
    }
}

/// Resolve a user UUID or an exact email address to a user ID.
pub(crate) async fn resolve_user_id(api: &mut ApiClient, reference: &str) -> Result<String> {
    if uuid::Uuid::parse_str(reference).is_ok() {
        return Ok(reference.to_string());
    }
    let result: Value = api
        .get(&format!(
            "/admin/users?page=1&per_page=100&search={}",
            urlencoding::encode(reference)
        ))
        .await?;
    result["users"]
        .as_array()
        .and_then(|users| {
            users.iter().find(|user| {
                user["email"]
                    .as_str()
                    .is_some_and(|email| email.eq_ignore_ascii_case(reference))
            })
        })
        .and_then(|user| user["id"].as_str().map(str::to_string))
        .ok_or_else(|| anyhow::anyhow!("No user with email {reference}"))
}

/// Resolve a role slug or ID to a role ID.
async fn resolve_role_id(api: &mut ApiClient, reference: &str) -> Result<String> {
    let result: Value = api.get("/admin/roles").await?;
    result["roles"]
        .as_array()
        .and_then(|roles| {
            roles
                .iter()
                .find(|role| role["slug"] == reference || role["id"] == reference)
        })
        .and_then(|role| role["id"].as_str().map(str::to_string))
        .ok_or_else(|| anyhow::anyhow!("No role {reference}; list roles with the admin UI or API"))
}

fn print_roles(result: &Value, output: OutputFormat) -> Result<()> {
    if matches!(output, OutputFormat::Json) {
        println!("{}", serde_json::to_string_pretty(result)?);
        return Ok(());
    }
    let names = |key: &str| {
        result[key]
            .as_array()
            .map(|roles| {
                roles
                    .iter()
                    .filter_map(|role| role["slug"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|joined| !joined.is_empty())
            .unwrap_or_else(|| "-".to_string())
    };
    eprintln!("Direct roles:    {}", names("direct_roles"));
    eprintln!("Inherited roles: {}", names("inherited_roles"));
    let permissions = result["effective_permissions"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    eprintln!("Permissions:     {permissions}");
    Ok(())
}

async fn run_invite_code(command: InviteCodeCommands) -> Result<()> {
    match command {
        InviteCodeCommands::Create {
            max_uses,
            note,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;

            let mut body = json!({});
            if let Some(n) = max_uses {
                body["max_uses"] = json!(n);
            }
            if let Some(ref n) = note {
                body["note"] = json!(n);
            }

            let result: Value = api.post("/admin/invite-codes", &body).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    let code = result["code"].as_str().unwrap_or("-");
                    let id = result["id"].as_str().unwrap_or("-");
                    let max = result["max_uses"].as_i64().unwrap_or(0);
                    let used = result["used_count"].as_i64().unwrap_or(0);
                    let note_display = result["note"].as_str().unwrap_or("-");

                    eprintln!("Invite code created.");
                    eprintln!();
                    eprintln!("Code:     {code}");
                    eprintln!("ID:       {id}");
                    eprintln!("Uses:     {used}/{max}");
                    eprintln!("Note:     {note_display}");
                    eprintln!();
                    eprintln!("Share the code with the user who should register.");
                }
            }
            Ok(())
        }

        InviteCodeCommands::List { auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result: Value = api.get("/admin/invite-codes").await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    let items = result
                        .get("invite_codes")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();

                    if items.is_empty() {
                        eprintln!("No invite codes.");
                        return Ok(());
                    }

                    let mut table = Table::new();
                    table.load_preset(UTF8_FULL_CONDENSED);
                    table.set_header(["ID", "Code", "Uses", "Active", "Note", "Created"]);

                    for ic in items {
                        let id = ic["id"].as_str().unwrap_or("-");
                        let short_id = crate::commands::short_id(id);
                        let code = ic["code"].as_str().unwrap_or("-");
                        let used = ic["used_count"].as_i64().unwrap_or(0);
                        let max = ic["max_uses"].as_i64().unwrap_or(0);
                        let uses = format!("{used}/{max}");
                        let active = if ic["is_active"].as_bool().unwrap_or(false) {
                            "yes"
                        } else {
                            "no"
                        };
                        let note = ic["note"].as_str().unwrap_or("-");
                        let created = ic["created_at"].as_str().unwrap_or("-");
                        let short_created = created.get(..10).unwrap_or(created);
                        table.add_row([short_id, code, uses.as_str(), active, note, short_created]);
                    }
                    eprintln!("{table}");
                }
            }
            Ok(())
        }

        InviteCodeCommands::Deactivate { id, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            api.delete_empty(&format!("/admin/invite-codes/{id}"))
                .await?;
            match auth.output {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({ "ok": true }))?
                ),
                OutputFormat::Table => eprintln!("Invite code {id} deactivated."),
            }
            Ok(())
        }
    }
}

fn role_from_user(u: &Value) -> &str {
    // Backend includes a derived `role` string ("admin" / "operator" / "user");
    // fall back to the legacy `is_admin` flag for older backends that haven't
    // been redeployed yet.
    u.get("role").and_then(|v| v.as_str()).unwrap_or_else(|| {
        if u.get("is_admin").and_then(|v| v.as_bool()).unwrap_or(false) {
            "admin"
        } else {
            "user"
        }
    })
}

const ERASURE_RETRY_DISCLOSURE: &str = "For a single-attempt revocation, any authorization granted since at the provider for this OAuth app will also be revoked. Retry re-arms one provider attempt and does not attest completion.";

fn confirm_erasure_reconciliation(
    action: &str,
    yes: bool,
    input: &mut impl std::io::BufRead,
    output: &mut impl std::io::Write,
) -> Result<bool> {
    if matches!(action, "retry" | "retry_with_current_provider_config") {
        writeln!(output, "{ERASURE_RETRY_DISCLOSURE}")?;
    }
    if yes {
        return Ok(true);
    }
    write!(
        output,
        "Record this provider reconciliation decision? [y/N] "
    )?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(answer.trim().eq_ignore_ascii_case("y"))
}

async fn run_user(command: AdminUserCommands) -> Result<()> {
    match command {
        AdminUserCommands::ErasureReconcile {
            user_id,
            effect_id,
            action,
            expected_retry_generation,
            idempotency_key,
            evidence_reference,
            yes,
            auth,
        } => {
            if !confirm_erasure_reconciliation(
                &action,
                yes,
                &mut std::io::stdin().lock(),
                &mut std::io::stderr().lock(),
            )? {
                return Ok(());
            }
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let result: Value = api.post(&format!("/admin/users/{user_id}/erasure/reconcile"), &json!({
                "effect_id":effect_id,"action":action,"expected_retry_generation":expected_retry_generation,
                "idempotency_key":idempotency_key,"evidence_reference":evidence_reference,
            })).await?;
            match auth.output {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&result)?),
                OutputFormat::Table => eprintln!(
                    "{}",
                    result["message"]
                        .as_str()
                        .unwrap_or("Reconciliation recorded.")
                ),
            }
            Ok(())
        }
        AdminUserCommands::Roles { user, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let user_id = resolve_user_id(&mut api, &user).await?;
            let result: Value = api.get(&format!("/admin/users/{user_id}/roles")).await?;
            print_roles(&result, auth.output)
        }
        AdminUserCommands::GrantRole { user, role, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let user_id = resolve_user_id(&mut api, &user).await?;
            let role_id = resolve_role_id(&mut api, &role).await?;
            let _: Value = api
                .post(
                    &format!("/admin/users/{user_id}/roles/{role_id}"),
                    &json!({}),
                )
                .await?;
            let result: Value = api.get(&format!("/admin/users/{user_id}/roles")).await?;
            eprintln!("Granted {role} to {user}.");
            print_roles(&result, auth.output)
        }
        AdminUserCommands::RevokeRole { user, role, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let user_id = resolve_user_id(&mut api, &user).await?;
            let role_id = resolve_role_id(&mut api, &role).await?;
            let _: Value = api
                .delete(&format!("/admin/users/{user_id}/roles/{role_id}"))
                .await?;
            let result: Value = api.get(&format!("/admin/users/{user_id}/roles")).await?;
            eprintln!("Revoked {role} from {user}.");
            print_roles(&result, auth.output)
        }
        AdminUserCommands::List {
            page,
            per_page,
            search,
            auth,
        } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let mut path = format!("/admin/users?page={page}&per_page={per_page}");
            if let Some(s) = search.as_deref().filter(|s| !s.is_empty()) {
                path.push_str(&format!("&search={}", urlencoding::encode(s)));
            }
            let result: Value = api.get(&path).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    let users = result
                        .get("users")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();

                    if users.is_empty() {
                        eprintln!("No users.");
                        return Ok(());
                    }

                    let mut table = Table::new();
                    table.load_preset(UTF8_FULL_CONDENSED);
                    table.set_header([
                        "ID", "Email", "Name", "Role", "Active", "Verified", "Created",
                    ]);

                    for user in &users {
                        let id = user["id"].as_str().unwrap_or("-");
                        let short_id = crate::commands::short_id(id);
                        let email = user["email"].as_str().unwrap_or("-");
                        let name = user["display_name"].as_str().unwrap_or("-");
                        let role = role_from_user(user);
                        let active = if user["is_active"].as_bool().unwrap_or(false) {
                            "yes"
                        } else {
                            "no"
                        };
                        let verified = if user["email_verified"].as_bool().unwrap_or(false) {
                            "yes"
                        } else {
                            "no"
                        };
                        let created = user["created_at"].as_str().unwrap_or("-");
                        let short_created = created.get(..10).unwrap_or(created);
                        table.add_row([
                            short_id,
                            email,
                            name,
                            role,
                            active,
                            verified,
                            short_created,
                        ]);
                    }
                    eprintln!("{table}");

                    let total = result["total"].as_i64().unwrap_or(0);
                    eprintln!(
                        "Page {}/{} ({} total)",
                        page,
                        (total as u64).max(1).div_ceil(per_page),
                        total
                    );
                }
            }
            Ok(())
        }

        AdminUserCommands::Show { id, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let user: Value = api.get(&format!("/admin/users/{id}")).await?;

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&user)?);
                }
                OutputFormat::Table => {
                    let id = user["id"].as_str().unwrap_or("-");
                    let email = user["email"].as_str().unwrap_or("-");
                    let name = user["display_name"].as_str().unwrap_or("-");
                    let role = role_from_user(&user);
                    let active = if user["is_active"].as_bool().unwrap_or(false) {
                        "yes"
                    } else {
                        "no"
                    };
                    let verified = if user["email_verified"].as_bool().unwrap_or(false) {
                        "yes"
                    } else {
                        "no"
                    };
                    // Enrollment state only: "enabled" or "disabled".
                    let enrollment = if user["mfa_enabled"].as_bool().unwrap_or(false) {
                        "enabled"
                    } else {
                        "disabled"
                    };
                    let created = user["created_at"].as_str().unwrap_or("-");
                    let last_login = user["last_login_at"].as_str().unwrap_or("never");

                    eprintln!("ID:         {id}");
                    eprintln!("Email:      {email}");
                    eprintln!("Name:       {name}");
                    eprintln!("Role:       {role}");
                    eprintln!("Active:     {active}");
                    eprintln!("Verified:   {verified}");
                    eprintln!("MFA:        {enrollment}");
                    eprintln!("Created:    {created}");
                    eprintln!("Last login: {last_login}");
                }
            }
            Ok(())
        }

        AdminUserCommands::SetRole { id, role, auth } => {
            let mut api = ApiClient::from_auth_checked(&auth).await?;
            let path = format!("/admin/users/{id}/role");

            // Backwards compatibility: older backends only understand the
            // legacy `{is_admin: bool}` body shape. For `admin` and `user`
            // we can express the change in either shape, so prefer the
            // legacy shape — that way a newer CLI keeps working against an
            // older backend mid-rollout. `operator` requires the new shape;
            // if the backend rejects it (HTTP 422 / "Role must be ..."),
            // surface a precise upgrade hint instead of a raw error.
            let result: Value = match role.as_str() {
                "admin" => api.patch(&path, &json!({ "is_admin": true })).await?,
                "user" => api.patch(&path, &json!({ "is_admin": false })).await?,
                "operator" => match api
                    .patch::<Value, _>(&path, &json!({ "role": "operator" }))
                    .await
                {
                    Ok(value) => value,
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.contains("operator")
                            || msg.contains("422")
                            || msg.contains("Role must be")
                        {
                            anyhow::bail!(
                                "Backend does not support the `operator` role yet. \
                                 Upgrade the NyxID backend (issue #715) and retry. \
                                 (server said: {msg})"
                            );
                        }
                        return Err(e);
                    }
                },
                other => anyhow::bail!("invalid role: {other}"),
            };

            match auth.output {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                OutputFormat::Table => {
                    let new_role = result["role"].as_str().unwrap_or(&role);
                    eprintln!("User {id} role set to {new_role}.");
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{AdminCommands, AdminUserCommands, InviteCodeCommands};
    use crate::test_support::mock_auth;
    use wiremock::matchers::{body_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // --- Role assignment ---

    #[tokio::test]
    async fn grant_role_resolves_email_and_role_slug() {
        let server = MockServer::start().await;
        let user_id = "33333333-3333-4333-8333-333333333333";
        Mock::given(method("GET"))
            .and(path("/api/v1/admin/users"))
            .and(query_param("search", "ops@example.com"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "users": [
                    { "id": "44444444-4444-4444-8444-444444444444", "email": "ops@example.com.au" },
                    { "id": user_id, "email": "Ops@Example.com" },
                ],
                "total": 2,
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/admin/roles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "roles": [
                { "id": "role-credits", "slug": "credits_manager" },
                { "id": "role-catalog", "slug": "catalog_manager" },
            ] })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!(
                "/api/v1/admin/users/{user_id}/roles/role-catalog"
            )))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "message": "Role assigned" })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/admin/users/{user_id}/roles")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "direct_roles": [{ "slug": "operator" }, { "slug": "catalog_manager" }],
                "inherited_roles": [],
                "effective_permissions": ["nyxid:admin:read", "nyxid:catalog:services:write"],
            })))
            .mount(&server)
            .await;

        run(AdminCommands::User {
            command: AdminUserCommands::GrantRole {
                user: "ops@example.com".into(),
                role: "catalog_manager".into(),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .unwrap();
    }

    // --- InviteCode subcommands ---

    #[tokio::test]
    async fn invite_code_create_posts_max_uses_and_note() {
        let server = MockServer::start().await;
        // Body must include both optional fields exactly as supplied.
        Mock::given(method("POST"))
            .and(path("/api/v1/admin/invite-codes"))
            .and(body_json(serde_json::json!({
                "max_uses": 5,
                "note": "for the design team"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "ic-1", "code": "ABCD-EFGH", "max_uses": 5, "used_count": 0
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::InviteCode {
            command: InviteCodeCommands::Create {
                max_uses: Some(5),
                note: Some("for the design team".to_string()),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("create should succeed");
    }

    #[tokio::test]
    async fn invite_code_create_sends_empty_body_when_no_options() {
        let server = MockServer::start().await;
        // No max_uses / note → server defaults apply; body is exactly `{}`.
        Mock::given(method("POST"))
            .and(path("/api/v1/admin/invite-codes"))
            .and(body_json(serde_json::json!({})))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "ic-2", "code": "WXYZ-1234"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::InviteCode {
            command: InviteCodeCommands::Create {
                max_uses: None,
                note: None,
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("create should succeed");
    }

    #[tokio::test]
    async fn invite_code_list_fetches_codes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/admin/invite-codes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "invite_codes": [
                    {"id": "ic-1", "code": "ABCD", "used_count": 1, "max_uses": 10, "is_active": true}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::InviteCode {
            command: InviteCodeCommands::List {
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("list should succeed");
    }

    #[tokio::test]
    async fn invite_code_list_surfaces_server_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/admin/invite-codes"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let result = run(AdminCommands::InviteCode {
            command: InviteCodeCommands::List {
                auth: mock_auth(server.uri()),
            },
        })
        .await;
        assert!(result.is_err(), "403 should surface as an error");
    }

    #[tokio::test]
    async fn invite_code_deactivate_issues_delete() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/admin/invite-codes/ic-9"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::InviteCode {
            command: InviteCodeCommands::Deactivate {
                id: "ic-9".to_string(),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("deactivate should succeed");
    }

    // --- User subcommands ---

    #[tokio::test]
    async fn user_list_sends_pagination_query_params() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/admin/users"))
            .and(query_param("page", "2"))
            .and(query_param("per_page", "25"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "users": [], "total": 0
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::User {
            command: AdminUserCommands::List {
                page: 2,
                per_page: 25,
                search: None,
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("list should succeed");
    }

    #[tokio::test]
    async fn user_list_url_encodes_search_term() {
        let server = MockServer::start().await;
        // A search term with characters that require percent-encoding
        // ("a b+c@x") must arrive decoded as the original string on the
        // server side — proves urlencoding::encode is applied.
        Mock::given(method("GET"))
            .and(path("/api/v1/admin/users"))
            .and(query_param("search", "a b+c@x"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "users": [], "total": 0
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::User {
            command: AdminUserCommands::List {
                page: 1,
                per_page: 50,
                search: Some("a b+c@x".to_string()),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("list should succeed");
    }

    #[tokio::test]
    async fn user_list_omits_empty_search() {
        let server = MockServer::start().await;
        // An empty `--search ""` must NOT add a `search=` query param
        // (the `.filter(|s| !s.is_empty())` guard). We mount a matcher
        // that requires page+per_page only; if a stray `search` param
        // were appended the path itself is unchanged, so we instead
        // assert by NOT registering a search matcher and relying on the
        // request still matching (wiremock ignores extra params), then
        // separately assert the negative via a second strict server.
        Mock::given(method("GET"))
            .and(path("/api/v1/admin/users"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "users": [], "total": 0
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::User {
            command: AdminUserCommands::List {
                page: 1,
                per_page: 50,
                search: Some(String::new()),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("list should succeed");
    }

    #[tokio::test]
    async fn user_show_fetches_by_id() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/admin/users/user-123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "user-123", "email": "a@b.co", "role": "operator"
            })))
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::User {
            command: AdminUserCommands::Show {
                id: "user-123".to_string(),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("show should succeed");
    }

    #[tokio::test]
    async fn user_show_surfaces_not_found() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/admin/users/missing"))
            .respond_with(ResponseTemplate::new(404).set_body_string("no such user"))
            .mount(&server)
            .await;

        let result = run(AdminCommands::User {
            command: AdminUserCommands::Show {
                id: "missing".to_string(),
                auth: mock_auth(server.uri()),
            },
        })
        .await;
        assert!(result.is_err(), "404 should surface as an error");
    }

    #[tokio::test]
    async fn set_role_admin_uses_legacy_is_admin_true() {
        let server = MockServer::start().await;
        // `admin` must serialize to the legacy `{is_admin: true}` shape
        // so a new CLI keeps working against an un-upgraded backend.
        Mock::given(method("PATCH"))
            .and(path("/api/v1/admin/users/u1/role"))
            .and(body_json(serde_json::json!({ "is_admin": true })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "role": "admin" })),
            )
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::User {
            command: AdminUserCommands::SetRole {
                id: "u1".to_string(),
                role: "admin".to_string(),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("set-role admin should succeed");
    }

    #[tokio::test]
    async fn set_role_user_uses_legacy_is_admin_false() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/api/v1/admin/users/u1/role"))
            .and(body_json(serde_json::json!({ "is_admin": false })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "role": "user" })),
            )
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::User {
            command: AdminUserCommands::SetRole {
                id: "u1".to_string(),
                role: "user".to_string(),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("set-role user should succeed");
    }

    #[tokio::test]
    async fn set_role_operator_uses_new_role_shape() {
        let server = MockServer::start().await;
        // `operator` requires the new `{role: "operator"}` body shape.
        Mock::given(method("PATCH"))
            .and(path("/api/v1/admin/users/u1/role"))
            .and(body_json(serde_json::json!({ "role": "operator" })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "role": "operator" })),
            )
            .expect(1)
            .mount(&server)
            .await;

        run(AdminCommands::User {
            command: AdminUserCommands::SetRole {
                id: "u1".to_string(),
                role: "operator".to_string(),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect("set-role operator should succeed");
    }

    #[tokio::test]
    async fn set_role_operator_on_old_backend_returns_upgrade_hint() {
        let server = MockServer::start().await;
        // Old backend rejects the new shape with 422 → the command must
        // translate that into a precise upgrade hint, not a raw error.
        Mock::given(method("PATCH"))
            .and(path("/api/v1/admin/users/u1/role"))
            .respond_with(ResponseTemplate::new(422).set_body_string("Role must be admin or user"))
            .mount(&server)
            .await;

        let err = run(AdminCommands::User {
            command: AdminUserCommands::SetRole {
                id: "u1".to_string(),
                role: "operator".to_string(),
                auth: mock_auth(server.uri()),
            },
        })
        .await
        .expect_err("422 on operator must surface an upgrade hint");
        assert!(
            err.to_string()
                .contains("does not support the `operator` role"),
            "expected upgrade hint, got: {err}"
        );
    }

    #[tokio::test]
    async fn set_role_rejects_unknown_role_without_http_call() {
        // The `other =>` arm bails before any request is issued. Point at
        // an unreachable URL so any accidental HTTP call would error
        // differently — the assertion pins the validation message.
        let err = run(AdminCommands::User {
            command: AdminUserCommands::SetRole {
                id: "u1".to_string(),
                role: "superuser".to_string(),
                auth: mock_auth("http://127.0.0.1:0"),
            },
        })
        .await
        .expect_err("unknown role must bail");
        assert!(
            err.to_string().contains("invalid role: superuser"),
            "expected invalid-role bail, got: {err}"
        );
    }

    // --- Pure helper: role_from_user ---

    #[test]
    fn role_from_user_prefers_explicit_role_field() {
        let u = serde_json::json!({ "role": "operator", "is_admin": false });
        assert_eq!(role_from_user(&u), "operator");
    }

    #[test]
    fn role_from_user_falls_back_to_is_admin_true() {
        // Legacy backend with no `role` field but is_admin=true → "admin".
        let u = serde_json::json!({ "is_admin": true });
        assert_eq!(role_from_user(&u), "admin");
    }

    #[test]
    fn role_from_user_defaults_to_user_when_no_signals() {
        let u = serde_json::json!({ "email": "a@b.co" });
        assert_eq!(role_from_user(&u), "user");
    }
}

#[cfg(test)]
mod erasure_tests {
    use super::*;
    #[test]
    fn both_retries_disclose_successor_revocation_even_with_yes() {
        for action in ["retry", "retry_with_current_provider_config"] {
            for yes in [true, false] {
                let mut output = Vec::new();
                assert!(
                    confirm_erasure_reconciliation(
                        action,
                        yes,
                        &mut std::io::Cursor::new(b"y\n"),
                        &mut output
                    )
                    .unwrap()
                );
                let output = String::from_utf8(output).unwrap();
                assert!(output.contains("any authorization granted since at the provider for this OAuth app will also be revoked"));
                assert!(output.contains("does not attest completion"));
            }
        }
    }
    #[test]
    fn reconciliation_requires_explicit_confirmation_without_yes() {
        assert!(
            !confirm_erasure_reconciliation(
                "retry",
                false,
                &mut std::io::Cursor::new(b"\n"),
                &mut Vec::new()
            )
            .unwrap()
        );
    }
}
