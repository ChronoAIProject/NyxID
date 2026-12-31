//! Curated, per-provider OAuth scope catalogs (NyxID#917 follow-up).
//!
//! The OAuth request path is generic — NyxID forwards whatever scopes the
//! caller asks for and lets the upstream provider accept or reject them. But
//! a user can only type a scope they already know. This module bakes a
//! curated "menu" of each provider's notable scopes into the system so the
//! connect UIs (dashboard add-key dialog and CLI pair wizard) can render them
//! as selectable pills with human labels, alongside a free-form "add more"
//! field for anything not listed here.
//!
//! Design notes:
//! - **Static, not stored.** The catalog lives in code and is projected onto
//!   the catalog API (`GET /catalog/{slug}`) keyed by *provider* slug. This
//!   sidesteps the insert-only provider-seed migration problem and matches the
//!   "baked into the system" intent. Admin-editable-in-DB is a later layer.
//! - **Not authoritative or exhaustive.** Platforms add scopes faster than we
//!   reseed; the provider still arbitrates at consent time. The custom field
//!   is the escape hatch. Coverage is deep for major platforms, lighter for
//!   niche ones.
//! - **Defaults are separate.** A provider's `default_scopes` already ship via
//!   the catalog response; the UI unions them with this list and pre-selects
//!   the defaults. Entries here may overlap defaults — that's fine, the UI
//!   dedupes.
//! - `sensitive: true` flags write/admin/DM-grade scopes so the UI can mark
//!   them visually. It carries no server-side enforcement.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScopeCatalogEntry {
    /// The exact scope string sent to the provider (e.g. `media.write`).
    pub scope: String,
    /// Short human label for the pill (e.g. "Upload media").
    pub label: String,
    /// One-line explanation of what granting it allows.
    pub description: String,
    /// Write/admin/DM-grade scope — UI may emphasize it. No server effect.
    #[serde(default)]
    pub sensitive: bool,
    /// Required by this catalog service when starting or completing OAuth.
    #[serde(default)]
    pub required: bool,
}

/// How safely a granted scope can be *removed* from an existing connection.
/// Drives the Permissions panel: whether deselecting a granted scope is
/// offered, and whether NyxID can clean up the old grant at the provider or
/// the user must do it manually. (Adding scopes works on every provider, so
/// there's no "add" capability.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeRemoval {
    /// Re-authorizing with a narrower set yields a narrower token AND the
    /// provider exposes a token-revocation endpoint, so NyxID cancels the old
    /// grant automatically. Fully hands-off.
    Auto,
    /// Re-auth narrows the token NyxID holds, but there's no programmatic
    /// revoke — the prior grant lingers until the user removes it in the
    /// provider's own settings. UI allows removal with a "revoke at <provider>"
    /// note.
    Manual,
    /// NyxID does not support reliable grant removal through this re-auth flow
    /// (e.g. GitHub). A smaller explicit token scope does not revoke older app
    /// access; UI keeps known granted scopes locked until teardown is supported.
    Unsupported,
}

/// Per-provider scope-removal capability. `auto` = providers with a seeded
/// `revocation_url` and standard downscope-on-reauth; `manual` = downscope
/// works but no programmatic revoke; `unsupported` = add-only management
/// (GitHub) where re-auth alone does not reliably revoke old app access. Unknown/uncurated providers default to
/// `manual` (allow removal, advise verifying at the provider) — the long tail
/// still needs per-provider verification before promising `auto`.
pub fn removal_capability(slug: &str) -> ScopeRemoval {
    match slug {
        "twitter" | "google" | "google-cloud" | "discord" | "slack" | "tiktok" | "twitch"
        | "reddit" => ScopeRemoval::Auto,
        "facebook" | "spotify" | "linkedin" | "microsoft" | "lark" | "feishu" => {
            ScopeRemoval::Manual
        }
        "github" => ScopeRemoval::Unsupported,
        _ => ScopeRemoval::Manual,
    }
}

/// Scopes a request may carry when it rides NyxID's shared platform OAuth
/// app (docs/ONE_CLICK_OAUTH_CONNECTORS_SPEC.md, D5/B4).
///
/// This is a **positive allowlist**, enforced default-deny: a scope reaches
/// the shared app only if it appears here. Anything absent — an admin scope,
/// or a scope GitHub/Google introduces after this list was written — fails
/// closed and routes the user to their own OAuth app (BYO), where they
/// consent on their own client and the blast radius is their own account.
/// `None` = no platform app curated for this provider, so platform-flow
/// enforcement does not apply.
///
/// This is defense-in-depth + a branding guardrail (the shared app's consent
/// screen shows "NyxID" to every user), NOT a hard capability boundary: once
/// connected, an agent with a NyxID key wields the token's full authority
/// through the proxy. Per-operation scoping and short-lived tokens (GitHub
/// App) are the real boundaries — tracked as follow-ups.
///
/// Deliberately NOT derived from the display-oriented `sensitive` flags below:
/// Google's verification classification is a separate, manually maintained
/// decision. Operators must configure and verify the managed Google app for
/// the Drive, Calendar, and Gmail read/send scopes before offering it in production.
pub fn platform_scope_allowlist(slug: &str) -> Option<&'static [&'static str]> {
    match slug {
        "posthog" | "posthog-eu" => Some(POSTHOG_DEFAULT_SCOPES),
        "ifttt-mcp" => Some(&["mcp"]),
        "xero" => Some(&[
            "offline_access",
            "accounting.invoices.read",
            "accounting.banktransactions.read",
            "accounting.reports.aged.read",
            "accounting.reports.banksummary.read",
        ]),
        "railway" => Some(&[
            "openid",
            "email",
            "profile",
            "offline_access",
            "project:viewer",
            "project:member",
            "workspace:viewer",
            "workspace:member",
        ]),
        "google" => Some(super::google_workspace::MANAGED_SCOPES),
        // Curated-broad: common recoverable read + authoring capabilities are
        // one-click. Excluded (-> BYO): `write:org` (alters org membership /
        // teams) and `delete_repo` (irreversible). Admin/hook/key/codespace/
        // security scopes are absent here and thus default-denied even if a
        // user free-form-types them. `public_repo` is included as the strictly
        // narrower subset of the already-allowed `repo`.
        "github" => Some(&[
            "read:user",
            "user:email",
            "read:org",
            "read:project",
            "project",
            "repo",
            "public_repo",
            "repo:status",
            "gist",
            "workflow",
            "notifications",
            "read:packages",
            "write:packages",
        ]),
        // Shared X app supports posting, DMs and common reads. Moderation,
        // social-graph mutations (follows/likes/lists/bookmarks), block/mute
        // scopes and Spaces access stay BYO to limit shared-app authority.
        // New upstream scopes are default-denied until explicitly reviewed.
        "twitter" => Some(&[
            "tweet.read",
            "tweet.write",
            "users.read",
            "offline.access",
            "media",
            "media.write",
            "dm.read",
            "dm.write",
            "like.read",
            "follows.read",
            "bookmark.read",
            "list.read",
        ]),
        // The shared LinkedIn app currently has OIDC and Share on LinkedIn.
        // Page, advertising, and hiring scopes require separate product access.
        "linkedin" => Some(&["openid", "profile", "email", "w_member_social"]),
        _ => None,
    }
}

// Keep the spelling used by existing permission fingerprints and the scope picker.
fn aliases(slug: &str) -> &'static [(&'static str, &'static str)] {
    match slug {
        "twitter" => &[("media", "media.write")],
        _ => &[],
    }
}

pub(crate) fn canonical_scope<'a>(slug: &str, scope: &'a str) -> &'a str {
    aliases(slug)
        .iter()
        .find_map(|&(alias, name)| (scope == alias).then_some(name))
        .unwrap_or(scope)
}

pub(crate) fn granted_scopes<'a>(slug: &str, raw: &'a str) -> std::collections::BTreeSet<&'a str> {
    raw.split(|c: char| c.is_whitespace() || (slug == "twitter" && c == ','))
        .filter(|scope| !scope.is_empty())
        .map(|scope| canonical_scope(slug, scope))
        .collect()
}

pub(crate) fn for_recorded_grants(slug: &str) -> Option<Vec<ScopeCatalogEntry>> {
    let mut catalog = for_provider(slug)?;
    for &(alias, name) in aliases(slug) {
        if let Some(entry) = catalog.iter().find(|entry| entry.scope == name) {
            catalog.push(ScopeCatalogEntry {
                scope: alias.into(),
                ..entry.clone()
            });
        }
    }
    Some(catalog)
}

/// Curated available-scope menu for a provider, keyed by its `ProviderConfig`
/// slug (e.g. `twitter`, `google`, `github`). Returns `None` for providers
/// with no curated catalog (api_key providers, `openai`-format device-code
/// providers that reject a `scope` param, and anything not yet curated) — the
/// UI then falls back to free-form entry only.
pub fn for_provider(slug: &str) -> Option<Vec<ScopeCatalogEntry>> {
    let entries: &[(&str, &str, &str, bool)] = match slug {
        "ifttt-mcp" => &[(
            "mcp",
            "IFTTT tools",
            "Discover and use IFTTT tools, including Applet creation and actions.",
            true,
        )],
        "posthog" | "posthog-eu" => POSTHOG,
        "twitter" => TWITTER,
        "google" => GOOGLE,
        "google-cloud" => GOOGLE_CLOUD,
        "cloudflare" => &[
            (
                "openid",
                "Account identity",
                "Identify the connected Cloudflare user. API permissions are configured on the OAuth client.",
                false,
            ),
            (
                "offline_access",
                "Keep connected",
                "Refresh Cloudflare access without repeating authorization.",
                false,
            ),
        ],
        "railway" => RAILWAY,
        "github" => GITHUB,
        "facebook" => FACEBOOK,
        "discord" => DISCORD,
        "spotify" => SPOTIFY,
        "linkedin" => LINKEDIN,
        "slack" => SLACK,
        "microsoft" => MICROSOFT,
        "tiktok" => TIKTOK,
        "twitch" => TWITCH,
        "reddit" => REDDIT,
        "lark" | "feishu" => LARK,
        _ => return None,
    };
    Some(
        entries
            .iter()
            .map(|(scope, label, description, sensitive)| ScopeCatalogEntry {
                scope: (*scope).to_string(),
                label: (*label).to_string(),
                description: (*description).to_string(),
                sensitive: *sensitive,
                required: slug == "ifttt-mcp" || (slug == "railway" && *scope == "openid"),
            })
            .collect(),
    )
}

// Tuple shape: (scope, label, description, sensitive)

const RAILWAY: &[(&str, &str, &str, bool)] = &[
    (
        "openid",
        "Account identity",
        "Required by Railway for every OAuth authorization.",
        false,
    ),
    (
        "email",
        "Email address",
        "Read your Railway account email address.",
        false,
    ),
    (
        "profile",
        "Profile",
        "Read your Railway name and picture.",
        false,
    ),
    (
        "offline_access",
        "Keep connected",
        "Receive rotating refresh tokens for continued access.",
        false,
    ),
    (
        "project:viewer",
        "Read selected projects",
        "View projects you choose during authorization.",
        false,
    ),
    (
        "project:member",
        "Manage selected projects",
        "Modify projects you choose, within your existing role.",
        true,
    ),
    (
        "workspace:viewer",
        "Read selected workspaces",
        "View workspaces you choose during authorization.",
        false,
    ),
    (
        "workspace:member",
        "Manage selected workspaces",
        "Modify selected workspace resources, within your existing role.",
        true,
    ),
    (
        "workspace:admin",
        "Administer selected workspaces",
        "Administer selected workspaces. Requires your own OAuth app.",
        true,
    ),
];

const TWITTER: &[(&str, &str, &str, bool)] = &[
    (
        "tweet.read",
        "Read posts",
        "Read posts and timelines.",
        false,
    ),
    (
        "tweet.write",
        "Write posts",
        "Create and delete posts on your behalf.",
        true,
    ),
    (
        "tweet.moderate.write",
        "Moderate replies",
        "Hide and unhide replies to your posts.",
        true,
    ),
    (
        "users.read",
        "Read profile",
        "Read profile info for you and other accounts.",
        false,
    ),
    (
        "follows.read",
        "Read follows",
        "See who you follow and who follows you.",
        false,
    ),
    (
        "follows.write",
        "Manage follows",
        "Follow and unfollow accounts on your behalf.",
        true,
    ),
    (
        "offline.access",
        "Stay connected",
        "Refresh access without re-authorizing (long-lived token).",
        false,
    ),
    ("like.read", "Read likes", "See posts you've liked.", false),
    (
        "like.write",
        "Manage likes",
        "Like and unlike posts on your behalf.",
        true,
    ),
    (
        "list.read",
        "Read lists",
        "Read your lists and their members.",
        false,
    ),
    (
        "list.write",
        "Manage lists",
        "Create and edit lists on your behalf.",
        true,
    ),
    (
        "bookmark.read",
        "Read bookmarks",
        "See your bookmarked posts.",
        false,
    ),
    (
        "bookmark.write",
        "Manage bookmarks",
        "Add and remove bookmarks on your behalf.",
        true,
    ),
    (
        "block.read",
        "Read blocks",
        "See accounts you've blocked.",
        false,
    ),
    (
        "block.write",
        "Manage blocks",
        "Block and unblock accounts on your behalf.",
        true,
    ),
    (
        "mute.read",
        "Read mutes",
        "See accounts you've muted.",
        false,
    ),
    (
        "mute.write",
        "Manage mutes",
        "Mute and unmute accounts on your behalf.",
        true,
    ),
    (
        "space.read",
        "Read Spaces",
        "Read details about Spaces.",
        false,
    ),
    ("dm.read", "Read DMs", "Read your direct messages.", true),
    (
        "dm.write",
        "Send DMs",
        "Send direct messages on your behalf.",
        true,
    ),
    (
        "media.write",
        "Upload media",
        "Upload images and video (required for POST /2/media/upload).",
        true,
    ),
];

// Google scopes are full URLs. Curated common set across identity + Workspace.
const GOOGLE: &[(&str, &str, &str, bool)] = &[
    (
        "openid",
        "Sign-in (OpenID)",
        "Authenticate your Google identity.",
        false,
    ),
    (
        "email",
        "Email address",
        "See your primary Google email address.",
        false,
    ),
    (
        "profile",
        "Basic profile",
        "See your name and profile picture.",
        false,
    ),
    (
        "https://www.googleapis.com/auth/drive.readonly",
        "Drive (read)",
        "Read files in your Google Drive.",
        false,
    ),
    (
        "https://www.googleapis.com/auth/drive.file",
        "Drive (app files)",
        "Manage only files this app creates in Drive.",
        false,
    ),
    (
        "https://www.googleapis.com/auth/drive",
        "Drive (full)",
        "Full read/write access to all Drive files.",
        true,
    ),
    (
        "https://www.googleapis.com/auth/spreadsheets.readonly",
        "Sheets (read)",
        "Read your Google Sheets.",
        false,
    ),
    (
        "https://www.googleapis.com/auth/spreadsheets",
        "Sheets (read/write)",
        "Read and edit your Google Sheets.",
        true,
    ),
    (
        "https://www.googleapis.com/auth/documents.readonly",
        "Docs (read)",
        "Read your Google Docs.",
        false,
    ),
    (
        "https://www.googleapis.com/auth/documents",
        "Docs (read/write)",
        "Read and edit your Google Docs.",
        true,
    ),
    (
        "https://www.googleapis.com/auth/gmail.readonly",
        "Gmail (read)",
        "Read your email messages and settings.",
        true,
    ),
    (
        "https://www.googleapis.com/auth/gmail.send",
        "Gmail (send)",
        "Send email on your behalf.",
        true,
    ),
    (
        "https://www.googleapis.com/auth/gmail.modify",
        "Gmail (modify)",
        "Read, compose, and modify email (no permanent delete).",
        true,
    ),
    (
        "https://www.googleapis.com/auth/calendar.readonly",
        "Calendar (read)",
        "Read your calendars and events.",
        false,
    ),
    (
        "https://www.googleapis.com/auth/calendar",
        "Calendar (read/write)",
        "Manage your calendars and events.",
        true,
    ),
];

const GOOGLE_CLOUD: &[(&str, &str, &str, bool)] = &[
    (
        "https://www.googleapis.com/auth/cloud-platform.read-only",
        "Cloud (read)",
        "Read-only access to Google Cloud resources.",
        false,
    ),
    (
        "https://www.googleapis.com/auth/cloud-platform",
        "Cloud (full)",
        "Full management of Google Cloud resources.",
        true,
    ),
];

const GITHUB: &[(&str, &str, &str, bool)] = &[
    (
        "read:user",
        "Read profile",
        "Read your profile data.",
        false,
    ),
    (
        "user:email",
        "Email addresses",
        "Read your email addresses.",
        false,
    ),
    (
        "repo",
        "Repositories (full)",
        "Full control of private and public repositories.",
        true,
    ),
    (
        "public_repo",
        "Public repos",
        "Access public repositories only.",
        false,
    ),
    (
        "repo:status",
        "Commit statuses",
        "Read and write commit statuses.",
        false,
    ),
    (
        "read:org",
        "Read org",
        "Read org membership and teams.",
        false,
    ),
    (
        "read:project",
        "Projects (read)",
        "Read user and organization projects.",
        false,
    ),
    (
        "project",
        "Projects (read/write)",
        "Read and write user and organization projects.",
        true,
    ),
    (
        "write:org",
        "Manage org",
        "Manage org membership and teams.",
        true,
    ),
    ("gist", "Gists", "Create and edit gists.", true),
    (
        "workflow",
        "Actions workflows",
        "Update GitHub Actions workflow files.",
        true,
    ),
    (
        "notifications",
        "Notifications",
        "Read and manage your notifications.",
        false,
    ),
    (
        "read:packages",
        "Packages (read)",
        "Download packages from GitHub Packages.",
        false,
    ),
    (
        "write:packages",
        "Packages (write)",
        "Upload packages to GitHub Packages.",
        true,
    ),
    (
        "delete_repo",
        "Delete repos",
        "Delete repositories you administer.",
        true,
    ),
];

const FACEBOOK: &[(&str, &str, &str, bool)] = &[
    (
        "public_profile",
        "Basic profile",
        "See your public profile.",
        false,
    ),
    ("email", "Email address", "See your email address.", false),
    (
        "pages_show_list",
        "List Pages",
        "See the list of Pages you manage.",
        false,
    ),
    (
        "pages_read_engagement",
        "Page engagement",
        "Read content and engagement on your Pages.",
        false,
    ),
    (
        "pages_manage_posts",
        "Manage Page posts",
        "Create, edit, and delete posts on your Pages.",
        true,
    ),
    (
        "pages_messaging",
        "Page messaging",
        "Send and receive messages on your Pages.",
        true,
    ),
    (
        "business_management",
        "Business assets",
        "Manage Business Manager assets.",
        true,
    ),
];

const DISCORD: &[(&str, &str, &str, bool)] = &[
    (
        "identify",
        "Identity",
        "See your username, avatar, and ID.",
        false,
    ),
    ("email", "Email address", "See your email address.", false),
    (
        "guilds",
        "Servers list",
        "See the servers you're in.",
        false,
    ),
    (
        "guilds.members.read",
        "Server membership",
        "Read your member info in servers.",
        false,
    ),
    (
        "guilds.join",
        "Join servers",
        "Add you to a server on your behalf.",
        true,
    ),
    (
        "connections",
        "Linked accounts",
        "See your linked third-party accounts.",
        false,
    ),
    (
        "applications.commands",
        "Slash commands",
        "Use application commands in servers.",
        false,
    ),
    (
        "bot",
        "Bot",
        "Add a bot to a server (with the bot permissions you grant).",
        true,
    ),
    (
        "messages.read",
        "Read messages",
        "Read messages in channels you can access.",
        true,
    ),
];

const SPOTIFY: &[(&str, &str, &str, bool)] = &[
    (
        "user-read-email",
        "Email address",
        "Read your email address.",
        false,
    ),
    (
        "user-read-private",
        "Account details",
        "Read your subscription and country.",
        false,
    ),
    (
        "playlist-read-private",
        "Private playlists",
        "Read your private playlists.",
        false,
    ),
    (
        "playlist-modify-public",
        "Edit public playlists",
        "Create and edit your public playlists.",
        true,
    ),
    (
        "playlist-modify-private",
        "Edit private playlists",
        "Create and edit your private playlists.",
        true,
    ),
    (
        "user-library-read",
        "Library (read)",
        "Read your saved tracks and albums.",
        false,
    ),
    (
        "user-library-modify",
        "Library (modify)",
        "Save and remove tracks and albums.",
        true,
    ),
    (
        "user-top-read",
        "Top artists/tracks",
        "Read your top artists and tracks.",
        false,
    ),
    (
        "user-read-playback-state",
        "Playback state",
        "Read your current playback state.",
        false,
    ),
    (
        "user-modify-playback-state",
        "Control playback",
        "Control playback on your devices.",
        true,
    ),
    (
        "streaming",
        "Stream audio",
        "Play content via the Web Playback SDK.",
        true,
    ),
];

const LINKEDIN: &[(&str, &str, &str, bool)] = &[
    (
        "openid",
        "Sign-in (OpenID)",
        "Authenticate your LinkedIn identity.",
        false,
    ),
    (
        "profile",
        "Basic profile",
        "Read your name and profile.",
        false,
    ),
    (
        "email",
        "Email address",
        "Read your primary email address.",
        false,
    ),
    (
        "w_member_social",
        "Post as you",
        "Create posts, comments, and reactions on your behalf.",
        true,
    ),
];

const SLACK: &[(&str, &str, &str, bool)] = &[
    (
        "users:read",
        "Read users",
        "View people in the workspace.",
        false,
    ),
    (
        "users:read.email",
        "User emails",
        "View email addresses of workspace members.",
        false,
    ),
    (
        "channels:read",
        "Read channels",
        "View basic info about public channels.",
        false,
    ),
    (
        "channels:history",
        "Channel history",
        "View messages in public channels.",
        true,
    ),
    (
        "chat:write",
        "Send messages",
        "Send messages on your behalf.",
        true,
    ),
    (
        "files:read",
        "Read files",
        "View files shared in the workspace.",
        false,
    ),
    (
        "files:write",
        "Upload files",
        "Upload and edit files on your behalf.",
        true,
    ),
    (
        "groups:read",
        "Read private channels",
        "View basic info about private channels.",
        true,
    ),
    (
        "im:history",
        "DM history",
        "View your direct message history.",
        true,
    ),
    (
        "reactions:write",
        "Add reactions",
        "Add and remove emoji reactions.",
        false,
    ),
];

const MICROSOFT: &[(&str, &str, &str, bool)] = &[
    (
        "openid",
        "Sign-in (OpenID)",
        "Authenticate your Microsoft identity.",
        false,
    ),
    ("email", "Email address", "See your email address.", false),
    (
        "profile",
        "Basic profile",
        "See your name and profile.",
        false,
    ),
    (
        "offline_access",
        "Stay connected",
        "Refresh access without re-authorizing.",
        false,
    ),
    (
        "User.Read",
        "Read your profile",
        "Read your Microsoft profile.",
        false,
    ),
    ("Mail.Read", "Mail (read)", "Read your mail.", true),
    (
        "Mail.Send",
        "Mail (send)",
        "Send mail on your behalf.",
        true,
    ),
    (
        "Files.Read",
        "Files (read)",
        "Read your OneDrive files.",
        false,
    ),
    (
        "Files.ReadWrite",
        "Files (read/write)",
        "Read and write your OneDrive files.",
        true,
    ),
    (
        "Calendars.Read",
        "Calendar (read)",
        "Read your calendars.",
        false,
    ),
    (
        "Calendars.ReadWrite",
        "Calendar (read/write)",
        "Manage your calendars.",
        true,
    ),
];

const TIKTOK: &[(&str, &str, &str, bool)] = &[
    (
        "user.info.basic",
        "Basic profile",
        "Read your display name and avatar.",
        false,
    ),
    (
        "user.info.profile",
        "Profile details",
        "Read your profile bio and link.",
        false,
    ),
    (
        "user.info.stats",
        "Profile stats",
        "Read your follower and like counts.",
        false,
    ),
    (
        "video.list",
        "List videos",
        "Read your public videos.",
        false,
    ),
    (
        "video.upload",
        "Upload videos",
        "Upload videos to your account (draft).",
        true,
    ),
    (
        "video.publish",
        "Publish videos",
        "Publish videos directly to your account.",
        true,
    ),
];

const TWITCH: &[(&str, &str, &str, bool)] = &[
    (
        "user:read:email",
        "Email address",
        "Read your email address.",
        false,
    ),
    (
        "user:read:follows",
        "Read follows",
        "Read the channels you follow.",
        false,
    ),
    (
        "channel:read:subscriptions",
        "Read subscriptions",
        "Read your channel's subscribers.",
        true,
    ),
    ("chat:read", "Read chat", "Read chat messages.", false),
    (
        "chat:edit",
        "Send chat",
        "Send chat messages on your behalf.",
        true,
    ),
    (
        "clips:edit",
        "Manage clips",
        "Create clips on your behalf.",
        true,
    ),
    (
        "channel:manage:broadcast",
        "Manage broadcast",
        "Update your channel's title and category.",
        true,
    ),
];

const REDDIT: &[(&str, &str, &str, bool)] = &[
    ("identity", "Identity", "Read your account info.", false),
    ("read", "Read content", "Read posts and comments.", false),
    (
        "mysubreddits",
        "Your subreddits",
        "Read the subreddits you're subscribed to.",
        false,
    ),
    (
        "submit",
        "Submit posts",
        "Submit posts and comments on your behalf.",
        true,
    ),
    (
        "edit",
        "Edit content",
        "Edit your posts and comments.",
        true,
    ),
    ("vote", "Vote", "Cast votes on your behalf.", true),
    (
        "save",
        "Save content",
        "Save and unsave posts and comments.",
        false,
    ),
    (
        "history",
        "Read history",
        "Read your voting and posting history.",
        false,
    ),
    (
        "subscribe",
        "Manage subscriptions",
        "Subscribe to and unsubscribe from subreddits.",
        true,
    ),
];

// Lark / Feishu share the same scope grammar. This menu configures user OAuth
// connections. For inbound downloads, configure the channel bot app in the
// developer console with any one of `im:message`, `im:message:readonly`, or
// `im:message.history:readonly`, per the official "Obtain resource files in
// messages" API (/reference/im-v1/message-resource/get).
// See docs/CHANNEL_BOT_RELAY.md; this menu does not configure the channel bot.
const LARK: &[(&str, &str, &str, bool)] = &[
    (
        "contact:user.base:readonly",
        "Basic profile",
        "Read basic user profile (name, avatar).",
        false,
    ),
    (
        "contact:user.email:readonly",
        "Email address",
        "Read the user's email address.",
        false,
    ),
    (
        "contact:user.employee_id:readonly",
        "Employee ID",
        "Read the user's employee ID.",
        false,
    ),
    (
        "offline_access",
        "Stay connected",
        "Refresh access without re-authorizing.",
        false,
    ),
    ("im:message", "Messages", "Read and send messages.", true),
    (
        "im:message:send_as_bot",
        "Send as bot",
        "Send messages as the bot.",
        true,
    ),
    (
        "base:field:read",
        "Base field schema",
        "Read Base field definitions and options.",
        false,
    ),
    (
        "base:record:create",
        "Create Base records",
        "Create records in Base tables.",
        true,
    ),
    (
        "bitable:app",
        "Base (read/write)",
        "View, comment on, edit and manage Base apps.",
        true,
    ),
    (
        "docs:document.media:upload",
        "Upload document media",
        "Upload images and attachments to cloud documents, including Base.",
        true,
    ),
    ("docs:doc:readonly", "Docs (read)", "Read documents.", false),
    (
        "docx:document",
        "Docs (read/write)",
        "Read and edit documents.",
        true,
    ),
    (
        "drive:drive:readonly",
        "Drive (read)",
        "Read files in Drive.",
        false,
    ),
    (
        "drive:drive",
        "Drive (read/write)",
        "Read and write files in Drive.",
        true,
    ),
    (
        "sheets:spreadsheet:readonly",
        "Sheets (read)",
        "Read spreadsheets.",
        false,
    ),
    (
        "sheets:spreadsheet",
        "Sheets (read/write)",
        "Read and edit spreadsheets.",
        true,
    ),
];

/// Read-only analytics permissions for the managed PostHog client.
pub const POSTHOG_DEFAULT_SCOPES: &[&str] = &[
    "project:read",
    "insight:read",
    "dashboard:read",
    "feature_flag:read",
    "query:read",
];

const POSTHOG: &[(&str, &str, &str, bool)] = &[
    (
        "project:read",
        "Read projects",
        "List accessible PostHog projects.",
        false,
    ),
    (
        "insight:read",
        "Read insights",
        "Read saved analytics insights.",
        false,
    ),
    (
        "dashboard:read",
        "Read dashboards",
        "Read dashboards and their insights.",
        false,
    ),
    (
        "feature_flag:read",
        "Read feature flags",
        "Read feature flag configuration.",
        false,
    ),
    (
        "query:read",
        "Query analytics",
        "Run read-only analytics queries.",
        false,
    ),
    (
        "insight:write",
        "Manage insights",
        "Create and update insights with your own OAuth client.",
        true,
    ),
    (
        "dashboard:write",
        "Manage dashboards",
        "Create and update dashboards with your own OAuth client.",
        true,
    ),
    (
        "feature_flag:write",
        "Manage feature flags",
        "Change feature flags with your own OAuth client.",
        true,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_capability_matches_provider_revoke_support() {
        // revoke-endpoint providers → auto
        for slug in [
            "twitter",
            "google",
            "google-cloud",
            "discord",
            "slack",
            "tiktok",
            "twitch",
            "reddit",
        ] {
            assert_eq!(removal_capability(slug), ScopeRemoval::Auto, "{slug}");
        }
        // downscope works but no programmatic revoke → manual
        for slug in [
            "facebook",
            "spotify",
            "linkedin",
            "microsoft",
            "lark",
            "feishu",
        ] {
            assert_eq!(removal_capability(slug), ScopeRemoval::Manual, "{slug}");
        }
        // grant-level union, re-auth can't narrow → unsupported
        assert_eq!(removal_capability("github"), ScopeRemoval::Unsupported);
        // unknown providers default to manual (allow, advise verifying)
        assert_eq!(
            removal_capability("some-future-provider"),
            ScopeRemoval::Manual
        );
    }

    #[test]
    fn known_oauth_providers_have_catalogs() {
        for slug in [
            "cloudflare",
            "railway",
            "twitter",
            "google",
            "google-cloud",
            "github",
            "facebook",
            "discord",
            "spotify",
            "linkedin",
            "slack",
            "microsoft",
            "tiktok",
            "twitch",
            "reddit",
            "lark",
            "feishu",
        ] {
            let cat = for_provider(slug).unwrap_or_else(|| panic!("missing catalog for {slug}"));
            assert!(!cat.is_empty(), "empty catalog for {slug}");
        }
    }

    #[test]
    fn lark_and_feishu_share_a_catalog() {
        assert_eq!(for_provider("lark"), for_provider("feishu"));
    }

    #[test]
    fn lark_and_feishu_offer_optional_base_and_media_permissions_without_bot_resource_scope() {
        for slug in ["lark", "feishu"] {
            let catalog = for_provider(slug).unwrap();
            for (scope, sensitive) in [
                ("base:field:read", false),
                ("base:record:create", true),
                ("docs:document.media:upload", true),
                ("bitable:app", true),
            ] {
                let entries: Vec<_> = catalog.iter().filter(|e| e.scope == scope).collect();
                assert_eq!(entries.len(), 1, "{slug}: {scope}");
                assert_eq!(entries[0].sensitive, sensitive, "{slug}: {scope}");
                assert!(!entries[0].required, "{slug}: {scope} must stay optional");
                assert!(!entries[0].label.is_empty());
                assert!(!entries[0].description.is_empty());
            }
            assert!(
                catalog.iter().all(|e| e.scope != "im:resource"),
                "{slug}: inbound downloads do not require im:resource; outbound IM upload scopes are outside this expansion"
            );
        }
    }

    #[tokio::test]
    async fn lark_and_feishu_picker_expansion_preserves_seeded_oauth_defaults() {
        use crate::models::provider_config::{COLLECTION_NAME, ProviderConfig};
        use mongodb::bson::doc;
        let db = crate::test_utils::connect_transaction_test_database("lark_scope_picker_defaults")
            .await;
        let state = crate::test_utils::test_app_state(db);
        super::super::provider_service::seed_default_providers(&state.db, &state.encryption_keys)
            .await
            .unwrap();
        for slug in ["lark", "feishu"] {
            let provider = state
                .db
                .collection::<ProviderConfig>(COLLECTION_NAME)
                .find_one(doc! {"slug":slug})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                provider.default_scopes.unwrap(),
                ["contact:user.base:readonly", "offline_access"]
            );
            assert_eq!(provider.credential_mode, "user");
        }
    }

    #[test]
    fn unknown_and_scopeless_providers_return_none() {
        // api_key providers and openai-format device-code (Codex) have no menu.
        assert!(for_provider("openai").is_none());
        assert!(for_provider("openai-codex").is_none());
        assert!(for_provider("anthropic").is_none());
        assert!(for_provider("does-not-exist").is_none());
    }

    #[test]
    fn twitter_includes_media_write_as_sensitive() {
        let cat = for_provider("twitter").unwrap();
        let media = cat.iter().find(|e| e.scope == "media.write").unwrap();
        assert_eq!(cat.iter().filter(|e| e.label == "Upload media").count(), 1);
        let allowed = platform_scope_allowlist("twitter").unwrap();
        assert!(allowed.contains(&"media") && allowed.contains(&"media.write"));
        assert!(media.sensitive);
    }

    #[test]
    fn entries_have_nonempty_labels_and_descriptions() {
        for slug in ["twitter", "google", "github", "slack"] {
            for e in for_provider(slug).unwrap() {
                assert!(!e.scope.is_empty());
                assert!(!e.label.is_empty(), "empty label for {} in {slug}", e.scope);
                assert!(
                    !e.description.is_empty(),
                    "empty desc for {} in {slug}",
                    e.scope
                );
            }
        }
    }

    #[test]
    fn platform_allowlist_covers_seeded_defaults() {
        // The seeded default scopes must always pass the platform-flow
        // allowlist, or a plain "Connect" with no extra scopes would fail.
        let google = platform_scope_allowlist("google").unwrap();
        for s in ["openid", "email", "profile"] {
            assert!(google.contains(&s), "google allowlist missing default {s}");
        }
        let github = platform_scope_allowlist("github").unwrap();
        for s in ["read:user", "user:email"] {
            assert!(github.contains(&s), "github allowlist missing default {s}");
        }
    }

    #[test]
    fn github_projects_shared_app_scopes_match_display_catalog() {
        let allowed = platform_scope_allowlist("github").unwrap();
        let catalog = for_provider("github").unwrap();
        for (scope, sensitive) in [("read:project", false), ("project", true)] {
            assert!(allowed.contains(&scope));
            let entry = catalog.iter().find(|entry| entry.scope == scope).unwrap();
            assert_eq!(entry.sensitive, sensitive);
            assert!(!entry.required);
        }
    }

    #[test]
    fn platform_allowlist_excludes_github_destructive_and_admin() {
        // Positive default-deny: write:org and delete_repo (and any admin/
        // hook/key scope not on the list) must NOT ride the shared app.
        let github = platform_scope_allowlist("github").unwrap();
        for s in [
            "write:org",
            "admin:org",
            "delete_repo",
            "delete:packages",
            "admin:repo_hook",
            "write:repo_hook",
            "admin:public_key",
            "write:public_key",
            "admin:ssh_signing_key",
            "admin:enterprise",
            "security_events",
            "codespace:secrets",
            // A scope GitHub might add later must fail closed, not open.
            "some:future:scope",
        ] {
            assert!(
                !github.contains(&s),
                "github shared-app allowlist must exclude {s}"
            );
        }
    }

    #[test]
    fn platform_allowlist_google_supports_drive_calendar_and_gmail_read_send() {
        let google = platform_scope_allowlist("google").unwrap();
        for s in [
            "https://www.googleapis.com/auth/drive",
            "https://www.googleapis.com/auth/drive.readonly",
            "https://www.googleapis.com/auth/calendar",
            "https://www.googleapis.com/auth/calendar.readonly",
            "https://www.googleapis.com/auth/gmail.readonly",
            "https://www.googleapis.com/auth/gmail.send",
        ] {
            assert!(google.contains(&s));
        }
        for s in [
            "https://www.googleapis.com/auth/gmail.modify",
            "https://www.googleapis.com/auth/gmail.compose",
            "https://mail.google.com/",
            "https://www.googleapis.com/auth/spreadsheets",
        ] {
            assert!(
                !google.contains(&s),
                "google allowlist must not include {s}"
            );
        }
    }

    #[test]
    fn twitter_platform_allowlist_excludes_moderation_and_social_mutations() {
        let allowed = platform_scope_allowlist("twitter").unwrap();
        for scope in [
            "tweet.moderate.write",
            "follows.write",
            "like.write",
            "list.write",
            "bookmark.write",
            "block.read",
            "block.write",
            "mute.read",
            "mute.write",
            "space.read",
            "future.scope",
        ] {
            assert!(!allowed.contains(&scope), "{scope} must use BYO");
        }
    }

    #[test]
    fn linkedin_platform_allowlist_matches_approved_products() {
        let allowed = platform_scope_allowlist("linkedin").unwrap();
        for scope in ["openid", "profile", "email", "w_member_social"] {
            assert!(allowed.contains(&scope));
        }
        for scope in ["w_organization_social", "rw_organization_admin", "rw_ads"] {
            assert!(!allowed.contains(&scope));
        }
    }

    #[test]
    fn platform_allowlist_absent_for_uncurated_providers() {
        for slug in ["slack", "discord", "openai-codex", "lark"] {
            assert!(
                platform_scope_allowlist(slug).is_none(),
                "{slug} has no platform allowlist and must not be enforced"
            );
        }
    }
}
