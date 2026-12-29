//! Only gate new requests. A field in a received answer is its own
//! evidence and can be absent even after an upgrade.
use super::*;
use guild_client::contract::inbox::Readiness;
use semver::Version;

fn supports(version: Option<&str>) -> bool {
    version
        .and_then(|s| Version::parse(s).ok())
        .is_some_and(|v| {
            v.major == 1 && v >= Version::parse("1.0.0-draft.10").expect("contract version")
        })
}

async fn fetch(state: &AppState) -> Result<bool> {
    // The public readiness request carries no identity or credentials.
    let mut response = call(state, "getReadiness", None, None)?
        .request
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map_err(|_| Error::Unavailable)?;
    if !response.status().is_success() {
        return Err(Error::Unavailable);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
        if bytes.len() + chunk.len() > MAX_REPLY {
            return Err(Error::Unavailable);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(supports(parse::<Readiness>(&bytes)?.version.as_deref()))
}

pub(in crate::services::assistant_workspaces) async fn available(state: &AppState) -> bool {
    let Some(config) = &state.workspaces else {
        return false;
    };
    let mut known = config.contract.lock().await;
    if let Some(value) = *known {
        return value;
    }
    // A failed readiness check is not an answer about the version.
    let Ok(value) = fetch(state).await else {
        return false;
    };
    *known = Some(value);
    value
}

pub(super) async fn checked<T>(state: &AppState, answer: Result<T>) -> Result<T> {
    if matches!(answer, Err(Error::Missing | Error::Invalid))
        && let Some(config) = &state.workspaces
    {
        // An older replica may be serving. Never silently drop a
        // recipient, a search or a durable identity and retry a write.
        *config.contract.lock().await = None;
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_compatible_versions_enable_new_requests() {
        for v in [None, Some(""), Some("1.0.0-draft.9"), Some("2.0.0")] {
            assert!(!supports(v));
        }
        for v in ["1.0.0-draft.10", "1.0.0-draft.11", "1.0.0", "1.1.0"] {
            assert!(supports(Some(v)));
        }
    }
}
