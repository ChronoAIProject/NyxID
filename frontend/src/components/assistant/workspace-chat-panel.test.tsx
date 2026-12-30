import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryHistory, createRootRoute, createRoute, createRouter, RouterProvider } from "@tanstack/react-router";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { id, json, page, wrapper } from "@/hooks/use-assistant-nyxagent-test-fixture";
import { WorkspacesPage } from "@/pages/assistant_workspaces";
import { router as appRouter } from "@/router";
import { useAuthStore } from "@/stores/auth-store";

vi.mock("./composer-editor", () => import("./composer-editor.test-support"));
vi.mock("@/hooks/use-media-query", () => ({ useMediaQuery: (query: string) => query === "(min-width: 1152px)" }));

// The panel loads on demand; load it here so slow imports do not use up the wait for the dialog.
beforeAll(() => import("./workspace-chat-panel"));
afterEach(cleanup);

const first = "wsp_00000000000000000000000001";
const second = "wsp_00000000000000000000000002";
const item = "wrk_00000000000000000000000001";

async function openPanel() {
  useAuthStore.setState({ user: {
    ...useAuthStore.getState().user!,
    capabilities: { billing_available: false, enabled_features: ["assistant:workspaces", "assistant:nyxagent-engine"] },
  } });
  const path = "/assistant/workspaces";
  const history = createMemoryHistory({ initialEntries: [`${path}?workspace=${first}&chat=${id}`] });
  const root = createRootRoute();
  const layout = createRoute({ getParentRoute: () => root, id: "assistantLayout" });
  const { validateSearch, search } = appRouter.routesByPath[path].options;
  const route = createRoute({
    getParentRoute: () => layout, path, validateSearch, search, component: WorkspacesPage,
  });
  const router = createRouter({ routeTree: root.addChildren([layout.addChildren([route])]), history });
  vi.spyOn(globalThis, "fetch").mockImplementation(async () => new Response(null, { status: 404 }));
  page.conversation.active_turn = null;
  const place = { state: "active", role: "viewer", owner: { type: "person" }, entered: true, revision: 1 };
  const workspaces = [{ ...place, id: first, name: "First" }, { ...place, id: second, name: "Second" }];
  const task = { id: item, key: "A-1", title: "Prepare notes", goal: "Draft", status: "queued",
    acceptance_criteria: [], blocked_by: [], holds: [] };
  const mock = globalThis.__nyxidAssistantHttpMock!;
  const turns: string[][] = [];
  globalThis.__nyxidAssistantHttpMock = (request) => {
    if (request.endpoint.includes("/workspaces/events?")) {
      return new Response(new ReadableStream(), { headers: { "content-type": "text/event-stream" } });
    }
    if (request.endpoint.includes("/workspaces?")) {
      const params = new URLSearchParams(request.endpoint.split("?")[1]);
      const view = params.get("view");
      if (view === "mine") return json({ workspaces, can_create_for: [], organizations: {} });
      if (view === "workspace") return json(workspaces.find(w => w.id === params.get("workspace")));
      if (view === "team") return json({ agents: [], departments: [], partial: false, as_of: "0000000000000000001" });
      if (view === "identity") return json(null);
      if (view === "period_use") return json({ used_up: false, limits: [] });
      if (view === "item") return json(task);
      return json({ items: view === "work" && params.get("workspace") === first ? [task] : [] });
    }
    if (!request.endpoint.endsWith("/turns")) return mock(request);
    const header = new Headers(request.init.headers).get("X-NyxID-Chat-Capabilities");
    turns.push(header?.split(", ").filter(part => /^(workspace|work_item)_id=/.test(part)) ?? []);
    const events = [
      { event: "turn.status", conversation_id: id, turn_id: "turn", status: "running" },
      { event: "turn.completed", turn_id: "turn", status: "completed", error: null },
    ];
    return new Response(events.map((event, i) => `data: ${JSON.stringify({ ...event, cursor: i + 1 })}\n\n`).join(""));
  };
  render(<RouterProvider router={router} />, { wrapper });
  const panel = await screen.findByRole("dialog", { name: "Workspace chat" });
  return { user: userEvent.setup(), router, turns, panel };
}

it("keeps the same chat and sends the current selection across task and workspace links", async () => {
  const { user, panel, turns, router } = await openPanel();
  const composer = await within(panel).findByRole("textbox");
  async function send(text: string) {
    expect(composer).toBeInTheDocument();
    await user.type(composer, text);
    await user.click(within(panel).getByRole("button", { name: "Send message" }));
    await waitFor(() => expect(composer).toHaveValue(""));
  }
  await user.click(await screen.findByRole("link", { name: /Prepare notes/ }));
  await send("What is open?");
  await user.click(await screen.findByRole("link", { name: "First" }));
  await send("Back at the list");
  await user.click(await screen.findByRole("link", { name: "Workspaces" }));
  await send("Back at the directory");
  await user.click(await screen.findByRole("link", { name: /Second/ }));
  await send("And here?");
  expect(turns).toEqual([
    [`workspace_id=${first}`, `work_item_id=${item}`],
    [`workspace_id=${first}`],
    [],
    [`workspace_id=${second}`],
  ]);
  await user.click(await screen.findByRole("link", { name: "List" }));
  await user.click(within(panel).getByRole("button", { name: "Close chat" }));
  await waitFor(() => expect(router.state.location.search).toEqual({ workspace: second }));
});

it.each(["Close", "Escape", "Back"])("%s dismisses chat without leaving the new view", async dismiss => {
  const { user, router, panel } = await openPanel();
  await user.click(await screen.findByRole("link", { name: "Board" }));
  expect(panel).toBeInTheDocument();
  if (dismiss === "Close") await user.click(within(panel).getByRole("button", { name: "Close chat" }));
  if (dismiss === "Escape") await user.keyboard("{Escape}");
  if (dismiss === "Back") await act(async () => router.history.back());
  await waitFor(() => expect(panel).not.toBeInTheDocument());
  expect(router.state.location.search).toEqual({ workspace: first, board: 1 });
});
