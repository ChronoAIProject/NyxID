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

#[derive(Clone, Copy, Default)]
pub(in crate::services::assistant_workspaces) struct Support {
    basic: bool,
    changes: bool,
    setup_requests: bool,
    setup_limits: bool,
}

// Builds of draft.10 that served before it had conditional work changes and
// person removal. Every later build of that draft has both. The image workflow
// puts the full source revision in direct readiness replies.
const EARLY_DRAFT_TEN: [&str; 5] = ["1cd818a", "f0058b0", "0bc51e4", "ecd5920", "7280e96"];

fn support(version: Option<&str>, header: Option<&str>) -> Support {
    let basic = supports(version);
    let changes = basic
        && version.is_some_and(|v| {
            let draft = Version::parse("1.0.0-draft.10").expect("contract version");
            Version::parse(v).is_ok_and(|parsed| parsed.cmp_precedence(&draft).is_gt())
                || header
                    .and_then(|s| s.split_once(' '))
                    .is_some_and(|(contract, build)| {
                        contract == v
                            && build.len() == 40
                            && build.bytes().all(|b| b.is_ascii_hexdigit())
                            && !EARLY_DRAFT_TEN.iter().any(|early| build.starts_with(early))
                    })
        });
    let compatible = |minor| {
        basic
            && version
                .is_some_and(|v| Version::parse(v).is_ok_and(|v| v >= Version::new(1, minor, 0)))
    };
    Support {
        basic,
        changes,
        setup_requests: compatible(1),
        setup_limits: compatible(2),
    }
}

async fn fetch(state: &AppState) -> Result<Support> {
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
    Ok(support(
        parse::<Readiness>(&bytes)?.version.as_deref(),
        response
            .headers()
            .get("x-guild-version")
            .and_then(|v| v.to_str().ok()),
    ))
}

async fn supported(state: &AppState, has: fn(Support) -> bool) -> bool {
    let Some(config) = &state.workspaces else {
        return false;
    };
    let mut known = config.contract.lock().await;
    if let Some((checked, value)) = *known
        && (has(value) || checked.elapsed() < Duration::from_secs(60))
    {
        return has(value);
    }
    let Ok(value) = fetch(state).await else {
        return false;
    };
    *known = Some((std::time::Instant::now(), value));
    has(value)
}

pub(in crate::services::assistant_workspaces) async fn available(state: &AppState) -> bool {
    supported(state, |caps| caps.basic).await
}

pub(in crate::services::assistant_workspaces) async fn setup_requests(state: &AppState) -> bool {
    supported(state, |caps| caps.setup_requests).await
}

pub(in crate::services::assistant_workspaces) async fn setup_limits(state: &AppState) -> bool {
    supported(state, |caps| caps.setup_limits).await
}

pub(super) async fn changes(state: &AppState) -> bool {
    supported(state, |caps| caps.changes).await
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
    fn early_draft_ten_does_not_support_person_removal_or_conditional_assignment() {
        let version = Some("1.0.0-draft.10");
        for header in [
            None,
            Some("1.0.0-draft.10 unknown"),
            Some("1.0.0-draft.10 1cd818a3508b255a9745e10dd040cb5311886ce0"),
            Some("1.0.0-draft.9 4b6e66c671ba6644405fbf9e0d7ac9f6136dd6dd"),
        ] {
            let caps = support(version, header);
            assert!(caps.basic && !caps.changes);
        }
        let pinned = Some("1.0.0-draft.10 4b6e66c671ba6644405fbf9e0d7ac9f6136dd6dd");
        let later = Some("1.0.0-draft.10 0a1b2c3d4e5f60718293a4b5c6d7e8f901234567");
        assert!(support(version, pinned).changes);
        assert!(support(version, later).changes);
        assert!(!support(None, pinned).changes);
        assert!(support(Some("1.0.0-draft.11"), None).changes);
    }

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
