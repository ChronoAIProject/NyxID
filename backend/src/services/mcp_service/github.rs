//! GitHub request validation, card summaries and provider error guidance.
use super::{AppError, AppResult, McpToolEndpoint};
use crate::services::catalog_spec_registry::{GITHUB_CONTENTS, GITHUB_MERGE};
use serde_json::{Value, json};

pub(crate) mod job_log;
mod refs;
pub(crate) use refs::{Branch, RefUpdate, validate_ref_body};

const DISPATCH: &str = "/repos/{owner}/{repo}/actions/workflows/{workflow_id}/dispatches";
pub(crate) const PENDING: &str = "/repos/{owner}/{repo}/actions/runs/{run_id}/pending_deployments";
const UPDATE_BRANCH: &str = "/repos/{owner}/{repo}/pulls/{pull_number}/update-branch";

fn valid_tree_entry(entry: &Value) -> bool {
    // An omitted sha is different from GitHub's explicit deletion marker.
    if entry.as_object().is_none_or(|fields| fields.len() != 4)
        || entry["path"].as_str().is_none_or(|p| p.trim().is_empty())
        || !entry["mode"].is_string()
        || !entry["type"].is_string()
    {
        return false;
    }
    match (entry.get("sha"), entry.get("content")) {
        (Some(Value::String(sha)), None) => !sha.trim().is_empty(),
        (Some(Value::Null), None) => true,
        (None, Some(Value::String(_))) => entry["type"] == "blob",
        _ => false,
    }
}

pub(super) fn prepare_body(endpoint: &McpToolEndpoint, body: &mut Value) -> AppResult<()> {
    let bad = |message: &str| AppError::BadRequest(message.into());
    let Some(schema) = &endpoint.request_body_schema else {
        return Ok(());
    };
    if endpoint.method != "POST" {
        return Ok(());
    }
    match endpoint.path.as_str() {
        "/repos/{owner}/{repo}/git/trees" if endpoint.name == "create_tree" => {
            if body["base_tree"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
                || body["tree"]
                    .as_array()
                    .is_none_or(|items| items.is_empty() || !items.iter().all(valid_tree_entry))
            {
                return Err(bad(
                    "Provide base_tree and a non-empty tree. Each entry needs path, mode, type and either sha or content. A null sha deletes that path.",
                ));
            }
        }
        "/repos/{owner}/{repo}/git/commits" if endpoint.name == "create_commit" => {
            if body["tree"].as_str().is_none_or(|s| s.trim().is_empty())
                || !body["message"].is_string()
                || body["parents"].as_array().is_none_or(|items| {
                    items.is_empty()
                        || items
                            .iter()
                            .any(|p| p.as_str().is_none_or(|s| s.trim().is_empty()))
                })
            {
                return Err(bad(
                    "Provide a message, a tree SHA and at least one parent commit SHA.",
                ));
            }
        }
        "/repos/{owner}/{repo}/git/blobs" if endpoint.name == "create_blob" => {
            if !body["content"].is_string()
                || body
                    .get("encoding")
                    .is_some_and(|e| !matches!(e.as_str(), Some("utf-8" | "base64")))
            {
                return Err(bad(
                    "Provide file content as a string with utf-8 or base64 encoding.",
                ));
            }
        }
        DISPATCH if schema["properties"]["return_run_details"]["default"] == true => {
            if body["ref"].as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err(bad(
                    "Specify a branch or tag in ref for the workflow dispatch.",
                ));
            }
            if let Some(inputs) = body.get("inputs")
                && !inputs.as_object().is_some_and(|map| {
                    map.len() <= 25
                        && map
                            .values()
                            .all(|v| v.is_string() || v.is_number() || v.is_boolean())
                        && inputs.to_string().chars().count() <= 65_535
                })
            {
                return Err(bad(
                    "Provide inputs as up to 25 string, number or boolean values in a JSON object of at most 65,535 characters.",
                ));
            }
            if body
                .get("return_run_details")
                .is_some_and(|v| !v.is_boolean())
            {
                return Err(bad("return_run_details must be a boolean."));
            }
            if body.get("return_run_details").is_none() {
                body["return_run_details"] = json!(true);
            }
        }
        PENDING if schema["properties"]["state"]["enum"] == json!(["approved", "rejected"]) => {
            if !matches!(body["state"].as_str(), Some("approved" | "rejected")) {
                return Err(bad(
                    "Set state to approved or rejected for this deployment review.",
                ));
            }
            if environment_ids(body).is_none() {
                return Err(bad(
                    "Provide numeric environment_ids from list_pending_deployments.",
                ));
            }
            if !body["comment"].is_string() {
                return Err(bad("Provide a comment for this deployment review."));
            }
        }
        _ => return Ok(()),
    }
    if body.as_object().is_some_and(|fields| {
        fields
            .keys()
            .any(|key| schema["properties"].get(key).is_none())
    }) {
        return Err(bad("Unexpected field in the GitHub request body."));
    }
    Ok(())
}

// Treat GitHub labels as untrusted display text. Keep delimiters, markup,
// mentions and invisible formatting out of the name, even after clipping.
fn card_label(name: &str) -> Option<String> {
    use std::fmt::Write;
    let mut label = String::new();
    for (index, ch) in name.trim().chars().enumerate() {
        if index == 60 || label.len() >= 120 {
            label.push('…');
            break;
        }
        if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.') {
            label.push(ch);
        } else {
            write!(label, "{}", ch.escape_unicode()).unwrap();
        }
    }
    (!label.is_empty()).then_some(label)
}

fn environment_ids(body: &Value) -> Option<Vec<u64>> {
    let ids = body["environment_ids"].as_array()?;
    if ids.is_empty() {
        return None;
    }
    ids.iter()
        .map(|v| v.as_u64().filter(|id| *id > 0))
        .collect()
}

impl super::PreparedProxyCall {
    // A malformed response is unavailable. Only a complete list of IDs
    // can tell us that an environment is no longer waiting on this run.
    pub(crate) fn check_pending_deployments(&mut self, pending: &Value) -> Result<(), String> {
        let Some(waiting) = pending.as_array() else {
            return Ok(());
        };
        let mut environments = std::collections::HashMap::new();
        for row in waiting {
            let env = &row["environment"];
            let Some(id) = env["id"].as_u64().filter(|id| *id > 0) else {
                return Ok(());
            };
            environments.insert(id, env["name"].as_str());
        }
        let ids = serde_json::from_slice(self.body.as_deref().unwrap_or_default())
            .ok()
            .as_ref()
            .and_then(environment_ids)
            .ok_or("Invalid deployment environment IDs.")?;
        let mut labels = String::new();
        let mut complete = true;
        for id in ids {
            let Some(name) = environments.get(&id) else {
                return Err(format!(
                    "Environment id {id} is not waiting on this run. Refresh list_pending_deployments."
                ));
            };
            if complete
                && labels.len() < 1200
                && let Some(label) = name.and_then(card_label)
            {
                if !labels.is_empty() {
                    labels.push_str(", ");
                }
                labels.push_str(&format!("{label} (id {id})"));
            } else {
                complete = false;
            }
        }
        if complete {
            // Display only. The operation digest still covers the exact POST.
            self.operation.review_environments = Some(labels.into_boxed_str());
        }
        Ok(())
    }
}

// The comment stays out of both the card and the automatic receipt.
pub(crate) fn review_summary(
    method: &str,
    path: &str,
    body: &[u8],
    environments: Option<&str>,
) -> Option<String> {
    if method != "POST" || !path.ends_with("/pending_deployments") {
        return None;
    }
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    let [
        "repos",
        owner,
        repo,
        "actions",
        "runs",
        run,
        "pending_deployments",
    ] = parts.as_slice()
    else {
        return None;
    };
    if ![owner, repo, run].iter().all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-%".contains(&c))
    }) {
        return None;
    }
    let value: Value = serde_json::from_slice(body).ok()?;
    let state = value["state"].as_str()?;
    if !matches!(state, "approved" | "rejected") {
        return None;
    }
    let environments = match environments {
        Some(labels) => labels.to_owned(),
        None => {
            let ids = environment_ids(&value)?;
            format!("IDs {ids:?}. Environment names could not be checked.")
        }
    };
    Some(format!(
        "Deployment review for {owner}/{repo}, run {run}, state {state}, environments {environments}"
    ))
}

pub(super) fn hint(
    slug: Option<&str>,
    endpoint: &McpToolEndpoint,
    status: u16,
) -> Option<&'static str> {
    let pat = match slug? {
        "api-github" => false,
        "api-github-pat" => true,
        _ => return None,
    };
    let path = endpoint.path.as_str();
    match (endpoint.method.as_str(), path, status) {
        ("POST", PENDING, 400 | 403 | 404 | 409 | 422) => Some(
            "GitHub refused the deployment review. Check list_pending_deployments and current_user_can_approve. The connected account must be a required reviewer and the environment may prevent it from approving its own run. Use another eligible reviewer if needed. Check repo or Deployments write access.\n",
        ),
        ("PATCH", crate::services::catalog_spec_registry::GITHUB_REFS, 409 | 422) => Some(
            "GitHub refused the ref update. Check get_ref for a moved branch and check branch protection. Rebuild on the current head if needed.\n",
        ),
        ("PATCH", crate::services::catalog_spec_registry::GITHUB_REFS, 403 | 404)
        | (
            "POST",
            "/repos/{owner}/{repo}/git/blobs"
            | "/repos/{owner}/{repo}/git/trees"
            | "/repos/{owner}/{repo}/git/commits",
            403 | 404,
        )
        | ("PUT", GITHUB_CONTENTS | GITHUB_MERGE | UPDATE_BRANCH, 403 | 404 | 409 | 422) => {
            Some(if pat {
                "Check Contents write access and repository selection. For changes under .github/workflows/, reconnect with Workflows write permission on a fine-grained PAT or the workflow scope on a classic PAT.\n"
            } else {
                "Check repository access. If this changes .github/workflows/, reconnect GitHub with the workflow scope in addition to repo. Ask NyxBot for a link with both scopes.\n"
            })
        }
        (_, _, 403 | 404)
            if path.starts_with("/repos/{owner}/{repo}/actions/")
                && path != crate::services::catalog_spec_registry::GITHUB_JOB_LOG =>
        {
            Some(if path.contains("/variables") {
                "Check repository access and the variable name. Reconnect with repo or grant Variables read access for lists and write access for changes.\n"
            } else {
                "Check the repository and resource. Reconnect with repo or grant Actions read access for lookups and write access for changes.\n"
            })
        }
        _ => None,
    }
}
