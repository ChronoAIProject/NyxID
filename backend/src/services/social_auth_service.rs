pub(crate) mod invite;

use chrono::Utc;
use mongodb::bson::{self, doc};
use serde::Deserialize;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::errors::{AppError, AppResult};
use crate::models::user::{
    COLLECTION_NAME as USERS, PROVIDER_DISPLAY_NAME, User, UserProfileConfig,
};

/// Supported social login providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocialProvider {
    GitHub,
    Google,
    Apple,
}

#[derive(Clone, Copy)]
pub(crate) enum BrowserFlow {
    Query,
    FormPostWithNonce,
}

impl SocialProvider {
    pub(crate) fn browser_flow(self) -> BrowserFlow {
        match self {
            Self::Google | Self::GitHub => BrowserFlow::Query,
            Self::Apple => BrowserFlow::FormPostWithNonce,
        }
    }

    /// Parse from URL path segment. Returns None for unsupported providers.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "github" => Some(Self::GitHub),
            "google" => Some(Self::Google),
            "apple" => Some(Self::Apple),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Google => "google",
            Self::Apple => "apple",
        }
    }
}

/// Normalized user profile from a social provider.
pub struct SocialProfile {
    pub provider: SocialProvider,
    pub provider_id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

pub(crate) fn configured_callback_base<'a>(config: &'a AppConfig, origin: Option<&str>) -> &'a str {
    // Callers pass a server-selected request origin, never a client redirect URL.
    if config.browser_sso.isolated_cookies && origin == Some(config.frontend_url.as_str()) {
        return config.frontend_url.trim_end_matches('/');
    }
    config
        .accepted_base_urls()
        .find(|base| Some(*base) == origin)
        .unwrap_or(&config.base_url)
        .trim_end_matches('/')
}

/// Build the OAuth authorization URL for the given provider.
pub fn build_authorization_url(
    provider: SocialProvider,
    state: &str,
    nonce: Option<&str>,
    config: &AppConfig,
    callback_origin: Option<&str>,
) -> AppResult<String> {
    let base_url = configured_callback_base(config, callback_origin);

    match provider {
        SocialProvider::GitHub => {
            let client_id = config.github_client_id.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("GitHub provider not configured".to_string())
            })?;
            // Verify secret is also configured
            config.github_client_secret.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("GitHub provider not configured".to_string())
            })?;

            let raw_redirect = format!("{base_url}/api/v1/auth/social/github/callback");
            let redirect_uri = urlencoding::encode(&raw_redirect);

            Ok(format!(
                "https://github.com/login/oauth/authorize?client_id={}&redirect_uri={}&scope=user:email&state={}",
                client_id, redirect_uri, state,
            ))
        }
        SocialProvider::Google => {
            let client_id = config.google_client_id.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("Google provider not configured".to_string())
            })?;
            config.google_client_secret.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("Google provider not configured".to_string())
            })?;

            let raw_redirect = format!("{base_url}/api/v1/auth/social/google/callback");
            let redirect_uri = urlencoding::encode(&raw_redirect);
            let scope = urlencoding::encode("openid email profile");

            Ok(format!(
                "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&scope={}&state={}&response_type=code&access_type=online",
                client_id, redirect_uri, scope, state,
            ))
        }
        SocialProvider::Apple => {
            let client_id = config.apple_client_id.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("Apple provider not configured".to_string())
            })?;
            if !config.apple_configured() {
                return Err(AppError::SocialAuthFailed(
                    "Apple provider not fully configured".to_string(),
                ));
            }
            let nonce = nonce.filter(|n| !n.is_empty()).ok_or_else(|| {
                AppError::SocialAuthFailed("Apple authorization requires nonce".to_string())
            })?;

            let raw_redirect = format!("{base_url}/api/v1/auth/social/apple/callback");
            let redirect_uri = urlencoding::encode(&raw_redirect);
            let scope = urlencoding::encode("name email");
            let nonce = urlencoding::encode(nonce);

            Ok(format!(
                "https://appleid.apple.com/auth/authorize?client_id={}&redirect_uri={}&scope={}&state={}&nonce={}&response_type=code&response_mode=form_post",
                client_id, redirect_uri, scope, state, nonce,
            ))
        }
    }
}

// --- Token exchange response types ---

#[derive(Deserialize)]
struct GitHubTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    #[serde(rename = "error_description")]
    _error_description: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct GoogleTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    #[serde(rename = "error_description")]
    _error_description: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct AppleTokenResponse {
    #[allow(dead_code)]
    access_token: Option<String>,
    id_token: Option<String>,
    error: Option<String>,
}

/// Exchange an authorization code for an access token.
pub async fn exchange_code(
    provider: SocialProvider,
    code: &str,
    config: &AppConfig,
    http_client: &reqwest::Client,
    callback_origin: Option<&str>,
) -> AppResult<String> {
    let base_url = configured_callback_base(config, callback_origin);

    match provider {
        SocialProvider::GitHub => {
            let client_id = config.github_client_id.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("GitHub provider not configured".to_string())
            })?;
            let client_secret = config.github_client_secret.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("GitHub provider not configured".to_string())
            })?;
            let redirect_uri = format!("{base_url}/api/v1/auth/social/github/callback");

            let resp = http_client
                .post("https://github.com/login/oauth/access_token")
                .header("Accept", "application/json")
                .form(&[
                    ("client_id", client_id),
                    ("client_secret", client_secret),
                    ("code", code),
                    ("redirect_uri", &redirect_uri),
                ])
                .send()
                .await
                .map_err(|_| {
                    tracing::error!("GitHub token exchange HTTP error");
                    AppError::SocialAuthFailed("Failed to exchange code with GitHub".to_string())
                })?;

            let body: GitHubTokenResponse = resp.json().await.map_err(|_| {
                tracing::error!("Invalid GitHub token response");
                AppError::SocialAuthFailed("Failed to exchange code with GitHub".to_string())
            })?;

            if let Some(err) = body.error {
                tracing::debug!(
                    provider = "github",
                    provider_code = super::provider_diagnostics::oauth_code(&err).code,
                    "Provider token exchange error"
                );
                return Err(AppError::SocialAuthFailed(
                    "Failed to exchange code with GitHub".to_string(),
                ));
            }

            body.access_token.ok_or_else(|| {
                AppError::SocialAuthFailed("No access token in GitHub response".to_string())
            })
        }
        SocialProvider::Google => {
            let client_id = config.google_client_id.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("Google provider not configured".to_string())
            })?;
            let client_secret = config.google_client_secret.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("Google provider not configured".to_string())
            })?;
            let redirect_uri = format!("{base_url}/api/v1/auth/social/google/callback");

            let resp = http_client
                .post("https://oauth2.googleapis.com/token")
                .form(&[
                    ("client_id", client_id),
                    ("client_secret", client_secret),
                    ("code", code),
                    ("redirect_uri", &redirect_uri),
                    ("grant_type", "authorization_code"),
                ])
                .send()
                .await
                .map_err(|_| {
                    tracing::error!("Google token exchange HTTP error");
                    AppError::SocialAuthFailed("Failed to exchange code with Google".to_string())
                })?;

            let body: GoogleTokenResponse = resp.json().await.map_err(|_| {
                tracing::error!("Invalid Google token response");
                AppError::SocialAuthFailed("Failed to exchange code with Google".to_string())
            })?;

            if let Some(err) = body.error {
                tracing::debug!(
                    provider = "google",
                    provider_code = super::provider_diagnostics::oauth_code(&err).code,
                    "Provider token exchange error"
                );
                return Err(AppError::SocialAuthFailed(
                    "Failed to exchange code with Google".to_string(),
                ));
            }

            body.access_token.ok_or_else(|| {
                AppError::SocialAuthFailed("No access token in Google response".to_string())
            })
        }
        SocialProvider::Apple => {
            let client_id = config.apple_client_id.as_deref().ok_or_else(|| {
                AppError::SocialAuthFailed("Apple provider not configured".to_string())
            })?;

            // Generate ephemeral client_secret JWT
            let client_secret =
                crate::crypto::apple_client_secret::generate_apple_client_secret(config)?;

            let redirect_uri = format!("{base_url}/api/v1/auth/social/apple/callback");

            let resp = http_client
                .post("https://appleid.apple.com/auth/token")
                .form(&[
                    ("client_id", client_id),
                    ("client_secret", client_secret.as_str()),
                    ("code", code),
                    ("redirect_uri", &redirect_uri),
                    ("grant_type", "authorization_code"),
                ])
                .send()
                .await
                .map_err(|_| {
                    tracing::error!("Apple token exchange HTTP error");
                    AppError::SocialAuthFailed("Failed to exchange code with Apple".to_string())
                })?;

            let body: AppleTokenResponse = resp.json().await.map_err(|_| {
                tracing::error!("Invalid Apple token response");
                AppError::SocialAuthFailed("Failed to exchange code with Apple".to_string())
            })?;

            if let Some(err) = body.error {
                tracing::debug!(
                    provider = "apple",
                    provider_code = super::provider_diagnostics::oauth_code(&err).code,
                    "Apple token exchange error"
                );
                return Err(AppError::SocialAuthFailed(
                    "Failed to exchange code with Apple".to_string(),
                ));
            }

            // Apple returns an id_token -- the caller verifies it via JWKS
            // and extracts profile from claims.
            body.id_token.ok_or_else(|| {
                AppError::SocialAuthFailed("No id_token in Apple response".to_string())
            })
        }
    }
}

// --- User profile response types ---

#[derive(Deserialize)]
struct GitHubUser {
    id: u64,
    login: String,
    name: Option<String>,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct GitHubEmail {
    email: Option<String>,
    #[serde(default)]
    primary: bool,
    #[serde(default)]
    verified: bool,
}

#[derive(Deserialize)]
struct GoogleUserInfo {
    sub: String,
    email: String,
    email_verified: Option<bool>,
    name: Option<String>,
    picture: Option<String>,
}

pub struct FetchedSocialProfile {
    pub profile: SocialProfile,
    /// GitHub can supply a login handle as the stored default without supplying a name.
    pub has_provider_name: bool,
}

/// Fetch the user profile from the social provider using the access token.
pub async fn fetch_user_profile(
    provider: SocialProvider,
    access_token: &str,
    http_client: &reqwest::Client,
) -> AppResult<FetchedSocialProfile> {
    match provider {
        SocialProvider::GitHub => fetch_github_profile(access_token, http_client).await,
        SocialProvider::Google => {
            let profile = fetch_google_profile(access_token, http_client).await?;
            Ok(FetchedSocialProfile {
                has_provider_name: profile
                    .display_name
                    .as_deref()
                    .is_some_and(|n| !n.trim().is_empty()),
                profile,
            })
        }
        SocialProvider::Apple => Err(AppError::SocialAuthFailed(
            "Apple does not support userinfo endpoint. Use ID token flow.".to_string(),
        )),
    }
}

/// Build a SocialProfile from a verified Apple ID token.
///
/// Apple does not have a userinfo endpoint -- profile comes from the ID token itself.
/// Note: display_name is NOT available from the ID token. Apple only sends the name
/// in the initial POST body (handled in the callback handler).
pub fn profile_from_apple_id_token(
    claims: &crate::crypto::jwks::AppleIdTokenClaims,
) -> AppResult<SocialProfile> {
    let email = claims.email.clone().ok_or(AppError::SocialAuthNoEmail)?;

    // Accept the email even if email_verified is not explicitly true.
    // Apple private relay emails are always verified by Apple.
    // However, reject if explicitly unverified.
    if claims.is_email_verified() == Some(false) {
        return Err(AppError::SocialAuthNoEmail);
    }

    Ok(SocialProfile {
        provider: SocialProvider::Apple,
        provider_id: claims.sub.clone(),
        email,
        display_name: None, // Apple only sends name in first auth POST body
        avatar_url: None,   // Apple never provides avatars
    })
}

async fn fetch_github_profile(
    access_token: &str,
    http_client: &reqwest::Client,
) -> AppResult<FetchedSocialProfile> {
    let user: GitHubUser = http_client
        .get("https://api.github.com/user")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("User-Agent", "NyxID")
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| {
            tracing::error!("GitHub user API HTTP error");
            AppError::SocialAuthFailed("Failed to fetch profile from GitHub".to_string())
        })?
        .json()
        .await
        .map_err(|_| {
            tracing::error!("GitHub user API parse error");
            AppError::SocialAuthFailed("Invalid profile response from GitHub".to_string())
        })?;

    // Always use /user/emails to get a verified email. The /user endpoint
    // email may not carry explicit verification status. The /user/emails
    // endpoint returns verification flags so we can guarantee a verified
    // address.
    let email = fetch_github_primary_email(access_token, http_client).await?;

    Ok(github_social_profile(user, email))
}

fn github_social_profile(user: GitHubUser, email: String) -> FetchedSocialProfile {
    FetchedSocialProfile {
        has_provider_name: user.name.as_deref().is_some_and(|n| !n.trim().is_empty()),
        profile: SocialProfile {
            provider: SocialProvider::GitHub,
            provider_id: user.id.to_string(),
            email,
            display_name: user.name.or(Some(user.login)),
            avatar_url: user.avatar_url,
        },
    }
}

async fn fetch_github_primary_email(
    access_token: &str,
    http_client: &reqwest::Client,
) -> AppResult<String> {
    let emails: Vec<GitHubEmail> = http_client
        .get("https://api.github.com/user/emails")
        .header("Authorization", format!("Bearer {access_token}"))
        .header("User-Agent", "NyxID")
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| {
            tracing::error!("GitHub emails API HTTP error");
            AppError::SocialAuthFailed("Failed to fetch emails from GitHub".to_string())
        })?
        .json()
        .await
        .map_err(|_| {
            tracing::error!("GitHub emails API parse error");
            AppError::SocialAuthFailed("Invalid email response from GitHub".to_string())
        })?;

    verified_github_email(&emails)
}

fn verified_github_email(emails: &[GitHubEmail]) -> AppResult<String> {
    emails
        .iter()
        .filter(|e| e.verified)
        .filter_map(|e| Some((e.primary, e.email.as_deref()?.trim())))
        .filter(|(_, email)| validator::ValidateEmail::validate_email(email))
        .min_by_key(|(primary, _)| !primary)
        .map(|(_, email)| email.to_owned())
        .ok_or(AppError::SocialAuthNoEmail)
}

async fn fetch_google_profile(
    access_token: &str,
    http_client: &reqwest::Client,
) -> AppResult<SocialProfile> {
    let info: GoogleUserInfo = http_client
        .get("https://www.googleapis.com/oauth2/v3/userinfo")
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .map_err(|_| {
            tracing::error!("Google userinfo API HTTP error");
            AppError::SocialAuthFailed("Failed to fetch profile from Google".to_string())
        })?
        .json()
        .await
        .map_err(|_| {
            tracing::error!("Google userinfo API parse error");
            AppError::SocialAuthFailed("Invalid profile response from Google".to_string())
        })?;

    if info.email_verified == Some(false) {
        return Err(AppError::SocialAuthNoEmail);
    }

    Ok(SocialProfile {
        provider: SocialProvider::Google,
        provider_id: info.sub,
        email: info.email,
        display_name: info.name,
        avatar_url: info.picture,
    })
}

/// Outcome of resolving a social login against existing user records.
///
/// This enum captures the business-logic decision so it can be unit-tested
/// independently of database I/O.
#[derive(Debug)]
enum SocialLoginOutcome {
    /// Returning social user (same provider + provider_id). Update profile.
    UpdateReturning { user: User, update: bson::Document },
    /// Link (or re-link) social identity to an existing email-matched user.
    ///
    /// **Policy:** We allow re-linking even if a different social provider is
    /// already set. This follows the same pattern as Auth0, Supabase Auth,
    /// and Firebase Auth — a provider's verified-email assertion is sufficient
    /// to prove account ownership. This function is also called by the mobile
    /// token-exchange flow (`social_token_exchange_service`), so the policy
    /// applies uniformly across all social login entry points.
    LinkToExisting { user: User, update: bson::Document },
    /// No matching user found; create a brand-new account.
    ///
    /// `find_or_create_user` only honors this branch when its
    /// `allow_new_users` argument is `true` (i.e. when the invite-code gate
    /// is disabled for public launch). Otherwise it rejects the sign-in
    /// with `SocialAuthRegistrationClosed`.
    CreateNew(User),
}

fn sync_provider_name(update: &mut bson::Document, user: &User, profile: &SocialProfile) {
    if let Some(name) = &profile.display_name
        && (user.display_name.is_none()
            || user.display_name == user.profile_config.provider_display_name)
    {
        update.insert("display_name", name);
        update.insert(PROVIDER_DISPLAY_NAME, name);
    }
}

/// Pure business-logic resolver: given DB lookup results and the incoming
/// social profile, determine what action `find_or_create_user` should take.
///
/// This function contains NO database calls so it can be tested directly.
fn resolve_social_login(
    existing_social: Option<User>,
    existing_email: Option<User>,
    profile: &SocialProfile,
) -> AppResult<SocialLoginOutcome> {
    // Case 1: Returning social user (same provider + provider_id)
    if let Some(user) = existing_social {
        if !user.is_active {
            return Err(AppError::SocialAuthDeactivated);
        }

        let now = Utc::now();
        let mut update = doc! {
            "last_login_at": bson::DateTime::from_chrono(now),
            "updated_at": bson::DateTime::from_chrono(now),
        };
        sync_provider_name(&mut update, &user, profile);
        if let Some(ref avatar) = profile.avatar_url {
            update.insert("avatar_url", avatar);
        }
        return Ok(SocialLoginOutcome::UpdateReturning { user, update });
    }

    // Case 2: Existing email user — link or re-link social identity.
    //
    // Trust the provider's email verification: this is an accepted industry
    // pattern used by Auth0, Supabase Auth, and Firebase Auth. The provider
    // has already verified the email address as part of its own OAuth flow.
    //
    // If the user already has a different social provider linked, we allow
    // re-linking to the new provider. This supports users who have accounts
    // with multiple social providers sharing the same verified email address.
    if let Some(user) = existing_email {
        if !user.is_active {
            return Err(AppError::SocialAuthDeactivated);
        }

        let now = Utc::now();
        let mut update = doc! {
            "social_provider": profile.provider.as_str(),
            "social_provider_id": &profile.provider_id,
            "last_login_at": bson::DateTime::from_chrono(now),
            "updated_at": bson::DateTime::from_chrono(now),
        };
        sync_provider_name(&mut update, &user, profile);
        if user.avatar_url.is_none()
            && let Some(ref avatar) = profile.avatar_url
        {
            update.insert("avatar_url", avatar);
        }
        if !user.email_verified {
            update.insert("email_verified", true);
        }
        return Ok(SocialLoginOutcome::LinkToExisting { user, update });
    }

    // Case 3: New social user
    let now = Utc::now();
    let user_id = Uuid::new_v4().to_string();
    let email_lower = profile.email.to_lowercase();

    let new_user = User {
        execution_permission_enrollment: None,
        id: user_id,
        email: email_lower,
        password_hash: None,
        display_name: profile.display_name.clone(),
        slug: None,
        avatar_url: profile.avatar_url.clone(),
        email_verified: true,
        email_verification_token: None,
        email_verification_expires_at: None,
        password_reset_token: None,
        password_reset_expires_at: None,
        is_active: true,
        is_admin: false,
        is_operator: false,
        role_ids: vec![],
        group_ids: vec![],
        invite_code_id: None,
        mfa_enabled: false,
        social_provider: Some(profile.provider.as_str().to_string()),
        social_provider_id: Some(profile.provider_id.clone()),
        user_type: crate::models::user::UserType::Person,
        primary_org_id: None,
        created_at: now,
        updated_at: now,
        last_login_at: Some(now),
        profile_config: UserProfileConfig {
            provider_display_name: profile.display_name.clone(),
            ..Default::default()
        },
    };

    Ok(SocialLoginOutcome::CreateNew(new_user))
}

fn is_duplicate_key_error(e: &mongodb::error::Error) -> bool {
    if let mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(we)) =
        e.kind.as_ref()
    {
        return we.code == 11000
            && we
                .message
                .contains("social_provider_1_social_provider_id_1");
    }
    false
}

fn map_social_link_error(e: mongodb::error::Error) -> AppError {
    if is_duplicate_key_error(&e) {
        return AppError::SocialAuthConflict;
    }
    AppError::DatabaseError(e)
}

/// Outcome of [`find_or_create_user`]. Carries the resolved `User` plus a
/// boolean indicating whether the social-auth call materialized a brand-new
/// user row. The `was_newly_created` flag is the only honest way for the
/// caller to distinguish first-time signup from returning login, since the
/// underlying `User` model has no "created during this call" marker. The
/// signup telemetry event (`user.signed_up`) is gated on this flag.
#[derive(Clone, Debug)]
pub struct FindOrCreateUserResult {
    pub user: User,
    /// `true` only on `SocialLoginOutcome::CreateNew` — both
    /// `UpdateReturning` (same social identity returning) and
    /// `LinkToExisting` (existing email picked up a social link) are
    /// "returning" branches.
    pub was_newly_created: bool,
}

/// Find an existing user by social identity or email, or create a new one.
///
/// The returned user includes the profile as stored by this login.
///
/// When `allow_new_users` is `false`, first-time social sign-ups are rejected
/// with `SocialAuthRegistrationClosed`. This mirrors the invite-code gate on
/// email/password registration — callers should use the global invitation-code flag.
pub async fn find_or_create_user(
    db: &mongodb::Database,
    profile: &SocialProfile,
    allow_new_users: bool,
) -> AppResult<FindOrCreateUserResult> {
    find_or_create_user_with_invite(db, profile, allow_new_users, None).await
}

pub async fn find_or_create_user_with_invite(
    db: &mongodb::Database,
    profile: &SocialProfile,
    allow_new_users: bool,
    reservation: Option<&super::invite_code_service::InviteReservation>,
) -> AppResult<FindOrCreateUserResult> {
    let users = db.collection::<User>(USERS);

    let existing_social = users
        .find_one(doc! {
            "social_provider": profile.provider.as_str(),
            "social_provider_id": &profile.provider_id,
        })
        .await?;

    let existing_email = if existing_social.is_none() {
        let email_lower = profile.email.to_lowercase();
        // Restrict to person accounts -- orgs share the email field but
        // must never be reachable via social login.
        users
            .find_one(doc! {
                "email": &email_lower,
                "user_type": "person",
            })
            .await?
    } else {
        None
    };

    match resolve_social_login(existing_social, existing_email, profile)? {
        SocialLoginOutcome::UpdateReturning { user, update }
        | SocialLoginOutcome::LinkToExisting { user, update } => Ok(FindOrCreateUserResult {
            user: update_social_profile(&users, &user, update).await?,
            was_newly_created: false,
        }),
        SocialLoginOutcome::CreateNew(mut new_user) => {
            if !allow_new_users {
                tracing::info!(
                    provider = %profile.provider.as_str(),
                    "First-time social sign-up rejected: invite code required"
                );
                return Err(AppError::SocialAuthRegistrationClosed);
            }

            // A reserved invitation or public registration permits a new account.
            let default_role_ids = crate::services::role_service::get_default_role_ids(db).await?;
            new_user.role_ids = default_role_ids;

            if let Some(reservation) = reservation {
                new_user.invite_code_id = Some(reservation.invite_code_id.clone());
                super::invite_code_service::commit_signup(db, reservation, &new_user)
                    .await
                    .map_err(|error| match error {
                        AppError::DatabaseError(error) => map_social_link_error(error),
                        error => error,
                    })?;
            } else {
                Box::pin(super::auth_service::insert_user_with_wallet_setup(
                    db, &new_user,
                ))
                .await
                .map_err(|error| match error {
                    AppError::DatabaseError(error) => map_social_link_error(error),
                    error => error,
                })?;
            }
            super::billing::schedules::eligibility::after_user_created(
                db,
                &new_user.id,
                new_user.created_at,
            )
            .await;
            tracing::info!(
                user_id = %new_user.id,
                provider = %profile.provider.as_str(),
                "Social user created"
            );
            Ok(FindOrCreateUserResult {
                user: new_user,
                was_newly_created: true,
            })
        }
    }
}

async fn update_social_profile(
    users: &mongodb::Collection<User>,
    user: &User,
    mut update: bson::Document,
) -> AppResult<User> {
    use mongodb::options::ReturnDocument;

    if update.contains_key("display_name") {
        // A profile save can confirm the same text between lookup and write.
        let expected = doc! {
            "_id": &user.id,
            "display_name": &user.display_name,
            PROVIDER_DISPLAY_NAME: &user.profile_config.provider_display_name,
        };
        if let Some(updated) = users
            .find_one_and_update(expected, doc! { "$set": &update })
            .return_document(ReturnDocument::After)
            .await
            .map_err(map_social_link_error)?
        {
            return Ok(updated);
        }
        update.remove("display_name");
        update.remove(PROVIDER_DISPLAY_NAME);
    }

    users
        .find_one_and_update(doc! { "_id": &user.id }, doc! { "$set": update })
        .return_document(ReturnDocument::After)
        .await
        .map_err(map_social_link_error)?
        .ok_or(AppError::SocialAuthDeactivated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_login_fallback_is_not_a_signup_name() {
        for (name, has_provider_name) in [(None, false), (Some("  "), false), (Some("Octo"), true)]
        {
            let fetched = github_social_profile(
                GitHubUser {
                    id: 1,
                    login: "octocat".into(),
                    name: name.map(str::to_owned),
                    avatar_url: None,
                },
                "octo@example.test".into(),
            );
            assert_eq!(fetched.has_provider_name, has_provider_name);
            assert_eq!(
                fetched.profile.display_name.as_deref(),
                name.or(Some("octocat"))
            );
        }
    }

    #[test]
    fn provider_from_str_valid() {
        assert_eq!(
            SocialProvider::parse("github"),
            Some(SocialProvider::GitHub)
        );
        assert_eq!(
            SocialProvider::parse("google"),
            Some(SocialProvider::Google)
        );
        assert_eq!(SocialProvider::parse("apple"), Some(SocialProvider::Apple));
    }

    #[test]
    fn provider_from_str_invalid() {
        assert_eq!(SocialProvider::parse("facebook"), None);
        assert_eq!(SocialProvider::parse(""), None);
        assert_eq!(SocialProvider::parse("GitHub"), None);
    }

    #[test]
    fn provider_as_str() {
        assert_eq!(SocialProvider::GitHub.as_str(), "github");
        assert_eq!(SocialProvider::Google.as_str(), "google");
        assert_eq!(SocialProvider::Apple.as_str(), "apple");
    }

    #[test]
    fn provider_roundtrip() {
        for name in &["github", "google", "apple"] {
            let provider = SocialProvider::parse(name).unwrap();
            assert_eq!(provider.as_str(), *name);
        }
    }

    fn make_test_config(
        github_id: Option<&str>,
        github_secret: Option<&str>,
        google_id: Option<&str>,
        google_secret: Option<&str>,
    ) -> AppConfig {
        AppConfig {
            crash_reporting: Default::default(),
            port: 3001,
            shutdown_drain_timeout_secs: crate::config::DEFAULT_SHUTDOWN_DRAIN_TIMEOUT_SECS,
            admin_setup_secret_hash: None,
            auth_device_eight_char_codes: false,
            resource_request_proof_enabled: false,
            base_url: "http://localhost:3001".to_string(),
            chrono_probe_url: None,
            invocation_diagnostics_enabled: false,
            frontend_url: "http://localhost:3000".to_string(),
            database_url: "mongodb://localhost:27017/nyxid".to_string(),
            database_max_connections: 10,
            database_stall_restart_enabled: true,
            environment: "development".to_string(),
            jwt_private_key_path: "keys/private.pem".to_string(),
            jwt_public_key_path: "keys/public.pem".to_string(),
            jwt_retained_public_key_paths: Vec::new(),
            domain_aliases: Default::default(),
            jwt_issuer: "http://localhost:3001".to_string(),
            jwt_access_ttl_secs: 900,
            jwt_relay_reply_ttl_secs: 1800,
            jwt_relay_callback_ttl_secs: 300,
            jwt_relay_access_ttl_secs: 300,
            jwt_assistant_forward_ttl_secs: 300,
            jwt_refresh_ttl_secs: 604800,
            release_integrity_manifest_url: None,
            credential_accept_dist_dir: "frontend/dist/credential-accept".to_string(),
            google_client_id: google_id.map(String::from),
            google_client_secret: google_secret.map(String::from),
            github_client_id: github_id.map(String::from),
            github_client_secret: github_secret.map(String::from),
            apple_client_id: None,
            apple_team_id: None,
            apple_key_id: None,
            apple_private_key_path: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
            smtp_from_address: None,
            encryption_key: Some("ab".repeat(32)),
            encryption_key_previous: None,
            allow_legacy_record_reads: true,
            contextual_record_writes: true,
            rate_limit_per_second: 10,
            rate_limit_burst: 30,
            rate_limit_per_ip_per_second: 30,
            cma_creation_outcome_epoch: None,
            platform_service_rate_limit_per_second: 2,
            platform_service_rate_limit_burst: 10,
            trusted_proxy_ips: vec![],
            rate_limit_exempt_ips: vec![],
            mtls_client_cert_header: None,
            broker_require_sender_constraint: false,
            broker_require_admin_capability: false,
            hmac_keyset_path: None,
            cli_pairing_hmac_key: None,
            audit_chain_hmac_key: None,
            billing_ledger_hmac_key: None,
            billing_exact_cutover_drained: false,
            chain_verify_interval_secs: 0,
            sa_token_ttl_secs: 3600,
            telemetry_dsn: None,
            telemetry_host: None,
            share_analytics: false,
            cookie_domain: None,
            browser_sso: Default::default(),
            telegram_bot_token: None,
            telegram_webhook_secret: None,
            telegram_webhook_url: None,
            telegram_bot_username: None,
            openai_apps_challenge_token: None,
            approval_expiry_interval_secs: 5,
            connect_link_expiry_sweep_interval_secs: 60,
            agent_key_login_sweep_interval_secs: 60,
            oauth_refresh_sweep_interval_secs: 600,
            oauth_refresh_sweep_window_secs: 900,
            connection_expiry_notifications: true,
            fcm_service_account_path: None,
            fcm_project_id: None,
            apns_key_path: None,
            apns_key_id: None,
            apns_team_id: None,
            apns_topic: None,
            android_app_package: None,
            android_app_sha256_cert_fingerprints: Vec::new(),
            mobile_app_return_schemes: Vec::new(),
            mobile_social_redirect_uris: Vec::new(),
            apns_sandbox: true,
            key_provider: "local".to_string(),
            aws_kms_key_arn: None,
            aws_kms_key_arn_previous: None,
            gcp_kms_key_name: None,
            gcp_kms_key_name_previous: None,
            instance_name: "test-backend".to_string(),
            automation_continuation_v2_enabled: false,
            security_rollout: Default::default(),
            admin_mfa_enforcement: Default::default(),
            auth_verification_legacy_cutoff_at: None,
            internal_bind_addr: "127.0.0.1:3002".to_string(),
            metrics_bind_addr: None,
            internal_advertise_url: "http://127.0.0.1:3002".to_string(),
            internal_dispatch_hmac_key: None,
            internal_auth_max_skew_secs: 30,
            internal_nonce_ttl_secs: 120,
            internal_duplex_handshake_timeout_secs: 5,
            node_owner_lease_ttl_secs: 90,
            node_owner_lease_renew_secs: 30,
            cluster_lease_ttl_secs: 30,
            cluster_lease_renew_secs: 10,
            cluster_slot_ttl_secs: 30,
            cluster_slot_renew_secs: 10,
            mcp_notification_poll_interval_ms: 250,
            mcp_notification_ttl_secs: 86_400,
            cors_allowed_origins: vec![],
            csrf_trusted_origins: vec![],
            node_heartbeat_interval_secs: 30,
            node_heartbeat_timeout_secs: 90,
            node_proxy_timeout_secs: 30,
            node_registration_token_ttl_secs: 3600,
            node_pending_credential_ttl_secs: 86_400,
            node_max_per_user: 10,
            node_max_ws_connections: 100,
            node_max_stream_duration_secs: 300,
            node_hmac_signing_enabled: true,
            zoho_lark_transfer_prerelease_drained: false,
            proxy_max_body_size: 100 * 1024 * 1024,
            llm_max_body_size: 10 * 1024 * 1024,
            proxy_stream_idle_timeout_secs: 60,
            ssh_max_sessions_per_user: 4,
            ssh_connect_timeout_secs: 10,
            ssh_max_tunnel_duration_secs: 3600,
            ws_passthrough_max_connections: 200,
            public_proxy_max_body_size:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_MAX_BODY_SIZE,
            public_proxy_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_RATE_LIMIT_PER_MINUTE,
            public_mcp_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_MCP_RATE_LIMIT_PER_MINUTE,
            channel_relay_callback_timeout_secs: 30,
            channel_poll_interval_secs: 30,
            channel_relay_max_bots_per_user: 5,
            channel_relay_message_ttl_days: 30,
            channel_media_max_bytes: 20 * 1024 * 1024,
            channel_relay_edit_rate_limit_per_second: 10,
            channel_relay_edit_rate_limit_burst: 20,
            channel_relay_initiate_rate_limit_per_second: 1,
            channel_relay_initiate_rate_limit_burst: 5,
            channel_event_rate_limit_per_second: 100,
            channel_event_rate_limit_burst: 200,
            channel_event_dedup_ttl_secs: 300,
            trigger_rate_limit_per_second: 10,
            trigger_rate_limit_burst: 20,
            trigger_payload_max_bytes: 256 * 1024,
            trigger_delivery_retention_hours: 72,
            oracle_task_retention_days: 30,
            cloud_response_cache_ttl_secs: 0,
            cloud_response_cache_max_entry_bytes: 1024 * 1024,
            cloud_response_cache_max_entries: 256,
            billing_enabled: false,
            sandbox_usage: Default::default(),
            billing_allocations_enabled: false,
            billing_stripe_purchases: None,
            billing_stripe_checkout_buyer_details: false,
            billing_country_tax: Default::default(),
            lago_api_url: None,
            lago_wallet_transfer_v1: false,
            lago_api_key: None,
            lago_plan_code: "starter".to_string(),
            lago_payment_provider_code: None,
            lago_webhook_secret: None,
            billing_fx_max_age_days: 90,
            billing_sg_gst_tax_codes: vec!["sg_gst_9".into()],
            billing_sg_entity_codes: vec![],
            lago_file_origin_allowlist: vec![],
            billing_reconcile_interval_secs: 300,
            billing_rate_cache_ttl_secs: 900,
            billing_reservation_abandon_secs: 600,
            billing_default_overdraft_cap_credits: 0,
            billing_fail_closed: false,
            billing_resale_enabled: false,
            email_auth_enabled: false,
            auto_verify_email: false,
        }
    }

    #[test]
    fn build_github_url() {
        let config = make_test_config(Some("gh_id"), Some("gh_secret"), None, None);
        let url =
            build_authorization_url(SocialProvider::GitHub, "test_state", None, &config, None)
                .unwrap();
        assert!(url.starts_with("https://github.com/login/oauth/authorize"));
        assert!(url.contains("client_id=gh_id"));
        assert!(url.contains("state=test_state"));
        assert!(url.contains("scope=user:email"));
        assert!(url.contains("callback"));
    }

    #[test]
    fn build_google_url() {
        let config = make_test_config(None, None, Some("goog_id"), Some("goog_secret"));
        let url =
            build_authorization_url(SocialProvider::Google, "test_state", None, &config, None)
                .unwrap();
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth"));
        assert!(url.contains("client_id=goog_id"));
        assert!(url.contains("state=test_state"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("callback"));
    }

    #[test]
    fn build_url_errors_when_not_configured() {
        let config = make_test_config(None, None, None, None);
        let result = build_authorization_url(SocialProvider::GitHub, "state", None, &config, None);
        assert!(result.is_err());
        let result = build_authorization_url(SocialProvider::Google, "state", None, &config, None);
        assert!(result.is_err());
    }

    #[test]
    fn build_url_errors_when_secret_missing() {
        // Has client_id but not secret
        let config = make_test_config(Some("gh_id"), None, None, None);
        let result = build_authorization_url(SocialProvider::GitHub, "state", None, &config, None);
        assert!(result.is_err());
    }

    #[test]
    fn build_apple_url_requires_nonce() {
        let mut config = make_test_config(None, None, None, None);
        config.apple_client_id = Some("com.example.nyxid".to_string());
        config.apple_team_id = Some("TEAM123".to_string());
        config.apple_key_id = Some("KEY123".to_string());
        config.apple_private_key_path = Some("keys/apple.p8".to_string());

        let err = build_authorization_url(SocialProvider::Apple, "state", None, &config, None)
            .expect_err("apple url should require nonce");
        assert!(matches!(err, AppError::SocialAuthFailed(_)));
    }

    #[test]
    fn domain_alias_social_callback_base_is_shared_by_authorization_and_exchange() {
        let mut config = crate::test_utils::test_app_config();
        config.base_url = "https://new.example".into();
        config.github_client_id = Some(uuid::Uuid::new_v4().to_string());
        config.github_client_secret = Some(uuid::Uuid::new_v4().to_string());
        for enabled in [false, true] {
            config.domain_aliases.base_urls = if enabled {
                vec!["https://old.example".into()]
            } else {
                vec![]
            };
            let expected = if enabled {
                "https://old.example"
            } else {
                "https://new.example"
            };
            assert_eq!(
                configured_callback_base(&config, Some("https://old.example")),
                expected
            );
            let nonce = uuid::Uuid::new_v4().to_string();
            let url = build_authorization_url(
                SocialProvider::GitHub,
                &nonce,
                None,
                &config,
                Some("https://old.example"),
            )
            .unwrap();
            let url = url::Url::parse(&url).unwrap();
            assert_eq!(
                url.query_pairs()
                    .find(|(k, _)| k == "redirect_uri")
                    .unwrap()
                    .1,
                format!("{expected}/api/v1/auth/social/github/callback")
            );
        }
        assert_eq!(
            configured_callback_base(&config, Some("https://evil.example")),
            config.base_url
        );
    }

    #[test]
    fn build_apple_url_includes_form_post_and_nonce() {
        let mut config = make_test_config(None, None, None, None);
        config.apple_client_id = Some("com.example.nyxid".to_string());
        config.apple_team_id = Some("TEAM123".to_string());
        config.apple_key_id = Some("KEY123".to_string());
        config.apple_private_key_path = Some("keys/apple.p8".to_string());

        let url = build_authorization_url(
            SocialProvider::Apple,
            "test_state",
            Some("test_nonce"),
            &config,
            None,
        )
        .unwrap();
        assert!(url.starts_with("https://appleid.apple.com/auth/authorize"));
        assert!(url.contains("response_mode=form_post"));
        assert!(url.contains("nonce=test_nonce"));
        assert!(url.contains("state=test_state"));
        assert!(url.contains("scope=name%20email"));
    }

    // -- resolve_social_login tests ----------------------------------------

    fn make_test_user(
        email: &str,
        social_provider: Option<&str>,
        social_provider_id: Option<&str>,
    ) -> User {
        let now = Utc::now();
        User {
            execution_permission_enrollment: None,
            id: Uuid::new_v4().to_string(),
            email: email.to_string(),
            password_hash: Some("hashed".to_string()),
            display_name: None,
            slug: None,
            avatar_url: None,
            email_verified: true,
            email_verification_token: None,
            email_verification_expires_at: None,
            password_reset_token: None,
            password_reset_expires_at: None,
            is_active: true,
            is_admin: false,
            is_operator: false,
            role_ids: vec![],
            group_ids: vec![],
            invite_code_id: None,
            mfa_enabled: false,
            social_provider: social_provider.map(String::from),
            social_provider_id: social_provider_id.map(String::from),
            user_type: crate::models::user::UserType::Person,
            primary_org_id: None,
            created_at: now,
            updated_at: now,
            last_login_at: None,
            profile_config: Default::default(),
        }
    }

    fn github_profile() -> SocialProfile {
        SocialProfile {
            provider: SocialProvider::GitHub,
            provider_id: "gh_12345".to_string(),
            email: "user@example.com".to_string(),
            display_name: Some("Test User".to_string()),
            avatar_url: Some("https://avatars.example.com/u/1".to_string()),
        }
    }

    #[tokio::test]
    async fn social_relogin_keeps_name_saved_in_profile() {
        use crate::handlers::users::{UpdateProfileRequest, update_me};
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user};
        use axum::{Json, extract::State};

        let db = connect_test_database("social_profile_name").await.unwrap();
        let state = test_app_state(db.clone());
        for provider in [
            SocialProvider::GitHub,
            SocialProvider::Google,
            SocialProvider::Apple,
        ] {
            let mut profile = SocialProfile {
                provider,
                email: format!("{}@example.test", provider.as_str()),
                ..github_profile()
            };
            let signup = find_or_create_user(&db, &profile, true).await.unwrap();
            assert!(signup.was_newly_created);
            let id = &signup.user.id;
            let saved = update_me(
                State(state.clone()),
                test_auth_user(id),
                Json(UpdateProfileRequest {
                    display_name: Some("小明".into()),
                    avatar_url: None,
                }),
            )
            .await
            .unwrap();
            assert_eq!(saved.display_name.as_deref(), Some("小明"));
            profile.avatar_url = Some("https://example.test/new-avatar".into());
            let login = find_or_create_user(&db, &profile, false).await.unwrap();
            assert_eq!(&login.user.id, id);
            let stored = db
                .collection::<User>(USERS)
                .find_one(doc! {"_id": id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.display_name.as_deref(), Some("小明"), "{provider:?}");
            assert_eq!(stored.avatar_url, profile.avatar_url);
        }
    }

    #[test]
    fn resolve_returning_social_user() {
        let user = make_test_user("user@example.com", Some("github"), Some("gh_12345"));
        let profile = github_profile();

        let result = resolve_social_login(Some(user.clone()), None, &profile).unwrap();
        match result {
            SocialLoginOutcome::UpdateReturning { user: u, update } => {
                assert_eq!(u.id, user.id);
                assert!(update.contains_key("last_login_at"));
                assert!(update.contains_key("display_name"));
                // Should NOT set social_provider (already matches)
                assert!(!update.contains_key("social_provider"));
            }
            other => panic!("expected UpdateReturning, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stale_social_login_respects_confirmation_of_the_prefilled_name() {
        use crate::handlers::users::{UpdateProfileRequest, update_me};
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user};
        use axum::{Json, extract::State};

        let db = connect_test_database("confirm_social_name").await.unwrap();
        let users = db.collection::<User>(USERS);
        let state = test_app_state(db.clone());
        let mut profile = github_profile();
        let signup = find_or_create_user(&db, &profile, true).await.unwrap().user;
        let confirmed = profile.display_name.replace("$Renamed".into());
        profile.avatar_url = Some("https://example.test/later".into());
        let SocialLoginOutcome::UpdateReturning { user, update } =
            resolve_social_login(Some(signup), None, &profile).unwrap()
        else {
            panic!("expected a returning user")
        };

        let saved = update_me(
            State(state),
            test_auth_user(&user.id),
            Json(UpdateProfileRequest {
                display_name: confirmed.clone(),
                avatar_url: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(saved.display_name, confirmed);
        let updated = update_social_profile(&users, &user, update).await.unwrap();
        assert_eq!(updated.display_name, confirmed);
        assert_eq!(updated.avatar_url, profile.avatar_url);
        assert_eq!(
            find_or_create_user(&db, &profile, false)
                .await
                .unwrap()
                .user
                .display_name,
            confirmed
        );
    }

    #[tokio::test]
    async fn social_name_refresh_respects_admin_edits_and_clears() {
        use crate::services::admin_user_service::update_user;
        let db = crate::test_utils::connect_test_database("admin_social_name")
            .await
            .unwrap();
        let mut profile = github_profile();
        let user = find_or_create_user(&db, &profile, true).await.unwrap().user;
        profile.display_name = Some("$Renamed".into());
        let refreshed = find_or_create_user(&db, &profile, false)
            .await
            .unwrap()
            .user;
        assert_eq!(refreshed.display_name, profile.display_name);
        update_user(&db, &user.id, Some("$Renamed"), None, None)
            .await
            .unwrap();
        profile.display_name = Some("Later".into());
        let confirmed = find_or_create_user(&db, &profile, false)
            .await
            .unwrap()
            .user;
        assert_eq!(confirmed.display_name.as_deref(), Some("$Renamed"));
        update_user(&db, &user.id, Some("  "), None, None)
            .await
            .unwrap();
        let refilled = find_or_create_user(&db, &profile, false)
            .await
            .unwrap()
            .user;
        assert_eq!(refilled.display_name, profile.display_name);
    }

    #[test]
    fn resolve_returning_social_user_deactivated() {
        let mut user = make_test_user("user@example.com", Some("github"), Some("gh_12345"));
        user.is_active = false;
        let profile = github_profile();

        let err = resolve_social_login(Some(user), None, &profile).unwrap_err();
        assert!(matches!(err, AppError::SocialAuthDeactivated));
    }

    #[test]
    fn resolve_link_to_email_password_user() {
        // User registered with email/password, no social provider linked.
        let user = make_test_user("user@example.com", None, None);
        let profile = github_profile();

        let result = resolve_social_login(None, Some(user.clone()), &profile).unwrap();
        match result {
            SocialLoginOutcome::LinkToExisting { user: u, update } => {
                assert_eq!(u.id, user.id);
                assert_eq!(update.get_str("social_provider").unwrap(), "github");
                assert_eq!(update.get_str("social_provider_id").unwrap(), "gh_12345");
            }
            other => panic!("expected LinkToExisting, got {other:?}"),
        }
    }

    #[test]
    fn resolve_relink_different_provider() {
        // User previously linked with Google; now logging in via GitHub.
        // This is the fix for issue #89: re-linking must succeed, not
        // return SocialAuthConflict.
        let user = make_test_user("user@example.com", Some("google"), Some("goog_999"));
        let profile = github_profile();

        let result = resolve_social_login(None, Some(user.clone()), &profile).unwrap();
        match result {
            SocialLoginOutcome::LinkToExisting { user: u, update } => {
                assert_eq!(u.id, user.id);
                assert_eq!(update.get_str("social_provider").unwrap(), "github");
                assert_eq!(update.get_str("social_provider_id").unwrap(), "gh_12345");
            }
            other => panic!("expected LinkToExisting, got {other:?}"),
        }
    }

    #[test]
    fn resolve_link_sets_email_verified_when_unverified() {
        let mut user = make_test_user("user@example.com", None, None);
        user.email_verified = false;
        let profile = github_profile();

        let result = resolve_social_login(None, Some(user), &profile).unwrap();
        match result {
            SocialLoginOutcome::LinkToExisting { update, .. } => {
                assert!(update.get_bool("email_verified").unwrap());
            }
            other => panic!("expected LinkToExisting, got {other:?}"),
        }
    }

    #[test]
    fn resolve_link_skips_email_verified_when_already_verified() {
        let user = make_test_user("user@example.com", None, None);
        assert!(user.email_verified); // precondition
        let profile = github_profile();

        let result = resolve_social_login(None, Some(user), &profile).unwrap();
        match result {
            SocialLoginOutcome::LinkToExisting { update, .. } => {
                assert!(!update.contains_key("email_verified"));
            }
            other => panic!("expected LinkToExisting, got {other:?}"),
        }
    }

    #[test]
    fn resolve_link_deactivated_email_user() {
        let mut user = make_test_user("user@example.com", None, None);
        user.is_active = false;
        let profile = github_profile();

        let err = resolve_social_login(None, Some(user), &profile).unwrap_err();
        assert!(matches!(err, AppError::SocialAuthDeactivated));
    }

    #[test]
    fn resolve_creates_new_user_when_no_match() {
        let profile = github_profile();

        let result = resolve_social_login(None, None, &profile).unwrap();
        match result {
            SocialLoginOutcome::CreateNew(user) => {
                assert_eq!(user.email, "user@example.com");
                assert_eq!(user.social_provider.as_deref(), Some("github"));
                assert_eq!(user.social_provider_id.as_deref(), Some("gh_12345"));
                assert!(user.email_verified);
                assert!(user.is_active);
                assert!(user.password_hash.is_none());
            }
            other => panic!("expected CreateNew, got {other:?}"),
        }
    }

    #[test]
    fn resolve_link_sets_display_name_when_missing() {
        let user = make_test_user("user@example.com", None, None);
        assert!(user.display_name.is_none()); // precondition
        let profile = github_profile();

        let result = resolve_social_login(None, Some(user), &profile).unwrap();
        match result {
            SocialLoginOutcome::LinkToExisting { update, .. } => {
                assert_eq!(update.get_str("display_name").unwrap(), "Test User");
            }
            other => panic!("expected LinkToExisting, got {other:?}"),
        }
    }

    #[test]
    fn resolve_link_preserves_existing_display_name() {
        let mut user = make_test_user("user@example.com", None, None);
        user.display_name = Some("Existing Name".to_string());
        let profile = github_profile();

        let result = resolve_social_login(None, Some(user), &profile).unwrap();
        match result {
            SocialLoginOutcome::LinkToExisting { update, .. } => {
                assert!(!update.contains_key("display_name"));
            }
            other => panic!("expected LinkToExisting, got {other:?}"),
        }
    }

    #[test]
    fn legacy_and_older_profile_edits_keep_their_display_names() {
        let mut profile = github_profile();
        let mut user = make_test_user(&profile.email, Some("github"), Some(&profile.provider_id));
        user.display_name = Some("Local name".into());
        for last_default in [None, Some("Earlier provider name".to_owned())] {
            user.profile_config.provider_display_name = last_default;
            for provider_name in [Some("Changed provider name"), Some("Local name"), None] {
                profile.display_name = provider_name.map(String::from);
                let SocialLoginOutcome::UpdateReturning { update, .. } =
                    resolve_social_login(Some(user.clone()), None, &profile).unwrap()
                else {
                    panic!("expected a returning user")
                };
                assert!(!update.contains_key("display_name"));
                assert!(!update.contains_key(PROVIDER_DISPLAY_NAME));
            }
        }
    }

    #[test]
    fn resolve_link_preserves_existing_avatar() {
        let mut user = make_test_user("user@example.com", None, None);
        user.avatar_url = Some("https://old-avatar.example.com".to_string());
        let profile = github_profile();

        let result = resolve_social_login(None, Some(user), &profile).unwrap();
        match result {
            SocialLoginOutcome::LinkToExisting { update, .. } => {
                // Should NOT overwrite existing avatar
                assert!(!update.contains_key("avatar_url"));
            }
            other => panic!("expected LinkToExisting, got {other:?}"),
        }
    }

    #[test]
    fn resolve_link_sets_avatar_when_missing() {
        let user = make_test_user("user@example.com", None, None);
        assert!(user.avatar_url.is_none()); // precondition
        let profile = github_profile();

        let result = resolve_social_login(None, Some(user), &profile).unwrap();
        match result {
            SocialLoginOutcome::LinkToExisting { update, .. } => {
                assert!(update.contains_key("avatar_url"));
            }
            other => panic!("expected LinkToExisting, got {other:?}"),
        }
    }
}
