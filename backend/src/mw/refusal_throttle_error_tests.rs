use crate::errors::AppError;
use crate::mw::refusal_throttle::{Admission, RefusalThrottle, request_key};

#[test]
fn excluded_variants_never_accumulate_after_one_hundred_repetitions() {
    let cases = [
        AppError::Unauthorized("synthetic".into()),
        AppError::OAuthAuthorityUnavailable,
        AppError::Conflict("synthetic".into()),
        AppError::AssistantTurnActive,
        AppError::VoiceQueueFull,
        AppError::VoiceProviderUnavailable,
        AppError::AttachmentExtractionUnavailable,
        AppError::MonitoringUnavailable,
        AppError::MonitoringNotConfigured,
        AppError::DiagnosticNotReady,
        AppError::CrashReportingUnavailable,
        AppError::CrashReportConsentRequired,
        AppError::AssistantTurnRequired,
        AppError::AssistantModelAuthorityChanged,
        AppError::RateLimited,
        AppError::ServiceConcurrencyLimited,
        AppError::ServerBusy,
        AppError::ProviderResolutionUnavailable,
        AppError::SecurityReadinessUnavailable,
        AppError::Internal("synthetic".into()),
        AppError::AuthenticationFailed("synthetic".into()),
        AppError::TokenExpired,
        AppError::MfaStepUpRequired,
        AppError::PkceVerificationFailed,
        AppError::InvalidDpopProof("synthetic".into()),
        AppError::RoleNotFound("synthetic".into()),
        AppError::GroupNotFound("synthetic".into()),
        AppError::ConsentNotFound,
        AppError::RoleAlreadyAssigned,
        AppError::GroupMembershipExists,
        AppError::DuplicateSlug("synthetic".into()),
        AppError::ServiceAccountNotFound("synthetic".into()),
        AppError::ServiceAccountInactive,
        AppError::SocialAuthFailed("synthetic".into()),
        AppError::SocialAuthConflict,
        AppError::SocialAuthNoEmail,
        AppError::SocialAuthDeactivated,
        AppError::SocialAuthRegistrationClosed,
        AppError::EmailSignupDisabled,
        AppError::SshNodeKeyMissing("synthetic".into()),
        AppError::SshHostKeyMismatch("synthetic".into()),
        AppError::SshNodeExecChannelClosed("synthetic".into()),
        AppError::ExternalTokenInvalid("synthetic".into()),
        AppError::ExternalProviderNotConfigured("synthetic".into()),
        AppError::MachineConfirmationPending,
        AppError::MachineComputerUnavailable,
        AppError::MachineOwnerInControl,
        AppError::MachineBrowserUnavailable,
        AppError::MachineDriverRestarting,
        AppError::MachineDisplayUnavailable,
        AppError::MachineTurnStopped,
        AppError::MachineAuthorityStale,
        AppError::MachineAuthorityBusy,
        AppError::NodeOffline("synthetic".into()),
        AppError::NodeProxyTimeout,
        AppError::NodeCredentialMissing("synthetic".into()),
        AppError::NodeHttpSignatureUnsupported,
        AppError::NodeCredentialDestinationMismatch,
        AppError::WorkspaceDestinationsNotActivated,
        AppError::LarkTransferUnavailable,
        AppError::WsProxyDownstream("synthetic".into()),
        AppError::ClientDisconnected,
        AppError::PendingCredentialPubkeyAwaiting("synthetic".into()),
        AppError::PendingCredentialQueueFull("synthetic".into()),
        AppError::ApiKeyScopePlanRouteUnresolved("synthetic".into()),
        AppError::ApiKeyScopePlanStale("synthetic".into()),
        AppError::DurableGrantQuotaExhausted,
        AppError::DurableOperationDuplicate,
        AppError::DurableOperationOutcomeUncertain,
        AppError::DeviceCodeNotFound,
        AppError::DeviceCodeExpired,
        AppError::DevicePollSignatureInvalid("synthetic".into()),
        AppError::DeviceUserCodeInvalid,
        AppError::DeviceCodePending,
        AppError::DeviceCodeAlreadyDelivered,
        AppError::DeviceCodeRateLimited,
        AppError::DeviceCodeLocked,
        AppError::DeviceCodeSlowDown,
        AppError::AuthDeviceCodeNotFound,
        AppError::AuthDeviceCodeExpired,
        AppError::AuthDeviceCodePending,
        AppError::AuthDeviceCodeSlowDown,
        AppError::AuthDeviceCodeDenied,
        AppError::AuthDeviceCodeAlreadyDelivered,
        AppError::AuthDeviceCodeRateLimited,
        AppError::AuthDeviceUserCodeInvalid,
        AppError::AgentKeyLoginNotFound,
        AppError::AgentKeyLoginExpired,
        AppError::AgentKeyLoginPending,
        AppError::AgentKeyLoginSlowDown,
        AppError::AgentKeyLoginDenied,
        AppError::AgentKeyLoginAlreadyDelivered,
        AppError::AgentKeyLoginRateLimited,
        AppError::AgentKeyLoginUserCodeInvalid,
        AppError::AgentKeyLoginKeyIneligible,
        AppError::AgentKeyCredentialNotFound,
        AppError::LoginCodeInvalid,
        AppError::LoginCodeExpired,
        AppError::LoginCodeCancelled,
        AppError::LoginCodeRedeemed,
        AppError::LoginCodeRateLimited,
        AppError::ConnectLinkNotFound,
        AppError::ConnectLinkExpired,
        AppError::ConnectLinkAlreadyCompleted,
        AppError::ConnectLinkCancelled,
        AppError::ConnectLinkRateLimited,
        AppError::ConnectLinkCompletionInProgress,
        AppError::TriggerNotFound,
        AppError::TriggerSecretInvalid,
        AppError::TriggerRateLimited,
        AppError::TriggerPayloadTooLarge,
        AppError::TriggerDeliveryUnsupported,
        AppError::TriggerDeliveryFailed,
        AppError::TriggerDeliveryRecordNotFound,
        AppError::ChannelBotNotFound("synthetic".into()),
        AppError::ChannelBotInactive("synthetic".into()),
        AppError::ChannelBotLimitReached("synthetic".into()),
        AppError::ChannelWebhookVerificationFailed("synthetic".into()),
        AppError::ChannelRelayFailed("synthetic".into()),
        AppError::ChannelPlatformError("synthetic".into()),
        AppError::ChannelPlatformEditUnsupported,
        AppError::DeviceChannelReplyNotAllowed,
        AppError::ChannelConversationNotReachable("synthetic".into()),
        AppError::ChannelMediaUnsupported,
        AppError::ChannelMediaTooLarge,
        AppError::ChannelMediaFetchFailed("synthetic".into()),
        AppError::ChannelAttachmentNotFound,
        AppError::ChannelPlatformSendUnsupported,
        AppError::ChannelConversationNotAddressable,
        AppError::ChannelAgentInitiateNotAllowed,
        AppError::OrgCannotAuthenticate,
        AppError::OrgQueryTimeout,
        AppError::AdminUsageQueryTimeout,
        AppError::OrgSlugTaken("synthetic".into()),
        AppError::OrgInviteInvalid("synthetic".into()),
        AppError::OrgInviteExpired,
        AppError::OrgApprovalNoAdmin("synthetic".into()),
        AppError::InviteCodeInvalid,
        AppError::InviteCodeExhausted,
        AppError::InviteCodeDeactivated,
        AppError::InviteCodeAlreadyRedeemed,
        AppError::OraclePoolNotFound("synthetic".into()),
        AppError::OraclePoolSlugTaken("synthetic".into()),
        AppError::OraclePoolInactive("synthetic".into()),
        AppError::OracleWorkerTokenInvalid,
        AppError::OracleQueueFull("synthetic".into()),
        AppError::OracleQuotaExceeded("synthetic".into()),
        AppError::OracleTaskNotFound("synthetic".into()),
        AppError::OracleSessionNotFound("synthetic".into()),
        AppError::OracleSessionClosed("synthetic".into()),
        AppError::OraclePayloadTooLarge("synthetic".into()),
        AppError::OracleExtractDisabled("synthetic".into()),
        AppError::OracleWorkerNotFound("synthetic".into()),
        AppError::OracleWorkerCapabilityUnsupported("synthetic".into()),
        AppError::OracleWorkerCommandNotFound("synthetic".into()),
        AppError::OracleWorkerLabelUnavailable("synthetic".into()),
        AppError::OracleLoginSnapshotNotFound("synthetic".into()),
        AppError::OracleWorkerCredentialRenewalRequired,
        AppError::OraclePoolActiveWork,
        AppError::OracleRetired,
        AppError::ServicePoolNoViableMember("synthetic".into()),
        AppError::ServicePoolInfrastructureUnavailable,
        AppError::ServicePoolUpstreamEncodingUnsupported,
        AppError::ServicePoolCoolingDown,
        AppError::InsufficientCredits,
        AppError::BillingNotConfigured("synthetic".into()),
        AppError::BillingProviderUnavailable("synthetic".into()),
        AppError::ManagedExecutionPending("synthetic".into()),
        AppError::ErasurePreparing,
        AppError::PlanEntitlementRequired("synthetic".into()),
        AppError::WalletSuspended,
        AppError::RateLimitedWithRetry { retry_after: 30 },
        AppError::MfaRequired {
            session_token: "synthetic".into(),
        },
        AppError::ConsentRequired {
            consent_url: "https://example.test".into(),
        },
        AppError::ApprovalRequired {
            request_id: "synthetic".into(),
        },
        AppError::ApprovalFailed {
            request_id: "synthetic".into(),
            approve_url: "https://example.test".into(),
            reason: "pending".into(),
        },
        AppError::RefreshRefused {
            source: Box::new(AppError::TokenExpired),
            reason: crate::errors::refresh::RefreshRefusalReason::RefreshExpired,
        },
        AppError::BillingRecoveryWaiting {
            source: Box::new(AppError::NotFound("synthetic".into())),
        },
        AppError::BillingRecoveryFailed {
            source: Box::new(AppError::NotFound("synthetic".into())),
            failed_units: 1,
        },
        AppError::ServicePoolAttemptsExhausted { attempts: vec![] },
        AppError::ServicePoolDeadlineExceeded { attempts: vec![] },
        AppError::AssistantMissingAccess(Box::new(serde_json::json!({}))),
        AppError::AssistantActionRefusal(Box::new(serde_json::json!({}))),
        AppError::SkillRead(crate::errors::skill_read::SkillReadReason::SkillNotBound),
        crate::errors::voice_start::Stage::ProviderAnswer
            .error(AppError::NotFound("synthetic".into())),
        AppError::GrantCascadeConfirmationRequired(Box::new(crate::errors::GrantCascadePayload {
            provider_slug: "synthetic".into(),
            provider_name: "synthetic".into(),
            revokes_grant: false,
            siblings: vec![],
            unaffected_other_app: vec![],
            token_scope_available: false,
        })),
        AppError::DatabaseError(mongodb::error::Error::custom("synthetic")),
        AppError::MemoryWrite(crate::errors::memory_write::MemoryWriteReason::MemoryConflict),
        crate::errors::skill_draft::SkillDraftValidation::at("synthetic", "test").into(),
        AppError::RequiredServiceNotConnected {
            service_slug: "synthetic".into(),
            service_name: "synthetic".into(),
        },
        AppError::PoolAttemptTransport(crate::errors::PoolAttemptTransportKind::AfterDispatch),
    ];
    for error in cases {
        let now = std::time::Instant::now();
        let limiter = RefusalThrottle::with_clock(std::sync::Arc::new(move || now), 8);
        let key = request_key(
            "key",
            "synthetic",
            "GET",
            "service",
            "/items",
            None,
            &[0; 32],
        );
        for _ in 0..100 {
            assert_eq!(limiter.admit(&key), Admission::Ordinary, "{error:?}");
            assert!(!error.counts_for_refusal_throttle(), "{error:?}");
            limiter.finish(
                key,
                false,
                error
                    .counts_for_refusal_throttle()
                    .then(|| error.error_code()),
            );
        }
    }
}
#[tokio::test]
async fn quiet_rate_limit_preserves_wire_response_without_warning() {
    use axum::{body::to_bytes, response::IntoResponse};
    use std::{
        io::Write,
        sync::{Arc, Mutex},
    };
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let output = Arc::new(Mutex::new(Vec::new()));
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || Capture(writer.clone()))
        .finish();
    let quiet = tracing::subscriber::with_default(subscriber, || {
        for _ in 0..100 {
            let _ = AppError::quiet_rate_limit_response(30);
        }
        AppError::quiet_rate_limit_response(30)
    });
    assert!(output.lock().unwrap().is_empty());
    let ordinary = AppError::RateLimitedWithRetry { retry_after: 30 }.into_response();
    assert_eq!(quiet.status(), ordinary.status());
    assert_eq!(quiet.headers(), ordinary.headers());
    assert_eq!(
        to_bytes(quiet.into_body(), usize::MAX).await.unwrap(),
        to_bytes(ordinary.into_body(), usize::MAX).await.unwrap()
    );
}
