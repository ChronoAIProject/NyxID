use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::bson_datetime;

pub const COLLECTION_NAME: &str = "users";
pub const PROVIDER_DISPLAY_NAME: &str = "profile_config.provider_display_name";

/// Distinguishes a real person account from an organization account.
///
/// Org accounts are users with `user_type = Org`. They cannot log in directly
/// (password / social / refresh paths reject them) and exist purely as the
/// owner record for shared resources (UserService, UserApiKey, ApiKey, etc.).
/// Membership in an org is tracked via the `org_memberships` collection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UserType {
    #[default]
    Person,
    Org,
}

impl UserType {
    pub fn is_org(&self) -> bool {
        matches!(self, Self::Org)
    }

    pub fn is_person(&self) -> bool {
        matches!(self, Self::Person)
    }
}

/// Platform-level role derived from RBAC platform role membership. The
/// platform has three tiers, ordered low-to-high:
///
/// - `User` — regular user, no admin access
/// - `Operator` — read-only access to admin GET endpoints (no writes).
///   Intended for strategy / share-ops accounts that need cross-org
///   platform data without write privileges.
/// - `Admin` — full read + write access to all `/admin/*` endpoints
///
/// `Admin` always implies `Operator`-level read access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformRole {
    User,
    Operator,
    Admin,
}

impl PlatformRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Operator => "operator",
            Self::Admin => "admin",
        }
    }

    pub fn has_admin_read(&self) -> bool {
        matches!(self, Self::Admin | Self::Operator)
    }

    pub fn is_admin(&self) -> bool {
        matches!(self, Self::Admin)
    }

    pub fn legacy_flags(&self) -> (bool, bool) {
        match self {
            Self::Admin => (true, false),
            Self::Operator => (false, true),
            Self::User => (false, false),
        }
    }
}

/// User-scoped configuration and preferences. Embedded sub-document on
/// `User`; extend by adding new preference groups as fields here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserProfileConfig {
    /// Last name supplied by social login. Only that exact default may be refreshed.
    /// A local name save clears this field, including when confirming the same text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_display_name: Option<String>,
    #[serde(default)]
    pub security: SecurityPreferences,
    #[serde(default)]
    pub analytics: AnalyticsConsent,
    /// Specific opt-in for account-linked web page history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_pageviews: Option<WebPageviewConsent>,
    #[serde(default)]
    pub onboarding: OnboardingState,
    #[serde(default)]
    pub release_integrity: ReleaseIntegrityProfileConfig,
    #[serde(default)]
    pub services_view: Option<ServiceViewPreferences>,
    #[serde(default)]
    pub service_views: Option<ServiceViewsPreferences>,
    /// The Duo's quick-access rail; absent means the default list
    /// (`QUICK_ACCESS_DEFAULT`), so people who never customise keep it.
    #[serde(default)]
    pub quick_access: Option<QuickAccessPreferences>,
}

/// Explicit account policy for human-approved QR/manual-code sign-ins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityPreferences {
    #[serde(default = "default_skip_approved_sign_in_mfa")]
    pub skip_mfa_for_approved_sign_ins: bool,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default, with = "bson_datetime::optional")]
    pub changed_at: Option<DateTime<Utc>>,
}

fn default_skip_approved_sign_in_mfa() -> bool {
    true
}

impl Default for SecurityPreferences {
    fn default() -> Self {
        Self {
            skip_mfa_for_approved_sign_ins: true,
            revision: None,
            changed_at: None,
        }
    }
}

/// Optional product analytics permission. Absence is always denial. Device
/// choices and DNT may narrow this account permission but never enable it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalyticsConsent {
    /// Whether the account has completed the one-time analytics prompt.
    ///
    /// This is separate from `enabled`: a declined account has still answered
    /// the prompt and should not be shown the same prompt again on this
    /// account. Legacy rows are treated as answered when they contain any of
    /// the older consent markers.
    #[serde(default)]
    pub prompt_seen: bool,
    /// Policy recorded by the latest explicit choice; unknown for older rows.
    #[serde(default)]
    pub policy_version: Option<String>,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, with = "bson_datetime::optional")]
    pub changed_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebPageviewConsent {
    pub enabled: bool,
    pub revision: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub changed_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServiceViewSource {
    All,
    Personal,
    Org,
    Platform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServiceViewState {
    All,
    Enabled,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServiceViewType {
    All,
    Http,
    Ssh,
}

pub fn deserialize_service_view_ids<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Selection {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<Selection>::deserialize(deserializer)? {
        Some(Selection::One(id)) => vec![id],
        Some(Selection::Many(ids)) => ids,
        None => Vec::new(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceViewPreferences {
    #[serde(
        default,
        alias = "organization_id",
        deserialize_with = "crate::models::user::deserialize_service_view_ids"
    )]
    pub organization_ids: Vec<String>,
    #[serde(
        default,
        alias = "service_group_id",
        deserialize_with = "crate::models::user::deserialize_service_view_ids"
    )]
    pub service_group_ids: Vec<String>,
    pub search: String,
    pub source: ServiceViewSource,
    pub state: ServiceViewState,
    pub service_type: ServiceViewType,
    pub show_auto_connected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedServiceView {
    pub id: String,
    pub name: String,
    pub filters: ServiceViewPreferences,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceViewsPreferences {
    pub views: Vec<SavedServiceView>,
    pub default_id: Option<String>,
}

/// A fixed destination the mobile side menu offers, pinnable to the Duo's
/// quick-access rail. The list is closed: requests naming anything else are
/// rejected. Stored entries this binary does not know (written by a newer
/// one) are skipped on read rather than failing the whole user document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickAccessDestination {
    NewChat,
    Notifications,
    ScanQr,
    TerminalLoginCode,
    RecentChats,
    Automations,
    Machines,
    Plugins,
    Activity,
    CreateAgent,
    Settings,
    Agents,
    Crews,
}

impl QuickAccessDestination {
    pub const ALL: [Self; 13] = [
        Self::NewChat,
        Self::Notifications,
        Self::ScanQr,
        Self::TerminalLoginCode,
        Self::RecentChats,
        Self::Automations,
        Self::Machines,
        Self::Plugins,
        Self::Activity,
        Self::CreateAgent,
        Self::Settings,
        Self::Agents,
        Self::Crews,
    ];

    /// The wire name (the serde name).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NewChat => "new_chat",
            Self::Notifications => "notifications",
            Self::ScanQr => "scan_qr",
            Self::TerminalLoginCode => "terminal_login_code",
            Self::RecentChats => "recent_chats",
            Self::Automations => "automations",
            Self::Machines => "machines",
            Self::Plugins => "plugins",
            Self::Activity => "activity",
            Self::CreateAgent => "create_agent",
            Self::Settings => "settings",
            Self::Agents => "agents",
            Self::Crews => "crews",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|item| item.as_str() == value)
    }
}

/// What everyone sees until they customise (and after a reset): New chat,
/// Notifications, Scan QR, Recent chats, Settings.
pub const QUICK_ACCESS_DEFAULT: [QuickAccessDestination; 5] = [
    QuickAccessDestination::NewChat,
    QuickAccessDestination::Notifications,
    QuickAccessDestination::ScanQr,
    QuickAccessDestination::RecentChats,
    QuickAccessDestination::Settings,
];

/// At most this many entries in the rail.
pub const QUICK_ACCESS_MAX_ITEMS: usize = 12;

/// One quick-access entry: a fixed destination, or a pinned agent or crew
/// (its UUID; a deleted or inaccessible one is skipped by the client).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuickAccessItem {
    Destination { id: QuickAccessDestination },
    Agent { id: String },
    Crew { id: String },
}

/// The person's ordered quick-access list (synced to the account).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickAccessPreferences {
    #[serde(default, deserialize_with = "deserialize_quick_access_items")]
    pub items: Vec<QuickAccessItem>,
}

/// Skip stored entries this binary cannot read (a newer kind or destination)
/// instead of failing the whole user document.
fn deserialize_quick_access_items<'de, D>(deserializer: D) -> Result<Vec<QuickAccessItem>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Known(QuickAccessItem),
        Unknown(serde::de::IgnoredAny),
    }
    Ok(Option::<Vec<Stored>>::deserialize(deserializer)?
        .unwrap_or_default()
        .into_iter()
        .filter_map(|stored| match stored {
            Stored::Known(item) => Some(item),
            Stored::Unknown(_) => None,
        })
        .collect())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseIntegrityProfileConfig {
    #[serde(default)]
    pub remote_credential_integrity_verification_opt_out: bool,
}

/// Tracks which first-run onboarding flows the user has completed (or
/// skipped). Timestamps rather than bools record *when*; `None` is the
/// signal the post-login wizard redirect keys off.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingState {
    /// Set when the user finishes or skips the AI-services wizard.
    /// `None` => wizard not yet seen => eligible for the redirect.
    #[serde(default, with = "bson_datetime::optional")]
    pub ai_services_completed_at: Option<DateTime<Utc>>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    /// Server-only personal/org rollout hint. Never consent; global candidacy is a process snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_permission_enrollment: Option<u32>,
    #[serde(rename = "_id")]
    pub id: String,
    pub email: String,
    pub password_hash: Option<String>,
    pub display_name: Option<String>,
    /// Stable user-facing org slug. Populated only for `user_type = Org`;
    /// person users and legacy rows deserialize as `None`.
    #[serde(default)]
    pub slug: Option<String>,
    pub avatar_url: Option<String>,
    pub email_verified: bool,
    pub email_verification_token: Option<String>,
    #[serde(default, with = "bson_datetime::optional")]
    pub email_verification_expires_at: Option<DateTime<Utc>>,
    pub password_reset_token: Option<String>,
    #[serde(default, with = "bson_datetime::optional")]
    pub password_reset_expires_at: Option<DateTime<Utc>>,
    pub is_active: bool,
    /// Legacy mirror of platform admin RBAC membership. Kept for storage and
    /// response compatibility during the migration window; RBAC role_ids are
    /// authoritative for access checks.
    pub is_admin: bool,
    /// Legacy mirror of platform operator RBAC membership. Defaults to false;
    /// legacy rows without this field deserialize as false.
    #[serde(default)]
    pub is_operator: bool,
    #[serde(default)]
    pub role_ids: Vec<String>,
    #[serde(default)]
    pub group_ids: Vec<String>,
    #[serde(default)]
    pub invite_code_id: Option<String>,
    pub mfa_enabled: bool,
    #[serde(default)]
    pub social_provider: Option<String>,
    #[serde(default)]
    pub social_provider_id: Option<String>,
    /// Account type: `Person` (default) or `Org`. Existing rows without this
    /// field deserialize as `Person` via serde default.
    #[serde(default)]
    pub user_type: UserType,
    /// Optional preferred org for proxy credential resolution tiebreaking.
    /// When a user belongs to multiple orgs that share a service, this
    /// org's credentials win. Falls back to earliest membership when unset.
    #[serde(default)]
    pub primary_org_id: Option<String>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
    #[serde(default, with = "bson_datetime::optional")]
    pub last_login_at: Option<DateTime<Utc>>,
    /// User-scoped config / preferences (onboarding state, etc.). Legacy
    /// rows without this field deserialize as `UserProfileConfig::default()`.
    #[serde(default)]
    pub profile_config: UserProfileConfig,
}

impl std::fmt::Debug for User {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("User").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_name() {
        assert_eq!(COLLECTION_NAME, "users");
    }

    fn make_user() -> User {
        User {
            execution_permission_enrollment: None,
            id: "550e8400-e29b-41d4-a716-446655440000".to_string(),
            email: "test@example.com".to_string(),
            password_hash: Some("$argon2id$hash".to_string()),
            display_name: Some("Test User".to_string()),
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
            social_provider: None,
            social_provider_id: None,
            user_type: UserType::Person,
            primary_org_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            last_login_at: None,
            profile_config: UserProfileConfig::default(),
        }
    }

    #[test]
    fn bson_roundtrip() {
        let user = make_user();
        let doc = bson::to_document(&user).expect("serialize user to bson");
        // _id field should be present (serde rename)
        assert!(doc.get_str("_id").is_ok());
        assert!(doc.get("id").is_none(), "raw 'id' should not exist in bson");
        let restored: User = bson::from_document(doc).expect("deserialize user from bson");
        assert_eq!(user.id, restored.id);
        assert_eq!(user.email, restored.email);
        assert_eq!(user.is_active, restored.is_active);
    }

    #[test]
    fn bson_roundtrip_with_optional_datetimes() {
        let mut user = make_user();
        user.password_reset_expires_at = Some(Utc::now());
        user.last_login_at = Some(Utc::now());
        let doc = bson::to_document(&user).expect("serialize");
        let restored: User = bson::from_document(doc).expect("deserialize");
        assert!(restored.password_reset_expires_at.is_some());
        assert!(restored.last_login_at.is_some());
    }

    #[test]
    fn bson_all_fields_serialized() {
        let user = make_user();
        let doc = bson::to_document(&user).expect("serialize");
        // Ensure critical fields are present in the document (not skipped)
        let keys: Vec<&str> = doc.keys().map(|k| k.as_str()).collect();
        assert!(keys.contains(&"_id"));
        assert!(keys.contains(&"email"));
        assert!(keys.contains(&"slug"));
        assert!(keys.contains(&"is_active"));
        assert!(keys.contains(&"is_admin"));
        assert!(keys.contains(&"mfa_enabled"));
        assert!(keys.contains(&"user_type"));
        assert!(keys.contains(&"created_at"));
        assert!(keys.contains(&"updated_at"));
        assert!(keys.contains(&"profile_config"));
    }

    #[test]
    fn user_type_default_is_person() {
        let ut = UserType::default();
        assert!(ut.is_person());
        assert!(!ut.is_org());
    }

    #[test]
    fn user_type_serializes_snake_case() {
        let person = bson::to_bson(&UserType::Person).expect("ser person");
        let org = bson::to_bson(&UserType::Org).expect("ser org");
        assert_eq!(person.as_str().unwrap(), "person");
        assert_eq!(org.as_str().unwrap(), "org");
    }

    #[test]
    fn org_user_roundtrip() {
        let mut org = make_user();
        org.user_type = UserType::Org;
        org.password_hash = None;
        org.display_name = Some("Chrono AI".to_string());
        org.slug = Some("chrono-ai".to_string());
        let doc = bson::to_document(&org).expect("serialize org");
        let restored: User = bson::from_document(doc).expect("deserialize org");
        assert!(restored.user_type.is_org());
        assert_eq!(restored.password_hash, None);
        assert_eq!(restored.slug.as_deref(), Some("chrono-ai"));
    }

    #[test]
    fn legacy_user_without_user_type_deserializes_as_person() {
        // Simulate a row written before the user_type field existed.
        let mut doc = bson::to_document(&make_user()).expect("serialize");
        doc.remove("user_type");
        doc.remove("primary_org_id");
        doc.remove("slug");
        let restored: User = bson::from_document(doc).expect("deserialize legacy");
        assert!(restored.user_type.is_person());
        assert_eq!(restored.primary_org_id, None);
        assert_eq!(restored.slug, None);
        assert!(
            !restored
                .profile_config
                .release_integrity
                .remote_credential_integrity_verification_opt_out
        );
    }

    #[test]
    fn legacy_user_without_is_operator_deserializes_as_false() {
        // Simulate a row written before the is_operator field existed.
        let mut doc = bson::to_document(&make_user()).expect("serialize");
        doc.remove("is_operator");
        let restored: User = bson::from_document(doc).expect("deserialize legacy");
        assert!(!restored.is_operator);
    }

    #[test]
    fn release_integrity_profile_defaults_to_no_opt_out() {
        let mut doc = bson::to_document(&make_user()).expect("serialize");
        doc.remove("profile_config");
        let restored: User = bson::from_document(doc).expect("deserialize missing profile");
        assert!(
            !restored
                .profile_config
                .release_integrity
                .remote_credential_integrity_verification_opt_out
        );

        let mut doc = bson::to_document(&make_user()).expect("serialize");
        doc.insert("profile_config", bson::doc! { "onboarding": {} });
        let restored: User = bson::from_document(doc).expect("deserialize missing release group");
        assert!(
            !restored
                .profile_config
                .release_integrity
                .remote_credential_integrity_verification_opt_out
        );
    }

    #[test]
    fn release_integrity_profile_roundtrips_opt_out_flag() {
        let mut user = make_user();
        user.user_type = UserType::Org;
        user.profile_config
            .release_integrity
            .remote_credential_integrity_verification_opt_out = true;
        let doc = bson::to_document(&user).expect("serialize");
        let restored: User = bson::from_document(doc).expect("deserialize");
        assert!(
            restored
                .profile_config
                .release_integrity
                .remote_credential_integrity_verification_opt_out
        );
    }

    #[test]
    fn platform_role_serializes_snake_case() {
        assert_eq!(PlatformRole::User.as_str(), "user");
        assert_eq!(PlatformRole::Operator.as_str(), "operator");
        assert_eq!(PlatformRole::Admin.as_str(), "admin");
    }

    #[test]
    fn user_debug_excludes_hashes_and_reset_verification_tokens() {
        let secret = "distinctive-password-hash-reset-verification-5d19";
        let mut user = make_user();
        user.password_hash = Some(secret.into());
        user.password_reset_token = Some(secret.into());
        user.email_verification_token = Some(secret.into());
        assert!(!format!("{user:?}").contains(secret));
    }
}
