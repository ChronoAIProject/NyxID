import "./lib/zod-csp";
import { appLanguageReady } from "./i18n";
import "./lib/platform-personal-handoff";
import "./lib/platform-onboarding-handoff";
import { preserveTelegramClaimForLogin } from "./lib/telegram-claim-handoff";
import { StrictMode, useState, useEffect, useRef } from "react";
import { createRoot, type RootOptions } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { isVerifyEmailPath, router } from "./router";
import { useAuthStore } from "./stores/auth-store";
import { useConsentStore } from "./stores/consent-store";
import { usePublicConfig } from "./hooks/use-public-config";
import { initTelemetry, identify as telemetryIdentify } from "./lib/telemetry";
import { isConnectorContinuationPath, isSessionResumeLogin, workspaceReviewPath } from "./lib/return-url";
import { isPublicPath } from "./lib/public-paths";
import { clearTemplateLink } from "./lib/workspace-template-link";
import { clearWorkspaceInvite } from "./lib/workspace-invite";
import { subscribeAssistantIdentity } from "./lib/assistant/identity";
import { announceAssistantAccount } from "./lib/assistant/account-session";
import { discardUnrelatedSkillSetup, endSkillSetupSsoOnAuthBack, pendingSkillSetupLanding, skillSetupReturn } from "./lib/assistant/skill-template-handoff";
import { ConsentBanner } from "./components/consent-banner";
import { isContentPath } from "./features/public-site/routes";
import { shouldRetryQuery } from "./lib/query-retry";
import { BuildUpdateBanner } from "./components/build-update-banner";
import "./app.css";
import { installNyxbotErrorFallback } from "./lib/assistant/error-telemetry";
import { installCrashReporting, crashRootOptions, reportingRootOptions } from "./lib/crash-reporting/install";
import { subscribeCrashPermission } from "./lib/crash-reporting/permission-refresh";
import { hasAppEntryHint } from "./lib/app-entry-hint";
import { AppErrorBoundary } from "./components/shared/app-error-boundary";
import { recoverFromAssetError } from "./lib/chunk-recovery";
import { SessionRestore } from "./components/auth/session-restore";
import { observeWebPageviews } from "./lib/web-pageview";
import { appPageviewRoute } from "./lib/web-pageview-routes";

installCrashReporting();
installNyxbotErrorFallback();

// Public content uses a separate hydration router and entry point.
router.subscribe("onBeforeLoad", ({ toLocation }) => {
  if (isContentPath(toLocation.pathname)) window.location.assign(toLocation.href);
});

const refreshPageviews = observeWebPageviews(router, {
  ready: () => useAuthStore.getState().isAuthenticated,
  resolve: (pathname, fullPath) => isContentPath(pathname) ? undefined : appPageviewRoute(fullPath),
});

const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      staleTime: 60 * 1000,
      retry: shouldRetryQuery,
    },
  },
});

function isPublicBrowserEntry(path: string): boolean {
  return isVerifyEmailPath(path) ||
    (isConnectorContinuationPath(path) && new URLSearchParams(window.location.search).get("recover") === "1") || isPublicPath(path);
}
subscribeCrashPermission(queryClient);

subscribeAssistantIdentity((userId, previousUserId) => {
  if (previousUserId) {
    clearWorkspaceInvite();
    clearTemplateLink();
  }
  queryClient.removeQueries({ queryKey: ["assistant"] });
  queryClient.removeQueries({ queryKey: ["cma-session"] });
  announceAssistantAccount(userId);
});

// Dev-only handle for the e2e harness (frontend/e2e/): flow specs assert on
// cache slots nothing renders yet (e.g. the per-conversation turn episode).
// Stripped from production builds with the rest of the DEV branch.
if (import.meta.env.DEV) {
  (window as { __nyxQueryClient?: QueryClient }).__nyxQueryClient = queryClient;
  // Use the instances mounted below, not a fresh module import: Vite's HMR
  // timestamps can otherwise give browser drivers a second, idle router/store.
  (window as { __nyxApp?: { router: typeof router; authStore: typeof useAuthStore } }).__nyxApp = { router, authStore: useAuthStore };
}

function isLoginApprovalPage() {
  return ["/login/agent-key", "/login/device", "/login/code"].includes(
    window.location.pathname,
  );
}

function Root() {
  const [ready, setReady] = useState(false);
  const [retryingSession, setRetryingSession] = useState(false);
  const initialHref = useRef(window.location.href);
  const checkedInitialReturn = useRef(false);
  const [agentKeyLogin, setAgentKeyLogin] = useState(isLoginApprovalPage);
  useEffect(
    () =>
      router.subscribe("onResolved", () => {
        setAgentKeyLogin(isLoginApprovalPage());
      }),
    [],
  );
  const isAuthenticated = useAuthStore((s) => s.isAuthenticated);
  const socialProvider = useAuthStore((s) => s.user?.social_provider);
  const telemetryAccountId = useAuthStore((s) => s.user?.id);
  const consentAsked = useConsentStore((s) => s.asked);
  const consentEnabled = useConsentStore((s) => s.enabled);
  const consentRevision = useConsentStore((s) => s.revision);
  const pageviewGeneration = useConsentStore((s) => s.webPageviewGeneration);

  // A declined local choice needs no telemetry config lookup until opt-in.
  const telemetryMightInit = !consentAsked || consentEnabled;
  const { data: publicConfig } = usePublicConfig({
    enabled: telemetryMightInit && !agentKeyLogin,
    analyticsOnly: true,
  });

  useEffect(() => {
    const [navigation] = performance.getEntriesByType("navigation") as PerformanceNavigationTiming[];
    if (navigation?.type === "back_forward") endSkillSetupSsoOnAuthBack();
    function onPageShow(event: PageTransitionEvent) {
      if (event.persisted) endSkillSetupSsoOnAuthBack();
    }
    window.addEventListener("pageshow", onPageShow);
    return () => window.removeEventListener("pageshow", onPageShow);
  }, []);

  useEffect(() => {
    let active = true;
    void useAuthStore
      .getState()
      .checkAuth({ ephemeral: isLoginApprovalPage() })
      .finally(() => {
        if (active) setReady(true);
      });
    return () => { active = false; };
  }, []);

  // Initialize once auth and configuration are available in either order,
  // then react to later changes in the account or device choice.
  useEffect(() => {
    if (!ready || !publicConfig || agentKeyLogin) return;
    initTelemetry({
      dsn: publicConfig.telemetry_dsn,
      host: publicConfig.telemetry_host,
      shareBack: publicConfig.telemetry_share_analytics === true,
      webPageviewsOffered: publicConfig.web_pageviews_offered === true,
      consent: consentEnabled,
    });
    // Bind the relay to the confirmed account before considering this visit.
    const user = useAuthStore.getState().user;
    if (isAuthenticated && user?.id) {
      telemetryIdentify(user.id);
    }
    refreshPageviews();
  }, [ready, publicConfig, consentEnabled, consentRevision, pageviewGeneration, isAuthenticated, agentKeyLogin, telemetryAccountId]);

  // When auth resolves, redirect as needed:
  // - Authenticated user on landing → assistant
  // - Unauthenticated user on protected route → login
  useEffect(() => {
    if (!ready) return;
    // A presentation hint can open the shell while offline, but cannot grant
    // identity. A transient check failure keeps this retry surface in place.
    if (!isAuthenticated && hasAppEntryHint()) return;
    const initialReturn = !checkedInitialReturn.current && window.location.href === initialHref.current;
    checkedInitialReturn.current = true;
    const path = window.location.pathname;
    if (isAuthenticated && (path === "/" || path === "/zh" || path === "/assistant")) {
      const setup = initialReturn && !window.location.search && !window.location.hash ? pendingSkillSetupLanding() : undefined;
      if (!setup) discardUnrelatedSkillSetup(path, window.location.search);
      if (path === "/" || path === "/zh" || setup) void router.navigate({ to: "/assistant", search: setup, replace: Boolean(setup) });
    } else if (isAuthenticated && (path === "/register" || path === "/login")) {
      const params = new URLSearchParams(window.location.search);
      const confirmation = params.get("confirm_name");
      if (path === "/register" && socialProvider && (confirmation === "provider" || confirmation === "empty")) return;
      const returnTo = params.get("return_to") ?? undefined;
      const setup = skillSetupReturn(returnTo);
      if (setup) void router.navigate({ to: "/assistant", search: setup, replace: true });
      else discardUnrelatedSkillSetup(path, window.location.search);
    } else if (isAuthenticated) {
      discardUnrelatedSkillSetup(path, window.location.search);
    } else if (!isAuthenticated) {
      // Send unauthenticated users on a real protected route to login,
      // but let a genuinely-unmatched path fall through to the router's
      // 404 (`defaultNotFoundComponent`) — a mistyped URL isn't a
      // protected route, so bouncing it to login is wrong. The 404 page
      // shows a "return to main page" link for signed-out visitors.
      // `getMatchedRoutes` is a synchronous, pure matcher (no dependency
      // on the router having loaded yet), so `foundRoute === undefined`
      // is a reliable "this path matches no route" signal here.
      const [, , foundRoute] = router.getMatchedRoutes(path);
      if (foundRoute && !isPublicBrowserEntry(path)) {
        preserveTelegramClaimForLogin();
        const review = workspaceReviewPath(path, window.location.search);
        router.navigate({
          to: "/login",
          replace: !!review,
          search: {
            return_to: window.location.origin + (review ?? path + window.location.search),
          },
        });
      }
    }
  }, [ready, isAuthenticated, socialProvider, telemetryAccountId]);

  // Only block rendering on auth for protected routes.
  // Public routes (landing, login, register, etc.) render immediately.
  const protectedEntry = !isPublicBrowserEntry(window.location.pathname);
  if ((!ready && (protectedEntry || isSessionResumeLogin(window.location))) ||
      (protectedEntry && !isAuthenticated && hasAppEntryHint())) {
    return <SessionRestore failed={ready} retrying={retryingSession} onRetry={() => {
      setRetryingSession(true);
      void useAuthStore.getState().checkAuth().finally(() => setRetryingSession(false));
    }} />;
  }

  return (
    <>
      <RouterProvider router={router} />
      {!workspaceReviewPath(window.location.pathname, "") && <>
        <BuildUpdateBanner ready={ready} queryClient={queryClient} />
        {!agentKeyLogin && <ConsentBanner renewWebPageviews />}
      </>}
    </>
  );
}

// Preserve the uncaught-error report and browser notification for failures
// caught by the app boundary. Inner boundaries keep their own reporting kind.
const appRootOptions: RootOptions = {
  ...crashRootOptions,
  onCaughtError(error, info) {
    if (info.errorBoundary instanceof AppErrorBoundary) {
      try {
        if (info.errorBoundary.state.failure?.asset) recoverFromAssetError();
      } finally {
        reportingRootOptions.onUncaughtError(error, info);
      }
    } else {
      crashRootOptions.onCaughtError(error, info);
    }
  },
};

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("Root element not found");
}

// QueryClientProvider must wrap Root — `usePublicConfig()` (and every
// other TanStack Query hook used inside Root) throws without a provider
// above it in the tree.
void appLanguageReady.then(() => createRoot(rootElement, appRootOptions).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <AppErrorBoundary>
        <Root />
      </AppErrorBoundary>
    </QueryClientProvider>
  </StrictMode>,
));
