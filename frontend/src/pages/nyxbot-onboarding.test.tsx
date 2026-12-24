import {
  focusManager,
  QueryClient,
  QueryClientProvider,
} from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import {
  act,
  render,
  screen,
  waitFor,
  cleanup,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { NyxbotOnboardingPage } from "./nyxbot-onboarding";
import { nyxbotI18n } from "@/features/nyxbot-onboarding/i18n";
import {
  GOOGLE_WORKSPACE_SCOPES,
  nyxbotSearchSchema,
} from "@/schemas/nyxbot-onboarding";
import { ApiError } from "@/lib/api-client";
import type { UserServiceResponse } from "@/schemas/keys";

const { get, post, redirect, auth, telegram } = vi.hoisted(() => ({
  get: vi.fn(),
  post: vi.fn(),
  redirect: vi.fn(),
  telegram: vi.fn(),
  auth: {
    user: { id: "owner", display_name: "Avery", email: "avery@example.com" },
    isAuthenticated: true,
    isLoading: false,
  },
}));
vi.mock("@/lib/api-client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api-client")>()),
  api: { get, post },
  apiClient: (path: string, options?: { method?: string; body?: unknown }) =>
    options?.method === "POST" ? post(path, options.body) : get(path),
}));
vi.mock("@/lib/navigation", () => ({
  hardRedirect: redirect,
  openExternal: redirect,
}));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: Object.assign(
    (selector: (s: typeof auth) => unknown) => selector(auth),
    { getState: () => auth },
  ),
}));
vi.mock("@/components/auth/web-device-login", () => ({
  WebDeviceLogin: ({ returnTo }: { returnTo: string }) => (
    <button data-return-to={returnTo}>Continue with the NyxID app</button>
  ),
}));

const googleKey = {
  id: "google-1",
  catalog_service_slug: "api-google",
  status: "active",
  is_active: true,
  granted_scopes: GOOGLE_WORKSPACE_SCOPES,
};
const catalog = {
  slug: "api-google",
  provider_config_id: "google-provider",
  credential_mode: "both",
  has_platform_oauth_credentials: true,
  platform_scope_allowlist: GOOGLE_WORKSPACE_SCOPES,
};
let keys: object[];
let catalogResponse: typeof catalog;
let publicConfig: { social_providers: string[]; email_auth_enabled: boolean };
let userServices: Pick<
  UserServiceResponse,
  "id" | "slug" | "is_active" | "credential_source"
>[];
let client: QueryClient;
function makeRouter() {
  const root = createRootRoute();
  const onboarding = createRoute({
    getParentRoute: () => root,
    path: "/nyxbot/onboarding",
    validateSearch: (search) => nyxbotSearchSchema.parse(search),
    component: NyxbotOnboardingPage,
  });
  return createRouter({
    routeTree: root.addChildren([onboarding]),
    history: createMemoryHistory({
      initialEntries: [window.location.pathname + window.location.search],
    }),
    defaultPendingMinMs: 0,
  });
}
let router: ReturnType<typeof makeRouter>;
async function mount() {
  client = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  router = makeRouter();
  await router.load();
  const page = render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await waitFor(() => expect(router.state.status).toBe("idle"));
  return page;
}

beforeEach(async () => {
  vi.clearAllMocks();
  vi.stubGlobal("fetch", telegram);
  sessionStorage.clear();
  window.history.replaceState(
    null,
    "",
    "/nyxbot/onboarding?step=channel&channel=telegram",
  );
  auth.isAuthenticated = true;
  auth.isLoading = false;
  keys = [googleKey];
  catalogResponse = catalog;
  publicConfig = {
    social_providers: ["google", "github", "apple"],
    email_auth_enabled: false,
  };
  userServices = [
    {
      id: "workspace-service",
      slug: "api-google-workspace",
      is_active: true,
      credential_source: { type: "personal" },
    },
    {
      id: "ornn-service",
      slug: "ornn-api",
      is_active: true,
      credential_source: {
        type: "org",
        allowed: true,
        org_id: "org-1",
        org_name: "Shared",
        role: "member",
      },
    },
    {
      id: "llm-service",
      slug: "chrono-llm-public",
      is_active: true,
      credential_source: { type: "personal" },
    },
  ];
  await nyxbotI18n.changeLanguage("en");
  get.mockImplementation(async (path: string) => {
    if (path === "/keys") return { keys };
    if (path === "/keys/google-1") return keys[0];
    if (path === "/catalog/api-google") return catalogResponse;
    if (path === "/public/config") return publicConfig;
    if (path === "/channel-platforms") return { platforms: [{ platform: "telegram", enabled: true }] };
    if (path === "/user-services") return { services: userServices };
    if (path.startsWith("/providers/google-provider/connect/oauth"))
      return {
        authorization_url:
          "https://accounts.google.com/o/oauth2/v2/auth?state=test",
      };
    if (path === "/channel-bots/managed-onboarding/whatsapp")
      return { available: true, feature_types: [""] };
    if (path === "/channel-bots/business-bot")
      return {
        id: "business-bot",
        platform: "telegram",
        status: "active",
        is_active: true,
        webhook_registered: true,
      };
    throw new Error(`Unexpected request: ${path}`);
  });
  post.mockImplementation(async (path: string) => {
    if (path === "/keys") {
      keys = [{ ...googleKey, status: "pending_auth", granted_scopes: [] }];
      return keys[0];
    }
    throw new Error(`Unexpected mutation: ${path}`);
  });
});
afterEach(() => {
  cleanup();
  router?.history.destroy();
  client?.clear();
  focusManager.setFocused(undefined);
  vi.unstubAllGlobals();
});

async function toChannel() {
  await screen.findByRole("heading", { name: "Connect a customer channel" });
}

function expectNoGoogleRequests() {
  expect(
    get.mock.calls.filter(([path]) =>
      /^\/(keys(?:\/|$)|catalog\/api-google$)/.test(String(path)),
    ),
  ).toEqual([]);
}

describe("Nyxbot onboarding", () => {
  it.each([
    "/nyxbot/onboarding?channel=telegram",
    "/nyxbot/onboarding?step=unknown&channel=telegram",
  ])(
    "normalizes %s to the account URL without dropping the referral",
    async (path) => {
      window.history.replaceState(null, "", path);
      await mount();
      await screen.findByRole("heading", { name: "Sign in to NyxID" });
      expect(router.state.location.search).toEqual({
        step: "account",
        channel: "telegram",
      });
      expect(router.history.length).toBe(1);
      expect(get).not.toHaveBeenCalledWith("/keys");
    },
  );
  it.each([
    ["account", "Sign in to NyxID"],
    ["source", "Connect a data source"],
    ["channel", "Connect a customer channel"],
  ] as const)(
    "opens and reloads the distinct %s URL",
    async (step, heading) => {
      window.history.replaceState(
        null,
        "",
        `/nyxbot/onboarding?step=${step}&channel=telegram`,
      );
      sessionStorage.setItem(
        "nyxbot-onboarding:owner",
        JSON.stringify({
          channel: "telegram",
        }),
      );
      const first = await mount();
      await screen.findByRole("heading", { name: heading });
      expect(router.state.location.search.step).toBe(step);
      first.unmount();
      client.clear();
      router.history.destroy();
      await mount();
      await screen.findByRole("heading", { name: heading });
      expect(router.state.location.search.step).toBe(step);
      expect(post).not.toHaveBeenCalled();
    },
  );
  it("keeps browser Back/Forward in sync with the visible step and grants", async () => {
    window.history.replaceState(
      null,
      "",
      "/nyxbot/onboarding?step=source&channel=telegram",
    );
    await mount();
    await userEvent.click(
      await screen.findByRole("button", { name: /^Continue$/ }),
    );
    await waitFor(() => expect(redirect).toHaveBeenCalledTimes(1));
    expect(router.state.location.search.step).toBe("source");
    await router.navigate({
      to: "/nyxbot/onboarding",
      search: { step: "channel", channel: "telegram" },
    });
    await toChannel();
    expect(router.state.location.search).toEqual({
      step: "channel",
      channel: "telegram",
    });
    await act(async () => router.history.back());
    await screen.findByRole("heading", { name: "Connect a data source" });
    expect(router.state.location.search.step).toBe("source");
    await act(async () => {
      await client.invalidateQueries({ queryKey: ["keys"] });
    });
    expect(
      screen.getByRole("heading", { name: "Connect a data source" }),
    ).toBeVisible();
    await act(async () => router.history.forward());
    await toChannel();
    expect(router.state.location.search.step).toBe("channel");
    await userEvent.click(screen.getByRole("button", { name: "Back" }));
    await screen.findByRole("heading", { name: "Connect a data source" });
    expect(router.state.location.search.step).toBe("source");
    expect(post).toHaveBeenCalledWith(
      "/keys",
      expect.objectContaining({ service_slug: "api-google" }),
    );
  });
  it.each(["source", "channel", "success", "link"])(
    "guards an unauthenticated %s URL",
    async (step) => {
      auth.isAuthenticated = false;
      window.history.replaceState(
        null,
        "",
        `/nyxbot/onboarding?step=${step}&channel=telegram`,
      );
      await mount();
      await screen.findByRole("heading", { name: "Sign in to NyxID" });
      expect(router.state.location.search).toEqual({
        step: "account",
        channel: "telegram",
      });
      expect(router.history.length).toBe(1);
      expect(get).not.toHaveBeenCalledWith("/keys");
      expect(post).not.toHaveBeenCalled();
    },
  );
  it.each(["channel"])(
    "keeps %s independent of Google requests, including saved pending keys and reload/focus",
    async (step) => {
      keys = [];
      window.history.replaceState(
        null,
        "",
        `/nyxbot/onboarding?step=${step}&channel=telegram`,
      );
      sessionStorage.setItem(
        "nyxbot-onboarding:owner",
        JSON.stringify({
          googleKeyId: "google-1",
        }),
      );
      const first = await mount();
      const heading = "Connect a customer channel";
      await screen.findByRole("heading", { name: heading });
      expectNoGoogleRequests();
      first.unmount();
      client.clear();
      router.history.destroy();
      await mount();
      await screen.findByRole("heading", { name: heading });
      await act(async () => {
        focusManager.setFocused(false);
        focusManager.setFocused(true);
        await client.invalidateQueries();
      });
      expect(router.state.location.search.step).toBe(step);
      expect(router.history.length).toBe(1);
      expectNoGoogleRequests();
      expect(post).not.toHaveBeenCalled();
      expect(telegram).not.toHaveBeenCalled();
      if (step === "channel") {
        expect(
          get.mock.calls.every(([path]) => ["/user-services", "/channel-platforms"].includes(String(path))),
        ).toBe(true);
      }
    },
  );
  it("unmounts data-source queries when continuing to channel and remounts them only on Back", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding?step=source");
    sessionStorage.setItem(
      "nyxbot-onboarding:owner",
      JSON.stringify({ googleKeyId: "google-1", channel: "telegram" }),
    );
    await mount();
    await screen.findByText("Google Workspace connected");
    await waitFor(() => expect(client.isFetching()).toBe(0));
    expect(get).toHaveBeenCalledWith("/keys", {
      authorityGuard: expect.any(Function),
    });
    for (const path of ["/catalog/api-google", "/keys/google-1"])
      expect(get).toHaveBeenCalledWith(path);
    await userEvent.click(screen.getByRole("button", { name: /^Continue$/ }));
    await waitFor(() => expect(redirect).toHaveBeenCalledTimes(1));
    expect(router.state.location.search.step).toBe("source");
    await router.navigate({
      to: "/nyxbot/onboarding",
      search: { step: "channel", channel: "telegram" },
    });
    await toChannel();
    get.mockClear();
    await act(async () => {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
      await client.invalidateQueries();
    });
    expect(get.mock.calls.every(([path]) => ["/user-services", "/channel-platforms"].includes(String(path)))).toBe(
      true,
    );
    expect(post).not.toHaveBeenCalled();
    expect(telegram).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Back" }));
    await screen.findByText("Google Workspace connected");
    expect(get).toHaveBeenCalledWith("/keys", {
      authorityGuard: expect.any(Function),
    });
    for (const path of ["/catalog/api-google", "/keys/google-1"])
      expect(get).toHaveBeenCalledWith(path);
    expect(router.state.location.search.step).toBe("source");
  });
  it("replaces a link URL with channel when no registered bot exists", async () => {
    window.history.replaceState(
      null,
      "",
      "/nyxbot/onboarding?step=link&botId=forged&completed=true",
    );
    await mount();
    await toChannel();
    expect(router.state.location.search).toEqual({ step: "channel" });
    expect(router.history.length).toBe(1);
    expect(get).not.toHaveBeenCalledWith("/channel-bots/forged");
    expect(post).not.toHaveBeenCalled();
  });
  it("returns from link to channel and browser Back restores link without another registration", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding?step=link");
    sessionStorage.setItem("nyxbot-onboarding:owner", JSON.stringify({}));
    await mount();
    await screen.findByRole("heading", { name: "Connect a customer channel" });
    expect(router.state.location.search.step).toBe("channel");
    expect(router.history.length).toBe(1);
    expect(post).not.toHaveBeenCalled();
  });
  it.each([true, false])(
    "resolves a restored session before showing the account step (authenticated: %s)",
    async (authenticated) => {
      auth.isAuthenticated = false;
      auth.isLoading = true;
      const page = await mount();
      expect(screen.getByRole("status")).toHaveTextContent(
        "Checking your account and connected services.",
      );
      expect(
        screen.queryByRole("heading", { name: "Sign in to NyxID" }),
      ).not.toBeInTheDocument();
      expect(get).not.toHaveBeenCalledWith("/keys");
      auth.isAuthenticated = authenticated;
      auth.isLoading = false;
      page.rerender(
        <QueryClientProvider client={client}>
          <RouterProvider key={String(authenticated)} router={router} />
        </QueryClientProvider>,
      );
      await screen.findByRole("heading", {
        name: authenticated ? "Connect a customer channel" : "Sign in to NyxID",
      });
    },
  );
  it.each(["/keys", "/catalog/api-google"])(
    "does not render a provisional step while %s is loading",
    async (path) => {
      window.history.replaceState(null, "", "/nyxbot/onboarding?step=source");
      const previousGet = get.getMockImplementation()!;
      let resolveRequest: (() => void) | undefined;
      get.mockImplementation((requested: string) =>
        requested === path
          ? new Promise((resolve) => {
              resolveRequest = () => resolve(previousGet(requested));
            })
          : previousGet(requested),
      );
      await mount();
      await waitFor(() => expect(resolveRequest).toBeTypeOf("function"));
      expect(screen.getByRole("status")).toHaveTextContent(
        "Checking your account and connected services.",
      );
      expect(
        screen.queryByRole("heading", { name: "Connect a data source" }),
      ).not.toBeInTheDocument();
      expect(
        screen.queryByRole("heading", { name: "Connect a customer channel" }),
      ).not.toBeInTheDocument();
      expect(
        screen.queryByRole("button", { name: "Connect Google" }),
      ).not.toBeInTheDocument();
      await act(async () => resolveRequest?.());
      await screen.findByRole("heading", { name: "Connect a data source" });
      expect(screen.getByText("Account").closest("li")).toHaveAttribute(
        "data-state",
        "complete",
      );
      expect(screen.getByText("Data source").closest("li")).toHaveAttribute(
        "aria-current",
        "step",
      );
      expect(post).not.toHaveBeenCalled();
    },
  );
  it.each([
    "/nyxbot/onboarding?step=channel&provider_status=success",
    "/nyxbot/onboarding?step=source&provider_status=success",
    "/nyxbot/onboarding?provider_status=success",
  ])(
    "automatically advances from %s when Drive and Calendar are already authorized",
    async (path) => {
      window.history.replaceState(null, "", path);
      await mount();
      await toChannel();
      expect(router.state.location.search).toEqual({ step: "channel" });
      expect(
        screen.queryByRole("heading", { name: "Connect a data source" }),
      ).not.toBeInTheDocument();
      expect(post).not.toHaveBeenCalled();
      expect(redirect).not.toHaveBeenCalled();
    },
  );
  it("waits for the pending connection query before advancing, even with a connected key in the list", async () => {
    window.history.replaceState(
      null,
      "",
      "/nyxbot/onboarding?step=source&provider_status=success",
    );
    sessionStorage.setItem(
      "nyxbot-onboarding:owner",
      JSON.stringify({ googleKeyId: "google-1" }),
    );
    const previousGet = get.getMockImplementation()!;
    let resolveAuthorization: ((key: typeof googleKey) => void) | undefined;
    get.mockImplementation((path: string) =>
      path === "/keys/google-1"
        ? new Promise((resolve) => {
            resolveAuthorization = resolve;
          })
        : previousGet(path),
    );
    await mount();
    await waitFor(() => expect(resolveAuthorization).toBeTypeOf("function"));
    expect(
      screen.queryByRole("heading", { name: "Connect a data source" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Connect Google" }),
    ).not.toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent(
      "Checking your account and connected services.",
    );
    expect(
      screen.queryByRole("heading", { name: "Connect a customer channel" }),
    ).not.toBeInTheDocument();
    await act(async () => resolveAuthorization?.(googleKey));
    await toChannel();
    expect(post).not.toHaveBeenCalled();
  });
  it("keeps the explicit source URL after permissions become effective until Continue", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding?step=source");
    keys = [{ ...googleKey, status: "pending_auth", granted_scopes: [] }];
    sessionStorage.setItem(
      "nyxbot-onboarding:owner",
      JSON.stringify({ googleKeyId: "google-1" }),
    );
    await mount();
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: "Connect Google" }),
      ).toBeEnabled(),
    );
    keys = [googleKey];
    await act(async () => {
      await client.invalidateQueries({ queryKey: ["keys"] });
    });
    await screen.findByText("Google Workspace connected");
    expect(router.state.location.search.step).toBe("source");
    await userEvent.click(screen.getByRole("button", { name: /^Continue$/ }));
    await waitFor(() => expect(redirect).toHaveBeenCalledTimes(1));
    expect(router.state.location.search.step).toBe("source");
    expect(post).not.toHaveBeenCalled();
  });
  it("keeps a provider error on data source with sign-in preserved", async () => {
    keys = [];
    window.history.replaceState(
      null,
      "",
      "/nyxbot/onboarding?provider_status=error",
    );
    await mount();
    await screen.findByText(
      /Google authorization was cancelled or could not be completed/,
    );
    expect(screen.getByText("Signed in to NyxID")).toBeVisible();
    expect(
      screen.queryByRole("heading", { name: "Connect a customer channel" }),
    ).not.toBeInTheDocument();
    expect(post).not.toHaveBeenCalled();
  });
  it("keeps data source retryable when its grant check fails, without loading a saved channel", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding?step=source");
    sessionStorage.setItem(
      "nyxbot-onboarding:owner",
      JSON.stringify({ botId: "business-bot", channel: "telegram" }),
    );
    const previousGet = get.getMockImplementation()!;
    get.mockImplementation((path: string) =>
      path === "/keys"
        ? Promise.reject(new Error("Unavailable"))
        : previousGet(path),
    );
    await mount();
    await screen.findByText("We couldn't load your connections. Please retry.");
    expect(get).not.toHaveBeenCalledWith("/channel-bots/business-bot");
    expect(
      screen.queryByRole("heading", { name: "Almost there" }),
    ).not.toBeInTheDocument();
  });
  it("starts with all account choices and enters data source only after explicit account continuation", async () => {
    window.history.replaceState(
      null,
      "",
      "/nyxbot/onboarding?channel=telegram",
    );
    keys = [];
    await mount();
    await screen.findByRole("heading", { name: "Sign in to NyxID" });
    for (const provider of ["Google", "GitHub", "Apple", "the NyxID app"]) {
      expect(
        screen.getByRole("button", { name: `Continue with ${provider}` }),
      ).toBeVisible();
    }
    expect(get).not.toHaveBeenCalledWith("/keys");
    expect(
      screen.queryByRole("heading", { name: "Connect a data source" }),
    ).not.toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "Continue as Avery" }),
    );
    await screen.findByRole("heading", { name: "Connect a data source" });
    expect(screen.getByText("Signed in to NyxID")).toBeVisible();
    expect(screen.getByText("Avery")).toBeVisible();
    expect(screen.getByText("Google Drive")).toBeVisible();
    expect(screen.getByText("Google Calendar")).toBeVisible();
    expect(
      screen.getByText(/This permission is separate from signing in to NyxID/),
    ).toBeVisible();
    expect(screen.getByText("Data source").closest("li")).toHaveAttribute(
      "aria-current",
      "step",
    );
    expect(
      screen.queryByText("Google Workspace connected"),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Continue with Google" }),
    ).not.toBeInTheDocument();
    expect(post).not.toHaveBeenCalled();
    expect(redirect).not.toHaveBeenCalled();
  });
  it("returns to account from data source and keeps the account-data-channel order", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding");
    await mount();
    await userEvent.click(
      screen.getByRole("button", { name: "Continue as Avery" }),
    );
    await userEvent.click(
      await screen.findByRole("button", { name: /^Continue$/ }),
    );
    await waitFor(() => expect(redirect).toHaveBeenCalledTimes(1));
    expect(router.state.location.search.step).toBe("source");
    await router.navigate({
      to: "/nyxbot/onboarding",
      search: { step: "channel", channel: "telegram" },
    });
    await toChannel();
    await userEvent.click(screen.getByRole("button", { name: "Back" }));
    await screen.findByRole("heading", { name: "Connect a data source" });
    expect(
      screen.queryByRole("heading", { name: "Connect a customer channel" }),
    ).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Back" }));
    await screen.findByRole("heading", { name: "Sign in to NyxID" });
    expect(
      screen.getByRole("button", { name: "Continue as Avery" }),
    ).toBeEnabled();
    expect(
      screen.getByRole("button", { name: "Continue with Google" }),
    ).toBeVisible();
    expect(post).toHaveBeenCalledWith(
      "/keys",
      expect.objectContaining({ service_slug: "api-google" }),
    );
  });
  it("keeps an unauthenticated return on account and points QR and registration back to data source", async () => {
    auth.isAuthenticated = false;
    await mount();
    await screen.findByRole("heading", { name: "Sign in to NyxID" });
    const returnTo = `${window.location.origin}/nyxbot/onboarding?step=source&channel=telegram`;
    expect(
      screen.getByRole("button", { name: "Continue with the NyxID app" }),
    ).toHaveAttribute("data-return-to", returnTo);
    const registration = new URL(
      screen.getByRole("link", { name: "Sign up" }).getAttribute("href")!,
      window.location.origin,
    );
    expect(registration.searchParams.get("return_to")).toBe(returnTo);
    expect(
      screen.queryByRole("button", { name: /Continue as/ }),
    ).not.toBeInTheDocument();
    expect(get).not.toHaveBeenCalledWith("/keys");
  });
  it.each([
    ["google", "Google"],
    ["github", "GitHub"],
    ["apple", "Apple"],
  ])(
    "hands off configured %s login with the onboarding return URL",
    async (id, name) => {
      auth.isAuthenticated = false;
      await mount();
      const provider = await screen.findByRole("button", {
        name: `Continue with ${name}`,
      });
      await waitFor(() =>
        expect(provider).toHaveAttribute("aria-disabled", "false"),
      );
      await userEvent.click(provider);
      const target = new URL(
        redirect.mock.calls[0]![0],
        window.location.origin,
      );
      expect(target.pathname).toBe(`/api/v1/auth/social/${id}`);
      expect(target.searchParams.get("return_to")).toBe(
        `${window.location.origin}/nyxbot/onboarding?step=source&channel=telegram`,
      );
      expect(post).not.toHaveBeenCalled();
    },
  );
  it("keeps all four design sign-in methods visible when social providers are unconfigured", async () => {
    auth.isAuthenticated = false;
    publicConfig = { social_providers: [], email_auth_enabled: true };
    await mount();
    await screen.findByRole("link", { name: "Sign in with email" });
    expect(
      screen.getByRole("heading", { name: "Sign in to NyxID" }),
    ).toBeVisible();
    expect(screen.getByText("Continue to Nyxbot")).toBeVisible();
    for (const name of ["Google", "GitHub", "Apple", "the NyxID app"]) {
      expect(
        screen.getByRole("button", { name: `Continue with ${name}` }),
      ).toBeVisible();
    }
    expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
    expect(screen.getByRole("contentinfo")).toHaveTextContent("Back to Nyxbot");
    expect(
      screen.getByRole("button", { name: "Back to Nyxbot" }),
    ).toBeDisabled();
    const google = screen.getByRole("button", { name: "Continue with Google" });
    expect(google).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(google);
    expect(screen.getByRole("status")).toHaveTextContent(
      "Google sign-in is not available in this environment yet",
    );
    expect(redirect).not.toHaveBeenCalled();
    expect(post).not.toHaveBeenCalled();
  });
  it("only redirects enabled sign-in methods while retaining the other rows", async () => {
    auth.isAuthenticated = false;
    publicConfig.social_providers = ["github"];
    await mount();
    const github = screen.getByRole("button", { name: "Continue with GitHub" });
    await waitFor(() =>
      expect(github).toHaveAttribute("aria-disabled", "false"),
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Continue with Apple" }),
    );
    expect(redirect).not.toHaveBeenCalled();
    await userEvent.click(github);
    expect(redirect).toHaveBeenCalledTimes(1);
    expect(redirect.mock.calls[0]![0]).toContain("/api/v1/auth/social/github?");
  });
  it("retries a failed channel catalog without losing the Telegram selection", async () => {
    get.mockRejectedValueOnce(new Error("Catalog unavailable"));
    await mount();
    await userEvent.click(await screen.findByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("link", { name: "Connect channel" }))
      .toHaveAttribute("href", "/channel-bots/connect/telegram?onboarding=nyxbot");
    expect(post).not.toHaveBeenCalled();
  });
  it("falls back to bot tokens when Telegram creation is enabled but unconfigured", async () => {
    get.mockResolvedValueOnce({ platforms: [
      { platform: "telegram-new", enabled: true, platform_credentials: { configured: false } },
      { platform: "telegram", enabled: true },
    ] });
    await mount();
    await toChannel();
    expect(screen.getByRole("radio", { name: /Telegram/ })).toBeChecked();
    expect(screen.getByRole("link", { name: "Connect channel" })).toHaveAttribute(
      "href", "/channel-bots/connect/telegram?onboarding=nyxbot",
    );
    expect(await screen.findByText(/@BotFather/)).toBeVisible();
    expect(screen.queryByLabelText("Customer bot token")).not.toBeInTheDocument();
    expect(telegram).not.toHaveBeenCalled();
    expect(post).not.toHaveBeenCalled();
  });

  it.each(["en", "zh-CN", "zh-TW"])(
    "prefers native creation and keeps an existing-token link in %s",
    async (language) => {
      await nyxbotI18n.changeLanguage(language);
      const t = nyxbotI18n.getFixedT(null, "onboarding");
      get.mockResolvedValueOnce({ platforms: [
        { platform: "telegram", enabled: true },
        { platform: "telegram-new", enabled: true, platform_credentials: { configured: true } },
      ] });
      await mount();
      expect(await screen.findByRole("link", { name: t("connectChannel") }))
        .toHaveAttribute("href", "/channel-bots/connect/telegram-new?onboarding=nyxbot");
      expect(screen.getByRole("link", { name: t("telegramExisting") }))
        .toHaveAttribute("href", "/channel-bots/connect/telegram?onboarding=nyxbot");
      expect(post).not.toHaveBeenCalled();
    },
  );
  it.each([
    {},
    { botId: "old-bot", registrationId: "old-registration", channelUrl: "https://t.me/my_shop_bot" },
    {
      botId: "old-bot",
      registrationId: "old-registration",
      channelUrl: "https://example.com/other_bot",
    },
  ])("redirects a retired result URL to channel selection: %j", async (progress) => {
    window.history.replaceState(
      null,
      "",
      "/nyxbot/onboarding?step=success&botId=forged&completed=true",
    );
    sessionStorage.setItem(
      "nyxbot-onboarding:owner",
      JSON.stringify({ channel: "telegram", ...progress }),
    );
    await mount();
    await toChannel();
    expect(router.state.location.search.step).toBe("channel");
    expect(router.history.length).toBe(1);
    expect(post).not.toHaveBeenCalled();
  });
  it("leaves the channel unselected for a direct visitor and ignores the disabled WhatsApp option", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding");
    await mount();
    await userEvent.click(
      screen.getByRole("button", { name: "Continue as Avery" }),
    );
    await userEvent.click(
      await screen.findByRole("button", { name: /^Continue$/ }),
    );
    await waitFor(() => expect(redirect).toHaveBeenCalledTimes(1));
    expect(router.state.location.search.step).toBe("source");
    await router.navigate({
      to: "/nyxbot/onboarding",
      search: { step: "channel", channel: "telegram" },
    });
    await toChannel();
    expect(screen.getByRole("radio", { name: /Telegram/ })).not.toBeChecked();
    expect(screen.getByRole("radio", { name: /WhatsApp/ })).not.toBeChecked();
    await userEvent.click(screen.getByRole("radio", { name: /Telegram/ }));
    await userEvent.click(screen.getByRole("radio", { name: /WhatsApp/ }));
    expect(screen.getByRole("radio", { name: /Telegram/ })).toBeChecked();
    expect(screen.getByRole("radio", { name: /WhatsApp/ })).not.toBeChecked();
    expect(
      screen.getByRole("link", { name: "Connect channel" }),
    ).toHaveAttribute("href", "/channel-bots/connect/telegram?onboarding=nyxbot");
  });
  it.each(["referral", "saved"])(
    "disables WhatsApp setup even with a %s preselection",
    async (entry) => {
      if (entry === "referral") {
        window.history.replaceState(
          null,
          "",
          "/nyxbot/onboarding?step=channel&channel=whatsapp",
        );
      } else {
        sessionStorage.setItem(
          "nyxbot-onboarding:owner",
          JSON.stringify({ channel: "whatsapp" }),
        );
      }
      await mount();
      await toChannel();
      const whatsapp = screen.getByRole("radio", { name: /WhatsApp/ });
      expect(whatsapp).toBeDisabled();
      expect(whatsapp).not.toBeChecked();
      expect(whatsapp.closest("label")).toHaveTextContent("coming soon");
      await userEvent.click(whatsapp);
      expect(
        screen.queryByRole("button", { name: "Connect WhatsApp" }),
      ).not.toBeInTheDocument();
      expect(
        screen.queryByRole("button", { name: "Review spending cap" }),
      ).not.toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "Connect channel" }),
      ).toBeDisabled();
      expect(get).not.toHaveBeenCalledWith(
        "/channel-bots/managed-onboarding/whatsapp",
      );
      await userEvent.click(screen.getByRole("radio", { name: /Telegram/ }));
      expect(
        screen.getByRole("link", { name: "Connect channel" }),
      ).toBeVisible();
      expect(post).not.toHaveBeenCalled();
    },
  );
  it.each([
    "/nyxbot/onboarding?status=success",
    "/nyxbot/onboarding?provider_status=success",
    "/nyxbot/onboarding?step=source&provider_status=success",
    "/nyxbot/onboarding?step=channel&provider_status=success",
  ])("checks real scopes after OAuth instead of trusting %s", async (path) => {
    keys = [{ ...googleKey, granted_scopes: ["openid", "email", "profile"] }];
    window.history.replaceState(null, "", path);
    await mount();
    const button = await screen.findByRole("button", {
      name: "Connect Google",
    });
    await waitFor(() => expect(button).toBeEnabled());
    expect(
      screen.queryByText("Google Workspace connected"),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("heading", { name: "Connect a customer channel" }),
    ).not.toBeInTheDocument();
    await userEvent.click(button);
    await waitFor(() => expect(redirect).toHaveBeenCalled());
    const oauthCall = get.mock.calls.find(([path]) =>
      String(path).startsWith("/providers/google-provider/connect/oauth"),
    );
    const url = new URL(oauthCall![0], "http://localhost");
    expect(url.searchParams.get("key_id")).toBe("google-1");
    expect(url.searchParams.get("scope_override")?.split(",")).toEqual([
      ...GOOGLE_WORKSPACE_SCOPES,
    ]);
    expect(url.searchParams.get("redirect_path")).toBe(
      "/nyxbot/onboarding?step=source",
    );
    expect(
      JSON.parse(sessionStorage.getItem("nyxbot-onboarding:owner")!)
        .googleKeyId,
    ).toBe("google-1");
  });
  it("requests Drive and Calendar consent on click without using catalog configuration as a grant prerequisite", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding?step=source");
    keys = [];
    catalogResponse = {
      ...catalog,
      credential_mode: "user",
      has_platform_oauth_credentials: false,
      platform_scope_allowlist: [
        "openid",
        "email",
        "profile",
      ] as unknown as typeof GOOGLE_WORKSPACE_SCOPES,
    };
    await mount();
    const button = await screen.findByRole("button", {
      name: "Connect Google",
    });
    await waitFor(() => expect(button).toBeEnabled());
    expect(post).not.toHaveBeenCalled();
    await userEvent.click(button);
    await waitFor(() => expect(redirect).toHaveBeenCalledTimes(1));
    const oauthCall = get.mock.calls.find(([path]) =>
      String(path).startsWith("/providers/google-provider/connect/oauth"),
    );
    const url = new URL(oauthCall![0], "http://localhost");
    expect(url.searchParams.get("scope_override")?.split(",")).toEqual([
      ...GOOGLE_WORKSPACE_SCOPES,
    ]);
    expect(redirect).toHaveBeenCalledWith(
      "https://accounts.google.com/o/oauth2/v2/auth?state=test",
    );
  });
  it("shows an initiation rejection and retries the same connection without claiming user cancellation or consent", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding?step=source");
    keys = [];
    const message =
      "Requested scopes are not enabled for the shared Google OAuth app.";
    const previousGet = get.getMockImplementation()!;
    let attempts = 0;
    let rejectInitiation: (() => void) | undefined;
    get.mockImplementation((path: string) => {
      if (
        path.startsWith("/providers/google-provider/connect/oauth") &&
        attempts++ === 0
      ) {
        return new Promise((_, reject) => {
          rejectInitiation = () =>
            reject(
              new ApiError(400, {
                error: "validation_error",
                error_code: 1008,
                message,
              }),
            );
        });
      }
      return previousGet(path);
    });
    await mount();
    const button = await screen.findByRole("button", {
      name: "Connect Google",
    });
    await waitFor(() => expect(button).toBeEnabled());
    await userEvent.click(button);
    await waitFor(() => expect(rejectInitiation).toBeTypeOf("function"));
    expect(button).toBeDisabled();
    await userEvent.click(button);
    expect(attempts).toBe(1);
    await act(async () => rejectInitiation?.());
    await screen.findByText(message);
    expect(screen.getByRole("alert")).toHaveTextContent(
      "We couldn't open Google authorization.",
    );
    expect(screen.getByText("Signed in to NyxID")).toBeVisible();
    expect(
      screen.queryByText(/authorization was cancelled/),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText("Google Workspace connected"),
    ).not.toBeInTheDocument();
    expect(redirect).not.toHaveBeenCalled();
    await waitFor(() => expect(button).toBeEnabled());
    await userEvent.click(button);
    await waitFor(() => expect(redirect).toHaveBeenCalledTimes(1));
    expect(post).toHaveBeenCalledTimes(1);
  });
  it("requires a Google OAuth provider route before starting consent", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding?step=source");
    keys = [];
    catalogResponse = { ...catalog, provider_config_id: "" };
    await mount();
    await screen.findByText(
      /Google Drive and Calendar authorization is not available/,
    );
    expect(
      screen.getByRole("button", { name: "Connect Google" }),
    ).toBeDisabled();
    expect(post).not.toHaveBeenCalled();
  });
  it("continues from account to data source before resuming a saved channel", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding");
    sessionStorage.setItem(
      "nyxbot-onboarding:owner",
      JSON.stringify({ botId: "business-bot", channel: "telegram" }),
    );
    await mount();
    await screen.findByRole("heading", { name: "Sign in to NyxID" });
    expect(get).not.toHaveBeenCalledWith("/channel-bots/business-bot");
    await userEvent.click(
      screen.getByRole("button", { name: "Continue as Avery" }),
    );
    await screen.findByText("Google Workspace connected");
    expect(router.state.location.search.step).toBe("source");
    expect(get).not.toHaveBeenCalledWith("/channel-bots/business-bot");
    await userEvent.click(screen.getByRole("button", { name: /^Continue$/ }));
    await waitFor(() => expect(redirect).toHaveBeenCalledTimes(1));
    expect(router.state.location.search.step).toBe("source");
    expect(get).not.toHaveBeenCalledWith("/channel-bots/business-bot");
    expect(post).toHaveBeenCalledWith(
      "/keys",
      expect.objectContaining({
        service_slug: "api-google",
      }),
    );
  });
  it("updates channel content and step navigation with the feature's language", async () => {
    await mount();
    await toChannel();
    await act(async () => {
      await nyxbotI18n.changeLanguage("zh-CN");
    });
    await screen.findByRole("heading", { name: "连接客户渠道" });
    expect(screen.getByText("渠道").closest("li")).toHaveAttribute(
      "aria-current",
      "step",
    );
    expect(
      screen.getByRole("link", { name: "连接渠道" }),
    ).toBeVisible();

  });

  it("redirects legacy link URLs to the channel step", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding?step=link");
    sessionStorage.setItem(
      "nyxbot-onboarding:owner",
      JSON.stringify({ channel: "telegram" }),
    );
    await mount();
    await toChannel();
    expect(router.state.location.search.step).toBe("channel");
    expect(get).not.toHaveBeenCalledWith("/channel-bots/deleted-bot");
  });

  it("drops a deleted OAuth placeholder on retry instead of trapping the user", async () => {
    window.history.replaceState(null, "", "/nyxbot/onboarding?step=source");
    sessionStorage.setItem(
      "nyxbot-onboarding:owner",
      JSON.stringify({ googleKeyId: "deleted-key" }),
    );
    const previousGet = get.getMockImplementation()!;
    get.mockImplementation((path: string) =>
      path === "/keys/deleted-key"
        ? Promise.reject(Object.assign(new Error("Not found"), { status: 404 }))
        : previousGet(path),
    );
    await mount();
    await screen.findByText("We couldn't load your connections. Please retry.");
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    await userEvent.click(
      await screen.findByRole("button", { name: /^Continue$/ }),
    );
    await waitFor(() => expect(redirect).toHaveBeenCalledTimes(1));
    expect(router.state.location.search.step).toBe("source");
    expect(
      JSON.parse(sessionStorage.getItem("nyxbot-onboarding:owner")!)
        .googleKeyId,
    ).toBe("google-1");
  });
});
