import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { QueryClient } from "@tanstack/react-query";
import { startPublicSession } from "./session";
import { forgetAppEntry, rememberAppEntry } from "@/lib/app-entry-hint";
import { beginSkillSetupSso, clearPendingSkillSetup, createSkillSetup, pendingSkillSetupLanding } from "@/lib/assistant/skill-template-handoff";

const runtime = vi.hoisted(() => ({
  auth: {
    isAuthenticated: false,
    user: null as { id: string } | null,
    checkAuth: vi.fn(async () => {}),
  },
  consent: { asked: true, enabled: false },
  initTelemetry: vi.fn(),
  subscribeCrashPermission: vi.fn(),
  subscribeConsent: vi.fn(),
}));

vi.mock("react-dom/client", () => ({
  createRoot: () => ({ render: vi.fn() }),
}));
vi.mock("@/components/consent-banner", () => ({ ConsentBanner: () => null }));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: { getState: () => runtime.auth, subscribe: vi.fn() },
}));
vi.mock("@/stores/consent-store", () => ({
  useConsentStore: { getState: () => runtime.consent, subscribe: runtime.subscribeConsent },
}));
vi.mock("@/lib/web-pageview", () => ({ observeWebPageviews: () => vi.fn() }));
vi.mock("@/lib/telemetry", () => ({
  initTelemetry: runtime.initTelemetry,
  capture: vi.fn(),
  identify: vi.fn(),
}));
vi.mock("@/lib/crash-reporting/install", () => ({
  installCrashReporting: vi.fn(),
  reportingRootOptions: {},
}));
vi.mock("@/lib/crash-reporting/permission-refresh", () => ({
  subscribeCrashPermission: runtime.subscribeCrashPermission,
}));
vi.mock("@/features/docs/docs-layout-view", () => ({ updatePublicDocsRuntime: vi.fn() }));
vi.mock("./docs-theme", () => ({ PublicDocsTheme: () => null }));

function publicRouter() {
  return { subscribe: vi.fn() } as unknown as Parameters<typeof startPublicSession>[0];
}

beforeEach(() => {
  forgetAppEntry();
  vi.clearAllMocks();
  clearPendingSkillSetup();
  sessionStorage.clear();
  runtime.auth.isAuthenticated = false;
  runtime.auth.user = null;
  runtime.consent.asked = true;
  runtime.consent.enabled = false;
  window.history.replaceState({}, "", "/nyxbot");
});

afterEach(() => {
  forgetAppEntry();
  clearPendingSkillSetup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.body.replaceChildren();
  window.history.replaceState({}, "", "/");
});

it("keeps declined public sessions free of configuration and diagnostic requests", async () => {
  const fetch = vi.fn();
  vi.stubGlobal("fetch", fetch);

  await startPublicSession(publicRouter());

  expect(runtime.auth.checkAuth).toHaveBeenCalledOnce();
  expect(fetch).not.toHaveBeenCalled();
  expect(runtime.initTelemetry).not.toHaveBeenCalled();
});

it("loads configuration after a cross-tab opt-in on a previously declined page", async () => {
  const fetch = vi.fn(async () => new Response(JSON.stringify({ telemetry_dsn: "configured", web_pageviews_offered: true })));
  vi.stubGlobal("fetch", fetch);
  await startPublicSession(publicRouter());
  expect(fetch).not.toHaveBeenCalled();

  runtime.consent.enabled = true;
  runtime.subscribeConsent.mock.calls[0]?.[0]();
  await vi.waitFor(() => expect(runtime.initTelemetry).toHaveBeenCalledWith(expect.objectContaining({
    dsn: "configured",
    consent: true,
    webPageviewsOffered: true,
  })));
  expect(fetch).toHaveBeenCalledExactlyOnceWith("/api/v1/public/config", { redirect: "error" });
});

it.each([undefined, false])("keeps absent or false pageview offer (%s) off and independently passes crash discovery", async (offer) => {
  runtime.consent.enabled = true;
  const config = { crash_diagnostics_offered: true, telemetry_share_analytics: true, ...(offer === false && { web_pageviews_offered: false }) };
  const fetch = vi.fn(async () => new Response(JSON.stringify(config)));
  vi.stubGlobal("fetch", fetch);

  await startPublicSession(publicRouter());

  expect(fetch).toHaveBeenCalledExactlyOnceWith("/api/v1/public/config", { redirect: "error" });
  expect(runtime.initTelemetry).toHaveBeenCalledWith(expect.objectContaining({ shareBack: true, webPageviewsOffered: false }));
  expect(runtime.subscribeCrashPermission).toHaveBeenCalledOnce();
  const client = runtime.subscribeCrashPermission.mock.calls[0]![0] as QueryClient;
  expect(client.getQueryData(["public-config"])).toEqual(config);
});

it.each(["/", "/zh"])("retains the hinted signed-in Assistant entry from %s", async path => {
  rememberAppEntry();
  window.history.replaceState({}, "", path);
  runtime.auth.isAuthenticated = true;
  runtime.auth.user = { id: "example-user" };
  const replace = vi.spyOn(window.location, "replace").mockImplementation(() => {});

  await startPublicSession(publicRouter());

  expect(replace).toHaveBeenCalledWith("/assistant");
});

it("does not reverse a hint-free homepage choice when background verification backfills the hint", async () => {
  window.history.replaceState({}, "", "/");
  runtime.auth.checkAuth.mockImplementationOnce(async () => {
    runtime.auth.isAuthenticated = true;
    rememberAppEntry();
  });
  const replace = vi.spyOn(window.location, "replace").mockImplementation(() => {});
  await startPublicSession(publicRouter());
  expect(replace).not.toHaveBeenCalled();
});

it.each(["/", "/zh"])("carries a pending SSO skill across the public entry at %s", async path => {
  window.history.replaceState({}, "", path);
  const setup = createSkillSetup("research-paper-writing-rigor");
  beginSkillSetupSso(`/assistant?${new URLSearchParams({ ...setup })}`);
  vi.spyOn(performance, "getEntriesByType").mockReturnValue([
    { type: "navigate", redirectCount: 1 } as PerformanceNavigationTiming,
  ]);
  runtime.auth.isAuthenticated = true;
  const replace = vi.spyOn(window.location, "replace").mockImplementation(() => {});

  await startPublicSession(publicRouter());

  expect(replace).toHaveBeenCalledExactlyOnceWith(`/assistant?${new URLSearchParams({ ...setup })}`);
  expect(pendingSkillSetupLanding()).toEqual(setup);
});

it.each(["/?other=destination", "/zh#section", "/nyxbot", "/pricing", "/docs"])(
  "discards pending SSO setup on an unrelated authenticated destination %s", async path => {
    window.history.replaceState({}, "", path);
    const setup = createSkillSetup("research-paper-writing-rigor");
    beginSkillSetupSso(`/assistant?${new URLSearchParams({ ...setup })}`);
    vi.spyOn(performance, "getEntriesByType").mockReturnValue([
      { type: "navigate", redirectCount: 1 } as PerformanceNavigationTiming,
    ]);
    runtime.auth.isAuthenticated = true;
    const replace = vi.spyOn(window.location, "replace").mockImplementation(() => {});

    await startPublicSession(publicRouter());

    expect(pendingSkillSetupLanding()).toBeUndefined();
    expect(replace).not.toHaveBeenCalled();
  },
);

it("does not recover a setup on a later client navigation to the home page", async () => {
  const setup = createSkillSetup("research-paper-writing-rigor");
  beginSkillSetupSso(`/assistant?${new URLSearchParams({ ...setup })}`);
  vi.spyOn(performance, "getEntriesByType").mockReturnValue([
    { type: "navigate", redirectCount: 1 } as PerformanceNavigationTiming,
  ]);
  const router = publicRouter();
  const subscribe = vi.mocked(router.subscribe);
  await startPublicSession(router);
  window.history.replaceState({}, "", "/");
  runtime.auth.isAuthenticated = true;
  rememberAppEntry();
  const replace = vi.spyOn(window.location, "replace").mockImplementation(() => {});
  const redirect = subscribe.mock.calls.find(([event]) => event === "onResolved")![1];
  redirect({} as never);
  expect(replace).toHaveBeenCalledExactlyOnceWith("/assistant");
  expect(pendingSkillSetupLanding()).toBeUndefined();
});
