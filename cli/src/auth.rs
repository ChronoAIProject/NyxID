use std::future::Future;
use std::io::{IsTerminal, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::pin::Pin;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration, Utc};
use serde::Deserialize;

use crate::api::{CLI_USER_AGENT, build_cli_http_client, build_credential_http_client_for_url};
use crate::cli::{AuthArgs, LoginArgs};

pub mod agent_key;
pub mod login_exchange;
pub mod login_hints;
mod login_input;
mod password_login;

/// Default NyxID base URL used when prompting for re-login on a session that
/// was never associated with a saved base URL. Mirrors the `LoginArgs::base_url`
/// clap default in `cli.rs`; kept in sync so the prompt path and the explicit
/// `nyxid login` command target the same server by default.
pub(crate) const DEFAULT_LOGIN_BASE_URL: &str = "https://nyx-api.chrono-ai.fun";

/// Clock-skew cushion: an access token is treated as still usable only if it
/// has more than this many seconds of validity left. Small on purpose -- the
/// goal is to refresh tokens that just crossed the line, not to refresh tokens
/// that are still good for several minutes (every refresh rotates the token and
/// counts against the backend's reuse-detection grace window). If the local
/// clock is wrong, the worst case is one wasted refresh; `ApiClient`'s in-flight
/// 401-refresh is the backstop.
const SESSION_SKEW_SECS: i64 = 60;

const TOKEN_DIR_NAME: &str = ".nyxid";
const PROFILES_DIR_NAME: &str = "profiles";
const TOKEN_FILE_NAME: &str = "access_token";
const REFRESH_TOKEN_FILE_NAME: &str = "refresh_token";
const REFRESH_LOCK_FILE_NAME: &str = ".refresh.lock";
const BASE_URL_FILE_NAME: &str = "base_url";
const USER_ID_FILE_NAME: &str = "user_id";
const CALLBACK_TIMEOUT_SECS: u64 = 120;
const MAX_CALLBACK_REQUEST_BYTES: usize = 4096;

/// Extract the `sub` claim (NyxID user UUID) from a JWT access token.
/// Decodes the payload section only; does not verify the signature, since
/// the server already verified it when issuing the token. Returns `None`
/// for malformed tokens or tokens without a string `sub` claim.
pub fn jwt_sub_from_token(token: &str) -> Option<String> {
    jwt_claim_string_from_token(token, "sub")
}

pub fn jwt_claim_string_from_token(token: &str, claim: &str) -> Option<String> {
    let payload_b64 = token.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    json.get(claim)?.as_str().map(|s| s.to_string())
}

pub fn jwt_exp_from_token(token: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let payload_b64 = token.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    let exp = json.get("exp")?.as_i64()?;
    chrono::DateTime::from_timestamp(exp, 0)
}

// ---- Profile validation ----

/// Validate a profile name: 1-64 characters, alphanumeric + hyphens + underscores only.
/// This prevents path traversal attacks (e.g. `../evil`, `foo/bar`).
pub fn validate_profile_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 {
        bail!("Profile name must be 1-64 characters");
    }
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        bail!(
            "Profile name must contain only alphanumeric characters, hyphens, \
             and underscores (got '{name}')"
        );
    }
    Ok(())
}

// ---- Token storage ----

/// Resolve the token directory for a given profile.
/// `None` = default profile (`~/.nyxid/`)
/// `Some(name)` = named profile (`~/.nyxid/profiles/{name}/`)
fn token_dir_for_profile(profile: Option<&str>) -> Result<PathBuf> {
    let home = dirs::home_dir().context("Could not determine home directory")?;
    let base = home.join(TOKEN_DIR_NAME);
    match profile {
        None => Ok(base),
        Some(name) => {
            validate_profile_name(name)?;
            Ok(base.join(PROFILES_DIR_NAME).join(name))
        }
    }
}

fn token_file_path_for(profile: Option<&str>) -> Result<PathBuf> {
    Ok(token_dir_for_profile(profile)?.join(TOKEN_FILE_NAME))
}

fn refresh_token_file_path_for(profile: Option<&str>) -> Result<PathBuf> {
    Ok(token_dir_for_profile(profile)?.join(REFRESH_TOKEN_FILE_NAME))
}

fn base_url_file_path_for(profile: Option<&str>) -> Result<PathBuf> {
    Ok(token_dir_for_profile(profile)?.join(BASE_URL_FILE_NAME))
}

fn user_id_file_path_for(profile: Option<&str>) -> Result<PathBuf> {
    Ok(token_dir_for_profile(profile)?.join(USER_ID_FILE_NAME))
}

pub fn read_saved_token_for(profile: Option<&str>) -> Option<String> {
    let path = if agent_key::is_agent_key_profile(profile) {
        token_dir_for_profile(profile)
            .ok()?
            .join(agent_key::TOKEN_FILE)
    } else {
        token_file_path_for(profile).ok()?
    };
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

pub fn read_saved_token() -> Option<String> {
    read_saved_token_for(None)
}

pub fn read_saved_refresh_token_for(profile: Option<&str>) -> Option<String> {
    if agent_key::is_agent_key_profile(profile) {
        return None;
    }
    let path = refresh_token_file_path_for(profile).ok()?;
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

#[cfg(test)]
pub fn read_saved_refresh_token() -> Option<String> {
    read_saved_refresh_token_for(None)
}

pub fn read_saved_base_url_for(profile: Option<&str>) -> Option<String> {
    let path = base_url_file_path_for(profile).ok()?;
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// Return the authenticated user's NyxID UUID for the given profile, or
/// `None` if no one is logged in. The access-token JWT `sub` claim is the
/// canonical source; the `user_id` file is a cache that can get stale
/// (manual edits, partial writes during logout races) so we only consult
/// it when deriving from the current token fails.
#[allow(dead_code)]
pub fn read_saved_user_id_for(profile: Option<&str>) -> Option<String> {
    if agent_key::is_agent_key_profile(profile) {
        return None;
    }
    if let Some(access_token) = read_saved_token_for(profile)
        && let Some(user_id) = jwt_sub_from_token(&access_token)
    {
        return Some(user_id);
    }
    let path = user_id_file_path_for(profile).ok()?;
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

pub fn read_saved_base_url() -> Option<String> {
    read_saved_base_url_for(None)
}

fn save_base_url_for(profile: Option<&str>, url: &str) -> Result<()> {
    let path = base_url_file_path_for(profile)?;
    write_token_file(&path, url)
}

fn replace_login_files(profile: Option<&str>, write: impl FnOnce() -> Result<()>) -> Result<()> {
    let _lock = acquire_refresh_lock(profile)?;
    clear_login_credentials(profile)?;
    write_token_file(
        &token_dir_for_profile(profile)?.join("login_generation"),
        &uuid::Uuid::new_v4().to_string(),
    )?;
    let result = write();
    if result.is_err() {
        let _ = clear_login_credentials(profile);
    }
    result
}

pub(crate) fn login_generation(profile: Option<&str>) -> Option<String> {
    std::fs::read_to_string(
        token_dir_for_profile(profile)
            .ok()?
            .join("login_generation"),
    )
    .ok()
}

pub(crate) fn validate_profile_destination(profile: Option<&str>, destination: &str) -> Result<()> {
    if let Some(saved) = read_saved_base_url_for(profile)
        && login_exchange::normalized_destination(&saved)?
            != login_exchange::normalized_destination(destination)?
    {
        bail!(
            "Profile destination changed or differs from --base-url. Re-run the command with the intended profile."
        );
    }
    Ok(())
}

fn clear_login_credentials(profile: Option<&str>) -> Result<()> {
    let dir = token_dir_for_profile(profile)?;
    let mut failure = None;
    for name in [
        "token",
        TOKEN_FILE_NAME,
        REFRESH_TOKEN_FILE_NAME,
        USER_ID_FILE_NAME,
        "agent_key.json",
        "auth_kind",
    ] {
        if let Err(error) = std::fs::remove_file(dir.join(name))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            failure = Some(error);
        }
    }
    failure.map_or(Ok(()), |error| Err(error.into()))
}

fn write_token_file(path: &std::path::Path, token: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    // Write-then-rename so a concurrent reader never sees a truncated or
    // half-written token (which would look like a corrupt/unknown token and
    // send that process down the re-login path).
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "token".to_string());
    let temp = path.with_file_name(format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temp)
        .with_context(|| format!("Failed to create {}", temp.display()))?;
    file.write_all(token.as_bytes())
        .with_context(|| format!("Failed to write token to {}", temp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("Failed to set permissions on {}", temp.display()))?;
    }
    std::fs::rename(&temp, path).with_context(|| {
        let _ = std::fs::remove_file(&temp);
        format!("Failed to move token into {}", path.display())
    })?;
    Ok(())
}

/// Save a new access token (and optionally a new refresh token) for a profile.
/// Also persists the JWT `sub` claim as the user's NyxID UUID so telemetry
/// has stable per-user attribution without re-parsing the token every call.
/// If the new token yields no `sub`, any stale `user_id` file is removed so
/// attribution never survives a token shape change.
pub fn save_tokens_for(
    profile: Option<&str>,
    access_token: &str,
    refresh_token: Option<&str>,
) -> Result<()> {
    write_token_file(&token_file_path_for(profile)?, access_token)?;
    if let Some(rt) = refresh_token {
        write_token_file(&refresh_token_file_path_for(profile)?, rt)?;
    }
    let user_id_path = user_id_file_path_for(profile)?;
    match jwt_sub_from_token(access_token) {
        Some(user_id) => write_token_file(&user_id_path, &user_id)?,
        None => {
            if user_id_path.exists() {
                let _ = std::fs::remove_file(&user_id_path);
            }
        }
    }
    agent_key::clear_agent_files(profile)?;
    Ok(())
}

/// Save a new access token (and optionally a new refresh token).
#[cfg(test)]
pub fn save_tokens(access_token: &str, refresh_token: Option<&str>) -> Result<()> {
    save_tokens_for(None, access_token, refresh_token)
}

fn clear_token_for(profile: Option<&str>) -> Result<()> {
    agent_key::clear_agent_files(profile)?;
    let path = token_file_path_for(profile)?;
    if path.exists() {
        std::fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    let refresh_path = refresh_token_file_path_for(profile)?;
    if refresh_path.exists() {
        std::fs::remove_file(&refresh_path)
            .with_context(|| format!("Failed to remove {}", refresh_path.display()))?;
    }
    let user_id_path = user_id_file_path_for(profile)?;
    if user_id_path.exists() {
        std::fs::remove_file(&user_id_path)
            .with_context(|| format!("Failed to remove {}", user_id_path.display()))?;
    }
    Ok(())
}

// ---- Token resolution ----

const DEFAULT_ACCESS_TOKEN_ENV: &str = "NYXID_ACCESS_TOKEN";
const API_KEY_ENV: &str = "NYXID_API_KEY";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccessTokenSource {
    Explicit,
    Environment,
    ApiKeyEnvironment,
    SavedSession,
    SavedAgentKey,
}

impl AccessTokenSource {
    pub(crate) fn allows_session_refresh(self) -> bool {
        self == Self::SavedSession
    }
}

pub(crate) struct ResolvedAccessToken {
    pub(crate) token: String,
    pub(crate) source: AccessTokenSource,
}

fn nonempty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|token| !token.is_empty())
}

pub(crate) fn resolve_access_token_override(auth: &AuthArgs) -> Option<ResolvedAccessToken> {
    if let Some(token) = &auth.access_token {
        return Some(ResolvedAccessToken {
            token: token.clone(),
            source: AccessTokenSource::Explicit,
        });
    }

    if let Some(token) = nonempty_env(&auth.access_token_env) {
        return Some(ResolvedAccessToken {
            token,
            source: if auth.access_token_env == API_KEY_ENV {
                AccessTokenSource::ApiKeyEnvironment
            } else {
                AccessTokenSource::Environment
            },
        });
    }

    // Agent setup documents NYXID_API_KEY as the conventional API-key
    // variable. Treat it as a fallback alias only for the default selector;
    // an explicit --access-token-env choice remains authoritative.
    if auth.access_token_env == DEFAULT_ACCESS_TOKEN_ENV
        && let Some(token) = nonempty_env(API_KEY_ENV)
    {
        return Some(ResolvedAccessToken {
            token,
            source: AccessTokenSource::ApiKeyEnvironment,
        });
    }

    None
}

pub(crate) fn resolve_access_token_with_source(auth: &AuthArgs) -> Result<ResolvedAccessToken> {
    if let Some(resolved) = resolve_access_token_override(auth) {
        return Ok(resolved);
    }

    if let Some(token) = read_saved_token_for(auth.profile.as_deref()) {
        return Ok(ResolvedAccessToken {
            token,
            source: if agent_key::is_agent_key_profile(auth.profile.as_deref()) {
                AccessTokenSource::SavedAgentKey
            } else {
                AccessTokenSource::SavedSession
            },
        });
    }

    if agent_key::is_agent_key_profile(auth.profile.as_deref()) {
        let login = match auth.profile.as_deref() {
            Some(name) => format!("nyxid login --agent-key --profile {name}"),
            None => "nyxid login --agent-key".to_string(),
        };
        bail!("This profile's Agent Key credential is missing. Run `{login}` to authorize again.");
    }
    if auth.access_token_env == DEFAULT_ACCESS_TOKEN_ENV {
        bail!(
            "No access token found. Run `nyxid login --base-url <URL>`, \
             set {DEFAULT_ACCESS_TOKEN_ENV} or {API_KEY_ENV}, or pass --access-token"
        );
    }

    bail!(
        "No access token found. Run `nyxid login --base-url <URL>`, \
         set {}, or pass --access-token",
        auth.access_token_env
    )
}

pub fn resolve_access_token(auth: &AuthArgs) -> Result<String> {
    Ok(resolve_access_token_with_source(auth)?.token)
}

// ---- Session preflight ----

/// Why a saved session can't be used without re-authenticating.
#[derive(Debug, Clone)]
enum DeadSessionReason {
    /// No saved access token for this profile (never logged in / logged out).
    NoToken,
    /// Access token expired and the refresh token could not renew it; carries
    /// the classified reason (missing, expired, revoked, or rejected).
    Rejected(RefreshRejection),
}

impl DeadSessionReason {
    fn headline(&self) -> String {
        match self {
            DeadSessionReason::NoToken => "You are not logged in.".to_string(),
            DeadSessionReason::Rejected(rejection) => rejection.headline(),
        }
    }

    fn code(&self) -> &'static str {
        match self {
            DeadSessionReason::NoToken => "not_logged_in",
            DeadSessionReason::Rejected(rejection) => rejection.code(),
        }
    }
}

/// Outcome of a single silent refresh attempt.
enum SessionRefresh {
    /// New tokens were issued and persisted.
    Refreshed,
    /// The server (or local state) says this session is done; caller should
    /// fall through to the dead-session path (prompt or error).
    Rejected(RefreshRejection),
    /// Could not reach the server to find out; caller should hard-fail with a
    /// connectivity message rather than prompt for a login that also needs
    /// the network.
    Network(anyhow::Error),
}

/// Validate the saved session BEFORE a command does any user-visible work
/// (opening a browser wizard, connecting an SSH socket, firing a proxy
/// request). The fast path is local and free: parse the stored access token's
/// `exp` and return immediately if it has time left. Only when the token is
/// expired do we touch the network (one `/auth/refresh`).
///
/// There is no auto-login: when the session is genuinely dead, an interactive
/// terminal is *prompted* to log in (and, on success, asked to re-run the
/// command), while a headless/non-TTY caller gets a clean error and a non-zero
/// exit -- never a hang.
///
/// A caller-selected token (`--access-token`, `--access-token-env`, or the
/// `NYXID_API_KEY` alias) is left untouched: the caller chose that credential,
/// so we don't try to refresh it or judge its expiry -- any 401 surfaces from
/// the real request.
pub async fn ensure_session(auth: &AuthArgs) -> Result<()> {
    if resolve_access_token_override(auth).is_some() {
        return Ok(());
    }

    let profile = auth.profile.as_deref();

    if agent_key::is_agent_key_profile(profile) {
        return Ok(());
    }

    let Some(access_token) = read_saved_token_for(profile) else {
        return handle_dead_session(auth, DeadSessionReason::NoToken).await;
    };

    // Opaque / unparseable token: we can't judge its validity offline, so let
    // the real request decide (and `ApiClient` refresh-on-401 handle it).
    let Some(exp) = jwt_exp_from_token(&access_token) else {
        return Ok(());
    };

    // Still comfortably valid -> proceed with zero network cost.
    if exp > Utc::now() + Duration::seconds(SESSION_SKEW_SECS) {
        return Ok(());
    }

    // Access token expired -> one silent refresh attempt.
    match refresh_saved_session(auth).await {
        SessionRefresh::Refreshed => Ok(()),
        SessionRefresh::Rejected(rejection) => {
            handle_dead_session(auth, DeadSessionReason::Rejected(rejection)).await
        }
        SessionRefresh::Network(e) => Err(anyhow::Error::new(RefreshUnavailable(format!(
            "Couldn't reach NyxID to refresh your session ({e}). \
             Check your connection and try again."
        )))),
    }
}

/// Result of the raw `POST /auth/refresh` exchange. This is the single source
/// of truth for the refresh wire protocol; it performs NO token storage so
/// callers can decide how to persist / apply the rotated pair.
pub(crate) enum RefreshExchange {
    /// Server issued a new access + refresh token pair.
    Renewed {
        access_token: String,
        refresh_token: String,
    },
    /// Server rejected the refresh token (4xx) -- the session is not renewable.
    /// Carries the classified reason so callers can tell "log in again" apart
    /// from "retry later" and explain WHY (expired vs revoked by reuse
    /// detection vs unknown token).
    Rejected(RefreshRejection),
    /// Could not determine the outcome (network error, 5xx, malformed body).
    Network(anyhow::Error),
}

/// Structured refresh diagnostics distinguish the token's rolling TTL from
/// the parent session's absolute lifetime, revocation and reuse. Older replicas
/// may provide only ambiguous prose; that must not become a confirmed expiry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefreshRejectionReason {
    Expired,
    Revoked,
    Reused,
    SessionExpired,
    SessionRevoked,
    SessionUnavailable,
    NotFound,
    Other,
}

#[derive(Clone, Debug)]
pub struct RefreshRejection {
    pub reason: RefreshRejectionReason,
    pub message: String,
}

impl RefreshRejection {
    pub fn local(reason: RefreshRejectionReason, message: &str) -> Self {
        Self {
            reason,
            message: message.to_string(),
        }
    }

    /// Stable machine-readable code for `--output json` and exit-code docs.
    pub fn code(&self) -> &'static str {
        match self.reason {
            RefreshRejectionReason::Expired => "refresh_token_expired",
            RefreshRejectionReason::Revoked => "refresh_token_revoked",
            RefreshRejectionReason::Reused => "refresh_token_reused",
            RefreshRejectionReason::SessionExpired => "session_expired",
            RefreshRejectionReason::SessionRevoked => "session_revoked",
            RefreshRejectionReason::SessionUnavailable => "session_unavailable",
            RefreshRejectionReason::NotFound => "refresh_token_not_found",
            RefreshRejectionReason::Other => "refresh_rejected",
        }
    }

    pub fn headline(&self) -> String {
        match self.reason {
            RefreshRejectionReason::Expired => {
                "Your refresh token has expired (it reached its lifetime).".to_string()
            }
            RefreshRejectionReason::Revoked => "Your refresh token was revoked; this session can no longer be renewed.".into(),
            RefreshRejectionReason::Reused => "The refresh token was reused after rotation; this session can no longer be renewed.".into(),
            RefreshRejectionReason::SessionExpired => "Your account session reached its absolute lifetime. Refreshing tokens does not extend that deadline.".into(),
            RefreshRejectionReason::SessionRevoked => "Your account session was revoked.".into(),
            RefreshRejectionReason::SessionUnavailable => "Your account session is no longer available; its expiry or revocation cannot be determined.".into(),
            RefreshRejectionReason::NotFound => {
                "No usable refresh token is available; the session cannot be renewed.".to_string()
            }
            RefreshRejectionReason::Other => {
                format!("Your session could not be renewed ({}).", self.message)
            }
        }
    }

    /// Prefer stable details.reason; tolerate old replicas and future reasons.
    pub(crate) fn classify(body: Option<&serde_json::Value>) -> Self {
        let error_key = body
            .and_then(|b| b.get("error"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let message = body
            .and_then(|b| b.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("refresh rejected")
            .to_string();
        let structured = body
            .and_then(|body| body.pointer("/details/reason"))
            .and_then(|v| v.as_str());
        let known = match structured {
            Some("refresh_expired") => Some(RefreshRejectionReason::Expired),
            Some("refresh_reused") => Some(RefreshRejectionReason::Reused),
            Some("refresh_revoked") => Some(RefreshRejectionReason::Revoked),
            Some("refresh_not_found") => Some(RefreshRejectionReason::NotFound),
            Some("session_expired") => Some(RefreshRejectionReason::SessionExpired),
            Some("session_revoked") => Some(RefreshRejectionReason::SessionRevoked),
            Some("session_unavailable") => Some(RefreshRejectionReason::SessionUnavailable),
            _ => None,
        };
        if let Some(reason) = known {
            return Self { reason, message };
        }
        let lower = message.to_ascii_lowercase();
        let reason = if lower.contains("expired") && lower.contains("revoked") {
            // Older replicas conflate the causes. Do not assert a token lifetime.
            RefreshRejectionReason::Other
        } else if error_key == "token_expired" || lower.contains("expired") {
            RefreshRejectionReason::Expired
        } else if lower.contains("revoked") {
            RefreshRejectionReason::Revoked
        } else if lower.contains("not found") {
            RefreshRejectionReason::NotFound
        } else {
            RefreshRejectionReason::Other
        };
        Self { reason, message }
    }
}

/// The session cannot be renewed locally: a human must run `nyxid login`.
/// `main` maps this to exit code 3 so automation can tell it apart from
/// ordinary failures (1) and transient refresh trouble (4).
#[derive(Debug)]
pub struct ReauthRequired {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for ReauthRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ReauthRequired {}

/// The renewal outcome is unknown (network, 5xx, rate limit): retrying later
/// is the right move, not re-login. `main` maps this to exit code 4.
#[derive(Debug)]
pub struct RefreshUnavailable(pub String);

impl std::fmt::Display for RefreshUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RefreshUnavailable {}

/// Canonical `POST /api/v1/auth/refresh` exchange, shared by the session
/// preflight ([`refresh_saved_session`]), the in-flight 401 retry
/// ([`crate::api::ApiClient`]), and the wizard's local proxy
/// (`wizard::server`). `base_url_root` is the NyxID origin WITHOUT the
/// `/api/v1` suffix; this function appends the path. Token I/O (reading the
/// refresh token, persisting the result, updating any in-memory copy) is the
/// caller's responsibility.
pub(crate) async fn exchange_refresh_token(
    client: &reqwest::Client,
    base_url_root: &str,
    refresh_token: &str,
) -> RefreshExchange {
    let url = format!(
        "{}/api/v1/auth/refresh",
        base_url_root.trim_end_matches('/')
    );
    let resp = match client
        .post(&url)
        .json(&serde_json::json!({ "refresh_token": refresh_token }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return RefreshExchange::Network(anyhow!(e)),
    };

    let status = resp.status();
    // 429 (rate limited) and 408 (request timeout) are transient, not "session
    // dead" -- surface them as retryable connectivity-style failures so a
    // logged-in user isn't pushed through a full re-login over a temporary blip.
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
    {
        return RefreshExchange::Network(anyhow!(
            "refresh temporarily unavailable (HTTP {status})"
        ));
    }
    if status.is_client_error() {
        // 401/403/400 etc. -> the refresh token is genuinely not renewable.
        // Read the error envelope so the caller can say why.
        let body = resp.json::<serde_json::Value>().await.ok();
        return RefreshExchange::Rejected(RefreshRejection::classify(body.as_ref()));
    }
    if !status.is_success() {
        return RefreshExchange::Network(anyhow!("refresh failed (HTTP {status})"));
    }

    #[derive(Deserialize)]
    struct RefreshBody {
        access_token: String,
        refresh_token: String,
    }
    match resp.json::<RefreshBody>().await {
        Ok(b) => RefreshExchange::Renewed {
            access_token: b.access_token,
            refresh_token: b.refresh_token,
        },
        Err(e) => RefreshExchange::Network(anyhow!(e)),
    }
}

/// Attempt to renew the access token using the saved refresh token, persisting
/// the rotated pair on success. Standalone so the preflight can run before any
/// client exists; the wire protocol itself lives in [`exchange_refresh_token`].
async fn refresh_saved_session(auth: &AuthArgs) -> SessionRefresh {
    let profile = auth.profile.as_deref();

    // Serialise concurrent refreshes across nyxid processes sharing this
    // profile (parallel agent tasks are the norm). Whoever holds the lock
    // first rotates; everyone else finds the fresh access token already on
    // disk and never presents the now-stale refresh token to the server,
    // which would otherwise trip reuse detection and revoke the session.
    let _lock = match acquire_refresh_lock(profile) {
        Ok(lock) => lock,
        Err(error) => return SessionRefresh::Network(error),
    };
    let base_url = match auth.resolved_base_url().and_then(|base| {
        validate_profile_destination(profile, &base)?;
        Ok(base)
    }) {
        Ok(base) => base,
        Err(error) => return SessionRefresh::Network(error),
    };
    if agent_key::is_agent_key_profile(profile) {
        return SessionRefresh::Refreshed;
    }
    if let Some(access_token) = fresh_access_token_on_disk(profile) {
        let _ = access_token;
        return SessionRefresh::Refreshed;
    }

    let Some(refresh_token) = read_saved_refresh_token_for(profile) else {
        return SessionRefresh::Rejected(RefreshRejection::local(
            RefreshRejectionReason::NotFound,
            "no refresh token is saved for this profile",
        ));
    };

    // If the refresh token itself is already expired, skip the round trip --
    // the server would only reject it (and reuse-detection could revoke the
    // whole session).
    if let Some(exp) = jwt_exp_from_token(&refresh_token)
        && exp <= Utc::now()
    {
        return SessionRefresh::Rejected(RefreshRejection::local(
            RefreshRejectionReason::Expired,
            "the saved refresh token has passed its expiry",
        ));
    }

    let client = match build_credential_http_client_for_url(profile, &base_url) {
        Ok(c) => c,
        Err(e) => return SessionRefresh::Network(e),
    };

    match exchange_refresh_token(&client, &base_url, &refresh_token).await {
        RefreshExchange::Renewed {
            access_token,
            refresh_token,
        } => {
            if save_tokens_for(profile, &access_token, Some(&refresh_token)).is_err() {
                return SessionRefresh::Network(anyhow!("failed to persist refreshed tokens"));
            }
            SessionRefresh::Refreshed
        }
        RefreshExchange::Rejected(rejection) => SessionRefresh::Rejected(rejection),
        RefreshExchange::Network(e) => SessionRefresh::Network(e),
    }
}

/// Explicit renewal for automation (`nyxid session refresh`): always performs
/// the exchange (extending the rolling refresh-token window), persists the
/// rotated pair, and reports the new expiries. Errors are typed so callers can
/// branch on the exit code: `ReauthRequired` (3) vs `RefreshUnavailable` (4).
pub async fn force_refresh_session(auth: &AuthArgs) -> Result<RefreshReport> {
    let profile = auth.profile.as_deref();
    let _lock = acquire_refresh_lock(profile)
        .map_err(|_| RefreshUnavailable("Cannot lock this profile; retry later".into()))?;
    if agent_key::is_agent_key_profile(profile) {
        return Err(anyhow::Error::new(ReauthRequired {
            code: "agent_key_does_not_refresh",
            message: "Agent Key sessions do not refresh. Run `nyxid login --agent-key` to authorize again.".into(),
        }));
    }
    let Some(refresh_token) = read_saved_refresh_token_for(profile) else {
        return Err(anyhow::Error::new(ReauthRequired {
            code: "refresh_token_not_found",
            message: "No refresh token is saved for this profile. Run `nyxid login` to continue."
                .to_string(),
        }));
    };
    if let Some(exp) = jwt_exp_from_token(&refresh_token)
        && exp <= Utc::now()
    {
        return Err(anyhow::Error::new(ReauthRequired {
            code: "refresh_token_expired",
            message: "The saved refresh token has expired. Run `nyxid login` to continue."
                .to_string(),
        }));
    }
    let base_url = auth.resolved_base_url()?;
    validate_profile_destination(profile, &base_url)?;
    let client = build_credential_http_client_for_url(profile, &base_url)?;
    match exchange_refresh_token(&client, &base_url, &refresh_token).await {
        RefreshExchange::Renewed {
            access_token,
            refresh_token,
        } => {
            save_tokens_for(profile, &access_token, Some(&refresh_token))
                .context("failed to persist refreshed tokens")?;
            Ok(RefreshReport {
                access_expires_at: jwt_exp_from_token(&access_token),
                refresh_expires_at: jwt_exp_from_token(&refresh_token),
            })
        }
        RefreshExchange::Rejected(rejection) => Err(anyhow::Error::new(ReauthRequired {
            code: rejection.code(),
            message: format!("{} Run `nyxid login` to continue.", rejection.headline()),
        })),
        RefreshExchange::Network(e) => Err(anyhow::Error::new(RefreshUnavailable(format!(
            "Couldn't reach NyxID to refresh your session ({e}). Retry later."
        )))),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RefreshReport {
    pub access_expires_at: Option<chrono::DateTime<Utc>>,
    pub refresh_expires_at: Option<chrono::DateTime<Utc>>,
}

/// Cross-process advisory lock for token rotation on one profile.
pub(crate) struct RefreshLock(#[allow(dead_code)] std::fs::File);

pub(crate) fn acquire_refresh_lock(profile: Option<&str>) -> Result<RefreshLock> {
    let dir = token_dir_for_profile(profile)?;
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(REFRESH_LOCK_FILE_NAME);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("Failed to open {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::io::AsRawFd;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        // SAFETY: flock on a valid, open file descriptor we own.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            bail!("Failed to lock {}", path.display());
        }
    }
    Ok(RefreshLock(file))
}

/// The access token another process may have just written: usable as-is when
/// it still has more than the skew margin left.
pub(crate) fn fresh_access_token_on_disk(profile: Option<&str>) -> Option<String> {
    let token = read_saved_token_for(profile)?;
    let exp = jwt_exp_from_token(&token)?;
    (exp > Utc::now() + Duration::seconds(SESSION_SKEW_SECS)).then_some(token)
}

/// Handle a session that can't be used: prompt for re-login when interactive,
/// otherwise return a clean error. Never hangs in a non-TTY context.
async fn handle_dead_session(auth: &AuthArgs, reason: DeadSessionReason) -> Result<()> {
    let headline = reason.headline();
    let code = reason.code();

    // Only prompt when we can actually read an answer AND surface the prompt.
    let interactive = std::io::IsTerminal::is_terminal(&std::io::stdin())
        && std::io::IsTerminal::is_terminal(&std::io::stderr());
    if !interactive {
        return Err(anyhow::Error::new(ReauthRequired {
            code,
            message: format!("{headline} Run `nyxid login` to continue."),
        }));
    }

    eprint!("{headline} Log in again now? [Y/n] ");
    std::io::stderr().flush().ok();

    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .context("Failed to read response")?;
    let answer = answer.trim().to_ascii_lowercase();
    if !(answer.is_empty() || answer == "y" || answer == "yes") {
        return Err(anyhow::Error::new(ReauthRequired {
            code,
            message: format!("{headline} Run `nyxid login` when you're ready."),
        }));
    }

    // No auto-login: only after explicit consent do we open the login flow.
    let base_url = auth
        .resolved_base_url()
        .unwrap_or_else(|_| DEFAULT_LOGIN_BASE_URL.to_string());
    // Session recovery only offers browser/device login. Keep it separate from
    // the explicit password mode used by `nyxid login --password`.
    let strategies = RealLoginStrategies;
    run_interactive_login_with_strategies(
        LoginArgs {
            base_url: Some(base_url),
            password: false,
            device: false,
            agent_key: false,
            email: None,
            profile: auth.profile.clone(),
            ..Default::default()
        },
        &strategies,
    )
    .await?;

    // Deliberately do NOT resume the original command: the user re-runs it with
    // the fresh token. This keeps the process simple and the behavior
    // predictable.
    eprintln!();
    eprintln!("Logged in. Re-run your command to continue.");
    std::process::exit(0);
}

// ---- Login ----

pub async fn run_login(args: LoginArgs) -> Result<()> {
    args.hints.validate_mode(&args)?;
    if args.callback
        && (matches!(args.output, crate::cli::OutputFormat::Json) || args.command.is_some())
    {
        bail!("--callback cannot be combined with --output json or login resume.");
    }
    if args.password && args.command.is_some() {
        return Err(login_exchange::LoginError::DestinationMismatch.into());
    }
    if !args.password
        && (args.no_wait
            || !args.hints.is_empty()
            || args.agent_key
            || args.code.is_some()
            || args.command.is_some()
            || matches!(args.output, crate::cli::OutputFormat::Json))
    {
        return login_exchange::run(args).await;
    }
    let strategies = RealLoginStrategies;
    run_login_with_strategies(args, &strategies).await
}

trait LoginStrategies {
    fn run_password_login<'a>(
        &'a self,
        base_url: &'a str,
        email: Option<&'a str>,
        profile: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

    fn run_device_code_login<'a>(
        &'a self,
        args: LoginArgs,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

    fn run_browser_login<'a>(
        &'a self,
        base_url: &'a str,
        profile: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<(), BrowserLoginError>> + Send + 'a>>;
}

struct RealLoginStrategies;

impl LoginStrategies for RealLoginStrategies {
    fn run_password_login<'a>(
        &'a self,
        base_url: &'a str,
        email: Option<&'a str>,
        profile: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(run_password_login(base_url, email, profile))
    }

    fn run_device_code_login<'a>(
        &'a self,
        args: LoginArgs,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(login_exchange::run(args))
    }

    fn run_browser_login<'a>(
        &'a self,
        base_url: &'a str,
        profile: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<(), BrowserLoginError>> + Send + 'a>> {
        Box::pin(run_browser_login(base_url, profile))
    }
}

async fn run_login_with_strategies(
    args: LoginArgs,
    strategies: &impl LoginStrategies,
) -> Result<()> {
    if args.password {
        let profile = args.profile.as_deref();
        let base_url = args.base_url.as_deref().unwrap_or(DEFAULT_LOGIN_BASE_URL);
        return strategies
            .run_password_login(base_url, args.email.as_deref(), profile)
            .await;
    }
    run_interactive_login_with_strategies(args, strategies).await
}

/// Browser/device login shared by explicit login and dead-session recovery.
async fn run_interactive_login_with_strategies(
    mut args: LoginArgs,
    strategies: &impl LoginStrategies,
) -> Result<()> {
    let profile = args.profile.as_deref();
    let base_url = args.base_url.as_deref().unwrap_or(DEFAULT_LOGIN_BASE_URL);
    if args.device {
        return strategies.run_device_code_login(args).await;
    }

    // The environment variable is the legacy spelling of --callback. Explicit
    // device mode above keeps precedence over it.
    args.callback |= std::env::var_os("NYXID_LOGIN_NO_DEVICE_FALLBACK").is_some();
    if !args.callback {
        if is_ci_environment() {
            bail!(
                "Detected CI environment (CI / GITHUB_ACTIONS / BUILDKITE / CIRCLECI / \
                 JENKINS_URL / GITLAB_CI set). Use `nyxid api-key create` and \
                 `NYXID_API_KEY` instead of interactive login."
            );
        }
        if !crate::wizard::is_wizard_eligible() && stderr_is_tty() {
            args.device = true;
        }
        return strategies.run_device_code_login(args).await;
    }

    match strategies.run_browser_login(base_url, profile).await {
        Ok(()) => Ok(()),
        Err(BrowserLoginError::CannotOpenBrowser(_)) => {
            eprintln!("Couldn't open a browser. Falling back to device-code login.");
            args.callback = false;
            args.device = true;
            strategies.run_device_code_login(args).await
        }
        Err(e) => Err(e.into()),
    }
}

// ---- Logout ----

/// Clear only the exact login that authenticated durable deletion acceptance.
/// A concurrent profile/account switch or a manually supplied unrelated token
/// never authorizes deleting the successor's local credentials.
pub(crate) fn clear_deleted_account_credentials(
    profile: Option<&str>,
    base_url: &str,
    generation: Option<&str>,
    access_token: &str,
) -> Result<()> {
    let _lock = acquire_refresh_lock(profile)?;
    if login_generation(profile).as_deref() != generation
        || read_saved_token_for(profile).as_deref() != Some(access_token)
        || read_saved_base_url_for(profile).is_none_or(|saved| {
            match (
                login_exchange::normalized_destination(&saved),
                login_exchange::normalized_destination(base_url),
            ) {
                (Ok(saved), Ok(requested)) => saved != requested,
                _ => true,
            }
        })
    {
        return Ok(());
    }
    clear_token_for(profile)
}

pub async fn run_logout(base_url: &str, profile: Option<&str>) -> Result<()> {
    let (generation, token, restricted) = {
        let _lock = acquire_refresh_lock(profile)?;
        validate_profile_destination(profile, base_url)?;
        (
            login_generation(profile),
            read_saved_token_for(profile).map(zeroize::Zeroizing::new),
            agent_key::is_agent_key_profile(profile),
        )
    };
    let base_url = base_url.trim_end_matches('/');
    // Remote revocation is best effort. An unsafe destination or client setup
    // failure must never send the credential or prevent guarded local cleanup.
    #[derive(PartialEq)]
    enum RemoteLogout {
        Revoked,
        AlreadyInvalid,
        Unconfirmed,
    }
    let remote_outcome = if let Some(token) = &token
        && let Ok(client) = build_credential_http_client_for_url(profile, base_url)
    {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let request = if restricted {
                client.delete(format!("{base_url}/api/v1/auth/agent-key/self"))
            } else {
                client.post(format!("{base_url}/api/v1/auth/logout"))
            };
            let response = match request.bearer_auth(token.as_str()).send().await {
                Ok(response) => response,
                Err(_) => return RemoteLogout::Unconfirmed,
            };
            if response.status().is_success() {
                return RemoteLogout::Revoked;
            }
            if restricted || response.status() != reqwest::StatusCode::UNAUTHORIZED {
                return RemoteLogout::Unconfirmed;
            }
            // Serialize with other CLI refreshes and re-read the captured login.
            // A new login must never be refreshed or revoked by old logout work.
            let Ok(_refresh_lock) = acquire_refresh_lock(profile) else {
                return RemoteLogout::Unconfirmed;
            };
            if login_generation(profile) != generation
                || read_saved_token_for(profile).as_deref() != Some(token.as_str())
            {
                return RemoteLogout::Unconfirmed;
            }
            let Some(refresh) = read_saved_refresh_token_for(profile).map(zeroize::Zeroizing::new)
            else {
                return RemoteLogout::Unconfirmed;
            };
            match exchange_refresh_token(&client, base_url, refresh.as_str()).await {
                RefreshExchange::Renewed {
                    access_token,
                    refresh_token,
                } => {
                    // Local logout owns the cleanup. Never publish this pair to
                    // storage where it could overwrite a replacement account.
                    let access = zeroize::Zeroizing::new(access_token);
                    let _refresh = zeroize::Zeroizing::new(refresh_token);
                    client
                        .post(format!("{base_url}/api/v1/auth/logout"))
                        .bearer_auth(access.as_str())
                        .send()
                        .await
                        .map_or(RemoteLogout::Unconfirmed, |response| {
                            if response.status().is_success() {
                                RemoteLogout::Revoked
                            } else {
                                RemoteLogout::Unconfirmed
                            }
                        })
                }
                RefreshExchange::Rejected(rejection) => {
                    if rejection.reason != RefreshRejectionReason::Other {
                        RemoteLogout::AlreadyInvalid
                    } else {
                        RemoteLogout::Unconfirmed
                    }
                }
                RefreshExchange::Network(_) => RemoteLogout::Unconfirmed,
            }
        })
        .await
        .unwrap_or(RemoteLogout::Unconfirmed)
    } else {
        RemoteLogout::Unconfirmed
    };
    let _lock = acquire_refresh_lock(profile)?;
    if login_generation(profile) != generation
        || (generation.is_none()
            && read_saved_token_for(profile).as_deref()
                != token.as_ref().map(|token| token.as_str()))
    {
        eprintln!("Logout finished for the previous login. The newer saved login was preserved.");
        return Ok(());
    }
    clear_token_for(profile)?;

    if remote_outcome == RemoteLogout::Revoked {
        eprintln!("Logged out. Credential revoked on the server and cleared locally.");
    } else if remote_outcome == RemoteLogout::AlreadyInvalid {
        eprintln!("Logged out. Server credential was already invalid; local credential cleared.");
    } else {
        eprintln!(
            "Logged out. Local credential cleared; server-side revocation could not be confirmed."
        );
    }
    Ok(())
}

// ---- Browser login (ported from login_cli.rs) ----

#[derive(Debug)]
pub enum BrowserLoginError {
    CannotOpenBrowser(std::io::Error),
    CallbackTimedOut,
    CallbackIo(anyhow::Error),
    Other(anyhow::Error),
}

impl std::fmt::Display for BrowserLoginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CannotOpenBrowser(e) => write!(f, "couldn't open browser: {e}"),
            Self::CallbackTimedOut => {
                write!(
                    f,
                    "Login timed out after {CALLBACK_TIMEOUT_SECS}s. Please try again."
                )
            }
            Self::CallbackIo(e) => write!(f, "{e}"),
            Self::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BrowserLoginError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CannotOpenBrowser(e) => Some(e),
            Self::CallbackTimedOut => None,
            Self::CallbackIo(e) | Self::Other(e) => e.source(),
        }
    }
}

async fn run_browser_login(
    base_url: &str,
    profile: Option<&str>,
) -> std::result::Result<(), BrowserLoginError> {
    let base_url = base_url.trim_end_matches('/');

    let frontend_url = fetch_frontend_url(base_url, profile)
        .await
        .map_err(BrowserLoginError::Other)?;

    let listener = TcpListener::bind("127.0.0.1:0")
        .context("Failed to bind local callback server")
        .map_err(BrowserLoginError::CallbackIo)?;
    let port = listener
        .local_addr()
        .context("Failed to read local callback server address")
        .map_err(BrowserLoginError::CallbackIo)?
        .port();

    let state = generate_state();
    let verifier = zeroize::Zeroizing::new(format!("{}{}", generate_state(), generate_state()));
    let challenge = cli_code_challenge(&verifier);
    let auth_url = build_cli_auth_url(&frontend_url, port, &state, &challenge)
        .map_err(BrowserLoginError::Other)?;

    eprintln!("Opening browser to log in...");
    eprintln!();
    eprintln!("If the browser does not open, visit:");
    eprintln!("  {auth_url}");
    eprintln!();
    eprintln!("If login fails, check the browser tab for details");
    eprintln!("(e.g. \"invite code required\" for new social sign-ups).");
    eprintln!();

    if let Err(e) = crate::browser::open_browser(&auth_url) {
        drop(listener);
        return Err(BrowserLoginError::CannotOpenBrowser(e));
    }

    let code = wait_for_callback(listener, &state).await?;
    let callback = redeem_cli_callback_code(base_url, profile, &code, &verifier)
        .await
        .map_err(BrowserLoginError::Other)?;
    replace_login_files(profile, || {
        save_base_url_for(profile, base_url)?;
        save_tokens_for(
            profile,
            &callback.access_token,
            callback.refresh_token.as_deref(),
        )
    })
    .map_err(BrowserLoginError::Other)?;

    eprintln!("Logged in successfully.");
    let token_path = token_file_path_for(profile).map_err(BrowserLoginError::Other)?;
    eprintln!("Token saved to {}", token_path.display());

    Ok(())
}

struct CallbackTokens {
    access_token: String,
    refresh_token: Option<String>,
}

fn cli_code_challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

async fn redeem_cli_callback_code(
    base_url: &str,
    profile: Option<&str>,
    code: &str,
    verifier: &str,
) -> Result<CallbackTokens> {
    #[derive(Deserialize)]
    struct Delivery {
        access_token: String,
        refresh_token: String,
    }
    let response = build_credential_http_client_for_url(profile, base_url)?
        .post(format!(
            "{}/api/v1/auth/cli-code/redeem",
            base_url.trim_end_matches('/')
        ))
        .json(&serde_json::json!({"code": code, "code_verifier": verifier}))
        .send()
        .await
        .context("Failed to redeem CLI sign-in code")?;
    if !response.status().is_success() {
        bail!("CLI sign-in code was not accepted. Run nyxid login again.");
    }
    let delivery: Delivery = response
        .json()
        .await
        .context("Invalid CLI sign-in response")?;
    if delivery.access_token.is_empty() || delivery.refresh_token.is_empty() {
        bail!("Invalid CLI sign-in response");
    }
    Ok(CallbackTokens {
        access_token: delivery.access_token,
        refresh_token: Some(delivery.refresh_token),
    })
}

async fn wait_for_callback(
    listener: TcpListener,
    expected_state: &str,
) -> std::result::Result<String, BrowserLoginError> {
    listener
        .set_nonblocking(true)
        .context("Failed to set listener to non-blocking")
        .map_err(BrowserLoginError::CallbackIo)?;
    let listener = tokio::net::TcpListener::from_std(listener)
        .context("Failed to create async listener")
        .map_err(BrowserLoginError::CallbackIo)?;

    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(CALLBACK_TIMEOUT_SECS);

    loop {
        let (mut stream, _) = tokio::time::timeout_at(deadline, listener.accept())
            .await
            .map_err(|_| BrowserLoginError::CallbackTimedOut)?
            .context("Failed to accept connection")
            .map_err(BrowserLoginError::CallbackIo)?;
        let read_deadline =
            deadline.min(tokio::time::Instant::now() + std::time::Duration::from_secs(5));
        let request =
            tokio::time::timeout_at(read_deadline, read_callback_request(&mut stream)).await;
        let code = match request {
            Ok(Ok(Some(request))) => parse_callback_request(&request, expected_state),
            _ => None,
        };
        if let Some(code) = code {
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n{}",
                callback_success_html()
            );
            let _ = tokio::time::timeout_at(
                deadline,
                tokio::io::AsyncWriteExt::write_all(&mut stream, response.as_bytes()),
            )
            .await;
            return Ok(code);
        }

        let response =
            "HTTP/1.1 404 Not Found\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
        let _ = tokio::time::timeout_at(
            read_deadline,
            tokio::io::AsyncWriteExt::write_all(&mut stream, response.as_bytes()),
        )
        .await;
    }
}

async fn read_callback_request(
    stream: &mut tokio::net::TcpStream,
) -> std::io::Result<Option<String>> {
    let mut request = Vec::new();
    let mut chunk = [0_u8; 256];
    while request.len() < MAX_CALLBACK_REQUEST_BYTES {
        let count = tokio::io::AsyncReadExt::read(stream, &mut chunk).await?;
        if count == 0 {
            return Ok(None);
        }
        request.extend_from_slice(&chunk[..count]);
        if request.len() > MAX_CALLBACK_REQUEST_BYTES {
            return Ok(None);
        }
        if request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            return Ok(String::from_utf8(request).ok());
        }
    }
    Ok(None)
}

fn parse_callback_request(request: &str, expected_state: &str) -> Option<String> {
    if request.len() > MAX_CALLBACK_REQUEST_BYTES {
        return None;
    }
    let first_line = request.lines().next()?;
    let parts: Vec<_> = first_line.split_whitespace().collect();
    if parts.len() != 3 || parts[0] != "GET" || !matches!(parts[2], "HTTP/1.0" | "HTTP/1.1") {
        return None;
    }
    let query = parts[1].strip_prefix("/callback?")?;
    if query.contains('#') {
        return None;
    }
    let params: Vec<_> = url::form_urlencoded::parse(query.as_bytes()).collect();
    if params.len() != 2 {
        return None;
    }
    let mut code = None;
    let mut state = None;
    for (name, value) in params {
        match name.as_ref() {
            "code" if code.is_none() => code = Some(value.into_owned()),
            "state" if state.is_none() => state = Some(value.into_owned()),
            _ => return None,
        }
    }
    if expected_state.is_empty() || state.as_deref() != Some(expected_state) {
        return None;
    }
    let code = code?;
    if code.len() != 64 || !code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(code)
}

fn generate_state() -> String {
    use rand_core::RngCore;
    let mut bytes = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn callback_success_html() -> &'static str {
    r#"<!doctype html>
<html>
<head><title>NyxID CLI</title></head>
<body style="display:flex;align-items:center;justify-content:center;min-height:100vh;font-family:system-ui;background:#0f172a;color:#e2e8f0">
<div style="text-align:center">
<h2>Authorization received</h2>
<p style="color:#94a3b8">Return to your terminal to finish signing in. You can close this tab.</p>
</div>
</body>
</html>"#
}

fn build_cli_auth_url(
    frontend_url: &str,
    port: u16,
    state: &str,
    challenge: &str,
) -> Result<String> {
    let mut url = url::Url::parse(&format!("{}/cli-auth", frontend_url.trim_end_matches('/')))
        .context("Invalid frontend URL")?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("port", &port.to_string());
        query.append_pair("state", state);
        query.append_pair("client_ua", CLI_USER_AGENT);
        query.append_pair("code_challenge", challenge);
    }
    Ok(url.into())
}

#[derive(Deserialize)]
struct PublicConfig {
    frontend_url: String,
}

pub async fn fetch_frontend_url(base_url: &str, profile: Option<&str>) -> Result<String> {
    let config_url = format!("{base_url}/api/v1/public/config");
    let client = build_cli_http_client(profile)?;

    let config: PublicConfig = client
        .get(&config_url)
        .send()
        .await
        .context("Failed to reach NyxID server")?
        .json()
        .await
        .context("Failed to parse server config")?;

    Ok(config.frontend_url.trim_end_matches('/').to_string())
}

fn client_label() -> Option<String> {
    hostname_from_env()
        .or_else(hostname_from_command)
        .map(|s| sanitize_client_label(&s))
        .filter(|s| !s.is_empty())
}

fn hostname_from_env() -> Option<String> {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("COMPUTERNAME")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
}

fn hostname_from_command() -> Option<String> {
    let output = std::process::Command::new("hostname").output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .filter(|s| !s.trim().is_empty())
}

fn sanitize_client_label(value: &str) -> String {
    value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect()
}

pub(crate) fn is_ci_environment() -> bool {
    [
        "CI",
        "GITHUB_ACTIONS",
        "BUILDKITE",
        "CIRCLECI",
        "JENKINS_URL",
        "GITLAB_CI",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
}

fn stderr_is_tty() -> bool {
    std::io::stderr().is_terminal()
}

// ---- Password login (ported from login_cli.rs) ----

async fn run_password_login(
    base_url: &str,
    email: Option<&str>,
    profile: Option<&str>,
) -> Result<()> {
    let client = build_credential_http_client_for_url(profile, base_url)?;
    let email = match email {
        Some(email) => email.to_string(),
        None => {
            eprint!("Email: ");
            std::io::stderr().flush()?;
            let mut email = String::new();
            std::io::stdin()
                .read_line(&mut email)
                .context("Failed to read email")?;
            email.trim().to_string()
        }
    };

    if email.is_empty() {
        bail!("Email is required");
    }

    let password = zeroize::Zeroizing::new(
        rpassword::prompt_password("Password: ").context("Failed to read password")?,
    );
    if password.is_empty() {
        bail!("Password is required");
    }

    let base_url = base_url.trim_end_matches('/');
    password_login::exchange_and_save(
        &client,
        base_url,
        &email,
        &password,
        profile,
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
        || {
            Ok(zeroize::Zeroizing::new(rpassword::prompt_password(
                "Authenticator or recovery code: ",
            )?))
        },
    )
    .await?;

    eprintln!("Logged in as {email}");
    eprintln!("Token saved to {}", token_file_path_for(profile)?.display());

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        BrowserLoginError, LoginStrategies, build_cli_auth_url, callback_success_html,
        is_ci_environment, jwt_sub_from_token, parse_callback_request, refresh_token_file_path_for,
        run_login_with_strategies, sanitize_client_label, token_dir_for_profile,
        token_file_path_for, validate_profile_name,
    };
    use crate::api::CLI_USER_AGENT;
    use anyhow::Result;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // ---- Profile validation ----

    #[test]
    fn profile_path_default() {
        let path = token_dir_for_profile(None).expect("default profile");
        assert!(path.to_string_lossy().ends_with(".nyxid"));
    }

    #[test]
    fn profile_path_named() {
        let path = token_dir_for_profile(Some("coding-agent")).expect("named profile");
        assert!(path.to_string_lossy().contains("profiles/coding-agent"));
    }

    #[test]
    fn profile_path_with_underscores() {
        let path = token_dir_for_profile(Some("my_agent_1")).expect("underscore profile");
        assert!(path.to_string_lossy().contains("profiles/my_agent_1"));
    }

    #[test]
    fn profile_name_validation_rejects_empty() {
        assert!(validate_profile_name("").is_err());
    }

    #[test]
    fn profile_name_validation_rejects_path_traversal() {
        assert!(validate_profile_name("../evil").is_err());
        assert!(validate_profile_name("foo/bar").is_err());
        assert!(validate_profile_name("..").is_err());
    }

    #[test]
    fn profile_name_validation_rejects_spaces() {
        assert!(validate_profile_name("my agent").is_err());
    }

    #[test]
    fn profile_name_validation_rejects_too_long() {
        let long_name = "a".repeat(65);
        assert!(validate_profile_name(&long_name).is_err());
    }

    #[test]
    fn profile_name_validation_accepts_valid() {
        assert!(validate_profile_name("coding-agent").is_ok());
        assert!(validate_profile_name("research_agent").is_ok());
        assert!(validate_profile_name("a1-b2_c3").is_ok());
        assert!(validate_profile_name("x").is_ok());
        let max_name = "a".repeat(64);
        assert!(validate_profile_name(&max_name).is_ok());
    }

    // ---- Token path tests ----

    #[test]
    fn token_path_is_under_home() {
        let path = token_file_path_for(None).expect("token path");
        assert!(path.to_string_lossy().contains(".nyxid"));
        assert!(path.to_string_lossy().ends_with("access_token"));
    }

    #[test]
    fn token_path_profile_is_under_profiles() {
        let path = token_file_path_for(Some("test-agent")).expect("profile token path");
        assert!(
            path.to_string_lossy()
                .contains(".nyxid/profiles/test-agent/access_token")
        );
    }

    #[test]
    fn refresh_token_path_is_under_home() {
        let path = refresh_token_file_path_for(None).expect("refresh token path");
        assert!(path.to_string_lossy().contains(".nyxid"));
        assert!(path.to_string_lossy().ends_with("refresh_token"));
    }

    fn callback_request(query: &str) -> String {
        format!("GET /callback?{query} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
    }

    #[test]
    fn callback_accepts_only_one_code_and_matching_state() {
        let code = "a".repeat(64);
        assert_eq!(
            parse_callback_request(
                &callback_request(&format!("code={code}&state=deadbeef")),
                "deadbeef"
            ),
            Some(code.clone())
        );
        for query in [
            format!("code={code}&state=wrong"),
            format!("code={code}&state=deadbeef&state=deadbeef"),
            format!("code={code}&code={code}&state=deadbeef"),
            format!("code={code}&state=deadbeef&access_token=bearer"),
            "access_token=bearer&refresh_token=refresh&state=deadbeef".into(),
            "code=short&state=deadbeef".into(),
            format!("code={code}&state=deadbeef#fragment"),
        ] {
            assert!(
                parse_callback_request(&callback_request(&query), "deadbeef").is_none(),
                "{query}"
            );
        }
        let valid = callback_request(&format!("code={code}&state=deadbeef"));
        for request in [
            valid.replace("GET ", "POST "),
            valid.replace("/callback?", "/callback-other?"),
            format!("{valid}{}", "x".repeat(4096)),
        ] {
            assert!(parse_callback_request(&request, "deadbeef").is_none());
        }
    }

    #[tokio::test]
    async fn callback_reads_fragmented_headers_and_ignores_invalid_requests() {
        use tokio::io::AsyncWriteExt;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let waiter = tokio::spawn(async move {
            super::wait_for_callback(listener, "deadbeef")
                .await
                .unwrap()
        });
        let mut invalid = tokio::net::TcpStream::connect(address).await.unwrap();
        invalid
            .write_all(callback_request("access_token=old&state=deadbeef").as_bytes())
            .await
            .unwrap();
        drop(invalid);
        let code = "b".repeat(64);
        let request = callback_request(&format!("code={code}&state=deadbeef"));
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        stream.write_all(&request.as_bytes()[..17]).await.unwrap();
        tokio::task::yield_now().await;
        stream.write_all(&request.as_bytes()[17..]).await.unwrap();
        assert_eq!(waiter.await.unwrap(), code);
    }

    #[tokio::test]
    async fn callback_redeems_code_and_verifier_in_body_without_redirecting() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_json, method, path},
        };
        let server = MockServer::start().await;
        let code = "a".repeat(64);
        let verifier = "b".repeat(64);
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/cli-code/redeem"))
            .and(body_json(
                serde_json::json!({"code":code,"code_verifier":verifier}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"access_token":"access","refresh_token":"refresh"}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let tokens = super::redeem_cli_callback_code(&server.uri(), None, &code, &verifier)
            .await
            .unwrap();
        assert_eq!(tokens.access_token, "access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("refresh"));
        let requests = server.received_requests().await.unwrap();
        assert!(requests[0].url.query().is_none());
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/cli-code/redeem"))
            .respond_with(ResponseTemplate::new(307).insert_header(
                "location",
                format!("{}/should-not-receive-credentials", server.uri()),
            ))
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            super::redeem_cli_callback_code(&server.uri(), None, &code, &verifier)
                .await
                .is_err()
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[test]
    fn success_html_is_not_empty() {
        assert!(callback_success_html().contains("Authorization received"));
    }

    #[test]
    fn build_cli_auth_url_keeps_verifier_out_of_url() {
        let verifier = "a".repeat(64);
        let challenge = super::cli_code_challenge(&verifier);
        let auth_url =
            build_cli_auth_url("https://app.example.com/", 43123, "deadbeef", &challenge)
                .expect("should build");
        assert!(!auth_url.contains(&verifier));
        let parsed = url::Url::parse(&auth_url).unwrap();
        let params = parsed
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(parsed.path(), "/cli-auth");
        assert_eq!(params.get("port").map(|v| v.as_ref()), Some("43123"));
        assert_eq!(params.get("state").map(|v| v.as_ref()), Some("deadbeef"));
        assert_eq!(
            params.get("client_ua").map(|v| v.as_ref()),
            Some(CLI_USER_AGENT)
        );
        assert_eq!(
            params.get("code_challenge").map(|v| v.as_ref()),
            Some(challenge.as_str())
        );
    }

    #[test]
    fn device_client_label_remains_sanitized_and_bounded() {
        let label = sanitize_client_label(&format!("  host\0{}  ", "x".repeat(100)));
        assert_eq!(label.chars().count(), 64);
        assert!(!label.chars().any(char::is_control));
        assert!(label.starts_with("host"));
    }

    #[test]
    fn is_ci_environment_detects_standard_ci_vars() {
        let _guard = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let keys = [
            "CI",
            "GITHUB_ACTIONS",
            "BUILDKITE",
            "CIRCLECI",
            "JENKINS_URL",
            "GITLAB_CI",
        ];
        let previous: Vec<_> = keys
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect();
        unsafe {
            for key in keys {
                std::env::remove_var(key);
            }
        }
        assert!(!is_ci_environment());

        unsafe {
            std::env::set_var("CI", "1");
        }
        assert!(is_ci_environment());

        unsafe {
            for (key, value) in previous {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    // ---- JWT sub extraction ----

    fn build_jwt(payload: &serde_json::Value) -> String {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let payload_json = serde_json::to_vec(payload).expect("serialize");
        let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_json);
        format!("{header}.{payload_b64}.signature-not-verified")
    }

    #[test]
    fn jwt_sub_extracts_user_uuid() {
        let token = build_jwt(&serde_json::json!({
            "sub": "7a3f1c8e-0000-4000-8000-000000000001",
            "exp": 9999999999i64,
        }));
        assert_eq!(
            jwt_sub_from_token(&token).as_deref(),
            Some("7a3f1c8e-0000-4000-8000-000000000001")
        );
    }

    #[test]
    fn jwt_sub_returns_none_for_malformed_token() {
        assert!(jwt_sub_from_token("not-a-jwt").is_none());
        assert!(jwt_sub_from_token("").is_none());
        assert!(jwt_sub_from_token("header.badbase64!!.sig").is_none());
    }

    #[test]
    fn jwt_sub_returns_none_when_claim_missing() {
        let token = build_jwt(&serde_json::json!({ "exp": 123 }));
        assert!(jwt_sub_from_token(&token).is_none());
    }

    #[test]
    fn jwt_sub_returns_none_when_claim_is_not_string() {
        let token = build_jwt(&serde_json::json!({ "sub": 42, "exp": 123 }));
        assert!(jwt_sub_from_token(&token).is_none());
    }

    #[test]
    fn jwt_exp_from_token_extracts_expiry() {
        let token = build_jwt(&serde_json::json!({"exp": 1700000000i64}));
        let exp = super::jwt_exp_from_token(&token).unwrap();
        assert_eq!(exp.timestamp(), 1700000000);
    }

    #[test]
    fn jwt_exp_from_token_returns_none_for_malformed() {
        assert!(super::jwt_exp_from_token("bad").is_none());
    }

    #[test]
    fn jwt_claim_string_from_token_extracts_arbitrary_claim() {
        let token = build_jwt(&serde_json::json!({"sub": "user-1", "iss": "nyxid", "exp": 999}));
        assert_eq!(
            super::jwt_claim_string_from_token(&token, "iss").as_deref(),
            Some("nyxid")
        );
    }

    #[test]
    fn jwt_claim_string_from_token_returns_none_for_missing_claim() {
        let token = build_jwt(&serde_json::json!({"exp": 999}));
        assert!(super::jwt_claim_string_from_token(&token, "iss").is_none());
    }

    #[test]
    fn dead_session_reason_headline_no_token() {
        assert!(
            super::DeadSessionReason::NoToken
                .headline()
                .contains("not logged in")
        );
    }

    #[test]
    fn refresh_rejection_classifies_server_envelopes() {
        use super::{RefreshRejection, RefreshRejectionReason};
        let revoked = RefreshRejection::classify(Some(&serde_json::json!({
            "error": "unauthorized", "error_code": 1001,
            "message": "Refresh token has been revoked"
        })));
        assert_eq!(revoked.reason, RefreshRejectionReason::Revoked);
        assert_eq!(revoked.code(), "refresh_token_revoked");
        let expired = RefreshRejection::classify(Some(&serde_json::json!({
            "error": "token_expired", "message": "Token expired"
        })));
        assert_eq!(expired.reason, RefreshRejectionReason::Expired);
        let missing = RefreshRejection::classify(Some(&serde_json::json!({
            "error": "unauthorized", "message": "Refresh token not found"
        })));
        assert_eq!(missing.reason, RefreshRejectionReason::NotFound);
        assert!(missing.headline().contains("No usable refresh token"));
        assert_eq!(
            RefreshRejection::classify(None).reason,
            RefreshRejectionReason::Other
        );
    }

    #[tokio::test]
    async fn exchange_refresh_token_reports_rejection_reason() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/refresh"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "error": "unauthorized",
                "error_code": 1001,
                "message": "Refresh token has been revoked"
            })))
            .mount(&server)
            .await;
        let client = reqwest::Client::new();
        match super::exchange_refresh_token(&client, &server.uri(), "stale").await {
            super::RefreshExchange::Rejected(rejection) => {
                assert_eq!(rejection.reason, super::RefreshRejectionReason::Revoked);
            }
            _ => panic!("expected a classified rejection"),
        }
    }

    #[test]
    fn dead_session_reason_headline_expired() {
        assert!(
            super::DeadSessionReason::Rejected(super::RefreshRejection::local(
                super::RefreshRejectionReason::Expired,
                "expired"
            ))
            .headline()
            .contains("expired")
        );
    }

    #[test]
    fn save_tokens_clears_stale_user_id_when_new_token_has_no_sub() {
        use std::env;
        use tempfile::tempdir;

        // Serialize HOME mutations across test modules — any concurrent
        // test touching $HOME uses the same lock.
        let _guard = crate::test_support::env_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let dir = tempdir().expect("tempdir");
        let prev_home = env::var_os("HOME");
        // SAFETY: guarded by `env_lock` above.
        unsafe {
            env::set_var("HOME", dir.path());
        }

        let profile = Some("stale-cleanup-test");
        let good_token = build_jwt(&serde_json::json!({
            "sub": "11111111-2222-3333-4444-555555555555",
            "exp": 9999999999i64,
        }));
        super::save_tokens_for(profile, &good_token, None).expect("save good");
        assert_eq!(
            super::read_saved_user_id_for(profile).as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );

        // New token carries no `sub` — prior attribution must not linger.
        let bad_token = build_jwt(&serde_json::json!({ "exp": 123 }));
        super::save_tokens_for(profile, &bad_token, None).expect("save bad");
        let user_id_path = super::user_id_file_path_for(profile).expect("path");
        assert!(
            !user_id_path.exists(),
            "stale user_id should be cleared when new token has no sub"
        );

        unsafe {
            match prev_home {
                Some(v) => env::set_var("HOME", v),
                None => env::remove_var("HOME"),
            }
        }
    }

    // ---- ensure_session preflight ----

    use crate::cli::{AuthArgs, OutputFormat};

    /// AuthArgs wired so `ensure_session` won't take the user-supplied-token
    /// shortcut: `access_token` is None and `access_token_env` points at a var
    /// we keep unset. Profile isolates token storage under the temp HOME.
    fn preflight_auth_args() -> AuthArgs {
        AuthArgs {
            base_url: Some("http://127.0.0.1:0".to_string()),
            access_token: None,
            access_token_env: "NYXID_ACCESS_TOKEN_PREFLIGHT_UNSET".to_string(),
            profile: Some("ensure-session-test".to_string()),
            output: OutputFormat::Table,
        }
    }

    /// RAII: lock the shared env mutex, point HOME at a fresh temp dir, and
    /// guarantee the preflight env var is unset. Restores HOME on drop. Mirrors
    /// `api.rs`'s `HomeGuard`; holding the lock across `.await` is intentional
    /// (the single-threaded test runtime never moves threads).
    struct PreflightHome {
        _dir: tempfile::TempDir,
        prev_home: Option<std::ffi::OsString>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl PreflightHome {
        fn set() -> Self {
            let guard = crate::test_support::env_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let dir = tempfile::tempdir().expect("tempdir");
            let prev_home = std::env::var_os("HOME");
            // SAFETY: serialized by `env_lock`.
            unsafe {
                std::env::set_var("HOME", dir.path());
                std::env::remove_var("NYXID_ACCESS_TOKEN_PREFLIGHT_UNSET");
            }
            Self {
                _dir: dir,
                prev_home,
                _guard: guard,
            }
        }
    }

    impl Drop for PreflightHome {
        fn drop(&mut self) {
            // SAFETY: serialized by `env_lock`.
            unsafe {
                match &self.prev_home {
                    Some(v) => std::env::set_var("HOME", v),
                    None => std::env::remove_var("HOME"),
                }
            }
        }
    }

    #[test]
    fn deleted_account_clear_matches_profile_token_and_generation_and_preserves_successor() {
        let _home = PreflightHome::set();
        let selected = Some("deleted-account");
        let sibling = Some("other-account");
        let base = "https://identity.example.test/nyxid";
        for profile in [selected, sibling] {
            super::replace_login_files(profile, || {
                super::save_base_url_for(profile, base)?;
                super::save_tokens_for(profile, "original-access", Some("original-refresh"))
            })
            .unwrap();
        }
        let generation = super::login_generation(selected);
        super::clear_deleted_account_credentials(
            selected,
            base,
            generation.as_deref(),
            "different-request-token",
        )
        .unwrap();
        assert_eq!(
            super::read_saved_token_for(selected).as_deref(),
            Some("original-access")
        );
        super::clear_deleted_account_credentials(
            selected,
            base,
            generation.as_deref(),
            "original-access",
        )
        .unwrap();
        assert!(super::read_saved_token_for(selected).is_none());
        assert_eq!(
            super::read_saved_token_for(sibling).as_deref(),
            Some("original-access")
        );
        super::replace_login_files(selected, || {
            super::save_base_url_for(selected, base)?;
            super::save_tokens_for(selected, "successor-access", Some("successor-refresh"))
        })
        .unwrap();
        super::clear_deleted_account_credentials(
            selected,
            base,
            generation.as_deref(),
            "original-access",
        )
        .unwrap();
        assert_eq!(
            super::read_saved_token_for(selected).as_deref(),
            Some("successor-access")
        );
        assert_eq!(
            super::read_saved_refresh_token_for(selected).as_deref(),
            Some("successor-refresh")
        );
        super::clear_deleted_account_credentials(
            selected,
            "https://different.example.test",
            super::login_generation(selected).as_deref(),
            "successor-access",
        )
        .unwrap();
        assert_eq!(
            super::read_saved_token_for(selected).as_deref(),
            Some("successor-access")
        );
    }

    #[test]
    fn accepted_account_deletion_survives_explicit_auth_and_a_concurrent_profile_switch() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let _home = PreflightHome::set();
        // The synchronous fixture owns process environment for the duration;
        // the HTTP runtime does not hold a std mutex on a Tokio worker task.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let server = MockServer::start().await;
                let profile = "accepted-delete";
                let mut explicit = crate::test_support::mock_auth(server.uri());
                explicit.profile = Some(profile.into());
                assert!(super::read_saved_token_for(Some(profile)).is_none());
                Mock::given(method("DELETE"))
                    .and(path("/api/v1/users/me"))
                    .respond_with(
                        ResponseTemplate::new(202)
                            .set_body_json(serde_json::json!({"status":"accepted"})),
                    )
                    .expect(1)
                    .mount(&server)
                    .await;
                crate::commands::profile::run(crate::cli::ProfileCommands::Delete {
                    yes: true,
                    auth: explicit,
                })
                .await
                .unwrap();
                assert!(super::read_saved_token_for(Some(profile)).is_none());
                server.reset().await;
                let base = server.uri();
                super::replace_login_files(Some(profile), || {
                    super::save_base_url_for(Some(profile), &base)?;
                    super::save_tokens_for(
                        Some(profile),
                        "test-access-token",
                        Some("original-refresh"),
                    )
                })
                .unwrap();
                // The real response arrives after a new local login has changed
                // destination, generation and token. Deletion still reports the
                // accepted server status and preserves that successor exactly.
                Mock::given(method("DELETE"))
                    .and(path("/api/v1/users/me"))
                    .respond_with(|_: &wiremock::Request| {
                        super::replace_login_files(Some("accepted-delete"), || {
                            super::save_base_url_for(
                                Some("accepted-delete"),
                                "https://successor.example.test",
                            )?;
                            super::save_tokens_for(
                                Some("accepted-delete"),
                                "successor-access",
                                Some("successor-refresh"),
                            )
                        })
                        .unwrap();
                        ResponseTemplate::new(202)
                            .set_body_json(serde_json::json!({"status":"accepted"}))
                    })
                    .expect(1)
                    .mount(&server)
                    .await;
                let mut explicit = crate::test_support::mock_auth(base);
                explicit.profile = Some(profile.into());
                crate::commands::profile::run(crate::cli::ProfileCommands::Delete {
                    yes: true,
                    auth: explicit,
                })
                .await
                .unwrap();
                assert_eq!(
                    super::read_saved_token_for(Some(profile)).as_deref(),
                    Some("successor-access")
                );
                assert_eq!(
                    super::read_saved_refresh_token_for(Some(profile)).as_deref(),
                    Some("successor-refresh")
                );
                assert_eq!(
                    super::read_saved_base_url_for(Some(profile)).as_deref(),
                    Some("https://successor.example.test")
                );
            });
    }

    #[test]
    fn password_mfa_persists_only_selected_profile_and_full_destination() {
        let _home = PreflightHome::set();
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {

        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let server = MockServer::start().await;
        Mock::given(path("/nyxid/api/v1/auth/login")).respond_with(ResponseTemplate::new(403)
            .set_body_json(serde_json::json!({"error_code":2002,"session_token":"private-challenge-00112233445566778899"})))
            .expect(1).mount(&server).await;
        Mock::given(path("/nyxid/api/v1/auth/mfa/verify")).respond_with(ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({"access_token":"selected-access-result","refresh_token":"selected-refresh-result"})))
            .expect(1).mount(&server).await;
        let base = format!("{}/nyxid", server.uri());
        let profile = Some("password-mfa-profile");
        let client = super::build_credential_http_client_for_url(profile, &base).unwrap();
        super::password_login::exchange_and_save(
            &client,
            &base,
            "user@example.test",
            "password",
            profile,
            true,
            || {
                Ok(zeroize::Zeroizing::new(
                    "00112233001122330011223300112233".into(),
                ))
            },
        )
        .await
        .unwrap();
        assert_eq!(
            super::read_saved_base_url_for(profile).as_deref(),
            Some(base.as_str())
        );
        assert_eq!(
            super::read_saved_token_for(profile).as_deref(),
            Some("selected-access-result")
        );
        assert_eq!(
            super::read_saved_refresh_token_for(profile).as_deref(),
            Some("selected-refresh-result")
        );
        assert!(super::read_saved_token_for(None).is_none());
        });
    }

    #[test]
    fn password_mfa_failure_preserves_all_profiles_and_success_replaces_only_selected() {
        let _home = PreflightHome::set();
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {

        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let selected = Some("mfa-selected");
        let sibling = Some("mfa-sibling");
        for profile in [None, selected, sibling] {
            super::save_base_url_for(profile, "https://old.example.test/nyxid").unwrap();
            super::save_tokens_for(profile, "old-access", Some("old-refresh")).unwrap();
        }
        fn snapshot(profile: Option<&str>) -> Vec<(String, Vec<u8>)> {
            let mut files = std::fs::read_dir(super::token_dir_for_profile(profile).unwrap())
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.file_type().unwrap().is_file())
                .map(|entry| {
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        std::fs::read(entry.path()).unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            files.sort();
            files
        }
        let before = [snapshot(None), snapshot(selected), snapshot(sibling)];
        let server = MockServer::start().await;
        let base = format!("{}/nyxid", server.uri());
        Mock::given(path("/nyxid/api/v1/auth/login")).respond_with(ResponseTemplate::new(403)
            .set_body_json(serde_json::json!({"error_code":2002,"session_token":"distinctive-secret-challenge-00112233445566778899"})))
            .expect(2).mount(&server).await;
        Mock::given(path("/nyxid/api/v1/auth/mfa/verify")).respond_with(ResponseTemplate::new(401)
            .set_body_json(serde_json::json!({"message":"distinctive-secret-password","session_token":"distinctive-secret-challenge","code":"distinctive-secret-recovery"})))
            .expect(1).mount(&server).await;
        let client = reqwest::Client::new();
        let failed = super::password_login::exchange_and_save(
            &client,
            &base,
            "user@example.test",
            "distinctive-secret-password",
            selected,
            true,
            || {
                // No credential storage may change before successful exchange.
                assert_eq!(
                    [snapshot(None), snapshot(selected), snapshot(sibling)],
                    before
                );
                Ok(zeroize::Zeroizing::new(
                    "00112233001122330011223300112233".into(),
                ))
            },
        )
        .await
        .unwrap_err();
        assert!(!format!("{failed:?} {failed}").contains("distinctive-secret"));
        assert_eq!(
            [snapshot(None), snapshot(selected), snapshot(sibling)],
            before
        );
        Mock::given(path("/nyxid/api/v1/auth/mfa/verify"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"access_token":"new-access","refresh_token":"new-refresh"}),
            ))
            .with_priority(1)
            .expect(1)
            .mount(&server)
            .await;
        super::password_login::exchange_and_save(
            &client,
            &base,
            "user@example.test",
            "password",
            selected,
            true,
            || {
                Ok(zeroize::Zeroizing::new(
                    "00112233001122330011223300112233".into(),
                ))
            },
        )
        .await
        .unwrap();
        assert_eq!(snapshot(None), before[0]);
        assert_eq!(snapshot(sibling), before[2]);
        assert_eq!(
            super::read_saved_token_for(selected).as_deref(),
            Some("new-access")
        );
        assert_eq!(
            super::read_saved_refresh_token_for(selected).as_deref(),
            Some("new-refresh")
        );
        assert_eq!(
            super::read_saved_base_url_for(selected).as_deref(),
            Some(base.as_str())
        );
        });
    }

    #[tokio::test]
    async fn ensure_session_skips_when_explicit_token_flag_set() {
        // The explicit-token shortcut returns before touching token storage or
        // the network, so no HOME mutation is needed.
        let mut auth = preflight_auth_args();
        auth.access_token = Some("explicit-token".to_string());
        super::ensure_session(&auth)
            .await
            .expect("explicit token is honored");
    }

    #[test]
    fn missing_agent_credential_identifies_profile_and_reauthorization_command() {
        let _home = PreflightHome::set();
        let mut auth = preflight_auth_args();
        for profile in [Some("ensure-session-test"), None] {
            auth.profile = profile.map(str::to_owned);
            let dir = token_dir_for_profile(profile).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("auth_kind"), "agent_key").unwrap();
            let error = super::resolve_access_token_with_source(&auth)
                .err()
                .expect("missing credential must fail")
                .to_string();
            let expected = if profile.is_some() {
                "This profile's Agent Key credential is missing. Run `nyxid login --agent-key --profile ensure-session-test` to authorize again."
            } else {
                "This profile's Agent Key credential is missing. Run `nyxid login --agent-key` to authorize again."
            };
            assert_eq!(error, expected);
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // serializes HOME/env mutations across tests
    async fn ensure_session_ok_for_unexpired_saved_token() {
        let _home = PreflightHome::set();
        let auth = preflight_auth_args();
        let token = build_jwt(&serde_json::json!({
            "sub": "11111111-2222-3333-4444-555555555555",
            "exp": 9999999999i64,
        }));
        super::save_tokens_for(auth.profile.as_deref(), &token, Some("refresh"))
            .expect("save token");

        super::ensure_session(&auth)
            .await
            .expect("unexpired token needs no network and is accepted");
    }

    #[tokio::test]
    async fn password_login_rejects_remote_cleartext_before_prompting() {
        let error = super::run_password_login(
            "http://cleartext-fixture.invalid",
            Some("fixture@example.test"),
            None,
        )
        .await
        .expect_err("remote HTTP must fail before reading a password");
        assert!(error.to_string().contains("requires HTTPS"));
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // serializes temporary credential storage
    async fn session_refresh_rejects_remote_cleartext_before_sending() {
        let _home = PreflightHome::set();
        let mut auth = preflight_auth_args();
        auth.base_url = Some("http://cleartext-fixture.invalid".to_string());
        let expired = build_jwt(&serde_json::json!({"exp": 1_000_000_000i64}));
        let refresh = uuid::Uuid::new_v4().to_string();
        super::save_tokens_for(auth.profile.as_deref(), &expired, Some(&refresh)).unwrap();
        let error = super::ensure_session(&auth)
            .await
            .expect_err("preflight must reject HTTP");
        assert!(error.to_string().contains("requires HTTPS"));
        let error = super::force_refresh_session(&auth)
            .await
            .expect_err("explicit refresh must reject HTTP");
        assert!(error.to_string().contains("requires HTTPS"));
        assert!(
            super::read_saved_refresh_token_for(auth.profile.as_deref()).as_deref()
                == Some(refresh.as_str())
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // serializes temporary credential storage
    async fn session_refresh_does_not_follow_body_preserving_redirects() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };
        let _home = PreflightHome::set();
        let origin = MockServer::start().await;
        let target = MockServer::start().await;
        let mut auth = preflight_auth_args();
        auth.base_url = Some(origin.uri());
        let expired = build_jwt(&serde_json::json!({"exp": 1_000_000_000i64}));
        let refresh = uuid::Uuid::new_v4().to_string();
        super::save_tokens_for(auth.profile.as_deref(), &expired, Some(&refresh)).unwrap();
        Mock::given(method("POST"))
            .and(path("/api/v1/auth/refresh"))
            .respond_with(ResponseTemplate::new(307).insert_header("Location", target.uri()))
            .expect(2)
            .mount(&origin)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": uuid::Uuid::new_v4().to_string(),
                "refresh_token": uuid::Uuid::new_v4().to_string(),
            })))
            .expect(0)
            .mount(&target)
            .await;
        assert!(super::ensure_session(&auth).await.is_err());
        assert!(super::force_refresh_session(&auth).await.is_err());
        assert!(
            super::read_saved_refresh_token_for(auth.profile.as_deref()).as_deref()
                == Some(refresh.as_str())
        );
        origin.verify().await;
        target.verify().await;
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn ensure_session_errors_when_no_token_and_headless() {
        // Test stdin is not a TTY, so handle_dead_session takes the
        // non-interactive branch and returns a clean error instead of hanging.
        let _home = PreflightHome::set();
        let auth = preflight_auth_args();

        let err = super::ensure_session(&auth)
            .await
            .expect_err("no token must error");
        let msg = format!("{err}");
        assert!(msg.contains("not logged in"), "unexpected message: {msg}");
        assert!(msg.contains("nyxid login"), "should point at login: {msg}");
    }

    /// Minimal one-shot HTTP server that answers the first request with a
    /// 200 `/auth/refresh` body. Returns the base URL to point the client at.
    async fn spawn_refresh_ok_server(access: &str, refresh: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let body = format!(
            r#"{{"access_token":"{access}","expires_in":900,"refresh_token":"{refresh}"}}"#
        );
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await; // body unparsed; respond regardless
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn ensure_session_silently_refreshes_expired_access_token() {
        // The headline behavior: expired access token + a usable refresh token
        // -> one silent /auth/refresh -> command proceeds with the new token,
        // no prompt. Exercises the `Refreshed` arm end to end through the
        // consolidated `exchange_refresh_token`.
        let _home = PreflightHome::set();
        let base = spawn_refresh_ok_server("new-access-token", "new-refresh-token").await;
        let mut auth = preflight_auth_args();
        auth.base_url = Some(base);

        let expired = build_jwt(&serde_json::json!({
            "sub": "11111111-2222-3333-4444-555555555555",
            "exp": 1_000_000_000i64, // 2001, expired
        }));
        // A non-JWT refresh token: `jwt_exp_from_token` returns None, so the
        // local short-circuit is skipped and the network refresh is attempted.
        super::save_tokens_for(
            auth.profile.as_deref(),
            &expired,
            Some("usable-refresh-token"),
        )
        .expect("save initial tokens");

        super::ensure_session(&auth)
            .await
            .expect("silent refresh should succeed without prompting");

        assert_eq!(
            super::read_saved_token_for(auth.profile.as_deref()).as_deref(),
            Some("new-access-token"),
            "preflight should persist the refreshed access token"
        );
        assert_eq!(
            super::read_saved_refresh_token_for(auth.profile.as_deref()).as_deref(),
            Some("new-refresh-token"),
            "preflight should persist the rotated refresh token"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn refresh_reuses_a_fresh_access_token_written_by_another_process() {
        // Another nyxid process already rotated the pair: the fresh access
        // token on disk is adopted and the (now stale) refresh token is never
        // presented to the server, so reuse detection cannot fire.
        let _home = PreflightHome::set();
        let mut auth = preflight_auth_args();
        auth.base_url = Some("http://127.0.0.1:9".to_string()); // unreachable: any exchange would fail
        let fresh = build_jwt(&serde_json::json!({
            "sub": "11111111-2222-3333-4444-555555555555",
            "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
        }));
        super::write_token_file(
            &super::token_file_path_for(auth.profile.as_deref()).expect("path"),
            &fresh,
        )
        .expect("write access token");
        super::write_token_file(
            &super::refresh_token_file_path_for(auth.profile.as_deref()).expect("path"),
            "stale-refresh-token",
        )
        .expect("write refresh token");
        assert!(matches!(
            super::refresh_saved_session(&auth).await,
            super::SessionRefresh::Refreshed
        ));
        // Token files are written atomically: no temp file is left behind.
        let dir = super::token_dir_for_profile(auth.profile.as_deref()).expect("dir");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp token files left behind: {leftovers:?}"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn ensure_session_errors_when_expired_and_no_refresh_token() {
        // Expired access token + no refresh token -> Unauthorized without any
        // network call -> dead-session path -> clean headless error.
        let _home = PreflightHome::set();
        let auth = preflight_auth_args();
        let expired = build_jwt(&serde_json::json!({
            "sub": "11111111-2222-3333-4444-555555555555",
            "exp": 1_000_000_000i64, // year 2001, well past
        }));
        // Save only the access token; leave no refresh token file.
        super::write_token_file(
            &super::token_file_path_for(auth.profile.as_deref()).expect("path"),
            &expired,
        )
        .expect("write access token");

        let err = super::ensure_session(&auth)
            .await
            .expect_err("expired token with no refresh must error");
        let msg = format!("{err}");
        assert!(
            msg.contains("No usable refresh token"),
            "unexpected message: {msg}"
        );
        assert!(msg.contains("nyxid login"), "should point at login: {msg}");
    }

    #[derive(Default)]
    struct MockLoginStrategies {
        browser_result: Mutex<Option<std::result::Result<(), BrowserLoginError>>>,
        password_calls: AtomicUsize,
        device_calls: AtomicUsize,
        browser_calls: AtomicUsize,
        clipboard: std::sync::atomic::AtomicBool,
    }

    impl LoginStrategies for MockLoginStrategies {
        fn run_password_login<'a>(
            &'a self,
            _base_url: &'a str,
            _email: Option<&'a str>,
            _profile: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
            Box::pin(async move {
                self.password_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }

        fn run_device_code_login<'a>(
            &'a self,
            args: crate::cli::LoginArgs,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
            Box::pin(async move {
                self.device_calls.fetch_add(1, Ordering::SeqCst);
                self.clipboard.store(args.clipboard, Ordering::SeqCst);
                Ok(())
            })
        }

        fn run_browser_login<'a>(
            &'a self,
            _base_url: &'a str,
            _profile: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<(), BrowserLoginError>> + Send + 'a>>
        {
            Box::pin(async move {
                self.browser_calls.fetch_add(1, Ordering::SeqCst);
                self.browser_result
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .unwrap_or(Ok(()))
            })
        }
    }

    fn login_args() -> crate::cli::LoginArgs {
        crate::cli::LoginArgs {
            base_url: Some("https://nyx-api.example".to_string()),
            password: false,
            device: false,
            agent_key: false,
            email: None,
            profile: None,
            ..Default::default()
        }
    }

    struct LoginEnvironment {
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl LoginEnvironment {
        fn set(callback: bool, ci: bool) -> Self {
            let guard = crate::test_support::env_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let keys = [
                "CI",
                "GITHUB_ACTIONS",
                "BUILDKITE",
                "CIRCLECI",
                "JENKINS_URL",
                "GITLAB_CI",
                "NYXID_LOGIN_NO_DEVICE_FALLBACK",
            ];
            let previous = keys
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
            unsafe {
                for key in keys {
                    std::env::remove_var(key);
                }
                if callback {
                    std::env::set_var("NYXID_LOGIN_NO_DEVICE_FALLBACK", "1");
                }
                if ci {
                    std::env::set_var("CI", "1");
                }
            }
            Self {
                previous,
                _guard: guard,
            }
        }
    }

    impl Drop for LoginEnvironment {
        fn drop(&mut self) {
            for (key, value) in &self.previous {
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn session_recovery_login_uses_only_browser_or_device_flow() {
        for environment_alias in [false, true] {
            let _env = LoginEnvironment::set(environment_alias, false);
            let strategies = MockLoginStrategies::default();
            super::run_interactive_login_with_strategies(login_args(), &strategies)
                .await
                .expect("session recovery login");
            assert!(strategies.password_calls.load(Ordering::SeqCst) == 0);
            assert_eq!(
                strategies.browser_calls.load(Ordering::SeqCst),
                usize::from(environment_alias)
            );
            assert_eq!(
                strategies.device_calls.load(Ordering::SeqCst),
                usize::from(!environment_alias)
            );
        }
    }

    #[tokio::test]
    async fn explicit_password_login_skips_browser_and_device_flow() {
        for environment_alias in [false, true] {
            let _env = LoginEnvironment::set(environment_alias, true);
            let strategies = MockLoginStrategies::default();
            let mut args = login_args();
            args.password = true;
            run_login_with_strategies(args, &strategies)
                .await
                .expect("explicit password login");
            assert!(strategies.password_calls.load(Ordering::SeqCst) == 1);
            assert_eq!(strategies.browser_calls.load(Ordering::SeqCst), 0);
            assert_eq!(strategies.device_calls.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn plain_login_defaults_to_selectable_device_flow_and_preserves_clipboard() {
        let _env = LoginEnvironment::set(false, false);
        let strategies = MockLoginStrategies::default();
        let mut args = login_args();
        args.clipboard = true;
        run_login_with_strategies(args, &strategies)
            .await
            .expect("device login");
        assert_eq!(strategies.browser_calls.load(Ordering::SeqCst), 0);
        assert_eq!(strategies.device_calls.load(Ordering::SeqCst), 1);
        assert!(strategies.clipboard.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn callback_flag_and_environment_alias_use_browser_flow() {
        for environment_alias in [false, true] {
            let _env = LoginEnvironment::set(environment_alias, false);
            let strategies = MockLoginStrategies::default();
            let mut args = login_args();
            args.callback = !environment_alias;
            run_login_with_strategies(args, &strategies)
                .await
                .expect("callback login");
            assert_eq!(strategies.browser_calls.load(Ordering::SeqCst), 1);
            assert_eq!(strategies.device_calls.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn browser_open_failure_falls_back_to_device_flow() {
        for environment_alias in [false, true] {
            let _env = LoginEnvironment::set(environment_alias, false);
            let strategies = MockLoginStrategies {
                browser_result: Mutex::new(Some(Err(BrowserLoginError::CannotOpenBrowser(
                    std::io::Error::new(std::io::ErrorKind::NotFound, "browser"),
                )))),
                ..Default::default()
            };
            let mut args = login_args();
            args.callback = !environment_alias;
            args.clipboard = true;
            run_login_with_strategies(args, &strategies)
                .await
                .expect("fallback succeeds");
            assert_eq!(strategies.browser_calls.load(Ordering::SeqCst), 1);
            assert_eq!(strategies.device_calls.load(Ordering::SeqCst), 1);
            assert!(strategies.clipboard.load(Ordering::SeqCst));
        }
    }

    #[tokio::test]
    async fn other_browser_errors_do_not_fall_back() {
        let _env = LoginEnvironment::set(false, false);
        let strategies = MockLoginStrategies {
            browser_result: Mutex::new(Some(Err(BrowserLoginError::Other(anyhow::anyhow!(
                "callback failed"
            ))))),
            ..Default::default()
        };
        let mut args = login_args();
        args.callback = true;
        assert!(run_login_with_strategies(args, &strategies).await.is_err());
        assert_eq!(strategies.device_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn explicit_device_flag_skips_browser_flow_even_with_environment_alias() {
        for environment_alias in [false, true] {
            let _env = LoginEnvironment::set(environment_alias, false);
            let strategies = MockLoginStrategies::default();
            let mut args = login_args();
            args.device = true;
            run_login_with_strategies(args, &strategies)
                .await
                .expect("device login");
            assert_eq!(strategies.browser_calls.load(Ordering::SeqCst), 0);
            assert_eq!(strategies.device_calls.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn ci_short_circuit_fires_before_network_or_browser() {
        let _env = LoginEnvironment::set(false, true);
        let strategies = MockLoginStrategies::default();
        let err = run_login_with_strategies(login_args(), &strategies)
            .await
            .expect_err("CI should fail");
        let msg = err.to_string();
        assert!(msg.contains("Detected CI environment"), "unexpected: {msg}");
        assert!(
            msg.contains("nyxid api-key create"),
            "missing api-key hint: {msg}"
        );
        assert_eq!(strategies.browser_calls.load(Ordering::SeqCst), 0);
        assert_eq!(strategies.device_calls.load(Ordering::SeqCst), 0);
    }
}

#[cfg(test)]
mod refresh_reason_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn structured_refresh_reasons_override_ambiguous_or_contradictory_prose() {
        for (wire, code) in [
            ("refresh_expired", "refresh_token_expired"),
            ("refresh_reused", "refresh_token_reused"),
            ("refresh_revoked", "refresh_token_revoked"),
            ("refresh_not_found", "refresh_token_not_found"),
            ("session_expired", "session_expired"),
            ("session_revoked", "session_revoked"),
            ("session_unavailable", "session_unavailable"),
        ] {
            let rejection = RefreshRejection::classify(Some(
                &json!({"error":"unauthorized", "message":"Refresh token has expired or been revoked", "details":{"reason":wire}}),
            ));
            assert_eq!(rejection.code(), code);
            assert_eq!(
                rejection.headline().contains("refresh token has expired"),
                wire == "refresh_expired"
            );
        }
    }
    #[test]
    fn legacy_and_unknown_reasons_keep_fallback_without_claiming_ambiguous_expiry() {
        for reason in [None, Some("future_reason"), Some("authentication_failed")] {
            for (message, code) in [
                ("Token expired", "refresh_token_expired"),
                ("Refresh token has been revoked", "refresh_token_revoked"),
                ("Refresh token not found", "refresh_token_not_found"),
                ("Session expired or revoked", "refresh_rejected"),
                (
                    "Refresh token has expired or been revoked",
                    "refresh_rejected",
                ),
            ] {
                let rejection = RefreshRejection::classify(Some(
                    &json!({"message":message, "details":{"reason":reason}}),
                ));
                assert_eq!(rejection.code(), code);
            }
        }
    }
}
