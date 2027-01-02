import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-error";
import { assistantAgentSchema } from "@/schemas/assistant-nyxagent";
import { confirmChanges } from "@/test-helpers/confirm-changes";
import { Dialog, DialogContent } from "@/components/ui/dialog";
import { GuildAgentDialog } from "./guild-agent-dialog";

const api = vi.hoisted(() => ({ enabled: true, picker: false, get: vi.fn(), write: vi.fn() }));
vi.mock("@/hooks/use-nyxbot-agents", () => ({ useNyxBotSettings: () => ({ data: { access_mode: "nyxmode" } }) }));
vi.mock("@/hooks/use-feature-flag", () => ({ useFeature: (flag: string) => flag === "assistant:workspaces" ? api.picker : api.enabled }));
vi.mock("@/stores/auth-store", () => ({ useAuthStore: Object.assign(() => "owner", {
  getState: () => ({ user: {id: "owner", capabilities: { enabled_features: ["assistant:workspaces"] } } }),
}) }));
vi.mock("@/lib/assistant/assistant-http", () => ({ assistantJson: api.get, assistantHttp: api.write }));

const workspace = `wsp_${"0".repeat(26)}`;
const path = "/assistant/nyxagent/agents/agent/guild";
const off = { enabled: false, workspace_id: null, tools: "off", status: "archived" };
const on = { enabled: true, workspace_id: workspace, tools: "off", status: "pending" };

function mount(override?: "ask_every_time" | "autopilot", kind = "specialist") {
  const agent = assistantAgentSchema.parse({
    id: "agent", name: "editor", access_mode_override: override, kind, status: "idle",
    created_at: "2026-10-26T00:00:00Z", last_active_at: "2026-10-26T00:00:00Z",
  });
  render(<QueryClientProvider client={new QueryClient()}><GuildAgentDialog agent={agent} /></QueryClientProvider>);
}

afterEach(() => { cleanup(); api.enabled = true; api.picker = false; vi.resetAllMocks(); });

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
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  const toggle = await screen.findByRole("switch");
  expect(toggle).not.toBeChecked();
  await user.click(toggle);
  expect(screen.getByText(/Permission mode: Auto. It asks before sensitive or destructive actions/)).toBeVisible();
  expect(screen.getByText(/You pay for its runs/)).toBeVisible();
  expect(screen.getByRole("dialog")).not.toHaveTextContent(/guild/i);
  expect(screen.getByText(/The workspace keeps work history/)).toBeVisible();
  expect(screen.getByRole("combobox", { name: "Workspace tools" })).toHaveTextContent("Receive work only");
  await user.type(screen.getByLabelText("Workspace ID"), workspace);
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  expect(api.write).not.toHaveBeenCalled();
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, { method: "PUT", body: { workspace_id: workspace, tools: "off" } }));
});

it.each([["ask_every_time", "Ask every time"], ["autopilot", "Full access"]] as const)(
  "uses the agent override %s instead of the inherited mode", async (mode, label) => {
    api.get.mockResolvedValue(on);
    mount(mode);
    await userEvent.setup().click(screen.getByRole("button", { name: "Workspace sharing" }));
    expect(await screen.findByText(new RegExp("Permission mode: " + label))).toBeVisible();
    expect(screen.getByText(/They can’t see your chats/)).toBeVisible();
  },
);

it("withdraws the existing choice without sending a different workspace", async () => {
  api.get.mockResolvedValueOnce(on).mockResolvedValue(off);
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  expect(await screen.findByLabelText("Workspace")).toHaveValue("Workspace name unavailable");
  expect(screen.getByLabelText("Workspace")).toHaveAttribute("readonly");
  expect(screen.queryByDisplayValue(workspace)).toBeNull();
  await user.click(screen.getByRole("switch"));
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, { method: "DELETE" }));
});

it("uses workspace wording even when the server returns an older error", async () => {
  api.get.mockRejectedValueOnce(new Error("Guild could not verify sharing"));
  const user = userEvent.setup();
  mount();
  expect(screen.getByText("Workspaces")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  expect(await screen.findByText("Could not load workspace sharing settings. Try again.")).toBeVisible();
  expect(screen.getByRole("dialog")).not.toHaveTextContent(/guild/i);
});

it("picks a named workspace, enters it as the owner, and still requires consent", async () => {
  api.picker = true;
  api.get.mockImplementation(async (endpoint: string) => {
    if (endpoint === path) return off;
    if (endpoint.endsWith("?view=mine")) return {
      organizations: { org:"North" }, can_create_for: [], workspaces: [
        {id:workspace,name:"Team",state:"active",owner:{type:"organization",id:"org"},role:"member",entered:false},
        {id:workspace.slice(0,-1)+"1",name:"Read only",state:"active",owner:{type:"person"},role:"viewer",entered:true},
      ],
    };
    return {};
  });
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name:"Workspace sharing" }));
  await user.click(await screen.findByRole("switch"));
  await user.selectOptions(await screen.findByRole("combobox", {name:"Workspace"}), await screen.findByRole("option", {name:"Team · North"}));
  expect(screen.queryByText(/Read only/)).toBeNull();
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  expect(api.write).not.toHaveBeenCalled();
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, expect.objectContaining({method:"PUT", body:{workspace_id:workspace,tools:"off"}})));
  expect(api.get).toHaveBeenCalledWith(expect.stringContaining("?view=workspace&workspace="+workspace), expect.objectContaining({reportErrors:false}));
});

it("reviews a workspace-specific description and clears it with the current generation", async () => {
  api.get.mockResolvedValue({ ...on, can_describe: true, description: "Writes documentation", generation: 6 });
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  const description = await screen.findByLabelText("Workspace description");
  expect(description).toHaveValue("Writes documentation");
  await user.clear(description);
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  expect(api.write).not.toHaveBeenCalled();
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, {
    method: "PUT", body: { workspace_id: workspace, generation: 6, description: "", tools: "off" },
  }));
});

it("only offers supported disclosures and lets the owner take one back independently", async () => {
  api.get.mockResolvedValue({ ...on, can_describe: true, generation: 7, can_show_details: true,
    description: "Design", show_model: true, show_skills: false });
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  const model = await screen.findByRole("switch", { name: "Show the model on the agent and its runs" });
  const skills = screen.getByRole("switch", { name: "Show skill names" });
  expect(model).toBeChecked();
  expect(skills).not.toBeChecked();
  await user.click(model);
  await user.click(skills);
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, {
    method: "PUT", body: { workspace_id: workspace, generation: 7, description: "Design", tools: "off", show_model: false, show_skills: true },
  }));
});

it("tells the owner to review the latest settings when sharing changed", async () => {
  api.get.mockResolvedValue({ ...on, can_describe: true, generation: 8 });
  const advice = "The sharing settings changed. Reopen sharing and review the new settings before you save.";
  api.write.mockRejectedValueOnce(new ApiError(409, {
    error: "conflict", error_code: 1, message: "Conflict: " + advice,
  }));
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  await user.type(await screen.findByLabelText("Workspace description"), "New text");
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  await confirmChanges();
  expect(await screen.findByText(advice)).toBeVisible();
  expect(api.write).toHaveBeenCalledTimes(1);
});

it("keeps a rejected description editable and offers no unsupported switches", async () => {
  api.get.mockResolvedValue({ ...on, can_describe: true, generation: 8 });
  api.write.mockRejectedValueOnce(new ApiError(400, {
    error: "bad_request", error_code: 1, message: "Bad request: Invalid workspace description",
  }));
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  const field = await screen.findByLabelText("Workspace description");
  expect(screen.queryByRole("switch", { name: "Show skill names" })).toBeNull();
  expect(screen.queryByRole("switch", { name: /Show the model/ })).toBeNull();
  await user.click(field);
  await user.paste("界".repeat(2001));
  expect(await screen.findByText("Use at most 2,000 characters.")).toBeVisible();
  expect(api.write).not.toHaveBeenCalled();
  await user.clear(field);
  await user.type(field, "Rejected text");
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  await confirmChanges();
  expect(await screen.findByText(/Use plain text and remove any passwords/)).toBeVisible();
  expect(field).toHaveValue("Rejected text");
});

it("lists each status and withdraws only the named workspace at the reviewed generation", async () => {
  const other = workspace.slice(0, -1) + "1";
  api.get.mockResolvedValue({ ...off, can_share_multiple: true, shares: [
    { ...on, status: "active", generation: 6 }, { ...on, workspace_id: other, status: "paused", generation: 4 },
  ] });
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  expect(await screen.findByText("Shared with the workspace.")).toBeVisible();
  expect(screen.getByText("Workspace sharing is paused.")).toBeVisible();
  expect(screen.getByRole("button", { name: "Share with another workspace" })).toBeEnabled();
  expect(screen.getByRole("dialog")).not.toHaveTextContent("wsp_");
  await user.click(screen.getByText("Workspace sharing is paused."));
  await user.click(screen.getByRole("switch"));
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path + "/" + other + "?generation=4", { method: "DELETE" }));
});

it("starts another workspace with private defaults and its own archived generation", async () => {
  const other = workspace.slice(0, -1) + "1";
  api.get.mockResolvedValue({ ...off, can_share_multiple: true, can_describe: true, can_show_details: true, shares: [
    { ...on, status: "active", generation: 6, tools: "read", description: "First role", show_model: true },
    { ...off, workspace_id: other, generation: 4 },
  ] });
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  await user.click(await screen.findByRole("button", { name: "Share with another workspace" }));
  await user.click(screen.getByRole("switch"));
  expect(screen.getByLabelText("Workspace description")).toHaveValue("");
  await user.type(screen.getByLabelText("Workspace ID"), other);
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, {
    method: "PUT", body: { workspace_id: other, generation: 4, description: "", tools: "off", show_model: false, show_skills: false },
  }));
  expect(await screen.findByText("Shared with the workspace.")).toBeVisible();
});

it("explains whole-account access only when opening NyxBot to others", async () => {
  api.get.mockResolvedValue({ ...on, can_choose_access: true, generation: 4 });
  const user = userEvent.setup();
  mount(undefined, "nyxbot");
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  const select = await screen.findByRole("combobox", { name: "Who can assign work" });
  expect(screen.queryByText(/whole NyxID account/)).toBeNull();
  await user.selectOptions(select, "workspace");
  expect(screen.getByText("NyxBot can use your whole NyxID account. Work from others runs with that access, and you pay for its runs.")).toBeVisible();
  expect(screen.queryByText(/Work from others can use/)).toBeNull();
  expect(api.write).not.toHaveBeenCalled();
});

it("offers department work only when supported and saves the exact audience", async () => {
  api.get.mockResolvedValue({ ...on, can_choose_access: true, can_choose_department: true, generation: 4 });
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  const select = await screen.findByRole("combobox", { name: "Who can assign work" });
  await user.selectOptions(select, "department");
  expect(screen.getByRole("option", { name: "The owner, department members and people who own an agent in the same department" })).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, { method: "PUT",
    body: { workspace_id: workspace, tools: "off", generation: 4, access: "department" } }));
});

it("saves the assignment audience for this workspace with the generation the owner reviewed", async () => {
  api.get.mockResolvedValue({ ...on, can_choose_access: true, generation: 4 });
  const user = userEvent.setup();
  mount();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  const select = await screen.findByRole("combobox", { name: "Who can assign work" });
  expect(select).toHaveValue("owner");
  expect(screen.queryByRole("option", { name: /same department/ })).toBeNull();
  await user.selectOptions(select, "workspace");
  expect(screen.getByText(/Work from others can use/)).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Save changes" }));
  expect(api.write).not.toHaveBeenCalled();
  await confirmChanges();
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, { method: "PUT",
    body: { workspace_id: workspace, tools: "off", generation: 4, access: "workspace" } }));
});

it("lets the organization administrator withdraw a specific generation without contacting the workspace", async () => {
  api.get.mockResolvedValue({ ...off, shares: [{ ...on, generation: 7, status: "paused" }],
    organization: { id: "studio", version: "policy", can_publish: true, restricted_chat: false, available: false } });
  const agent = assistantAgentSchema.parse({
    id: "agent", name: "atlas", owner_id: "studio", owner_kind: "org", can_govern: true,
    kind: "specialist", status: "idle", created_at: "2026-10-26T00:00:00Z", last_active_at: "2026-10-26T00:00:00Z",
  });
  render(<QueryClientProvider client={new QueryClient()}><GuildAgentDialog agent={agent} /></QueryClientProvider>);
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Workspace sharing" }));
  await user.click(await screen.findByRole("button", { name: "Stop sharing" }));
  expect(api.write).not.toHaveBeenCalled();
  expect(screen.getByText(/Stop sharing atlas/)).toBeVisible();
  expect(screen.queryByText(/You pay/)).toBeNull();
  await user.click(screen.getByRole("button", { name: "Stop sharing" }));
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path + "/" + workspace + "?generation=7", expect.objectContaining({ method: "DELETE" })));
  expect(api.get.mock.calls.every(([url]) => url === path)).toBe(true);
});

function organizationConsent(admin: boolean, modelUnavailable = false, reconnect = false, channel = false) {
  api.picker = true;
  api.get.mockResolvedValue({ ...off, shares: reconnect ? [{ ...on, generation: 7, status: "blocked", requires_confirmation: true, mode: "nyxmode", access: "workspace" }] : [], can_choose_access: true, can_choose_department: true, can_describe: true, can_share_multiple: true,
    organization: { id: "studio", version: "policy", can_publish: admin, restricted_chat: true, available: !modelUnavailable, model_unavailable: modelUnavailable, channel_model: channel, unavailable_skills: ["Private recipes", "Field notes"] } });
  const agent = assistantAgentSchema.parse({
    id: "agent", name: "atlas", owner_id: "studio", owner_kind: "org", owner_name: "Studio",
    kind: "specialist", status: "idle", created_at: "", last_active_at: "",
  });
  render(<QueryClientProvider client={new QueryClient()}><Dialog open><DialogContent>
    <GuildAgentDialog agent={agent} target={{ id: workspace, name: "Design", places: [], close: vi.fn(), reconnectGeneration: reconnect ? 7 : undefined }} />
  </DialogContent></Dialog></QueryClientProvider>);
}

it("defaults organization work to everyone and asks before expanding restricted chat access", async () => {
  organizationConsent(true);
  const user = userEvent.setup();
  expect(await screen.findByText(/Studio pays/)).toBeVisible();
  expect(screen.getByText(/Skills unavailable in workspaces/)).toHaveTextContent("Private recipes, Field notes");
  expect(screen.getByText(/Direct chat is restricted/)).toBeVisible();
  expect(screen.getByLabelText("Who can assign work")).toHaveValue("workspace");
  expect(screen.getByRole("option", { name: "Workspace administrators, department members and people who own an agent in the same department" })).toBeVisible();
  const mode = screen.getByLabelText("Permission mode");
  expect(mode).toHaveValue("nyxmode");
  await user.selectOptions(mode, "autopilot");
  expect(screen.getByText(/Full access lets/)).toBeVisible();
  const share = screen.getByRole("button", { name: "Share" });
  expect(share).toBeDisabled();
  await user.click(screen.getByRole("checkbox"));
  await user.click(share);
  await waitFor(() => expect(api.write).toHaveBeenCalledWith(path, expect.objectContaining({ body: expect.objectContaining({
    generation: 0, access: "workspace", organization: {
      version: "policy", mode: "autopilot", confirm_publication: true, confirm_restricted_chat: true,
    },
  }) })));
});

it("keeps initial publication with an organization administrator", async () => {
  organizationConsent(false);
  expect(await screen.findByText(/An organization administrator must approve/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Share" })).toBeNull();
  expect(screen.queryByRole("checkbox")).toBeNull();
  expect(api.write).not.toHaveBeenCalled();
});

it("explains a missing model route before publication", async () => {
  organizationConsent(true, true);
  expect(await screen.findByText(/Choose an available model/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Share" })).toBeNull();
});

it("explains channel-only models without naming the provider", async () => {
  organizationConsent(true, true, false, true);
  expect(await screen.findByText(/model for messaging channels/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Share" })).toBeNull();
});

it.each([true, false])("requires administrator rights to reconnect an organization agent (%s)", async (admin) => {
  organizationConsent(admin, false, true);
  expect(await screen.findByText(/Studio pays/)).toBeVisible();
  if (admin) {
    const button = screen.getByRole("button", { name: "Reconnect" });
    expect(button).toBeDisabled();
    await userEvent.setup().click(screen.getByRole("checkbox"));
    expect(button).toBeEnabled();
  } else {
    expect(screen.getByText(/An organization administrator must approve/)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Reconnect" })).toBeNull();
  }
});
