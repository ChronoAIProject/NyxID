import { platformFixtures } from "@/test/fixtures/channel-platforms";
import { StrictMode } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, render } from "@testing-library/react";
import { beforeEach, vi } from "vitest";
import { ChannelBotsPage } from "./channel-bots";
import { ChannelBotSetupLinksPage, ChannelBotSetupPage } from "./channel-bot-setup";
import { channelBotSetupRewrite, parseChannelBotSetupPageSearch } from "@/schemas/channel-bot-setup";
import type { TelegramNewRequest } from "@/schemas/telegram-new";

const { get, post, remove, useOrgs, authState } = vi.hoisted(() => ({
  get: vi.fn(),
  post: vi.fn(),
  remove: vi.fn(),
  useOrgs: vi.fn(),
  authState: { isAuthenticated: true, user: { id: "actor-1" } },
}));
vi.mock("@/lib/api-client", async (original) => ({
  ...(await original<object>()),
  api: { get, post, delete: remove },
}));
vi.mock("@/components/layout/dashboard-layout", () => ({ useBreadcrumbLabel: () => {} }));
vi.mock("@/hooks/use-orgs", () => ({ useOrgs, useOrg: () => ({ data: undefined }) }));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: (selector: (state: typeof authState) => unknown) =>
    selector(authState),
}));
vi.mock("@/components/shared/org-scope-select", () => ({
  OrgScopeSelect: ({
    value,
    onChange,
    disabled,
    allowAll,
    label = "Scope",
    personalLabel = "Personal",
  }: {
    value: string | null;
    onChange: (next: string | null) => void;
    disabled?: boolean;
    allowAll?: boolean;
    label?: string;
    personalLabel?: string;
  }) => (
    <select
      aria-label={label}
      value={value ?? ""}
      disabled={disabled}
      onChange={(event) => onChange(event.target.value || null)}
    >
      {allowAll && <option value="all">View all</option>}
      <option value="">{personalLabel}</option>
      <option value="cf8812f3-ff2a-46a9-8c6b-63f7bc1f5d65">Support team</option>
    </select>
  ),
}));

const root = "/channel-bots/telegram-new";
const orgId = "cf8812f3-ff2a-46a9-8c6b-63f7bc1f5d65";
const request: TelegramNewRequest = {
  id: "3c638c7f-210a-44fc-9b67-f6c878d67c54",
  status: "waiting_telegram",
  revision: 1,
  owner_user_id: orgId,
  label: "Saved support",
  expires_at: "2026-09-16T10:00:00Z",
  telegram_bot_id: null,
  bot_username: null,
  channel_bot_id: null,
  auto_connect: true,
};
const telegramSetup = { saved: null as TelegramNewRequest | null, available: true };

async function setup(url = "/channel-bots?connect=telegram-new") {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const rootRoute = createRootRoute();
  const dashboard = createRoute({ getParentRoute: () => rootRoute, id: "dashboard" });
  const list = createRoute({
    getParentRoute: () => dashboard,
    path: "/channel-bots",
    component: ChannelBotsPage,
    validateSearch: (search) => search,
  });
  const detail = createRoute({
    getParentRoute: () => dashboard,
    path: "/channel-bots/$botId",
    component: () => <h1>Bot details</h1>,
  });
  const history = createMemoryHistory({ initialEntries: [url] });
  const setupLinks = createRoute({
    getParentRoute: () => dashboard,
    path: "/channel-bots/connect",
    component: ChannelBotSetupLinksPage,
  });
  const setupPage = createRoute({
    getParentRoute: () => rootRoute,
    path: "/channel-bots/connect/$platform",
    validateSearch: parseChannelBotSetupPageSearch,
    component: ChannelBotSetupPage,
  });
  const router = createRouter({
    routeTree: rootRoute.addChildren([setupPage, dashboard.addChildren([list, detail, setupLinks])]),
    history,
    rewrite: channelBotSetupRewrite,
  });
  const view = render(
    <StrictMode>
      <QueryClientProvider client={client}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </StrictMode>,
  );
  await act(() => router.load());
  return { ...view, client, router, history };
}

beforeEach(() => {
  vi.resetAllMocks();
  authState.isAuthenticated = true;
  useOrgs.mockReturnValue({ data: [{ id: orgId, display_name: "Support team", your_role: "admin" }], isError: false });
  telegramSetup.saved = null;
  telegramSetup.available = true;
  get.mockImplementation(async (path: string) => {
    if (path === "/orgs") return { orgs: [{ id: orgId, display_name: "Support team", your_role: "admin" }] };
    if (path === "/channel-platforms") return { platforms: platformFixtures };
    if (path.startsWith(root))
      return { available: telegramSetup.available, manager_username: "NyxSetupBot", request: telegramSetup.saved };
    if (path.startsWith("/channel-bots")) return { bots: [], total: 0 };
    if (path.startsWith("/channel-conversations"))
      return { conversations: [], total: 0 };
    if (path === "/api-keys") return { keys: [] };
    throw new Error(`Unexpected GET ${path}`);
  });
  vi.spyOn(window, "open").mockReturnValue(null);
});

export { authState, get, orgId, post, remove, request, root, setup, telegramSetup, useOrgs };
