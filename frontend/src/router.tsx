import { solutionStartHref } from "./features/website-a/auth-links";
import { validateCliAuthUrl } from "@/pages/cli-auth.helpers";
import { ChannelMetaCallbackPage } from "@/pages/channel-meta-callback";
import { AssistantRouteLayout } from "@/components/assistant/assistant-shell";
import { CmaSessionProvider } from "@/components/assistant/cma-session-provider";
import { FloatingCmaSessions } from "@/components/assistant/cma-session-card";
import { captureGroupInvite } from "./lib/collaboration-invite";
import { stopAppAccessRetries } from "@/lib/app-access-after-press";
import "@/lib/platform-personal-handoff";
import { PersonalLinkPage } from "@/pages/platform-personal-link";
import { onboardingSearch } from "@/schemas/platform-onboarding";
import { parseAutomationSearch } from "@/lib/automation-search";
import {
  parseMachinesSearch,
  parseMachineSetupSearch,
  parseMachinePairSearch,
  parseMachineDesktopSearch,
} from "@/lib/machine-search";
import { ChannelConnectLinkPage } from "@/pages/channel-connect-link";
import { ConnectorContinuationPage } from "@/pages/connector-continuation";
import { normalizeAdminUsageSearch } from "@/schemas/admin-usage";
import { preserveTelegramClaimForLogin } from "@/lib/telegram-claim-handoff";
import { Suspense } from "react";
import { captureUnexpectedNyxbotError } from "@/lib/assistant/error-telemetry";
import { managedConnectPlatform } from "@/lib/channel-platforms";
import {
  channelBotSetupRewrite,
  parseChannelBotSetupPageSearch,
  parseChannelBotSetupSearch,
} from "@/schemas/channel-bot-setup";
import {
  createRouter,
  createRoute,
  createRootRoute,
  Navigate,
  useLocation,
  redirect,
  retainSearchParams,
  Outlet,
} from "@tanstack/react-router";
import { TooltipProvider } from "@/components/ui/tooltip";
import { Toaster } from "@/components/ui/toast";
import { AppNotFound } from "@/components/shared/app-not-found";
import { AppRouteError } from "@/components/shared/app-route-error";
import { AuthLayout } from "@/components/layout/auth-layout";
import { DashboardLayout } from "@/components/layout/dashboard-layout";
import { BillingRouteGuard } from "@/components/billing-route-guard";
import { CreditsDeniedHost } from "@/components/billing/credits-denied-host";
import { billingSearchSchema } from "@/schemas/billing";
import { useAuthStore } from "@/stores/auth-store";
import { FEATURE_FLAG, userHasFeature } from "@/lib/feature-flags";
import {
  canAdminWrite,
  canManageCatalog,
  canManageTools,
  canReadAdminUsage,
  canReadFeatureFlags,
  hasAdminRead,
} from "@/types/api";
import { shouldRedirectFromBilling } from "@/lib/billing-availability";
import { normalizeAdminAuditLogSearch } from "@/lib/admin-audit-log";
import { normalizeAdminOAuthClientSearch } from "@/lib/admin-oauth-clients";
import { validateSettingsSearch, withAccountPanelSearch } from "@/lib/assistant/account-panel-search";
import { parseAssistantSearch } from "@/lib/assistant/search";
import { workspaceChatSearch } from "@/lib/assistant/workspace-chat";
import { workflowAssignments } from "@/lib/assistant/workflow-assignments";
import { ASSISTANT_LAYOUT_ID } from "@/lib/assistant/shell-routes";
import { parseSkillGallerySearch } from "@/lib/assistant/skill-templates";
import { discardUnrelatedSkillSetup } from "@/lib/assistant/skill-template-handoff";
import { resumeAuthReturnTo, workspaceReviewPath } from "@/lib/return-url";
import { parseAuthDeviceSearch } from "@/schemas/auth-device";
import { nyxbotSearchSchema } from "@/schemas/nyxbot-onboarding";
import {
  ADMIN_BILLING_TABS,
  ADMIN_CREDITS_TABS,
  KEY_DETAIL_TABS,
  isValidTab,
} from "@/lib/url-tabs";

import {
  PlatformModelsPage,
  AdminPlatformModelsPage,
  AdminPlatformModelDetailPage,
  ToolsPage,
  AdminToolsPage,
  AdminSkillTemplatesPage,
  ModelPolicyEditor,
  AdminAssistantSystemSkillsPage,
  AdminOwnershipPage,
  PlatformOnboardingPage,
  PlatformBindingReviewPage,
  PlatformSetupsPage,
  PlatformSetupDetailPage,
  AdminPlatformBotsPage,
  LandingPage,
  TestingPage,
  SkillTemplateWelcomePage,
  ActivityPage,
  BillingOfferPage,
  NyxbotOnboardingPage,
  AiSetupPage,
  LoginPage,
  RegisterPage,
  VerifyEmailPage,
  DashboardPage,
  AssistantPage,
  WorkspaceReview,
  ApiKeyDetailPage,
  ServicesPage,
  ServiceListPage,
  ServiceDetailPage,
  ServiceEditPage,
  SettingsPage,
  DevicesBindPage,
  DevicesOnboardPage,
  ProvidersLayout,
  ProvidersPage,
  ProvidersCallbackPage,
  ProviderListPage,
  ProviderDetailPage,
  ProviderEditPage,
  AdminUsersPage,
  AdminUserDetailPage,
  AdminRolesPage,
  AdminRoleDetailPage,
  AdminGroupsPage,
  AdminGroupDetailPage,
  AdminServiceAccountsPage,
  AdminServiceAccountDetailPage,
  AdminOAuthClientsPage,
  ConsentsPage,
  DeveloperAppsPage,
  DeveloperAppDetailPage,
  TriggersPage,
  IntegrationGuidePage,
  OAuthConsentPage,
  OAuthConsentPreviewPage,
  OAuthErrorPage,
  PrivacyPage,
  TermsPage,
  DataDeletionPage,
  ApprovalHistoryPage,
  ApprovalGrantsPage,
  NodesPage,
  MachineDesktopPage,
  NodeDetailPage,
  AdminNodesPage,
  AdminAuditLogPage,
  AdminUsagePage,
  AdminFeatureFlagsPage,
  AdminUploadRetentionPage,
  AdminPlatformCredentialsPage,
  AdminIntegrityPage,
  AdminCrashReportsPage,
  AdminCrashReportPage,
  AdminCreditsPage,
  AdminBillingPage,
  AdminInviteCodesPage,
  CliAuthPage,
  CliPairPage,
  LoginDevicePage,
  LoginAgentKeyPage,
  ConnectLinkPage,
  ConnectLinkReturnPage,
  OAuthLaunchingPage,
  OAuthCompletePage,
  SshTerminalPage,
  KeysPage,
  BillingPage,
  KeyDetailPage,
  ServiceOverviewPage,
  ChannelBotsPage,
  ChannelBotSetupPage,
  ChannelBotSetupLinksPage,
  ChannelBotDetailPage,
  ChannelConversationDetailPage,
  OrgsPage,
  OrgDetailPage,
  OrgServiceAccountDetailPage,
  OrgDeveloperAppDetailPage,
  OrgJoinPage,
  BlogDetailPage,
  DesignSystemPage,
  DocsIndexPage,
  DocsPage,
} from "@/pages/lazy";

// ── Route tree ──

const rootRoute = createRootRoute({
  component: function Root() {
    const review = useLocation({ select: location => !!workspaceReviewPath(location.pathname, "") });
    const page = <Suspense><Outlet /></Suspense>;
    return <TooltipProvider delayDuration={200}>
      {review ? page : <CmaSessionProvider>
        {page}
        <Toaster />
        <CreditsDeniedHost />
        <FloatingCmaSessions />
      </CmaSessionProvider>}
    </TooltipProvider>;
  },
});

const authLayout = createRoute({
  id: "auth",
  getParentRoute: () => rootRoute,
  beforeLoad: ({ location }) => {
    discardUnrelatedSkillSetup(location.pathname, location.searchStr);
    if (isVerifyEmailPath(location.pathname)) return;
    const params = new URLSearchParams(location.searchStr);
    if (location.pathname === "/login" && params.get("direct") === "true") return;
    const { isAuthenticated, isLoading, user } = useAuthStore.getState();
    if (isAuthenticated && !isLoading) {
      const confirmation = params.get("confirm_name");
      if (
        location.pathname === "/register" && user?.social_provider &&
        (confirmation === "provider" || confirmation === "empty")
      ) return;
      if (resumeAuthReturnTo(params.get("return_to") ?? undefined)) return;
      throw redirect({ to: "/assistant" });
    }
  },
  component: AuthLayout,
});

const loginRoute = createRoute({
  path: "/login",
  getParentRoute: () => authLayout,
  validateSearch: (
    search: Record<string, unknown>,
  ): { return_to?: string; code?: string; enable_email?: true } => ({
    ...(typeof search.return_to === "string"
      ? { return_to: search.return_to }
      : {}),
    ...(typeof search.code === "string" &&
    search.code.length > 0 &&
    search.code.length <= 64
      ? { code: search.code }
      : {}),
    ...(search.enable_email === true || search.enable_email === "true"
      ? { enable_email: true as const }
      : {}),
  }),
  component: LoginPage,
});

const creditOfferRoute = createRoute({
  path: "/credits/offers/$id",
  getParentRoute: () => rootRoute,
  component: () => <BillingOfferPage id={creditOfferRoute.useParams().id} />,
});

const activityRoute = createRoute({
  path: "/activity",
  getParentRoute: () => rootRoute,
  component: ActivityPage,
});

const nyxbotOnboardingRoute = createRoute({
  path: "/nyxbot/onboarding",
  getParentRoute: () => rootRoute,
  validateSearch: (search: Record<string, unknown>) =>
    nyxbotSearchSchema.parse(search),
  component: NyxbotOnboardingPage,
});

const testingRoute = createRoute({
  path: "/testing",
  getParentRoute: () => rootRoute,
  validateSearch: parseSkillGallerySearch,
  component: TestingPage,
});

const skillTemplateWelcomeRoute = createRoute({
  path: "welcome",
  getParentRoute: () => testingRoute,
  validateSearch: parseSkillGallerySearch,
  component: SkillTemplateWelcomePage,
});

const registerRoute = createRoute({
  path: "/register",
  getParentRoute: () => authLayout,
  validateSearch: (
    search: Record<string, unknown>,
  ): { return_to?: string; code?: string; confirm_name?: "provider" | "empty"; from?: "mobile" } => ({
    ...(search.from === "mobile" ? { from: "mobile" } : {}),
    ...(search.confirm_name === "provider" || search.confirm_name === "empty"
      ? { confirm_name: search.confirm_name }
      : {}),
    ...(typeof search.return_to === "string"
      ? { return_to: search.return_to }
      : {}),
    ...(typeof search.code === "string" &&
    search.code.length > 0 &&
    search.code.length <= 64
      ? { code: search.code }
      : {}),
  }),
  component: RegisterPage,
});

const verifyEmailRoute = createRoute({
  path: "/verify-email/confirm",
  getParentRoute: () => authLayout,
  component: VerifyEmailPage,
});

export function isVerifyEmailPath(path: string): boolean {
  return path === verifyEmailRoute.fullPath;
}

const oauthConsentRoute = createRoute({
  path: "/oauth-consent",
  getParentRoute: () => rootRoute,
  beforeLoad: () => {
    const { isAuthenticated, isLoading } = useAuthStore.getState();
    if (!isAuthenticated && !isLoading) {
      const returnPath = `${window.location.pathname}${window.location.search}`;
      const returnTo = `${window.location.origin}${returnPath}`;
      window.location.assign(
        `/login?return_to=${encodeURIComponent(returnTo)}`,
      );
      return;
    }
  },
  component: OAuthConsentPage,
});

const oauthConsentPreviewRoute = import.meta.env.DEV
  ? createRoute({
      path: "/oauth-consent-preview",
      getParentRoute: () => rootRoute,
      component: OAuthConsentPreviewPage,
    })
  : null;

const oauthLaunchingRoute = createRoute({
  path: "/oauth-launching",
  getParentRoute: () => rootRoute,
  component: OAuthLaunchingPage,
});

const connectorContinuationRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/connector-continuation/$id",
  component: ConnectorContinuationPage,
});

export const oauthCompleteRoute = createRoute({
  path: "/oauth-complete",
  getParentRoute: () => rootRoute,
  component: OAuthCompletePage,
});

const oauthErrorRoute = createRoute({
  path: "/error",
  getParentRoute: () => rootRoute,
  component: OAuthErrorPage,
});

const privacyRoute = createRoute({
  path: "/privacy",
  getParentRoute: () => rootRoute,
  component: PrivacyPage,
});

const termsRoute = createRoute({
  path: "/terms",
  getParentRoute: () => rootRoute,
  component: TermsPage,
});

const website0Route = createRoute({
  path: "/nyxbot",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const website1Route = createRoute({
  path: "/solutions",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const website2Route = createRoute({
  path: "/solutions/$slug",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const website3Route = createRoute({
  path: "/how-it-works",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const website4Route = createRoute({
  path: "/security",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const website5Route = createRoute({
  path: "/agents",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const website6Route = createRoute({
  path: "/integrations",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const website7Route = createRoute({
  path: "/pricing",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const website8Route = createRoute({
  path: "/contact",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const legacyStartRoute = createRoute({
  path: "/start",
  getParentRoute: () => rootRoute,
  beforeLoad: () => {
    window.location.replace(solutionStartHref(window.location.search));
  },
  component: () => null,
});

const dataDeletionRoute = createRoute({
  path: "/data-deletion",
  getParentRoute: () => rootRoute,
  component: DataDeletionPage,
});

const blogIndexRoute = createRoute({
  path: "/blog",
  getParentRoute: () => rootRoute,
  component: LandingPage,
});

const blogDetailRoute = createRoute({
  path: "/blog/$slug",
  getParentRoute: () => rootRoute,
  component: BlogDetailPage,
});

const blogPreviewRoute = createRoute({
  path: "/preview/$id",
  getParentRoute: () => rootRoute,
  component: AppNotFound,
});

const docsIndexRoute = createRoute({
  path: "/docs",
  getParentRoute: () => rootRoute,
  component: DocsIndexPage,
});

const docsDetailRoute = createRoute({
  path: "/docs/$",
  getParentRoute: () => rootRoute,
  component: DocsPage,
});

const cliAuthRoute = createRoute({
  path: "/cli-auth",
  getParentRoute: () => rootRoute,
  component: CliAuthPage,
});

const cliPairRoute = createRoute({
  path: "/cli/pair",
  getParentRoute: () => rootRoute,
  component: CliPairPage,
});

export const loginAgentKeyRoute = createRoute({
  path: "/login/agent-key",
  getParentRoute: () => rootRoute,
  validateSearch: parseAuthDeviceSearch,
  component: LoginAgentKeyPage,
});

export const loginDeviceRoute = createRoute({
  path: "/login/device",
  getParentRoute: () => rootRoute,
  validateSearch: parseAuthDeviceSearch,
  component: LoginDevicePage,
});

export const loginCodeRoute = createRoute({
  path: "/login/code",
  getParentRoute: () => rootRoute,
  // This page mints a new login code; it has no code input to prefill.
  validateSearch: (): Record<string, never> => ({}),
  component: () => <LoginAgentKeyPage mint />,
});

const channelConnectLinkRoute = createRoute({
  path: "/connect/bot/$token",
  getParentRoute: () => rootRoute,
  validateSearch: (): Record<string, never> => ({}),
  component: ChannelConnectLinkPage,
});

const connectLinkRoute = createRoute({
  path: "/connect/$token",
  getParentRoute: () => rootRoute,
  validateSearch: (): Record<string, never> => ({}),
  component: ConnectLinkPage,
});

const connectLinkReturnRoute = createRoute({
  path: "/connect/return/$linkId",
  getParentRoute: () => rootRoute,
  component: ConnectLinkReturnPage,
});

const sshTerminalRoute = createRoute({
  path: "/ssh/$serviceId/terminal",
  getParentRoute: () => rootRoute,
  beforeLoad: () => {
    const { isAuthenticated, isLoading } = useAuthStore.getState();
    if (!isAuthenticated && !isLoading) {
      throw redirect({ to: "/login" });
    }
  },
  component: SshTerminalPage,
});

// Shared by authenticated pages outside DashboardLayout. Keep this auth
// mirror aligned with dashboardLayout.beforeLoad below.
//
// The assistant surface is deliberately not flag-gated here: both a reactive
// component guard and a server-verified beforeLoad gate raced the auth store
// (boot `checkAuth`, transient 401 `setUser(null)`) and bounced users whose
// permission had simply not loaded yet. Reachability is nav-level only (the
// sidebar link honours the flag) and the backend authorizes every API call.
const standaloneAuthBeforeLoad = async ({
  location,
}: {
  location: { pathname: string; searchStr: string };
}) => {
  captureGroupInvite();
  if (import.meta.env.DEV) {
    const { isMockMode, getMockUser } = await import("./lib/mock-data");
    if (isMockMode()) {
      const store = useAuthStore.getState();
      if (!store.user) {
        store.setUser(getMockUser() as import("./types/api").User);
      }
      return;
    }
  }

  const { isAuthenticated, isLoading } = useAuthStore.getState();
  if (!isAuthenticated && !isLoading) {
    const returnPath = `${location.pathname}${location.searchStr}`;
    const returnTo = `${window.location.origin}${returnPath}`;
    throw redirect({ to: "/login", search: { return_to: returnTo } });
  }
};

const assistantLayout = createRoute({
  id: ASSISTANT_LAYOUT_ID,
  getParentRoute: () => rootRoute,
  component: () => <AssistantRouteLayout><Outlet /></AssistantRouteLayout>,
});

const assistantRoute = createRoute({
  path: "/assistant",
  onError: (error) => captureUnexpectedNyxbotError(error, "/assistant"),
  onCatch: (error) => captureUnexpectedNyxbotError(error, "/assistant"),
  getParentRoute: () => assistantLayout,
  // Shared with AssistantPage so the router and the page agree on what
  // `?draft` means; a param dropped here makes the optimistic "New chat"
  // navigation a silent no-op.
  validateSearch: parseAssistantSearch,
  beforeLoad: standaloneAuthBeforeLoad,
  component: AssistantPage,
});

const assistantLearnRoute = createRoute({
  path: "/assistant/learn",
  onError: (error) => captureUnexpectedNyxbotError(error, "/assistant/learn"),
  onCatch: (error) => captureUnexpectedNyxbotError(error, "/assistant/learn"),
  getParentRoute: () => assistantLayout,
  validateSearch: withAccountPanelSearch(() => ({})),
  beforeLoad: standaloneAuthBeforeLoad,
  component: () => <AssistantPage view="learn" />,
});

const assistantPluginsRoute = createRoute({
  path: "/assistant/plugins",
  onError: (error) => captureUnexpectedNyxbotError(error, "/assistant/plugins"),
  onCatch: (error) => captureUnexpectedNyxbotError(error, "/assistant/plugins"),
  getParentRoute: () => assistantLayout,
  validateSearch: withAccountPanelSearch(() => ({})),
  beforeLoad: standaloneAuthBeforeLoad,
  component: () => <AssistantPage view="plugins" />,
});

const assistantApprovalsRoute = createRoute({
  path: "/assistant/approvals",
  onError: (error) => captureUnexpectedNyxbotError(error, "/assistant/approvals"),
  onCatch: (error) => captureUnexpectedNyxbotError(error, "/assistant/approvals"),
  getParentRoute: () => assistantLayout,
  validateSearch: withAccountPanelSearch(() => ({})),
  beforeLoad: standaloneAuthBeforeLoad,
  component: () => <AssistantPage view="approvals" />,
});

const workspaceReviewRoute = createRoute({
  path: "/assistant/review/$kind/$id",
  getParentRoute: () => rootRoute,
  component: function ReviewRoute() {
    const { kind, id } = workspaceReviewRoute.useParams();
    const { pathname, searchStr } = useLocation();
    const path = workspaceReviewPath(pathname, searchStr);
    const { user, isLoading, isAuthenticated } = useAuthStore();
    if (!path || (kind !== "requests" && kind !== "plans") || window.top !== window.self) return <AppNotFound />;
    if (isLoading) return null;
    if (!isAuthenticated || !user) return <Navigate to="/login" replace search={{ return_to: window.location.origin + path }} />;
    return <WorkspaceReview key={user.id + path} kind={kind} id={id} popup={path.endsWith("?popup=1")} user={user} />;
  },
});

const assistantWorkspaceRequestRoute = createRoute({
  path: "/assistant/workspace-requests/$id",
  getParentRoute: () => assistantLayout,
  validateSearch: withAccountPanelSearch(() => ({})),
  beforeLoad: standaloneAuthBeforeLoad,
  component: function WorkspaceRequestRoute() {
    const enabled = useAuthStore(state => state.isAuthenticated &&
      userHasFeature(state.user, FEATURE_FLAG.ASSISTANT_WORKSPACE_REQUESTS));
    return enabled ? <AssistantPage view="workspace-request" /> : <AppNotFound />;
  },
});

const dashboardLayout = createRoute({
  id: "dashboard",
  getParentRoute: () => rootRoute,
  beforeLoad: async ({ location }) => {
    if (import.meta.env.DEV) {
      const { isMockMode, getMockUser } = await import("./lib/mock-data");
      if (isMockMode()) {
        const store = useAuthStore.getState();
        if (!store.user) {
          store.setUser(getMockUser() as import("./types/api").User);
        }
        return;
      }
    }
    const { isAuthenticated, isLoading } = useAuthStore.getState();
    if (!isAuthenticated && !isLoading) {
      // Preserve the requested route (e.g. `/dashboard` or `/orgs/join/<nonce>`) so sign-in can
      // resume it. `onLoginSubmit` in auth-flow.tsx and the backend
      // social-login `return_to` cookie both accept an absolute URL on
      // this origin. Only the root uses the default post-login destination.
      preserveTelegramClaimForLogin();
      const returnPath = `${location.pathname}${location.searchStr}`;
      if (returnPath !== "/") {
        const returnTo = `${window.location.origin}${returnPath}`;
        throw redirect({ to: "/login", search: { return_to: returnTo } });
      }
      throw redirect({ to: "/login" });
    }
  },
  component: DashboardLayout,
});

const landingRoute = createRoute({
  path: "/",
  getParentRoute: () => rootRoute,
  beforeLoad: () => {
    if (
      import.meta.env.DEV &&
      new URLSearchParams(window.location.search).has("mock")
    ) {
      throw redirect({ to: "/dashboard", search: { mock: "" } });
    }
    const { isAuthenticated, isLoading } = useAuthStore.getState();
    if (isAuthenticated && !isLoading) {
      throw redirect({ to: "/assistant" });
    }
  },
  component: LandingPage,
});

const dashboardIndexRoute = createRoute({
  path: "/dashboard",
  getParentRoute: () => dashboardLayout,
  component: DashboardPage,
});

const apiKeysRedirectRoute = createRoute({
  path: "/api-keys",
  getParentRoute: () => dashboardLayout,
  beforeLoad: () => {
    throw redirect({ to: "/keys", search: { tab: "nyxid" } });
  },
  component: () => null,
});

// -- Redirect old paths --

const toolsRoute = createRoute({
  path: "/tools",
  getParentRoute: () => dashboardLayout,
  component: ToolsPage,
});
export const adminToolsRoute = createRoute({
  path: "/admin/tools",
  getParentRoute: () => dashboardLayout,
  beforeLoad: () => {
    if (!canManageTools(useAuthStore.getState().user))
      throw redirect({ to: "/tools" });
  },
  component: AdminToolsPage,
});

export const servicesRedirectRoute = createRoute({
  path: "/services",
  getParentRoute: () => dashboardLayout,
  beforeLoad: async () => {
    const { user } = useAuthStore.getState();
    if (
      canManageCatalog(user) ||
      canManageTools(user) ||
      hasAdminRead(user)
    ) {
      return;
    }
    throw redirect({ to: "/keys", search: {} });
  },
  component: ServicesPage,
});

const servicesIndexRoute = createRoute({
  path: "/",
  getParentRoute: () => servicesRedirectRoute,
  component: ServiceListPage,
});

const serviceDetailRoute = createRoute({
  path: "$serviceId",
  getParentRoute: () => servicesRedirectRoute,
  component: ServiceDetailPage,
});

const serviceEditRoute = createRoute({
  path: "$serviceId/edit",
  getParentRoute: () => servicesRedirectRoute,
  component: ServiceEditPage,
});

const connectionsRedirectRoute = createRoute({
  path: "/connections",
  getParentRoute: () => dashboardLayout,
  beforeLoad: () => {
    throw redirect({ to: "/keys", search: {} });
  },
  component: () => null,
});

export const providersRedirectRoute = createRoute({
  path: "/providers",
  getParentRoute: () => dashboardLayout,
  beforeLoad: ({ location }) => {
    // The backend's OAuth callback redirects every authenticated user here
    // with ?status=error&message=... on account mismatch (issue #695).
    // ProvidersCallbackPage must render for non-admins too; otherwise the
    // actionable error stored by issue #651 never reaches the user.
    if (location.pathname === "/providers/callback") {
      return;
    }
    const { user } = useAuthStore.getState();
    if (canManageCatalog(user)) {
      return;
    }
    throw redirect({ to: "/keys", search: {} });
  },
  component: ProvidersLayout,
});

const providersIndexRoute = createRoute({
  path: "/",
  getParentRoute: () => providersRedirectRoute,
  component: ProvidersPage,
});

const providersCallbackRoute = createRoute({
  path: "callback",
  getParentRoute: () => providersRedirectRoute,
  component: ProvidersCallbackPage,
});

const providerManageRoute = createRoute({
  path: "manage",
  getParentRoute: () => providersRedirectRoute,
  component: ProviderListPage,
});

const providerDetailRoute = createRoute({
  path: "$providerId",
  getParentRoute: () => providersRedirectRoute,
  component: ProviderDetailPage,
});

const providerEditRoute = createRoute({
  path: "$providerId/edit",
  getParentRoute: () => providersRedirectRoute,
  component: ProviderEditPage,
});

const settingsRoute = createRoute({
  path: "/settings",
  getParentRoute: () => dashboardLayout,
  component: SettingsPage,
  validateSearch: validateSettingsSearch,
});

const devicesBindRoute = createRoute({
  path: "/settings/devices/bind",
  getParentRoute: () => dashboardLayout,
  validateSearch: (
    search: Record<string, unknown>,
  ): { user_code?: string } => ({
    ...(typeof search.user_code === "string" &&
    search.user_code.length > 0 &&
    search.user_code.length <= 32
      ? { user_code: search.user_code }
      : {}),
  }),
  component: DevicesBindPage,
});

const devicesOnboardRoute = createRoute({
  path: "/devices/onboard",
  getParentRoute: () => dashboardLayout,
  component: DevicesOnboardPage,
});

const settingsDevicesOnboardRoute = createRoute({
  path: "/settings/devices/onboard",
  getParentRoute: () => dashboardLayout,
  beforeLoad: () => {
    throw redirect({ to: "/devices/onboard" });
  },
  component: () => null,
});

const guideRoute = createRoute({
  path: "/guide",
  getParentRoute: () => dashboardLayout,
  // Legacy path — content moved to the public /docs site (Web + Concepts).
  beforeLoad: () => {
    throw redirect({ to: "/docs" });
  },
  component: () => null,
});

const consentsRoute = createRoute({
  path: "/settings/consents",
  getParentRoute: () => dashboardLayout,
  component: ConsentsPage,
  validateSearch: (search: Record<string, unknown>): { tab?: string } => ({
    ...(typeof search.tab === "string" ? { tab: search.tab } : {}),
  }),
});

const authorizationsRedirectRoute = createRoute({
  path: "/settings/authorizations",
  getParentRoute: () => dashboardLayout,
  beforeLoad: () => {
    throw redirect({
      to: "/settings/consents",
      search: { tab: "authorizations" },
    });
  },
});

const developerAppsRoute = createRoute({
  path: "/developer/apps",
  getParentRoute: () => dashboardLayout,
  component: DeveloperAppsPage,
});

const developerAppDetailRoute = createRoute({
  path: "/developer/apps/$clientId",
  getParentRoute: () => dashboardLayout,
  component: DeveloperAppDetailPage,
});

const automationsRoute = createRoute({
  path: "/automations",
  getParentRoute: () => rootRoute,
  validateSearch: parseAutomationSearch,
  beforeLoad: async (context) => {
    await standaloneAuthBeforeLoad(context);
    throw redirect({
      to: "/assistant/automations",
      search: parseAutomationSearch(context.search),
      replace: true,
    });
  },
});

const assistantAutomationsRoute = createRoute({
  path: "/assistant/automations",
  onError: (error) => captureUnexpectedNyxbotError(error, "/assistant/automations"),
  onCatch: (error) => captureUnexpectedNyxbotError(error, "/assistant/automations"),
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  validateSearch: withAccountPanelSearch(parseAutomationSearch),
  component: () => <AssistantPage view="automations" />,
});

const assistantWorkspacesRoute = createRoute({
  path: "/assistant/workspaces",
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  validateSearch: withAccountPanelSearch((search: Record<string, unknown>): {
    workspace?: string; recurring?: string; item?: string; ask?: string; comment?: string; map?: "team" | "work"; tree?: true; activity?: 1; workflows?: 1; step?: string; example?: "all_good" | "changes_once"; run?: string; contract?: string; version?: number; assign?: string; builtin?: string; board?: 1; settings?: 1; chat?: string;
  } => ({
    ...(typeof search.chat === "string" && workspaceChatSearch(search.chat) ? { chat: search.chat } : {}),
    ...(typeof search.comment === "string" ? { comment: search.comment } : {}),
    ...(typeof search.ask === "string" ? { ask: search.ask } : {}),
    ...(typeof search.recurring === "string" ? { recurring: search.recurring } : {}),
    ...(search.workflows === 1 ? {
      workflows: 1 as const,
      ...(typeof search.step === "string" && /^[^\p{Cc}\p{Bidi_Control}]{1,256}$/u.test(search.step) ? { step: search.step } : {}),
      ...(search.example === "all_good" || search.example === "changes_once" ? { example: search.example } : {}),
      ...(typeof search.run === "string" && /^wrk_[0-7][0-9a-hjkmnp-tv-z]{25}$/.test(search.run) ? { run: search.run } : {}),
      ...(typeof search.contract === "string" && /^ctr_[0-7][0-9a-hjkmnp-tv-z]{25}$/.test(search.contract)
          ? { contract: search.contract, ...(typeof search.version === "number" && Number.isSafeInteger(search.version) &&
            search.version >= 1 && search.version <= 4294967295 ? { version: search.version,
              ...(!search.run && typeof search.assign === "string" && workflowAssignments(search.assign) ? { assign: search.assign } : {}) } : {}) }
          : !search.run && typeof search.builtin === "string" && /^[a-z0-9_-]{1,64}$/.test(search.builtin) ? { builtin: search.builtin } : {}),
    } : {}),
    ...(search.activity === 1 ? { activity: 1 as const } : {}),
    ...(search.settings === 1 ? { settings: 1 as const } : {}),
    ...(search.board === 1 ? { board: 1 as const } : {}),
    ...(search.map === "team" || search.map === "work" ? { map: search.map } : {}),
    ...(search.tree === true ? { tree: true } : {}),
    ...(typeof search.workspace === "string" ? { workspace: search.workspace } : {}),
    ...(typeof search.item === "string" ? { item: search.item } : {}),
  })),
  search: { middlewares: [retainSearchParams<{ chat?: string }>(["chat"])] },
  component: () => <AssistantPage view="workspaces" />,
});

const assistantWorkspaceShareRoute = createRoute({
  path: "/assistant/workspaces/share",
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  validateSearch: withAccountPanelSearch((search) => ({
    ...(typeof search.workspace === "string" ? { workspace: search.workspace } : {}),
    ...(typeof search.client_id === "string" ? { client_id: search.client_id } : {}),
    ...(typeof search.return_to === "string" ? { return_to: search.return_to } : {}),
  })),
  component: () => <AssistantPage view="workspace-share" />,
});

const assistantWorkspaceAgentRoute = createRoute({
  path: "/assistant/workspaces/agent",
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  validateSearch: (search: Record<string, unknown>) => ({
    ...(typeof search.agent === "string" ? { agent: search.agent } : {}),
    ...(search.tab !== undefined ? { tab: typeof search.tab === "string" ? search.tab : "" } : {}),
    ...(typeof search.client_id === "string" ? { client_id: search.client_id } : {}),
    ...(typeof search.return_to === "string" ? { return_to: search.return_to } : {}),
  }),
  component: () => <AssistantPage view="workspace-agent" />,
});

const assistantMachinesRoute = createRoute({
  path: "/assistant/machines",
  onError: (error) => captureUnexpectedNyxbotError(error, "/assistant/machines"),
  onCatch: (error) => captureUnexpectedNyxbotError(error, "/assistant/machines"),
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  validateSearch: withAccountPanelSearch(parseMachinesSearch),
  component: () => <AssistantPage view="machines" />,
});

const assistantSandboxesRoute = createRoute({
  path: "/assistant/sandboxes",
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  component: () => <AssistantPage view="sandboxes" />,
});
const assistantSandboxDetailRoute = createRoute({
  path: "/assistant/sandboxes/$sandboxId",
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  component: () => <AssistantPage view="sandbox-detail" />,
});
const assistantCmaAgentRoute = createRoute({
  path: "/assistant/cma-agents/$agentId",
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  validateSearch: (search: Record<string, unknown>): { response?: string; tab?: "desktop" } => ({
    ...(typeof search.response === "string" && /^[A-Za-z0-9_-]{1,256}$/.test(search.response) ? { response: search.response } : {}),
    ...(search.tab === "desktop" ? { tab: "desktop" as const } : {}),
  }),
  component: () => <AssistantPage view="cma-agent" />,
});

const triggersRoute = createRoute({
  path: "/triggers",
  getParentRoute: () => dashboardLayout,
  component: TriggersPage,
});

const integrationGuideRoute = createRoute({
  path: "/integration-guide",
  getParentRoute: () => dashboardLayout,
  component: IntegrationGuidePage,
  validateSearch: (search: Record<string, unknown>): { tab?: string } => ({
    ...(typeof search.tab === "string" ? { tab: search.tab } : {}),
  }),
});

const aiSetupRoute = createRoute({
  path: "/ai-setup",
  getParentRoute: () => dashboardLayout,
  component: AiSetupPage,
  validateSearch: (
    search: Record<string, unknown>,
  ): { skill?: string; tool?: string } => ({
    ...(typeof search.skill === "string" ? { skill: search.skill } : {}),
    ...(typeof search.tool === "string" ? { tool: search.tool } : {}),
  }),
});

const designSystemRoute = createRoute({
  path: "/design-system",
  getParentRoute: () => rootRoute,
  component: DesignSystemPage,
});

const notificationSettingsRoute = createRoute({
  path: "/approvals/settings",
  getParentRoute: () => dashboardLayout,
  beforeLoad: () => {
    throw redirect({ to: "/settings", search: { tab: "notifications" }, replace: true });
  },
});

const approvalHistoryRoute = createRoute({
  path: "/approvals/history",
  getParentRoute: () => dashboardLayout,
  component: ApprovalHistoryPage,
});

const approvalGrantsRoute = createRoute({
  path: "/approvals/grants",
  getParentRoute: () => dashboardLayout,
  component: ApprovalGrantsPage,
});

const nodesRoute = createRoute({
  path: "/nodes",
  getParentRoute: () => dashboardLayout,
  component: NodesPage,
});

const machineDesktopRoute = createRoute({
  path: "/assistant/machines/$nodeId/desktop",
  onError: (error) => captureUnexpectedNyxbotError(error, "/assistant/machines/$nodeId/desktop"),
  onCatch: (error) => captureUnexpectedNyxbotError(error, "/assistant/machines/$nodeId/desktop"),
  getParentRoute: () => rootRoute,
  beforeLoad: standaloneAuthBeforeLoad,
  component: MachineDesktopPage,
  validateSearch: parseMachineDesktopSearch,
});

const machineSetupRoute = createRoute({
  path: "/assistant/machines/new",
  onError: (error) => captureUnexpectedNyxbotError(error, "/assistant/machines/new"),
  onCatch: (error) => captureUnexpectedNyxbotError(error, "/assistant/machines/new"),
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  component: () => <AssistantPage view="machine-setup" />,
  validateSearch: withAccountPanelSearch(parseMachineSetupSearch),
});
const machinePairRoute = createRoute({
  path: "/assistant/machines/pair",
  onError: (error) => captureUnexpectedNyxbotError(error, "/assistant/machines/pair"),
  onCatch: (error) => captureUnexpectedNyxbotError(error, "/assistant/machines/pair"),
  getParentRoute: () => assistantLayout,
  beforeLoad: standaloneAuthBeforeLoad,
  component: () => <AssistantPage view="machine-pair" />,
  validateSearch: withAccountPanelSearch(parseMachinePairSearch),
});

const nodeDetailRoute = createRoute({
  path: "/nodes/$nodeId",
  getParentRoute: () => dashboardLayout,
  component: NodeDetailPage,
});

const platformModelsRoute = createRoute({ path: "models", getParentRoute: () => dashboardLayout, component: PlatformModelsPage });

const keysRoute = createRoute({
  path: "/keys",
  getParentRoute: () => dashboardLayout,
  // Whitelist the known search params. TanStack Router strips any
  // field this validator doesn't emit, so the cli-pair handoff
  // `/keys?tab=services&slug=<catalog-slug>` needs `slug` here
  // or `useSearch()` inside `KeysPage` will never observe it and
  // the auto-open-AddKeyDialog flow silently degrades to the
  // generic catalog grid. `action` is whitelisted for the same
  // reason — the dashboard deep-links `/keys?action=add-service`,
  // `/keys?action=create-key`, and `/keys?action=setup-agent` to auto-open
  // the existing add/create dialogs. `service` preselects a least-privilege
  // service scope in the Agent Key create dialog.
  validateSearch: (
    search: Record<string, unknown>,
  ): { tab?: string; slug?: string; action?: string; service?: string; view?: string; pool?: string; org?: string; keyRequest?: string } => ({
    ...(typeof search.keyRequest === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(search.keyRequest)
      ? { keyRequest: search.keyRequest } : {}),
    ...(import.meta.env.DEV && search.view === "routing" ? { view: "routing" } : {}),
    ...(typeof search.tab === "string" ? { tab: search.tab } : {}),
    ...(typeof search.slug === "string" && search.slug.length > 0
      ? { slug: search.slug }
      : {}),
    ...(typeof search.action === "string" ? { action: search.action } : {}),
    ...(typeof search.service === "string" && search.service.length > 0
      ? { service: search.service }
      : {}),
    ...(typeof search.pool === "string" && search.pool.length > 0 && search.pool.length <= 128
      ? { pool: search.pool } : {}),
    ...(typeof search.org === "string" && search.org.length > 0 && search.org.length <= 128
      ? { org: search.org } : {}),
  }),
  component: KeysPage,
});

const billingRoute = createRoute({
  path: "/billing",
  getParentRoute: () => dashboardLayout,
  validateSearch: (search: Record<string, unknown>) =>
    billingSearchSchema.parse(search),
  beforeLoad: () => {
    const { isLoading, user } = useAuthStore.getState();
    if (shouldRedirectFromBilling({ isLoading, user })) {
      throw redirect({ to: "/dashboard" });
    }
  },
  component: () => (
    <BillingRouteGuard>
      <BillingPage />
    </BillingRouteGuard>
  ),
});

const serviceOverviewRoute = createRoute({
  path: "/keys/services/$groupId",
  getParentRoute: () => dashboardLayout,
  component: ServiceOverviewPage,
});

const keyDetailRoute = createRoute({
  path: "/keys/$keyId",
  getParentRoute: () => dashboardLayout,
  component: KeyDetailPage,
  validateSearch: (search: Record<string, unknown>): { tab?: string; provider_status?: string; message?: string } => ({
    ...(isValidTab(search.tab, KEY_DETAIL_TABS) ? { tab: search.tab } : {}),
    ...(typeof search.provider_status === "string" ? { provider_status: search.provider_status } : {}),
    ...(typeof search.message === "string" ? { message: search.message } : {}),
  }),
});

const apiKeyDetailRoute = createRoute({
  path: "/keys/api-key/$keyId",
  validateSearch: (
    search: Record<string, unknown>,
  ): { grant_service?: string } => ({
    grant_service:
      typeof search.grant_service === "string"
        ? search.grant_service
        : undefined,
  }),
  getParentRoute: () => dashboardLayout,
  component: ApiKeyDetailPage,
});

export const platformOnboardingRoute = createRoute({path: "/onboarding", getParentRoute: () => rootRoute, validateSearch: onboardingSearch, component: PlatformOnboardingPage});
export const platformBindingReviewRoute = createRoute({path: "/onboarding/link", getParentRoute: () => rootRoute, validateSearch: onboardingSearch, component: PlatformBindingReviewPage});
export const platformPersonalLinkRoute = createRoute({path: "/nyxbot/link", getParentRoute: () => rootRoute, validateSearch: () => ({}), component: PersonalLinkPage});
export const platformSetupsRoute = createRoute({path: "/onboarding/setups", getParentRoute: () => dashboardLayout, validateSearch: onboardingSearch, component: PlatformSetupsPage});
export const platformSetupDetailRoute = createRoute({path: "/onboarding/setups/$setupId", getParentRoute: () => dashboardLayout, component: PlatformSetupDetailPage});

const channelBotsRoute = createRoute({
  path: "/channel-bots",
  validateSearch: (
    search: Record<string, unknown>,
  ): {
    connect?: ReturnType<typeof managedConnectPlatform>;
    label?: string;
    target_org_id?: string;
    request_id?: string;
    claim_entry?: boolean;
  } => ({
    connect: managedConnectPlatform(search.connect),
    claim_entry:
      search.claim_entry === true || search.claim_entry === "true"
        ? true
        : undefined,
    ...parseChannelBotSetupSearch(search),
  }),
  getParentRoute: () => dashboardLayout,
  component: ChannelBotsPage,
});

const channelBotSetupLinksRoute = createRoute({
  path: "/channel-bots/connect",
  getParentRoute: () => dashboardLayout,
  component: ChannelBotSetupLinksPage,
});

export const channelBotSetupRoute = createRoute({
  path: "/channel-bots/connect/$platform",
  getParentRoute: () => rootRoute,
  beforeLoad: standaloneAuthBeforeLoad,
  validateSearch: parseChannelBotSetupPageSearch,
  component: ChannelBotSetupPage,
});

const channelMetaCallbackRoute = createRoute({
  path: "/channel-bots/meta-callback/$platform",
  getParentRoute: () => rootRoute,
  component: ChannelMetaCallbackPage,
});

const channelBotDetailRoute = createRoute({
  path: "/channel-bots/$botId",
  getParentRoute: () => dashboardLayout,
  component: ChannelBotDetailPage,
});

const channelConversationDetailRoute = createRoute({
  path: "/channel-bots/$botId/conversations/$conversationId",
  getParentRoute: () => dashboardLayout,
  component: ChannelConversationDetailPage,
});

const orgsRoute = createRoute({
  path: "/orgs",
  getParentRoute: () => dashboardLayout,
  component: OrgsPage,
});

const orgDetailRoute = createRoute({
  path: "/orgs/$orgId",
  getParentRoute: () => dashboardLayout,
  component: OrgDetailPage,
  validateSearch: (search: Record<string, unknown>): { tab?: string } => ({
    ...(typeof search.tab === "string" ? { tab: search.tab } : {}),
  }),
});

const orgServiceAccountDetailRoute = createRoute({
  path: "/orgs/$orgId/service-accounts/$saId",
  getParentRoute: () => dashboardLayout,
  component: OrgServiceAccountDetailPage,
});

const orgDeveloperAppDetailRoute = createRoute({
  path: "/orgs/$orgId/developer-apps/$clientId",
  getParentRoute: () => dashboardLayout,
  component: OrgDeveloperAppDetailPage,
});

const orgJoinRoute = createRoute({
  path: "/orgs/join/$nonce",
  getParentRoute: () => dashboardLayout,
  component: OrgJoinPage,
});

const adminLayout = createRoute({
  path: "/admin",
  getParentRoute: () => dashboardLayout,
  beforeLoad: ({ location }) => {
    const { user, isAuthenticated, isLoading } = useAuthStore.getState();
    if (!isAuthenticated && !isLoading) {
      throw redirect({ to: "/login" });
    }
    if (isLoading || hasAdminRead(user)) return;
    const usagePath =
      location.pathname === "/admin/usage" ||
      location.pathname === "/admin/analytics";
    const flagsPath = location.pathname === "/admin/feature-flags";
    if (
      (usagePath && canReadAdminUsage(user)) ||
      (flagsPath && canReadFeatureFlags(user))
    )
      return;
    if (canReadFeatureFlags(user))
      throw redirect({ to: "/admin/feature-flags" });
    if (canReadAdminUsage(user)) throw redirect({ to: "/admin/usage" });
    throw redirect({ to: "/dashboard" });
  },
  component: () => <Outlet />,
});

export const adminPlatformBotsRoute = createRoute({path: "platform-bots", getParentRoute: () => adminLayout, beforeLoad: () => {
  const {user, isLoading} = useAuthStore.getState();
  if (!isLoading && !canAdminWrite(user)) throw redirect({to: "/dashboard"});
}, component: AdminPlatformBotsPage});

const adminUsersRoute = createRoute({
  path: "users",
  getParentRoute: () => adminLayout,
  component: AdminUsersPage,
});

const adminUserDetailRoute = createRoute({
  path: "users/$userId",
  getParentRoute: () => adminLayout,
  component: AdminUserDetailPage,
});

const adminRolesRoute = createRoute({
  path: "roles",
  getParentRoute: () => adminLayout,
  component: AdminRolesPage,
});

const adminRoleDetailRoute = createRoute({
  path: "roles/$roleId",
  getParentRoute: () => adminLayout,
  component: AdminRoleDetailPage,
});

const adminGroupsRoute = createRoute({
  path: "groups",
  getParentRoute: () => adminLayout,
  component: AdminGroupsPage,
});

const adminGroupDetailRoute = createRoute({
  path: "groups/$groupId",
  getParentRoute: () => adminLayout,
  component: AdminGroupDetailPage,
});

const adminServiceAccountsRoute = createRoute({
  path: "service-accounts",
  getParentRoute: () => adminLayout,
  component: AdminServiceAccountsPage,
});

const adminServiceAccountDetailRoute = createRoute({
  path: "service-accounts/$saId",
  getParentRoute: () => adminLayout,
  component: AdminServiceAccountDetailPage,
});

const adminOAuthClientsRoute = createRoute({
  path: "oauth-clients",
  getParentRoute: () => adminLayout,
  component: AdminOAuthClientsPage,
  validateSearch: normalizeAdminOAuthClientSearch,
});

const adminOwnershipRoute = createRoute({
  path: "ownership",
  getParentRoute: () => adminLayout,
  component: AdminOwnershipPage,
});

const adminNodesRoute = createRoute({
  path: "nodes",
  getParentRoute: () => adminLayout,
  component: AdminNodesPage,
});

const adminAuditLogRoute = createRoute({
  path: "audit-log",
  getParentRoute: () => adminLayout,
  component: AdminAuditLogPage,
  validateSearch: normalizeAdminAuditLogSearch,
});

const adminAnalyticsRoute = createRoute({
  path: "analytics",
  getParentRoute: () => adminLayout,
  beforeLoad: ({ search }) => {
    throw redirect({
      to: "/admin/usage",
      search: { ...search, tab: "dashboard" },
      replace: true,
    });
  },
  validateSearch: (search: Record<string, unknown>) => usagePageSearch(search),
});

function usagePageSearch(search: Record<string, unknown>): Partial<
  Pick<
    ReturnType<typeof normalizeAdminUsageSearch>,
    "sort" | "metric" | "page" | "per_page"
  >
> & {
  tab?: "dashboard" | "list" | "nyxbot";
  sample?: "overview" | "operations" | "explorer";
  mock?: string;
} {
  const { sort, metric, page, per_page } = normalizeAdminUsageSearch(search);
  return {
    sort,
    metric,
    page,
    per_page,
    tab: search.tab === "nyxbot"
      ? ("nyxbot" as const)
      : search.tab === "list" ? ("list" as const) : ("dashboard" as const),
    sample:
      import.meta.env.DEV &&
      import.meta.env.MODE === "test" &&
      ["overview", "operations", "explorer"].includes(String(search.sample))
        ? (search.sample as "overview" | "operations" | "explorer")
        : undefined,
    mock: import.meta.env.DEV && search.mock ? String(search.mock) : undefined,
  };
}
const adminUsageRoute = createRoute({
  path: "usage",
  getParentRoute: () => adminLayout,
  component: AdminUsagePage,
  validateSearch: usagePageSearch,
  beforeLoad: ({ search, location }) => {
    const { user, isLoading } = useAuthStore.getState();
    if (!isLoading && search.tab === "nyxbot" && !canReadAdminUsage(user)) {
      throw redirect({ to: "/admin/usage", search: { ...search, tab: "dashboard" }, replace: true });
    }
    const params = new URLSearchParams(location.searchStr);
    if (
      ["period", "from", "to", "user", "service"].some((key) => params.has(key))
    ) {
      throw redirect({
        to: "/admin/usage",
        search: usagePageSearch(search),
        replace: true,
      });
    }
  },
});

const adminCrashReportsRoute = createRoute({
  path: "crash-reports",
  getParentRoute: () => adminLayout,
  component: AdminCrashReportsPage,
});
const adminCrashReportRoute = createRoute({
  path: "crash-reports/$id",
  getParentRoute: () => adminLayout,
  component: AdminCrashReportPage,
});

const adminIntegrityRoute = createRoute({
  path: "integrity",
  getParentRoute: () => adminLayout,
  component: AdminIntegrityPage,
});

const adminCreditsRoute = createRoute({
  path: "credits",
  getParentRoute: () => adminLayout,
  component: AdminCreditsPage,
  validateSearch: (search: Record<string, unknown>): { tab?: string } => ({
    ...(isValidTab(search.tab, ADMIN_CREDITS_TABS) ? { tab: search.tab } : {}),
  }),
});

const adminModelsRoute = createRoute({ path: "platform-models", getParentRoute: () => adminLayout, component: AdminPlatformModelsPage });
const adminModelDetailRoute = createRoute({ path: "platform-models/$modelId", getParentRoute: () => adminLayout, component: AdminPlatformModelDetailPage });

const adminBillingRoute = createRoute({
  path: "billing",
  getParentRoute: () => adminLayout,
  component: AdminBillingPage,
  validateSearch: (search: Record<string, unknown>): { tab?: string } => ({
    ...(isValidTab(search.tab, ADMIN_BILLING_TABS) ? { tab: search.tab } : {}),
  }),
});

const adminInviteCodesRoute = createRoute({
  path: "invite-codes",
  getParentRoute: () => adminLayout,
  validateSearch: (search: Record<string, unknown>): { view?: string } => ({
    ...(typeof search.view === "string" ? { view: search.view } : {}),
  }),
  component: AdminInviteCodesPage,
});

const adminPlatformCredentialsRoute = createRoute({
  path: "platform-credentials",
  getParentRoute: () => adminLayout,
  beforeLoad: () => {
    const { user, isLoading } = useAuthStore.getState();
    if (!isLoading && !canAdminWrite(user)) {
      throw redirect({ to: "/dashboard" });
    }
  },
  component: AdminPlatformCredentialsPage,
});

const adminAssistantSystemSkillsRoute = createRoute({
  path: "assistant/system-skills",
  getParentRoute: () => adminLayout,
  beforeLoad: () => {
    const { user, isLoading } = useAuthStore.getState();
    if (!isLoading && !canAdminWrite(user)) {
      throw redirect({ to: "/dashboard" });
    }
  },
  component: AdminAssistantSystemSkillsPage,
});

const adminAssistantModelPolicyRoute = createRoute({
  path: "assistant/model-policy",
  getParentRoute: () => adminLayout,
  beforeLoad: () => {
    const { user, isLoading } = useAuthStore.getState();
    if (!isLoading && !canAdminWrite(user)) {
      throw redirect({ to: "/dashboard" });
    }
  },
  component: () => <ModelPolicyEditor path="/admin/assistant/model-policy" />,
});

const adminSkillTemplatesRoute = createRoute({
  path: "assistant/skill-templates",
  getParentRoute: () => adminLayout,
  beforeLoad: () => {
    const { user, isLoading } = useAuthStore.getState();
    if (!isLoading && !canAdminWrite(user)) throw redirect({ to: "/dashboard" });
  },
  component: AdminSkillTemplatesPage,
});

const adminUploadRetentionRoute = createRoute({
  path: "upload-retention",
  getParentRoute: () => adminLayout,
  beforeLoad: () => {
    const { user, isLoading } = useAuthStore.getState();
    if (!isLoading && !canAdminWrite(user))
      throw redirect({ to: "/dashboard" });
  },
  component: AdminUploadRetentionPage,
});

const adminFeatureFlagsRoute = createRoute({
  path: "feature-flags",
  getParentRoute: () => adminLayout,
  component: AdminFeatureFlagsPage,
});

const routeTree = rootRoute.addChildren([
  workspaceReviewRoute,
  platformOnboardingRoute,
  platformBindingReviewRoute,
  platformPersonalLinkRoute,
  landingRoute,
  testingRoute.addChildren([skillTemplateWelcomeRoute]),
  legacyStartRoute,
  website0Route,
  website1Route,
  website2Route,
  website3Route,
  website4Route,
  website5Route,
  website6Route,
  website7Route,
  website8Route,
  activityRoute,
  creditOfferRoute,
  nyxbotOnboardingRoute,
  authLayout.addChildren([loginRoute, registerRoute, verifyEmailRoute]),
  oauthConsentRoute,
  ...(oauthConsentPreviewRoute ? [oauthConsentPreviewRoute] : []),
  oauthLaunchingRoute,
  oauthCompleteRoute,
  connectorContinuationRoute,
  oauthErrorRoute,
  privacyRoute,
  termsRoute,
  dataDeletionRoute,
  blogIndexRoute,
  blogDetailRoute,
  blogPreviewRoute,
  docsIndexRoute,
  docsDetailRoute,
  cliAuthRoute,
  cliPairRoute,
  loginDeviceRoute,
  loginCodeRoute,
  loginAgentKeyRoute,
  channelBotSetupRoute,
  channelMetaCallbackRoute,
  connectLinkRoute,
  channelConnectLinkRoute,
  connectLinkReturnRoute,
  sshTerminalRoute,
  machineDesktopRoute,
  assistantLayout.addChildren([
    assistantRoute,
    assistantLearnRoute,
    assistantPluginsRoute,
    assistantApprovalsRoute,
    assistantWorkspaceRequestRoute,
    assistantAutomationsRoute,
    assistantMachinesRoute,
    assistantWorkspacesRoute,
    assistantWorkspaceShareRoute,
    assistantWorkspaceAgentRoute,
    assistantSandboxesRoute,
    assistantSandboxDetailRoute,
    assistantCmaAgentRoute,
    machineSetupRoute,
    machinePairRoute,
  ]),
  automationsRoute,
  designSystemRoute,
  dashboardLayout.addChildren([
    dashboardIndexRoute,
    toolsRoute,
    adminToolsRoute,
    apiKeysRedirectRoute,
    servicesRedirectRoute.addChildren([
      servicesIndexRoute,
      serviceDetailRoute,
      serviceEditRoute,
    ]),
    connectionsRedirectRoute,
    providersRedirectRoute.addChildren([
      providersIndexRoute,
      providersCallbackRoute,
      providerManageRoute,
      providerDetailRoute,
      providerEditRoute,
    ]),
    settingsRoute,
    devicesBindRoute,
    devicesOnboardRoute,
    settingsDevicesOnboardRoute,
    consentsRoute,
    authorizationsRedirectRoute,
    guideRoute,
    developerAppsRoute,
    developerAppDetailRoute,
    triggersRoute,
    integrationGuideRoute,
    aiSetupRoute,
    notificationSettingsRoute,
    approvalHistoryRoute,
    approvalGrantsRoute,
    keysRoute,
    platformModelsRoute,
    billingRoute,
    serviceOverviewRoute,
    keyDetailRoute,
    apiKeyDetailRoute,
    nodesRoute,
    nodeDetailRoute,
    platformSetupsRoute,
    platformSetupDetailRoute,
    channelBotsRoute,
    channelBotSetupLinksRoute,
    channelBotDetailRoute,
    channelConversationDetailRoute,
    orgsRoute,
    orgJoinRoute,
    orgDetailRoute,
    orgServiceAccountDetailRoute,
    orgDeveloperAppDetailRoute,
    adminLayout.addChildren([
      adminOwnershipRoute,
      adminUsersRoute,
      adminUserDetailRoute,
      adminRolesRoute,
      adminRoleDetailRoute,
      adminGroupsRoute,
      adminGroupDetailRoute,
      adminServiceAccountsRoute,
      adminServiceAccountDetailRoute,
      adminOAuthClientsRoute,
      adminNodesRoute,
      adminAuditLogRoute,
      adminUsageRoute,
      adminAnalyticsRoute,
      adminIntegrityRoute,
      adminCrashReportsRoute,
      adminCrashReportRoute,
      adminCreditsRoute,
      adminBillingRoute,
      adminModelsRoute,
      adminModelDetailRoute,
      adminInviteCodesRoute,
      adminFeatureFlagsRoute,
      adminUploadRetentionRoute,
      adminAssistantSystemSkillsRoute,
      adminAssistantModelPolicyRoute,
      adminSkillTemplatesRoute,
      adminPlatformBotsRoute,
      adminPlatformCredentialsRoute,
    ]),
  ]),
]);

export const router = createRouter({
  routeTree,
  rewrite: {
    input: ({ url }) =>
      /^\/cli-auth\/?$/i.test(url.pathname)
        ? validateCliAuthUrl(url)
        : channelBotSetupRewrite.input({ url }),
  },
  defaultPreload: "intent",
  defaultNotFoundComponent: AppNotFound,
  // Without an error component the router's CatchBoundary renders nothing on a
  // render error, blanking the whole app — nav chrome included — so a single
  // broken view reads as "every button is dead".
  defaultErrorComponent: AppRouteError,
});

router.subscribe("onBeforeNavigate", ({ hrefChanged }) => {
  if (hrefChanged) stopAppAccessRetries();
});

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}
