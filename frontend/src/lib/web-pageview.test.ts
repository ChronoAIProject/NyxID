import type { AnyRouter } from "@tanstack/react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { observeWebPageviews } from "./web-pageview";
import { appPageviewRoute, publicPageviewRoute } from "./web-pageview-routes";

const mocked = vi.hoisted(() => ({
  active: false,
  capture: vi.fn(),
  device: { accountId: "a", revision: 0, pendingWebPageviewChoice: null, webPageviewGeneration: 0 },
}));
vi.mock("./telemetry", () => ({
  capturePageview: mocked.capture,
  isTelemetryActive: () => mocked.active,
  isWebPageviewOffered: () => true,
  isSensitivePath: (path: string) => path.startsWith("/login/device"),
}));
vi.mock("@/stores/consent-store", () => ({ useConsentStore: { getState: () => mocked.device } }));

type MatchStatus = "success" | "redirected" | "error" | "notFound";

interface RouteFinish {
  statusCode?: number;
  matchStatus?: MatchStatus;
  matchedPath?: string;
  globalNotFound?: boolean;
}

function routerHarness(path = "/assistant") {
  const state = {
    location: { pathname: path },
    statusCode: 200,
    isLoading: false,
    matches: [{ pathname: path, fullPath: path, status: "success", _notFound: false }],
  };
  const history = { location: { pathname: path } };
  const subscribers: Array<(event: { toLocation: typeof state.location }) => void> = [];
  window.history.replaceState(null, "", path);
  const router = {
    state, history,
    subscribe: (_event: string, callback: (typeof subscribers)[number]) => subscribers.push(callback),
  } as unknown as AnyRouter;
  const finish = (href: string, fullPath: string, result: RouteFinish = {}) => {
    window.history.replaceState(null, "", href);
    const pathname = window.location.pathname;
    state.location = history.location = { pathname };
    state.matches = [{
      pathname: result.matchedPath ?? pathname,
      fullPath,
      status: result.matchStatus ?? "success",
      _notFound: result.globalNotFound ?? false,
    }];
    state.statusCode = result.statusCode ?? 200;
    for (const subscriber of subscribers) subscriber({ toLocation: state.location });
  };
  return { router, finish, state };
}

beforeEach(() => {
  mocked.active = false;
  mocked.capture.mockClear();
  mocked.device = { accountId: "a", revision: 0, pendingWebPageviewChoice: null, webPageviewGeneration: 0 };
});

afterEach(() => window.history.replaceState(null, "", "/"));

describe("completed web pageviews", () => {
  it("waits for app auth and config, retains only the current route, and de-duplicates view updates", async () => {
    const { router, finish, state } = routerHarness();
    let ready = false;
    const refresh = observeWebPageviews(router, { ready: () => ready, resolve: (_, path) => appPageviewRoute(path) });
    refresh();
    finish("/assistant", "/assistant");
    await Promise.resolve();
    mocked.active = true;
    refresh();
    finish("/keys", "/keys");
    await Promise.resolve();
    expect(mocked.capture).not.toHaveBeenCalled();
    ready = true;
    state.isLoading = true;
    refresh();
    await Promise.resolve();
    expect(mocked.capture).not.toHaveBeenCalled();
    state.isLoading = false;
    refresh();
    refresh();
    await Promise.resolve();
    finish("/keys?tab=services#section", "/keys");
    await Promise.resolve();
    expect(mocked.capture.mock.calls).toEqual([[{ route: "keys" }]]);
  });

  it("counts dynamic path changes, history and re-entry, and omits errors, redirects and sensitive routes", async () => {
    mocked.active = true;
    const { router, finish } = routerHarness();
    observeWebPageviews(router, { ready: () => true, resolve: (_, path) => appPageviewRoute(path) });
    const navigate = async (href: string, pattern: string, result?: RouteFinish) => {
      finish(href, pattern, result);
      await Promise.resolve();
    };
    await navigate("/assistant", "/assistant", { matchStatus: "error", statusCode: 500 });
    await navigate("/keys/one?search=private#fragment", "/keys/$keyId");
    await navigate("/keys/two", "/keys/$keyId");
    await navigate("/keys/one", "/keys/$keyId");
    await navigate("/login/device/sensitive", "/keys/$keyId");
    await navigate("/missing", "/", { globalNotFound: true, statusCode: 404, matchedPath: "/" });
    await navigate("/keys/one", "/keys/$keyId");
    expect(mocked.capture.mock.calls).toEqual(Array.from({ length: 4 }, () => [{ route: "key" }]));
  });

  it("counts the successful redirect destination with a stale status and suppresses intermediates", () => {
    mocked.active = true;
    const { router, finish } = routerHarness();
    observeWebPageviews(router, { ready: () => true, resolve: (_, path) => appPageviewRoute(path) });

    finish("/assistant", "/assistant");
    finish("/api-keys", "/assistant", { statusCode: 307, matchedPath: "/assistant" });
    finish("/api-keys", "/keys", { statusCode: 307, matchStatus: "redirected" });
    finish("/keys?tab=nyxid", "/keys", { statusCode: 307 });
    finish("/api-keys", "/keys", { statusCode: 307, matchedPath: "/keys" });
    finish("/keys?tab=other", "/keys", { statusCode: 307 });

    expect(mocked.capture.mock.calls).toEqual([[{ route: "assistant" }], [{ route: "keys" }]]);
  });

  it("counts a hydrated public page once when opt-in arrives, in either readiness order", async () => {
    for (const configFirst of [true, false]) {
      mocked.capture.mockClear();
      mocked.active = configFirst;
      let ready = !configFirst;
      const { router, finish } = routerHarness("/zh/solutions/help-desk");
      const refresh = observeWebPageviews(router, { ready: () => ready, resolve: publicPageviewRoute, initiallyLoaded: true });
      refresh();
      await Promise.resolve();
      expect(mocked.capture).not.toHaveBeenCalled();
      ready = true;
      mocked.active = true;
      mocked.device.revision++;
      refresh();
      await Promise.resolve();
      finish("/zh/solutions/help-desk#details", "/$");
      await Promise.resolve();
      finish("/zh/solutions/private-input", "/$");
      await Promise.resolve();
      finish("/docs", "/$");
      await Promise.resolve();
      expect(mocked.capture.mock.calls).toEqual([
        [{ route: "public_solutions_help_desk", locale: "zh" }],
        [{ route: "docs", locale: "en" }],
      ]);
      expect(publicPageviewRoute("/unknown")).toBeUndefined();
    }
  });
});
