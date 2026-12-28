//! Only a verified non-default, unprotected branch gets ordinary change
//! handling. Missing metadata, tags and non-chat transports stay conservative.
use super::{AppError, AppResult};
use crate::services::{mcp_service::PreparedProxyCall, proxy_authorization::CanonicalPath};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    sha: String,
}

pub(crate) fn validate_ref_body(query: Option<&str>, bytes: &[u8]) -> AppResult<String> {
    let invalid = || {
        AppError::BadRequest(
            "Supply only the target sha. GitHub update_ref does not support force.".into(),
        )
    };
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(invalid());
    }
    let target: Target = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if query.is_some_and(|q| !q.is_empty()) || target.sha.trim().is_empty() {
        return Err(invalid());
    }
    Ok(target.sha)
}

#[derive(Clone, Copy)]
pub(crate) enum Branch {
    Unverified,
    Default,
    Protected,
    Ordinary,
}

pub(crate) struct RefUpdate {
    pub(crate) repo: String,
    pub(crate) reference: String,
    pub(crate) status: Branch,
    sha: String,
}

impl RefUpdate {
    pub(crate) fn parse(path: &str, query: Option<&str>, body: &[u8]) -> AppResult<Self> {
        let sha = validate_ref_body(query, body)?;
        let path = CanonicalPath::from_mcp_built(path)?.as_policy_path();
        let invalid = || {
            AppError::BadRequest(
                "Provide a Git reference such as heads/feature/x without the refs/ prefix.".into(),
            )
        };
        let (repo, reference) = path
            .strip_prefix("/repos/")
            .and_then(|p| p.split_once("/git/refs/"))
            .ok_or_else(invalid)?;
        if repo.split('/').count() != 2
            || !reference.contains('/')
            || reference.starts_with("refs/")
        {
            return Err(invalid());
        }
        Ok(Self {
            repo: repo.to_owned(),
            reference: reference.to_owned(),
            sha,
            status: Branch::Unverified,
        })
    }

    pub(crate) fn ask_like_merge(&self) -> bool {
        !matches!(self.status, Branch::Ordinary)
    }

    pub(crate) fn summary(&self) -> String {
        let status = match self.status {
            Branch::Unverified => "branch protections unverified",
            Branch::Default => "default branch",
            Branch::Protected => "protected branch",
            Branch::Ordinary => "unprotected branch",
        };
        // Keep card text separate from the exact wire request and its digest.
        let display = |s: &str| {
            let mut label = String::new();
            for part in s.split('/') {
                if label.len() >= 240 {
                    label.push('…');
                    break;
                }
                if !label.is_empty() {
                    label.push('/');
                }
                label.push_str(&super::card_label(part).unwrap_or_else(|| "?".into()));
            }
            label
        };
        format!(
            "Advance {} {} to {} without force ({status})",
            display(&self.repo),
            display(&self.reference),
            display(&self.sha)
        )
    }
}

impl PreparedProxyCall {
    pub(crate) fn require_github_branch_source(&mut self) {
        self.operation.git_branch_read = true;
    }

    pub(crate) fn git_ref_update(&mut self) -> Option<&mut RefUpdate> {
        self.operation.git_ref.as_deref_mut()
    }
}
