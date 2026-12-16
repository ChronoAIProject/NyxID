use anyhow::{Result, anyhow, ensure};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::{ApiClient, ApiError};
use crate::cli::OutputFormat;

pub async fn run(api: &mut ApiClient, output: OutputFormat) -> Result<()> {
    let path = if api.uses_agent_key_for_diagnostics() {
        "/users/me?view=identity"
    } else {
        "/users/me"
    };
    let user: Value = api
        .get(path)
        .await
        .map_err(|error| identity_error(api, error))?;
    if user.get("credential_type").is_some()
        || user.get("agent_key_id").is_some()
        || user.get("allow_all_services").is_some()
        || user.get("allowed_service_ids").is_some()
    {
        let identity: AgentKeyIdentity = serde_json::from_value(user)
            .map_err(|_| anyhow!("The server returned an invalid Agent Key identity"))?;
        return identity.render(output);
    }
    match output {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&user)?);
        }
        OutputFormat::Table => {
            let id = user["id"].as_str().unwrap_or("-");
            let email = user["email"].as_str().unwrap_or("-");
            let name = user["display_name"].as_str().unwrap_or("-");
            // Backend includes a derived `role` string ("admin" / "operator"
            // / "user"); fall back to the legacy `is_admin` flag for older
            // backends that haven't been redeployed yet.
            let role = user["role"].as_str().unwrap_or_else(|| {
                if user["is_admin"].as_bool().unwrap_or(false) {
                    "admin"
                } else {
                    "user"
                }
            });
            let mfa = if user["mfa_enabled"].as_bool().unwrap_or(false) {
                "enabled"
            } else {
                "disabled"
            };
            let verified = if user["email_verified"].as_bool().unwrap_or(false) {
                "yes"
            } else {
                "no"
            };

            eprintln!("User ID:  {id}");
            eprintln!("Email:    {email}");
            eprintln!("Name:     {name}");
            eprintln!("Role:     {role}");
            eprintln!("MFA:      {mfa}");
            eprintln!("Verified: {verified}");
        }
    }

    Ok(())
}

const KEY_REJECTED: &str =
    "The Agent Key was rejected. Ask the key owner to check its validity and renew or replace it.";

#[derive(Debug, thiserror::Error)]
#[error("{KEY_REJECTED}")]
pub(crate) struct SavedAgentKeyRejected;

fn identity_error(api: &ApiClient, error: anyhow::Error) -> anyhow::Error {
    if api.is_agent_key_auth()
        && error
            .downcast_ref::<crate::auth::ReauthRequired>()
            .is_some_and(|rejected| rejected.code == "agent_key_rejected")
    {
        return SavedAgentKeyRejected.into();
    }
    let Some(http) = error.downcast_ref::<ApiError>() else {
        return error;
    };
    if !api.uses_agent_key_for_diagnostics() {
        return error;
    }
    let message = match http.status() {
        StatusCode::UNAUTHORIZED => KEY_REJECTED,
        StatusCode::FORBIDDEN => {
            "The Agent Key was denied. Ask the key owner to check its access and re-grant it if needed."
        }
        StatusCode::TOO_MANY_REQUESTS => {
            "The Agent Key is rate limited. Retry later or ask the key owner to check its rate limit."
        }
        _ => return error,
    };
    ApiError::new("/users/me", http.status(), message.into()).into()
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum AgentKeyCredentialType {
    AgentKey,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum IdentityStatus {
    Active,
}

#[derive(Deserialize, Serialize)]
struct AgentKeyIdentity {
    id: String,
    credential_type: AgentKeyCredentialType,
    agent_key_id: String,
    scopes: Vec<String>,
    allow_all_services: bool,
    allowed_service_ids: Vec<String>,
    status: IdentityStatus,
}

impl AgentKeyIdentity {
    fn render(self, output: OutputFormat) -> Result<()> {
        ensure!(
            !self.allow_all_services || self.allowed_service_ids.is_empty(),
            "The server returned an invalid Agent Key service grant"
        );
        match output {
            OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&self)?),
            OutputFormat::Table => {
                let services = if self.allow_all_services {
                    "All services; execution restrictions still apply".to_owned()
                } else {
                    grant_list(&self.allowed_service_ids)
                };
                let status = match self.status {
                    IdentityStatus::Active => "active",
                };
                eprintln!("Authentication: Agent Key");
                eprintln!("Subject ID: {}", self.id);
                eprintln!("Agent Key ID: {}", self.agent_key_id);
                eprintln!("Scopes: {}", grant_list(&self.scopes));
                eprintln!("Services: {services}");
                eprintln!("Status: {status}");
            }
        }
        Ok(())
    }
}

fn grant_list(grants: &[String]) -> String {
    if grants.is_empty() {
        "None".to_owned()
    } else {
        grants.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn whoami_fetches_user_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/users/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "u1", "email": "a@b.com", "display_name": "Alice",
                "role": "admin", "mfa_enabled": true, "email_verified": true
            })))
            .expect(1)
            .mount(&server)
            .await;

        let mut api = ApiClient::new(&server.uri(), "test-token".to_string()).unwrap();
        run(&mut api, OutputFormat::Json)
            .await
            .expect("whoami json should succeed");
    }

    #[tokio::test]
    async fn whoami_table_uses_role_fallback() {
        let server = MockServer::start().await;
        // No `role`/`is_admin`/`mfa_enabled` → exercises the fallback branches.
        Mock::given(method("GET"))
            .and(path("/api/v1/users/me"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "id": "u1", "email": "a@b.com" })),
            )
            .mount(&server)
            .await;

        let mut api = ApiClient::new(&server.uri(), "test-token".to_string()).unwrap();
        run(&mut api, OutputFormat::Table)
            .await
            .expect("whoami table should succeed");
    }

    #[tokio::test]
    async fn whoami_table_is_admin_true_fallback() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/users/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "u1", "email": "a@b.com", "is_admin": true, "mfa_enabled": true,
                "email_verified": true, "display_name": "Admin User"
            })))
            .mount(&server)
            .await;

        let mut api = ApiClient::new(&server.uri(), "test-token".to_string()).unwrap();
        run(&mut api, OutputFormat::Table)
            .await
            .expect("whoami admin fallback should succeed");
    }
}
