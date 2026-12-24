import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { ConsentBanner } from "@/components/consent-banner";
import { useAuthStore } from "@/stores/auth-store";
import { useConsentStore } from "@/stores/consent-store";
import { initTelemetry, capture, identify } from "@/lib/telemetry";
import { installCrashReporting, reportingRootOptions } from "@/lib/crash-reporting/install";
import { subscribeCrashPermission } from "@/lib/crash-reporting/permission-refresh";
import { discardUnrelatedSkillSetup, pendingSkillSetupLanding } from "@/lib/assistant/skill-template-handoff";
import { parsePublicPath, publishedRoute } from "./publication";
import type { publicRouter } from "./router";
import { hasAppEntryHint } from "@/lib/app-entry-hint";
import { observeWebPageviews } from "@/lib/web-pageview";
import { publicPageviewRoute } from "@/lib/web-pageview-routes";
export async function startPublicSession(
  router: ReturnType<typeof publicRouter>,
) {
  const initialHref = window.location.href;
  const initialEntryHint = hasAppEntryHint();
  let checkedInitialReturn = false;
  let authReady = false;
  let redirectingHome = false;
  installCrashReporting();
  const queryClient = new QueryClient();
  subscribeCrashPermission(queryClient);
  const consent = document.createElement("div");
  document.body.append(consent);
  createRoot(consent, reportingRootOptions).render(
    <QueryClientProvider client={queryClient}>
      <ConsentBanner />
    </QueryClientProvider>,
  );
  const [{ updatePublicDocsRuntime }, { PublicDocsTheme }] = await Promise.all([
    import("../docs/docs-layout-view"),
    import("./docs-theme"),
  ]);
  const updateDocs = () =>
    updatePublicDocsRuntime(
      useAuthStore.getState().isAuthenticated,
      <PublicDocsTheme />,
    );
  updateDocs();
  useAuthStore.subscribe(updateDocs);
  const redirectHome = (entryHint = hasAppEntryHint()) => {
    if (!useAuthStore.getState().isAuthenticated) return;
    const initialReturn = !checkedInitialReturn && window.location.href === initialHref;
    checkedInitialReturn = true;
    const path = window.location.pathname;
    if (["/", "/zh"].includes(path)) {
      // Recover before crossing entries: /assistant's referrer will be this page.
      const setup = initialReturn && !window.location.search && !window.location.hash
        ? pendingSkillSetupLanding() : undefined;
      if (!setup) discardUnrelatedSkillSetup(path, window.location.search);
      // A background profile read may backfill the hint for an older session.
      // It must not reverse the initial local choice and flash this public page.
      if (entryHint || setup) {
        redirectingHome = true;
        window.location.replace(setup ? `/assistant?${new URLSearchParams({ ...setup })}` : `/assistant${window.location.search}${window.location.hash}`);
      }
    } else {
      discardUnrelatedSkillSetup(path, window.location.search);
    }
  };
  void useAuthStore
    .getState()
    .checkAuth()
    .then(() => {
      redirectHome(initialEntryHint);
      authReady = true;
      initialize();
    });
  router.subscribe("onResolved", () => redirectHome());
  const refreshPageviews = observeWebPageviews(router, {
    ready: () => authReady && !redirectingHome && useAuthStore.getState().isAuthenticated,
    resolve: publicPageviewRoute,
    initiallyLoaded: true,
  });
  let config:
    | {
        telemetry_dsn?: string;
        telemetry_host?: string;
        telemetry_share_analytics?: boolean;
        web_pageviews_offered?: boolean;
        crash_diagnostics_offered?: boolean;
      }
    | undefined;
  const initialize = () => {
    if (config)
      initTelemetry({
        dsn: config.telemetry_dsn,
        host: config.telemetry_host,
        shareBack: config.telemetry_share_analytics === true,
        webPageviewsOffered: config.web_pageviews_offered === true,
        consent: useConsentStore.getState().enabled,
      });
    const user = useAuthStore.getState().user;
    if (user?.id) identify(user.id);
    refreshPageviews();
  };
  let configRequest: Promise<void> | undefined;
  const loadConfig = async () => {
    const state = useConsentStore.getState();
    if (config || (state.asked && !state.enabled)) return;
    if (!configRequest) {
      configRequest = (async () => {
        try {
          const response = await fetch("/api/v1/public/config", { redirect: "error" });
          if (response.ok) {
            config = await response.json();
            queryClient.setQueryData(["public-config"], config);
            initialize();
          }
        } catch (error) {
          console.warn("[public-config] Unavailable", error instanceof Error ? error.name : "error");
        }
      })().finally(() => { configRequest = undefined; });
    }
    await configRequest;
  };
  useConsentStore.subscribe(() => {
    initialize();
    void loadConfig();
  });
  useAuthStore.subscribe(initialize);
  await loadConfig();
  document.addEventListener("nyxid:contact-mailto-open", () => {
    const { route, locale } = parsePublicPath(window.location.pathname),
      page = publishedRoute(route);
    if (page)
      capture({
        name: "contact_mailto_open",
        props: { page_id: page.id, locale },
      });
  });
  document.addEventListener("click", (event) => {
    const anchor = (event.target as Element | null)?.closest("a[href]");
    const href = anchor?.getAttribute("href");
    const { route, locale } = parsePublicPath(window.location.pathname),
      page = publishedRoute(route);
    if (!href || !page) return;
    const name = href.startsWith("mailto:")
      ? "contact_mailto_open"
      : href.startsWith("https://discord.gg/")
        ? "discord_outbound"
        : href.startsWith("/docs")
          ? "docs_link_click"
          : href.startsWith("/register")
            ? "generic_signup_click"
            : null;
    if (name) capture({ name, props: { page_id: page.id, locale } });
  });
}
