pub mod access_denial;
pub mod approval;
pub mod diagnostic;
pub mod memory_write;
pub mod operation_scope;
pub mod refresh;
mod refusal_throttle;
pub mod skill_draft;
pub mod skill_publication;
pub mod skill_read;
pub mod voice_start;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;

/// nginx's non-standard 499 "Client Closed Request". Used for
/// [`AppError::ClientDisconnected`], where the status is only ever recorded in
/// telemetry and audit — the socket it would be written to is already gone.
fn client_closed_request() -> StatusCode {
    StatusCode::from_u16(499).expect("499 is within the valid status-code range")
}

pub const PENDING_CREDENTIAL_DECRYPT_FAILED_CODE: u32 = 8006;
pub const PENDING_CREDENTIAL_VERSION_UNSUPPORTED_CODE: u32 = 8007;
pub const PENDING_CREDENTIAL_CIPHERTEXT_TOO_LARGE_CODE: u32 = 8008;
pub const PENDING_CREDENTIAL_PUBKEY_AWAITING_CODE: u32 = 8009;
pub const PENDING_CREDENTIAL_NODE_OFFLINE_CODE: u32 = 8010;
pub const PENDING_CREDENTIAL_QUEUE_FULL_CODE: u32 = 8011;

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct GrantCascadeSibling {
    pub user_service_id: String,
    pub name: String,
    pub slug: String,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct GrantCascadePayload {
    pub provider_slug: String,
    pub provider_name: String,
    pub revokes_grant: bool,
    pub siblings: Vec<GrantCascadeSibling>,
    pub unaffected_other_app: Vec<GrantCascadeSibling>,
    pub token_scope_available: bool,
}

/// Diagnostics for secret-bearing DTOs expose only the type, never fields.
#[macro_export]
macro_rules! redacted_debug {
    ($($kind:ty),+ $(,)?) => {$(
        impl std::fmt::Debug for $kind {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($kind), " { [REDACTED] }"))
            }
        }
    )+};
}
pub use crate::redacted_debug;

impl std::fmt::Debug for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppError")
            .field("kind", &self.error_key())
            .field("code", &self.error_code())
            .finish_non_exhaustive()
    }
}
redacted_debug!(ErrorResponse);

/// Structured JSON error response returned by all API error paths.
#[derive(Serialize, ToSchema)]
pub struct ErrorResponse {
    /// Machine-readable error category (e.g. "unauthorized")
    pub error: String,
    /// Numeric error code for client-side mapping
    pub error_code: u32,
    /// Human-readable error description
    pub message: String,
    /// MFA session token, only present when error_code == 2002 (mfa_required)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
    /// Browser URL to complete consent flow (consent_required only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consent_url: Option<String>,
    /// Approval request ID (approval_required / approval_failed only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// URL where the user can review pending approvals (approval_failed only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approve_url: Option<String>,
    /// Structured error-specific context for clients that can recover interactively.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// Safe metadata for attempted, authorized pool members. No endpoint or credential identity.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct PoolAttemptSummary {
    pub attempt: u32,
    pub priority: u32,
    pub reason: String,
    pub upstream_status: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolAttemptTransportKind {
    Connect,
    ResolutionUnavailable,
    Timeout,
    AfterDispatch,
    NodeUnsent,
    NodeTimeout,
    NodeAfterDispatch,
}

// Retired error codes 11800 and 11801 are reserved; never reuse them.

/// Safe metadata for an earlier create. Never includes the key or response.
#[derive(Serialize, ToSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum CreationConflict {
    #[serde(rename = "idempotency_mismatch")]
    Mismatch,
    #[serde(rename = "idempotency_unsettled")]
    Unsettled,
    #[serde(rename = "idempotency_completed")]
    Completed {
        resource_id: String,
        secret_unavailable: bool,
    },
}

/// A required provider was checked before dispatch. Only confirmed
/// connection states can ask the caller to connect again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProviderConnectionFailure {
    #[error("A required provider is not connected. Connect it before trying again.")]
    Missing,
    #[error("The required provider connection has ended. Reconnect it before trying again.")]
    Ended,
    #[error("The required provider is temporarily unavailable. Try again later.")]
    Temporary,
    #[error("The required provider connection could not be checked. The request was not sent.")]
    Unknown,
}

impl ProviderConnectionFailure {
    fn message(self, provider: Option<&str>) -> String {
        let Some(name) = provider else {
            return self.to_string();
        };
        match self {
            Self::Missing => {
                format!("Provider '{name}' is not connected. Connect it before trying again.")
            }
            Self::Ended => {
                format!("The connection to '{name}' has ended. Reconnect it before trying again.")
            }
            Self::Temporary => {
                format!("Provider '{name}' is temporarily unavailable. Try again later.")
            }
            Self::Unknown => format!(
                "The connection to '{name}' could not be checked. The request was not sent."
            ),
        }
    }
}

impl From<ProviderConnectionFailure> for AppError {
    fn from(reason: ProviderConnectionFailure) -> Self {
        Self::ProviderConnection {
            reason,
            provider: None,
        }
    }
}

/// Application-level error variants.
/// Each variant maps to a specific HTTP status code and error payload.
#[derive(thiserror::Error)]
pub enum AppError {
    #[error("Bad request: {0}")]
    BadRequest(String),

    /// Known unusable stored credential, distinct from malformed requests or
    /// infrastructure failures. Keep the established public bad-request contract.
    #[error("Bad request: {0}")]
    CredentialUnavailable(String),

    #[error("{}", reason.message(provider.as_deref()))]
    ProviderConnection {
        reason: ProviderConnectionFailure,
        provider: Option<String>,
    },

    #[error("{context} request body exceeds the configured limit of {max_bytes} bytes")]
    RequestBodyTooLarge { max_bytes: usize, context: String },

    #[error("Unauthorized: {0}")]
    Unauthorized(String),

    #[error("OAuth authority is temporarily unavailable; retry the request")]
    OAuthAuthorityUnavailable,

    #[error("Forbidden: {0}")]
    Forbidden(String),

    /// Additive fixed diagnostics for attached skill reads.
    #[error("{0:?}")]
    SkillRead(skill_read::SkillReadReason),

    /// Same forbidden / 1002 response with additive, fixed recovery metadata.
    #[error("Forbidden: {message}")]
    ForbiddenWithGuidance {
        message: String,
        guidance: Box<access_denial::AccessDenial>,
    },

    #[error("Access is not granted and no request was created")]
    AssistantMissingAccess(Box<serde_json::Value>),

    /// In-process service policy decision for a native assistant tool.
    /// Only the tool projection may expose the server-authored refusal.
    #[error("Assistant service policy refused the operation")]
    AssistantActionRefusal(Box<serde_json::Value>),

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Conflict: {0}")]
    Conflict(String),

    #[error("Refresh the credit offer")]
    CreditOfferConflict(&'static str),

    #[error("This account cannot claim the offer")]
    CreditOfferForbidden(&'static str),

    #[error("This Idempotency-Key already belongs to a creation attempt")]
    CreationConflict(CreationConflict),

    #[error("Skillset selection changed; reload or manage attached skillsets")]
    SkillsetConflict(skill_read::SkillsetConflictReason),

    #[error("Conflict: {message}")]
    CmaSandboxSlotOccupied {
        message: &'static str,
        details: Box<serde_json::Value>,
    },

    #[error("CMA creation requires a JSON Content-Type (application/json or application/*+json)")]
    CmaJsonContentTypeRequired,

    #[error(transparent)]
    SkillPublication(#[from] skill_publication::SkillPublicationFailure),

    #[error("Conflict: trigger_overlap_skip")]
    TriggerOverlapSkip { blocking_run_id: String },

    #[error("A turn is already active in this conversation")]
    AssistantTurnActive,
    #[error("The voice request queue is full")]
    VoiceQueueFull,
    #[error("Voice provider adapters are not enabled")]
    VoiceProviderUnavailable,
    #[error(
        "This operation requires approval, but this caller does not support approval requests. The operation was not executed. No approval request was created."
    )]
    ApprovalUnsupported,

    #[error("Service monitoring is unavailable")]
    MonitoringUnavailable,
    #[error("Service monitoring is not configured")]
    MonitoringNotConfigured,
    #[error("The failed invocation is still releasing capacity; retry this diagnostic once.")]
    DiagnosticNotReady,
    /// A protocol wait tagged only inside one maintenance unit. Request callers
    /// retain the original error; the batch consumes this before reporting.
    #[error("{source}")]
    BillingRecoveryWaiting { source: Box<AppError> },
    /// A maintenance batch finished its independent units with some failures.
    /// Preserve the first source's stable code; quantities never enter this error.
    #[error("Billing recovery has {failed_units} failing units")]
    BillingRecoveryFailed {
        failed_units: u64,
        #[source]
        source: Box<AppError>,
    },
    #[error("Crash reporting is unavailable")]
    CrashReportingUnavailable,
    #[error("Crash report consent is required")]
    CrashReportConsentRequired,
    /// Response metadata, preserving the underlying error through handler layers.
    #[error("{source}")]
    InvocationDiagnostic {
        #[source]
        source: Box<AppError>,
        handle: crate::errors::diagnostic::IssuedHandle,
    },
    #[error("Tool operation is not published")]
    ToolOperationNotPublished,
    /// Adds safe startup context while preserving the underlying numeric code/status.
    #[error("Voice startup failed")]
    VoiceStartFailed(Box<voice_start::Failure>),

    #[error(
        "This assistant key is only valid while its conversation has a live turn; start or resume the conversation"
    )]
    AssistantTurnRequired,

    /// A NyxBot model selection names a model NyxAgent does not offer.
    #[error("The selected model is not available. Choose another model in the model selector.")]
    AssistantModelUnavailable,

    #[error(
        "Your access settings or model connection changed during this task; review the completed actions and try again"
    )]
    AssistantModelAuthorityChanged,

    #[error("Organization specialist access authoring is unavailable")]
    OrgAgentAccessAuthoringUnavailable,

    #[error("Attachment expired per retention policy. Upload it again to continue.")]
    AssistantAttachmentExpired,

    #[error("Attachment extraction is unavailable. Try again.")]
    AttachmentExtractionUnavailable,

    #[error("Grant cascade confirmation required")]
    GrantCascadeConfirmationRequired(Box<GrantCascadePayload>),

    #[error("Rate limited")]
    RateLimited,

    /// A rate-limit refusal with a bounded retry delay; preserves 1005.
    #[error("Rate limited")]
    RateLimitedWithRetry { retry_after: u64 },

    #[error("Service concurrency limit reached; retry after an in-flight request completes")]
    ServiceConcurrencyLimited,

    #[error("The server is busy; retry the request")]
    ServerBusy,

    #[error("Security rollout is not ready; inspect admin security readiness")]
    SecurityReadinessUnavailable,

    #[error("Internal server error: {0}")]
    Internal(String),

    #[error("Pool attempt transport failed ({0:?})")]
    PoolAttemptTransport(PoolAttemptTransportKind),

    #[error("Database error: {0}")]
    DatabaseError(#[from] mongodb::error::Error),

    #[error("Validation error: {0}")]
    ValidationError(String),

    #[error("{0}")]
    MemoryWrite(memory_write::MemoryWriteReason),

    #[error("{source}")]
    OperationScope {
        reason: operation_scope::ScopeReason,
        source: Box<AppError>,
        revisions: Option<(i64, i64)>,
    },

    /// Owner selection diagnostics keep the validation_error / 1008 contract.
    #[error("{reason}: {message}")]
    ServiceSelectionInvalid {
        reason: &'static str,
        message: &'static str,
    },

    /// Authored skill diagnostics retain the existing validation_error / 1008 contract.
    #[error(transparent)]
    SkillDraftValidation(Box<skill_draft::SkillDraftValidation>),

    #[error("Authentication failed: {0}")]
    AuthenticationFailed(String),

    #[error("Token expired")]
    TokenExpired,

    /// Additive /auth/refresh diagnostics, retaining the underlying contract.
    #[error("{source}")]
    RefreshRefused {
        source: Box<AppError>,
        reason: refresh::RefreshRefusalReason,
    },

    #[error("MFA required")]
    MfaRequired { session_token: String },

    #[error(
        "Approving sign-ins on other devices requires MFA. Verify this session with your authenticator, or approve from a device where you signed in with MFA."
    )]
    MfaStepUpRequired,

    #[error("PKCE verification failed")]
    PkceVerificationFailed,

    #[error("Invalid DPoP proof: {0}")]
    InvalidDpopProof(String),

    #[error("Invalid redirect URI")]
    InvalidRedirectUri,

    #[error("Invalid scope: {0}")]
    InvalidScope(String),

    #[error("Invalid target: {0}")]
    InvalidTarget(String),

    #[error("Required service is not connected: {service_name} ({service_slug})")]
    RequiredServiceNotConnected {
        service_slug: String,
        service_name: String,
    },

    #[error("Role not found: {0}")]
    RoleNotFound(String),

    #[error("Group not found: {0}")]
    GroupNotFound(String),

    #[error("Consent not found")]
    ConsentNotFound,

    #[error("Role already assigned")]
    RoleAlreadyAssigned,

    #[error("User already a member of this group")]
    GroupMembershipExists,

    #[error("Cannot modify system role: {0}")]
    SystemRoleProtected(String),

    #[error("Duplicate slug: {0}")]
    DuplicateSlug(String),

    #[error("Circular group hierarchy detected")]
    CircularGroupHierarchy,

    #[error("Service account not found: {0}")]
    ServiceAccountNotFound(String),

    #[error("Service account is inactive")]
    ServiceAccountInactive,

    #[error("Social authentication failed: {0}")]
    SocialAuthFailed(String),

    #[error("Social auth conflict: social identity already linked to another account")]
    SocialAuthConflict,

    #[error("Social auth: no verified email from provider")]
    SocialAuthNoEmail,

    #[error("Social auth: account is deactivated")]
    SocialAuthDeactivated,

    #[error("Social auth: registration closed — invite code required")]
    SocialAuthRegistrationClosed,

    #[error("Email signup is disabled on this instance")]
    EmailSignupDisabled,

    #[error("SSH node key missing: {0}")]
    SshNodeKeyMissing(String),

    #[error("SSH host key mismatch: {0}")]
    SshHostKeyMismatch(String),

    #[error("SSH node exec channel closed: {0}")]
    SshNodeExecChannelClosed(String),

    #[error("SSH principal ambiguous: {0}")]
    SshPrincipalAmbiguous(String),

    #[error("SSH auth mode unsupported for operation: {0}")]
    SshAuthModeUnsupportedForOperation(String),

    #[error("Consent required")]
    ConsentRequired { consent_url: String },

    #[error("Unsupported grant type: {0}")]
    UnsupportedGrantType(String),

    #[error("Approval required")]
    ApprovalRequired { request_id: String },

    #[error("Approval failed: {reason}")]
    ApprovalFailed {
        request_id: String,
        approve_url: String,
        reason: String,
    },

    #[error("External token verification failed: {0}")]
    ExternalTokenInvalid(String),

    #[error("External provider not configured: {0}")]
    ExternalProviderNotConfigured(String),

    // 12400–12426: machine access, controller privacy and saved-login filling.
    #[error("Machine capability is disabled; the owner must enable it on the node")]
    MachineCapabilityDisabled,

    #[error("This caller may not use the machine")]
    MachineNotAllowed,

    #[error("Path is outside the configured machine roots")]
    MachinePathOutsideRoots,

    #[error("Machine job not found in this conversation")]
    MachineJobNotFound,

    #[error("Machine confirmation is pending; wait for the owner")]
    MachineConfirmationPending,

    #[error("The owner declined the machine operation")]
    MachineConfirmationDeclined,

    #[error("Computer use is unavailable; check the cua driver and permissions")]
    MachineComputerUnavailable,

    #[error("Machine output or transfer limit exceeded; request a smaller page")]
    MachineLimitExceeded,

    #[error("The owner controls this machine; wait for hand-back")]
    MachineOwnerInControl,

    #[error(
        "Saved-login typing requires the owner to allow this single-user machine in Assistant → Machines settings or use an isolated machine"
    )]
    MachineNotIsolated,

    #[error("Saved login not found or not usable")]
    MachineLoginNotFound,

    #[error("The focused browser origin is not approved for this login")]
    MachineLoginOriginMismatch,

    #[error("Focus a suitable input field for this login value")]
    MachineLoginWrongField,

    #[error(
        "Managed browser filling is unavailable; install the protected browser policies during setup"
    )]
    MachineBrowserUnavailable,

    #[error(
        "Computer driver is restarting; retry after a short delay and observe before repeating an action"
    )]
    MachineDriverRestarting,
    #[error("Enable Accessibility and Screen Recording for this node")]
    MachineComputerPermissionMissing,
    #[error("This computer tool is not supported; choose an advertised tool or browser action")]
    MachineComputerToolUnsupported,
    #[error("The machine display is unavailable; start its desktop session")]
    MachineDisplayUnavailable,
    #[error("The owner stopped this turn; wait for a new turn")]
    MachineTurnStopped,
    #[error("Machine authority v2 is required; update the machine before configuring capabilities")]
    MachineAuthorityUnsupported,
    #[error(
        "Machine permission was revoked or is not granted; see the capability guidance for this chat"
    )]
    MachinePermissionRevoked,
    #[error(
        "Machine authority lease expired or revision changed; start a freshly authorized operation"
    )]
    MachineAuthorityStale,

    #[error(
        "This machine has too many active operations; retry when an operation finishes. Running work continues."
    )]
    MachineAuthorityBusy,

    #[error("File not found. Check the filename or relative path in this workspace.")]
    MachineFileNotFound,

    #[error("{}", nyxid_machine::SECURE_BROWSER_SCREENSHOT_GUIDANCE)]
    SecureBrowserScreenshotRefused,

    #[error("A previous desktop control session is still active")]
    MachineDesktopLeaseActive { retry_after_ms: u64 },

    #[error("Desktop input delivery could not be confirmed")]
    MachineDesktopInputUncertain(Option<Box<nyxid_machine::desktop::DesktopInputRecoveryV1>>),

    #[error("Node not found: {0}")]
    NodeNotFound(String),

    #[error("Node offline: {0}")]
    NodeOffline(String),

    #[error("Node proxy timeout")]
    NodeProxyTimeout,

    #[error("Node registration failed: {0}")]
    NodeRegistrationFailed(String),

    #[error("Node credential missing: {0}")]
    NodeCredentialMissing(String),

    #[error("Target-selected HTTP requests require a node advertising HTTP signature v2")]
    NodeHttpSignatureUnsupported,

    #[error("Destination refused by node credential binding")]
    NodeCredentialDestinationMismatch,

    #[error(
        "workspace_destinations_not_activated (12300): Google Docs, Sheets, and Slides routing is not activated for this service. Startup reconciliation did not complete for this catalog row; check the server log for 'Google editor destinations were not activated' and the service's policy, destination map, and provider requirement."
    )]
    WorkspaceDestinationsNotActivated,

    #[error(
        "Lark Drive is temporarily unavailable. No file was uploaded. Review the transfer again before retrying."
    )]
    LarkTransferUnavailable,

    #[error("WebSocket proxy downstream error: {0}")]
    WsProxyDownstream(String),

    /// The client that issued the request went away before we could answer, so
    /// upstream work was cancelled. Nobody receives this response — the socket
    /// is already gone. It exists as its own variant so cancelled work is not
    /// counted as a server fault in telemetry and audit.
    #[error("Client disconnected before the response could be delivered")]
    ClientDisconnected,

    #[error("Pending credential decrypt failed: {0}")]
    PendingCredentialDecryptFailed(String),

    #[error("Pending credential version unsupported: {0}")]
    PendingCredentialVersionUnsupported(String),

    #[error("Pending credential ciphertext too large: {0} bytes")]
    PendingCredentialCiphertextTooLarge(usize),

    #[error("Pending credential pubkey awaiting: {0}")]
    PendingCredentialPubkeyAwaiting(String),

    #[error("Pending credential queue full: {0}")]
    PendingCredentialQueueFull(String),

    #[error("API key scope forbidden: {0}")]
    ApiKeyScopeForbidden(String),

    #[error(
        "Guest model route is not authorized. Ask the owner to run this agent with its configured model first; guests cannot select or approve another model connection."
    )]
    GuestModelRouteRequired,

    #[error("API key scope inactive")]
    ApiKeyScopeInactive,

    #[error("API key scope not found: {0}")]
    ApiKeyScopeNotFound(String),

    #[error("API key scope plan resource not found: {0}")]
    ApiKeyScopePlanNotFound(String),

    #[error("API key scope plan denied: {0}")]
    ApiKeyScopePlanDenied(String),

    #[error("API key scope plan owner unsupported: {0}")]
    ApiKeyScopePlanOwnerUnsupported(String),

    #[error("API key scope plan route unresolved: {0}")]
    ApiKeyScopePlanRouteUnresolved(String),

    #[error("API key scope plan stale: {0}")]
    ApiKeyScopePlanStale(String),

    #[error("Durable operation grant missing: {0}")]
    DurableGrantMissing(String),

    #[error("Durable operation grant mismatch: {0}")]
    DurableGrantMismatch(String),

    #[error("Durable operation grant expired")]
    DurableGrantExpired,

    #[error("Durable operation grant revoked")]
    DurableGrantRevoked,

    #[error("Durable operation contract drifted")]
    DurableGrantContractDrift,

    #[error("Durable operation grant quota exhausted")]
    DurableGrantQuotaExhausted,

    #[error("Durable operation ID already used")]
    DurableOperationDuplicate,

    #[error("Durable operation ID conflicts with an existing request")]
    DurableOperationConflict,

    #[error("Durable operation outcome is uncertain")]
    DurableOperationOutcomeUncertain,

    #[error("Device code not found")]
    DeviceCodeNotFound,

    #[error("Device code expired")]
    DeviceCodeExpired,

    #[error("Device poll signature invalid: {0}")]
    DevicePollSignatureInvalid(String),

    #[error("Device user code invalid")]
    DeviceUserCodeInvalid,

    #[error("Device code pending")]
    DeviceCodePending,

    #[error("Device code already delivered")]
    DeviceCodeAlreadyDelivered,

    #[error("Device code rate limited")]
    DeviceCodeRateLimited,

    #[error("Device code locked")]
    DeviceCodeLocked,

    #[error("Device code poll interval must slow down")]
    DeviceCodeSlowDown,

    #[error("Auth device code not found")]
    AuthDeviceCodeNotFound,

    #[error("Auth device code expired")]
    AuthDeviceCodeExpired,

    #[error("Authorization pending")]
    AuthDeviceCodePending,

    #[error("Auth device code poll interval must slow down")]
    AuthDeviceCodeSlowDown,

    #[error("Auth device code denied")]
    AuthDeviceCodeDenied,

    #[error("Auth device code already delivered")]
    AuthDeviceCodeAlreadyDelivered,

    #[error("Auth device code rate limited")]
    AuthDeviceCodeRateLimited,

    #[error("Auth device user code invalid")]
    AuthDeviceUserCodeInvalid,

    #[error("Agent Key login request not found")]
    AgentKeyLoginNotFound,
    #[error("Agent Key login request expired")]
    AgentKeyLoginExpired,
    #[error("Agent Key authorization pending")]
    AgentKeyLoginPending,
    #[error("Slow down Agent Key login polling")]
    AgentKeyLoginSlowDown,
    #[error("Agent Key login denied")]
    AgentKeyLoginDenied,
    #[error("Agent Key credential already delivered")]
    AgentKeyLoginAlreadyDelivered,
    #[error("Too many Agent Key login attempts")]
    AgentKeyLoginRateLimited,
    #[error("Invalid Agent Key login user code")]
    AgentKeyLoginUserCodeInvalid,
    #[error("This key is not eligible for Agent Key login")]
    AgentKeyLoginKeyIneligible,
    #[error("Agent Key login credential not found")]
    AgentKeyCredentialNotFound,

    #[error("Login code is invalid")]
    LoginCodeInvalid,
    #[error("Login code expired")]
    LoginCodeExpired,
    #[error("Login code was cancelled")]
    LoginCodeCancelled,
    #[error("Login code was already redeemed")]
    LoginCodeRedeemed,
    #[error("Too many login code attempts")]
    LoginCodeRateLimited,

    #[error("Connect link not found")]
    ConnectLinkNotFound,

    #[error("Connect link expired")]
    ConnectLinkExpired,

    #[error("Connect link already completed")]
    ConnectLinkAlreadyCompleted,

    #[error("Connect link cancelled")]
    ConnectLinkCancelled,

    #[error("Connect link rate limited")]
    ConnectLinkRateLimited,

    #[error("Connect link completion is already in progress")]
    ConnectLinkCompletionInProgress,

    #[error("Trigger not found")]
    TriggerNotFound,

    #[error("Trigger secret invalid")]
    TriggerSecretInvalid,

    #[error("Trigger rate limited")]
    TriggerRateLimited,

    #[error("Trigger payload too large")]
    TriggerPayloadTooLarge,

    #[error("Trigger delivery unsupported")]
    TriggerDeliveryUnsupported,

    #[error("Trigger delivery failed")]
    TriggerDeliveryFailed,

    #[error("Trigger delivery record not found")]
    TriggerDeliveryRecordNotFound,

    #[error("Channel bot not found: {0}")]
    ChannelBotNotFound(String),

    #[error("Channel bot inactive or invalid: {0}")]
    ChannelBotInactive(String),

    #[error("Channel bot limit reached: {0}")]
    ChannelBotLimitReached(String),

    #[error("Channel webhook verification failed: {0}")]
    ChannelWebhookVerificationFailed(String),

    #[error("Channel relay failed: {0}")]
    ChannelRelayFailed(String),

    #[error("Channel platform error: {0}")]
    ChannelPlatformError(String),

    #[error("Channel platform does not support message edits")]
    ChannelPlatformEditUnsupported,

    #[error("Device channel conversations do not support replies")]
    DeviceChannelReplyNotAllowed,

    #[error("Conversation is not reachable: {0}")]
    ChannelConversationNotReachable(String),
    #[error("Channel media is not supported")]
    ChannelMediaUnsupported,
    #[error("Channel media exceeds the configured size limit")]
    ChannelMediaTooLarge,
    #[error("Channel media fetch failed: {0}")]
    ChannelMediaFetchFailed(String),
    #[error("Channel attachment not found")]
    ChannelAttachmentNotFound,

    #[error("Platform does not support initiated messages")]
    ChannelPlatformSendUnsupported,

    #[error("Conversation has no concrete platform chat address")]
    ChannelConversationNotAddressable,

    #[error("Agent-initiated messages are not enabled for this conversation")]
    ChannelAgentInitiateNotAllowed,

    #[error("Organization accounts cannot authenticate directly")]
    OrgCannotAuthenticate,

    #[error("Organization membership query timed out")]
    OrgQueryTimeout,

    #[error("Usage query timed out; select a shorter window or narrower filters and retry")]
    AdminUsageQueryTimeout,

    #[error("Organization not found: {0}")]
    OrgNotFound(String),

    #[error("Organization slug is already taken: {0}")]
    OrgSlugTaken(String),

    #[error("Organization membership required")]
    OrgMembershipRequired,

    #[error("Organization role insufficient: {0}")]
    OrgRoleInsufficient(String),

    #[error("Organization invite invalid: {0}")]
    OrgInviteInvalid(String),

    #[error("Organization invite expired")]
    OrgInviteExpired,

    #[error("Organization approval policy has no admins to decide: {0}")]
    OrgApprovalNoAdmin(String),

    #[error("Invalid invite code")]
    InviteCodeInvalid,

    #[error("Invite code has been used up")]
    InviteCodeExhausted,

    #[error("Invite code has been deactivated")]
    InviteCodeDeactivated,

    #[error("Invite code has already been redeemed")]
    InviteCodeAlreadyRedeemed,

    #[error("Anonymous endpoint incompatible with service identity exposure: {0}")]
    AnonymousIncompatibleService(String),
    #[error("Oracle pool not found: {0}")]
    OraclePoolNotFound(String),

    #[error("Oracle pool slug is already taken: {0}")]
    OraclePoolSlugTaken(String),

    #[error("Oracle pool is inactive: {0}")]
    OraclePoolInactive(String),

    #[error("Oracle worker token invalid")]
    OracleWorkerTokenInvalid,

    #[error("Oracle pool queue is full: {0}")]
    OracleQueueFull(String),

    #[error("Oracle quota exceeded: {0}")]
    OracleQuotaExceeded(String),

    #[error("Oracle task not found: {0}")]
    OracleTaskNotFound(String),

    #[error("Oracle session not found: {0}")]
    OracleSessionNotFound(String),

    #[error("Oracle session is closed: {0}")]
    OracleSessionClosed(String),

    #[error("Oracle payload too large: {0}")]
    OraclePayloadTooLarge(String),

    #[error("Oracle extract disabled: {0}")]
    OracleExtractDisabled(String),

    #[error("Oracle worker not found: {0}")]
    OracleWorkerNotFound(String),

    #[error("Oracle worker capability unsupported: {0}")]
    OracleWorkerCapabilityUnsupported(String),

    #[error("Oracle worker command not found: {0}")]
    OracleWorkerCommandNotFound(String),

    #[error("Oracle worker label unavailable: {0}")]
    OracleWorkerLabelUnavailable(String),

    #[error("Oracle login snapshot not found: {0}")]
    OracleLoginSnapshotNotFound(String),

    #[error("Installation credential expired; enroll with a fresh credential")]
    OracleWorkerCredentialRenewalRequired,
    #[error(
        "Oracle pool deletion requires settling active tasks or worker commands, or retrying DELETE to continue bounded command expiry"
    )]
    OraclePoolActiveWork,

    /// NyxID's built-in oracle relay is retired for good. Every route under
    /// `/api/v1/oracle` and every `nyx__oracle_*` MCP tool answers with this
    /// so a caller, an AI agent above all, learns there is nothing to retry.
    #[error(
        "NyxID's built-in oracle is permanently deprecated and no longer serves requests. Do not retry this call."
    )]
    OracleRetired,

    #[error("Service pool not found: {0}")]
    ServicePoolNotFound(String),

    #[error("Service pool slug is already taken: {0}")]
    ServicePoolSlugTaken(String),

    #[error("Service pool member invalid: {0}")]
    ServicePoolMemberInvalid(String),

    #[error("Service pool has no viable member: {0}")]
    ServicePoolNoViableMember(String),

    #[error("No service pool attempt completed successfully")]
    ServicePoolAttemptsExhausted { attempts: Vec<PoolAttemptSummary> },

    #[error("Pool accounting is temporarily unavailable")]
    ServicePoolInfrastructureUnavailable,

    #[error("Pool upstream returned an unsupported content encoding")]
    ServicePoolUpstreamEncodingUnsupported,

    #[error("All eligible pool members are cooling down")]
    ServicePoolCoolingDown,

    #[error("Pool request deadline exceeded")]
    ServicePoolDeadlineExceeded { attempts: Vec<PoolAttemptSummary> },

    #[error("Insufficient billing credits")]
    InsufficientCredits,

    #[error("Billing profile sync is pending; retry syncing your invoice details")]
    BillingProfileSyncPending,

    #[error("Invoice PDF is temporarily unavailable. Retry or download the original invoice.")]
    InvoicePdfUnavailable,

    #[error("Billing is not configured: {0}")]
    BillingNotConfigured(String),

    #[error(
        "This saved login request ID already belongs to different details. Refresh the saved login list."
    )]
    SavedLoginCreateConflict,
    #[error(
        "This saved login request has expired or its login was removed. Refresh the saved login list."
    )]
    SavedLoginCreateUnavailable,
    #[error("Saved login creation could not be confirmed. Retry with the same request ID.")]
    SavedLoginCreateRetry,

    #[error("This ownership transfer has expired")]
    OwnershipTransferExpired,

    #[error("Credit transfer unavailable: {0}")]
    CreditTransferUnsupported(String),

    #[error("Billing provider unavailable: {0}")]
    BillingProviderUnavailable(String),

    #[error(
        "Managed execution {0} is pending usage verification; inspect its status and do not retry automatically"
    )]
    ManagedExecutionPending(String),

    #[error(
        "Credential dependency preparation is running; retry deletion while your account remains usable"
    )]
    ErasurePreparing,

    #[error("Plan entitlement required: {0}")]
    PlanEntitlementRequired(String),

    #[error("Billing is incompatible with anonymous endpoints: {0}")]
    AnonymousIncompatibleBilling(String),

    #[error("Billing wallet suspended")]
    WalletSuspended,

    #[error("Billing wallet is held for payment review")]
    WalletPaymentReview,
}

impl AppError {
    /// Generic policy refusals, with or without additive recovery guidance.
    /// Specialized 403 errors retain their own control-flow semantics.
    pub fn is_forbidden(&self) -> bool {
        if let Self::OperationScope { source, .. } = self {
            return source.is_forbidden();
        }
        if let Self::SkillRead(reason) = self {
            return reason.legacy_error().is_forbidden();
        }
        matches!(
            self,
            Self::Forbidden(_)
                | Self::CreditOfferForbidden(_)
                | Self::ForbiddenWithGuidance { .. }
                | Self::AssistantMissingAccess(_)
        )
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::BillingRecoveryFailed { source, .. }
            | Self::BillingRecoveryWaiting { source } => source.status_code(),
            Self::SkillRead(reason) => reason.legacy_error().status_code(),
            Self::MemoryWrite(reason) => reason.legacy_error().status_code(),
            Self::OperationScope { source, .. } | Self::RefreshRefused { source, .. } => {
                source.status_code()
            }
            Self::VoiceStartFailed(failure) => failure.source.status_code(),
            Self::InvocationDiagnostic { source, .. } => source.status_code(),
            Self::BadRequest(_)
            | Self::CredentialUnavailable(_)
            | Self::ProviderConnection { .. }
            | Self::ValidationError(_)
            | Self::ServiceSelectionInvalid { .. }
            | Self::SkillDraftValidation(_) => StatusCode::BAD_REQUEST,
            Self::RequestBodyTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Unauthorized(_) | Self::AuthenticationFailed(_) | Self::TokenExpired => {
                StatusCode::UNAUTHORIZED
            }
            Self::OAuthAuthorityUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::Forbidden(_)
            | Self::CreditOfferForbidden(_)
            | Self::ForbiddenWithGuidance { .. }
            | Self::AssistantMissingAccess(_) => StatusCode::FORBIDDEN,
            Self::CrashReportingUnavailable => StatusCode::NOT_FOUND,
            Self::CrashReportConsentRequired => StatusCode::FORBIDDEN,
            Self::NotFound(_) | Self::MonitoringNotConfigured => StatusCode::NOT_FOUND,
            Self::Conflict(_)
            | Self::AssistantActionRefusal(_)
            | Self::CreationConflict(_)
            | Self::CreditOfferConflict(_)
            | Self::SkillsetConflict(_)
            | Self::CmaSandboxSlotOccupied { .. }
            | Self::SkillPublication(_)
            | Self::TriggerOverlapSkip { .. }
            | Self::GrantCascadeConfirmationRequired(_) => StatusCode::CONFLICT,
            Self::AssistantTurnActive | Self::ErasurePreparing | Self::DiagnosticNotReady => {
                StatusCode::CONFLICT
            }
            Self::VoiceQueueFull => StatusCode::TOO_MANY_REQUESTS,
            Self::ApprovalUnsupported => StatusCode::FORBIDDEN,
            Self::SecurityReadinessUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::ServerBusy => StatusCode::SERVICE_UNAVAILABLE,
            Self::VoiceProviderUnavailable | Self::MonitoringUnavailable => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::CreditTransferUnsupported(_) => StatusCode::NOT_IMPLEMENTED,
            Self::SavedLoginCreateConflict => StatusCode::CONFLICT,
            Self::SavedLoginCreateUnavailable => StatusCode::GONE,
            Self::OwnershipTransferExpired => StatusCode::GONE,
            Self::SavedLoginCreateRetry => StatusCode::SERVICE_UNAVAILABLE,
            Self::ToolOperationNotPublished => StatusCode::NOT_FOUND,
            Self::AssistantTurnRequired => StatusCode::CONFLICT,
            Self::AssistantModelUnavailable => StatusCode::BAD_REQUEST,
            Self::AssistantModelAuthorityChanged => StatusCode::FORBIDDEN,
            Self::OrgAgentAccessAuthoringUnavailable => StatusCode::FORBIDDEN,
            Self::AssistantAttachmentExpired => StatusCode::GONE,
            Self::AttachmentExtractionUnavailable | Self::InvoicePdfUnavailable => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::ServiceConcurrencyLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::RateLimited | Self::RateLimitedWithRetry { .. } => StatusCode::TOO_MANY_REQUESTS,
            Self::MfaRequired { .. } | Self::MfaStepUpRequired => StatusCode::FORBIDDEN,
            Self::PkceVerificationFailed
            | Self::InvalidDpopProof(_)
            | Self::InvalidRedirectUri
            | Self::InvalidScope(_)
            | Self::InvalidTarget(_)
            | Self::RequiredServiceNotConnected { .. } => StatusCode::BAD_REQUEST,
            Self::RoleNotFound(_) | Self::GroupNotFound(_) | Self::ConsentNotFound => {
                StatusCode::NOT_FOUND
            }
            Self::RoleAlreadyAssigned | Self::GroupMembershipExists => StatusCode::CONFLICT,
            Self::SystemRoleProtected(_) => StatusCode::FORBIDDEN,
            Self::DuplicateSlug(_) => StatusCode::CONFLICT,
            Self::CircularGroupHierarchy => StatusCode::BAD_REQUEST,
            Self::ServiceAccountNotFound(_) => StatusCode::NOT_FOUND,
            Self::ServiceAccountInactive => StatusCode::FORBIDDEN,
            Self::SocialAuthFailed(_) | Self::SocialAuthNoEmail => StatusCode::BAD_REQUEST,
            Self::SocialAuthConflict => StatusCode::CONFLICT,
            Self::SocialAuthDeactivated => StatusCode::FORBIDDEN,
            Self::SocialAuthRegistrationClosed => StatusCode::FORBIDDEN,
            Self::EmailSignupDisabled => StatusCode::FORBIDDEN,
            Self::SshNodeKeyMissing(_) => StatusCode::NOT_FOUND,
            Self::SshHostKeyMismatch(_) => StatusCode::BAD_GATEWAY,
            Self::SshNodeExecChannelClosed(_) => StatusCode::BAD_GATEWAY,
            Self::SshPrincipalAmbiguous(_) | Self::SshAuthModeUnsupportedForOperation(_) => {
                StatusCode::BAD_REQUEST
            }
            Self::ConsentRequired { .. } => StatusCode::FORBIDDEN,
            Self::UnsupportedGrantType(_) => StatusCode::BAD_REQUEST,
            Self::ApprovalRequired { .. } => StatusCode::FORBIDDEN,
            Self::ApprovalFailed { .. } => StatusCode::FORBIDDEN,
            Self::ExternalTokenInvalid(_) | Self::ExternalProviderNotConfigured(_) => {
                StatusCode::BAD_REQUEST
            }
            Self::MachineCapabilityDisabled => StatusCode::FORBIDDEN,
            Self::MachineNotAllowed => StatusCode::FORBIDDEN,
            Self::MachinePathOutsideRoots => StatusCode::FORBIDDEN,
            Self::MachineJobNotFound => StatusCode::NOT_FOUND,
            Self::MachineConfirmationPending => StatusCode::CONFLICT,
            Self::MachineConfirmationDeclined => StatusCode::FORBIDDEN,
            Self::MachineComputerUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::MachineLimitExceeded => StatusCode::PAYLOAD_TOO_LARGE,
            Self::MachineOwnerInControl => StatusCode::CONFLICT,
            Self::MachineNotIsolated => StatusCode::FORBIDDEN,
            Self::MachineLoginNotFound => StatusCode::NOT_FOUND,
            Self::MachineLoginOriginMismatch => StatusCode::FORBIDDEN,
            Self::MachineLoginWrongField => StatusCode::BAD_REQUEST,
            Self::MachineBrowserUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::MachineDriverRestarting | Self::MachineDisplayUnavailable => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::MachineComputerPermissionMissing => StatusCode::FORBIDDEN,
            Self::MachineComputerToolUnsupported => StatusCode::BAD_REQUEST,
            Self::MachineTurnStopped => StatusCode::CONFLICT,
            Self::MachineAuthorityUnsupported => StatusCode::CONFLICT,
            Self::MachinePermissionRevoked => StatusCode::FORBIDDEN,
            Self::MachineAuthorityStale => StatusCode::CONFLICT,
            Self::MachineAuthorityBusy => StatusCode::TOO_MANY_REQUESTS,
            Self::MachineFileNotFound => StatusCode::NOT_FOUND,
            Self::SecureBrowserScreenshotRefused => StatusCode::FORBIDDEN,
            Self::MachineDesktopLeaseActive { .. } | Self::MachineDesktopInputUncertain(_) => {
                StatusCode::CONFLICT
            }
            Self::NodeNotFound(_) => StatusCode::NOT_FOUND,
            Self::NodeOffline(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::NodeProxyTimeout => StatusCode::GATEWAY_TIMEOUT,
            Self::NodeRegistrationFailed(_) => StatusCode::BAD_REQUEST,
            Self::NodeCredentialMissing(_) => StatusCode::BAD_GATEWAY,
            Self::NodeHttpSignatureUnsupported => StatusCode::BAD_GATEWAY,
            Self::NodeCredentialDestinationMismatch => StatusCode::FORBIDDEN,
            Self::WorkspaceDestinationsNotActivated => StatusCode::SERVICE_UNAVAILABLE,
            Self::LarkTransferUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::WsProxyDownstream(_) => StatusCode::BAD_GATEWAY,
            Self::ClientDisconnected => client_closed_request(),
            Self::PendingCredentialDecryptFailed(_) => StatusCode::BAD_REQUEST,
            Self::PendingCredentialVersionUnsupported(_) => StatusCode::BAD_REQUEST,
            Self::PendingCredentialCiphertextTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::PendingCredentialPubkeyAwaiting(_) => StatusCode::NOT_FOUND,
            Self::PendingCredentialQueueFull(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::ApiKeyScopeForbidden(_) | Self::GuestModelRouteRequired => StatusCode::FORBIDDEN,
            Self::ApiKeyScopeInactive => StatusCode::FORBIDDEN,
            Self::ApiKeyScopeNotFound(_) => StatusCode::NOT_FOUND,
            Self::ApiKeyScopePlanNotFound(_) => StatusCode::NOT_FOUND,
            Self::ApiKeyScopePlanDenied(_) => StatusCode::FORBIDDEN,
            Self::ApiKeyScopePlanOwnerUnsupported(_) => StatusCode::BAD_REQUEST,
            Self::ApiKeyScopePlanRouteUnresolved(_) | Self::ApiKeyScopePlanStale(_) => {
                StatusCode::CONFLICT
            }
            Self::DurableGrantMissing(_) | Self::DurableGrantMismatch(_) => StatusCode::FORBIDDEN,
            Self::DurableGrantExpired => StatusCode::GONE,
            Self::DurableGrantRevoked => StatusCode::FORBIDDEN,
            Self::DurableGrantContractDrift
            | Self::DurableOperationDuplicate
            | Self::DurableOperationConflict
            | Self::DurableOperationOutcomeUncertain
            | Self::ManagedExecutionPending(_) => StatusCode::CONFLICT,
            Self::DurableGrantQuotaExhausted => StatusCode::TOO_MANY_REQUESTS,
            Self::DeviceCodeNotFound => StatusCode::BAD_REQUEST,
            Self::DeviceCodeExpired => StatusCode::GONE,
            Self::DevicePollSignatureInvalid(_) => StatusCode::FORBIDDEN,
            Self::DeviceUserCodeInvalid => StatusCode::BAD_REQUEST,
            Self::DeviceCodePending => StatusCode::BAD_REQUEST,
            Self::DeviceCodeAlreadyDelivered => StatusCode::GONE,
            Self::DeviceCodeRateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::DeviceCodeLocked => StatusCode::TOO_MANY_REQUESTS,
            Self::DeviceCodeSlowDown => StatusCode::TOO_MANY_REQUESTS,
            Self::AuthDeviceCodeNotFound => StatusCode::NOT_FOUND,
            Self::AuthDeviceCodeExpired => StatusCode::GONE,
            Self::AuthDeviceCodePending => StatusCode::BAD_REQUEST,
            Self::AuthDeviceCodeSlowDown => StatusCode::TOO_MANY_REQUESTS,
            Self::AuthDeviceCodeDenied => StatusCode::FORBIDDEN,
            Self::AuthDeviceCodeAlreadyDelivered => StatusCode::GONE,
            Self::AuthDeviceCodeRateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::AuthDeviceUserCodeInvalid => StatusCode::BAD_REQUEST,
            Self::AgentKeyLoginNotFound => StatusCode::NOT_FOUND,
            Self::LoginCodeInvalid => StatusCode::BAD_REQUEST,
            Self::LoginCodeExpired | Self::LoginCodeRedeemed => StatusCode::GONE,
            Self::LoginCodeCancelled => StatusCode::FORBIDDEN,
            Self::LoginCodeRateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::AgentKeyLoginExpired => StatusCode::GONE,
            Self::AgentKeyLoginPending => StatusCode::BAD_REQUEST,
            Self::AgentKeyLoginSlowDown => StatusCode::TOO_MANY_REQUESTS,
            Self::AgentKeyLoginDenied => StatusCode::FORBIDDEN,
            Self::AgentKeyLoginAlreadyDelivered => StatusCode::GONE,
            Self::AgentKeyLoginRateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::AgentKeyLoginUserCodeInvalid => StatusCode::BAD_REQUEST,
            Self::AgentKeyLoginKeyIneligible => StatusCode::BAD_REQUEST,
            Self::AgentKeyCredentialNotFound => StatusCode::NOT_FOUND,
            Self::ConnectLinkNotFound => StatusCode::NOT_FOUND,
            Self::ConnectLinkExpired => StatusCode::GONE,
            Self::ConnectLinkAlreadyCompleted => StatusCode::CONFLICT,
            Self::ConnectLinkCancelled => StatusCode::GONE,
            Self::ConnectLinkRateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::ConnectLinkCompletionInProgress => StatusCode::CONFLICT,
            Self::TriggerNotFound => StatusCode::NOT_FOUND,
            Self::TriggerSecretInvalid => StatusCode::UNAUTHORIZED,
            Self::TriggerRateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::TriggerPayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::TriggerDeliveryUnsupported => StatusCode::BAD_REQUEST,
            Self::TriggerDeliveryFailed => StatusCode::BAD_GATEWAY,
            Self::TriggerDeliveryRecordNotFound => StatusCode::NOT_FOUND,
            Self::ChannelBotNotFound(_) => StatusCode::NOT_FOUND,
            Self::ChannelBotInactive(_) => StatusCode::BAD_REQUEST,
            Self::ChannelBotLimitReached(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::ChannelWebhookVerificationFailed(_) => StatusCode::UNAUTHORIZED,
            Self::ChannelRelayFailed(_) => StatusCode::BAD_GATEWAY,
            Self::ChannelPlatformError(_) => StatusCode::BAD_GATEWAY,
            Self::ChannelPlatformEditUnsupported => StatusCode::NOT_IMPLEMENTED,
            Self::DeviceChannelReplyNotAllowed => StatusCode::BAD_REQUEST,
            Self::ChannelConversationNotReachable(_) => StatusCode::BAD_REQUEST,
            Self::ChannelMediaUnsupported | Self::CmaJsonContentTypeRequired => {
                StatusCode::UNSUPPORTED_MEDIA_TYPE
            }
            Self::ChannelMediaTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::ChannelMediaFetchFailed(_) => StatusCode::BAD_GATEWAY,
            Self::ChannelAttachmentNotFound => StatusCode::NOT_FOUND,
            Self::ChannelPlatformSendUnsupported => StatusCode::NOT_IMPLEMENTED,
            Self::ChannelConversationNotAddressable => StatusCode::BAD_REQUEST,
            Self::ChannelAgentInitiateNotAllowed => StatusCode::FORBIDDEN,
            Self::OrgCannotAuthenticate => StatusCode::FORBIDDEN,
            Self::OrgQueryTimeout | Self::AdminUsageQueryTimeout => StatusCode::SERVICE_UNAVAILABLE,
            Self::OrgNotFound(_) => StatusCode::NOT_FOUND,
            Self::OrgSlugTaken(_) => StatusCode::CONFLICT,
            Self::OrgMembershipRequired => StatusCode::FORBIDDEN,
            Self::OrgRoleInsufficient(_) => StatusCode::FORBIDDEN,
            Self::OrgInviteInvalid(_) => StatusCode::BAD_REQUEST,
            Self::OrgInviteExpired => StatusCode::GONE,
            Self::OrgApprovalNoAdmin(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::InviteCodeInvalid
            | Self::InviteCodeExhausted
            | Self::InviteCodeDeactivated
            | Self::InviteCodeAlreadyRedeemed => StatusCode::BAD_REQUEST,
            Self::AnonymousIncompatibleService(_) => StatusCode::BAD_REQUEST,
            Self::OraclePoolNotFound(_) => StatusCode::NOT_FOUND,
            Self::OraclePoolSlugTaken(_) => StatusCode::CONFLICT,
            Self::OraclePoolInactive(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::OracleWorkerTokenInvalid => StatusCode::UNAUTHORIZED,
            Self::OracleQueueFull(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::OracleQuotaExceeded(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::OracleTaskNotFound(_) => StatusCode::NOT_FOUND,
            Self::OracleSessionNotFound(_) => StatusCode::NOT_FOUND,
            Self::OracleSessionClosed(_) => StatusCode::CONFLICT,
            Self::OraclePayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::OracleExtractDisabled(_) => StatusCode::FORBIDDEN,
            Self::OracleWorkerNotFound(_) => StatusCode::NOT_FOUND,
            Self::OracleWorkerCapabilityUnsupported(_) => StatusCode::CONFLICT,
            Self::OracleWorkerCommandNotFound(_) => StatusCode::NOT_FOUND,
            Self::OracleWorkerLabelUnavailable(_) => StatusCode::CONFLICT,
            Self::OracleLoginSnapshotNotFound(_) => StatusCode::NOT_FOUND,
            Self::OracleWorkerCredentialRenewalRequired => StatusCode::CONFLICT,
            Self::OraclePoolActiveWork => StatusCode::CONFLICT,
            Self::OracleRetired => StatusCode::GONE,
            Self::ServicePoolInfrastructureUnavailable | Self::ServicePoolCoolingDown => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::ServicePoolDeadlineExceeded { .. } => StatusCode::GATEWAY_TIMEOUT,
            Self::ServicePoolUpstreamEncodingUnsupported => StatusCode::BAD_GATEWAY,
            Self::ServicePoolNotFound(_) => StatusCode::NOT_FOUND,
            Self::ServicePoolSlugTaken(_) => StatusCode::CONFLICT,
            Self::ServicePoolMemberInvalid(_) => StatusCode::BAD_REQUEST,
            Self::ServicePoolNoViableMember(_) | Self::ServicePoolAttemptsExhausted { .. } => {
                StatusCode::BAD_GATEWAY
            }
            Self::InsufficientCredits
            | Self::BillingNotConfigured(_)
            | Self::BillingProviderUnavailable(_)
            | Self::PlanEntitlementRequired(_)
            | Self::WalletSuspended => StatusCode::PAYMENT_REQUIRED,
            Self::WalletPaymentReview | Self::BillingProfileSyncPending => StatusCode::CONFLICT,
            Self::AnonymousIncompatibleBilling(_) => StatusCode::BAD_REQUEST,
            Self::PoolAttemptTransport(PoolAttemptTransportKind::ResolutionUnavailable) => {
                StatusCode::BAD_GATEWAY
            }
            Self::Internal(_) | Self::PoolAttemptTransport(_) | Self::DatabaseError(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }

    pub fn error_code(&self) -> u32 {
        match self {
            Self::BillingRecoveryFailed { source, .. }
            | Self::BillingRecoveryWaiting { source } => source.error_code(),
            Self::MemoryWrite(memory_write::MemoryWriteReason::MemoryStorageError) => 1007,
            Self::SkillRead(reason) => reason.legacy_error().error_code(),
            Self::MemoryWrite(reason) => reason.legacy_error().error_code(),
            Self::OperationScope { source, .. } | Self::RefreshRefused { source, .. } => {
                source.error_code()
            }
            Self::VoiceStartFailed(failure) => failure.source.error_code(),
            Self::InvocationDiagnostic { source, .. } => source.error_code(),
            Self::BadRequest(_)
            | Self::CredentialUnavailable(_)
            | Self::ProviderConnection { .. }
            | Self::CmaJsonContentTypeRequired => 1000,
            Self::RequestBodyTooLarge { .. } => 11700,
            Self::Unauthorized(_) => 1001,
            Self::OAuthAuthorityUnavailable => 12900,
            Self::Forbidden(_)
            | Self::CreditOfferForbidden(_)
            | Self::ForbiddenWithGuidance { .. }
            | Self::AssistantMissingAccess(_) => 1002,
            Self::NotFound(_) => 1003,
            Self::Conflict(_)
            | Self::AssistantActionRefusal(_)
            | Self::CreationConflict(_)
            | Self::CreditOfferConflict(_)
            | Self::SkillsetConflict(_)
            | Self::CmaSandboxSlotOccupied { .. }
            | Self::SkillPublication(_)
            | Self::TriggerOverlapSkip { .. } => 1004,
            Self::AssistantTurnActive => 12100,
            Self::VoiceQueueFull => 12500,
            Self::ApprovalUnsupported => 12502,
            Self::SecurityReadinessUnavailable => 12900,
            Self::VoiceProviderUnavailable => 12501,
            Self::MonitoringUnavailable => 13300,
            Self::MonitoringNotConfigured => 13301,
            Self::DiagnosticNotReady => 13302,
            Self::CrashReportingUnavailable => 13400,
            Self::CrashReportConsentRequired => 13401,
            Self::CreditTransferUnsupported(_) => 13600,
            Self::SavedLoginCreateConflict => 13700,
            Self::SavedLoginCreateUnavailable => 13701,
            Self::OwnershipTransferExpired => 13800,
            Self::SavedLoginCreateRetry => 13702,
            Self::ToolOperationNotPublished => 12700,
            Self::ManagedExecutionPending(_) => 12800,
            Self::ErasurePreparing => 12801,
            // 12101 is already the public upload-retention code.
            Self::AssistantTurnRequired => 12102,
            Self::AssistantModelUnavailable => 12103,
            Self::AssistantModelAuthorityChanged => 12104,
            Self::OrgAgentAccessAuthoringUnavailable => 12105,
            Self::AssistantAttachmentExpired => 12101,
            Self::AttachmentExtractionUnavailable => 12106,
            Self::ServiceConcurrencyLimited => 12600,
            Self::ServerBusy => 12601,
            Self::RateLimited | Self::RateLimitedWithRetry { .. } => 1005,
            Self::Internal(_) | Self::PoolAttemptTransport(_) => 1006,
            Self::DatabaseError(_) => 1007,
            Self::ValidationError(_)
            | Self::ServiceSelectionInvalid { .. }
            | Self::SkillDraftValidation(_) => 1008,
            Self::EmailSignupDisabled => 1009,
            Self::SshNodeKeyMissing(_) => 1011,
            Self::SshHostKeyMismatch(_) => 1012,
            Self::SshNodeExecChannelClosed(_) => 1013,
            Self::SshPrincipalAmbiguous(_) => 1014,
            Self::SshAuthModeUnsupportedForOperation(_) => 1015,
            Self::AuthenticationFailed(_) => 2000,
            Self::TokenExpired => 2001,
            Self::MfaRequired { .. } => 2002,
            Self::MfaStepUpRequired => 2003,
            Self::PkceVerificationFailed => 3000,
            Self::InvalidRedirectUri => 3001,
            Self::InvalidScope(_) => 3002,
            Self::InvalidTarget(_) => 3005,
            Self::InvalidDpopProof(_) => 3006,
            Self::RequiredServiceNotConnected { .. } => 3007,
            Self::RoleNotFound(_) => 4000,
            Self::GroupNotFound(_) => 4001,
            Self::ConsentNotFound => 4002,
            Self::RoleAlreadyAssigned => 4003,
            Self::GroupMembershipExists => 4004,
            Self::SystemRoleProtected(_) => 4005,
            Self::DuplicateSlug(_) => 4006,
            Self::CircularGroupHierarchy => 4007,
            Self::ServiceAccountNotFound(_) => 5000,
            Self::ServiceAccountInactive => 5001,
            Self::SocialAuthFailed(_) => 6000,
            Self::SocialAuthConflict => 6001,
            Self::SocialAuthNoEmail => 6002,
            Self::SocialAuthDeactivated => 6003,
            Self::SocialAuthRegistrationClosed => 6006,
            Self::ConsentRequired { .. } => 3003,
            Self::UnsupportedGrantType(_) => 3004,
            Self::ApprovalRequired { .. } => 7000,
            Self::ApprovalFailed { .. } => 7001,
            Self::ExternalTokenInvalid(_) => 6004,
            Self::ExternalProviderNotConfigured(_) => 6005,
            Self::MachineCapabilityDisabled => 12400,
            Self::MachineNotAllowed => 12401,
            Self::MachinePathOutsideRoots => 12402,
            Self::MachineJobNotFound => 12403,
            Self::MachineConfirmationPending => 12404,
            Self::MachineConfirmationDeclined => 12405,
            Self::MachineComputerUnavailable => 12406,
            Self::MachineLimitExceeded => 12407,
            Self::MachineOwnerInControl => 12408,
            Self::MachineNotIsolated => 12409,
            Self::MachineLoginNotFound => 12410,
            Self::MachineLoginOriginMismatch => 12411,
            Self::MachineLoginWrongField => 12412,
            Self::MachineBrowserUnavailable => 12413,
            Self::MachineDriverRestarting => 12414,
            Self::MachineComputerPermissionMissing => 12415,
            Self::MachineComputerToolUnsupported => 12416,
            Self::MachineDisplayUnavailable => 12417,
            Self::MachineTurnStopped => 12418,
            Self::MachineAuthorityUnsupported => 12419,
            Self::MachinePermissionRevoked => 12420,
            Self::MachineAuthorityStale => 12421,
            Self::MachineAuthorityBusy => 12422,
            Self::MachineFileNotFound => 12423,
            Self::SecureBrowserScreenshotRefused => 12424,
            Self::MachineDesktopLeaseActive { .. } => 12425,
            Self::MachineDesktopInputUncertain(_) => 12426,
            Self::NodeNotFound(_) => 8000,
            Self::NodeOffline(_) => 8001,
            Self::NodeProxyTimeout => 8002,
            Self::NodeRegistrationFailed(_) => 8003,
            Self::NodeCredentialMissing(_) => 8004,
            Self::WsProxyDownstream(_) => 8005,
            Self::ClientDisconnected => 8012,
            Self::NodeHttpSignatureUnsupported => 8013,
            Self::NodeCredentialDestinationMismatch => 8014,
            Self::WorkspaceDestinationsNotActivated => 12300,
            Self::LarkTransferUnavailable => 13500,
            Self::PendingCredentialDecryptFailed(_) => PENDING_CREDENTIAL_DECRYPT_FAILED_CODE,
            Self::PendingCredentialVersionUnsupported(_) => {
                PENDING_CREDENTIAL_VERSION_UNSUPPORTED_CODE
            }
            Self::PendingCredentialCiphertextTooLarge(_) => {
                PENDING_CREDENTIAL_CIPHERTEXT_TOO_LARGE_CODE
            }
            Self::PendingCredentialPubkeyAwaiting(_) => PENDING_CREDENTIAL_PUBKEY_AWAITING_CODE,
            Self::PendingCredentialQueueFull(_) => PENDING_CREDENTIAL_QUEUE_FULL_CODE,
            Self::ApiKeyScopeForbidden(_) | Self::GuestModelRouteRequired => 9000,
            Self::ApiKeyScopeInactive => 9001,
            Self::ApiKeyScopeNotFound(_) => 9002,
            Self::ApiKeyScopePlanNotFound(_) => 9003,
            Self::ApiKeyScopePlanDenied(_) => 9004,
            Self::ApiKeyScopePlanOwnerUnsupported(_) => 9005,
            Self::ApiKeyScopePlanRouteUnresolved(_) => 9006,
            Self::ApiKeyScopePlanStale(_) => 9007,
            Self::DurableGrantMissing(_) => 9008,
            Self::DurableGrantMismatch(_) => 9009,
            Self::DurableGrantExpired => 9010,
            Self::DurableGrantRevoked => 9011,
            Self::DurableGrantContractDrift => 9012,
            Self::DurableGrantQuotaExhausted => 9013,
            Self::DurableOperationDuplicate => 9014,
            Self::DurableOperationConflict => 9015,
            Self::DurableOperationOutcomeUncertain => 9016,
            Self::DeviceCodeNotFound => 9500,
            Self::DeviceCodeExpired => 9501,
            Self::DevicePollSignatureInvalid(_) => 9502,
            Self::DeviceUserCodeInvalid => 9503,
            Self::DeviceCodePending => 9504,
            Self::DeviceCodeAlreadyDelivered => 9505,
            Self::DeviceCodeRateLimited => 9506,
            Self::DeviceCodeLocked => 9507,
            Self::DeviceCodeSlowDown => 9508,
            Self::AuthDeviceCodeNotFound => 11200,
            Self::AuthDeviceCodeExpired => 11201,
            Self::AuthDeviceCodePending => 11202,
            Self::AuthDeviceCodeSlowDown => 11203,
            Self::AuthDeviceCodeDenied => 11204,
            Self::AuthDeviceCodeAlreadyDelivered => 11205,
            Self::AuthDeviceCodeRateLimited => 11206,
            Self::AuthDeviceUserCodeInvalid => 11207,
            Self::AgentKeyLoginNotFound => 11900,
            Self::LoginCodeInvalid => 12000,
            Self::LoginCodeExpired => 12001,
            Self::LoginCodeCancelled => 12002,
            Self::LoginCodeRedeemed => 12003,
            Self::LoginCodeRateLimited => 12004,
            Self::AgentKeyLoginExpired => 11901,
            Self::AgentKeyLoginPending => 11902,
            Self::AgentKeyLoginSlowDown => 11903,
            Self::AgentKeyLoginDenied => 11904,
            Self::AgentKeyLoginAlreadyDelivered => 11905,
            Self::AgentKeyLoginRateLimited => 11906,
            Self::AgentKeyLoginUserCodeInvalid => 11907,
            Self::AgentKeyLoginKeyIneligible => 11908,
            Self::AgentKeyCredentialNotFound => 11909,
            Self::ConnectLinkNotFound => 11300,
            Self::ConnectLinkExpired => 11301,
            Self::ConnectLinkAlreadyCompleted => 11302,
            Self::ConnectLinkCancelled => 11303,
            Self::ConnectLinkRateLimited => 11304,
            Self::ConnectLinkCompletionInProgress => 11305,
            Self::TriggerNotFound => 11600,
            Self::TriggerSecretInvalid => 11601,
            Self::TriggerRateLimited => 11602,
            Self::TriggerPayloadTooLarge => 11603,
            Self::TriggerDeliveryUnsupported => 11604,
            Self::TriggerDeliveryFailed => 11605,
            Self::TriggerDeliveryRecordNotFound => 11606,
            Self::ChannelBotNotFound(_) => 10000,
            Self::ChannelBotInactive(_) => 10001,
            Self::ChannelBotLimitReached(_) => 10002,
            Self::ChannelWebhookVerificationFailed(_) => 10003,
            Self::ChannelRelayFailed(_) => 10004,
            Self::ChannelPlatformError(_) => 10005,
            Self::ChannelPlatformEditUnsupported => 10007,
            Self::DeviceChannelReplyNotAllowed => 10006,
            Self::ChannelConversationNotReachable(_) => 10011,
            Self::ChannelMediaUnsupported => 10012,
            Self::ChannelMediaTooLarge => 10013,
            Self::ChannelMediaFetchFailed(_) => 10014,
            Self::ChannelAttachmentNotFound => 10015,
            Self::ChannelPlatformSendUnsupported => 10010,
            Self::ChannelConversationNotAddressable => 10009,
            Self::ChannelAgentInitiateNotAllowed => 10008,
            Self::OrgCannotAuthenticate => 1403,
            Self::OrgQueryTimeout => 8100,
            Self::AdminUsageQueryTimeout => 12200,
            Self::OrgNotFound(_) => 8101,
            Self::OrgSlugTaken(_) => 8107,
            Self::OrgMembershipRequired => 8102,
            Self::OrgRoleInsufficient(_) => 8103,
            Self::OrgInviteInvalid(_) => 8104,
            Self::OrgInviteExpired => 8105,
            Self::OrgApprovalNoAdmin(_) => 8106,
            Self::InviteCodeInvalid => 8200,
            Self::InviteCodeExhausted => 8201,
            Self::InviteCodeDeactivated => 8202,
            Self::InviteCodeAlreadyRedeemed => 8203,
            Self::AnonymousIncompatibleService(_) => 11100,
            Self::OraclePoolNotFound(_) => 11000,
            Self::OraclePoolSlugTaken(_) => 11001,
            Self::OraclePoolInactive(_) => 11002,
            Self::OracleWorkerTokenInvalid => 11003,
            Self::OracleQueueFull(_) => 11004,
            Self::OracleQuotaExceeded(_) => 11005,
            Self::OracleTaskNotFound(_) => 11006,
            Self::OracleSessionNotFound(_) => 11007,
            Self::OracleSessionClosed(_) => 11008,
            Self::OraclePayloadTooLarge(_) => 11009,
            Self::OracleExtractDisabled(_) => 11010,
            Self::OracleWorkerNotFound(_) => 11011,
            Self::OracleWorkerCapabilityUnsupported(_) => 11012,
            Self::OracleWorkerCommandNotFound(_) => 11013,
            Self::OracleWorkerLabelUnavailable(_) => 11014,
            Self::OracleLoginSnapshotNotFound(_) => 11015,
            Self::OracleWorkerCredentialRenewalRequired => 11016,
            Self::OraclePoolActiveWork => 11017,
            Self::OracleRetired => 11099,
            Self::ServicePoolUpstreamEncodingUnsupported => 11407,
            Self::ServicePoolInfrastructureUnavailable => 11404,
            Self::ServicePoolCoolingDown => 11405,
            Self::ServicePoolDeadlineExceeded { .. } => 11406,
            Self::ServicePoolNotFound(_) => 11400,
            Self::ServicePoolSlugTaken(_) => 11401,
            Self::ServicePoolMemberInvalid(_) => 11402,
            Self::ServicePoolNoViableMember(_) | Self::ServicePoolAttemptsExhausted { .. } => 11403,
            Self::InsufficientCredits => 11300,
            Self::BillingNotConfigured(_) => 11301,
            Self::BillingProviderUnavailable(_) => 11302,
            Self::PlanEntitlementRequired(_) => 11303,
            Self::AnonymousIncompatibleBilling(_) => 11304,
            Self::WalletSuspended => 11307,
            Self::WalletPaymentReview => 11308,
            Self::BillingProfileSyncPending => 11309,
            Self::InvoicePdfUnavailable => 11310,
            Self::GrantCascadeConfirmationRequired(_) => 11500,
        }
    }

    /// RFC 6749 §5.2 OAuth error code for token endpoint responses.
    /// Each variant maps to a standard OAuth error string — no string matching.
    pub fn oauth_error_code(&self) -> &'static str {
        match self {
            Self::BillingRecoveryFailed { source, .. }
            | Self::BillingRecoveryWaiting { source } => source.oauth_error_code(),
            Self::RefreshRefused { source, .. } => source.oauth_error_code(),
            Self::MfaRequired { .. } => "mfa_required",
            Self::MfaStepUpRequired => "mfa_step_up_required",
            Self::OAuthAuthorityUnavailable | Self::ServerBusy => "temporarily_unavailable",
            Self::UnsupportedGrantType(_) => "unsupported_grant_type",
            Self::PkceVerificationFailed | Self::InvalidRedirectUri => "invalid_grant",
            Self::InvalidDpopProof(_) => "invalid_dpop_proof",
            Self::InvalidScope(_) => "invalid_scope",
            Self::InvalidTarget(_) | Self::RequiredServiceNotConnected { .. } => "invalid_target",
            Self::Unauthorized(_)
            | Self::AuthenticationFailed(_)
            | Self::ServiceAccountNotFound(_)
            | Self::ServiceAccountInactive => "invalid_client",
            Self::NotFound(_) => "invalid_grant",
            Self::ConsentRequired { .. } => "consent_required",
            Self::ExternalTokenInvalid(_) => "invalid_grant",
            Self::ExternalProviderNotConfigured(_) => "invalid_request",
            _ => "invalid_request",
        }
    }

    /// HTTP status to use when emitting an RFC 6749 §5.2 error response.
    pub fn oauth_status(&self) -> StatusCode {
        match self {
            Self::BillingRecoveryFailed { source, .. }
            | Self::BillingRecoveryWaiting { source } => source.oauth_status(),
            Self::RefreshRefused { source, .. } => source.oauth_status(),
            Self::OAuthAuthorityUnavailable | Self::ServerBusy => StatusCode::SERVICE_UNAVAILABLE,
            Self::Unauthorized(_)
            | Self::AuthenticationFailed(_)
            | Self::ServiceAccountNotFound(_)
            | Self::ServiceAccountInactive => StatusCode::UNAUTHORIZED,
            Self::Internal(_) | Self::PoolAttemptTransport(_) | Self::DatabaseError(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
            _ => StatusCode::BAD_REQUEST,
        }
    }

    pub fn error_key(&self) -> &str {
        match self {
            Self::BillingRecoveryFailed { source, .. }
            | Self::BillingRecoveryWaiting { source } => source.error_key(),
            Self::SkillRead(reason) => reason.error_key(),
            Self::MemoryWrite(reason) => reason.error_key(),
            Self::OperationScope { source, .. } | Self::RefreshRefused { source, .. } => {
                source.error_key()
            }
            Self::VoiceStartFailed(failure) => failure.source.error_key(),
            Self::InvocationDiagnostic { source, .. } => source.error_key(),
            Self::BadRequest(_)
            | Self::CredentialUnavailable(_)
            | Self::ProviderConnection { .. }
            | Self::CmaJsonContentTypeRequired => "bad_request",
            Self::RequestBodyTooLarge { .. } => "request_body_too_large",
            Self::Unauthorized(_) => "unauthorized",
            Self::OAuthAuthorityUnavailable => "oauth_authority_unavailable",
            Self::Forbidden(_)
            | Self::CreditOfferForbidden(_)
            | Self::ForbiddenWithGuidance { .. } => "forbidden",
            Self::AssistantMissingAccess(_) => "missing_access",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_)
            | Self::AssistantActionRefusal(_)
            | Self::CreationConflict(_)
            | Self::CreditOfferConflict(_)
            | Self::SkillsetConflict(_)
            | Self::CmaSandboxSlotOccupied { .. }
            | Self::SkillPublication(_)
            | Self::TriggerOverlapSkip { .. } => "conflict",
            Self::AssistantTurnActive => "turn_active",
            Self::ErasurePreparing => "erasure_preparing",
            Self::VoiceQueueFull => "voice_queue_full",
            Self::ApprovalUnsupported => "approval_unsupported",
            Self::SecurityReadinessUnavailable => "security_readiness_unavailable",
            Self::VoiceProviderUnavailable => "voice_provider_unavailable",
            Self::MonitoringUnavailable => "monitoring_unavailable",
            Self::MonitoringNotConfigured => "monitoring_not_configured",
            Self::DiagnosticNotReady => "diagnostic_not_ready",
            Self::CrashReportingUnavailable => "crash_reporting_unavailable",
            Self::CrashReportConsentRequired => "crash_report_consent_required",
            Self::CreditTransferUnsupported(_) => "credit_transfer_unsupported",
            Self::SavedLoginCreateConflict => "saved_login_create_conflict",
            Self::SavedLoginCreateUnavailable => "saved_login_create_unavailable",
            Self::OwnershipTransferExpired => "ownership_transfer_expired",
            Self::SavedLoginCreateRetry => "saved_login_create_retry",
            Self::ToolOperationNotPublished => "tool_operation_not_published",
            Self::AssistantTurnRequired => "assistant_turn_required",
            Self::AssistantModelUnavailable => "model_unavailable",
            Self::AssistantModelAuthorityChanged => "model_authority_changed",
            Self::OrgAgentAccessAuthoringUnavailable => "org_agent_access_authoring_unavailable",
            Self::AssistantAttachmentExpired => "attachment_expired",
            Self::AttachmentExtractionUnavailable => "attachment_extraction_unavailable",
            Self::GrantCascadeConfirmationRequired(_) => "grant_cascade_confirmation_required",
            Self::ServiceConcurrencyLimited => "service_concurrency_limited",
            Self::ServerBusy => "server_busy",
            Self::RateLimited | Self::RateLimitedWithRetry { .. } => "rate_limited",
            Self::Internal(_) | Self::PoolAttemptTransport(_) => "internal_error",
            Self::DatabaseError(_) => "database_error",
            Self::ValidationError(_)
            | Self::ServiceSelectionInvalid { .. }
            | Self::SkillDraftValidation(_) => "validation_error",
            Self::EmailSignupDisabled => "email_signup_disabled",
            Self::SshNodeKeyMissing(_) => "ssh_node_key_missing",
            Self::SshHostKeyMismatch(_) => "ssh_host_key_mismatch",
            Self::SshNodeExecChannelClosed(_) => "ssh_node_exec_channel_closed",
            Self::SshPrincipalAmbiguous(_) => "ssh_principal_ambiguous",
            Self::SshAuthModeUnsupportedForOperation(_) => {
                "ssh_auth_mode_unsupported_for_operation"
            }
            Self::AuthenticationFailed(_) => "authentication_failed",
            Self::TokenExpired => "token_expired",
            Self::MfaRequired { .. } => "mfa_required",
            Self::MfaStepUpRequired => "mfa_step_up_required",
            Self::PkceVerificationFailed => "pkce_verification_failed",
            Self::InvalidDpopProof(_) => "invalid_dpop_proof",
            Self::InvalidRedirectUri => "invalid_redirect_uri",
            Self::InvalidScope(_) => "invalid_scope",
            Self::InvalidTarget(_) => "invalid_target",
            Self::RequiredServiceNotConnected { .. } => "required_service_not_connected",
            Self::RoleNotFound(_) => "role_not_found",
            Self::GroupNotFound(_) => "group_not_found",
            Self::ConsentNotFound => "consent_not_found",
            Self::RoleAlreadyAssigned => "role_already_assigned",
            Self::GroupMembershipExists => "group_membership_exists",
            Self::SystemRoleProtected(_) => "system_role_protected",
            Self::DuplicateSlug(_) => "duplicate_slug",
            Self::CircularGroupHierarchy => "circular_group_hierarchy",
            Self::ServiceAccountNotFound(_) => "service_account_not_found",
            Self::ServiceAccountInactive => "service_account_inactive",
            Self::SocialAuthFailed(_) => "social_auth_failed",
            Self::SocialAuthConflict => "social_auth_conflict",
            Self::SocialAuthNoEmail => "social_auth_no_email",
            Self::SocialAuthDeactivated => "social_auth_deactivated",
            Self::SocialAuthRegistrationClosed => "social_auth_registration_closed",
            Self::ConsentRequired { .. } => "consent_required",
            Self::UnsupportedGrantType(_) => "unsupported_grant_type",
            Self::ApprovalRequired { .. } => "approval_required",
            Self::ApprovalFailed { .. } => "approval_failed",
            Self::ExternalTokenInvalid(_) => "external_token_invalid",
            Self::ExternalProviderNotConfigured(_) => "external_provider_not_configured",
            Self::MachineCapabilityDisabled => "machine_capability_disabled",
            Self::MachineNotAllowed => "machine_not_allowed",
            Self::MachinePathOutsideRoots => "machine_path_outside_roots",
            Self::MachineJobNotFound => "machine_job_not_found",
            Self::MachineConfirmationPending => "machine_confirmation_pending",
            Self::MachineConfirmationDeclined => "machine_confirmation_declined",
            Self::MachineComputerUnavailable => "machine_computer_unavailable",
            Self::MachineLimitExceeded => "machine_limit_exceeded",
            Self::MachineOwnerInControl => "owner_in_control",
            Self::MachineNotIsolated => "machine_not_isolated",
            Self::MachineLoginNotFound => "machine_login_not_found",
            Self::MachineLoginOriginMismatch => "machine_login_origin_mismatch",
            Self::MachineLoginWrongField => "machine_login_wrong_field",
            Self::MachineBrowserUnavailable => "machine_browser_unavailable",
            Self::MachineDriverRestarting => "driver_restarting",
            Self::MachineComputerPermissionMissing => "computer_permission_missing",
            Self::MachineComputerToolUnsupported => "computer_tool_not_supported",
            Self::MachineDisplayUnavailable => "display_unavailable",
            Self::MachineTurnStopped => "machine_turn_stopped",
            Self::MachineAuthorityUnsupported => "machine_authority_unsupported",
            Self::MachinePermissionRevoked => "machine_permission_revoked",
            Self::MachineAuthorityStale => "machine_authority_stale",
            Self::MachineAuthorityBusy => "machine_authority_busy",
            Self::MachineFileNotFound => "machine_file_not_found",
            Self::SecureBrowserScreenshotRefused => "secure_browser_screenshot_refused",
            Self::MachineDesktopLeaseActive { .. } => "desktop_control_lease_active",
            Self::MachineDesktopInputUncertain(_) => "input_delivery_uncertain",
            Self::NodeNotFound(_) => "node_not_found",
            Self::NodeOffline(_) => "node_offline",
            Self::NodeProxyTimeout => "node_proxy_timeout",
            Self::NodeRegistrationFailed(_) => "node_registration_failed",
            Self::NodeCredentialMissing(_) => "node_credential_missing",
            Self::NodeHttpSignatureUnsupported => "node_http_signature_unsupported",
            Self::NodeCredentialDestinationMismatch => "node_credential_destination_mismatch",
            Self::WorkspaceDestinationsNotActivated => "workspace_destinations_not_activated",
            Self::LarkTransferUnavailable => "lark_transfer_unavailable",
            Self::WsProxyDownstream(_) => "ws_proxy_downstream",
            Self::ClientDisconnected => "client_disconnected",
            Self::PendingCredentialDecryptFailed(_) => "pending_credential_decrypt_failed",
            Self::PendingCredentialVersionUnsupported(_) => {
                "pending_credential_version_unsupported"
            }
            Self::PendingCredentialCiphertextTooLarge(_) => {
                "pending_credential_ciphertext_too_large"
            }
            Self::PendingCredentialPubkeyAwaiting(_) => "pending_credential_pubkey_awaiting",
            Self::PendingCredentialQueueFull(_) => "pending_credential_queue_full",
            Self::ApiKeyScopeForbidden(_) => "api_key_scope_forbidden",
            Self::GuestModelRouteRequired => "guest_model_route_required",
            Self::ApiKeyScopeInactive => "api_key_scope_inactive",
            Self::ApiKeyScopeNotFound(_) => "api_key_scope_not_found",
            Self::ApiKeyScopePlanNotFound(_) => "api_key_scope_plan_not_found",
            Self::ApiKeyScopePlanDenied(_) => "api_key_scope_plan_denied",
            Self::ApiKeyScopePlanOwnerUnsupported(_) => "api_key_scope_plan_owner_unsupported",
            Self::ApiKeyScopePlanRouteUnresolved(_) => "api_key_scope_plan_route_unresolved",
            Self::ApiKeyScopePlanStale(_) => "api_key_scope_plan_stale",
            Self::DurableGrantMissing(_) => "durable_grant_missing",
            Self::DurableGrantMismatch(_) => "durable_grant_mismatch",
            Self::DurableGrantExpired => "durable_grant_expired",
            Self::DurableGrantRevoked => "durable_grant_revoked",
            Self::DurableGrantContractDrift => "durable_grant_contract_drift",
            Self::DurableGrantQuotaExhausted => "durable_grant_quota_exhausted",
            Self::DurableOperationDuplicate => "durable_operation_duplicate",
            Self::DurableOperationConflict => "durable_operation_conflict",
            Self::DurableOperationOutcomeUncertain => "durable_operation_outcome_uncertain",
            Self::DeviceCodeNotFound => "device_code_not_found",
            Self::DeviceCodeExpired => "device_code_expired",
            Self::DevicePollSignatureInvalid(_) => "device_poll_signature_invalid",
            Self::DeviceUserCodeInvalid => "device_user_code_invalid",
            Self::DeviceCodePending => "device_code_pending",
            Self::DeviceCodeAlreadyDelivered => "device_code_already_delivered",
            Self::DeviceCodeRateLimited => "device_code_rate_limited",
            Self::DeviceCodeLocked => "device_code_locked",
            Self::DeviceCodeSlowDown => "device_code_slow_down",
            Self::AuthDeviceCodeNotFound => "auth_device_code_not_found",
            Self::AuthDeviceCodeExpired => "auth_device_expired_token",
            Self::AuthDeviceCodePending => "auth_device_authorization_pending",
            Self::AuthDeviceCodeSlowDown => "auth_device_slow_down",
            Self::AuthDeviceCodeDenied => "auth_device_access_denied",
            Self::AuthDeviceCodeAlreadyDelivered => "auth_device_already_delivered",
            Self::AuthDeviceCodeRateLimited => "auth_device_rate_limited",
            Self::AuthDeviceUserCodeInvalid => "auth_device_user_code_invalid",
            Self::AgentKeyLoginNotFound => "agent_key_login_not_found",
            Self::LoginCodeInvalid => "login_code_invalid",
            Self::LoginCodeExpired => "login_code_expired",
            Self::LoginCodeCancelled => "login_code_cancelled",
            Self::LoginCodeRedeemed => "login_code_redeemed",
            Self::LoginCodeRateLimited => "login_code_rate_limited",
            Self::AgentKeyLoginExpired => "agent_key_login_expired",
            Self::AgentKeyLoginPending => "agent_key_login_pending",
            Self::AgentKeyLoginSlowDown => "agent_key_login_slow_down",
            Self::AgentKeyLoginDenied => "agent_key_login_denied",
            Self::AgentKeyLoginAlreadyDelivered => "agent_key_login_already_delivered",
            Self::AgentKeyLoginRateLimited => "agent_key_login_rate_limited",
            Self::AgentKeyLoginUserCodeInvalid => "agent_key_login_user_code_invalid",
            Self::AgentKeyLoginKeyIneligible => "agent_key_login_key_ineligible",
            Self::AgentKeyCredentialNotFound => "agent_key_credential_not_found",
            Self::ConnectLinkNotFound => "connect_link_not_found",
            Self::ConnectLinkExpired => "connect_link_expired",
            Self::ConnectLinkAlreadyCompleted => "connect_link_already_completed",
            Self::ConnectLinkCancelled => "connect_link_cancelled",
            Self::ConnectLinkRateLimited => "connect_link_rate_limited",
            Self::ConnectLinkCompletionInProgress => "connect_link_completion_in_progress",
            Self::TriggerNotFound => "trigger_not_found",
            Self::TriggerSecretInvalid => "trigger_secret_invalid",
            Self::TriggerRateLimited => "trigger_rate_limited",
            Self::TriggerPayloadTooLarge => "trigger_payload_too_large",
            Self::TriggerDeliveryUnsupported => "trigger_delivery_unsupported",
            Self::TriggerDeliveryFailed => "trigger_delivery_failed",
            Self::TriggerDeliveryRecordNotFound => "trigger_delivery_record_not_found",
            Self::ChannelBotNotFound(_) => "channel_bot_not_found",
            Self::ChannelBotInactive(_) => "channel_bot_inactive",
            Self::ChannelBotLimitReached(_) => "channel_bot_limit_reached",
            Self::ChannelWebhookVerificationFailed(_) => "channel_webhook_verification_failed",
            Self::ChannelRelayFailed(_) => "channel_relay_failed",
            Self::ChannelPlatformError(_) => "channel_platform_error",
            Self::ChannelPlatformEditUnsupported => "edit_unsupported",
            Self::DeviceChannelReplyNotAllowed => "device_channel_reply_not_allowed",
            Self::ChannelConversationNotReachable(_) => "channel_conversation_not_reachable",
            Self::ChannelMediaUnsupported => "channel_media_unsupported",
            Self::ChannelMediaTooLarge => "channel_media_too_large",
            Self::ChannelMediaFetchFailed(_) => "channel_media_fetch_failed",
            Self::ChannelAttachmentNotFound => "channel_attachment_not_found",
            Self::ChannelPlatformSendUnsupported => "channel_platform_send_unsupported",
            Self::ChannelConversationNotAddressable => "channel_conversation_not_addressable",
            Self::ChannelAgentInitiateNotAllowed => "channel_agent_initiate_not_allowed",
            Self::OrgCannotAuthenticate => "org_cannot_authenticate",
            Self::OrgQueryTimeout => "org_query_timeout",
            Self::AdminUsageQueryTimeout => "admin_usage_query_timeout",
            Self::OrgNotFound(_) => "org_not_found",
            Self::OrgSlugTaken(_) => "org_slug_taken",
            Self::OrgMembershipRequired => "org_membership_required",
            Self::OrgRoleInsufficient(_) => "org_role_insufficient",
            Self::OrgInviteInvalid(_) => "org_invite_invalid",
            Self::OrgInviteExpired => "org_invite_expired",
            Self::OrgApprovalNoAdmin(_) => "org_approval_no_admin",
            Self::InviteCodeInvalid => "invite_code_invalid",
            Self::InviteCodeExhausted => "invite_code_exhausted",
            Self::InviteCodeDeactivated => "invite_code_deactivated",
            Self::InviteCodeAlreadyRedeemed => "invite_code_already_redeemed",
            Self::AnonymousIncompatibleService(_) => "anonymous_incompatible_service",
            Self::OraclePoolNotFound(_) => "oracle_pool_not_found",
            Self::OraclePoolSlugTaken(_) => "oracle_pool_slug_taken",
            Self::OraclePoolInactive(_) => "oracle_pool_inactive",
            Self::OracleWorkerTokenInvalid => "oracle_worker_token_invalid",
            Self::OracleQueueFull(_) => "oracle_queue_full",
            Self::OracleQuotaExceeded(_) => "oracle_quota_exceeded",
            Self::OracleTaskNotFound(_) => "oracle_task_not_found",
            Self::OracleSessionNotFound(_) => "oracle_session_not_found",
            Self::OracleSessionClosed(_) => "oracle_session_closed",
            Self::OraclePayloadTooLarge(_) => "oracle_payload_too_large",
            Self::OracleExtractDisabled(_) => "oracle_extract_disabled",
            Self::OracleWorkerNotFound(_) => "oracle_worker_not_found",
            Self::OracleWorkerCapabilityUnsupported(_) => "oracle_worker_capability_unsupported",
            Self::OracleWorkerCommandNotFound(_) => "oracle_worker_command_not_found",
            Self::OracleWorkerLabelUnavailable(_) => "oracle_worker_label_unavailable",
            Self::OracleLoginSnapshotNotFound(_) => "oracle_login_snapshot_not_found",
            Self::OraclePoolActiveWork => "oracle_pool_active_work",
            Self::OracleRetired => "oracle_retired",
            Self::OracleWorkerCredentialRenewalRequired => {
                "oracle_worker_credential_renewal_required"
            }
            Self::ServicePoolUpstreamEncodingUnsupported => {
                "service_pool_upstream_encoding_unsupported"
            }
            Self::ServicePoolInfrastructureUnavailable => "service_pool_infrastructure_unavailable",
            Self::ServicePoolCoolingDown => "service_pool_cooling_down",
            Self::ServicePoolDeadlineExceeded { .. } => "service_pool_deadline_exceeded",
            Self::ServicePoolNotFound(_) => "service_pool_not_found",
            Self::ServicePoolSlugTaken(_) => "service_pool_slug_taken",
            Self::ServicePoolMemberInvalid(_) => "service_pool_member_invalid",
            Self::ServicePoolNoViableMember(_) | Self::ServicePoolAttemptsExhausted { .. } => {
                "service_pool_no_viable_member"
            }
            Self::InsufficientCredits => "insufficient_credits",
            Self::BillingNotConfigured(_) => "billing_not_configured",
            Self::BillingProviderUnavailable(_) => "billing_provider_unavailable",
            Self::ManagedExecutionPending(_) => "managed_execution_pending",
            Self::PlanEntitlementRequired(_) => "plan_entitlement_required",
            Self::AnonymousIncompatibleBilling(_) => "anonymous_incompatible_billing",
            Self::WalletSuspended => "wallet_suspended",
            Self::WalletPaymentReview => "wallet_payment_review",
            Self::BillingProfileSyncPending => "billing_profile_sync_pending",
            Self::InvoicePdfUnavailable => "invoice_pdf_unavailable",
        }
    }
}

impl AppError {
    pub fn quiet_rate_limit_response(retry_after: u64) -> Response {
        let error = Self::RateLimitedWithRetry { retry_after };
        let mut response = (error.status_code(), axum::Json(error.response_body())).into_response();
        response.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from_str(
                &error
                    .retry_after_seconds()
                    .expect("rate limit delay")
                    .to_string(),
            )
            .expect("bounded numeric retry delay"),
        );
        response
    }

    pub fn retry_after_seconds(&self) -> Option<u64> {
        match self {
            Self::BillingRecoveryFailed { source, .. }
            | Self::BillingRecoveryWaiting { source } => source.retry_after_seconds(),
            Self::InvocationDiagnostic { source, .. } => source.retry_after_seconds(),
            Self::DiagnosticNotReady | Self::RateLimited => Some(1),
            Self::RateLimitedWithRetry { retry_after } => Some((*retry_after).clamp(1, 86400)),
            _ => None,
        }
    }

    /// The same client-safe payload for JSON responses and streaming errors.
    /// User-visible text for HTTP, tool results and streaming transports.
    /// Internal diagnostics stay in protected server logs.
    pub fn public_message(&self) -> String {
        self.response_body().message
    }

    pub fn response_body(&self) -> ErrorResponse {
        if let Self::BillingRecoveryFailed { source, .. }
        | Self::BillingRecoveryWaiting { source } = self
        {
            return source.response_body();
        }
        if let Self::InvocationDiagnostic { source, .. } = self {
            return source.response_body();
        }
        if let Self::SkillRead(reason) = self {
            let mut response = reason.legacy_error().response_body();
            response.details = Some(reason.details());
            return response;
        }
        if let Self::RefreshRefused { source, reason } = self {
            let mut response = source.response_body();
            response.details = Some(serde_json::json!({"reason": reason}));
            return response;
        }
        if let Self::VoiceStartFailed(failure) = self {
            return failure.response();
        }
        let mfa_session_token = match &self {
            AppError::MfaRequired { session_token } => Some(session_token.clone()),
            _ => None,
        };
        let consent_url = match &self {
            AppError::ConsentRequired { consent_url } => Some(consent_url.clone()),
            _ => None,
        };
        let approval_request_id = match &self {
            AppError::ApprovalRequired { request_id } => Some(request_id.clone()),
            AppError::ApprovalFailed { request_id, .. } => Some(request_id.clone()),
            _ => None,
        };
        let approve_url = match &self {
            AppError::ApprovalFailed { approve_url, .. } => Some(approve_url.clone()),
            _ => None,
        };
        let details = match &self {
            AppError::ApprovalFailed {
                reason,
                request_id,
                approve_url,
            } => Some(approval::wait_failure_details(
                reason,
                request_id,
                approve_url,
            )),
            AppError::CmaSandboxSlotOccupied { details, .. } => Some(details.as_ref().clone()),
            AppError::SkillPublication(failure) => Some(serde_json::json!(failure)),
            AppError::CreationConflict(details) => Some(serde_json::json!(details)),
            AppError::CreditOfferConflict(reason) | AppError::CreditOfferForbidden(reason) => {
                Some(serde_json::json!({"reason": reason}))
            }
            AppError::SkillsetConflict(reason) => Some(serde_json::json!({"reason": reason})),
            AppError::MemoryWrite(reason) => {
                Some(serde_json::json!({"reason": reason, "category": reason.category()}))
            }
            AppError::OperationScope {
                reason, revisions, ..
            } => Some(reason.details(*revisions)),
            AppError::ServiceSelectionInvalid { reason, .. } => {
                Some(serde_json::json!({"reason": reason}))
            }
            AppError::SkillDraftValidation(diagnostic) => {
                Some(serde_json::to_value(diagnostic).expect("fixed skill draft diagnostic"))
            }
            AppError::ForbiddenWithGuidance { guidance, .. } => {
                Some(serde_json::to_value(guidance).expect("fixed access denial metadata"))
            }
            AppError::AssistantMissingAccess(value) => Some(value.as_ref().clone()),
            AppError::Unauthorized(_) | AppError::AuthenticationFailed(_) => {
                Some(serde_json::json!({"reason":"authentication_failed"}))
            }
            AppError::TokenExpired => Some(serde_json::json!({"reason":"credential_expired"})),
            AppError::ServicePoolAttemptsExhausted { attempts }
            | AppError::ServicePoolDeadlineExceeded { attempts } => {
                Some(serde_json::json!({ "attempts": attempts }))
            }
            AppError::GrantCascadeConfirmationRequired(payload) => Some(
                serde_json::to_value(payload.as_ref())
                    .expect("grant cascade payload must be serializable"),
            ),
            _ => None,
        };

        ErrorResponse {
            error: self.error_key().to_string(),
            error_code: self.error_code(),
            message: match &self {
                // Never leak internal details to clients
                AppError::Internal(_)
                | AppError::PoolAttemptTransport(_)
                | AppError::DatabaseError(_) => "An internal error occurred".to_string(),
                AppError::MfaRequired { .. } => "MFA verification required".to_string(),
                AppError::AssistantTurnRequired => "This assistant key is only valid while its conversation has a live turn; start or resume the conversation".to_string(),
                AppError::ConsentRequired { .. } => {
                    "Consent required. Complete authorization in browser flow.".to_string()
                }
                AppError::ApprovalRequired { .. } => {
                    "Approval required. Review the pending request in Approval History; configured notifications are attempted."
                        .to_string()
                }
                AppError::ApprovalFailed {
                    reason,
                    approve_url,
                    ..
                } => {
                    format!("Approval failed: {reason}. Review the approval request and its history at {approve_url}")
                }
                AppError::SkillDraftValidation(diagnostic)
                    if diagnostic.rule == "ornn_format_rejected" && diagnostic.ornn_rules.is_empty() =>
                {
                    format!("Skill draft failed validation ({}); details unavailable.", diagnostic.rule)
                }
                Self::ExternalTokenInvalid(_) => "External ID token is invalid".into(),
            Self::DevicePollSignatureInvalid(_) => "Invalid device poll signature".into(),
            Self::ChannelWebhookVerificationFailed(_) => "Webhook verification failed".into(),
            other => other.to_string(),
            },
            session_token: mfa_session_token,
            consent_url,
            request_id: approval_request_id,
            approve_url,
            details,
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if let Self::InvocationDiagnostic { source, handle } = self {
            let mut response = source.into_response();
            handle.decorate(&mut response);
            return response;
        }
        let diagnostic_not_ready = matches!(self, Self::DiagnosticNotReady);
        // Log server errors at error level; client errors at warn level.
        match &self {
            // Startup and pool monitoring log these at their source.
            AppError::VoiceStartFailed(_) | AppError::ServerBusy => {}
            AppError::Internal(msg) => {
                tracing::error!(target: "nyxid_server::errors", error = %msg, "Internal server error")
            }
            AppError::PoolAttemptTransport(kind) => {
                tracing::error!(target: "nyxid_server::errors", ?kind, "Pool attempt transport failure")
            }
            AppError::DatabaseError(err) => {
                tracing::error!(target: "nyxid_server::errors", error = %err, "Database error")
            }
            _ => tracing::warn!(target: "nyxid_server::errors", error = %self, "Client error"),
        }
        let mut response = (self.status_code(), axum::Json(self.response_body())).into_response();
        if self.error_key() == Self::ServiceConcurrencyLimited.error_key()
            || matches!(self, Self::OAuthAuthorityUnavailable | Self::ServerBusy)
        {
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("1"),
            );
        }
        if let Some(retry_after) = self.retry_after_seconds() {
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_str(&retry_after.to_string())
                    .expect("bounded numeric retry delay"),
            );
        }
        if diagnostic_not_ready {
            response.headers_mut().insert(
                axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-store"),
            );
        }
        response
    }
}

/// Convenience type alias for handler return types.
pub type AppResult<T> = Result<T, AppError>;

impl From<crate::models::credits::CreditsError> for AppError {
    fn from(error: crate::models::credits::CreditsError) -> Self {
        Self::Internal(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_recovery_conflicts_use_reserved_codes() {
        for (error, key, code) in [
            (
                AppError::MachineDesktopLeaseActive { retry_after_ms: 1 },
                "desktop_control_lease_active",
                12425,
            ),
            (
                AppError::MachineDesktopInputUncertain(None),
                "input_delivery_uncertain",
                12426,
            ),
        ] {
            assert_eq!(error.status_code(), StatusCode::CONFLICT);
            let body = error.response_body();
            assert_eq!(body.error, key);
            assert_eq!(body.error_code, code);
        }
    }

    #[test]
    fn crypto_operation_public_errors_hide_failure_classes_and_diagnostics() {
        for detail in [
            "bad encoding",
            "bad signature",
            "unknown key",
            "SECRET_KMS_DETAIL",
        ] {
            for (error, expected) in [
                (
                    AppError::ExternalTokenInvalid(detail.into()),
                    "External ID token is invalid",
                ),
                (
                    AppError::DevicePollSignatureInvalid(detail.into()),
                    "Invalid device poll signature",
                ),
                (
                    AppError::ChannelWebhookVerificationFailed(detail.into()),
                    "Webhook verification failed",
                ),
            ] {
                assert_eq!(error.response_body().message, expected);
                assert_eq!(error.public_message(), expected);
                assert!(
                    error.to_string().contains(detail),
                    "protected diagnostic is retained"
                );
            }
        }
    }

    #[test]
    fn invocation_diagnostic_error_preserves_source_and_redacts_handle() {
        let error = AppError::InvocationDiagnostic {
            source: Box::new(AppError::Internal("private transport detail".into())),
            handle: crate::errors::diagnostic::IssuedHandle {
                handle: "nyx_diag_do_not_log".into(),
                expires_in: 60,
            },
        };
        assert_eq!(error.status_code(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            error.error_code(),
            AppError::Internal(String::new()).error_code()
        );
        assert_eq!(error.error_key(), "internal_error");
        assert_eq!(error.response_body().message, "An internal error occurred");
        assert!(!format!("{error:?}").contains("nyx_diag_do_not_log"));
        let source = std::error::Error::source(&error)
            .unwrap()
            .downcast_ref::<Box<AppError>>()
            .expect("diagnostic source retains its declared boxed error type");
        assert!(matches!(
            source.as_ref(),
            AppError::Internal(message) if message == "private transport detail"
        ));
    }

    #[tokio::test]
    async fn invocation_diagnostic_not_ready_uses_standard_error_contract() {
        let response = AppError::DiagnosticNotReady.into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response.headers()["retry-after"], "1");
        assert_eq!(response.headers()["cache-control"], "no-store");
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["error"], "diagnostic_not_ready");
        assert_eq!(body["error_code"], 13302);
    }

    #[tokio::test]
    async fn mfa_step_up_error_preserves_typed_403_with_actionable_message() {
        let response = AppError::MfaStepUpRequired.into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(
            !response
                .headers()
                .contains_key(axum::http::header::SET_COOKIE)
        );
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error_code"], 2003);
        assert_eq!(body["error"], "mfa_step_up_required");
        assert_eq!(
            body["message"],
            "Approving sign-ins on other devices requires MFA. Verify this session with your authenticator, or approve from a device where you signed in with MFA."
        );
    }

    #[test]
    fn rate_refusal_preserves_bounded_retry_after_without_changing_the_error_contract() {
        use axum::response::IntoResponse;
        for (delay, expected) in [(0, "1"), (23, "23"), (u64::MAX, "86400")] {
            let error = super::AppError::RateLimitedWithRetry { retry_after: delay };
            assert_eq!(
                error.error_code(),
                super::AppError::RateLimited.error_code()
            );
            assert_eq!(error.error_key(), "rate_limited");
            let response = error.into_response();
            assert_eq!(response.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(
                response.headers()[axum::http::header::RETRY_AFTER],
                expected
            );
        }
    }
    use super::*;
    use axum::body::to_bytes;
    use serde_json::Value;

    #[tokio::test]
    async fn server_busy_is_retryable_and_distinct_from_security_readiness() {
        let error = AppError::ServerBusy;
        assert_eq!(error.oauth_status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.oauth_error_code(), "temporarily_unavailable");
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()["retry-after"], "1");
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(body["error_code"], 12601);
        assert_eq!(body["error"], "server_busy");
        assert_eq!(body["message"], "The server is busy; retry the request");
    }

    #[tokio::test]
    async fn oauth_authority_unavailability_is_retryable_in_app_and_oauth_responses() {
        let error = AppError::OAuthAuthorityUnavailable;
        assert_eq!(error.error_code(), 12900);
        assert_eq!(error.error_key(), "oauth_authority_unavailable");
        assert_eq!(error.oauth_status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.oauth_error_code(), "temporarily_unavailable");
        assert!(!error.to_string().contains("authorize again"));
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers().get("retry-after").unwrap(), "1");
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(body["error_code"], 12900);
        assert_eq!(body["error"], "oauth_authority_unavailable");
    }

    #[test]
    fn assistant_missing_access_is_forbidden_class_with_contextual_details() {
        let value = serde_json::json!({"error": "missing_access", "scope": "service",
            "target": "GitHub", "request_created": false, "grants_path": "/assistant?agent=a"});
        let error = AppError::AssistantMissingAccess(Box::new(value.clone()));
        assert!(error.is_forbidden());
        assert_eq!(error.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(error.error_code(), 1002);
        assert_eq!(error.error_key(), "missing_access");
        assert!(!error.to_string().contains("NyxBot"));
        assert!(!error.to_string().contains("GitHub"));
        let body = error.response_body();
        assert_eq!(body.error, "missing_access");
        assert_eq!(body.error_code, 1002);
        assert_eq!(body.details, Some(value));
    }

    #[test]
    fn generic_forbidden_classification_includes_guidance_only() {
        for error in [
            AppError::Forbidden("Denied".into()),
            AppError::unsupported_credential("Denied", access_denial::CredentialType::ApiKey),
            AppError::insufficient_scope("Denied"),
        ] {
            assert!(error.is_forbidden());
            assert_eq!(error.status_code(), StatusCode::FORBIDDEN);
            assert_eq!(error.error_code(), 1002);
            assert_eq!(error.error_key(), "forbidden");
            assert_eq!(error.to_string(), "Forbidden: Denied");
        }
        for error in [
            AppError::Unauthorized("Invalid".into()),
            AppError::NotFound("Missing".into()),
            AppError::ApiKeyScopeForbidden("Specialized".into()),
        ] {
            assert!(!error.is_forbidden());
        }
    }

    #[test]
    fn only_empty_ornn_verdict_reports_unavailable_details() {
        let local = AppError::SkillDraftValidation(Box::new(
            skill_draft::SkillDraftValidation::size("package", "bytes", 10, 11),
        ));
        assert_eq!(
            local.response_body().message,
            "Skill draft failed validation (too_large)"
        );
        for rule in [
            "credential_shape",
            "required",
            "unsafe_path",
            "scope_required",
        ] {
            let local: AppError = skill_draft::SkillDraftValidation::at(rule, "draft")
                .on_line(3)
                .into();
            let response = local.response_body();
            assert_eq!(response.message, local.to_string());
            assert_eq!(response.details.unwrap()["line"], 3);
        }
        let detailed: AppError =
            skill_draft::SkillDraftValidation::ornn_rejected(["no-readme-md"]).into();
        assert_eq!(detailed.response_body().message, detailed.to_string());
        let local: AppError =
            skill_draft::SkillDraftValidation::at("ornn_validation_failed", "draft")
                .on_line(2)
                .into();
        assert_eq!(local.response_body().message, local.to_string());
        let ornn = skill_draft::SkillDraftValidation::ornn_rejected([]);
        let ornn = AppError::SkillDraftValidation(Box::new(ornn));
        assert_eq!(
            ornn.response_body().message,
            "Skill draft failed validation (ornn_format_rejected); details unavailable."
        );
    }

    #[tokio::test]
    async fn request_body_too_large_has_structured_413_contract() {
        let response = AppError::RequestBodyTooLarge {
            max_bytes: 2048,
            context: "Proxy".to_string(),
        }
        .into_response();

        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["error"], "request_body_too_large");
        assert_eq!(payload["error_code"], 11700);
        assert!(payload["message"].as_str().unwrap().contains("2048 bytes"));
    }

    #[tokio::test]
    async fn provider_connection_failures_keep_the_bad_request_contract() {
        use ProviderConnectionFailure::*;
        for reason in [Missing, Ended, Temporary, Unknown] {
            let error = AppError::from(reason);
            let named = AppError::ProviderConnection {
                reason,
                provider: Some("Example".into()),
            };
            assert!(named.public_message().contains("'Example'"));
            assert_eq!(named.status_code(), error.status_code());
            assert_eq!(named.error_key(), error.error_key());
            assert_eq!(named.error_code(), error.error_code());
            assert_eq!(
                named.counts_for_refusal_throttle(),
                error.counts_for_refusal_throttle()
            );
            assert_eq!(
                error.counts_for_refusal_throttle(),
                matches!(reason, Missing | Ended)
            );
            assert_eq!(error.oauth_error_code(), "invalid_request");
            let response = error.into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let payload: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(payload["error_code"], 1000);
            assert_eq!(payload["error"], "bad_request");
            assert_eq!(payload["message"], reason.to_string());
            assert!(payload.get("details").is_none());
        }
    }

    #[tokio::test]
    async fn credential_unavailable_preserves_bad_request_wire_contract() {
        let error = AppError::CredentialUnavailable("API key is failed".into());
        assert_eq!(error.oauth_error_code(), "invalid_request");
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let payload: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        let previous =
            serde_json::to_value(AppError::BadRequest("API key is failed".into()).response_body())
                .unwrap();
        assert_eq!(payload, previous);
        assert_eq!(payload["error_code"], 1000);
        assert_eq!(payload["error"], "bad_request");
        assert_eq!(payload["message"], "Bad request: API key is failed");
    }

    /// The retirement answer is a contract with callers that still have the
    /// old routes or tools wired in: 410 Gone, a stable key, and a message
    /// that says the feature is gone for good so nobody retries.
    #[tokio::test]
    async fn oracle_retired_is_a_permanent_410() {
        let response = AppError::OracleRetired.into_response();
        assert_eq!(response.status(), StatusCode::GONE);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["error"], "oracle_retired");
        assert_eq!(payload["error_code"], 11099);
        let message = payload["message"].as_str().unwrap();
        assert!(message.contains("permanently deprecated"), "{message}");
        assert!(message.contains("Do not retry"), "{message}");
    }

    #[test]
    fn status_codes() {
        assert_eq!(
            AppError::BadRequest("x".into()).status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::Unauthorized("x".into()).status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AppError::Forbidden("x".into()).status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::NotFound("x".into()).status_code(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::Conflict("x".into()).status_code(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            AppError::RateLimited.status_code(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            AppError::Internal("x".into()).status_code(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            AppError::ValidationError("x".into()).status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::AuthenticationFailed("x".into()).status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AppError::TokenExpired.status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AppError::MfaRequired {
                session_token: "tok".into()
            }
            .status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::PkceVerificationFailed.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::InvalidRedirectUri.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::InvalidScope("x".into()).status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::RoleNotFound("x".into()).status_code(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::GroupNotFound("x".into()).status_code(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::ConsentNotFound.status_code(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::RoleAlreadyAssigned.status_code(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            AppError::GroupMembershipExists.status_code(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            AppError::SystemRoleProtected("x".into()).status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::DuplicateSlug("x".into()).status_code(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            AppError::CircularGroupHierarchy.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::ServiceAccountNotFound("x".into()).status_code(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::ServiceAccountInactive.status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::SocialAuthFailed("x".into()).status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::SocialAuthConflict.status_code(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            AppError::SocialAuthNoEmail.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::SocialAuthDeactivated.status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::SocialAuthRegistrationClosed.status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::UnsupportedGrantType("x".into()).status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::ApprovalRequired {
                request_id: "x".into()
            }
            .status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::ApprovalFailed {
                request_id: "x".into(),
                approve_url: "https://example.com/approvals".into(),
                reason: "rejected".into(),
            }
            .status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::ExternalTokenInvalid("x".into()).status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::ExternalProviderNotConfigured("x".into()).status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::NodeNotFound("x".into()).status_code(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::NodeOffline("x".into()).status_code(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            AppError::NodeProxyTimeout.status_code(),
            StatusCode::GATEWAY_TIMEOUT
        );
        assert_eq!(
            AppError::NodeRegistrationFailed("x".into()).status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::NodeCredentialMissing("x".into()).status_code(),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            AppError::WsProxyDownstream("x".into()).status_code(),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            AppError::ApiKeyScopeForbidden("x".into()).status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::ApiKeyScopeInactive.status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::ApiKeyScopeNotFound("x".into()).status_code(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::DeviceCodeNotFound.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(AppError::DeviceCodeExpired.status_code(), StatusCode::GONE);
        assert_eq!(
            AppError::DevicePollSignatureInvalid("x".into()).status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::DeviceUserCodeInvalid.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::DeviceCodePending.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::DeviceCodeAlreadyDelivered.status_code(),
            StatusCode::GONE
        );
        assert_eq!(
            AppError::DeviceCodeRateLimited.status_code(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            AppError::DeviceCodeLocked.status_code(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            AppError::DeviceCodeSlowDown.status_code(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            AppError::ChannelBotNotFound("x".into()).status_code(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::ChannelBotInactive("x".into()).status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::ChannelBotLimitReached("x".into()).status_code(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            AppError::ChannelWebhookVerificationFailed("x".into()).status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AppError::ChannelRelayFailed("x".into()).status_code(),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            AppError::ChannelPlatformError("x".into()).status_code(),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            AppError::InviteCodeInvalid.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::InviteCodeExhausted.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::InviteCodeDeactivated.status_code(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            AppError::InviteCodeAlreadyRedeemed.status_code(),
            StatusCode::BAD_REQUEST
        );
    }

    /// A client hanging up mid-request is not a server fault. If this ever
    /// reports 5xx again, every cancelled proxy request inflates the error rate.
    #[test]
    fn client_disconnect_is_not_a_server_error() {
        let status = AppError::ClientDisconnected.status_code();
        assert_eq!(status.as_u16(), 499);
        assert!(!status.is_server_error());
        assert_eq!(AppError::ClientDisconnected.error_code(), 8012);
    }

    #[test]
    fn connect_link_completion_in_progress_contract() {
        let error = AppError::ConnectLinkCompletionInProgress;
        assert_eq!(error.status_code(), StatusCode::CONFLICT);
        assert_eq!(error.error_code(), 11305);
        assert_eq!(error.error_key(), "connect_link_completion_in_progress");
    }

    #[test]
    fn managed_execution_pending_is_a_conflict_with_a_stable_status_reference() {
        let id = uuid::Uuid::new_v4().to_string();
        let error = AppError::ManagedExecutionPending(id.clone());
        assert_eq!(error.status_code(), StatusCode::CONFLICT);
        assert_eq!(error.error_code(), 12800);
        assert_eq!(error.error_key(), "managed_execution_pending");
        assert!(error.response_body().message.contains(&id));
        assert!(error.response_body().message.contains("do not retry"));
    }

    #[test]
    fn assistant_model_unavailable_contract() {
        let error = AppError::AssistantModelUnavailable;
        assert_eq!(error.status_code(), StatusCode::BAD_REQUEST);
        assert_eq!(error.error_code(), 12103);
        assert_eq!(error.error_key(), "model_unavailable");
        assert!(error.response_body().message.contains("model selector"));
    }

    #[test]
    fn assistant_turn_required_contract() {
        let error = AppError::AssistantTurnRequired;
        assert_eq!(error.status_code(), StatusCode::CONFLICT);
        assert_eq!(error.error_code(), 12102);
        assert_eq!(error.error_key(), "assistant_turn_required");
        assert!(error.response_body().message.len() < 2_000);
    }

    #[test]
    fn error_codes_unique() {
        let codes = vec![
            AppError::CreditTransferUnsupported("".into()).error_code(),
            AppError::MonitoringUnavailable.error_code(),
            AppError::MonitoringNotConfigured.error_code(),
            AppError::DiagnosticNotReady.error_code(),
            AppError::ManagedExecutionPending("".into()).error_code(),
            AppError::ErasurePreparing.error_code(),
            AppError::AssistantTurnActive.error_code(),
            AppError::AssistantTurnRequired.error_code(),
            AppError::AssistantModelUnavailable.error_code(),
            AppError::AssistantModelAuthorityChanged.error_code(),
            AppError::AdminUsageQueryTimeout.error_code(),
            AppError::WorkspaceDestinationsNotActivated.error_code(),
            AppError::NodeHttpSignatureUnsupported.error_code(),
            AppError::BadRequest("".into()).error_code(),
            AppError::RequestBodyTooLarge {
                max_bytes: 0,
                context: String::new(),
            }
            .error_code(),
            AppError::Unauthorized("".into()).error_code(),
            AppError::OAuthAuthorityUnavailable.error_code(),
            AppError::Forbidden("".into()).error_code(),
            AppError::NotFound("".into()).error_code(),
            AppError::Conflict("".into()).error_code(),
            AppError::RateLimited.error_code(),
            AppError::Internal("".into()).error_code(),
            AppError::ValidationError("".into()).error_code(),
            AppError::EmailSignupDisabled.error_code(),
            AppError::AuthenticationFailed("".into()).error_code(),
            AppError::TokenExpired.error_code(),
            AppError::MfaRequired {
                session_token: "".into(),
            }
            .error_code(),
            AppError::PkceVerificationFailed.error_code(),
            AppError::InvalidRedirectUri.error_code(),
            AppError::InvalidScope("".into()).error_code(),
            AppError::RoleNotFound("".into()).error_code(),
            AppError::GroupNotFound("".into()).error_code(),
            AppError::ConsentNotFound.error_code(),
            AppError::RoleAlreadyAssigned.error_code(),
            AppError::GroupMembershipExists.error_code(),
            AppError::SystemRoleProtected("".into()).error_code(),
            AppError::DuplicateSlug("".into()).error_code(),
            AppError::CircularGroupHierarchy.error_code(),
            AppError::ServiceAccountNotFound("".into()).error_code(),
            AppError::ServiceAccountInactive.error_code(),
            AppError::SocialAuthFailed("".into()).error_code(),
            AppError::SocialAuthConflict.error_code(),
            AppError::SocialAuthNoEmail.error_code(),
            AppError::SocialAuthDeactivated.error_code(),
            AppError::SocialAuthRegistrationClosed.error_code(),
            AppError::UnsupportedGrantType("".into()).error_code(),
            AppError::ApprovalRequired {
                request_id: "".into(),
            }
            .error_code(),
            AppError::ApprovalFailed {
                request_id: "".into(),
                approve_url: "".into(),
                reason: "".into(),
            }
            .error_code(),
            AppError::ExternalTokenInvalid("".into()).error_code(),
            AppError::ExternalProviderNotConfigured("".into()).error_code(),
            AppError::NodeNotFound("".into()).error_code(),
            AppError::NodeOffline("".into()).error_code(),
            AppError::NodeProxyTimeout.error_code(),
            AppError::NodeRegistrationFailed("".into()).error_code(),
            AppError::NodeCredentialMissing("".into()).error_code(),
            AppError::WsProxyDownstream("".into()).error_code(),
            AppError::ClientDisconnected.error_code(),
            AppError::PendingCredentialDecryptFailed("".into()).error_code(),
            AppError::PendingCredentialVersionUnsupported("".into()).error_code(),
            AppError::PendingCredentialCiphertextTooLarge(0).error_code(),
            AppError::PendingCredentialPubkeyAwaiting("".into()).error_code(),
            AppError::PendingCredentialQueueFull("".into()).error_code(),
            AppError::ApiKeyScopeForbidden("".into()).error_code(),
            AppError::ApiKeyScopeInactive.error_code(),
            AppError::ApiKeyScopeNotFound("".into()).error_code(),
            AppError::ApiKeyScopePlanNotFound("".into()).error_code(),
            AppError::ApiKeyScopePlanDenied("".into()).error_code(),
            AppError::ApiKeyScopePlanOwnerUnsupported("".into()).error_code(),
            AppError::ApiKeyScopePlanRouteUnresolved("".into()).error_code(),
            AppError::ApiKeyScopePlanStale("".into()).error_code(),
            AppError::DeviceCodeNotFound.error_code(),
            AppError::DeviceCodeExpired.error_code(),
            AppError::DevicePollSignatureInvalid("".into()).error_code(),
            AppError::DeviceUserCodeInvalid.error_code(),
            AppError::DeviceCodePending.error_code(),
            AppError::DeviceCodeAlreadyDelivered.error_code(),
            AppError::DeviceCodeRateLimited.error_code(),
            AppError::DeviceCodeLocked.error_code(),
            AppError::DeviceCodeSlowDown.error_code(),
            AppError::AuthDeviceCodeNotFound.error_code(),
            AppError::AuthDeviceCodeExpired.error_code(),
            AppError::AuthDeviceCodePending.error_code(),
            AppError::AuthDeviceCodeSlowDown.error_code(),
            AppError::AuthDeviceCodeDenied.error_code(),
            AppError::AuthDeviceCodeAlreadyDelivered.error_code(),
            AppError::AuthDeviceCodeRateLimited.error_code(),
            AppError::AuthDeviceUserCodeInvalid.error_code(),
            AppError::ConnectLinkNotFound.error_code(),
            AppError::ConnectLinkExpired.error_code(),
            AppError::ConnectLinkAlreadyCompleted.error_code(),
            AppError::ConnectLinkCancelled.error_code(),
            AppError::ConnectLinkRateLimited.error_code(),
            AppError::ConnectLinkCompletionInProgress.error_code(),
            AppError::TriggerNotFound.error_code(),
            AppError::TriggerSecretInvalid.error_code(),
            AppError::TriggerRateLimited.error_code(),
            AppError::TriggerPayloadTooLarge.error_code(),
            AppError::TriggerDeliveryUnsupported.error_code(),
            AppError::TriggerDeliveryFailed.error_code(),
            AppError::TriggerDeliveryRecordNotFound.error_code(),
            AppError::ChannelBotNotFound("".into()).error_code(),
            AppError::ChannelBotInactive("".into()).error_code(),
            AppError::ChannelBotLimitReached("".into()).error_code(),
            AppError::ChannelWebhookVerificationFailed("".into()).error_code(),
            AppError::ChannelRelayFailed("".into()).error_code(),
            AppError::ChannelPlatformError("".into()).error_code(),
            AppError::InviteCodeInvalid.error_code(),
            AppError::InviteCodeExhausted.error_code(),
            AppError::InviteCodeDeactivated.error_code(),
            AppError::InviteCodeAlreadyRedeemed.error_code(),
            AppError::OraclePoolNotFound("".into()).error_code(),
            AppError::OraclePoolSlugTaken("".into()).error_code(),
            AppError::OraclePoolInactive("".into()).error_code(),
            AppError::OracleWorkerTokenInvalid.error_code(),
            AppError::OracleQueueFull("".into()).error_code(),
            AppError::OracleQuotaExceeded("".into()).error_code(),
            AppError::OracleTaskNotFound("".into()).error_code(),
            AppError::OracleSessionNotFound("".into()).error_code(),
            AppError::OracleSessionClosed("".into()).error_code(),
            AppError::OraclePayloadTooLarge("".into()).error_code(),
            AppError::OracleExtractDisabled("".into()).error_code(),
            AppError::OracleWorkerNotFound("".into()).error_code(),
            AppError::OracleWorkerCapabilityUnsupported("".into()).error_code(),
            AppError::OracleWorkerCommandNotFound("".into()).error_code(),
            AppError::OracleWorkerLabelUnavailable("".into()).error_code(),
            AppError::OracleLoginSnapshotNotFound("".into()).error_code(),
            AppError::OracleWorkerCredentialRenewalRequired.error_code(),
            AppError::OracleRetired.error_code(),
            AppError::GrantCascadeConfirmationRequired(Box::new(GrantCascadePayload {
                provider_slug: "github".into(),
                provider_name: "GitHub".into(),
                revokes_grant: true,
                siblings: vec![],
                unaffected_other_app: vec![],
                token_scope_available: true,
            }))
            .error_code(),
        ];
        let unique: std::collections::HashSet<u32> = codes.iter().copied().collect();
        assert_eq!(
            codes.len(),
            unique.len(),
            "All error codes should be unique"
        );
    }

    #[test]
    fn error_keys() {
        assert_eq!(AppError::BadRequest("".into()).error_key(), "bad_request");
        assert_eq!(
            AppError::Unauthorized("".into()).error_key(),
            "unauthorized"
        );
        assert_eq!(AppError::Forbidden("".into()).error_key(), "forbidden");
        assert_eq!(
            AppError::AssistantMissingAccess(Box::new(
                serde_json::json!({"error": "missing_access"})
            ))
            .error_key(),
            "missing_access"
        );
        assert_eq!(AppError::NotFound("".into()).error_key(), "not_found");
        assert_eq!(AppError::Conflict("".into()).error_key(), "conflict");
        assert_eq!(AppError::RateLimited.error_key(), "rate_limited");
        assert_eq!(AppError::Internal("".into()).error_key(), "internal_error");
        assert_eq!(
            AppError::ClientDisconnected.error_key(),
            "client_disconnected"
        );
        assert_eq!(
            AppError::ValidationError("".into()).error_key(),
            "validation_error"
        );
        assert_eq!(
            AppError::EmailSignupDisabled.error_key(),
            "email_signup_disabled"
        );
        assert_eq!(AppError::EmailSignupDisabled.error_code(), 1009);
        assert_eq!(
            AppError::EmailSignupDisabled.status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::AuthenticationFailed("".into()).error_key(),
            "authentication_failed"
        );
        assert_eq!(AppError::TokenExpired.error_key(), "token_expired");
        assert_eq!(
            AppError::MfaRequired {
                session_token: "".into()
            }
            .error_key(),
            "mfa_required"
        );
        assert_eq!(
            AppError::PkceVerificationFailed.error_key(),
            "pkce_verification_failed"
        );
        assert_eq!(
            AppError::InvalidRedirectUri.error_key(),
            "invalid_redirect_uri"
        );
        assert_eq!(
            AppError::InvalidScope("".into()).error_key(),
            "invalid_scope"
        );
        assert_eq!(
            AppError::RoleNotFound("".into()).error_key(),
            "role_not_found"
        );
        assert_eq!(
            AppError::GroupNotFound("".into()).error_key(),
            "group_not_found"
        );
        assert_eq!(AppError::ConsentNotFound.error_key(), "consent_not_found");
        assert_eq!(
            AppError::RoleAlreadyAssigned.error_key(),
            "role_already_assigned"
        );
        assert_eq!(
            AppError::GroupMembershipExists.error_key(),
            "group_membership_exists"
        );
        assert_eq!(
            AppError::SystemRoleProtected("".into()).error_key(),
            "system_role_protected"
        );
        assert_eq!(
            AppError::DuplicateSlug("".into()).error_key(),
            "duplicate_slug"
        );
        assert_eq!(
            AppError::CircularGroupHierarchy.error_key(),
            "circular_group_hierarchy"
        );
        assert_eq!(
            AppError::ServiceAccountNotFound("".into()).error_key(),
            "service_account_not_found"
        );
        assert_eq!(
            AppError::ServiceAccountInactive.error_key(),
            "service_account_inactive"
        );
        assert_eq!(
            AppError::SocialAuthFailed("".into()).error_key(),
            "social_auth_failed"
        );
        assert_eq!(
            AppError::SocialAuthConflict.error_key(),
            "social_auth_conflict"
        );
        assert_eq!(
            AppError::SocialAuthNoEmail.error_key(),
            "social_auth_no_email"
        );
        assert_eq!(
            AppError::SocialAuthDeactivated.error_key(),
            "social_auth_deactivated"
        );
        assert_eq!(
            AppError::SocialAuthRegistrationClosed.error_key(),
            "social_auth_registration_closed"
        );
        assert_eq!(
            AppError::UnsupportedGrantType("".into()).error_key(),
            "unsupported_grant_type"
        );
        assert_eq!(
            AppError::ApprovalRequired {
                request_id: "".into()
            }
            .error_key(),
            "approval_required"
        );
        assert_eq!(
            AppError::ApprovalFailed {
                request_id: "".into(),
                approve_url: "".into(),
                reason: "".into(),
            }
            .error_key(),
            "approval_failed"
        );
        assert_eq!(
            AppError::ExternalTokenInvalid("".into()).error_key(),
            "external_token_invalid"
        );
        assert_eq!(
            AppError::ExternalProviderNotConfigured("".into()).error_key(),
            "external_provider_not_configured"
        );
        assert_eq!(
            AppError::NodeNotFound("".into()).error_key(),
            "node_not_found"
        );
        assert_eq!(AppError::NodeOffline("".into()).error_key(), "node_offline");
        assert_eq!(AppError::NodeProxyTimeout.error_key(), "node_proxy_timeout");
        assert_eq!(
            AppError::NodeRegistrationFailed("".into()).error_key(),
            "node_registration_failed"
        );
        assert_eq!(
            AppError::NodeCredentialMissing("".into()).error_key(),
            "node_credential_missing"
        );
        assert_eq!(
            AppError::NodeCredentialMissing("".into()).error_code(),
            8004
        );
        assert_eq!(
            AppError::WsProxyDownstream("".into()).error_key(),
            "ws_proxy_downstream"
        );
        assert_eq!(AppError::WsProxyDownstream("".into()).error_code(), 8005);
        assert_eq!(
            AppError::ApiKeyScopeForbidden("".into()).error_key(),
            "api_key_scope_forbidden"
        );
        assert_eq!(
            AppError::ApiKeyScopeInactive.error_key(),
            "api_key_scope_inactive"
        );
        assert_eq!(
            AppError::ApiKeyScopeNotFound("".into()).error_key(),
            "api_key_scope_not_found"
        );
        assert_eq!(AppError::ApiKeyScopeForbidden("".into()).error_code(), 9000);
        assert_eq!(AppError::ApiKeyScopeInactive.error_code(), 9001);
        assert_eq!(AppError::ApiKeyScopeNotFound("".into()).error_code(), 9002);
        assert_eq!(
            AppError::DeviceCodeNotFound.error_key(),
            "device_code_not_found"
        );
        assert_eq!(AppError::DeviceCodeNotFound.error_code(), 9500);
        assert_eq!(
            AppError::DeviceCodeExpired.error_key(),
            "device_code_expired"
        );
        assert_eq!(AppError::DeviceCodeExpired.error_code(), 9501);
        assert_eq!(
            AppError::DevicePollSignatureInvalid("".into()).error_key(),
            "device_poll_signature_invalid"
        );
        assert_eq!(
            AppError::DevicePollSignatureInvalid("".into()).error_code(),
            9502
        );
        assert_eq!(
            AppError::DeviceUserCodeInvalid.error_key(),
            "device_user_code_invalid"
        );
        assert_eq!(AppError::DeviceUserCodeInvalid.error_code(), 9503);
        assert_eq!(
            AppError::DeviceCodePending.error_key(),
            "device_code_pending"
        );
        assert_eq!(AppError::DeviceCodePending.error_code(), 9504);
        assert_eq!(
            AppError::DeviceCodeAlreadyDelivered.error_key(),
            "device_code_already_delivered"
        );
        assert_eq!(AppError::DeviceCodeAlreadyDelivered.error_code(), 9505);
        assert_eq!(
            AppError::DeviceCodeRateLimited.error_key(),
            "device_code_rate_limited"
        );
        assert_eq!(AppError::DeviceCodeRateLimited.error_code(), 9506);
        assert_eq!(AppError::DeviceCodeLocked.error_key(), "device_code_locked");
        assert_eq!(AppError::DeviceCodeLocked.error_code(), 9507);
        assert_eq!(
            AppError::DeviceCodeSlowDown.error_key(),
            "device_code_slow_down"
        );
        assert_eq!(AppError::DeviceCodeSlowDown.error_code(), 9508);
        assert_eq!(
            AppError::ChannelBotNotFound("".into()).error_key(),
            "channel_bot_not_found"
        );
        assert_eq!(
            AppError::ChannelBotInactive("".into()).error_key(),
            "channel_bot_inactive"
        );
        assert_eq!(
            AppError::ChannelBotLimitReached("".into()).error_key(),
            "channel_bot_limit_reached"
        );
        assert_eq!(
            AppError::ChannelWebhookVerificationFailed("".into()).error_key(),
            "channel_webhook_verification_failed"
        );
        assert_eq!(
            AppError::ChannelRelayFailed("".into()).error_key(),
            "channel_relay_failed"
        );
        assert_eq!(
            AppError::ChannelPlatformError("".into()).error_key(),
            "channel_platform_error"
        );
        assert_eq!(
            AppError::InviteCodeInvalid.error_key(),
            "invite_code_invalid"
        );
        assert_eq!(AppError::InviteCodeInvalid.error_code(), 8200);
        assert_eq!(
            AppError::InviteCodeExhausted.error_key(),
            "invite_code_exhausted"
        );
        assert_eq!(AppError::InviteCodeExhausted.error_code(), 8201);
        assert_eq!(
            AppError::InviteCodeDeactivated.error_key(),
            "invite_code_deactivated"
        );
        assert_eq!(AppError::InviteCodeDeactivated.error_code(), 8202);
        assert_eq!(
            format!("{}", AppError::InviteCodeInvalid),
            "Invalid invite code"
        );
        assert_eq!(
            format!("{}", AppError::InviteCodeExhausted),
            "Invite code has been used up"
        );
        assert_eq!(
            format!("{}", AppError::InviteCodeDeactivated),
            "Invite code has been deactivated"
        );
        assert_eq!(
            AppError::InviteCodeAlreadyRedeemed.error_key(),
            "invite_code_already_redeemed"
        );
        assert_eq!(AppError::InviteCodeAlreadyRedeemed.error_code(), 8203);
        assert_eq!(
            format!("{}", AppError::InviteCodeAlreadyRedeemed),
            "Invite code has already been redeemed"
        );
    }

    #[test]
    fn oracle_error_block() {
        // Oracle relay errors occupy the 11000-11099 block.
        assert_eq!(AppError::OraclePoolNotFound("".into()).error_code(), 11000);
        assert_eq!(AppError::OraclePoolSlugTaken("".into()).error_code(), 11001);
        assert_eq!(AppError::OraclePoolInactive("".into()).error_code(), 11002);
        assert_eq!(AppError::OracleWorkerTokenInvalid.error_code(), 11003);
        assert_eq!(AppError::OracleQueueFull("".into()).error_code(), 11004);
        assert_eq!(AppError::OracleQuotaExceeded("".into()).error_code(), 11005);
        assert_eq!(AppError::OracleTaskNotFound("".into()).error_code(), 11006);
        assert_eq!(
            AppError::OracleSessionNotFound("".into()).error_code(),
            11007
        );
        assert_eq!(AppError::OracleSessionClosed("".into()).error_code(), 11008);
        assert_eq!(
            AppError::OraclePayloadTooLarge("".into()).error_code(),
            11009
        );
        assert_eq!(
            AppError::OracleExtractDisabled("".into()).error_code(),
            11010
        );
        assert_eq!(
            AppError::OracleWorkerNotFound("".into()).error_code(),
            11011
        );
        assert_eq!(
            AppError::OracleWorkerCapabilityUnsupported("".into()).error_code(),
            11012
        );
        assert_eq!(
            AppError::OracleWorkerCommandNotFound("".into()).error_code(),
            11013
        );
        assert_eq!(
            AppError::OracleWorkerLabelUnavailable("".into()).error_code(),
            11014
        );
        assert_eq!(
            AppError::OracleLoginSnapshotNotFound("".into()).error_code(),
            11015
        );

        assert_eq!(
            AppError::OraclePoolNotFound("".into()).status_code(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            AppError::OraclePoolSlugTaken("".into()).status_code(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            AppError::OraclePoolInactive("".into()).status_code(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            AppError::OracleWorkerTokenInvalid.status_code(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AppError::OracleQueueFull("".into()).status_code(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            AppError::OracleQuotaExceeded("".into()).status_code(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            AppError::OracleSessionClosed("".into()).status_code(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            AppError::OraclePayloadTooLarge("".into()).status_code(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            AppError::OracleExtractDisabled("".into()).status_code(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            AppError::OracleWorkerCapabilityUnsupported("".into()).status_code(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            AppError::OracleLoginSnapshotNotFound("".into()).status_code(),
            StatusCode::NOT_FOUND
        );

        assert_eq!(
            AppError::OracleWorkerTokenInvalid.error_key(),
            "oracle_worker_token_invalid"
        );
        assert_eq!(
            AppError::OracleQueueFull("".into()).error_key(),
            "oracle_queue_full"
        );
        assert_eq!(
            AppError::OracleSessionClosed("".into()).error_key(),
            "oracle_session_closed"
        );
        assert_eq!(
            AppError::OracleExtractDisabled("".into()).error_key(),
            "oracle_extract_disabled"
        );
        assert_eq!(
            AppError::OracleWorkerLabelUnavailable("".into()).error_key(),
            "oracle_worker_label_unavailable"
        );
        assert_eq!(
            AppError::OracleLoginSnapshotNotFound("".into()).error_key(),
            "oracle_login_snapshot_not_found"
        );
    }

    #[test]
    fn auth_device_error_contract() {
        let cases = vec![
            (
                AppError::AuthDeviceCodeNotFound,
                11200,
                "auth_device_code_not_found",
                StatusCode::NOT_FOUND,
            ),
            (
                AppError::AuthDeviceCodeExpired,
                11201,
                "auth_device_expired_token",
                StatusCode::GONE,
            ),
            (
                AppError::AuthDeviceCodePending,
                11202,
                "auth_device_authorization_pending",
                StatusCode::BAD_REQUEST,
            ),
            (
                AppError::AuthDeviceCodeSlowDown,
                11203,
                "auth_device_slow_down",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            (
                AppError::AuthDeviceCodeDenied,
                11204,
                "auth_device_access_denied",
                StatusCode::FORBIDDEN,
            ),
            (
                AppError::AuthDeviceCodeAlreadyDelivered,
                11205,
                "auth_device_already_delivered",
                StatusCode::GONE,
            ),
            (
                AppError::AuthDeviceCodeRateLimited,
                11206,
                "auth_device_rate_limited",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            (
                AppError::AuthDeviceUserCodeInvalid,
                11207,
                "auth_device_user_code_invalid",
                StatusCode::BAD_REQUEST,
            ),
        ];

        for (error, expected_code, expected_key, expected_status) in cases {
            assert_eq!(error.error_code(), expected_code);
            assert_eq!(error.error_key(), expected_key);
            assert_eq!(error.into_response().status(), expected_status);
        }
    }

    #[tokio::test]
    async fn ws_proxy_downstream_response_includes_node_reason() {
        let response = AppError::WsProxyDownstream("downstream rejected handshake".to_string())
            .into_response();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read response body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json body");

        assert_eq!(json["error"], "ws_proxy_downstream");
        assert_eq!(json["error_code"], 8005);
        assert_eq!(
            json["message"],
            "WebSocket proxy downstream error: downstream rejected handshake"
        );
    }

    #[test]
    fn pending_credential_error_codes_and_statuses() {
        let cases = [
            (
                AppError::PendingCredentialDecryptFailed("node failed".to_string()),
                StatusCode::BAD_REQUEST,
                "pending_credential_decrypt_failed",
                8006,
            ),
            (
                AppError::PendingCredentialVersionUnsupported("v0".to_string()),
                StatusCode::BAD_REQUEST,
                "pending_credential_version_unsupported",
                8007,
            ),
            (
                AppError::PendingCredentialCiphertextTooLarge(16 * 1024 + 1),
                StatusCode::PAYLOAD_TOO_LARGE,
                "pending_credential_ciphertext_too_large",
                8008,
            ),
            (
                AppError::PendingCredentialPubkeyAwaiting("pending-id".to_string()),
                StatusCode::NOT_FOUND,
                "pending_credential_pubkey_awaiting",
                8009,
            ),
            (
                AppError::PendingCredentialQueueFull("node-id".to_string()),
                StatusCode::TOO_MANY_REQUESTS,
                "pending_credential_queue_full",
                8011,
            ),
        ];

        for (err, status, key, code) in cases {
            assert_eq!(err.status_code(), status, "{err}");
            assert_eq!(err.error_key(), key, "{err}");
            assert_eq!(err.error_code(), code, "{err}");
        }
        assert_eq!(PENDING_CREDENTIAL_NODE_OFFLINE_CODE, 8010);
    }

    #[test]
    fn oauth_error_codes() {
        assert_eq!(
            AppError::UnsupportedGrantType("x".into()).oauth_error_code(),
            "unsupported_grant_type"
        );
        assert_eq!(
            AppError::PkceVerificationFailed.oauth_error_code(),
            "invalid_grant"
        );
        assert_eq!(
            AppError::InvalidRedirectUri.oauth_error_code(),
            "invalid_grant"
        );
        assert_eq!(
            AppError::InvalidDpopProof("x".into()).oauth_error_code(),
            "invalid_dpop_proof"
        );
        assert_eq!(
            AppError::InvalidScope("x".into()).oauth_error_code(),
            "invalid_scope"
        );
        assert_eq!(
            AppError::Unauthorized("x".into()).oauth_error_code(),
            "invalid_client"
        );
        assert_eq!(
            AppError::AuthenticationFailed("x".into()).oauth_error_code(),
            "invalid_client"
        );
        assert_eq!(
            AppError::ServiceAccountNotFound("x".into()).oauth_error_code(),
            "invalid_client"
        );
        assert_eq!(
            AppError::ServiceAccountInactive.oauth_error_code(),
            "invalid_client"
        );
        assert_eq!(
            AppError::NotFound("x".into()).oauth_error_code(),
            "invalid_grant"
        );
        assert_eq!(
            AppError::BadRequest("x".into()).oauth_error_code(),
            "invalid_request"
        );
        assert_eq!(
            AppError::ConsentRequired {
                consent_url: "x".into()
            }
            .oauth_error_code(),
            "consent_required"
        );
        assert_eq!(
            AppError::ExternalTokenInvalid("x".into()).oauth_error_code(),
            "invalid_grant"
        );
        assert_eq!(
            AppError::ExternalProviderNotConfigured("x".into()).oauth_error_code(),
            "invalid_request"
        );
    }

    #[test]
    fn display_messages() {
        assert_eq!(
            format!("{}", AppError::BadRequest("oops".into())),
            "Bad request: oops"
        );
        assert_eq!(format!("{}", AppError::TokenExpired), "Token expired");
        assert_eq!(format!("{}", AppError::RateLimited), "Rate limited");
        assert_eq!(
            format!("{}", AppError::PkceVerificationFailed),
            "PKCE verification failed"
        );
        assert_eq!(
            format!("{}", AppError::InvalidRedirectUri),
            "Invalid redirect URI"
        );
        assert_eq!(
            format!(
                "{}",
                AppError::MfaRequired {
                    session_token: "t".into()
                }
            ),
            "MFA required"
        );
    }

    #[test]
    fn error_response_serialization() {
        let resp = ErrorResponse {
            error: "bad_request".to_string(),
            error_code: 1000,
            message: "Invalid input".to_string(),
            session_token: None,
            consent_url: None,
            request_id: None,
            approve_url: None,
            details: None,
        };
        let json = serde_json::to_value(&resp).expect("serialize");
        assert_eq!(json["error"], "bad_request");
        assert_eq!(json["error_code"], 1000);
        assert!(json.get("session_token").is_none());
        assert!(json.get("consent_url").is_none());
        assert!(json.get("request_id").is_none());
        assert!(json.get("details").is_none());
    }

    #[test]
    fn error_response_with_session_token() {
        let resp = ErrorResponse {
            error: "mfa_required".to_string(),
            error_code: 2002,
            message: "MFA verification required".to_string(),
            session_token: Some("mfa-session-tok".to_string()),
            consent_url: None,
            request_id: None,
            approve_url: None,
            details: None,
        };
        let json = serde_json::to_value(&resp).expect("serialize");
        assert_eq!(json["session_token"], "mfa-session-tok");
    }

    #[test]
    fn newer_variant_status_key_and_code_mappings() {
        let cases = vec![
            (
                AppError::SshNodeKeyMissing("missing".into()),
                StatusCode::NOT_FOUND,
                "ssh_node_key_missing",
                1011,
            ),
            (
                AppError::SshHostKeyMismatch("bad host".into()),
                StatusCode::BAD_GATEWAY,
                "ssh_host_key_mismatch",
                1012,
            ),
            (
                AppError::SshNodeExecChannelClosed("closed".into()),
                StatusCode::BAD_GATEWAY,
                "ssh_node_exec_channel_closed",
                1013,
            ),
            (
                AppError::SshPrincipalAmbiguous("alice".into()),
                StatusCode::BAD_REQUEST,
                "ssh_principal_ambiguous",
                1014,
            ),
            (
                AppError::SshAuthModeUnsupportedForOperation("node_key".into()),
                StatusCode::BAD_REQUEST,
                "ssh_auth_mode_unsupported_for_operation",
                1015,
            ),
            (
                AppError::ChannelMediaUnsupported,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "channel_media_unsupported",
                10012,
            ),
            (
                AppError::ChannelMediaTooLarge,
                StatusCode::PAYLOAD_TOO_LARGE,
                "channel_media_too_large",
                10013,
            ),
            (
                AppError::ChannelMediaFetchFailed("provider unavailable".into()),
                StatusCode::BAD_GATEWAY,
                "channel_media_fetch_failed",
                10014,
            ),
            (
                AppError::ChannelAttachmentNotFound,
                StatusCode::NOT_FOUND,
                "channel_attachment_not_found",
                10015,
            ),
            (
                AppError::ChannelPlatformEditUnsupported,
                StatusCode::NOT_IMPLEMENTED,
                "edit_unsupported",
                10007,
            ),
            (
                AppError::ChannelAgentInitiateNotAllowed,
                StatusCode::FORBIDDEN,
                "channel_agent_initiate_not_allowed",
                10008,
            ),
            (
                AppError::ChannelConversationNotAddressable,
                StatusCode::BAD_REQUEST,
                "channel_conversation_not_addressable",
                10009,
            ),
            (
                AppError::ChannelPlatformSendUnsupported,
                StatusCode::NOT_IMPLEMENTED,
                "channel_platform_send_unsupported",
                10010,
            ),
            (
                AppError::ChannelConversationNotReachable("target refused delivery".to_string()),
                StatusCode::BAD_REQUEST,
                "channel_conversation_not_reachable",
                10011,
            ),
            (
                AppError::DeviceChannelReplyNotAllowed,
                StatusCode::BAD_REQUEST,
                "device_channel_reply_not_allowed",
                10006,
            ),
            (
                AppError::OrgCannotAuthenticate,
                StatusCode::FORBIDDEN,
                "org_cannot_authenticate",
                1403,
            ),
            (
                AppError::OrgQueryTimeout,
                StatusCode::SERVICE_UNAVAILABLE,
                "org_query_timeout",
                8100,
            ),
            (
                AppError::OrgNotFound("org".into()),
                StatusCode::NOT_FOUND,
                "org_not_found",
                8101,
            ),
            (
                AppError::OrgSlugTaken("slug".into()),
                StatusCode::CONFLICT,
                "org_slug_taken",
                8107,
            ),
            (
                AppError::OrgMembershipRequired,
                StatusCode::FORBIDDEN,
                "org_membership_required",
                8102,
            ),
            (
                AppError::OrgRoleInsufficient("admin".into()),
                StatusCode::FORBIDDEN,
                "org_role_insufficient",
                8103,
            ),
            (
                AppError::OrgInviteInvalid("bad".into()),
                StatusCode::BAD_REQUEST,
                "org_invite_invalid",
                8104,
            ),
            (
                AppError::OrgInviteExpired,
                StatusCode::GONE,
                "org_invite_expired",
                8105,
            ),
            (
                AppError::OrgApprovalNoAdmin("org".into()),
                StatusCode::SERVICE_UNAVAILABLE,
                "org_approval_no_admin",
                8106,
            ),
        ];

        for (err, status, key, code) in cases {
            assert_eq!(err.status_code(), status, "{err}");
            assert_eq!(err.error_key(), key, "{err}");
            assert_eq!(err.error_code(), code, "{err}");
        }
    }

    #[test]
    fn oauth_status_mappings() {
        assert_eq!(
            AppError::Unauthorized("bad client".into()).oauth_status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AppError::ServiceAccountInactive.oauth_status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AppError::Internal("boom".into()).oauth_status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            AppError::InvalidScope("bad".into()).oauth_status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn scope_plan_errors_have_stable_typed_mappings() {
        let cases = [
            (
                AppError::ApiKeyScopePlanNotFound("missing".into()),
                StatusCode::NOT_FOUND,
                "api_key_scope_plan_not_found",
                9003,
            ),
            (
                AppError::ApiKeyScopePlanDenied("denied".into()),
                StatusCode::FORBIDDEN,
                "api_key_scope_plan_denied",
                9004,
            ),
            (
                AppError::ApiKeyScopePlanOwnerUnsupported("owner".into()),
                StatusCode::BAD_REQUEST,
                "api_key_scope_plan_owner_unsupported",
                9005,
            ),
            (
                AppError::ApiKeyScopePlanRouteUnresolved("route".into()),
                StatusCode::CONFLICT,
                "api_key_scope_plan_route_unresolved",
                9006,
            ),
            (
                AppError::ApiKeyScopePlanStale("stale".into()),
                StatusCode::CONFLICT,
                "api_key_scope_plan_stale",
                9007,
            ),
        ];
        for (error, status, key, code) in cases {
            assert_eq!(error.status_code(), status);
            assert_eq!(error.error_key(), key);
            assert_eq!(error.error_code(), code);
        }
    }

    async fn response_json(err: AppError) -> (StatusCode, Value) {
        let response = err.into_response();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read response body");
        let json = serde_json::from_slice(&body).expect("json response");
        (status, json)
    }

    #[tokio::test]
    async fn internal_response_redacts_internal_details() {
        let (status, json) =
            response_json(AppError::Internal("database password leaked".into())).await;

        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(json["error"], "internal_error");
        assert_eq!(json["error_code"], 1006);
        assert_eq!(json["message"], "An internal error occurred");
    }

    #[tokio::test]
    async fn special_response_fields_are_serialized_for_mfa_consent_and_approval() {
        let (status, json) = response_json(AppError::MfaRequired {
            session_token: "mfa-token".into(),
        })
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(json["error"], "mfa_required");
        assert_eq!(json["session_token"], "mfa-token");

        let (status, json) = response_json(AppError::ConsentRequired {
            consent_url: "https://app.example.com/consent".into(),
        })
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(json["error"], "consent_required");
        assert_eq!(json["consent_url"], "https://app.example.com/consent");

        let (status, json) = response_json(AppError::ApprovalFailed {
            request_id: "approval-1".into(),
            approve_url: "https://app.example.com/approvals".into(),
            reason: "rejected".into(),
        })
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(json["error"], "approval_failed");
        assert_eq!(json["request_id"], "approval-1");
        assert_eq!(json["approve_url"], "https://app.example.com/approvals");
        assert_eq!(
            json["message"],
            "Approval failed: rejected. Review the approval request and its history at https://app.example.com/approvals"
        );
    }

    #[tokio::test]
    async fn grant_cascade_response_includes_typed_details() {
        let payload = GrantCascadePayload {
            provider_slug: "github".into(),
            provider_name: "GitHub".into(),
            revokes_grant: true,
            siblings: vec![GrantCascadeSibling {
                user_service_id: "service-1".into(),
                name: "GitHub Issues".into(),
                slug: "github-issues".into(),
            }],
            unaffected_other_app: vec![GrantCascadeSibling {
                user_service_id: "service-2".into(),
                name: "Enterprise GitHub".into(),
                slug: "github-enterprise".into(),
            }],
            token_scope_available: true,
        };

        let (status, json) = response_json(AppError::GrantCascadeConfirmationRequired(Box::new(
            payload,
        )))
        .await;

        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(json["error"], "grant_cascade_confirmation_required");
        assert_eq!(json["error_code"], 11500);
        assert_eq!(json["details"]["provider_slug"], "github");
        assert_eq!(json["details"]["provider_name"], "GitHub");
        assert_eq!(json["details"]["revokes_grant"], true);
        assert_eq!(
            json["details"]["siblings"][0]["user_service_id"],
            "service-1"
        );
        assert_eq!(
            json["details"]["unaffected_other_app"][0]["slug"],
            "github-enterprise"
        );
        assert_eq!(json["details"]["token_scope_available"], true);
    }
}

#[cfg(test)]
#[test]
fn error_debug_redacts_challenges_and_untrusted_message_details() {
    let secret = "distinctive-error-secret-c731";
    for error in [
        AppError::MfaRequired {
            session_token: secret.into(),
        },
        AppError::Internal(secret.into()),
        AppError::AuthenticationFailed(secret.into()),
    ] {
        assert!(!format!("{error:?}").contains(secret));
    }
    let response = ErrorResponse {
        error: "mfa_required".into(),
        error_code: 2002,
        message: secret.into(),
        session_token: Some(secret.into()),
        consent_url: None,
        request_id: None,
        approve_url: None,
        details: None,
    };
    assert!(!format!("{response:?}").contains(secret));
    assert_eq!(
        serde_json::to_value(response).unwrap()["session_token"],
        secret
    );
}

#[cfg(test)]
mod crash_error_contract_tests {
    use super::*;
    #[test]
    fn crash_error_codes_statuses_and_keys_are_stable() {
        for (error, status, code, key) in [
            (
                AppError::CrashReportingUnavailable,
                StatusCode::NOT_FOUND,
                13400,
                "crash_reporting_unavailable",
            ),
            (
                AppError::CrashReportConsentRequired,
                StatusCode::FORBIDDEN,
                13401,
                "crash_report_consent_required",
            ),
        ] {
            assert_eq!(error.status_code(), status);
            assert_eq!(error.error_code(), code);
            assert_eq!(error.error_key(), key);
        }
    }
}
