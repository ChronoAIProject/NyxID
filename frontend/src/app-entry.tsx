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
import { isSessionResumeLogin } from "./lib/return-url";
import { isPublicPath } from "./lib/public-paths";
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

installCrashReporting();
installNyxbotErrorFallback();

// Public content uses a separate hydration router and entry point.
router.subscribe("onBeforeLoad", ({ toLocation }) => {
  if (isContentPath(toLocation.pathname)) window.location.assign(toLocation.href);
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
  return isVerifyEmailPath(path) || isPublicPath(path);
}
subscribeCrashPermission(queryClient);

subscribeAssistantIdentity((userId, previousUserId) => {
  if (previousUserId) clearWorkspaceInvite();
  queryClient.removeQueries({ queryKey: ["assistant"] });
  queryClient.removeQueries({ queryKey: ["assistant-wire-log"] });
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

  // Runtime telemetry config. Cached with `staleTime: Infinity`
  // (see hooks/use-public-config.ts), so fetched at most once per
  // session and shared with every other consumer of the hook.
  //
  // Skipped entirely when the user has explicitly DECLINED the
  // consent banner (asked=true, enabled=false). In that case no
  // telemetry will ever initialize, so fetching the config would
  // be a wasted round-trip and — more importantly — would violate
  // the default-off "byte-identical to pre-telemetry" contract
  // on a deploy where the backend sends an empty config. Callers
  // on pages that genuinely need public config (settings, login,
  // MCP tabs) still fetch it via their own hook invocations.
  const telemetryMightInit = !consentAsked || consentEnabled;
  const { data: publicConfig } = usePublicConfig({
    enabled: telemetryMightInit && !agentKeyLogin,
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

  // Initialize telemetry once:
  //   1. auth has resolved (we know who the user is, if any)
  //   2. public config has landed (we know the DSN / host / share-back)
  //   3. consent is granted
  // If the fetch was skipped because the user declined, `publicConfig`
  // stays undefined forever and we simply never initialize — which is
  // the correct outcome.
  useEffect(() => {
    if (!ready || !publicConfig || agentKeyLogin) return;
    initTelemetry({
      dsn: publicConfig.telemetry_dsn,
      host: publicConfig.telemetry_host,
      shareBack: publicConfig.telemetry_share_analytics === true,
      consent: consentEnabled,
    });
    // If we restored an existing session, identify immediately so
    // post-boot pageviews attribute to `user_id` rather than the anon id.
    const user = useAuthStore.getState().user;
    if (isAuthenticated && user?.id) {
      telemetryIdentify(user.id);
    }
  }, [ready, publicConfig, consentEnabled, isAuthenticated, agentKeyLogin, telemetryAccountId]);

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
        router.navigate({
          to: "/login",
          search: {
            return_to: window.location.origin + path + window.location.search,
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
      <BuildUpdateBanner ready={ready} queryClient={queryClient} />
      {!agentKeyLogin && <ConsentBanner />}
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
