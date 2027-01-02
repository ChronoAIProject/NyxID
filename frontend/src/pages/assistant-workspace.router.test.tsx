import { assistantAgentSchema, type AssistantAgent } from "@/schemas/assistant-nyxagent";
import { ASSISTANT_SHELL_ROUTES, withAccountPanelSearch, validateSettingsSearch } from "@/lib/assistant/account-panel-search";
import { useCreditsDenialStore } from "@/stores/credits-denial-store";
import type { ComponentProps, ReactNode } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
  waitFor,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { workspaceRequest, type WorkspaceRequest } from "@/schemas/workspace-request";
import type { AssistantHttpMockRequest } from "@/lib/assistant/assistant-http";
import enRequests from "@/i18n/locales/app/assistant-account/en.json";
import cnRequests from "@/i18n/locales/app/assistant-account/zh-CN.json";
import twRequests from "@/i18n/locales/app/assistant-account/zh-TW.json";
import { router as appRouter } from "@/router";
import { appI18n } from "@/i18n/instance";
import { translateUi } from "@/i18n/use-ui-translation";
import zhCN from "@/i18n/locales/app/zh-CN";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import {
  billingBenefitPreview,
  billingCatalog,
  billingReadiness,
  billingUsage,
  billingWallet,
} from "@/test/billing-fixture";
import {
  FEATURE_FLAG,
  userHasFeature,
  type FeatureFlag,
} from "@/lib/feature-flags";

const state = vi.hoisted(() => ({
  mock: false,
  mockUser: {} as User,
  logout: vi.fn(),
  walletPending: false,
  agents: [] as AssistantAgent[],
}));
const person: User = {
  id: "person",
  email: "person@example.com",
  display_name: "Person",
  avatar_url: null,
  email_verified: true,
  mfa_enabled: false,
  is_admin: false,
  is_active: true,
  created_at: "2026-01-01T00:00:00Z",
  capabilities: {
    billing_available: true,
    enabled_features: [FEATURE_FLAG.NYXAGENT_ENGINE],
  },
};
// Only the browser suite can generate trusted presses on visible controls.
vi.mock(import("@/components/assistant/workspace-decision-button"), async importOriginal => {
  const original = await importOriginal();
  return { ...original, DecisionButton: props => <original.DecisionButton {...props} review={false} /> };
});

vi.mock("@/lib/mock-data", () => ({
  isMockMode: () => state.mock,
  getMockUser: () => state.mockUser,
}));
const query = (data: unknown) => ({
  data,
  isLoading: false,
  isSuccess: true,
  isFetching: false,
  isError: false,
  refetch: vi.fn(),
});
vi.mock("@/hooks/use-nyxbot-agents", async importOriginal => ({
  ...await importOriginal<typeof import("@/hooks/use-nyxbot-agents")>(),
  useNyxBotAgents: () => query({ agents: state.agents }),
  useNyxBotChannels: () => query([]),
}));
vi.mock("@/hooks/use-billing", () => ({
  BILLING_INVOICES_PAGE_SIZE: 10,
  useCurrentBill: () => query(undefined),
  useBillingInvoices: () => query({ invoices: [], total: 0 }),
  useBillingWallet: () => {
    const wallet = billingWallet({ owner_id: person.id });
    return {
      ...query(state.walletPending ? undefined : wallet),
      readiness: state.walletPending ? undefined : billingReadiness(wallet),
      automaticRefreshPaused: false,
      isLoading: state.walletPending,
    };
  },
  useBillingUsage: () => query(billingUsage()),
  useBillingProfile: () => query({
    owner_id: "person", version: 0, customer_type: "individual", legal_name: null,
    registration_number: null, tax_id: null, address: null, source: "user_profile",
    updated_at: null, lago_sync_status: "not_provisioned", lago_synced_version: 0, lago_synced_at: null,
  }),
  useUpdateBillingProfile: () => ({ mutateAsync: vi.fn() }),
  useSyncBillingProfile: () => ({ mutateAsync: vi.fn() }),
  useTopUpHistory: () => query({ topups: [], total: 0 }),
  useProvisionBillingWallet: () => ({ mutateAsync: vi.fn() }),
  useTopUpBilling: () => ({ mutateAsync: vi.fn() }),
}));
vi.mock("@/hooks/use-billing-credits", () => ({
  useActiveCreditGrants: () => query({ grants: [] }),
  useCurrentAllowances: () => query({ allowances: [] }),
}));
vi.mock("@/hooks/use-keys", () => ({
  useCatalog: () => query(billingCatalog),
  useKeys: () => query([]),
}));
vi.mock("@/hooks/use-feature-flag", () => ({
  useFeature: (flag: FeatureFlag) =>
    useAuthStore((auth) => userHasFeature(auth.user, flag)),
}));
vi.mock("@/hooks/use-assistant-direct", () => ({
  useDirectAssistantChat: () => ({ conversations: [] }),
}));
vi.mock("@/hooks/use-assistant-workspace", () => ({
  useAssistantWorkspaceCounts: () => ({
    data: { artifacts: 0, pendingApprovals: 0 },
  }),
}));
vi.mock("@/hooks/use-auth", () => ({
  useLogout: () => ({ mutateAsync: state.logout }),
  useUser: () => query(person),
  useMfaSetup: () => ({ mutateAsync: vi.fn() }),
  useMfaVerifySetup: () => ({ mutateAsync: vi.fn() }),
  useMfaDisable: () => ({ mutateAsync: vi.fn() }),
  useRevokeSession: () => ({ mutateAsync: vi.fn() }),
}));
vi.mock("@/hooks/use-theme", () => ({
  useApplyTheme: vi.fn(),
  useResolvedTheme: () => "dark",
}));
vi.mock("@/components/dashboard/theme-toggle", () => ({
  ThemeToggle: () => null,
}));
vi.mock("@/components/assistant/nyxbot-settings-content", () => ({
  NyxBotSettingsContent: () => <button onClick={() => useCreditsDenialStore.getState().notify({ key: "nyxbot-action", payer: "self", actorId: "person" })}>Try NyxBot action</button>,
}));
vi.mock("@/components/assistant/approvals-view", () => ({ ApprovalsView: () => <h2>Approvals workspace content</h2> }));
vi.mock("@/components/assistant/plugins-view", () => ({ PluginsView: () => <h2>Plugins workspace content</h2> }));
vi.mock("@/components/assistant/assistant-chat-page", async () => {
  const { AssistantShell } = await import("@/components/assistant/assistant-shell");
  const { AssistantSidebar } = await import("@/components/assistant/assistant-sidebar");
  const Chat = () => <AssistantShell title="Chat" sidebar={<div data-testid={`sidebar-${userHasFeature(useAuthStore.getState().user, FEATURE_FLAG.NYXAGENT_ENGINE) ? "nyxagent" : "direct"}`}><AssistantSidebar conversations={[]} activeConversationId={undefined} onNewChat={vi.fn()} onSelect={vi.fn()} onDelete={vi.fn()} /></div>}><h2>Chat background</h2></AssistantShell>;
  return { DirectAssistantChatPage: Chat, NyxAgentAssistantChatPage: Chat };
});
vi.mock("@/components/assistant/mock-scenarios-action", () => ({
  MockScenariosAction: () => null,
}));
vi.mock("@/components/assistant/assistant-http-fixture-page", async () => {
  const { NyxAgentAssistantChatPage } = await import("@/components/assistant/assistant-chat-page");
  return { AssistantHttpFixtureBoundary: ({ children }: { children: ReactNode }) => children, AssistantHttpFixturePage: NyxAgentAssistantChatPage };
});
vi.mock("@/components/assistant/assistant-engine-sidebar", async () => {
  const { AssistantSidebar } =
    await import("@/components/assistant/assistant-sidebar");
  return {
    AssistantEngineSidebar: (props: ComponentProps<typeof AssistantSidebar>) => (
      <div data-testid={`sidebar-${userHasFeature(useAuthStore.getState().user, FEATURE_FLAG.NYXAGENT_ENGINE) ? "nyxagent" : "direct"}`}>
        <AssistantSidebar {...props} />
      </div>
    ),
  };
});
vi.mock("@/pages/assistant-learn", () => ({
  AssistantLearnPage: () => <h2>Learn workspace content</h2>,
}));
vi.mock("@/pages/automations", () => ({
  AutomationsPage: () => <h2>Automation workspace content</h2>,
}));
vi.mock("@/pages/login", () => ({
  LoginPage: () => <h2>Login route content</h2>,
}));
vi.mock("@/pages/machines", () => ({
  MachinesPage: () => <h2>Machine workspace content</h2>,
}));
vi.mock("@/pages/machine-setup", () => ({
  MachineSetupPage: () => <h2>Setup workspace content</h2>,
  MachinePairPage: () => <h2>Pairing workspace content</h2>,
}));
vi.mock("@/pages/machine-desktop", () => ({
  MachineDesktopPage: () => <h2>Standalone desktop content</h2>,
}));
function setEngine(enabled: boolean) {
  useAuthStore.setState({
    user: {
      ...person,
      capabilities: {
        ...person.capabilities,
        enabled_features: enabled ? [FEATURE_FLAG.NYXAGENT_ENGINE] : [],
      },
    },
  });
}

const originalAuth = useAuthStore.getState();
beforeEach(() => {
  state.mock = false;
  state.walletPending = false;
  state.agents = [];
  useCreditsDenialStore.getState().reset();
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
    const path = new URL(input instanceof Request ? input.url : String(input), "http://localhost").pathname;
    const fixtures: Record<string, unknown> = {
      "/api/v1/public/config": { mcp_url: "https://nyxid.test/mcp" },
      "/api/v1/sessions": [],
      "/api/v1/orgs": { orgs: [] },
      "/api/v1/billing/benefits": {
        ...billingBenefitPreview([]),
        grants: [],
        total_grants: 0,
      },
    };
    if (!(path in fixtures)) throw new Error(`Unexpected request: ${path}`);
    return new Response(JSON.stringify(fixtures[path]));
  }));
  state.mockUser = person;
  state.logout.mockReset();
  useAuthStore.getState().setUser(person);
  useAuthStore.setState({
    isLoading: false,
  });
});
afterEach(async () => {
  cleanup();
  await appI18n.changeLanguage("en");
  useAuthStore.getState().setUser(null);
  useAuthStore.setState(originalAuth);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function open(path: string) {
  const history = createMemoryHistory({ initialEntries: [path] });
  const router = createRouter({
    routeTree: appRouter.routeTree,
    history,
    defaultNotFoundComponent: appRouter.options.defaultNotFoundComponent,
  });
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  onTestFinished(async () => {
    await client.cancelQueries();
    client.clear();
  });
  await act(() => router.load());
  await act(() => vi.dynamicImportSettled());
  return router;
}

it.each(["/", "/login", "/register"])("defaults signed-in %s to Assistant", async (path) => {
  const router = await open(path);
  await waitFor(() => expect(router.state.location.pathname).toBe("/assistant"));
  expect(await screen.findByRole("heading", { name: "Chat background" })).toBeInTheDocument();
});

it.each(["/dashboard", "/dashboard?explicit=1"])(
  "preserves a signed-out explicit Studio visit %s through the login return",
  async (path) => {
    useAuthStore.setState({ user: null, isAuthenticated: false, isLoading: false });
    const assign = vi.spyOn(window.location, "assign").mockImplementation(() => undefined);
    const returnTo = `${window.location.origin}${path}`;
    const signedOut = await open(path);

    const loginPath = `/login?return_to=${encodeURIComponent(returnTo)}`;
    expect(signedOut.state.location.pathname).toBe("/login");
    expect(signedOut.state.location.search).toEqual({ return_to: returnTo });
    expect(assign).not.toHaveBeenCalled();
    cleanup();

    const previousUrl = window.location.href;
    try {
      window.history.replaceState({}, "", loginPath);
      useAuthStore.setState({ user: person, isAuthenticated: true, isLoading: false });
      await open(loginPath);
      expect(assign).toHaveBeenLastCalledWith(returnTo);
      expect(screen.queryByRole("heading", { name: "Chat background" })).not.toBeInTheDocument();
    } finally {
      window.history.replaceState({}, "", previousUrl);
    }
  },
);

it.each([
  ["/assistant/workspaces/share", {workspace:"wsp_00000000000000000000000000"}],
  ["/assistant/workspaces/agent", {agent:"66973522-e335-4028-98a3-ebeb9f9ee537",tab:"skills"}],
] as const)("keeps the local %s address through sign-in and never follows the nested return URL", async (route, selection) => {
  const return_to = "https://studio.example:8443/back?next=%2Fjobs&tab=a+b";
  const params = { ...selection, client_id: "studio", return_to };
  const path = route + "?" + new URLSearchParams(params);
  const assign = vi.spyOn(window.location, "assign").mockImplementation(() => undefined);
  useAuthStore.setState({ user: null, isAuthenticated: false, isLoading: false });
  const signedOut = await open(path);
  expect(signedOut.state.location.pathname).toBe("/login");
  const login = signedOut.state.location.href;
  expect(signedOut.state.location.search).toEqual({ return_to: window.location.origin + path });
  expect(assign).not.toHaveBeenCalled();
  cleanup();

  useAuthStore.setState({ user: person, isAuthenticated: true });
  await open(login);
  expect(new Set(assign.mock.calls.map(([target]) => target))).toEqual(new Set([window.location.origin + path]));
  cleanup();
  assign.mockClear();

  const verify = vi.fn(() => Response.json({ client_name: "Studio", return_to }));
  vi.stubGlobal("__nyxidAssistantHttpMock", verify);
  const signedIn = await open(path);
  expect(signedIn.state.location.search).toEqual(params);
  expect(await screen.findByRole("link", { name: /Back to Studio/ })).toHaveAttribute("href", return_to);
  expect(verify).toHaveBeenCalledWith(expect.objectContaining({
    endpoint: "/assistant/nyxagent/workspaces/share-return",
    init: expect.objectContaining({ method: "POST", body: JSON.stringify({ client_id: "studio", return_to }) }),
  }));
  expect(assign).not.toHaveBeenCalled();
  const validate = appRouter.routesByPath[route].options.validateSearch;
  expect(validate).toBeTypeOf("function");
  if (typeof validate === "function") {
    expect(validate({ agent: "own", ...params, consent: true, tools: "read_and_create", model: "new", description: "bad" })).toEqual(params);
    expect(validate({ ...selection, return_to: [return_to, "https://other.example"] })).toEqual(selection);
  }
});

it.each(["artifacts", "activity"])("keeps the unimplemented %s direct URL unavailable", async (view) => {
  await open(`/assistant/${view}`);
  expect(await screen.findByRole("heading", { name: "Page not found" })).toBeInTheDocument();
  expect(screen.queryByText("Artifacts")).not.toBeInTheDocument();
  expect(screen.queryByText("Activity")).not.toBeInTheDocument();
});

it("shows the preview placeholders in the Calvin server capability cohort", async () => {
  useAuthStore.setState({ user: { ...person, email: "calvin.tan@aelf.io", capabilities: {
    ...person.capabilities,
    enabled_features: [FEATURE_FLAG.NYXAGENT_ENGINE, FEATURE_FLAG.ASSISTANT_WORKSPACE_PREVIEW],
  } } });
  await open("/assistant");
  expect(await screen.findByText("Artifacts")).toBeInTheDocument();
  expect(screen.getByText("Activity")).toBeInTheDocument();
});

for (const nyxagent of [true, false]) {
  it.each([
    ["learn", "Learn", "Learn"],
    ["automations", "Automation", "Automations"],
    ["machines", "Machine", "Machines"],
    ["machines/new", "Setup", "Machines"],
    ["machines/pair?code=ABCD-EFGH", "Pairing", "Machines"],
    ["machines?tab=logins", "Machine", "Machines"],
  ])(
    `renders %s in the ${nyxagent ? "NyxAgent" : "legacy"} assistant shell and mobile drawer`,
    async (path, content, active) => {
      setEngine(nyxagent);
      await open(`/assistant/${path}`);
      expect(
        await screen.findByRole("heading", {
          name: `${content} workspace content`,
        }),
      ).toBeInTheDocument();
      const sidebar = screen.getByTestId(
        `sidebar-${nyxagent ? "nyxagent" : "direct"}`,
      );
      const expected = [
        "Home",
        "Learn",
        "Automations",
        "Machines",
        "Plugins",
        "Approvals",
      ];
      const labels = expected.map((label) => within(sidebar).getByText(label));
      for (let index = 1; index < labels.length; index++) {
        expect(labels[index - 1]!.compareDocumentPosition(labels[index]!)).toBe(
          Node.DOCUMENT_POSITION_FOLLOWING,
        );
      }
      expect(
        within(sidebar).getByRole("link", { name: active }),
      ).toHaveAttribute("aria-current", "page");
      expect(
        within(sidebar).queryByText("Devices & Nodes"),
      ).not.toBeInTheDocument();
      await userEvent.click(screen.getByRole("button", { name: "Open chats" }));
      const sidebars = screen.getAllByTestId(
        `sidebar-${nyxagent ? "nyxagent" : "direct"}`,
      );
      expect(sidebars).toHaveLength(2);
      expect(
        within(sidebars[1]!).getByRole("link", { name: active }),
      ).toHaveAttribute("aria-current", "page");
      await userEvent.click(
        within(sidebars[1]!).getByRole("link", { name: active }),
      );
      expect(
        screen.queryByRole("button", { name: "Close chats" }),
      ).not.toBeInTheDocument();
    },
  );
}

it("reaches Learn by keyboard from the signed-in workspace with skill runs off", async () => {
  const router = await open("/assistant");
  const sidebar = within(screen.getByTestId("sidebar-nyxagent"));
  sidebar.getByRole("link", { name: "Home" }).focus();
  await userEvent.tab();
  expect(sidebar.getByRole("link", { name: "Learn" })).toHaveFocus();
  await userEvent.keyboard("{Enter}");
  expect(await screen.findByRole("heading", { name: "Learn workspace content" })).toBeVisible();
  expect(router.state.location.pathname).toBe("/assistant/learn");
});

it("redirects the shipped automation URL preserving validated setup and agent", async () => {
  const setup = "11111111-1111-4111-8111-111111111111";
  const router = await open(
    `/automations?setup=${setup}&agent=coder&token=discard`,
  );
  expect(
    await screen.findByRole("heading", {
      name: "Automation workspace content",
    }),
  ).toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/assistant/automations");
  expect(router.state.location.search).toEqual({ setup, agent: "coder" });
});

it("keeps desktop standalone and all assistant workspace routes under the shared human-session guard", async () => {
  await open(
    "/assistant/machines/node/desktop?conversation_id=nyxagent%3Athread",
  );
  expect(
    await screen.findByRole("heading", { name: "Standalone desktop content" }),
  ).toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Open chats" }),
  ).not.toBeInTheDocument();
  const routes = appRouter.routesByPath;
  for (const path of [
    "/assistant/learn",
    "/assistant/workspace-requests/$id",
    "/assistant/automations",
    "/assistant/machines",
    "/assistant/machines/new",
    "/assistant/machines/pair",
    "/assistant/machines/$nodeId/desktop",
  ] as const) {
    expect(routes[path].options.beforeLoad).toBe(
      routes["/assistant/approvals"].options.beforeLoad,
    );
    expect(routes[path].options.validateSearch).toBeTypeOf("function");
    if (path === "/assistant/machines/$nodeId/desktop") {
      expect(routes[path].parentRoute.id).toBe("__root__");
    } else {
      expect(routes[path].parentRoute).toBe(routes["/assistant"].parentRoute);
    }
  }
});

for (const nyxagent of [true, false]) {
  it.each([
    ["settings", "privacy", "Account Settings", "Privacy"],
    ["billing", "usage", "Billing & Usage", "Usage"],
  ])(`opens %s over the ${nyxagent ? "NyxAgent" : "legacy"} view`, async (panel, panelTab, title, tab) => {
    setEngine(nyxagent);
    const router = await open(`/assistant/plugins?panel=${panel}&panelTab=${panelTab}`);
    const dialog = await screen.findByRole("dialog", { name: title });
    if (panel === "settings") expect(within(dialog).getByRole("heading", { name: tab })).toBeVisible();
    else expect(within(dialog).getByRole("tab", { name: tab })).toHaveAttribute("data-state", "active");
    expect(screen.getByRole("heading", { name: "Plugins workspace content", hidden: true })).toBeInTheDocument();
    expect(screen.getByTestId(`sidebar-${nyxagent ? "nyxagent" : "direct"}`)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Account menu", hidden: true })).toHaveClass("bg-overlay-strong");
    expect(router.state.location.pathname).toBe("/assistant/plugins");
  });
}

it.each(["display", "display/layout", "display/colors"])("keeps the Account Settings dialog name while the %s peer view is titled Display", async section => {
  await open(`/assistant/plugins?panel=settings&panelTab=${section}`);
  const dialog = await screen.findByRole("dialog", { name: "Account Settings" });
  expect(within(dialog).getByRole("heading", { name: "Display" })).toBeVisible();
  const segment = section === "display" ? "Appearance" : section === "display/layout" ? "Layout" : "Colors";
  expect(within(dialog).getByRole("tab", { name: segment })).toHaveAttribute("data-state", "active");
});

it.each([false, undefined])("strips unavailable billing capability %s with replace", async (billing_available) => {
  useAuthStore.setState({ user: { ...person, capabilities: { billing_available } } });
  const router = await open("/assistant?c=chat&panel=billing&panelTab=usage");
  await waitFor(() => expect(router.state.location.search).toEqual({ c: "chat" }));
  expect(router.history.length).toBe(1);
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it.each(["settings", "billing", "nyxbot"])("preserves a signed-out %s panel for login return_to", async (panel) => {
  useAuthStore.setState({ user: null, isAuthenticated: false, isLoading: false });
  const assign = vi.spyOn(window.location, "assign").mockImplementation(() => undefined);
  const path = `/assistant?panel=${panel}&panelTab=security`;
  const router = await open(path);
  expect(router.state.location.pathname).toBe("/login");
  expect(router.state.location.search).toEqual({ return_to: `${window.location.origin}${path}` });
  expect(assign).not.toHaveBeenCalled();
  expect(screen.getByRole("heading", { name: "Login route content" })).toBeVisible();
  expect(screen.queryByRole("button", { name: "Open chats" })).not.toBeInTheDocument();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it("retains DEV authentication and composes shared validators", async () => {
  state.mock = true;
  state.mockUser = { ...person, capabilities: { billing_available: true, enabled_features: [] } };
  useAuthStore.setState({ user: null, isAuthenticated: false, isLoading: false });
  const router = await open("/assistant?mock=1&panel=billing&panelTab=usage&panelPeriod=7d&panelServices=%5B%22example-llm%22%5D");
  expect(await screen.findByRole("tab", { name: "Usage" })).toHaveAttribute("data-state", "active");
  expect(useAuthStore.getState().isAuthenticated).toBe(true);
  expect(router.state.location.search).toMatchObject({ mock: 1, panel: "billing", panelTab: "usage", panelPeriod: "7d", panelServices: ["example-llm"] });
  expect(appRouter.routesByPath["/settings"].options.validateSearch).toBe(validateSettingsSearch);
  const layout = appRouter.routesByPath["/assistant"].parentRoute;
  expect(layout.parentRoute.id).toBe("__root__");
  for (const path of ASSISTANT_SHELL_ROUTES) {
    expect(appRouter.routesByPath[path].parentRoute).toBe(layout);
    expect(appRouter.routesByPath[path].options.beforeLoad).toBe(appRouter.routesByPath["/assistant/approvals"].options.beforeLoad);
    expect(appRouter.routesByPath[path].options.validateSearch).toBeTypeOf("function");
  }
  expect(withAccountPanelSearch(validateSettingsSearch)({ panel: "settings", panelTab: "privacy", tab: "route-tab" })).toEqual({ tab: "route-tab", panel: "settings", panelTab: "privacy" });
});

async function drawerAccountMenu() {
  await userEvent.click(screen.getByRole("button", { name: "Open chats" }));
  const sidebar = screen.getAllByTestId("sidebar-nyxagent")[1]!;
  await userEvent.click(within(sidebar).getByRole("button", { name: "Account menu" }));
  return screen.getByRole("menu");
}

it.each(["click", "keyboard"])("dismisses the drawer when opening a panel by %s", async (activation) => {
  const router = await open("/assistant/plugins");
  const menu = await drawerAccountMenu();
  const item = within(menu).getByRole("menuitem", { name: "Settings" });
  if (activation === "click") await userEvent.click(item);
  else { item.focus(); await userEvent.keyboard("{Enter}"); }
  expect(await screen.findByRole("dialog", { name: "Account Settings" })).toBeVisible();
  expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Close chats", hidden: true })).not.toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/assistant/plugins");
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(screen.getByRole("button", { name: "Account menu" })).toHaveFocus());
});

it.each(["Control", "Meta", "Shift", "Alt"])("keeps the drawer on %s-modified Studio navigation", async (modifier) => {
  const router = await open("/assistant/plugins");
  const menu = await drawerAccountMenu();
  const user = userEvent.setup();
  await user.keyboard(`{${modifier}>}`);
  await user.click(within(menu).getByRole("menuitem", { name: "Open Studio" }));
  await user.keyboard(`{/${modifier}}`);
  expect(screen.getAllByRole("button", { name: "Close chats" })).toHaveLength(2);
  expect(router.state.location.pathname).toBe("/assistant/plugins");
});

it("lets the menu consume Escape before the drawer and returns Settings focus to the account button", async () => {
  await open("/assistant/plugins");
  await drawerAccountMenu();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: "Close chats" })).toHaveLength(2);
  const trigger = within(screen.getAllByTestId("sidebar-nyxagent")[1]!).getByRole("button", { name: "Account menu" });
  await waitFor(() => expect(trigger).toHaveFocus());
  await userEvent.click(trigger);
  await userEvent.click(screen.getByRole("menuitem", { name: "Settings" }));
  expect(await screen.findByRole("dialog", { name: "Account Settings" })).toBeVisible();
  expect(screen.queryByRole("button", { name: "Close chats", hidden: true })).not.toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(screen.getByRole("button", { name: "Account menu" })).toHaveFocus());
});

it.each(["/assistant?panel=settings&panelTab=display", "/assistant?panel=billing&panelTab=usage", "/assistant/machines", "/assistant?panel=nyxbot"])("dismisses the drawer on location change to %s", async (to) => {
  const router = await open("/assistant/plugins");
  await userEvent.click(screen.getByRole("button", { name: "Open chats" }));
  await act(() => router.navigate({ to }));
  await waitFor(() => expect(screen.queryByRole("button", { name: "Close chats", hidden: true })).not.toBeInTheDocument());
});

it.each([true, false])("gates NyxBot account actions on NyxAgent availability (%s)", async (nyxagent) => {
  setEngine(nyxagent);
  await open("/assistant/plugins");
  await userEvent.click(screen.getByRole("button", { name: "Account menu" }));
  expect(screen.getAllByRole("menuitem").map((item) => item.textContent)).toEqual([
    "Settings", ...(nyxagent ? ["NyxBot settings", "Upper limits"] : []), "Billing", "Usage", "Open Studio", "Log out",
  ]);
  expect(screen.getByRole("menuitem", { name: "Open Studio" })).toHaveAttribute("href", "/dashboard");
});

it("can log out from the Settings profile", async () => {
  await open("/assistant?panel=settings");
  await userEvent.click(await screen.findByRole("button", { name: /^Profile/ }));
  await userEvent.click(await screen.findByRole("button", { name: "Log out" }));
  expect(state.logout).toHaveBeenCalledOnce();
});

it("hides Billing and Usage when unavailable", async () => {
  useAuthStore.setState({ user: { ...person, capabilities: {} } });
  await open("/assistant/plugins");
  await userEvent.click(screen.getByRole("button", { name: "Account menu" }));
  expect(screen.queryByRole("menuitem", { name: "Billing" })).not.toBeInTheDocument();
  expect(screen.queryByRole("menuitem", { name: "Usage" })).not.toBeInTheDocument();
});

it.each(["unknown", "%5B%22security%22%5D"])("uses the Settings root fallback for panelTab=%s", async (tab) => {
  await open(`/assistant?panel=settings&panelTab=${tab}`);
  expect(await screen.findByRole("button", { name: /^Profile/ })).toBeVisible();
});

it("restores focus to the account menu after closing", async () => {
  const router = await open("/assistant/plugins");
  const trigger = screen.getByRole("button", { name: "Account menu" });
  await userEvent.click(trigger);
  await userEvent.click(screen.getByRole("menuitem", { name: "Settings" }));
  const dialog = await screen.findByRole("dialog", { name: "Account Settings" });
  expect(screen.getByRole("button", { name: "Account menu", hidden: true })).toHaveClass("bg-overlay-strong");
  expect(router.state.location.pathname).toBe("/assistant/plugins");
  expect(document.title).toBe("nyxid - Plugins");
  await userEvent.click(within(dialog).getByRole("button", { name: "Close" }));
  await waitFor(() => expect(trigger).toHaveFocus());
  expect(router.state.location.search).toEqual({});
  await userEvent.click(screen.getByRole("button", { name: "Account menu" }));
  expect(screen.getByRole("menu")).toBeVisible();
});

it.each(["settings", "billing", "nyxbot"])("requires complete auth readiness for %s", async (panel) => {
  useAuthStore.setState({ user: null, isAuthenticated: true, isLoading: false });
  const router = await open(`/assistant?panel=${panel}`);
  expect(router.state.location.search).toMatchObject({ panel });
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  act(() => setEngine(true));
  expect(await screen.findByRole("dialog")).toBeVisible();
});

it.each(["billing", "nyxbot"])("replaces rejected %s after hydration/refresh and live capability change", async (panel) => {
  for (const retainedUser of [false, true]) {
    useAuthStore.setState({ user: retainedUser ? person : null, isAuthenticated: retainedUser, isLoading: true });
    const router = await open(`/assistant?panel=${panel}`);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(router.state.location.search).toMatchObject({ panel });
    act(() => useAuthStore.setState({ user: person, isAuthenticated: true, isLoading: false }));
    expect(await screen.findByRole("dialog")).toBeVisible();
    act(() => useAuthStore.setState({ user: { ...person, capabilities: {} } }));
    await waitFor(() => expect(router.state.location.search).toEqual({}));
    expect(router.history.length).toBe(1);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    cleanup();
  }
});

it.each([true, false])("waits for loading auth before resolving NyxAgent enabled=%s", async (enabled) => {
  useAuthStore.setState({ user: null, isAuthenticated: false, isLoading: true });
  const router = await open("/assistant?panel=nyxbot");
  expect(router.state.location.search).toEqual({ panel: "nyxbot" });
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  act(() => { setEngine(enabled); useAuthStore.setState({ isAuthenticated: true, isLoading: false }); });
  if (enabled) expect(await screen.findByRole("dialog", { name: "NyxBot settings" })).toBeVisible();
  else { await waitFor(() => expect(router.state.location.search).toEqual({})); expect(router.history.length).toBe(1); }
});

it.each(["/assistant/settings", "/assistant/settings/nyxbot", "/assistant/billing"])("returns unknown-path 404 for removed %s", async (path) => {
  const router = await open(path);
  expect(router.state.location.pathname).toBe(path);
  expect(router.state.matches.some((match) => match._notFound)).toBe(true);
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it.each([
  ["/assistant", "c=chat&draft=true&agent=a&g=group&mock=1"],
  ["/assistant/plugins", "mock=1"],
  ["/assistant/approvals", "mock=1"],
  ["/assistant/automations", "agent=a&setup=s&mock=1"],
  ["/assistant/machines", "tab=logins&machine=n&mock=1"],
  ["/assistant/machines/new", "setup=s&mock=1"],
  ["/assistant/machines/pair", "code=ABCD-EFGH&mock=1"],
])("preserves %s keys through open/update/close/Back", async (path, keys) => {
  const router = await open(`${path}?${keys}`);
  const initial = router.state.location.search;
  await userEvent.click(screen.getByRole("button", { name: "Account menu" }));
  await userEvent.click(screen.getByRole("menuitem", { name: "Settings" }));
  const dialog = await screen.findByRole("dialog", { name: "Account Settings" });
  expect(router.state.location.search).toMatchObject(initial);
  await userEvent.click(within(dialog).getByRole("button", { name: /^Security/ }));
  await waitFor(() => expect(router.state.location.search).toMatchObject({ ...initial, panel: "settings", panelTab: "security" }));
  expect(router.history.length).toBe(2);
  await act(() => router.history.back());
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(router.state.location.search).toEqual(initial);
  await act(() => router.history.forward());
  const reopened = await screen.findByRole("dialog", { name: "Account Settings" });
  expect(within(reopened).getByRole("heading", { name: "Security" })).toBeVisible();
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(router.state.location.search).toEqual(initial));
  expect(router.history.length).toBe(3);
  await act(() => router.history.back());
  const back = await screen.findByRole("dialog", { name: "Account Settings" });
  expect(back).toBeVisible();
  expect(within(back).getByRole("heading", { name: "Security" })).toBeVisible();
});

it("pushes Billing opening and tabs while section navigation keeps Back-to-close", async () => {
  const router = await open("/assistant?c=chat");
  await userEvent.click(screen.getByRole("button", { name: "Account menu" }));
  await userEvent.click(screen.getByRole("menuitem", { name: "Billing" }));
  const panel = await screen.findByRole("dialog", { name: "Billing & Usage" });
  expect(router.history.length).toBe(2);
  await userEvent.click(within(panel).getByRole("button", { name: "Benefits & allowances" }));
  expect(router.history.length).toBe(2);
  await act(() => router.history.back());
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(router.state.location.search).toEqual({ c: "chat" });
  await act(() => router.history.forward());
  expect(await screen.findByRole("dialog", { name: "Benefits & allowances" })).toBeVisible();
  await userEvent.click(screen.getByRole("tab", { name: "Usage" }));
  expect(router.history.length).toBe(3);
  await act(() => router.history.back());
  expect(await screen.findByRole("dialog", { name: "Benefits & allowances" })).toBeVisible();
});

it("consumes pending top-up before close so Back cannot replay after wallet resolution", async () => {
  state.walletPending = true;
  const router = await open("/assistant?c=chat&panel=billing&panelAction=topup");
  await screen.findByRole("dialog", { name: "Billing & Usage" });
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(router.state.location.search).toEqual({ c: "chat" }));
  act(() => { state.walletPending = false; });
  await act(() => router.history.back());
  expect(await screen.findByRole("dialog", { name: "Billing & Usage" })).toBeVisible();
  expect(router.state.location.search).toEqual({ c: "chat", panel: "billing" });
  expect(screen.queryByRole("dialog", { name: "Add credits" })).not.toBeInTheDocument();
});

it.each(["panel-first", "credits-first", "refresh"])("keeps credits visually and logically topmost (%s)", async (order) => {
  const router = await open(order === "credits-first" ? "/assistant/plugins" : "/assistant/plugins?panel=nyxbot");
  if (order !== "credits-first") await screen.findByRole("dialog", { name: "NyxBot settings" });
  act(() => useCreditsDenialStore.getState().notify({ key: "denial", payer: "self", actorId: "person" }));
  const credits = await screen.findByRole("dialog", { name: "Not enough credits to continue" });
  if (order === "credits-first") await act(() => router.navigate({ to: "/assistant/plugins", search: { panel: "nyxbot" } }));
  if (order === "refresh") { act(() => useAuthStore.setState({ isLoading: true })); act(() => useAuthStore.setState({ isLoading: false })); }
  expect(credits).toHaveStyle({ zIndex: "130" });
  await userEvent.keyboard("{Tab}");
  expect(credits.contains(document.activeElement)).toBe(true);
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Not enough credits to continue" })).not.toBeInTheDocument());
  const panel = await screen.findByRole("dialog", { name: "NyxBot settings" });
  expect(panel).toHaveStyle({ zIndex: "90" });
  await userEvent.click(within(panel).getByRole("button", { name: "Close" }));
  await waitFor(() => expect(router.state.location.search).toEqual({}));
});

it.each(["dismiss", "purchase"])("hands credits focus back after a NyxBot action (%s)", async (action) => {
  await open("/assistant/plugins?panel=nyxbot");
  const nyxbot = await screen.findByRole("dialog", { name: "NyxBot settings" });
  const trigger = within(nyxbot).getByRole("button", { name: "Try NyxBot action" });
  await userEvent.click(trigger);
  const denial = await screen.findByRole("dialog", { name: "Not enough credits to continue" });
  if (action === "dismiss") {
    await userEvent.click(within(denial).getByRole("button", { name: "Not now" }));
    await waitFor(() => expect(trigger).toHaveFocus());
  } else {
    await userEvent.click(within(denial).getByRole("button", { name: "Purchase credits" }));
    const topup = await screen.findByRole("dialog", { name: "Add credits" });
    expect(topup).toHaveStyle({ zIndex: "100" });
    await userEvent.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Add credits" })).not.toBeInTheDocument());
    expect(screen.getByRole("dialog", { name: "Billing & Usage" })).toBeVisible();
    await userEvent.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await userEvent.click(screen.getByRole("button", { name: "Account menu" }));
    expect(screen.getByRole("menu")).toBeVisible();
  }
});

it.each(["settings", "billing", "nyxbot"])("preserves signed-out %s deep links in login return_to", async (panel) => {
  useAuthStore.setState({ user: null, isAuthenticated: false, isLoading: false });
  const assign = vi.spyOn(window.location, "assign").mockImplementation(() => undefined);
  const path = `/assistant?panel=${panel}`;
  const router = await open(path);
  expect(router.state.location.pathname).toBe("/login");
  expect(router.state.location.search).toEqual({ return_to: `${window.location.origin}${path}` });
  expect(assign).not.toHaveBeenCalled();
  expect(screen.getByRole("heading", { name: "Login route content" })).toBeVisible();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it.each(ASSISTANT_SHELL_ROUTES)("retains nested NyxBot addressing over %s", async (route) => {
  const path = route.replace("$machineId", "machine-1");
  const router = await open(`${path}?panel=nyxbot&panelTab=tasks`);
  expect(await screen.findByRole("dialog", { name: "Tasks & specialists" })).toBeVisible();
  expect(router.state.location.search).toMatchObject({ panel: "nyxbot", panelTab: "tasks" });
  await userEvent.click(screen.getByRole("button", { name: "Close" }));
  await waitFor(() => expect(router.state.location.search.panel).toBeUndefined());
  expect(router.state.location.pathname).toBe(path);
});

it("searches NyxBot section keywords and opens the exact nested page", async () => {
  const router = await open("/assistant/plugins");
  await userEvent.click(screen.getAllByRole("button", { name: "Search" })[0]!);
  const search = await screen.findByRole("combobox");
  await userEvent.type(search, "timezone");
  await userEvent.click(await screen.findByRole("option", { name: /Automations NyxBot settings/ }));
  await waitFor(() => expect(router.state.location.search).toEqual({ panel: "nyxbot", panelTab: "automations" }));
  expect(router.state.location.pathname).toBe("/assistant/plugins");
});

it("excludes disabled adapter settings from assistant search", async () => {
  await open("/assistant/plugins");
  await userEvent.click(screen.getAllByRole("button", { name: "Search" })[0]!);
  await userEvent.type(await screen.findByRole("combobox"), "Adapter bindings");
  expect(screen.queryByRole("option", { name: /Adapter bindings/ })).not.toBeInTheDocument();
});

it("excludes unavailable push settings from assistant search", async () => {
  await open("/assistant/plugins");
  await userEvent.click(screen.getAllByRole("button", { name: "Search" })[0]!);
  await userEvent.type(await screen.findByRole("combobox"), "push");
  expect(screen.queryByRole("option", { name: /Notifications.*NyxBot settings/ })).not.toBeInTheDocument();
});

// Completeness lives in settings-search.test.ts. Keep the router contract fixed:
// one selection per fresh workspace, regardless of how many settings are added.
const SEARCH_JOURNEY_TIMEOUT = 15_000;
const scout = () => assistantAgentSchema.parse({ id: "scout", name: "Scout", kind: "specialist", status: "idle", created_at: "2026-01-01T00:00:00Z", last_active_at: "2026-01-01T00:00:00Z" });
async function searchWorkspace(language = "en") {
  appI18n.addResourceBundle("zh-CN", "app", zhCN, true, true);
  await appI18n.changeLanguage(language);
  state.agents = [scout()];
  const router = await open("/assistant/plugins");
  await screen.findByRole("heading", { name: "Plugins workspace content" });
  const user = userEvent.setup({ delay: null });
  await user.click(screen.getAllByRole("button", { name: translateUi("Search") })[0]!);
  const dialog = await screen.findByRole("dialog", { name: translateUi("Search") });
  const input = await within(dialog).findByRole("combobox");
  return { router, user, dialog, input };
}
it.each([
  { surface: "NyxBot consolidated Tasks", label: "Specialists working at once", title: "Tasks & specialists", hint: "NyxBot settings", address: { panel: "nyxbot", panelTab: "tasks" } },
  { surface: "Account nested Display view", label: "Maximum composer height", title: "Layout", hint: "Account Settings", address: { panel: "settings", panelTab: "display/layout" } },
  { surface: "Billing bill", label: "Past usage invoices", title: "This period's bill", hint: "Billing & Usage", address: { panel: "billing", panelTab: "billing", panelSection: "billing/bill" } },
])("opens $surface from its rendered search label", async ({ label, title, hint, address }) => {
  const { router, user, dialog, input } = await searchWorkspace();
  await user.type(input, label);
  await user.click(await within(dialog).findByRole("option", { name: `${title} ${hint}` }));
  await waitFor(() => expect(router.state.location.search).toEqual(address));
  expect(screen.queryByRole("dialog", { name: "Search" })).not.toBeInTheDocument();
}, SEARCH_JOURNEY_TIMEOUT);

it("opens the exact NyxBot section from a rendered setting label in zh-CN", async () => {
  const { router, user, dialog, input } = await searchWorkspace("zh-CN");
  await user.type(input, translateUi("Automatic task continuations"));
  await user.click(await within(dialog).findByRole("option", { name: `${translateUi("Tasks & specialists")} ${translateUi("NyxBot settings")}` }));
  await waitFor(() => expect(router.state.location.search).toEqual({ panel: "nyxbot", panelTab: "tasks" }));
  expect(screen.queryByRole("dialog", { name: translateUi("Search") })).not.toBeInTheDocument();
}, SEARCH_JOURNEY_TIMEOUT);

it("omits a disabled push setting from workspace search", async () => {
  const { user, dialog, input } = await searchWorkspace();
  await user.type(input, "Automation results");
  expect(within(dialog).queryByRole("option", { name: "Notifications NyxBot settings" })).not.toBeInTheDocument();
}, SEARCH_JOURNEY_TIMEOUT);

describe("workspace setup requests", () => {
  type Entry = WorkspaceRequest["requests"][number];
  const path = "/assistant/workspace-requests/review";
  const endpoint = "/assistant/nyxagent/workspaces/requests/review";
  const computer: Entry = {
    operation: "createRuntime", status: "not_sent",
    body: { name: "Studio", delivery: { type: "stream" }, external_id: "desk" },
  };
  const connection: Entry = {
    operation: "putConnection", status: "not_sent", workspace_id: "team",
    runtime_id: { external_id: "desk" }, runtime: { source: "new", name: "Studio" },
    body: { scopes: ["agents_manage", "work_perform", "work_create", "workspace_read"], spend_reporter: "accounting" },
  };
  const direct: Entry = {
    operation: "putConnection", status: "not_sent", workspace_id: "wsp_team", runtime_id: "rtm_desk",
    body: { scopes: ["workspace_read"] },
  };
  const department: Entry = {
    operation: "createDepartment", status: "not_sent", workspace_id: "team",
    body: { name: "Review", leader: { type: "agent", id: "editor" }, routing: "leader" },
  };
  const update: Entry = {
    operation: "updateDepartment", status: "not_sent", workspace_id: "team",
    department_id: "design", department_name: "Design", revision: 2, current_revision: 2,
    body: { name: "Illustration", instructions: "Sketch in pencil." },
  };
  const approve = () => screen.queryByRole("button", { name: "Approve" });
  const decline = () => screen.queryByRole("button", { name: "Decline" });
  let review: WorkspaceRequest;
  let writes: unknown[];
  let reads: string[];
  let decide: () => Response | Promise<Response>;

  beforeEach(() => {
    useAuthStore.getState().setUser({ ...person, capabilities: {
      billing_available: false, enabled_features: ["assistant:workspace-requests"],
    } });
    review = {
      id: "review", status: "waiting", expires_at: new Date(Date.now() + 86_400_000).toISOString(),
      requester: { kind: "app", id: "app", name: "Team builder" },
      digest: "first-review", requests: [computer],
    };
    writes = [];
    reads = [];
    decide = () => Response.json({ ...review, status: "sent" });
    vi.stubGlobal("__nyxidAssistantHttpMock", ({ endpoint: url, init }: AssistantHttpMockRequest) => {
      if (init.method === "POST") {
        writes.push({ url, body: JSON.parse(String(init.body)) });
        return decide();
      }
      reads.push(url);
      return Response.json(review);
    });
  });

  it("discloses access to each response on the full review page", async () => {
    await open(path);
    expect(await screen.findByText(/requester can read the outcome and each response/i)).toBeVisible();
  });

  it("names inactive targets and explains why they block approval", async () => {
    delete review.digest;
    review.requests = [{ operation: "createTrigger", status: "not_sent", body: {},
      inactive: [{ name: "Desk", reason: "archived" }, { name: "Editor", reason: "left" }],
    }];
    await open(path);
    const card = await screen.findByRole("article");
    expect(card).toHaveTextContent(/Desk is archived/);
    expect(card).toHaveTextContent(/Editor left the workspace/);
    expect(approve()).toBeNull();
  });

  it("distinguishes an archived workspace from a department this list archives", async () => {
    delete review.digest;
    review = workspaceRequest.parse({ ...review, requests: [
      { ...update, workspace_name: "Office", inactive: [{ name: "Office", reason: "workspace_archived" }] },
      { operation: "createTrigger", status: "not_sent", body: {},
        inactive: [{ name: "Desk", reason: "will_archive" }] },
    ] });
    await open(path);
    expect(await screen.findByText(/workspace is archived/i)).toBeVisible();
    expect(screen.getByText(/this list archives Desk/i)).toBeVisible();
    expect(approve()).toBeNull();
    expect(decline()).toBeVisible();
  });

  it("names missing template settings and asks for a new list before approval", async () => {
    delete review.digest;
    const template = { title: "Report", goal: "Check" };
    review = workspaceRequest.parse({ ...review, requests: [computer, {
      operation: "updateTrigger", status: "not_sent", body: { template },
      current: { enabled: true, source: { type: "schedule", cron: "0 9 * * *", time_zone: "UTC" },
        template: { ...template, limits: { max_depth: 2 }, review: { type: "leader" } } },
      missing_template_fields: ["limits.max_depth", "review"],
    }] });
    await open(path);
    const warning = await screen.findByRole("alert");
    expect(warning).toHaveTextContent(/missing.*levels below the goal/i);
    expect(warning).toHaveTextContent(/required review/i);
    expect(screen.getByText(/send a new list/i)).toBeVisible();
    const next = screen.getByText("New work").closest("dt")?.nextElementSibling;
    expect(next).not.toHaveTextContent(/review · none|limits · \{\}/);
    expect(approve()).toBeNull();
    expect(decline()).toBeVisible();
  });

  it("names raised schedule limits and a change to the required review", async () => {
    delete review.digest;
    const template = { title: "Report", goal: "Check", department_id: "desk" };
    review = workspaceRequest.parse({ ...review, requests: [computer, {
      operation: "updateTrigger", status: "not_sent",
      current: { enabled: true, source: { type: "schedule", cron: "0 9 * * *", time_zone: "UTC" },
        template: { ...template, limits: { max_depth: 0, max_children: 3 }, review: { type: "leader" } } },
      body: { template: { ...template, limits: { max_depth: 2, max_children: 5 },
        review: { type: "leader", role: "Editor" } } },
      raised_template_limits: [{ key: "max_depth", before: 0, after: 2 }, { key: "max_children", before: 3, after: 5 }],
      template_review_changed: true,
    }] });
    await open(path);
    const warning = await screen.findByRole("alert");
    expect(warning).toHaveTextContent(/levels below the goal.*from 0 to 2/i);
    expect(warning).toHaveTextContent(/direct subtasks per work item.*from 3 to 5/i);
    expect(warning).toHaveTextContent(/required review would change/i);
    expect(warning).not.toHaveTextContent(/missing/i);
    expect(screen.getByText(/send a new list/i)).toBeVisible();
    expect(approve()).toBeNull();
    expect(decline()).toBeVisible();
    expect(writes).toEqual([]);
  });

  it("explains when a scheduled agent takes no work", async () => {
    delete review.digest;
    review = workspaceRequest.parse({ ...review, requests: [{
      operation: "createTrigger", status: "not_sent", body: {},
      inactive: [{ name: "Reporter", reason: "takes_no_work" }],
    }] });
    await open(path);
    expect(await screen.findByText("Reporter doesn’t accept work.")).toBeVisible();
    expect(approve()).toBeNull();
    expect(decline()).toBeVisible();
    expect(writes).toEqual([]);
  });

  it.each([true, false])("directs only schedule changes that need a person to the workspace page (%s)", async required => {
    delete review.digest;
    review = workspaceRequest.parse({ ...review, status: "failed", reason_code: "request_refused", requests: [
      { ...computer, status: "sent" },
      { operation: "updateTrigger", status: "refused", body: { enabled: true }, ...(required && { schedule_refused: true }) },
      update,
    ] });
    await open(path);
    const notice = await screen.findByText(/earlier requests took effect/i);
    expect(notice).toHaveTextContent(/later requests were not sent/i);
    if (required) {
      expect(notice).toHaveTextContent(/this page can’t approve.*edit the schedule on the workspace page/i);
      expect(notice).not.toHaveTextContent(/workspace refused a request/i);
    } else {
      expect(notice).toHaveTextContent(/workspace refused a request/i);
      expect(notice).not.toHaveTextContent(/workspace page/i);
    }
  });

  it.each([true, false])("explains a refusal after partial delivery (limit %s)", async limit => {
    delete review.digest;
    review.status = "failed";
    review.reason_code = "request_refused";
    review.requests = [{ ...computer, status: "sent" }, {
      operation: "updateWorkspace", status: "refused", body: { limits: { max_depth: 5 } },
      ...(limit && { limit_refused: true }),
    }, { operation: "createTrigger", status: "not_sent", body: {} }];
    await open(path);
    const notice = await screen.findByText(/earlier requests took effect/i);
    expect(notice).toBeVisible();
    expect(notice).toHaveTextContent(/later requests were not sent/i);
    expect(notice).toHaveTextContent(/app can send a new list/i);
    if (limit) expect(notice).toHaveTextContent(/can’t raise or remove a limit.*workspace settings/i);
    else expect(notice).not.toHaveTextContent(/workspace settings/i);
    expect(screen.queryByText("On")).toBeNull();
  });

  it("preserves the request through sign-in without fetching it", async () => {
    useAuthStore.getState().setUser(null);
    const router = await open(path);
    expect(router.state.location.pathname).toBe("/login");
    expect(router.state.location.search).toEqual({ return_to: window.location.origin + path });
    expect(reads).toEqual([]);
  });

  it.each(["requests", "plans"])("waits for account restoration before resuming a %s window", async kind => {
    useAuthStore.getState().setUser(null);
    useAuthStore.setState({ isLoading: true });
    const target = `/assistant/review/${kind}/66973522-e335-4028-98a3-ebeb9f9ee537?popup=1`;
    const router = await open(target + "&return_to=https://other.example");
    expect(router.state.location.pathname).toBe(target.split("?")[0]);
    await act(async () => useAuthStore.setState({ isLoading: false }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    expect(router.state.location.search).toEqual({ return_to: window.location.origin + target });
    expect(reads).toEqual([]);
    expect(writes).toEqual([]);
  });

  it("shows the unknown address page without the flag and never reads the request", async () => {
    useAuthStore.getState().setUser(person);
    await open(path);
    expect(await screen.findByRole("heading", { name: "Page not found" })).toBeVisible();
    expect(reads).toEqual([]);
  });

  it.each(["unknown", "foreign"])("shows the same 404 for a request with a %s id", async id => {
    const read = vi.fn(() => Response.json({ error: id, message: "private detail" }, { status: 404 }));
    vi.stubGlobal("__nyxidAssistantHttpMock", read);
    await open("/assistant/workspace-requests/" + id);
    expect(await screen.findByRole("heading", { name: "Page not found" })).toBeVisible();
    expect(read).toHaveBeenCalledWith(expect.objectContaining({ endpoint: "/assistant/nyxagent/workspaces/requests/" + id }));
    expect(screen.queryByText("private detail")).toBeNull();
    expect(approve()).toBeNull();
  });

  it("shows the original five operations in order with full instructions, push address and permissions", async () => {
    const url = "https://push.example/" + "a".repeat(600) + "?queue=one&group=two";
    const instructions = "Read the whole text.\n" + "x".repeat(10_000) + " End.";
    review.requests = [
      { ...computer, body: { ...computer.body, visibility: "public", principal: "service",
        delivery: { type: "push", url, max_batch: 35 } } },
      { operation: "rotateRuntimeSecret", status: "not_sent", runtime_id: "rtm_office", runtime_name: "Office",
        body: { overlap_seconds: 360 } },
      connection,
      { ...department, body: { ...department.body, description: "Read drafts", instructions,
          members: [{ type: "member", id: "reader" }], limits: { max_runs_per_period: 13 },
          max_concurrent_runs: 8, external_id: "proofs" } },
      update,
    ];
    await open(path);
    expect(await screen.findByText(/Team builder/)).toBeVisible();
    const entries = screen.getAllByRole("article");
    expect(entries).toHaveLength(5);
    const facts = [
      ["Register", "Studio", "service", "Any workspace administrator", "platform administrator", "Push", url, "35", "desk"],
      ["Replace", "signing secret", "Office · rtm_office", "360"],
      ["Connect", "this new computer", "Studio", "desk", "team", "Register, change and archive its own agents",
        "Act for its own agents", "Create top-level work", "all members", "receive its events", "accounting"],
      ["Create", "Review", "Read drafts", instructions, "Agent · editor", "Member · reader", "leader", "Runs per period", "13", "8", "proofs"],
      ["Update", "Design", "design", "Illustration", "Sketch in pencil."],
    ];
    facts.forEach((values, index) => values.forEach(value => expect(entries[index]?.textContent).toContain(value)));
    expect(approve()).toBeEnabled();
    expect(decline()).toBeEnabled();
  });

  it("defaults simultaneous runs to 10 only for a department created without a limit", async () => {
    review.requests = [
      department,
      { ...department, body: { ...department.body, name: "Editing", max_concurrent_runs: 8 } },
      { ...update, body: { limits: { max_depth: null, future_limit: 0 } } },
    ];
    await open(path);
    await screen.findByText("Review");
    const [created, explicit, updated] = screen.getAllByRole("article");
    const label = "Maximum simultaneous runs";
    expect(within(created!).getByText(label).closest("dt")?.nextElementSibling).toHaveTextContent(/^10$/);
    expect(within(explicit!).getByText(label).closest("dt")?.nextElementSibling).toHaveTextContent(/^8$/);
    expect(updated).not.toHaveTextContent(label);
    expect(updated).toHaveTextContent("Levels below the goal · null");
    expect(updated).toHaveTextContent("future_limit · 0");
  });

  it.each([
    ["en", enRequests], ["zh-CN", cnRequests], ["zh-TW", twRequests],
  ] as const)("names all 14 department limits in %s and keeps their values", async (language, catalog) => {
    const limits = [
      ["max_depth", 2, "Levels below the goal"],
      ["max_children", 5, "Direct subtasks per work item"],
      ["max_descendants", 30, "Total subtasks per goal"],
      ["max_handoffs", 4, "Hand-offs per goal"],
      ["max_messages", 120, "Agent messages per goal including follow-ups"],
      ["max_asks", 12, "Agent questions per goal including follow-ups"],
      ["max_follow_ups", 6, "Follow-up goals per original goal"],
      ["max_revisions", 3, "Change requests per work item"],
      ["max_attempts", 7, "Attempts per work item"],
      ["max_returns", 9, "Returns to the queue without an attempt"],
      ["max_unclaimed_seconds", 600, "Time to claim work in seconds"],
      ["max_runs_per_period", 50, "Runs per period"],
      ["max_spend_micros_per_period", 1000000, "Spending per period in millionths"],
      ["max_spend_micros_per_root", 250000, "Spending per goal in millionths"],
    ] as const;
    if (language !== "en") appI18n.addResourceBundle(language, "app", catalog, true, true);
    await appI18n.changeLanguage(language);
    const values = Object.fromEntries(limits.map(([key, value]) => [key, value]));
    review.requests = [{ ...department, body: { ...department.body, limits: values } }];
    await open(path);
    const card = await screen.findByRole("article");
    for (const [key, value, label] of limits) {
      expect(card).not.toHaveTextContent(key);
      expect(card).toHaveTextContent(`${catalog[label]} · ${value}`);
    }
  });

  it("names the agent key and an owned computer and shows default identity and visibility", async () => {
    review.requester = { kind: "agent_key", id: "key", name: "Planner" };
    review.requests = [computer, { ...connection, runtime: { source: "owned", id: "existing", name: "Office" } }];
    await open(path);
    expect(await screen.findByText(/Planner/)).toBeVisible();
    const [first, second] = screen.getAllByRole("article");
    for (const value of ["You", "Private", "Stream"]) expect(first).toHaveTextContent(value);
    for (const value of ["Office", "existing", "desk"]) expect(second).toHaveTextContent(value);
    expect(approve()).toBeEnabled();
  });

  it("shows unknown fields and untrusted words literally without HTML, Markdown or links", async () => {
    const text = '<img src="sample"> **read** [open](https://example.org) <a href="/">here</a>';
    review.requester.name = text;
    review.requests = [{ ...computer, body: {
      name: text, delivery: { type: "stream", future_option: false }, extra_setting: { label: text, value: 0 }, note: text,
    } }];
    await open(path);
    const entry = await screen.findByRole("article");
    expect(entry.textContent).toContain(text);
    for (const word of ["future_option", "false", "extra_setting", "label", "value", "0", "note"]) expect(entry).toHaveTextContent(word);
    expect(entry.querySelector("a, img, strong")).toBeNull();
    expect(screen.getByRole("heading", { name: "Workspace setup requests" }).parentElement?.textContent).toContain(text);
    expect(screen.queryByRole("link", { name: "here" })).toBeNull();
    expect(screen.queryByText("first-review")).toBeNull();
  });

  it("rejects unexpected service answers without displaying their contents", async () => {
    vi.stubGlobal("__nyxidAssistantHttpMock", () => Response.json({ ...review, requests: [{ ...computer, answer: "private detail" }] }));
    await open(path);
    expect(await screen.findByRole("alert")).toHaveTextContent("Could not load");
    expect(screen.queryByText("private detail")).toBeNull();
    expect(approve()).toBeNull();
  });

  it("hides a decision response for a different review instead of offering the old decision again", async () => {
    decide = () => Response.json({ ...review, id: "other", requests: [update] });
    await open(path);
    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Could not load");
    expect(screen.queryByText("Illustration")).toBeNull();
    expect(approve()).toBeNull();
    expect(decline()).toBeNull();
  });

  it("removes both decisions when the waiting period ends", async () => {
    review.status = "expired";
    review.expires_at = new Date(Date.now() - 1).toISOString();
    await open(path);
    expect(await screen.findByText("Expired")).toBeVisible();
    expect(screen.getByText(/24 hours/)).toBeVisible();
    expect(approve()).toBeNull();
    expect(decline()).toBeNull();
  });

  it.each<[string, (typeof review.requests)[number], RegExp]>([
    ["missing computer", { ...connection, runtime: { source: "missing" }, unreadable: ["runtime"] }, /desk isn’t registered yet.*can’t approve/i],
    ["missing agent", { operation: "updateWorkspace", status: "not_sent", workspace_id: "team", revision: 2,
      body: { coordinator: "editor", coordinator_reads_all: true }, unreadable: ["agent"] }, /Could not read an agent for request 2/],
    ["missing schedule", { operation: "updateTrigger", status: "not_sent", workspace_id: "team", trigger_id: "daily",
      revision: 2, body: { enabled: true }, unreadable: ["trigger"] }, /Could not review schedule daily/],
    ["missing agent key", { operation: "createAgent", status: "not_sent", workspace_id: "team",
      body: { key_id: "key", agent: { name: "Reporter", owner: { type: "person", id: "me" } } },
      unreadable: ["key"] }, /Could not verify your agent key for request 2/],
    ["missing digest", computer, /can’t approve/i],
  ])("blocks approval for a %s but still allows decline", async (reason, entry, message) => {
    review.requests = [computer, entry];
    if (reason === "missing digest") delete review.digest;
    await open(path);
    expect(await screen.findByText(message)).toBeVisible();
    expect(approve()).toBeNull();
    expect(decline()).toBeEnabled();
    expect(screen.getByRole("button", { name: "Reload" })).toBeEnabled();
  });

  it("identifies every unreadable target in its request and reloads names beside IDs before approval", async () => {
    delete review.digest;
    review.requests = [
      computer,
      { ...direct, unreadable: ["workspace", "runtime"] },
      { ...update, workspace_name: "Art", department_name: undefined, current_revision: undefined, unreadable: ["department"] },
    ];
    await open(path);
    const reload = await screen.findByRole("button", { name: "Reload" });
    const entries = screen.getAllByRole("article");
    expect(within(entries[0]!).queryByRole("alert")).toBeNull();
    expect(entries[1]).toHaveTextContent("Could not read workspace wsp_team for request 2.");
    expect(entries[1]).toHaveTextContent("Could not read computer rtm_desk for request 2.");
    expect(entries[2]).toHaveTextContent("Could not read department design for request 3.");
    expect(entries[2]).toHaveTextContent("Art · team");
    expect(approve()).toBeNull();
    expect(decline()).toBeEnabled();

    review.digest = "after-reload";
    review.requests = [
      computer, { ...direct, workspace_name: "Print", runtime_name: "Press" }, { ...update, workspace_name: "Art" },
    ];
    fireEvent.click(reload);
    const button = await screen.findByRole("button", { name: "Approve" });
    const connectionCard = screen.getAllByRole("article")[1]!;
    expect(connectionCard).toHaveTextContent("Print · wsp_team");
    expect(connectionCard).toHaveTextContent("Press · rtm_desk");
    expect(screen.getByRole("alert")).toHaveTextContent(/review has changed/i);
    expect(screen.getByRole("heading", { name: "Workspace setup requests" })).toHaveFocus();
    expect(reads).toEqual([endpoint, endpoint]);
    expect(writes).toEqual([]);
    fireEvent.click(button);
    await waitFor(() => expect(writes).toEqual([{ url: endpoint + "/decide", body: { decision: "approve", digest: "after-reload" } }]));
  });

  it("allows only reload or decline for an unreadable target even with a digest", async () => {
    review.requests = [{ ...direct, workspace_name: "Print", unreadable: ["runtime"] }];
    decide = () => Response.json({ ...review, status: "declined" });
    await open(path);
    const button = await screen.findByRole("button", { name: "Decline" });
    expect(approve()).toBeNull();
    expect(screen.getByRole("button", { name: "Reload" })).toBeEnabled();
    fireEvent.click(button);
    expect(await screen.findByText("Declined")).toBeVisible();
    expect(writes).toEqual([{ url: endpoint + "/decide", body: { decision: "decline" } }]);
  });

  it("shows a failed revision change without reload or a decision", async () => {
    review.status = "failed";
    review.reason_code = "revision_changed";
    delete review.digest;
    review.requests = [{ ...update, current_revision: 3 }];
    await open(path);
    expect(await screen.findByText("The department has changed since the request was made.")).toBeVisible();
    expect(screen.getByText("Failed")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Reload" })).toBeNull();
    expect(approve()).toBeNull();
    expect(decline()).toBeNull();
  });

  it.each([
    ["waiting", "Waiting for your decision", "not_sent", "Not sent"],
    ["sending", "Sending", "in_progress", "In progress"],
    ["sent", "Sent", "sent", "Sent"],
    ["declined", "Declined", "not_sent", "Not sent"],
    ["expired", "Expired", "not_sent", "Not sent"],
    ["failed", "Failed", "refused", "Refused"],
    ["failed", "Failed", "outcome_unknown", "Outcome unknown"],
  ] as const)("shows %s and %s with entry status %s", async (status, label, entryStatus, entryLabel) => {
    review.status = status;
    review.requests = [{ ...computer, status: entryStatus }];
    await open(path);
    expect(await screen.findByRole("article")).toHaveTextContent(entryLabel);
    expect(screen.getAllByText(label).some(element => !element.closest("article"))).toBe(true);
    if (status === "waiting") {
      expect(approve()).toBeEnabled();
      expect(decline()).toBeEnabled();
    } else {
      expect(approve()).toBeNull();
      expect(decline()).toBeNull();
    }
  });

  it.each([
    ["request_refused", /workspace refused/i],
    ["outcome_unknown", /could not confirm/i],
  ] as const)("explains %s without equating an unknown outcome with refusal", async (reason, message) => {
    review.status = "failed";
    review.reason_code = reason;
    await open(path);
    expect(await screen.findByText(message)).toBeVisible();
    if (reason === "outcome_unknown") expect(screen.queryByText(/refused/i)).toBeNull();
  });

  it.each([
    ["not_sent", "The approval has expired. Nothing was sent. Make a new request."],
    ["sent", "The approval has expired. The remaining requests were not sent. Make a new request for them."],
  ] as const)("explains approval expiry when the first request was %s", async (status, message) => {
    review.status = "failed";
    review.reason_code = "approval_expired";
    delete review.digest;
    review.requests = [{ ...computer, status }, connection];
    await open(path);
    expect(await screen.findByText(message)).toBeVisible();
    const [first, second] = screen.getAllByRole("article");
    expect(first).toHaveTextContent(status === "sent" ? "Sent" : "Not sent");
    expect(second).toHaveTextContent("Not sent");
    expect(screen.queryByText(/24 hours/)).toBeNull();
    expect(approve()).toBeNull();
    expect(decline()).toBeNull();
  });

  it("sends the visible digest once even if both decisions are pressed while pending", async () => {
    let finish!: (value: Response) => void;
    decide = () => new Promise(resolve => { finish = resolve; });
    await open(path);
    const button = await screen.findByRole("button", { name: "Approve" });
    act(() => { fireEvent.click(button); fireEvent.click(button); fireEvent.click(decline()!); });
    await waitFor(() => expect(writes).toHaveLength(1));
    expect(button).toBeDisabled();
    expect(decline()).toBeDisabled();
    expect(reads).toEqual([endpoint]);
    expect(writes).toEqual([{ url: endpoint + "/decide", body: { decision: "approve", digest: "first-review" } }]);
    finish(Response.json({ ...review, status: "sent", requests: [{ ...computer, status: "sent" }] }));
    await waitFor(() => expect(approve()).toBeNull());
    expect(screen.getByRole("article")).toHaveTextContent("Sent");
    expect(writes).toHaveLength(1);
  });

  it.each([409, 412])("reads a changed review again after %i and waits for a fresh press with the new digest", async status => {
    decide = () => {
      review = { ...review, digest: "revised", requests: [update] };
      return Response.json({ error: "review_changed" }, { status });
    };
    await open(path);
    fireEvent.click(await screen.findByRole("button", { name: "Approve" }));
    expect(await screen.findByText("Illustration")).toBeVisible();
    expect(await screen.findByText(/review has changed/i)).toBeVisible();
    expect(reads).toEqual([endpoint, endpoint]);
    expect(writes).toHaveLength(1);
    decide = () => Response.json({ ...review, status: "sent" });
    await waitFor(() => expect(approve()).toBeEnabled());
    fireEvent.click(approve()!);
    await waitFor(() => expect(approve()).toBeNull());
    expect(writes[1]).toEqual({ url: endpoint + "/decide", body: { decision: "approve", digest: "revised" } });
  });

  it("declines without a digest and returns to the app only after a separate press", async () => {
    const assign = vi.spyOn(window.location, "assign").mockImplementation(() => undefined);
    review.return_to = "https://app.example/back";
    review.requester = { kind: "nyxid", id: "self", name: "ignored" };
    decide = () => {
      review.status = "declined";
      return Response.json(review);
    };
    await open(path);
    const button = await screen.findByRole("button", { name: "Decline" });
    expect(screen.getByText(/NyxID is asking/)).toBeVisible();
    expect(screen.queryByText("Return to the connected app")).toBeNull();
    fireEvent.click(button);
    const back = await screen.findByRole("button", { name: "Return to the connected app" });
    expect(writes).toEqual([{ url: endpoint + "/decide", body: { decision: "decline" } }]);
    expect(assign).not.toHaveBeenCalled();
    fireEvent.click(back);
    await waitFor(() => expect(assign).toHaveBeenCalledWith(review.return_to));
  });

  it("never offers an unsafe return address", async () => {
    review.status = "sent";
    review.return_to = "javascript:alert(1)";
    await open(path);
    await screen.findByRole("article");
    expect(screen.queryByText("Return to the connected app")).toBeNull();
  });

  it("shows the picked specialist privately and requires another press to save", async () => {
    const sharing = { operation: "shareSpecialist", workspace_name: "Design", workspace_id: "wsp_design",
      body: { tools: "read_and_create", access: "owner" } } as const;
    review = { ...review, digest: undefined, requests: [{ ...sharing, choices: [{ id: "mine", name: "editor" }] }] };
    decide = () => {
      review = { ...review, digest: "picked", requests: [{ ...sharing, agent_id: "mine", agent_name: "editor",
        current: null, model: "Default model", mode: "ask_every_time" }] };
      return Response.json(review);
    };
    await open(path);
    const picker = await screen.findByRole("combobox");
    expect(approve()).toBeNull();
    fireEvent.change(picker, { target: { value: "mine" } });
    expect(await screen.findByText(/It asks before making changes/)).toBeVisible();
    expect(screen.getByRole("article")).toHaveTextContent("Only me");
    expect(writes).toEqual([{ url: endpoint + "/decide", body: { decision: "preview", agent_id: "mine" } }]);
    decide = () => Response.json({ ...review, status: "saved", digest: undefined });
    fireEvent.click(approve()!);
    expect(await screen.findByText(/Waiting for the workspace to confirm/)).toBeVisible();
    expect(screen.queryByText("Active")).toBeNull();
    expect(writes[1]).toEqual({ url: endpoint + "/decide", body: { decision: "approve", digest: "picked" } });
  });

  it("offers only reload and decline when the sharing facts cannot be verified", async () => {
    review = { ...review, digest: undefined, requests: [{
      operation: "shareSpecialist", workspace_name: "Design", workspace_id: "wsp_design",
      agent_id: "mine", agent_name: "editor", current: null, model: "Default model", mode: "nyxmode",
      body: { tools: "read", access: "owner" },
    }] };
    await open(path);
    expect(await screen.findByText(/Couldn’t verify the sharing details/)).toBeVisible();
    expect(approve()).toBeNull();
    expect(decline()).toBeEnabled();
    expect(screen.getByRole("button", { name: "Reload" })).toBeEnabled();
    expect(writes).toEqual([]);
  });

  it("replaces the old tools digest after a stale press and keeps assignment visible", async () => {
    const current = { tools: "off", access: "department" } as const;
    const tools = { operation: "changeSpecialistTools", workspace_name: "Design", workspace_id: "wsp_design",
      agent_id: "mine", agent_name: "editor", current, model: "Default model", mode: "nyxmode",
      body: { tools: "read_and_create" } } as const;
    review.requests = [tools];
    decide = () => {
      review = { ...review, digest: "new", requests: [{ ...tools, changed: true, current: { ...current, tools: "read" } }] };
      return Response.json({}, { status: 412 });
    };
    await open(path);
    expect(await screen.findByText(/Receive work only/)).toBeVisible();
    expect(screen.getAllByText(/The owner, department members and people who own an agent in the same department/)).toHaveLength(2);
    fireEvent.click(approve()!);
    expect(await screen.findByText(/Read work and agents/)).toBeVisible();
    expect(writes).toHaveLength(1);
    decide = () => Response.json({ ...review, status: "active", digest: undefined });
    fireEvent.click(approve()!);
    expect(await screen.findByText("Active")).toBeVisible();
    expect(writes[1]).toEqual({ url: endpoint + "/decide", body: { decision: "approve", digest: "new" } });
  });

  it("includes workspace setup requests in matching English and Chinese catalogs", () => {
    expect(enRequests).toHaveProperty("Workspace setup requests");
    expect(Object.keys(cnRequests)).toEqual(Object.keys(enRequests));
    expect(Object.keys(twRequests)).toEqual(Object.keys(enRequests));
  });
});
