import { act, within } from "@testing-library/react";
import type { Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const { banner, route, report } = vi.hoisted(() => ({
  banner: vi.fn(() => null),
  route: vi.fn(() => null),
  report: vi.fn(),
}));
vi.mock("./lib/chunk-recovery", { spy: true });
vi.mock("./components/build-update-banner", () => ({ BuildUpdateBanner: banner }));
vi.mock("./lib/crash-reporting/reporter", async (original) => ({
  ...await original<typeof import("./lib/crash-reporting/reporter")>(),
  reportCrash: report,
}));
vi.mock("./router", async (original) => {
  const { router: appRouter } = await original<typeof import("./router")>();
  const { createMemoryHistory, createRootRoute, createRoute, createRouter } = await import("@tanstack/react-router");
  const root = createRootRoute();
  const machines = createRoute({ getParentRoute: () => root, path: "/assistant/machines", component: route });
  return {
    router: createRouter({
      history: createMemoryHistory({ initialEntries: ["/assistant/machines"] }),
      routeTree: root.addChildren([machines]),
      defaultErrorComponent: appRouter.options.defaultErrorComponent,
    }),
    isVerifyEmailPath: () => false,
  };
});

let root: Root | undefined;
vi.mock("react-dom/client", async (original) => {
  const client = await original<typeof import("react-dom/client")>();
  return { ...client, createRoot: (...args: Parameters<typeof client.createRoot>) => (root = client.createRoot(...args)) };
});
const container = document.createElement("div");
container.id = "root";

beforeEach(() => {
  document.body.append(container);
  window.history.replaceState({}, "", "/assistant/machines?machine=example&section=activity");
  vi.stubGlobal("reportError", vi.fn());
  vi.spyOn(console, "error").mockImplementation(() => {});
  vi.spyOn(window.location, "reload").mockImplementation(() => {});
  sessionStorage.clear();
  banner.mockReset();
  route.mockReset();
  vi.clearAllMocks();
});

async function boot() {
  vi.resetModules();
  const auth = (await import("./stores/auth-store")).useAuthStore;
  auth.setState({ isAuthenticated: true, checkAuth: vi.fn(async () => true) });
  const consent = (await import("./stores/consent-store")).useConsentStore;
  consent.setState({ asked: true, enabled: false });
  await import("./app-entry");
  return within(container);
}

afterEach(async () => {
  await act(() => root?.unmount());
  root = undefined;
  container.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("keeps Reload available when the Machines update banner crashes outside the router", async () => {
  const error = new TypeError("private machine details");
  banner.mockImplementation(() => { throw error; });
  const page = await boot();
  const button = await page.findByRole("button", { name: "Reload" });
  expect(page.getByRole("heading")).toHaveTextContent("NyxID hit an error and stopped showing this page.");
  expect(window.reportError).toHaveBeenCalledWith(error);
  expect(page.getByText("TypeError")).toBeVisible();
  expect(container).not.toHaveTextContent(error.message);
  expect(report).toHaveBeenCalledWith(error, "js_error");
  button.click();
  expect(window.location.reload).toHaveBeenCalledOnce();
});

it.each([false, true])("uses the bounded asset recovery for a broken banner (guard spent: %s)", async (spent) => {
  if (spent) sessionStorage.setItem("nyxid_chunk_reload", __BUILD_ID__);
  banner.mockImplementation(() => { throw new TypeError("Failed to fetch dynamically imported module: PRIVATE_URL"); });
  const page = await boot();
  const button = await page.findByRole("button", { name: "Reload" });
  const recovery = await import("./lib/chunk-recovery");
  expect(recovery.recoverFromAssetError).toHaveBeenCalledOnce();
  expect(window.location.reload).toHaveBeenCalledTimes(spent ? 0 : 1);
  expect(sessionStorage.getItem("nyxid_chunk_reload")).toBe(__BUILD_ID__);
  expect(page.getByRole("heading")).toHaveTextContent("NyxID couldn't load part of this page.");
  expect(container).not.toHaveTextContent("PRIVATE_URL");
  button.click();
  expect(sessionStorage.getItem("nyxid_chunk_reload")).toBeNull();
  expect(window.location.reload).toHaveBeenCalledTimes(spent ? 1 : 2);
});

it("keeps a route render failure in AppRouteError", async () => {
  const error = new Error("route failure");
  route.mockImplementation(() => { throw error; });
  const page = await boot();
  expect(await page.findByRole("heading", { name: "Something broke on this page" })).toBeVisible();
  expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
  expect(report).toHaveBeenCalledWith(error, "render_error");
  expect(page.queryByRole("button", { name: "Reload" })).toBeNull();
});
