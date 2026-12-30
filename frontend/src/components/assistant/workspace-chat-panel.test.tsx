import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createMemoryHistory, createRootRoute, createRoute, createRouter, RouterProvider } from "@tanstack/react-router";
import { expect, it, vi } from "vitest";
import { id, page, wrapper } from "@/hooks/use-assistant-nyxagent-test-fixture";
import WorkspaceChatPanel from "./workspace-chat-panel";

vi.mock("./composer-editor", () => import("./composer-editor.test-support"));

it("sends the workspace and open task from the current panel on each message", async () => {
  const first = "wsp_00000000000000000000000001";
  const second = "wsp_00000000000000000000000002";
  const item = "wrk_00000000000000000000000001";
  const path = `/assistant/workspaces?chat=${id}`;
  const history = createMemoryHistory({ initialEntries: [`${path}&workspace=${first}&item=${item}`] });
  const root = createRootRoute();
  const layout = createRoute({ getParentRoute: () => root, id: "assistantLayout" });
  const route = createRoute({
    getParentRoute: () => layout, path: "/assistant/workspaces",
    component: () => <WorkspaceChatPanel target={id} opener={{ current: null }} />,
  });
  const router = createRouter({ routeTree: root.addChildren([layout.addChildren([route])]), history });
  vi.spyOn(globalThis, "fetch").mockImplementation(async () => new Response(null, { status: 404 }));
  page.conversation.active_turn = null;
  const mock = globalThis.__nyxidAssistantHttpMock!;
  const turns: string[][] = [];
  globalThis.__nyxidAssistantHttpMock = (request) => {
    if (!request.endpoint.endsWith("/turns")) return mock(request);
    const header = new Headers(request.init.headers).get("X-NyxID-Chat-Capabilities");
    turns.push(header?.split(", ").filter(part => /^(workspace|work_item)_id=/.test(part)) ?? []);
    const events = [
      { event: "turn.status", conversation_id: id, turn_id: "turn", status: "running" },
      { event: "turn.completed", turn_id: "turn", status: "completed", error: null },
    ];
    return new Response(events.map((event, i) => `data: ${JSON.stringify({ ...event, cursor: i + 1 })}\n\n`).join(""));
  };
  const { unmount } = render(<RouterProvider router={router} />, { wrapper });
  const user = userEvent.setup();
  const composer = await screen.findByRole("textbox");
  async function send(text: string) {
    await user.type(composer, text);
    await user.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() => expect(composer).toHaveValue(""));
  }
  await send("What is open?");
  await act(async () => history.replace(`${path}&workspace=${second}`, { workspaceChat: id }));
  await send("And here?");
  await act(async () => history.replace(path, { workspaceChat: id }));
  await send("Back at the directory");
  unmount();
  expect(turns).toEqual([
    [`workspace_id=${first}`, `work_item_id=${item}`],
    [`workspace_id=${second}`],
    [],
  ]);
});
