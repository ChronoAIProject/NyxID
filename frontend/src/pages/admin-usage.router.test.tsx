import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { router as appRouter } from "@/router";
import { api } from "@/lib/api-client";
import { useAuthStore } from "@/stores/auth-store";
import { newView } from "@/lib/usage-analytics";
import { usageFixture } from "@/test/admin-usage-fixture";
import type { WorkspaceResponse } from "@/schemas/usage-analytics";

// Keep the production route tree, guards, search validation, lazy page, query
// hook and router hooks. Only unrelated dashboard chrome and HTTP are replaced.
vi.mock("@/components/layout/dashboard-layout", async () => {
  const { Outlet } = await import("@tanstack/react-router");
  return { DashboardLayout: () => <Outlet /> };
});

const initialAuth = useAuthStore.getState();
afterEach(() => {
  useAuthStore.setState(initialAuth);
  vi.restoreAllMocks();
});

it("keeps the dashboard and list on one route with a shared saved time range", async () => {
  useAuthStore.setState({
    isAuthenticated: true,
    isLoading: false,
    user: {
      id: "11111111-1111-4111-8111-111111111111",
      email: "admin@example.test",
      display_name: "Admin",
      avatar_url: null,
      email_verified: true,
      mfa_enabled: false,
      is_admin: true,
      is_active: true,
      created_at: "2026-09-19T00:00:00Z",
    },
  });
  const actor = "22222222-2222-4222-8222-222222222222";
  const owner = "33333333-3333-4333-8333-333333333333";
  const config = { version: 1, draft: newView(), saved_views: [] };
  const get = vi.spyOn(api, "get").mockImplementation(async (path) => {
    if (path === "/admin/usage/workspace") return { revision: 1, config };
    if (path === "/services") return { services: [] };
    if (path.startsWith("/admin/assistant/feedback?"))
      return { counts: [], recent: [], next_cursor: null };
    if (path.startsWith("/admin/usage/identities?"))
      return {
        options: path.includes("kind=actors")
          ? [{ id: actor, label: "Example User", detail: "user@example.test" }]
          : [
              {
                id: owner,
                label: "Example Organization",
                detail: "example-org",
              },
            ],
        total: 1,
      };
    return usageFixture();
  });
  vi.spyOn(api, "put").mockImplementation(async (_path, body) => ({
    ...(body as object),
    revision: 2,
  }));
  const history = createMemoryHistory({
    initialEntries: ["/admin/usage?tab=list&period=7d&sort=cost"],
  });
  const router = createRouter({ routeTree: appRouter.routeTree, history });
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const view = render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await act(() => router.load());
  // router.load() does not await the page's React.lazy import.
  await act(() => vi.dynamicImportSettled());
  expect(
    // The real lazy page imports the analytics bundle on a cold test worker.
    // Allow that load to finish even while the backend compiler is running.
    await screen.findByRole(
      "combobox",
      { name: "Time range" },
      { timeout: 10_000 },
    ),
  ).toHaveTextContent("Last 7 days");
  expect(
    await screen.findByRole("combobox", { name: "Ranking sort" }),
  ).toHaveTextContent("Gross cost");
  expect(get).toHaveBeenCalledWith(
    expect.stringContaining("period=7d&sort=cost"),
  );
  await waitFor(() =>
    expect(get).toHaveBeenCalledWith(
      expect.stringMatching(
        /\/admin\/usage\?from=.*&to=.*&user=11111111-1111-4111-8111-111111111111/,
      ),
    ),
  );

  await userEvent.click(screen.getByRole("combobox", { name: "Time range" }));
  await userEvent.click(screen.getByRole("option", { name: "Last 30 days" }));
  await waitFor(() => {
    expect(history.location.pathname).toBe("/admin/usage");
    const search = new URLSearchParams(history.location.search);
    expect(search.get("tab")).toBe("list");
    expect(search.get("sort")).toBe("cost");
    expect(search.has("period")).toBe(false);
    expect(
      screen.getByRole("combobox", { name: "Time range" }),
    ).toHaveTextContent("Last 30 days");
  });
  expect(get).toHaveBeenCalledWith(
    expect.stringContaining("period=30d&sort=cost"),
  );
  expect(screen.getByRole("tab", { name: "Dashboard" })).toBeInTheDocument();
  expect(screen.getByRole("tab", { name: "List" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  expect(screen.getAllByRole("heading", { name: /^Usage$/ })).toHaveLength(1);
  const filters = screen.getByRole("group", { name: "Usage filters" });
  expect(
    filters.compareDocumentPosition(
      screen.getByRole("tab", { name: "Dashboard" }),
    ) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  for (const [filter, option] of [
    ["users", "Example User"],
    ["users / organizations", "Example Organization"],
  ]) {
    await userEvent.click(
      screen.getByRole("button", { name: `Filter ${filter}` }),
    );
    await userEvent.click(
      await screen.findByRole("button", { name: new RegExp(option!) }),
    );
    await userEvent.click(
      screen.getByRole("button", { name: "Apply" }),
    );
  }
  await waitFor(() =>
    expect(get).toHaveBeenCalledWith(
      expect.stringContaining(`actors=${actor}&owners=${owner}`),
    ),
  );
  await userEvent.click(screen.getByRole("tab", { name: "Dashboard" }));
  await waitFor(() =>
    expect(get).toHaveBeenCalledWith(
      expect.stringContaining(
        `/admin/usage/analytics/batch?period=30d&actors=${actor}&owners=${owner}`,
      ),
    ),
  );

  await waitFor(() =>
    expect(api.put).toHaveBeenCalledWith(
      "/admin/usage/workspace",
      expect.objectContaining({
        config: expect.objectContaining({
          draft: expect.objectContaining({
            filters: expect.objectContaining({ period: "30d" }),
          }),
        }),
      }),
    ),
  );
  view.unmount();
  client.clear();
}, 20_000);

async function openWorkspaceRoute(load: () => Promise<WorkspaceResponse>, tab = "dashboard") {
  localStorage.clear();
  sessionStorage.clear();
  useAuthStore.setState({
    isAuthenticated: true,
    isLoading: false,
    user: { id: "shell-admin", role: "admin", is_admin: true } as NonNullable<ReturnType<typeof useAuthStore.getState>["user"]>,
  });
  vi.spyOn(api, "get").mockImplementation(async (path) => {
    if (path === "/admin/usage/workspace") return load();
    if (path === "/services") return { services: [] };
    if (path.startsWith("/admin/usage/identities?")) return { options: [], total: 0 };
    if (path.startsWith("/admin/assistant/feedback?")) return { counts: [], recent: [], next_cursor: null };
    return usageFixture();
  });
  const history = createMemoryHistory({ initialEntries: [`/admin/usage?tab=${tab}`] });
  const router = createRouter({ routeTree: appRouter.routeTree, history });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const view = render(<QueryClientProvider client={client}><RouterProvider router={router} /></QueryClientProvider>);
  await act(() => router.load());
  await act(() => vi.dynamicImportSettled());
  await screen.findByRole("tab", { name: "NyxBot" });
  return { client, view, history };
}

it.each(["dashboard", "list"])("keeps Usage tabs available while the %s workspace is pending", async (tab) => {
  const { client, view, history } = await openWorkspaceRoute(() => new Promise(() => {}), tab);
  expect(screen.getByRole("heading", { name: /^Usage$/ })).toBeInTheDocument();
  expect(screen.getByRole("tab", { name: "Dashboard" })).toBeInTheDocument();
  expect(screen.getByRole("tab", { name: "List" })).toBeInTheDocument();
  expect(screen.queryByRole("combobox", { name: "Time range" })).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("tab", { name: "NyxBot" }));
  expect(await screen.findByRole("heading", { name: "NyxBot usage & feedback" })).toBeInTheDocument();
  expect(history.location.search).toContain("tab=nyxbot");
  view.unmount();
  client.clear();
});

it("keeps tab switching and workspace Retry available after an initial failure", async () => {
  const load = vi.fn<() => Promise<WorkspaceResponse>>().mockRejectedValue(new Error("offline"));
  const { client, view } = await openWorkspaceRoute(load);
  expect(await screen.findByText("Could not load your analytics workspace.")).toBeInTheDocument();
  expect(screen.getByRole("heading", { name: /^Usage$/ })).toBeInTheDocument();
  load.mockResolvedValue({ revision: 0, config: null });
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByRole("combobox", { name: "Time range" })).toBeInTheDocument();
  expect(load).toHaveBeenCalledTimes(2);
  await userEvent.click(screen.getByRole("tab", { name: "NyxBot" }));
  expect(await screen.findByRole("heading", { name: "NyxBot usage & feedback" })).toBeInTheDocument();
  view.unmount();
  client.clear();
});

it("retains mounted workspace edits during a background refresh and its error", async () => {
  const load = vi.fn<() => Promise<WorkspaceResponse>>().mockResolvedValue({ revision: 0, config: null });
  const { client, view } = await openWorkspaceRoute(load);
  const filters = await screen.findByRole("group", { name: "Usage filters" });
  await userEvent.click(screen.getByRole("button", { name: /^Saved views/ }));
  const name = screen.getByRole("textbox", { name: "New saved view name" });
  await userEvent.type(name, "Unsaved view");
  let reject!: (reason: Error) => void;
  load.mockImplementationOnce(() => new Promise((_resolve, rejectRefresh) => { reject = rejectRefresh; }));
  act(() => { void client.refetchQueries({ queryKey: ["usage-workspace"] }); });
  await waitFor(() => expect(load).toHaveBeenCalledTimes(2));
  expect(screen.getByRole("group", { name: "Usage filters" })).toBe(filters);
  expect(name).toHaveValue("Unsaved view");
  await act(async () => reject(new Error("refresh failed")));
  expect(await screen.findByText("Could not load your analytics workspace.")).toBeInTheDocument();
  expect(screen.getByRole("group", { name: "Usage filters" })).toBe(filters);
  expect(screen.getByRole("textbox", { name: "New saved view name" })).toBe(name);
  expect(name).toHaveValue("Unsaved view");
  view.unmount();
  client.clear();
});
