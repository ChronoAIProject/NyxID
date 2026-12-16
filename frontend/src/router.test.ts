import { afterEach, describe, expect, it, vi } from "vitest";
import { createMemoryHistory, createRouter } from "@tanstack/react-router";
import { capture } from "./lib/telemetry";

vi.mock("./lib/telemetry", async (importOriginal) => ({
  ...await importOriginal<typeof import("./lib/telemetry")>(),
  capture: vi.fn(),
}));
import {
  channelBotSetupRoute,
  loginAgentKeyRoute,
  loginDeviceRoute,
  loginCodeRoute,
  oauthCompleteRoute,
  router,
} from "./router";
import { isPublicPath } from "./lib/public-paths";
import { claimSkillSetup, clearPendingSkillSetup, createSkillSetup } from "./lib/assistant/skill-template-handoff";

it.each(["/cli-auth?port=1e2", "/CLI-AUTH?port=%2080"])(
  "validates the original CLI port in %s before search coercion",
  (entry) => {
    const isolated = createRouter({
      routeTree: router.routeTree,
      rewrite: router.options.rewrite,
      history: createMemoryHistory({ initialEntries: [entry] }),
    });
    expect(isolated.latestLocation.search).not.toHaveProperty("port");
  },
);

it("registers the skill gallery as a public route", () => {
  expect(router.getMatchedRoutes("/testing").foundRoute?.fullPath).toBe("/testing");
  expect(isPublicPath("/testing")).toBe(true);
  expect(router.getMatchedRoutes("/testing/welcome").foundRoute?.fullPath).toBe("/testing/welcome");
  expect(isPublicPath("/testing/welcome")).toBe(true);
  expect(isPublicPath("/testing/private")).toBe(false);
  expect(isPublicPath("/assistant")).toBe(false);
});

it("captures a caught assistant route-loading error and deduplicates its rendering fallback", async () => {
  const route = Object.values(router.routesById).find((r) => r.fullPath === "/assistant");
  if (!route) throw new Error("assistant route is not registered");
  const beforeLoad = route.options.beforeLoad;
  const failure = new Error("private loader failure");
  vi.mocked(capture).mockClear();
  route.options.beforeLoad = () => { throw failure; };
  try {
    const isolated = createRouter({
      routeTree: router.routeTree,
      history: createMemoryHistory({ initialEntries: ["/assistant"] }),
    });
    await isolated.load();
    expect(isolated.state.matches.at(-1)?.status).toBe("error");
    expect(capture).toHaveBeenCalledExactlyOnceWith({ name: "nyxbot.error", props: expect.objectContaining({
      error_code: "NYXBOT_UNKNOWN_ERROR", stage: "runtime", route: "/assistant",
    }) });
    route.options.onCatch?.(failure);
    expect(capture).toHaveBeenCalledExactlyOnceWith({ name: "nyxbot.error", props: expect.objectContaining({
      error_code: "NYXBOT_UNKNOWN_ERROR", stage: "runtime", route: "/assistant",
    }) });
    expect(JSON.stringify(vi.mocked(capture).mock.calls)).not.toContain("private");
  } finally {
    route.options.beforeLoad = beforeLoad;
  }
});

describe.each([loginAgentKeyRoute, loginDeviceRoute])(
  "Login approval route $fullPath",
  (route) => {
    it("is public and accepts a user code without starting a preview", () => {
      expect(isPublicPath(route.fullPath)).toBe(true);
      const validate = route.options.validateSearch;
      if (typeof validate !== "function")
        throw new Error("Expected a search validator");
      expect(validate({ user_code: "2-abcd-efgh", ignored: "value" })).toEqual({
        user_code: "2-abcd-efgh",
      });
    });

    it("accepts missing and malformed search without throwing", () => {
      const validate = route.options.validateSearch;
      if (typeof validate !== "function")
        throw new Error("Expected a search validator");
      expect(validate({})).toEqual({});
      expect(validate({ user_code: "garbage!" })).toEqual({
        user_code: "garbage!",
      });
      for (const user_code of [null, 123, ["ABCD-EFGH"], {}]) {
        expect(validate({ user_code })).toEqual({ user_code: "" });
      }
    });
  },
);

it("keeps login-code minting free of code input parameters", () => {
  const validate = loginCodeRoute.options.validateSearch;
  if (typeof validate !== "function")
    throw new Error("Expected a search validator");
  expect(validate({ user_code: "ABCD-EFGH" })).toEqual({});
});

it("preserves the reviewer email login override only for an explicit true value", () => {
  const route = Object.values(router.routesById).find(
    (entry) => entry.fullPath === "/login",
  );
  const validate = route?.options.validateSearch;
  if (typeof validate !== "function")
    throw new Error("Expected a login search validator");
  for (const enable_email of [true, "true"]) {
    expect(validate({ enable_email, return_to: "/dashboard" })).toEqual({
      enable_email: true,
      return_to: "/dashboard",
    });
  }
  for (const enable_email of [undefined, false, "false", 1, "1", "TRUE", "", [true], {}]) {
    expect(validate({ enable_email })).toEqual({});
  }
});

describe("OAuth completion route registration", () => {
  it("registers the completion component outside the backend OAuth namespace", () => {
    expect(oauthCompleteRoute.fullPath).toBe("/oauth-complete");
  });
});

it("protects per-platform setup routes and accepts scalar prefill values", () => {
  expect(channelBotSetupRoute.fullPath).toBe("/channel-bots/connect/$platform");
  expect(isPublicPath("/channel-bots/connect/telegram")).toBe(false);
  const validate = channelBotSetupRoute.options.validateSearch;
  if (typeof validate !== "function")
    throw new Error("Expected a search validator");
  expect(
    validate({
      label: "a".repeat(150),
      target_org_id: ["org"],
      request_id: "invalid",
      bot_token: "private",
      future_field: "value",
      nested: { value: "ignored" },
    }),
  ).toEqual({
    label: "a".repeat(128),
    target_org_id: undefined,
    request_id: undefined,
    bot_token: "private",
    future_field: "value",
  });
});

it("mounts the admin billing page behind admin auth with a URL-driven tab", () => {
  const route = Object.values(router.routesById).find((r) => r.fullPath === "/admin/billing");
  if (!route) throw new Error("admin billing route is not registered");
  expect(isPublicPath("/admin/billing")).toBe(false);
  const validate = route.options.validateSearch;
  if (typeof validate !== "function") throw new Error("Expected a search validator");
  for (const tab of ["overview", "rates", "settings"]) expect(validate({ tab })).toEqual({ tab });
  expect(validate({ tab: "secrets" })).toEqual({});
  expect(validate({ tab: ["rates"] })).toEqual({});
});

import {
  adminToolsRoute,
  providersRedirectRoute,
  servicesRedirectRoute,
} from "./router";
import { useAuthStore } from "./stores/auth-store";
import type { User } from "./types/api";

const initialAuth = useAuthStore.getState();
afterEach(() => useAuthStore.setState(initialAuth));

describe.each([
  ["/dashboard", "/billing", "?tab=usage"],
  [router.routesByPath["/assistant"].id, "/assistant", "?panel=billing"],
] as const)("Protected route transition %s", (id, pathname, searchStr) => {
  it("redirects inside the router so sign-out HTTP can finish", async () => {
    const route = Object.values(router.routesById).find(entry => entry.id === id);
    if (!route?.options.beforeLoad) throw new Error("Protected route guard missing");
    useAuthStore.setState({ user: null, isAuthenticated: false, isLoading: false });
    const assign = vi.spyOn(window.location, "assign").mockImplementation(() => {});
    try {
      await expect(Promise.resolve().then(() => route.options.beforeLoad!({ location: { pathname, searchStr } } as never))).rejects.toMatchObject({
        options: { to: "/login", search: { return_to: `${window.location.origin}${pathname}${searchStr}` } },
      });
      expect(assign).not.toHaveBeenCalled();
    } finally { assign.mockRestore(); }
  });
  it("waits while the existing session is still being restored", async () => {
    const route = Object.values(router.routesById).find(entry => entry.id === id);
    if (!route?.options.beforeLoad) throw new Error("Protected route guard missing");
    useAuthStore.setState({ user: null, isAuthenticated: false, isLoading: true });
    await expect(Promise.resolve().then(() => route.options.beforeLoad!({ location: { pathname, searchStr } } as never))).resolves.toBeUndefined();
  });
});

it.each([false, true])("keeps direct sign-in accessible and handles pending skill intent (matching return: %s)", (matchingReturn) => {
  const auth = Object.values(router.routesById).find(route => route.id === "/auth");
  if (!auth?.options.beforeLoad) throw new Error("Auth guard missing");
  useAuthStore.setState({ isAuthenticated: true, isLoading: false });
  const setup = createSkillSetup("research-paper-writing-rigor");
  const search = new URLSearchParams({ direct: "true" });
  if (matchingReturn) {
    search.set("return_to", `/assistant?skill=${setup.skill}&skillSetup=${setup.skillSetup}`);
  }
  try {
    expect(auth.options.beforeLoad({ location: { pathname: "/login", searchStr: `?${search}` } } as never)).toBeUndefined();
    expect(claimSkillSetup(setup, "direct-login-user")).toBe(matchingReturn);
  } finally {
    clearPendingSkillSetup();
  }
});

const catalogUser: User = {
  id: "catalog-user",
  email: "catalog@example.test",
  display_name: "Catalog Manager",
  avatar_url: null,
  email_verified: true,
  mfa_enabled: false,
  is_admin: false,
  is_operator: true,
  role: "operator",
  is_active: true,
  created_at: "2026-10-13T00:00:00Z",
  capabilities: { manage_catalog: true },
};

for (const route of [providersRedirectRoute, servicesRedirectRoute]) {
  describe(`Catalog management guard ${route.fullPath}`, () => {
    const guard = route.options.beforeLoad!;
    const context = { location: { pathname: route.fullPath } } as never;
    it("allows Catalog Managers", async () => {
      useAuthStore.setState({ user: catalogUser });
      await expect(
        Promise.resolve().then(() => guard(context)),
      ).resolves.toBeUndefined();
    });
    it("allows admins without the capability field", async () => {
      useAuthStore.setState({
        user: {
          ...catalogUser,
          role: "admin",
          is_admin: true,
          capabilities: undefined,
        },
      });
      await expect(
        Promise.resolve().then(() => guard(context)),
      ).resolves.toBeUndefined();
    });
    it.each([
      {
        ...catalogUser,
        role: "user" as const,
        is_operator: false,
        capabilities: undefined,
      },
      { ...catalogUser, capabilities: { manage_catalog: false } },
      { ...catalogUser, capabilities: undefined },
      null,
    ])("redirects users without catalog access", async (user) => {
      useAuthStore.setState({ user });
      const result = Promise.resolve().then(() => guard(context));
      if (route === servicesRedirectRoute && user?.role === "operator") {
        await expect(result).resolves.toBeUndefined();
      } else {
        await expect(result).rejects.toMatchObject({
          options: { to: "/keys" },
        });
      }
    });
  });
}

it("keeps the provider OAuth callback accessible without catalog permission", async () => {
  useAuthStore.setState({
    user: {
      ...catalogUser,
      role: "user",
      is_operator: false,
      capabilities: undefined,
    },
  });
  const guard = providersRedirectRoute.options.beforeLoad!;
  await expect(
    Promise.resolve().then(() =>
      guard({ location: { pathname: "/providers/callback" } } as never),
    ),
  ).resolves.toBeUndefined();
});

describe("Tools management direct URL guard", () => {
  const guard = adminToolsRoute.options.beforeLoad!;
  it.each([
    [{ ...catalogUser, capabilities: { manage_tools: true } }, true],
    [
      {
        ...catalogUser,
        capabilities: { manage_tools: true, manage_catalog: true },
      },
      true,
    ],
    [
      {
        ...catalogUser,
        role: "admin",
        is_admin: true,
        capabilities: undefined,
      },
      true,
    ],
    [{ ...catalogUser, capabilities: { manage_catalog: true } }, false],
    [{ ...catalogUser, capabilities: undefined }, false],
    [null, false],
  ])("checks the live backend capability", async (user, allowed) => {
    useAuthStore.setState({ user: user as User | null });
    const result = Promise.resolve().then(() => guard({} as never));
    if (allowed) await expect(result).resolves.toBeUndefined();
    else
      await expect(result).rejects.toMatchObject({ options: { to: "/tools" } });
  });
});


describe("NyxBot usage tab", () => {
  const route = Object.values(router.routesById).find((entry) => entry.fullPath === "/admin/usage")!;
  it("preserves the URL tab before authentication has loaded", () => {
    useAuthStore.setState({ user: null, isLoading: true });
    const validate = route.options.validateSearch;
    if (typeof validate !== "function") throw new Error("Expected a search validator");
    expect(validate({ tab: "nyxbot" })).toMatchObject({ tab: "nyxbot" });
    expect(validate({ tab: "unknown" })).toMatchObject({ tab: "dashboard" });
  });
  it.each([
    ["admin", false, true],
    ["operator", false, true],
    ["user", true, true],
    ["user", false, false],
  ] as const)("gates NyxBot for %s with usage read %s", async (role, readUsage, allowed) => {
    useAuthStore.setState({ isLoading: false, user: { ...catalogUser, role, is_admin: role === "admin", is_operator: role === "operator", capabilities: { read_admin_usage: readUsage } } });
    const guard = route.options.beforeLoad!;
    const context = { search: { tab: "nyxbot" }, location: { searchStr: "?tab=nyxbot" } } as never;
    const result = Promise.resolve().then(() => guard(context));
    if (allowed) await expect(result).resolves.toBeUndefined();
    else await expect(result).rejects.toMatchObject({ options: { to: "/admin/usage", search: { tab: "dashboard" }, replace: true } });
  });
});

describe("Feature flag admin route boundary", () => {
  const admin = Object.values(router.routesById).find(
    (route) => route.fullPath === "/admin",
  )!;
  const guard = admin.options.beforeLoad!;
  const flagUser: User = {
    ...catalogUser,
    is_operator: false,
    role: "user",
    capabilities: { read_feature_flags: true, create_feature_flags: true },
  };
  it("allows regular feature flag role holders to open their page", async () => {
    useAuthStore.setState({
      user: flagUser,
      isAuthenticated: true,
      isLoading: false,
    });
    await expect(
      Promise.resolve().then(() =>
        guard({ location: { pathname: "/admin/feature-flags" } } as never),
      ),
    ).resolves.toBeUndefined();
  });
  it.each(["/admin/users", "/admin/roles", "/admin/billing", "/admin/usage"])(
    "redirects flag-only users away from %s",
    async (pathname) => {
      useAuthStore.setState({
        user: flagUser,
        isAuthenticated: true,
        isLoading: false,
      });
      await expect(
        Promise.resolve().then(() =>
          guard({ location: { pathname } } as never),
        ),
      ).rejects.toMatchObject({ options: { to: "/admin/feature-flags" } });
    },
  );
  it("rejects a plain user from feature flag administration", async () => {
    useAuthStore.setState({
      user: { ...flagUser, capabilities: undefined },
      isAuthenticated: true,
      isLoading: false,
    });
    await expect(
      Promise.resolve().then(() =>
        guard({ location: { pathname: "/admin/feature-flags" } } as never),
      ),
    ).rejects.toMatchObject({ options: { to: "/dashboard" } });
  });
});

it("keeps the existing authenticated homepage redirect and leaves public visitors on the website", () => {
  const home = Object.values(router.routesById).find(route => route.id === "/");
  if (!home?.options.beforeLoad) throw new Error("Homepage guard missing");
  useAuthStore.setState({ isAuthenticated: true, isLoading: false });
  expect(() => home.options.beforeLoad!({} as never)).toThrowError(
    expect.objectContaining({ options: expect.objectContaining({ to: "/assistant" }) }),
  );
  useAuthStore.setState({ isAuthenticated: false, isLoading: false });
  expect(home.options.beforeLoad({} as never)).toBeUndefined();
  useAuthStore.setState({ isAuthenticated: true, isLoading: true });
  expect(home.options.beforeLoad({} as never)).toBeUndefined();
});

it("registers the website and solution pages without replacing the auth or docs routes", () => {
  for (const path of ["/nyxbot", "/solutions", "/solutions/$slug", "/how-it-works", "/security", "/agents", "/integrations", "/pricing", "/contact", "/login", "/register", "/nyxbot/onboarding", "/docs/$"]) {
    expect(Object.values(router.routesById).some(route => route.fullPath === path)).toBe(true);
  }
});
