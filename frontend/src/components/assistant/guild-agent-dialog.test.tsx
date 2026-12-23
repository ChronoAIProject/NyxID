import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { assistantAgentSchema } from "@/schemas/assistant-nyxagent";
import { confirmChanges } from "@/test-helpers/confirm-changes";
import { GuildAgentDialog } from "./guild-agent-dialog";

const api = vi.hoisted(() => ({ enabled: true, get: vi.fn(), write: vi.fn() }));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: () => api.enabled }));
vi.mock("@/stores/auth-store", () => ({ useAuthStore: () => "owner" }));
vi.mock("@/lib/assistant/assistant-http", () => ({ assistantJson: api.get, assistantHttp: api.write }));

const workspace = `wsp_${"0".repeat(26)}`;
const path = "/assistant/nyxagent/agents/agent/guild";
const off = { enabled: false, workspace_id: null, tools: "off", status: "archived" };
const on = { enabled: true, workspace_id: workspace, tools: "off", status: "pending" };

function mount() {
  const agent = assistantAgentSchema.parse({
    id: "agent", name: "editor", kind: "specialist", status: "idle",
    created_at: "2026-10-26T00:00:00Z", last_active_at: "2026-10-26T00:00:00Z",
  });
  render(<QueryClientProvider client={new QueryClient()}><GuildAgentDialog agent={agent} /></QueryClientProvider>);
}

afterEach(() => { cleanup(); api.enabled = true; vi.resetAllMocks(); });

it("makes no request and shows no control with the flag off", () => {
  api.enabled = false;
  mount();
  expect(screen.queryByRole("button")).toBeNull();
  expect(api.get).not.toHaveBeenCalled();
});

it("requires consent before sharing and starts a specialist with no tools", async () => {
  api.get.mockResolvedValueOnce(off).mockResolvedValue(on);
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Guild sharing" }));
  const toggle = await screen.findByRole("switch");
  expect(toggle).not.toBeChecked();
  await user.click(toggle);
  expect(screen.getByText(/Ask every time still requires a card/)).toBeVisible();
  expect(screen.getByText(/You pay for its runs/)).toBeVisible();
  expect(screen.getByRole("combobox", { name: "Guild tools" })).toHaveTextContent("Receive work only");
  await user.type(screen.getByLabelText("Guild workspace ID"), workspace);
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  expect(api.write).not.toHaveBeenCalled();
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, { method: "PUT", body: { workspace_id: workspace, tools: "off" } }));
});

it("withdraws the existing choice without sending a different workspace", async () => {
  api.get.mockResolvedValueOnce(on).mockResolvedValue(off);
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Guild sharing" }));
  expect(await screen.findByLabelText("Guild workspace ID")).toHaveAttribute("readonly");
  await user.click(screen.getByRole("switch"));
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, { method: "DELETE" }));
});
