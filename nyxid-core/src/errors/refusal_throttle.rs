use super::{AppError, ProviderConnectionFailure};

impl AppError {
    /// Only stable proxy refusals qualify. Keep this match exhaustive: adding an
    /// AppError requires a deliberate decision even when its HTTP status is 4xx.
    pub fn counts_for_refusal_throttle(&self) -> bool {
        let counted = match self {
            Self::BadRequest(_)
            | Self::CmaJsonContentTypeRequired
            | Self::CredentialUnavailable(_)
            | Self::RequestBodyTooLarge { .. }
            | Self::Forbidden(_)
            | Self::ForbiddenWithGuidance { .. }
            | Self::NotFound(_)
            | Self::ApprovalUnsupported
            | Self::ToolOperationNotPublished
            | Self::AssistantModelUnavailable
            | Self::AssistantAttachmentExpired
            | Self::ValidationError(_)
            | Self::ServiceSelectionInvalid { .. }
            | Self::InvalidRedirectUri
            | Self::InvalidScope(_)
            | Self::InvalidTarget(_)
            | Self::SystemRoleProtected(_)
            | Self::CircularGroupHierarchy
            | Self::SshPrincipalAmbiguous(_)
            | Self::SshAuthModeUnsupportedForOperation(_)
            | Self::UnsupportedGrantType(_)
            | Self::MachineCapabilityDisabled
            | Self::MachineNotAllowed
            | Self::MachinePathOutsideRoots
            | Self::SecureBrowserScreenshotRefused
            | Self::MachineFileNotFound
            | Self::MachineJobNotFound
            | Self::MachineConfirmationDeclined
            | Self::MachineLimitExceeded
            | Self::MachineNotIsolated
            | Self::MachineLoginNotFound
            | Self::MachineLoginOriginMismatch
            | Self::MachineLoginWrongField
            | Self::MachineComputerPermissionMissing
            | Self::MachineComputerToolUnsupported
            | Self::MachineAuthorityUnsupported
            | Self::MachinePermissionRevoked
            | Self::NodeNotFound(_)
            | Self::NodeRegistrationFailed(_)
            | Self::PendingCredentialDecryptFailed(_)
            | Self::PendingCredentialVersionUnsupported(_)
            | Self::PendingCredentialCiphertextTooLarge(_)
            | Self::ApiKeyScopeForbidden(_)
            | Self::GuestModelRouteRequired
            | Self::ApiKeyScopeInactive
            | Self::ApiKeyScopeNotFound(_)
            | Self::ApiKeyScopePlanNotFound(_)
            | Self::ApiKeyScopePlanDenied(_)
            | Self::ApiKeyScopePlanOwnerUnsupported(_)
            | Self::DurableGrantMissing(_)
            | Self::DurableGrantMismatch(_)
            | Self::DurableGrantExpired
            | Self::DurableGrantRevoked
            | Self::DurableGrantContractDrift
            | Self::DurableOperationConflict
            | Self::OrgNotFound(_)
            | Self::OrgMembershipRequired
            | Self::OrgRoleInsufficient(_)
            | Self::AnonymousIncompatibleService(_)
            | Self::ServicePoolNotFound(_)
            | Self::ServicePoolSlugTaken(_)
            | Self::ServicePoolMemberInvalid(_)
            | Self::AnonymousIncompatibleBilling(_) => true,
            Self::OperationScope { source, .. } | Self::InvocationDiagnostic { source, .. } => {
                source.counts_for_refusal_throttle()
            }
            Self::ProviderConnection { reason, .. } => matches!(reason,
                ProviderConnectionFailure::Missing | ProviderConnectionFailure::Ended),
            Self::Unauthorized(_)
            | Self::OAuthAuthorityUnavailable
            | Self::SkillRead(_)
            | Self::AssistantMissingAccess(_)
            | Self::AssistantActionRefusal(_)
            | Self::Conflict(_)
            | Self::CreationConflict(_)
            | Self::CreditOfferConflict(_)
            | Self::CreditOfferForbidden(_)
            | Self::SkillsetConflict(_)
            | Self::CmaSandboxSlotOccupied { .. }
            | Self::SkillPublication(_)
            | Self::TriggerOverlapSkip { .. }
            | Self::AssistantTurnActive
            | Self::VoiceQueueFull
            | Self::VoiceProviderUnavailable
            | Self::AttachmentExtractionUnavailable
            | Self::MonitoringUnavailable
            | Self::MonitoringNotConfigured
            | Self::DiagnosticNotReady
            // Crash reporting is a first-party diagnostics surface, not a proxy refusal.
            | Self::CrashReportingUnavailable
            | Self::CrashReportConsentRequired
            | Self::BillingRecoveryWaiting { .. }
            | Self::BillingRecoveryFailed { .. }
            | Self::VoiceStartFailed(_)
            | Self::AssistantTurnRequired
            | Self::OrgAgentAccessAuthoringUnavailable
            | Self::AssistantModelAuthorityChanged
            | Self::GrantCascadeConfirmationRequired(_)
            | Self::RateLimited
            | Self::RateLimitedWithRetry { .. }
            | Self::ServiceConcurrencyLimited
            | Self::ServerBusy
            | Self::SecurityReadinessUnavailable
            | Self::Internal(_)
            | Self::PoolAttemptTransport(_)
            | Self::DatabaseError(_)
            | Self::MemoryWrite(_)
            | Self::SkillDraftValidation(_)
            | Self::AuthenticationFailed(_)
            | Self::TokenExpired
            | Self::RefreshRefused { .. }
            | Self::MfaRequired { .. }
            | Self::MfaStepUpRequired
            | Self::PkceVerificationFailed
            | Self::InvalidDpopProof(_)
            | Self::RequiredServiceNotConnected { .. }
            | Self::RoleNotFound(_)
            | Self::GroupNotFound(_)
            | Self::ConsentNotFound
            | Self::RoleAlreadyAssigned
            | Self::GroupMembershipExists
            | Self::DuplicateSlug(_)
            | Self::ServiceAccountNotFound(_)
            | Self::ServiceAccountInactive
            | Self::SocialAuthFailed(_)
            | Self::SocialAuthConflict
            | Self::SocialAuthNoEmail
            | Self::SocialAuthDeactivated
            | Self::SocialAuthRegistrationClosed
            | Self::EmailSignupDisabled
            | Self::SshNodeKeyMissing(_)
            | Self::SshHostKeyMismatch(_)
            | Self::SshNodeExecChannelClosed(_)
            | Self::ConsentRequired { .. }
            | Self::ApprovalRequired { .. }
            | Self::ApprovalFailed { .. }
            | Self::ExternalTokenInvalid(_)
            | Self::ExternalProviderNotConfigured(_)
            | Self::MachineConfirmationPending
            | Self::MachineComputerUnavailable
            | Self::MachineOwnerInControl
            | Self::MachineBrowserUnavailable
            | Self::MachineDesktopLeaseActive { .. }
            | Self::MachineDesktopInputUncertain(_)
            | Self::MachineDriverRestarting
            | Self::MachineDisplayUnavailable
            | Self::MachineTurnStopped
            | Self::MachineAuthorityStale
            | Self::MachineAuthorityBusy
            | Self::NodeOffline(_)
            | Self::NodeProxyTimeout
            | Self::NodeCredentialMissing(_)
            | Self::NodeCredentialDestinationMismatch
            | Self::NodeHttpSignatureUnsupported
            | Self::WorkspaceDestinationsNotActivated
            | Self::LarkTransferUnavailable
            | Self::WsProxyDownstream(_)
            | Self::ClientDisconnected
            | Self::PendingCredentialPubkeyAwaiting(_)
            | Self::PendingCredentialQueueFull(_)
            | Self::ApiKeyScopePlanRouteUnresolved(_)
            | Self::ApiKeyScopePlanStale(_)
            | Self::DurableGrantQuotaExhausted
            | Self::DurableOperationDuplicate
            | Self::DurableOperationOutcomeUncertain
            | Self::DeviceCodeNotFound
            | Self::DeviceCodeExpired
            | Self::DevicePollSignatureInvalid(_)
            | Self::DeviceUserCodeInvalid
            | Self::DeviceCodePending
            | Self::DeviceCodeAlreadyDelivered
            | Self::DeviceCodeRateLimited
            | Self::DeviceCodeLocked
            | Self::DeviceCodeSlowDown
            | Self::AuthDeviceCodeNotFound
            | Self::AuthDeviceCodeExpired
            | Self::AuthDeviceCodePending
            | Self::AuthDeviceCodeSlowDown
            | Self::AuthDeviceCodeDenied
            | Self::AuthDeviceCodeAlreadyDelivered
            | Self::AuthDeviceCodeRateLimited
            | Self::AuthDeviceUserCodeInvalid
            | Self::AgentKeyLoginNotFound
            | Self::AgentKeyLoginExpired
            | Self::AgentKeyLoginPending
            | Self::AgentKeyLoginSlowDown
            | Self::AgentKeyLoginDenied
            | Self::AgentKeyLoginAlreadyDelivered
            | Self::AgentKeyLoginRateLimited
            | Self::AgentKeyLoginUserCodeInvalid
            | Self::AgentKeyLoginKeyIneligible
            | Self::AgentKeyCredentialNotFound
            | Self::LoginCodeInvalid
            | Self::LoginCodeExpired
            | Self::LoginCodeCancelled
            | Self::LoginCodeRedeemed
            | Self::LoginCodeRateLimited
            | Self::ConnectLinkNotFound
            | Self::ConnectLinkExpired
            | Self::ConnectLinkAlreadyCompleted
            | Self::ConnectLinkCancelled
            | Self::ConnectLinkRateLimited
            | Self::ConnectLinkCompletionInProgress
            | Self::TriggerNotFound
            | Self::TriggerSecretInvalid
            | Self::TriggerRateLimited
            | Self::TriggerPayloadTooLarge
            | Self::TriggerDeliveryUnsupported
            | Self::TriggerDeliveryFailed
            | Self::TriggerDeliveryRecordNotFound
            | Self::ChannelBotNotFound(_)
            | Self::ChannelBotInactive(_)
            | Self::ChannelBotLimitReached(_)
            | Self::ChannelWebhookVerificationFailed(_)
            | Self::ChannelRelayFailed(_)
            | Self::ChannelPlatformError(_)
            | Self::ChannelPlatformEditUnsupported
            | Self::DeviceChannelReplyNotAllowed
            | Self::ChannelConversationNotReachable(_)
            | Self::ChannelMediaUnsupported
            | Self::ChannelMediaTooLarge
            | Self::ChannelMediaFetchFailed(_)
            | Self::ChannelAttachmentNotFound
            | Self::ChannelPlatformSendUnsupported
            | Self::ChannelConversationNotAddressable
            | Self::ChannelAgentInitiateNotAllowed
            | Self::OrgCannotAuthenticate
            | Self::OrgQueryTimeout
            | Self::AdminUsageQueryTimeout
            | Self::OrgSlugTaken(_)
            | Self::OrgInviteInvalid(_)
            | Self::OrgInviteExpired
            | Self::OwnershipTransferExpired
            | Self::OrgApprovalNoAdmin(_)
            | Self::InviteCodeInvalid
            | Self::InviteCodeExhausted
            | Self::InviteCodeDeactivated
            | Self::InviteCodeAlreadyRedeemed
            | Self::OraclePoolNotFound(_)
            | Self::OraclePoolSlugTaken(_)
            | Self::OraclePoolInactive(_)
            | Self::OracleWorkerTokenInvalid
            | Self::OracleQueueFull(_)
            | Self::OracleQuotaExceeded(_)
            | Self::OracleTaskNotFound(_)
            | Self::OracleSessionNotFound(_)
            | Self::OracleSessionClosed(_)
            | Self::OraclePayloadTooLarge(_)
            | Self::OracleExtractDisabled(_)
            | Self::OracleWorkerNotFound(_)
            | Self::OracleWorkerCapabilityUnsupported(_)
            | Self::OracleWorkerCommandNotFound(_)
            | Self::OracleWorkerLabelUnavailable(_)
            | Self::OracleLoginSnapshotNotFound(_)
            | Self::OracleWorkerCredentialRenewalRequired
            | Self::OraclePoolActiveWork
            | Self::OracleRetired
            | Self::ServicePoolNoViableMember(_)
            | Self::ServicePoolAttemptsExhausted { .. }
            | Self::ServicePoolInfrastructureUnavailable
            | Self::ServicePoolUpstreamEncodingUnsupported
            | Self::ServicePoolCoolingDown
            | Self::ServicePoolDeadlineExceeded { .. }
            | Self::InsufficientCredits
            | Self::BillingNotConfigured(_)
            | Self::BillingProviderUnavailable(_)
            | Self::CreditTransferUnsupported(_)
            | Self::ManagedExecutionPending(_)
            | Self::ErasurePreparing
            | Self::PlanEntitlementRequired(_)
            | Self::WalletSuspended
            | Self::WalletPaymentReview
            | Self::BillingProfileSyncPending
            | Self::InvoicePdfUnavailable
            | Self::SavedLoginCreateConflict
            | Self::SavedLoginCreateUnavailable
            | Self::SavedLoginCreateRetry => false,
        };
        counted
            && self.status_code().is_client_error()
            && self.status_code() != axum::http::StatusCode::UNAUTHORIZED
            && self.status_code() != axum::http::StatusCode::TOO_MANY_REQUESTS
            && self.retry_after_seconds().is_none()
    }
}
