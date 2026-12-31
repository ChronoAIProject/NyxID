import { lazy } from "react";

export const PlatformModelsPage = lazy(() =>
  import("@/pages/platform-models").then((m) => ({ default: m.PlatformModelsPage })),
);
export const AdminPlatformModelsPage = lazy(() =>
  import("@/pages/admin-platform-models").then((m) => ({ default: m.AdminPlatformModelsPage })),
);
export const AdminPlatformModelDetailPage = lazy(() =>
  import("@/pages/admin-platform-models").then((m) => ({ default: m.AdminPlatformModelDetailPage })),
);
export const ToolsPage = lazy(() =>
  import("@/pages/tools").then((m) => ({ default: m.ToolsPage })),
);
export const AdminToolsPage = lazy(() =>
  import("@/pages/admin-tools").then((m) => ({ default: m.AdminToolsPage })),
);
export const AdminSkillTemplatesPage = lazy(() =>
  import("@/pages/admin-skill-templates").then((m) => ({ default: m.AdminSkillTemplatesPage })),
);
export const ModelPolicyEditor = lazy(() =>
  import("@/components/assistant/model-policy-editor").then((m) => ({ default: m.ModelPolicyEditor })),
);
export const AdminAssistantSystemSkillsPage = lazy(() =>
  import("@/pages/admin-assistant-system-skills").then((m) => ({ default: m.AdminAssistantSystemSkillsPage })),
);
export const AdminOwnershipPage = lazy(() =>
  import("@/pages/admin-ownership").then((m) => ({ default: m.AdminOwnershipPage })),
);

export const NyxbotOnboardingPage = lazy(() =>
  import("@/pages/nyxbot-onboarding").then((m) => ({
    default: m.NyxbotOnboardingPage,
  })),
);

export const BillingOfferPage = lazy(() =>
  import("@/pages/billing-offer").then((m) => ({ default: m.BillingOfferPage })),
);
export const ActivityPage = lazy(() =>
  import("@/pages/activity").then((m) => ({ default: m.ActivityPage })),
);
export const LandingPage = lazy(() =>
  import("@/pages/landing").then((m) => ({ default: m.LandingPage })),
);
export const TestingPage = lazy(() =>
  import("@/pages/testing").then((m) => ({ default: m.TestingPage })),
);
export const SkillTemplateWelcomePage = lazy(() =>
  import("@/pages/skill-template-welcome").then((m) => ({ default: m.SkillTemplateWelcomePage })),
);
export const AiSetupPage = lazy(() =>
  import("@/pages/ai-setup").then((m) => ({ default: m.AiSetupPage })),
);
export const LoginPage = lazy(() =>
  import("@/pages/login").then((m) => ({ default: m.LoginPage })),
);
export const RegisterPage = lazy(() =>
  import("@/pages/register").then((m) => ({ default: m.RegisterPage })),
);
export const VerifyEmailPage = lazy(() =>
  import("@/pages/verify-email").then((m) => ({ default: m.VerifyEmailPage })),
);
export const CliAuthPage = lazy(() =>
  import("@/pages/cli-auth").then((m) => ({ default: m.CliAuthPage })),
);
export const CliPairPage = lazy(() =>
  import("@/pages/cli-pair").then((m) => ({ default: m.CliPairPage })),
);
export const LoginAgentKeyPage = lazy(() =>
  import("./login-agent-key").then((m) => ({ default: m.LoginAgentKeyPage })),
);
export const LoginDevicePage = lazy(() =>
  import("@/pages/login-device").then((m) => ({
    default: m.LoginDevicePage,
  })),
);
export const ConnectLinkPage = lazy(() =>
  import("@/pages/connect-link").then((m) => ({ default: m.ConnectLinkPage })),
);
export const ConnectLinkReturnPage = lazy(() =>
  import("@/pages/connect-link").then((m) => ({
    default: m.ConnectLinkReturnPage,
  })),
);
export const OAuthLaunchingPage = lazy(() =>
  import("@/pages/oauth-launching").then((m) => ({
    default: m.OAuthLaunchingPage,
  })),
);
export const OAuthCompletePage = lazy(() =>
  import("@/pages/oauth-complete").then((m) => ({
    default: m.OAuthCompletePage,
  })),
);
export const DashboardPage = lazy(() =>
  import("@/pages/dashboard").then((m) => ({ default: m.DashboardPage })),
);
export const AssistantPage = lazy(() =>
  import("@/pages/assistant").then((m) => ({ default: m.AssistantPage })),
);
export const WorkspaceReview = lazy(() => import("@/components/assistant/workspace-review"));
export const ApiKeyDetailPage = lazy(() =>
  import("@/pages/api-key-detail").then((m) => ({
    default: m.ApiKeyDetailPage,
  })),
);
export const ServicesPage = lazy(() =>
  import("@/pages/services").then((m) => ({ default: m.ServicesPage })),
);
export const ServiceListPage = lazy(() =>
  import("@/pages/service-list").then((m) => ({ default: m.ServiceListPage })),
);
export const ServiceDetailPage = lazy(() =>
  import("@/pages/service-detail").then((m) => ({
    default: m.ServiceDetailPage,
  })),
);
export const ServiceEditPage = lazy(() =>
  import("@/pages/service-edit").then((m) => ({
    default: m.ServiceEditPage,
  })),
);
export const SettingsPage = lazy(() =>
  import("@/pages/settings").then((m) => ({ default: m.SettingsPage })),
);
export const DevicesBindPage = lazy(() =>
  import("@/pages/devices-bind").then((m) => ({
    default: m.DevicesBindPage,
  })),
);
export const DevicesOnboardPage = lazy(() =>
  import("@/pages/devices-onboard").then((m) => ({
    default: m.DevicesOnboardPage,
  })),
);
export const ProvidersLayout = lazy(() =>
  import("@/pages/providers-layout").then((m) => ({
    default: m.ProvidersLayout,
  })),
);
export const ProvidersPage = lazy(() =>
  import("@/pages/providers").then((m) => ({ default: m.ProvidersPage })),
);
export const ProvidersCallbackPage = lazy(() =>
  import("@/pages/providers-callback").then((m) => ({
    default: m.ProvidersCallbackPage,
  })),
);
export const ProviderListPage = lazy(() =>
  import("@/pages/provider-list").then((m) => ({
    default: m.ProviderListPage,
  })),
);
export const ProviderDetailPage = lazy(() =>
  import("@/pages/provider-detail").then((m) => ({
    default: m.ProviderDetailPage,
  })),
);
export const ProviderEditPage = lazy(() =>
  import("@/pages/provider-edit").then((m) => ({
    default: m.ProviderEditPage,
  })),
);
export const AdminUsersPage = lazy(() =>
  import("@/pages/admin-users").then((m) => ({ default: m.AdminUsersPage })),
);
export const AdminUserDetailPage = lazy(() =>
  import("@/pages/admin-user-detail").then((m) => ({
    default: m.AdminUserDetailPage,
  })),
);
export const AdminRolesPage = lazy(() =>
  import("@/pages/admin-roles").then((m) => ({ default: m.AdminRolesPage })),
);
export const AdminRoleDetailPage = lazy(() =>
  import("@/pages/admin-role-detail").then((m) => ({
    default: m.AdminRoleDetailPage,
  })),
);
export const AdminGroupsPage = lazy(() =>
  import("@/pages/admin-groups").then((m) => ({ default: m.AdminGroupsPage })),
);
export const AdminGroupDetailPage = lazy(() =>
  import("@/pages/admin-group-detail").then((m) => ({
    default: m.AdminGroupDetailPage,
  })),
);
export const AdminServiceAccountsPage = lazy(() =>
  import("@/pages/admin-service-accounts").then((m) => ({
    default: m.AdminServiceAccountsPage,
  })),
);
export const AdminServiceAccountDetailPage = lazy(() =>
  import("@/pages/admin-service-account-detail").then((m) => ({
    default: m.AdminServiceAccountDetailPage,
  })),
);
export const AdminOAuthClientsPage = lazy(() =>
  import("@/pages/admin-oauth-clients").then((m) => ({
    default: m.AdminOAuthClientsPage,
  })),
);
export const ConsentsPage = lazy(() =>
  import("@/pages/consents").then((m) => ({ default: m.ConsentsPage })),
);
export const DeveloperAppsPage = lazy(() =>
  import("@/pages/developer-apps").then((m) => ({
    default: m.DeveloperAppsPage,
  })),
);
export const DeveloperAppDetailPage = lazy(() =>
  import("@/pages/developer-app-detail").then((m) => ({
    default: m.DeveloperAppDetailPage,
  })),
);
export const TriggersPage = lazy(() =>
  import("@/pages/triggers").then((m) => ({ default: m.TriggersPage })),
);
export const IntegrationGuidePage = lazy(() =>
  import("@/pages/integration-guide").then((m) => ({
    default: m.IntegrationGuidePage,
  })),
);
export const OAuthConsentPage = lazy(() =>
  import("@/pages/oauth-consent").then((m) => ({
    default: m.OAuthConsentPage,
  })),
);
export const OAuthConsentPreviewPage = import.meta.env.DEV
  ? lazy(() =>
      import("@/pages/oauth-consent-preview").then((m) => ({
        default: m.OAuthConsentPreviewPage,
      })),
    )
  : () => null;
export const OAuthErrorPage = lazy(() =>
  import("@/pages/oauth-error").then((m) => ({ default: m.OAuthErrorPage })),
);
export const PrivacyPage = lazy(() =>
  import("@/pages/privacy").then((m) => ({ default: m.PrivacyPage })),
);
export const TermsPage = lazy(() =>
  import("@/pages/terms").then((m) => ({ default: m.TermsPage })),
);
export const DataDeletionPage = lazy(() =>
  import("@/pages/data-deletion").then((m) => ({
    default: m.DataDeletionPage,
  })),
);
export const ApprovalHistoryPage = lazy(() =>
  import("@/pages/approval-history").then((m) => ({
    default: m.ApprovalHistoryPage,
  })),
);
export const ApprovalGrantsPage = lazy(() =>
  import("@/pages/approval-grants").then((m) => ({
    default: m.ApprovalGrantsPage,
  })),
);
export const NodesPage = lazy(() =>
  import("@/pages/nodes").then((m) => ({ default: m.NodesPage })),
);
export const NodeDetailPage = lazy(() =>
  import("@/pages/node-detail").then((m) => ({
    default: m.NodeDetailPage,
  })),
);
export const AdminNodesPage = lazy(() =>
  import("@/pages/admin-nodes").then((m) => ({
    default: m.AdminNodesPage,
  })),
);
export const AdminAuditLogPage = lazy(() =>
  import("@/pages/admin-audit-log").then((m) => ({
    default: m.AdminAuditLogPage,
  })),
);
export const AdminInviteCodesPage = lazy(() =>
  import("@/pages/admin-invite-codes").then((m) => ({
    default: m.AdminInviteCodesPage,
  })),
);
export const AdminPlatformCredentialsPage = lazy(() =>
  import("./admin-platform-credentials").then((m) => ({
    default: m.AdminPlatformCredentialsPage,
  })),
);

export const AdminFeatureFlagsPage = lazy(() =>
  import("@/pages/admin-feature-flags").then((m) => ({
    default: m.AdminFeatureFlagsPage,
  })),
);
export const AdminIntegrityPage = lazy(() =>
  import("@/pages/admin-integrity").then((m) => ({
    default: m.AdminIntegrityPage,
  })),
);
export const AdminCreditsPage = lazy(() =>
  import("@/pages/admin-credits").then((m) => ({
    default: m.AdminCreditsPage,
  })),
);
export const AdminBillingPage = lazy(() =>
  import("@/pages/admin-billing").then((m) => ({ default: m.AdminBillingPage })),
);
export const SshTerminalPage = lazy(() =>
  import("@/pages/ssh-terminal").then((m) => ({
    default: m.SshTerminalPage,
  })),
);
export const KeysPage = lazy(() =>
  import("@/pages/keys").then((m) => ({ default: m.KeysPage })),
);
export const BillingPage = lazy(() =>
  import("@/pages/billing").then((m) => ({ default: m.BillingPage })),
);
export const KeyDetailPage = lazy(() =>
  import("@/pages/key-detail").then((m) => ({ default: m.KeyDetailPage })),
);
export const ChannelBotsPage = lazy(() =>
  import("@/pages/channel-bots").then((m) => ({
    default: m.ChannelBotsPage,
  })),
);
export const ChannelBotSetupPage = lazy(() =>
  import("@/pages/channel-bot-setup").then((m) => ({
    default: m.ChannelBotSetupPage,
  })),
);
export const ChannelBotSetupLinksPage = lazy(() =>
  import("@/pages/channel-bot-setup").then((m) => ({
    default: m.ChannelBotSetupLinksPage,
  })),
);
export const ChannelBotDetailPage = lazy(() =>
  import("@/pages/channel-bot-detail").then((m) => ({
    default: m.ChannelBotDetailPage,
  })),
);
export const ChannelConversationDetailPage = lazy(() =>
  import("@/pages/channel-conversation-detail").then((m) => ({
    default: m.ChannelConversationDetailPage,
  })),
);
export const OrgsPage = lazy(() =>
  import("@/pages/orgs").then((m) => ({ default: m.OrgsPage })),
);
export const OrgDetailPage = lazy(() =>
  import("@/pages/org-detail").then((m) => ({ default: m.OrgDetailPage })),
);
export const OrgServiceAccountDetailPage = lazy(() =>
  import("@/pages/org-service-account-detail").then((m) => ({
    default: m.OrgServiceAccountDetailPage,
  })),
);
export const OrgDeveloperAppDetailPage = lazy(() =>
  import("@/pages/org-developer-app-detail").then((m) => ({
    default: m.OrgDeveloperAppDetailPage,
  })),
);
export const OrgJoinPage = lazy(() =>
  import("@/pages/org-join").then((m) => ({ default: m.OrgJoinPage })),
);
/** @deprecated Prototype article tools are restricted to development. */
export const BlogIndexPage = import.meta.env.DEV ? lazy(() =>
  import("@/pages/blog-index").then((m) => ({ default: m.BlogIndexPage })),
) : () => null;
export const BlogDetailPage = lazy(() =>
  import("@/pages/blog-detail").then((m) => ({ default: m.BlogDetailPage })),
);
/** @deprecated Prototype article tools are restricted to development. */
export const BlogPreviewPage = import.meta.env.DEV ? lazy(() =>
  import("@/pages/blog-preview").then((m) => ({ default: m.BlogPreviewPage })),
) : () => null;
export const DesignSystemPage = lazy(() =>
  import("@/pages/design-system").then((m) => ({
    default: m.DesignSystemPage,
  })),
);
export const DocsIndexPage = lazy(() =>
  import("@/features/docs/docs-index-page").then((m) => ({
    default: m.DocsIndexPage,
  })),
);
export const DocsPage = lazy(() =>
  import("@/features/docs/docs-page").then((m) => ({ default: m.DocsPage })),
);

export const AdminUsagePage = lazy(() =>
  import("@/pages/admin-usage").then((m) => ({ default: m.AdminUsagePage })),
);

export const ServiceOverviewPage = lazy(() =>
  import("@/pages/service-overview").then((module) => ({
    default: module.ServiceOverviewPage,
  })),
);

export const MachineSetupPage = lazy(() =>
  import("./machine-setup").then((m) => ({ default: m.MachineSetupPage })),
);
export const MachinePairPage = lazy(() =>
  import("./machine-setup").then((m) => ({ default: m.MachinePairPage })),
);
export const SavedLoginsPage = lazy(() =>
  import("./saved-logins").then((m) => ({ default: m.SavedLoginsPage })),
);

export const MachineDesktopPage = lazy(() =>
  import("./machine-desktop").then((m) => ({ default: m.MachineDesktopPage })),
);

export const AdminUploadRetentionPage = lazy(() =>
  import("./admin-upload-retention").then((m) => ({
    default: m.AdminUploadRetentionPage,
  })),
);

export const PlatformOnboardingPage = lazy(() => import("./platform-onboarding").then(m => ({default: m.PlatformOnboardingPage})));
export const PlatformBindingReviewPage = lazy(() => import("./platform-onboarding").then(m => ({default: m.PlatformBindingReviewPage})));
export const PlatformSetupsPage = lazy(() => import("./platform-onboarding").then(m => ({default: m.PlatformSetupsPage})));
export const PlatformSetupDetailPage = lazy(() => import("./platform-setup-detail").then(m => ({default: m.PlatformSetupDetailPage})));
export const AdminPlatformBotsPage = lazy(() => import("./admin-platform-bots").then(m => ({default: m.AdminPlatformBotsPage})));

export const AdminCrashReportsPage = lazy(() =>
  import("./admin-crash-reports").then((m) => ({ default: m.AdminCrashReportsPage })),
);
export const AdminCrashReportPage = lazy(() =>
  import("./admin-crash-reports").then((m) => ({ default: m.AdminCrashReportPage })),
);
