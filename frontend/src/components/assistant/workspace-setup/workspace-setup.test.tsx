import { api } from "@/lib/api-client";
import { billingBenefitPreview, billingReadiness, billingWallet } from "@/test/billing-fixture";
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "sonner";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { getAssistantIdentityRevision, transitionAssistantIdentity } from "@/lib/assistant/identity";
import { useAuthStore } from "@/stores/auth-store";
import { appI18n } from "@/i18n";
import { useWorkspaceRead } from "@/hooks/use-assistant-workspaces";
import { workItem } from "@/schemas/assistant_workspaces";
import { workspaceSetupEnabled } from "@/hooks/use-workspace-setup";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { useNyxAgentLive, nyxAgentLiveRefresh } from "@/hooks/use-nyxagent-live";
import { resetNyxAgentLiveForTests } from "@/lib/assistant/nyxagent-live";
import { nyxAgentConversationSchema } from "@/schemas/assistant-nyxagent";
import { proposal, type Plan, type Proposal } from "@/schemas/workspace-setup";
import WorkspaceProposals from ".";
import { WorkspaceTemplates } from "./template-library";
import { WorkspaceChats } from "../workspace-chat";
import { WorkspaceDecision } from "../workspace-action";
import WorkspaceReview from "../workspace-review";
import { PendingSetups } from "./progress";

const navigate = vi.hoisted(() => vi.fn());
vi.mock("@tanstack/react-router", async load => ({
  ...await load<typeof import("@tanstack/react-router")>(),
  useSearch: () => ({}),
  useNavigate: () => navigate,
  Link: ({ to, search, children }: { to: string; search: Record<string, string>; children: string }) =>
    <a href={to + "?" + new URLSearchParams(search)}>{children}</a>,
}));

const owner = "owner";
const conversation = "nyxa-" + "a".repeat(32);
const id = "66973522-e335-4028-98a3-ebeb9f9ee537";
const base = "/assistant/nyxagent/workspaces/proposals";
const flags = ["assistant:nyxagent-engine", "assistant:workspaces", "assistant:workspace-setup"];
const empty = { services: [], machines: [], skills: [] };
const access = {
  services: [{ id: "docs", name: "Documents", operations: [{ id: "read", name: "Read", method: "GET", path: "/docs" }], all_operations: false }],
  machines: [{ id: "mac", name: "My Mac", online: true, capabilities: { files: true, shell: false }, mode: "separated" }],
  skills: [{ id: "voice", name: "Brand voice", version: "1.1", disabled: false }],
};
const plan: Plan = {
  name: "Studio", goal: "Launch", key_prefix: "ST", coordinator: "chief", organization_id: null,
  agents: [
    { ref: "chief", kind: "nyxbot", id: "own", job: "Coordinate", services: [], skill_ids: [], machine_ids: [] },
    { ref: "lead", kind: "specialist", id: "art", job: "Lead design", services: [], skill_ids: [], machine_ids: [] },
    { ref: "writer", kind: "new_specialist", name: "Writer", job: "Write", services: [{ id: "docs", endpoint_ids: ["read"] }], skill_ids: ["voice"], machine_ids: ["mac"] },
  ],
  departments: [{ name: "Design", lead: "lead", agents: ["writer"] }],
};

function fixture(version = 1, input = structuredClone(plan)): Proposal {
  return proposal.parse({
    proposal_id: id, conversation_id: conversation, turn_id: "first", version, current_version: version,
    digest: "server-" + version, status: "draft", expires_at: new Date(Date.now() + 60_000).toISOString(),
    plan: input, can_approve: false, changes: ["name", "agents"], confirmed_agents: [],
    audience: { id: owner, name: "Only you" }, payer: owner,
    agents: input.agents.map(a => ({
      ref: a.ref, kind: a.kind, id: a.id ?? null, job: a.job, access: a.access, name: a.name ?? (a.id === "own" ? "NyxBot" : "Pixel"),
      mode: a.mode ?? (a.id === "own" ? "ask_every_time" : "nyxmode"), model: "Mini", ready: true,
      existing: a.id ? { ...empty, account_read: true } : empty,
      added: a.ref === "writer" ? access : empty, payer: owner,
      assigners: a.ref === "writer" ? ["chief", "lead"] : a.ref === "lead" ? ["chief"] : [],
    })),
  });
}
let current: Proposal;
let failure: number;
let detail: { path: string; reason: string } | undefined;
let refusedRead: number;
const client = new QueryClient();
const writes: { path: string; data: Record<string, unknown> }[] = [];
const reads: string[] = [];
const click = (name: string) => screen.getByRole("button", { name });
const user = () => useAuthStore.getState().user!;

function mount() {
  const actor = userEvent.setup();
  render(<QueryClientProvider client={client}>
    <WorkspaceProposals owner={owner} conversation={conversation} revision={getAssistantIdentityRevision()} />
  </QueryClientProvider>);
  return actor;
}

beforeEach(() => {
  current = fixture();
  failure = refusedRead = 0;
  detail = undefined;
  writes.length = reads.length = 0;
  transitionAssistantIdentity(owner);
  useAuthStore.setState({ user: { id: owner, capabilities: { enabled_features: flags } } as never });
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const path = endpoint.slice(base.length);
    if (init.method === "POST") {
      const data = JSON.parse(String(init.body));
      writes.push({ data, path });
      if (path === "/" + id + "/cma/2" && current.progress) {
        current.progress.steps[1]!.status = "done";
        current.progress.steps[2] = { kind: "cma_registration", index: 2, status: "blocked", reason: "cma_paused" };
        return Response.json({ linked: true, until: data.expires_at });
      }
      if (detail) return Response.json({error:"invalid", ...detail}, {status:400});
      if (path.endsWith("/stop") && current.progress) current.progress.status = "stopped";
      if (path.endsWith("/create") || path.endsWith("/resume")) {
        if (data.key_prefix) {
          current.plan.key_prefix = data.key_prefix;
          current.current_version = ++current.version;
          current.digest = "server-" + current.version;
          current.changes = ["key_prefix"];
        }
        current.status = "approved";
        current.can_approve = false;
        current.creating = true;
        current.progress = { status: path.endsWith("/resume") ? "complete" : "paused", start_goal:false,
          workspace_id: "wsp_00000000000000000000000000", steps: [
            { kind: "workspace", index:null, status:"done" },
            { kind: "agent", index:2, status:path.endsWith("/resume") ? "done" : "blocked", reason:path.endsWith("/resume") ? null : "access" },
          ] };
      }
      if (failure) return Response.json({ error: "untrusted response" }, { status: failure });
      if (path.endsWith("/edit") && current.plan.workspace_id) {
        current.current_version = ++current.version;
        current.digest = "server-" + current.version;
        if (current.plan.agents[0]!.instructions !== data.plan.agents[0].instructions) {
          delete current.prepared_by;
          delete current.agents[0]!.template_instructions;
          delete current.agents[0]!.instructions_too_long;
          current.confirm_team = !data.plan.agents[0].instructions;
        }
        current.plan = structuredClone(data.plan);
        current.agents[0]!.access = data.plan.agents[0].access;
        if (current.agents[0]!.sharing) {
          const agent = current.plan.agents[0]!;
          if (agent.access === "owner") agent.tools ??= "off";
          current.agents[0]!.sharing.tools = agent.tools;
        }
        current.agents[0]!.added.services = access.services;
      } else if (path.endsWith("/edit")) current = fixture(current.version + 1, data.plan);
      if (path.endsWith("/confirm")) {
        current.confirmed_agents.push(data.agent_ref);
        current.can_approve = current.confirmed_agents.length === current.agents.length;
      }
      if (path.endsWith("/approve")) {
        current.status = "approved";
        current.can_approve = false;
      }
      return Response.json(current);
    }
    reads.push(path);
    if (path === "/" + id + "/return") return Response.json({ return_to: "javascript:alert(1)" });
    if (path === "/" + id + "/cma/2") return Response.json({
      review: "a".repeat(64), version: current.version, digest: current.digest, workspace: current.progress?.workspace_id,
      agent: "agt_one", agent_name: "Writer", workspace_name: "Studio", preset: "guarded", can_confirm: true, connects: true,
      closed: false, stopping: false, now: "2026-12-01T12:00:00Z", active_until: null,
    });
    if (path === "/pending") return Response.json({ proposals: current.progress?.status === "stopped" ? [] : [current] });
    if (path.startsWith("?conversation_id=")) return Response.json({ proposals: [current] });
    if (refusedRead) return Response.json({ error: "untrusted response" }, { status: refusedRead });
    if (path === "/inventory") return Response.json({
      ...access, cma_available: true, computer_available: true, agents: [...current.agents.filter(a => a.id),
        { kind: "cma", name: "Illustrator", id: "art", ready: true }], organizations: [], models: [{ id: "mini", name: "Mini" }],
    });
    return Response.json(path.endsWith("?version=1") ? { ...fixture(), current_version: current.version } : current);
  };
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  cleanup();
  client.clear();
  useAuthStore.setState({ user: null });
  globalThis.__nyxidAssistantHttpMock = undefined;
  transitionAssistantIdentity(null);
});

it("requires all three flags and a private owner NyxBot thread", () => {
  const thread = nyxAgentConversationSchema.parse({
    id: conversation, title: "", model: "mini", created_at: "", last_message_at: "", message_count: 0,
    active_turn: null, context_reset_at: null, agent: { id: "own", kind: "nyxbot", name: "NyxBot", destroyed: false },
  });
  expect(workspaceSetupEnabled(user(), thread)).toBe(true);
  for (const key of flags) expect(workspaceSetupEnabled({ ...user(), capabilities: {
    ...user().capabilities!, enabled_features: flags.filter(f => f !== key),
  } }, thread)).toBe(false);
  const specialist = { ...thread, role: "subagent" as const, agent: { ...thread.agent!, kind: "specialist" as const } };
  const member = { ...user(), capabilities: { ...user().capabilities!, enabled_features: ["assistant:nyxagent-engine", "assistant:workspaces", "assistant:guild"] } };
  expect(workspaceSetupEnabled(member, specialist)).toBe(true);
  expect(workspaceSetupEnabled(user(), specialist)).toBe(false);
  expect(workspaceSetupEnabled(member, { ...specialist, channel: { platform: "telegram" } as never })).toBe(false);
  expect(workspaceSetupEnabled(member, { ...specialist, agent: { ...specialist.agent, destroyed: true } })).toBe(false);
  expect(workspaceSetupEnabled(user(), { ...thread, role: "subagent" })).toBe(false);
  expect(workspaceSetupEnabled(user(), { ...thread, agent: { ...thread.agent!, kind: "specialist" } })).toBe(false);
  expect(workspaceSetupEnabled(user(), { ...thread, channel: { platform: "telegram" } as never })).toBe(false);
});

it("shows only the organization name after People with access", async () => {
  current.plan.organization_id = "org";
  current.audience = { id: "org", name: "Northwind" };
  mount();
  expect(await screen.findByText("People with access · Northwind")).toBeVisible();
});

it("shows NyxBot's whole-account access when reviewing a wider audience", async () => {
  current.can_choose_access = true;
  current.agents[0]!.access = "workspace";
  current.plan.agents[0]!.access = "workspace";
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /NyxBot.*Coordinate/ }));
  expect(within(screen.getByRole("dialog")).getByText("NyxBot can use your whole NyxID account. Work from others runs with that access, and you pay for its runs.")).toBeVisible();
  expect(screen.queryByText(/Work from others can use/)).toBeNull();
  expect(writes).toHaveLength(0);
});

it("shows every line of private instructions before confirming this agent", async () => {
  const text = "Keep <b>drafts</b> private.\n" + "文".repeat(7900) + "\nList sources.";
  current.plan.agents[2]!.instructions = text;
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Writer.*Write/ }));
  const dialog = within(screen.getByRole("dialog"));
  const guidance = dialog.getByText(/List sources/);
  expect(guidance).toBeVisible();
  expect(guidance.textContent).toBe(text);
  expect(guidance.compareDocumentPosition(click("Confirm access")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(writes).toHaveLength(0);
  await u.click(click("Confirm access"));
  await waitFor(() => expect(writes[0]?.data).toMatchObject({
    version: 1, digest: "server-1", agent_ref: "writer", confirm_instructions: true,
  }));
});

it("binds the wider assignment choice to the displayed agent and draft", async () => {
  current.can_choose_access = true;
  current.agents[2]!.access = "workspace";
  current.plan.agents[2]!.access = "workspace";
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Writer.*Write/ }));
  expect(screen.getByRole("combobox", { name: "Who can assign work" })).toHaveValue("workspace");
  expect(within(screen.getByRole("dialog")).getByText(/Work from others can use/)).toBeVisible();
  await u.click(click("Confirm access"));
  await waitFor(() => expect(writes[0]?.data).toEqual({
    version: 1, digest: "server-1", agent_ref: "writer", access: "workspace",
  }));
});

it("confirms the displayed access one agent at a time and requires explicit coordinator approval", async () => {
  current.agents[2]!.sharing = { description: "Write", show_model: false, show_skills: false };
  const lead = current.agents.find(agent => agent.ref === "lead")!;
  lead.sharing = { description: "Lead", show_model: false, show_skills: false, tools: "read_and_create" };
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Writer.*Write/ }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText("Workspace description")).toBeVisible();
  expect(dialog.getByText("Workspace members will see this description. The model and skill names stay private.")).toBeVisible();
  expect(dialog.getByText("docs")).toBeVisible();
  expect(dialog.getByText("read")).toBeVisible();
  for (const text of ["GET /docs", "Brand voice · 1.1", "File tools", "NyxBot (coordinator)", "Pixel (lead)", "You · Personal credits"])
    expect(dialog.getByText(text, { exact: false })).toBeVisible();
  expect(dialog.getByRole("radio", { name: "Auto" })).toBeChecked();
  await u.click(click("Confirm access"));
  expect(await dialog.findByText("Read account information")).toBeVisible();
  expect(screen.getByRole("radio", { name: "Ask every time" })).toBeChecked();
  expect(screen.queryByText("Work in this workspace")).toBeNull();
  await u.click(click("Confirm access"));
  await screen.findByRole("dialog", { name: /Pixel/ });
  expect(dialog.getByText("This agent will be able to create work for others in this workspace.")).toBeVisible();
  await u.click(click("Confirm access"));
  await u.click(await screen.findByRole("button", { name: "Review approval" }));
  expect(click("Approve draft 1")).toBeDisabled();
  await u.click(screen.getByRole("checkbox", { name: /NyxBot as coordinator/ }));
  await u.click(click("Approve draft 1"));
  expect(await screen.findByText(/Approval recorded. Nothing has been created/)).toBeVisible();
  expect(screen.queryByText("Edit")).toBeNull();
  expect(writes).toEqual([
    ...["writer", "chief", "lead"].map(agent_ref => ({ path: "/" + id + "/confirm", data: { version: 1, digest: "server-1", agent_ref } })),
    { path: "/" + id + "/approve", data: { version: 1, digest: "server-1", confirm_coordinator: true } },
  ]);
});

it("explains incoming Full access before saving, preserves all other settings and resets review", async () => {
  current.confirmed_agents = ["chief"];
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Writer.*Write/ }));
  await u.click(screen.getByRole("radio", { name: "Full access" }));
  expect(screen.getByText(/incoming workspace work/)).toBeVisible();
  expect(writes).toHaveLength(0);
  expect(screen.queryByText("Confirm access")).toBeNull();
  await u.click(click("Save new draft"));
  expect(await screen.findByText("Draft 2")).toBeVisible();
  expect(writes[0]?.data.plan).toEqual({ ...plan, agents: plan.agents.map(a => a.ref === "writer" ? { ...a, mode: "autopilot" } : a) });
  expect(current.confirmed_agents).toEqual([]);
  expect(screen.getByText("Full access")).toBeVisible();
});

it("counts a supplementary character once at the 2,000-character job limit", async () => {
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit" }));
  await u.selectOptions(await screen.findByLabelText("Add agent"), "new");
  await u.type(screen.getByLabelText("Agent handle"), "Editor");
  const job = "写".repeat(1999) + "📋";
  const input = screen.getByLabelText("Agent job");
  await u.click(input);
  await u.paste(job);
  expect(input).toHaveValue(job);
  expect(click("Save new draft")).toBeEnabled();
  await u.type(input, "x");
  expect(screen.getByText("Enter a one-line job of up to 2,000 characters.")).toBeVisible();
  expect(click("Save new draft")).toBeDisabled();
  await u.keyboard("{Backspace}");
  await u.click(click("Save new draft"));
  await screen.findByText("Draft 2");
  expect((writes[0]!.data.plan as Plan).agents[3]?.job).toBe(job);
});

it("adds a computer by name without requiring a key", async () => {
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit" }));
  const dialog = within(screen.getByRole("dialog"));
  await u.selectOptions(await dialog.findByLabelText("Add agent"), "computer");
  await u.type(dialog.getByLabelText("Agent name"), "Reviewer");
  await u.type(dialog.getByLabelText("Agent job"), "Review changes");
  await u.click(click("Save new draft"));
  await screen.findByText("Draft 2");
  const agent = (writes[0]!.data.plan as Plan).agents[3];
  expect(agent).toMatchObject({ kind: "connected", name: "Reviewer", job: "Review changes" });
  expect(agent).not.toHaveProperty("id");
});

it("edits the closed plan, adding a specialist and department with only agent choices", async () => {
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit" }));
  const field = (name: string) => within(screen.getByRole("dialog")).getByLabelText(name);
  await u.type(await screen.findByLabelText("Workspace name"), " North");
  await u.type(field("Goal"), " today");
  await u.selectOptions(field("Add agent"), "new");
  await u.type(field("Agent handle"), "Editor");
  await u.type(field("Agent job"), "Review");
  await u.selectOptions(field("Model"), "mini");
  expect(screen.getByRole("radio", { name: "Auto" })).toBeChecked();
  await u.click(click("Add department"));
  const dept = within(screen.getByRole("group", { name: "Department 2" }));
  await u.type(dept.getByLabelText("Department name"), "Editorial");
  expect(within(dept.getByLabelText("Lead")).queryByText("NyxBot")).toBeNull();
  await u.selectOptions(dept.getByLabelText("Lead"), within(dept.getByLabelText("Lead")).getByText("Editor"));
  await u.click(dept.getByLabelText("Writer"));
  await u.click(click("Save new draft"));
  expect(await screen.findByText("Draft 2")).toBeVisible();
  const updated = writes[0]?.data.plan as Plan;
  expect(updated).toMatchObject({ name: "Studio North", goal: "Launch today" });
  expect(updated.agents[3]).toMatchObject({ kind: "new_specialist", name: "Editor", job: "Review", model: "mini" });
  expect(updated.departments[1]).toEqual({ name: "Editorial", lead: updated.agents[3]!.ref, agents: ["writer"] });
  expect(updated.agents[0]).toEqual(plan.agents[0]);
});

it("follows conversation notices without polling, closes stale edits and keeps old versions read-only", async () => {
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit" }));
  await screen.findByLabelText("Goal");
  current = fixture(2, { ...plan, name: "Studio North" });
  const event = nyxAgentLiveRefresh(owner, { type: "conversation", group_id: null, id: conversation, messages: 4, turn_id: null }, new Map());
  await act(async () => { for (const key of event.now) await client.invalidateQueries({ queryKey: key }); });
  expect(await screen.findByText("Draft 2")).toBeVisible();
  expect(screen.queryByRole("dialog")).toBeNull();
  await u.click(click("View draft 1"));
  expect(await screen.findByText("Draft 1")).toBeVisible();
  expect(screen.queryByText("Edit")).toBeNull();
  await u.click(screen.getByRole("button", { name: /Writer.*Write/ }));
  expect(screen.queryByText("Confirm access")).toBeNull();
  expect(screen.getByRole("radio", { name: "Auto" })).toBeDisabled();
  await u.keyboard("{Escape}");
  await u.click(click("Latest draft"));
  expect(await screen.findByText("Draft 2")).toBeVisible();
  expect(writes).toEqual([]);
  expect(reads.filter(p => p.startsWith("?conversation_id="))).toHaveLength(2);
});

it("renders names and jobs as text, hides unknown refusal reasons and blocks confirmation", async () => {
  const row = current.agents[2]!;
  row.name = "<b>Writer</b>";
  row.job = current.plan.agents[2]!.job = "<img src=x>";
  row.reason = "<script>unsafe</script>";
  row.ready = false;
  const u = mount();
  expect(await screen.findByText("Choose another agent to continue.")).toBeVisible();
  expect(screen.queryByText("<script>unsafe</script>")).toBeNull();
  expect(within(screen.getByRole("button", { name: /Writer/ })).getByText("<img src=x>")).toBeVisible();
  expect(document.querySelector("article img[src=x], article script, article b")).toBeNull();
  await u.click(screen.getByRole("button", { name: /Writer/ }));
  expect(screen.queryByText("Confirm access")).toBeNull();
  expect(click("Replace agent")).toBeEnabled();
});

it.each([[412, /permissions changed/], [409, /Approval is blocked/], [410, /draft expired/], [403, /no longer have access/], [503, /temporarily unavailable/]] as const)(
  "does not replay an unsuccessful confirmation (%s)", async (status, message) => {
    failure = status;
    const u = mount();
    await u.click(await screen.findByRole("button", { name: "Review access" }));
    await u.click(click("Confirm access"));
    expect(await screen.findByText(message)).toBeVisible();
    expect(screen.queryByText(/untrusted response/)).toBeNull();
    if (![403, 410].includes(status)) {
      await u.click(click("Reload"));
      await screen.findByRole("button", { name: "Review access" });
    }
    expect(writes).toHaveLength(1);
  });

it("hides unreadable cards and refuses writes across login changes", async () => {
  refusedRead = 503;
  const u = mount();
  await screen.findByText(/temporarily unavailable/);
  refusedRead = 0;
  await u.click(click("Reload"));
  await u.click(await screen.findByRole("button", { name: "Review access" }));
  transitionAssistantIdentity(null);
  transitionAssistantIdentity(owner);
  await u.click(click("Confirm access"));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(writes).toEqual([]);
});

it("keeps limited operations separate from all operations and never edits an existing grant implicitly", async () => {
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit" }));
  await screen.findByLabelText("Goal");
  const dialog = within(screen.getByRole("dialog"));
  await u.click(dialog.getByRole("button", { name: /Writer · New specialist/ }));
  await u.click(dialog.getByText("Additional access"));
  expect(dialog.getByLabelText(/Read · GET/)).toBeChecked();
  expect(dialog.getByLabelText("All operations")).not.toBeChecked();
  await u.click(dialog.getByLabelText("All operations"));
  expect(dialog.getByLabelText(/Read · GET/)).toBeDisabled();
  await u.click(dialog.getByLabelText("My Mac"));
  await u.click(dialog.getByLabelText(/Brand voice/));
  await u.click(click("Save new draft"));
  await screen.findByText("Draft 2");
  expect((writes[0]!.data.plan as Plan).agents[2]).toEqual({
    ...plan.agents[2], machine_ids: [], skill_ids: [], services: [{ id: "docs" }],
  });
});

it("shows which role goes without a skill and sends only the chosen suggestion ID", async () => {
  longWriterTemplate(plan);
  const role = current.template!.plan.agents[2]!;
  role.title = "Copywriter";
  role.skills = ["Brand voice", "Editing", "Proofreading"];
  Object.assign(current.agents[2]!, { role_skills: [
    { name: "Brand voice", id: "voice", version: "1.1", state: "selected" },
    { name: "Editing", id: "first", version: "1.0", state: "suggested", publisher: { kind: "organization", label: "Studio" } },
    { name: "Editing", id: "second", version: "2.0", state: "suggested", publisher: { kind: "person" } },
    { name: "Proofreading", state: "missing" },
  ] });
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Writer.*Write/ }));
  const card = within(screen.getByRole("dialog"));
  expect(card.getByText(/Copywriter.*without.*Proofreading/)).toBeVisible();
  expect(card.getByText(/Editing.*1\.0.*Studio/)).toBeVisible();
  await u.click(click("Edit"));
  await u.click(await screen.findByText("Additional access"));
  expect(screen.getByLabelText(/Brand voice/)).toBeChecked();
  const first = screen.getByLabelText(/Editing.*1\.0/);
  const second = screen.getByLabelText(/Editing.*2\.0/);
  expect(first).not.toBeChecked();
  expect(second).not.toBeChecked();
  await u.click(first);
  await u.click(second);
  expect(first).not.toBeChecked();
  expect(second).toBeChecked();
  await u.click(click("Save new draft"));
  await screen.findByText("Draft 2");
  expect((writes[0]!.data.plan as Plan).agents[2]).toEqual({ ...plan.agents[2], skill_ids: ["voice", "second"] });
});

it("omits suggestions that conflict with an existing skill by name", async () => {
  current.agents[1]!.existing.skills = [{ id: "local", name: "Brand voice", version: "1.0", disabled: false }];
  current.agents[1]!.role_skills = [{ name: "Brand voice", id: "other", version: "2.0", state: "suggested" }];
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Pixel.*Lead design/ }));
  expect(screen.queryAllByText(/select a suggestion in Additional access/)).toHaveLength(0);
  await u.click(click("Edit"));
  await u.click(await screen.findByText("Additional access"));
  expect(screen.queryByLabelText(/Brand voice/)).toBeNull();
});

it("counts a personal skill of the requested name and explains an unsuccessful lookup", async () => {
  current.agents[2]!.role_skills = [{ name: "Brand voice", state: "missing" }];
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Writer.*Write/ }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.queryByText(/will start without/)).toBeNull();
  expect(dialog.getByText(/Could not be found/)).toBeVisible();
});

it("keeps leads implicit, blocks reporting cycles and clears removed references", async () => {
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit" }));
  await screen.findByLabelText("Goal");
  await u.click(click("Add department"));
  const second = within(screen.getByRole("group", { name: "Department 2" }));
  await u.type(second.getByLabelText("Department name"), "Copy");
  await u.selectOptions(second.getByLabelText("Lead"), "writer");
  expect(second.queryByRole("checkbox", { name: "Writer" })).toBeNull();
  await u.click(second.getByLabelText("Pixel"));
  expect(screen.getByText(/report to each other/)).toBeVisible();
  expect(click("Save new draft")).toBeDisabled();
  await u.click(second.getByLabelText("Pixel"));
  await u.click(second.getByText("Remove department"));
  await u.click(click("Remove Writer"));
  await u.click(click("Save new draft"));
  await screen.findByText("Draft 2");
  expect((writes[0]!.data.plan as Plan).departments).toEqual([{ name: "Design", lead: "lead", agents: [] }]);
});

it("replaces an unavailable CMA agent without carrying over settings or losing the department", async () => {
  const cma = current.agents[2]!;
  cma.kind = current.plan.agents[2]!.kind = "cma";
  cma.ready = false;
  cma.mode = cma.model = null;
  cma.reason = "CMA cannot take workspace assignments yet.";
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Writer.*Write/ }));
  expect(screen.queryByRole("radio")).toBeNull();
  await u.click(click("Replace agent"));
  await u.selectOptions(await screen.findByLabelText("Replace agent"), "new");
  await u.type(screen.getByLabelText("Agent handle"), "Publisher");
  await u.click(click("Save new draft"));
  await screen.findByText("Draft 2");
  const saved = writes[0]!.data.plan as Plan;
  expect(saved.agents[2]).toEqual({
    ref: "writer", kind: "new_specialist", name: "Publisher", job: "Write", services: [], skill_ids: [], machine_ids: [],
  });
  expect(saved.departments[0]!.agents).toEqual(["writer"]);
});

it("rejects a response belonging to a different chat before rendering or requesting details", async () => {
  current.conversation_id = "other";
  mount();
  expect(await screen.findByText(/temporarily unavailable/)).toBeVisible();
  expect(screen.queryByText("Launch")).toBeNull();
  expect(reads).toEqual(["?conversation_id=" + conversation]);
});

it("expires an open review without a poll or another action", async () => {
  current.expires_at = new Date(Date.now() + 600).toISOString();
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Review access" }));
  expect(click("Confirm access")).toBeVisible();
  expect(await screen.findByText(/draft expired/)).toBeVisible();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(reads).toEqual(["?conversation_id=" + conversation, "/" + id]);
});

it("offers a changed prefix on the paused plan and sends only the confirmed prefix", async () => {
  current.status = "approved";
  current.progress = {
    status: "paused", workspace_id: null, start_goal: false, suggested_prefix: "ST2",
    steps: [{ kind: "workspace", status: "blocked", index: null, reason: "prefix_taken" }],
  };
  const u = mount();
  expect(await screen.findByText("You already have a workspace with this prefix. Choose another one.")).toBeVisible();
  const prefix = screen.getByLabelText("Key prefix");
  expect(prefix).toHaveValue("ST2");
  expect(writes).toHaveLength(0);
  await u.clear(prefix);
  await u.type(prefix, "ST");
  expect(click("Change prefix and continue")).toBeDisabled();
  await u.type(prefix, "3");
  await u.click(click("Change prefix and continue"));
  expect(await screen.findByText("Workspace created")).toBeVisible();
  expect(writes).toEqual([{ path: "/" + id + "/resume", data: { version: 1, digest: "server-1", key_prefix: "ST3" } }]);
});

it.each([
  ["0", "0", "You have no credits."],
  ["0", "0.000000000001", "You have free credits."],
  ["2", "0", "Paid work uses your credits."],
] as const)("shows funding with %s paid and %s free before an explicit start", async (paid, free, notice) => {
  current.create_ready = current.can_approve = true;
  current.confirmed_agents = ["chief", "lead", "writer"];
  current.daily_starts = 200;
  current.spend_limits = { goal: "7000000", period: "25000000" };
  useAuthStore.setState({ user: { ...user(), capabilities: { billing_available: true, enabled_features: flags } } });
  const benefits = billingBenefitPreview([]);
  benefits.summary.unreserved = free;
  vi.spyOn(api, "get").mockImplementation(async path => {
    if (path === "/billing/wallet/readiness") return billingReadiness(billingWallet({ owner_id: owner, available: paid }));
    if (path === "/billing/benefits?page=1") return benefits;
    throw Error("Unexpected billing request");
  });
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Review approval" }));
  expect(await screen.findByText(notice, { exact: false })).toBeVisible();
  expect(screen.getByText(/About 7 credits per goal and 25 credits per day/)).toBeVisible();
  if (paid === "0" && free === "0") expect(screen.getByRole("link", { name: "Billing" })).toHaveAttribute("href", expect.stringContaining("panel=billing"));
  const start = () => screen.getByRole("checkbox", { name: "Start the goal now" });
  expect(start()).not.toBeChecked();
  await u.click(start());
  await u.keyboard("{Escape}");
  await u.click(click("Review approval"));
  expect(start()).toBeChecked();
  await u.click(screen.getByRole("checkbox", { name: /NyxBot as coordinator/ }));
  await u.click(click("Create workspace"));
  await waitFor(() => expect(writes[0]?.data.start_goal).toBe(true));
});

it.each(["admin", "member"])("only checks organization funds with billing access as %s", async role => {
  current.create_ready = current.can_approve = true;
  current.confirmed_agents = ["chief", "lead", "writer"];
  current.plan.organization_id = "org";
  current.audience = { id: "org", name: "Studio Team" };
  current.agents[1]!.payer = "org";
  useAuthStore.setState({ user: { ...user(), capabilities: { billing_available: true, enabled_features: flags } } });
  const benefits = billingBenefitPreview([]);
  benefits.summary.unreserved = "0";
  const get = vi.spyOn(api, "get").mockImplementation(async path => {
    if (path === "/orgs") return { orgs: [{ id: "org", your_role: role }] };
    if (path === "/billing/wallet/readiness") return billingReadiness(billingWallet({ owner_id: owner, available: "1" }));
    if (path === "/billing/wallet?owner_id=org") return billingWallet({ owner_id: "org", available: "0", lago_subscription_id: "plan" });
    if (path.startsWith("/billing/benefits?")) return benefits;
    throw Error("Unexpected billing request");
  });
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Review approval" }));
  expect(await screen.findByText("Paid work uses your credits.")).toBeVisible();
  expect(screen.getByText("Studio Team pays for its agents with organization credits.")).toBeVisible();
  if (role === "admin") {
    expect(await screen.findByText(/The organization has no credits/)).toBeVisible();
    expect(screen.getByRole("link", { name: "Billing" })).toHaveAttribute("href", expect.stringContaining("panelOwnerId=org"));
  } else {
    await waitFor(() => expect(screen.queryByText("Loading…")).toBeNull());
    expect(get.mock.calls.some(([path]) => path.includes("owner_id"))).toBe(false);
    expect(screen.queryByRole("link", { name: "Billing" })).toBeNull();
  }
  expect(writes).toHaveLength(0);
});

it("waits for the first funding check before starting and distinguishes an outage from zero credits", async () => {
  current.create_ready = current.can_approve = true;
  current.confirmed_agents = ["chief", "lead", "writer"];
  useAuthStore.setState({ user: { ...user(), capabilities: { billing_available: true, enabled_features: flags } } });
  let fail!: () => void;
  const outage = new Promise<never>((_, reject) => { fail = () => reject(new Error("offline")); });
  vi.spyOn(api, "get").mockImplementation(async path => path === "/billing/wallet/readiness" ? outage : billingBenefitPreview([]));
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Review approval" }));
  await u.click(screen.getByRole("checkbox", { name: /NyxBot as coordinator/ }));
  expect(click("Create workspace")).toBeEnabled();
  await u.click(screen.getByRole("checkbox", { name: "Start the goal now" }));
  expect(click("Create workspace")).toBeDisabled();
  fail();
  expect(await screen.findByText(/Couldn’t check available credits/)).toBeVisible();
  expect(click("Create workspace")).toBeEnabled();
  expect(screen.queryByText(/You have no credits/)).toBeNull();
  expect(writes).toHaveLength(0);
});

it("creates only the reviewed version, preserves the goal choice and resumes from the same card", async () => {
  current.create_ready = current.can_approve = true;
  current.confirmed_agents = ["chief", "lead", "writer"];
  current.daily_starts = 30;
  const u = mount();
  await u.click(await screen.findByRole("button", { name:"Review approval" }));
  const start = screen.getByRole("checkbox", { name:"Start the goal now" });
  expect(start).not.toBeChecked();
  expect(screen.getByText(/About 20 credits per goal and 100 credits per day/)).toBeVisible();
  expect(screen.getByText(/Costs reported later/)).toBeVisible();
  expect(click("Create workspace")).toBeDisabled();
  await u.click(screen.getByRole("checkbox", { name:/NyxBot as coordinator/ }));
  await u.click(click("Create workspace"));
  expect(await screen.findByText("Setup needs your attention")).toBeVisible();
  expect(screen.getByText("Check your sign-in and permissions.")).toBeVisible();
  expect(screen.getByRole("link", { name:"Open workspace" })).toHaveAttribute("href", "/assistant/workspaces?workspace=wsp_00000000000000000000000000&map=team");
  await u.click(click("Try again"));
  expect(await screen.findByText("Workspace created")).toBeVisible();
  expect(writes).toEqual([
    {path:"/"+id+"/create", data:{ version:1, digest:"server-1", confirm_coordinator:true, start_goal:false }},
    {path:"/"+id+"/resume", data:{ version:1, digest:"server-1" }},
  ]);
});

it("marks the rejected operation using its selection index and keeps all operations off", async () => {
  const u = mount();
  await u.click(await screen.findByRole("button", { name:"Edit" }));
  await u.type(await screen.findByLabelText("Goal"), " now");
  detail = {path:"agents[2].services[0].endpoint_ids[0]", reason:"unsupported_operation"};
  await u.click(click("Save new draft"));
  const error = await screen.findByText(/This operation can't be limited/);
  const check = screen.getByLabelText(/Read · GET/);
  expect(error.closest("label")).toContainElement(check);
  expect(check).toBeChecked();
  expect(screen.getByLabelText("All operations")).not.toBeChecked();
  await u.click(check);
  expect(error).not.toBeInTheDocument();
  detail = undefined;
  await u.click(click("Save new draft"));
  await screen.findByText("Draft 2");
  expect((writes[1]!.data.plan as Plan).agents[2]!.services).toEqual([]);
});

it("shows a safe service error on the affected agent, keeps edits and sends the daily limit", async () => {
  current.daily_starts = 30;
  const u = mount();
  await u.click(await screen.findByRole("button", { name:"Edit" }));
  const daily = await screen.findByLabelText("Starts in 24 hours");
  expect(daily).toHaveAttribute("max", "100000");
  expect(daily).toHaveAccessibleDescription("Enter a whole number from 1 to 100,000.");
  await u.clear(daily);
  await u.type(daily,"12");
  detail = {path:"agents[2].services[0]",reason:"unknown_service"};
  await u.click(click("Save new draft"));
  const error = await screen.findByText("This service is not connected. Connect it or remove it from the plan.");
  expect(error.closest("details")).toHaveAttribute("open");
  expect(screen.getByLabelText("Agent handle")).toHaveValue("Writer");
  expect(daily).toHaveValue(12);
  expect(writes[0]?.data.daily_starts).toBe(12);
  detail = {path:"version", reason:"version_limit"};
  await u.click(screen.getByRole("checkbox", { name:"No limit" }));
  expect(screen.queryByRole("spinbutton", { name:"Starts in 24 hours" })).not.toBeInTheDocument();
  await u.click(click("Save new draft"));
  expect(await screen.findByText(/This draft has 32 versions/)).toBeVisible();
  expect(writes[1]?.data.daily_starts).toBe(4294967295);
  detail = {path:"plan", reason:"draft_limit"};
  await u.click(click("Save new draft"));
  expect(await screen.findByText(/This chat already has eight open drafts/)).toBeVisible();
  detail = {path:"private label", reason:"private text"};
  await u.click(click("Save new draft"));
  expect(await screen.findByText("Check the names, agents and permissions in this draft.")).toBeVisible();
  expect(document.body.textContent).not.toContain("private text");
});

it.each(["running", "paused"] as const)("stops a %s setup and shows unfinished steps without a retry", async status => {
  current.status = "approved";
  current.creating = true;
  current.progress = { status, start_goal: true, workspace_id:"wsp_00000000000000000000000000", steps: [
    { kind: "workspace", index:null, status:"done" },
    { kind: "agent", index:2, status:"blocked", reason:"changed" },
    { kind: "department", index:0, status:"blocked", reason:"unknown" },
    { kind: "goal", index:null, status:"pending" },
  ] };
  const u = mount();
  expect(await screen.findByText(/The remaining steps won’t run/)).toBeVisible();
  expect(screen.queryByRole("button", { name:"Try again" })).toBeNull();
  await u.click(click("Stop setup"));
  expect(await screen.findByText("Setup stopped")).toBeVisible();
  expect(screen.getByText("Still to do")).toBeVisible();
  expect(screen.getByText(/Check the workspace before repeating/)).toBeVisible();
  expect(screen.getByText(/Finish these steps on the workspace page/)).toBeVisible();
  expect(screen.getByText(/Start goal/)).toBeVisible();
  expect(screen.queryByRole("button", {name:"Stop setup"})).toBeNull();
  expect(screen.queryByRole("button", {name:"Try again"})).toBeNull();
  expect(writes).toEqual([{path:"/"+id+"/stop",data:{version:1,digest:"server-1"}}]);
});

it("keeps the stop result on the workspace page and offers retry only for other steps", async () => {
  current.status = "approved";
  current.creating = true;
  current.progress = { status:"paused", start_goal:true, workspace_id:null, steps:[
    { kind:"workspace", index:null, status:"blocked", reason:"unknown" },
    { kind:"agent", index:1, status:"blocked", reason:"unavailable" },
  ] };
  const u = userEvent.setup();
  render(<QueryClientProvider client={client}>
    <WorkspaceChats><PendingSetups owner={owner} revision={getAssistantIdentityRevision()} /></WorkspaceChats>
  </QueryClientProvider>);
  expect(await screen.findByRole("button", {name:"Retry other steps"})).toBeVisible();
  await u.click(click("Stop setup"));
  expect(await screen.findByText("Setup stopped")).toBeVisible();
  expect(screen.getByText(/Check your workspaces first/)).toBeVisible();
  await u.click(click("Open in chat"));
  expect(navigate.mock.calls.at(-1)?.[0].search({})).toEqual({ chat: conversation });
  expect(screen.queryByRole("button", {name:"Retry other steps"})).toBeNull();
  expect(writes).toEqual([{path:"/"+id+"/stop",data:{version:1,digest:"server-1"}}]);
});

it.each([0, 1, 2])("requires review of the current sharing generation (%i) before saving a private suggestion", async generation => {
  const reconnect = generation === 2;
  useAuthStore.setState({ user: { ...user(), capabilities: { ...user().capabilities!, enabled_features: [...flags, "assistant:guild"] } } });
  const workspace = "wsp_00000000000000000000000000";
  const description = "Edits <scripts>";
  const draft = { id, agent_id: id, agent_name: "NyxBot", description: reconnect ? null : description, workspace_id: workspace,
    ...(reconnect ? { reconnect } : { show_model: true, show_skills: true }), generation: reconnect ? generation : 0, expires_at: new Date(Date.now()+60000).toISOString() };
  const choice = { enabled: reconnect, workspace_id: reconnect ? workspace : null, generation, can_describe: true,
    can_show_details: true, status: reconnect ? "retrying" : "archived", tools: "off", ...(reconnect && { description, show_model: true }) };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (init.method === "PUT") {
      writes.push({ path: endpoint, data: JSON.parse(String(init.body)) });
      return new Response(null, { status: 202 });
    }
    if (endpoint.endsWith("/guild")) return Response.json(choice);
    if (endpoint.includes("view=mine")) return Response.json({ workspaces: [
      { id: workspace, name: "Studio", role: "member", state: "active", entered: true, owner: { type: "person" } },
    ], organizations: {}, can_create_for: [] });
    if (endpoint.includes("include_destroyed=false")) return Response.json({
      agents: [{ id, owner_id: owner, name: "NyxBot", kind: "nyxbot", status: "idle", created_at: "", last_active_at: "" }],
      limits: { skip_destructive_confirmation: false, max_live_subagents: 5, max_concurrent_subagent_turns: 3, max_live_subagents_limit: 10, max_concurrent_subagent_turns_limit: 5 },
    });
    return Response.json({ proposals: [], sharing: draft });
  };
  const actor = mount();
  if (reconnect) {
    await actor.click(await screen.findByRole("button", { name: "Review reconnection" }));
    expect(await screen.findByLabelText("Workspace description")).toHaveValue(description);
    expect(screen.getByText(/After you reconnect/)).toBeVisible();
    expect(writes).toEqual([]);
    await actor.click(click("Reconnect and continue"));
    await waitFor(() => expect(writes).toEqual([{ path: "/assistant/nyxagent/agents/" + id + "/guild",
      data: { workspace_id: workspace, generation, reconnect_draft: id, description, show_model: true, show_skills: false } }]));
    return;
  }
  expect(await screen.findByText(description)).toBeVisible();
  await waitFor(() => expect(click("Review sharing")).toBeEnabled());
  expect(screen.getByRole("combobox", {name: "Workspace"})).toBeDisabled();
  await actor.click(click("Review sharing"));
  if (generation !== draft.generation) {
    expect(await screen.findByText(/This draft is out of date/)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Share" })).toBeNull();
    expect(writes).toEqual([]);
    return;
  }
  expect(await screen.findByLabelText("Workspace description")).toHaveValue(description);
  const model = screen.getByRole("switch", { name: "Show the model on the agent and its runs" });
  expect(model).toBeChecked();
  expect(screen.getByRole("switch", { name: "Show skill names" })).toBeChecked();
  await actor.click(model);
  expect(writes).toEqual([]);
  await actor.click(click("Share"));
  await waitFor(() => expect(writes).toEqual([{ path: "/assistant/nyxagent/agents/" + id + "/guild",
    data: { workspace_id: workspace, generation: 0, description, show_model: false, show_skills: true } }]));
});

it("selects a personal CMA agent without copying the specialist’s permissions", async () => {
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Writer.*Write/ }));
  await u.click(click("Edit"));
  const replace = await screen.findByLabelText("Replace agent");
  await u.selectOptions(replace, within(replace).getByRole("option", { name: /Illustrator/ }));
  expect(screen.getByText("You’ll link this agent after the workspace is created.")).toBeVisible();
  await u.click(click("Save new draft"));
  await screen.findByText("Draft 2");
  expect((writes[0]!.data.plan as Plan).agents[2]).toEqual({
    ref: "writer", kind: "cma", id: "art", job: "Write", services: [], skill_ids: [], machine_ids: [],
  });
});

it("requires a signed link after creation and keeps the paused registration separate", async () => {
  current.plan.agents[2] = { ref: "writer", kind: "cma", id: "agt_one", job: "Write", services: [], skill_ids: [], machine_ids: [] };
  Object.assign(current.agents[2]!, { kind: "cma", id: "agt_one", cma_preset: "guarded", added: empty, mode: null, model: null });
  current.status = "approved";
  current.creating = true;
  current.progress = { status: "paused", start_goal: false, workspace_id: "wsp_00000000000000000000000000", steps: [
    { kind: "workspace", index: null, status: "done" },
    { kind: "cma_permission", index: 2, status: "blocked" },
    { kind: "cma_registration", index: 2, status: "pending" },
  ] };
  const u = mount();
  const link = await screen.findByRole("button", { name: "Link agent" });
  expect(link).toBeDisabled();
  expect(screen.getByText(/Earlier chats with this agent/)).toBeVisible();
  expect(screen.getByText(/Guarded · Starts read-only/)).toBeVisible();
  expect(screen.getByText("Confirming also connects CMA to this workspace.")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  await u.selectOptions(screen.getByRole("combobox"), "7");
  await u.click(screen.getByRole("checkbox", { name: "Use these rules in this workspace." }));
  await u.click(link);
  expect(await screen.findByText(/Linked but can’t take work yet/)).toBeVisible();
  await act(() => client.invalidateQueries());
  expect(screen.queryByRole("button", { name: "Link agent" })).toBeNull();
  expect(writes).toEqual([{ path: "/" + id + "/cma/2", data: { review: "a".repeat(64), expires_at: "2026-12-08T12:00:00.000Z" } }]);
});

it("counts an organization publication and a CMA team choice separately from launch permission", async () => {
  current.plan.agents[2] = { ref: "writer", kind: "cma", id: "agt_one", job: "Write", services: [], skill_ids: [], machine_ids: [] };
  Object.assign(current.agents[2]!, { kind: "cma", id: "agt_one", cma_preset: "guarded", added: empty, mode: null, model: null, assigners: [] });
  current.confirmed_agents = ["chief"];
  current.can_choose_access = true;
  current.plan.organization_id = "org";
  current.audience = { id: "org", name: "Studio Team" };
  Object.assign(current.agents[1]!, { payer: "org", access: "workspace",
    organization: { id: "org", version: "v1", can_publish: true, restricted_chat: true } });
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Review access.*1\/3/ }));
  await u.click(click("Approve publication"));
  const writer = within(await screen.findByRole("dialog", { name: /Writer/ }));
  expect(writer.getByText("Only you can give this agent work.")).toBeVisible();
  expect(writer.getByText("You · Personal credits")).toBeVisible();
  expect(writer.queryByText("Who can assign work")).toBeNull();
  expect(writer.queryByText("Confirm access")).toBeNull();
  await u.click(writer.getByRole("button", { name: "Confirm team choice" }));
  await waitFor(() => expect(writes).toHaveLength(2));
  expect(writes[0]?.data).toMatchObject({ agent_ref: "lead", access: "workspace", publication_version: "v1" });
  expect(writes[1]?.data).toMatchObject({ agent_ref: "writer" });
  expect(writes[1]?.data).not.toHaveProperty("access");
  expect(writes[1]?.data).not.toHaveProperty("publication_version");
  expect(writes.every(w => w.path.endsWith("/confirm"))).toBe(true);
});

it("binds organization publication to the policy shown on the individual card", async () => {
  current.plan.organization_id = "organization";
  current.audience = { id: "organization", name: "Studio Team" };
  const lead = current.agents[1]!;
  lead.payer = "organization";
  lead.access = "workspace";
  lead.organization = { id: "organization", version: "approved", can_publish: true, restricted_chat: true };
  const u = mount();
  const preview = within(await screen.findByRole("list", { name: "Access by agent" }));
  expect(preview.getByText(/Direct chat is restricted/)).toBeVisible();
  await u.click(await screen.findByRole("button", { name: "Review access" }));
  await u.click(click("Confirm access"));
  const dialog = await screen.findByRole("dialog", { name: /Pixel/ });
  expect(within(dialog).getByText(/Direct chat is restricted/)).toBeVisible();
  expect(within(dialog).getByText("Studio Team")).toBeVisible();
  await u.click(click("Approve publication"));
  await waitFor(() => expect(writes[1]?.data).toMatchObject({ agent_ref: "lead", access: "workspace", publication_version: "approved" }));
});

it("offers one settings file with separate tools and repository access for two computer agents", async () => {
  const input = structuredClone(plan);
  const workspace = "wsp_00000000000000000000000000";
  const agents = ["Coder", "Reviewer"].map((name, i) => {
    input.agents[i + 1] = { ref: i ? "writer" : "lead", kind: "connected", name, job: name,
      machine_ids: [], skill_ids: [], services: [] };
    return { id: "agt_" + String(i).padStart(26, "0"), name,
      plan: i ? { repository_access: "read" } : { program: "codex", repository_access: "edit" },
      claude: { read: name + " read", edit: name + " edit" },
      codex: { read: name + " read codex", edit: name + " edit codex" } };
  });
  current = fixture(1, input);
  current.status = "approved";
  current.progress = { status: "complete", workspace_id: workspace, start_goal: false,
    steps: agents.map((agent, index) => ({ kind: "register", index: index + 1, status: "done", computer_agent: agent.id })) };
  const original = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = request => {
    if (!request.endpoint.includes("view=computer")) return original(request);
    expect(request.endpoint).toContain("proposal=" + id);
    expect(request.endpoint).toContain("workspace=" + workspace);
    return Response.json({ header: "runtime ", agents });
  };
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /One settings file/ }));
  const coder = within(await screen.findByRole("group", { name: "Coder" }));
  expect(coder.getByLabelText("Coding tool")).toHaveValue("codex");
  expect(coder.getByLabelText("Repository access")).toHaveValue("read");
  expect(coder.getByText("The plan calls for editing. Choose Read and edit to allow it.")).toBeVisible();
  expect(screen.getByText("The plan calls for read-only access.")).toBeVisible();
  expect(screen.getByLabelText("guild-runner.toml")).toHaveTextContent("runtime Coder read codex Reviewer read");
  await u.selectOptions(coder.getByLabelText("Repository access"), "edit");
  expect(screen.getByText("Already have a guild-runner.toml here? Copy only the [[agents]] parts into it and restart the runner.")).toBeVisible();
  expect(screen.getByLabelText("guild-runner.toml")).toHaveTextContent("runtime Coder edit codex Reviewer read");
  expect(screen.getAllByRole("button", { name: "Copy settings" })).toHaveLength(1);
});

it("links each completed connected registration by its workspace agent ID only when configured", async () => {
  const input = structuredClone(plan);
  input.agents[1]!.kind = "connected";
  current = fixture(1, input);
  current.status = "approved";
  current.progress = { status: "complete", workspace_id: "wsp_00000000000000000000000000", start_goal: true,
    steps: [{ kind: "register", index: 1, status: "done", computer_agent: "agt_00000000000000000000000001" }] };
  mount();
  expect(await screen.findByRole("button", { name: /Connect your computer.*Pixel/ })).toBeVisible();
  expect(screen.queryByText(/with the personal agent key/)).toBeNull();
});

it.each([
  { requested: false, turn: "first", seen: true, visible: false },
  { requested: false, turn: "first", seen: false, visible: true },
  { requested: true, turn: "first", seen: true, visible: true },
  { requested: true, turn: "later", seen: true, visible: false },
])("shows computer settings for the right reply and agent ($requested, $turn, $seen)", async ({ requested, turn, seen, visible }) => {
  const proposal = "computer-" + id;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    if (endpoint.startsWith(base)) return Response.json({ proposals: [], computer_button: proposal });
    expect(endpoint).toContain("proposal=" + proposal);
    return Response.json({
      workspace: "wsp_00000000000000000000000000", name: "Desk", conversation,
      turn_id: "first", owner_requested_settings: requested,
      agents: [{ id: "agt_00000000000000000000000001", name: "Pixel", never_connected: !seen }],
    });
  };
  render(<QueryClientProvider client={client}>
    <WorkspaceProposals owner={owner} conversation={conversation} revision={getAssistantIdentityRevision()} replyTurn={turn} />
  </QueryClientProvider>);
  await waitFor(() => expect(client.getQueryCache().getAll().some(q => q.state.data &&
    typeof q.state.data === "object" && "agents" in q.state.data)).toBe(true));
  await waitFor(() => expect(screen.queryByText("Loading…")).toBeNull());
  expect(!!screen.queryByRole("button", { name: /Connect your computer.*Pixel/ })).toBe(visible);
  expect(!!screen.queryByText("Desk")).toBe(visible);
  expect(screen.queryByText(/no computer agents/)).toBeNull();
});

it.each([false, true])("reviews split limits before a single signed change (mixed %s)", async mixed => {
  const proposal = "settings-" + id;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (init.method === "POST") {
      writes.push({ path: endpoint, data: JSON.parse(String(init.body)) });
      return Response.json({ ok: true });
    }
    if (endpoint.startsWith(base)) return Response.json({ proposals: [], settings_button: proposal });
    return Response.json({
      workspace: "wsp_00000000000000000000000000", name: "Studio", conversation, button: true, seconds: 86400,
      split_before: { max_depth: 4, max_children: 20 }, split_after: { max_depth: mixed ? 8 : 4, max_children: 30 },
      agent_limits: { max_depth: 7, max_children: 25 },
      usage: mixed ? {
        before: { starts: 30, spend: { goal: "20", period: "100" } },
        after: { starts: 40, spend: { goal: "25", period: "100" } },
      } : { previous: 30, starts: 30 },
    });
  };
  const user = mount();
  expect(await screen.findByText("Parts of one step · 20 → 30")).toBeVisible();
  expect(screen.getByText(/NyxID agents.*25 parts/)).toBeVisible();
  if (mixed) {
    expect(screen.getByText("Levels below a goal · 4 → 8")).toBeVisible();
    expect(screen.getByText(/NyxID agents.*7 levels/)).toBeVisible();
    expect(screen.getByText("Starts in 24 hours · 30 → 40")).toBeVisible();
    expect(screen.getByText("Credits per goal · 20 → 25")).toBeVisible();
  } else {
    expect(screen.queryByText(/Levels below a goal|Starts in 24 hours|Credits per goal/)).toBeNull();
  }
  expect(writes).toHaveLength(0);
  await user.click(click("Change workspace limits"));
  expect(await screen.findByText("Workspace limits changed.")).toBeVisible();
  expect(writes[0]!.data.action).toEqual({ kind: "start_limit", proposal });
});

it("shows every limit on a mixed review and submits only the signed choice", async () => {
  const proposalId = "settings-" + id;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (init.method === "POST") {
      writes.push({ path: endpoint, data: JSON.parse(String(init.body)) });
      return Response.json({ ok: true });
    }
    if (endpoint.startsWith(base)) return Response.json({ proposals: [], settings_button: proposalId });
    return Response.json({
      workspace: "wsp_00000000000000000000000000", name: "Studio", conversation, button: true,
      before: { starts: 30, spend: { goal: "20", period: "100" } },
      after: { starts: 300, spend: { goal: "0", period: "125.000001" } }, seconds: 7200,
    });
  };
  const actor = mount();
  expect(await screen.findByText(/Credits per goal · 20 → 0/)).toBeVisible();
  expect(screen.getByText(/Credits in 7200 seconds · 100 → 125.000001/)).toBeVisible();
  expect(screen.getByText(/Starts in 7200 seconds · 30 → 300/)).toBeVisible();
  expect(writes).toHaveLength(0);
  await actor.click(click("Change workspace limits"));
  expect(await screen.findByText("Workspace limits changed.")).toBeVisible();
  expect(writes[0]!.data.action).toEqual({ kind: "start_limit", proposal: proposalId });
});

it("applies the chat start limit with one signed action and no editable arguments", async () => {
  const proposalId = "settings-" + id;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (init.method === "POST") {
      writes.push({ path: endpoint, data: JSON.parse(String(init.body)) });
      return Response.json({ ok: true });
    }
    if (endpoint.startsWith(base)) return Response.json({ proposals: [], settings_button: proposalId });
    const url = new URL(endpoint, "http://localhost");
    expect(url.searchParams.get("view")).toBe("start_limit");
    expect(url.searchParams.get("proposal")).toBe(proposalId);
    return Response.json({
      workspace: "wsp_00000000000000000000000000", name: "Studio", conversation, button: true,
      previous: 30, starts: 300, seconds: 7200,
    });
  };
  const actor = mount();
  expect(await screen.findByText("Studio")).toBeVisible();
  expect(screen.getByText(/Starts in 7200 seconds · 30 → 300/)).toBeVisible();
  expect(writes).toHaveLength(0);
  await actor.click(click("Change start limit"));
  expect(await screen.findByText("Start limit changed.")).toBeVisible();
  expect(writes).toHaveLength(1);
  expect(writes[0]!.data.action).toEqual({ kind: "start_limit", proposal: proposalId });
});

it("shows the literal proposed answer and sends only the decision code in this conversation", async () => {
  const code = "D123456789a";
  const text = "Which branch?\n  [dev](https://example.com)";
  globalThis.__nyxidAssistantHttpMock = ({ init }) => {
    if (init.method === "POST") {
      writes.push({ path: base, data: JSON.parse(String(init.body)) });
      return Response.json({ outcome: "sent" });
    }
    return Response.json({ proposals: [], answers: [{ code, text, confirmed: false, expires_at: new Date(Date.now() + 600000).toISOString() }] });
  };
  const actor = mount();
  expect(await screen.findByText(/Which branch/)).toHaveTextContent("[dev](https://example.com)");
  expect(screen.queryByRole("link")).toBeNull();
  expect(writes).toHaveLength(0);
  await actor.click(click("Send this answer"));
  expect(await screen.findByText("Your answer was sent to the workspace.")).toBeVisible();
  expect(writes).toHaveLength(1);
  expect(writes[0]!.data.action).toEqual({ kind: "confirm_answer", conversation, code });
});

it.each([
  [{ outcome: "refused", reason: "person_required" }, "Please answer this question on the workspace page."],
  [{ outcome: "refused" }, "The workspace did not accept this answer."],
] as const)("explains a confirmed answer refusal for %j", async (reply, message) => {
  globalThis.__nyxidAssistantHttpMock = ({ init }) => init.method === "POST" ? Response.json(reply)
    : Response.json({ proposals: [], answers: [{
      code: "D0123456789", text: "Yes", confirmed: false, expires_at: new Date(Date.now() + 600000).toISOString(),
    }] });
  const actor = mount();
  await actor.click(await screen.findByRole("button", { name: "Send this answer" }));
  expect(await screen.findByText(message)).toBeVisible();
});

it("links an expired answer draft back to its question without offering to send it", async () => {
  const path = "/assistant/workspaces?workspace=wsp_00000000000000000000000001&item=wrk_00000000000000000000000001&ask=ask_00000000000000000000000001";
  globalThis.__nyxidAssistantHttpMock = () => Response.json({ proposals: [], answers: [{
    code: "D0123456789", text: "Use dev", question_path: path, confirmed: false, expires_at: new Date(0).toISOString(),
  }] });
  mount();
  expect(await screen.findByRole("link", { name: "This code expired, so open the question in Workspaces." })).toHaveAttribute("href", path);
  expect(screen.queryByRole("button", { name: "Send this answer" })).toBeNull();
  expect(writes).toHaveLength(0);
});

it("keeps completed setup details open across a live refresh and returns keyboard focus", async () => {
  current.status = "approved";
  current.progress = { status: "complete", workspace_id: "wsp_00000000000000000000000000", start_goal: false,
    steps: [{ kind: "workspace", index: null, status: "done" }] };
  const actor = mount();
  const toggle = await screen.findByRole("button", { name: "View setup" });
  expect(screen.getByText("Studio")).toBeVisible();
  expect(screen.getByRole("link", { name: "Open workspace" })).toHaveAttribute("href", "/assistant/workspaces?workspace=wsp_00000000000000000000000000&map=team");
  expect(screen.queryByText("Launch")).toBeNull();
  expect(screen.queryByRole("button", { name: /Connect your computer/ })).toBeNull();
  toggle.focus();
  await actor.keyboard("{Enter}");
  expect(toggle).toHaveAttribute("aria-expanded", "true");
  const dialog = await screen.findByRole("dialog", { name: "Workspace proposal" });
  expect(within(dialog).getByText("Launch")).toBeVisible();
  await act(async () => { await client.invalidateQueries(); });
  expect(dialog).toBeVisible();
  await actor.keyboard("{Escape}");
  await waitFor(() => expect(toggle).toHaveFocus());
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  await act(async () => { await client.invalidateQueries(); });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(writes).toEqual([]);
});

it("keeps the confirmed result when the list retires the button during submission, until a new message", async () => {
  current.status = "approved";
  current.progress = { status: "complete", workspace_id: "wsp_00000000000000000000000000", start_goal: true, steps: [] };
  const original = globalThis.__nyxidAssistantHttpMock!;
  let pending = true;
  let resolve!: (response: Response) => void;
  const submitted = new Promise<Response>(done => { resolve = done; });
  globalThis.__nyxidAssistantHttpMock = request => {
    if (request.init.method === "POST") {
      pending = false;
      return submitted;
    }
    if (request.endpoint.startsWith(base + "?")) return Response.json({ proposals: [current], settings_button: pending ? "settings-" + id : undefined });
    if (request.endpoint.includes("view=start_limit")) return Response.json({
      workspace: current.progress?.workspace_id, name: "Studio", conversation, button: true, previous: 30, starts: 50, seconds: 86400,
    });
    return original(request);
  };
  const page = (messageKey: string) => <QueryClientProvider client={client}>
    <WorkspaceProposals owner={owner} conversation={conversation} revision={getAssistantIdentityRevision()} messageKey={messageKey} />
  </QueryClientProvider>;
  const actor = userEvent.setup();
  const { rerender } = render(page("first"));
  const details = await screen.findByRole("button", { name: "View setup" });
  const change = await screen.findByRole("button", { name: "Change start limit" });
  expect(details.compareDocumentPosition(change) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  await actor.click(change);
  await waitFor(() => expect(pending).toBe(false));
  await act(async () => { await client.invalidateQueries(); });
  await waitFor(() => expect(change).not.toBeInTheDocument());
  expect(screen.queryByText("Start limit changed.")).toBeNull();
  resolve(Response.json({ ok: true }));
  const receipt = await screen.findByText("Start limit changed.");
  expect(details.compareDocumentPosition(receipt) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  await act(async () => { await client.invalidateQueries(); });
  expect(receipt).toBeVisible();
  rerender(page("next"));
  expect(screen.queryByText("Start limit changed.")).toBeNull();
  expect(details).toBeVisible();
});

it.each(["save", "retry", "approval"])("restarts with the saved chat edit the agent cannot hear after %s", async step => {
  const retry = step === "retry";
  const approval = step === "approval";
  const proposal = "action-" + id;
  const workspace = "wsp_00000000000000000000000000";
  const edit = { item: "wrk_00000000000000000000000001", revision: 7, goal: "New goal", acceptance_criteria: [], restart: false };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (init.method === "POST") {
      const data = JSON.parse(String(init.body));
      writes.push({ path: endpoint, data });
      if (retry && (writes.length === 1 || writes.length === 3)) return Response.json({ ok: true, agent: "not_told" });
      if (data.action.restart) return Response.json({ ok: true, agent: "told" });
      return Response.json({ ok: true, agent: "not_told", reason: "cannot_hear" });
    }
    if (endpoint.startsWith(base)) return Response.json({ proposals: [], action_button: proposal });
    return Response.json({ workspace, name: "Studio", conversation,
      button: !approval, operation: "edit_work", edit, key: "ST-1", member: "mem_00000000000000000000000000" });
  };
  const card = approval && render(<QueryClientProvider client={client}>
    <WorkspaceDecision proposal={proposal} deny={vi.fn()} />
  </QueryClientProvider>);
  if (approval) render(<QueryClientProvider client={client}><Toaster /></QueryClientProvider>);
  const actor = approval ? userEvent.setup() : mount();
  await actor.click(await screen.findByRole("button", { name: "Save changes" }));
  if (retry) await actor.click(await screen.findByRole("button", { name: "Tell the agent again" }));
  if (card) card.unmount();
  expect(await screen.findByText("The new text was saved. This agent can’t take messages while it works. It will keep using the old text unless you start again.")).toBeVisible();
  expect(screen.queryByText("Tell the agent again")).toBeNull();
  if (!approval) expect(screen.getByRole("link", { name: "Open work" })).toBeVisible();
  expect(writes).toHaveLength(retry ? 2 : 1);
  const restart = click("Start again with the new text");
  await actor.click(restart);
  if (retry) {
    expect(await screen.findByText("The text was saved, but the agent wasn’t told.")).toBeVisible();
    await actor.click(click("Start again with the new text"));
  }
  await waitFor(() => expect(restart).not.toBeInTheDocument());
  expect(writes).toHaveLength(retry ? 4 : 2);
  if (retry) expect(writes[3]!.data).toEqual(writes[2]!.data);
  expect(writes.at(-1)!.data).toEqual({
    workspace, key: writes[0]!.data.key, action: { kind: "edit_work", ...edit, restart: true },
  });
});

it.each([
  ["restarted", "The agent started again with the new text."],
  ["next_start", "The new text was saved."],
])("shows the sealed edit and its confirmed result %s", async (effect, message) => {
  const proposal = "action-" + id;
  const workspace = "wsp_00000000000000000000000000";
  const edit = { item: "wrk_00000000000000000000000001", revision: 7, title: "Revised assignment",
    goal: "新".repeat(20000), acceptance_criteria: ["First", "Second"], restart: true };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (init.method === "POST") {
      writes.push({ path: endpoint, data: JSON.parse(String(init.body)) });
      return Response.json(writes.length === 1 ? { ok: true, agent: "not_told" } : { ok: true, agent: "told", effect });
    }
    if (endpoint.includes("view=item")) return Response.json({ id: edit.item, key: "ST-1", title: "Revised assignment",
      goal: "Revised", status: "failed", holds: [], blocked_by: [], acceptance_criteria: [], revision: 8 });
    if (endpoint.startsWith(base)) return Response.json({ proposals: [], action_button: proposal });
    return Response.json({ workspace, name: "Studio", conversation,
      button: true, operation: "edit_work", edit, key: "ST-1", member: "mem_00000000000000000000000000" });
  };
  const actor = mount();
  expect(await screen.findByText("Revised assignment")).toBeVisible();
  expect(screen.getByText(edit.goal)).toBeVisible();
  expect(screen.getByText("First")).toBeVisible();
  expect(screen.getByText("Second")).toBeVisible();
  expect(screen.getByText("ST-1").parentElement).toHaveTextContent("ST-1 · Revision 7");
  expect(screen.getByText("Start again with the new text")).toBeVisible();
  expect(writes).toHaveLength(0);
  await actor.click(click("Save changes"));
  await waitFor(() => expect(writes).toHaveLength(1));
  expect(writes[0]!.data.action).toEqual({ kind: "workspace_action", proposal, expected: "edit_work" });
  expect(await screen.findByText("The text was saved, but the agent wasn’t told.")).toBeVisible();
  await actor.click(click("Start again with the new text"));
  await waitFor(() => expect(writes).toHaveLength(2));
  expect(writes[1]!.data.key).toEqual(writes[0]!.data.key);
  expect(writes[1]!.data.action).toEqual({ kind: "edit_work", ...edit });
  expect(await screen.findByText(message)).toBeVisible();
  await waitFor(() => expect(screen.queryByText("Start again with the new text")).toBeNull());
  if (effect === "next_start") {
    function RefreshedItem() {
      const { data } = useWorkspaceRead({ user: owner, revision: getAssistantIdentityRevision(), workspace, view: "item", item: edit.item }, workItem);
      return <p>{data?.status}</p>;
    }
    render(<QueryClientProvider client={client}><RefreshedItem /></QueryClientProvider>);
    expect(await screen.findByText("failed")).toBeVisible();
    await waitFor(() => expect(screen.queryByText(message)).toBeNull());
  }
});

it.each(["archive", "restore", "remove_agent", "restore_agent"] as const)("applies %s once in the private chat with a signed click", async operation => {
  const proposal = "action-" + id;
  let reads = 0;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (init.method === "POST") {
      writes.push({ path: endpoint, data: JSON.parse(String(init.body)) });
      return Response.json({ ok: true });
    }
    if (endpoint.startsWith(base)) return Response.json({ proposals: [], action_button: proposal });
    const url = new URL(endpoint, "http://localhost");
    expect(url.searchParams.get("view")).toBe("workspace_action");
    expect(url.searchParams.get("proposal")).toBe(proposal);
    reads++;
    return Response.json({ workspace: "wsp_00000000000000000000000000", name: "Studio", conversation,
      button: true, operation, agent: operation.endsWith("_agent") ? { id: "agt_00000000000000000000000000", name: "Writer", revision: 4 } : undefined, member: "mem_00000000000000000000000000" });
  };
  const actor = mount();
  expect(await screen.findByText("Studio")).toBeVisible();
  if (operation === "archive") expect(screen.getByText(/Close open work first/)).toBeVisible();
  else if (operation === "restore") expect(screen.getByText(/Send new invitations/)).toBeVisible();
  else {
    expect(screen.getByText("Writer")).toBeVisible();
    expect(screen.queryByText(/agt_/)).toBeNull();
    expect(screen.getByText(operation === "remove_agent" ? /Active runs end/ : /Its computer may/)).toBeVisible();
  }
  expect(writes).toHaveLength(0);
  const [button, result] = ({
    archive: ["Confirm archive", "Workspace archived."],
    restore: ["Restore workspace", "Workspace restored."],
    remove_agent: ["Remove from workspace", "Agent removed."],
    restore_agent: ["Bring back", "Agent restored."],
  } as const)[operation];
  await actor.click(click(button));
  expect(await screen.findByText(result)).toBeVisible();
  expect(writes).toHaveLength(1);
  expect(writes[0]!.data.action).toEqual({ kind: "workspace_action", proposal, expected: operation });
  expect(reads).toBe(1);
});

it("waits for an eligible history and keeps quiet on a resumed stream, including the pending page", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.endpoint === "/assistant/nyxagent/live") return new Response(new ReadableStream<Uint8Array>({
      start(controller) { stream = controller; },
    }), { headers: { "content-type": "text/event-stream" } });
    return request(args);
  };
  let cards: boolean | undefined = false;
  function Surface() {
    useNyxAgentLive(true);
    const history = useQuery({
      queryKey: [...nyxBotQueryKeys.history(owner, conversation), null],
      queryFn: async () => ({ workspace_cards: cards }),
    });
    const available = !!history.data && history.data.workspace_cards !== false;
    return <>
      <WorkspaceProposals owner={owner} conversation={conversation} revision={getAssistantIdentityRevision()} available={available} />
      <PendingSetups owner={owner} revision={getAssistantIdentityRevision()} />
    </>;
  }
  const view = render(<QueryClientProvider client={client}><Surface /></QueryClientProvider>);
  await waitFor(() => expect(reads).toContain("/pending"));
  vi.useFakeTimers();
  const send = (event: object) => act(async () => {
    stream.enqueue(new TextEncoder().encode(`data: ${JSON.stringify(event)}\n\n`));
    await vi.advanceTimersByTimeAsync(250);
  });
  const lists = () => reads.filter(path => path.startsWith("?conversation_id=")).length;
  const pending = () => reads.filter(path => path === "/pending").length;
  try {
    await send({ type: "ready", workspace_cursor: "initial" });
    await send({ type: "conversation", id: conversation });
    expect(lists()).toBe(0);
    const before = pending();
    for (let i = 0; i < 12; i++) await send({ type: "ready", workspace_cursor: "initial" });
    expect(pending()).toBe(before);
    expect(lists()).toBe(0);
    cards = true;
    await send({ type: "workspace", id: conversation, workspace_cursor: "button" });
    expect(lists()).toBe(1);
    await send({ type: "ready", workspace_cursor: "button" });
    expect(lists()).toBe(1);
    await send({ type: "workspace", id: conversation, workspace_cursor: "next" });
    expect(lists()).toBe(2);
    expect(pending()).toBe(before + 2);
    await send({ type: "ready", workspace_cursor: "next" });
    expect(lists()).toBe(2);
    await send({ type: "ready", workspace_cursor: "another-replica" });
    await send({ type: "ready", workspace_cursor: "next" });
    expect(lists()).toBe(3);
    await send({ type: "resync" });
    expect(lists()).toBe(4);
    cards = undefined;
    await send({ type: "ready" });
    expect(lists()).toBe(5);
  } finally {
    view.unmount();
    resetNyxAgentLiveForTests();
    vi.useRealTimers();
  }
});

function fromApp(goal = "") {
  const team = structuredClone(plan);
  team.goal = goal;
  team.agents[1] = { ...team.agents[1]!, kind: "connected", access: "workspace" };
  team.agents[2] = { ...team.agents[2]!, kind: "connected", id: "installed", services: [], skill_ids: [], machine_ids: [] };
  team.departments[0]!.description = "Research <b>ideas</b>";
  team.departments[0]!.instructions = "Read the notes.\n[Details](https://example.org/)";
  current = fixture(1, team);
  current.prepared_by = "<em>Planner</em>";
  current.agents[1]!.mode = null;
  current.agents[1]!.existing = { ...access, all_services: true };
  current.agents[2]!.added = empty;
  current.create_ready = current.confirm_team = true;
  current.daily_starts = 37;
}

it("does not ask for credits when every agent of a team runs on its own AI plan", async () => {
  const team = structuredClone(plan);
  team.coordinator = "solo";
  team.agents = [{ ref: "solo", kind: "connected", id: "key-solo", job: "Lead", services: [], skill_ids: [], machine_ids: [] }];
  team.departments = [];
  current = fixture(1, team);
  current.prepared_by = "Planner";
  current.agents[0]!.mode = null;
  current.create_ready = current.confirm_team = true;
  current.daily_starts = 37;
  mount();
  await screen.findByText("Connected agents run on their own AI plan and use no NyxID credits for it.");
  expect(screen.getByText("37 starts in 24 hours")).toBeVisible();
  expect(screen.queryByText("You pay for your agents’ work.")).toBeNull();
  expect(screen.queryByText(/Personal credits/)).toBeNull();
});

it("reviews a connected app’s team inline and creates it with one click and no goal", async () => {
  fromApp();
  const u = mount();
  await screen.findByText("<em>Planner</em>");
  expect(screen.getByText("37 starts in 24 hours")).toBeVisible();
  expect(screen.getByText("NyxBot will coordinate the team and can read all work in this workspace.")).toBeVisible();
  expect(screen.getAllByText("Who can assign work")).toHaveLength(3);
  expect(screen.getByText(/Work from others can use this agent’s connected services/)).toBeVisible();
  expect(screen.getByText("You pay for your agents’ work.")).toBeVisible();
  expect(screen.getAllByText("Who pays · Own AI plan")).toHaveLength(2);
  expect(screen.getByText("Who pays · You · Personal credits")).toBeVisible();
  expect(screen.getByText("Connected agents run on their own AI plan and use no NyxID credits for it.")).toBeVisible();
  expect(screen.getByText("Research <b>ideas</b>")).not.toBeVisible();
  await u.click(screen.getByText(/Department details/));
  expect(screen.getByText("Research <b>ideas</b>")).toBeVisible();
  expect(screen.getByText(/Read the notes/)).toHaveTextContent("[Details](https://example.org/)");
  expect(screen.queryByRole("link", { name: "Details" })).toBeNull();
  expect(screen.getByText(/The app can see setup progress/)).toBeVisible();
  expect(screen.getAllByText(/Agent key ID/)).toHaveLength(2);
  expect(screen.getAllByText(/Workspace members will see this description/)).toHaveLength(2);
  expect(screen.getByText("All services")).toBeVisible();
  expect(screen.queryByRole("checkbox", { name: "Start the goal now" })).toBeNull();
  expect(screen.queryByText("Review access")).toBeNull();
  expect(writes).toHaveLength(0);
  await u.click(click("Create workspace"));
  await waitFor(() => expect(writes).toEqual([{
    path: "/" + id + "/create",
    data: { version: 1, digest: "server-1", confirm_coordinator: true, confirm_team: true, start_goal: false },
  }]));
});

it("keeps the first goal opt-in on a prepared team", async () => {
  fromApp("Release the checklist");
  const u = mount();
  const start = await screen.findByRole("checkbox", { name: "Start the goal now" });
  expect(start).not.toBeChecked();
  await u.click(start);
  await u.click(click("Create workspace"));
  await waitFor(() => expect(writes[0]?.data.start_goal).toBe(true));
});

it("keeps the existing reviews for mixed teams and refuses an inconsistent one-click response", async () => {
  current.prepared_by = "Planner";
  current.create_ready = true;
  expect(proposal.safeParse({ ...current, confirm_team: true }).success).toBe(false);
  mount();
  expect(await screen.findByText("Review access")).toBeVisible();
  expect(screen.queryByText("Create workspace")).toBeNull();
});

it("previews all ten specialists and their exact permissions before any individual confirmation", async () => {
  const names = ["Director", "Editor", "Publisher", "Designer", "Planner", "Researcher", "Writer", "Reviewer", "Analyst", "Archivist"];
  const team = structuredClone(plan);
  team.agents = names.map((name, i) => ({
    ref: name, name, kind: "new_specialist", job: "Work on " + name, services: [], skill_ids: [], machine_ids: [],
    ...(i === 1 && { kind: "specialist", id: "editor" }),
  }));
  team.coordinator = "Director";
  team.departments = [{ name: "Launch", lead: "Editor", agents: ["Publisher"] }];
  team.agents[1]!.services = [{ id: "archive" }];
  team.agents[2]!.services = [{ id: "launch", endpoint_ids: ["create_tweet"] }];
  team.agents[2]!.skill_ids = ["voice"];
  team.agents[2]!.access = "department";
  current = fixture(1, team);
  current.create_ready = current.can_choose_access = true;
  current.daily_starts = 37;
  current.spend_limits = { goal: "7000000", period: "25000000" };
  const [director, editor, publisher] = current.agents;
  director!.sharing = { description: "Coordinate the launch", show_skills: false, show_model: false, tools: "read_and_create" };
  editor!.sharing = { ...director!.sharing, description: "Lead editing" };
  editor!.existing = { ...access, model: "Standard", mode: "ask_every_time" };
  editor!.added.services = [{ id: "archive", name: "Documents", all_operations: true, operations: [
    { id: "list_files", name: "List files", method: "GET", path: "/files" },
    { id: "save_file", name: "Save file", method: "PUT", path: "/files/{id}" },
  ] }];
  publisher!.sharing = { description: "Publish the announcement", show_skills: false, show_model: false, tools: "off" };
  publisher!.assigners = ["Director", "Editor"];
  publisher!.added.services = [{ id: "launch", name: "Posts", all_operations: false, operations: [
    { id: "create_tweet", name: "Create post", method: "POST", path: "/tweets" },
  ] }];
  publisher!.added.skills = [...access.skills, { id: "style", name: "Style", version: "2", disabled: false }];
  current.agents.reverse();
  mount();
  const preview = within(await screen.findByRole("list", { name: "Access by agent" }));
  const rows = preview.getAllByRole("listitem");
  expect(rows).toHaveLength(10);
  rows.forEach((row, i) => expect(within(row).getByRole("heading", { level: 3 })).toHaveTextContent(names[i]!));
  expect(screen.getByText("People with access · Only you")).toBeVisible();
  expect(screen.getByText(/Director will coordinate the team and can read all work/)).toBeVisible();
  expect(screen.getByText("37 starts in 24 hours")).toBeVisible();
  expect(screen.getByText(/About 7 credits per goal and 25 credits per day/)).toBeVisible();
  expect(preview.queryByText(/NyxBot can use your account/)).toBeNull();
  const lead = within(rows[1]!);
  expect(lead.getAllByText("Documents")).toHaveLength(2);
  for (const text of ["Lead editing", /will be able to create work for others/, "Current model", "Standard",
    "Current permission mode", "Ask every time", "docs", "Read", "read", "GET /docs",
    "archive", "All operations", "List files", "list_files", "GET /files", "Save file", "save_file", "PUT /files/{id}"]) {
    expect(lead.getByText(text)).toBeVisible();
  }
  const posts = within(rows[2]!);
  for (const text of ["Publish the announcement", /cannot create work for others/, "The owner, department members and people who own an agent in the same department",
    /Director \(coordinator\).*Editor \(lead\)/, /Permission mode · Auto/, /Who pays · You · Personal credits/, /Model · Mini/,
    "Posts", "launch", "Create post", "create_tweet", "POST /tweets", "No other operations on this connection."]) {
    expect(posts.getByText(text)).toBeVisible();
  }
  expect(rows[2]).toHaveTextContent("Brand voice · 1.1 · Selected");
  expect(rows[2]).toHaveTextContent("Style · 2 · Inherited");
  expect(posts.queryByText("All operations")).toBeNull();
  expect(rows[9]).toHaveTextContent("Existing access · None");
  expect(rows[9]).toHaveTextContent("Requested access · None");
  expect(click("Review access")).toBeEnabled();
  expect(screen.queryByRole("button", { name: "Create workspace" })).toBeNull();
  expect(writes).toEqual([]);
});

it("lets the person reload an unavailable app plan without losing other cards", async () => {
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) =>
    Response.json(endpoint.startsWith(base + "?") ? { proposals: [current], plan_unavailable: true } : current);
  mount();
  expect(await screen.findByText(/A selection in the app’s plan is unavailable/)).toBeVisible();
  expect(screen.getByRole("button", { name: "Reload" })).toBeVisible();
  expect(await screen.findByText("Review access")).toBeVisible();
});

it("opens the finished app workspace without asking for a second connection", async () => {
  fromApp();
  current.status = "approved";
  current.create_ready = current.confirm_team = false;
  current.progress = { status: "complete", workspace_id: "wsp_00000000000000000000000000", start_goal: false,
    steps: [{ kind: "register", index: 1, status: "done", computer_agent: "agt_00000000000000000000000001" }] };
  mount();
  expect(await screen.findByText("Workspace created")).toBeVisible();
  expect(screen.getByRole("link", { name: "Open workspace" })).toBeVisible();
  expect(screen.queryByRole("button", { name: /Connect your computer/ })).toBeNull();
});

function hiring(access = "workspace", tools?: string) {
  const workspace = "wsp_00000000000000000000000000";
  const department = { id: "dep_00000000000000000000000001", name: "Design" };
  const specialist = { ref: "writer", kind: "new_specialist", name: "Writer", job: "Write daily reports", access };
  return proposal.parse({
    ...current, prepared_by: "Planner", audience: { id: workspace, name: "Studio" },
    plan: { workspace_id: workspace, agents: [{ ...specialist, department_id: department.id, ...(tools && { tools }) }], departments: [], goal: "" },
    agents: [{ ...specialist, department, id: null, ready: true, assigners: [], existing: empty, added: empty, payer: owner, mode: "nyxmode",
      sharing: { description: specialist.job, show_model: false, show_skills: false, tools } }],
    create_ready: true, confirm_team: true,
  });
}

it.each([["nyxagent/chat", "Default model"], [null, "Default model"], ["Mini", "Mini"]] as const)(
  "labels the hiring card model %s without exposing the default route", async (model, label) => {
    current = hiring();
    current.agents[0]!.model = model;
    mount();
    const card = within(await screen.findByRole("article", { name: "Add specialists" }));
    expect(card.getByText("Model · " + label)).toBeVisible();
    expect(card.queryByText(/nyxagent\/chat/)).toBeNull();
  },
);

it("requires a separate access decision for a hire with private instructions", async () => {
  current = hiring();
  current.plan.agents[0]!.instructions = "Use the local checklist.";
  expect(proposal.safeParse(current).success).toBe(false);
  current.confirm_team = false;
  const u = mount();
  expect(await screen.findByText("Use the local checklist.")).toBeVisible();
  expect(click("Create and share")).toBeDisabled();
  await u.click(click("Confirm access"));
  expect(writes[0]?.data).toMatchObject({ agent_ref: "writer", access: "workspace", confirm_instructions: true });
  await waitFor(() => expect(click("Create and share")).toBeEnabled());
  await u.click(click("Create and share"));
  expect(writes[1]?.data).not.toHaveProperty("confirm_team");
});

function mountPlanReview() {
  const actor = userEvent.setup();
  render(<QueryClientProvider client={client}>
    <WorkspaceReview kind="plans" id={id} popup user={user()} />
  </QueryClientProvider>);
  return actor;
}

it("omits the Additional access hint in a review window without a plan editor", async () => {
  current.prepared_by = "Planner";
  current.agents[2]!.role_skills = [{ name: "Editing", id: "other", version: "2.0", state: "suggested" }];
  mountPlanReview();
  expect(await screen.findByText(/Editing.*2\.0/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
  expect(screen.queryByText(/select a suggestion in Additional access/)).toBeNull();
});

it("confirms the saved instructions and access for one hire in the review window", async () => {
  current = hiring();
  current.plan.agents[0]!.instructions = "Use the saved checklist.";
  current.confirm_team = false;
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  vi.spyOn(document, "elementFromPoint").mockImplementation(() => screen.queryByRole("button", { name: "Confirm access" }));
  vi.stubGlobal("IntersectionObserver", class {
    private notify: IntersectionObserverCallback;
    constructor(notify: IntersectionObserverCallback) { this.notify = notify; }
    observe(target: Element) {
      this.notify([{ target, intersectionRatio: 1 } as IntersectionObserverEntry], this as unknown as IntersectionObserver);
    }
    disconnect() {}
  });
  mountPlanReview();
  expect(await screen.findByText("Use the saved checklist.")).toBeVisible();
  expect(screen.getByText("Everyone in this workspace")).toBeVisible();
  const button = click("Confirm access");
  expect(button).toHaveAttribute("aria-disabled", "true");
  await waitFor(() => expect(button).toHaveAttribute("aria-disabled", "false"));
  fireEvent(button, Object.defineProperty(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }), "isTrusted", { value: true }));
  fireEvent(button, Object.defineProperty(new MouseEvent("click", { bubbles: true }), "isTrusted", { value: true }));
  await screen.findByText("Confirmed");
  expect(writes).toEqual([{ path: "/" + id + "/confirm", data: {
    version: 1, digest: "server-1", agent_ref: "writer", access: "workspace", confirm_instructions: true,
  } }]);
});

it("links to private chat after the owner shortens vacancy instructions in the review window", async () => {
  current = hiring();
  current.agents[0]!.instructions_too_long = true;
  current.agents[0]!.template_instructions = "文".repeat(8001);
  const u = mountPlanReview();
  await u.click(await screen.findByRole("button", { name: "Edit access" }));
  const field = screen.getByLabelText("Private instructions for this workspace");
  expect(field).toHaveValue(current.agents[0]!.template_instructions);
  await u.clear(field);
  await u.type(field, "Read the draft.");
  await u.click(click("Refresh review"));
  const link = await screen.findByRole("link", { name: /private chat/i });
  expect(link).toHaveAttribute("href", "/assistant?c=" + conversation);
  expect(screen.getByRole("status")).toHaveTextContent(/app no longer tracks/i);
  expect(screen.queryByText(/Read the draft|Write daily reports|Planner/)).toBeNull();
  expect(screen.queryByRole("button")).toBeNull();
  expect(writes).toHaveLength(1);
});

it("offers the full instructions from a vacancy and explains where they apply", async () => {
  const original = "文".repeat(8001);
  current = hiring();
  current = proposal.parse({ ...current, agents: [
    { ...current.agents[0], instructions_too_long: true, template_instructions: original },
  ] });
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit access" }));
  const field = screen.getByLabelText("Private instructions for this workspace");
  expect(field).toHaveValue(original);
  expect(field).toHaveAccessibleDescription("These instructions apply to assigned work and don’t yet cover reviews.");
  await u.clear(field);
  await u.type(field, "Read the draft.");
  await u.click(click("Refresh review"));
  await waitFor(() => expect(writes[0]?.data).toHaveProperty("plan.agents[0].instructions", "Read the draft."));
});

it("reviews an existing department and billing before one create and share decision", async () => {
  current = hiring();
  const u = mount();
  const create = await screen.findByRole("button", { name: "Create and share" });
  for (const text of ["Writer", "Design", "Write daily reports", "Planner"]) expect(screen.getByText(text)).toBeVisible();
  expect(screen.getByText("Everyone in this workspace")).toBeVisible();
  expect(screen.getByText("Receive work only")).toBeVisible();
  expect(screen.getByText(/You · Personal credits/)).toBeVisible();
  expect(screen.queryByText("Create workspace")).toBeNull();
  expect(screen.queryByText("Return to the connected app")).toBeNull();
  expect(writes).toHaveLength(0);
  await u.click(create);
  expect(writes).toEqual([{ path: "/" + id + "/create", data: { version: 1, digest: "server-1", confirm_team: true, confirm_coordinator: true, start_goal: false } }]);
});

it.each([
  ["en", "Only me", "Read work and agents", "You pay for its runs."],
  ["zh-CN", "仅限我", "查看工作和智能体", "运行费用由你支付。"],
  ["zh-TW", "僅限我", "檢視工作和智慧體", "執行費用由你支付。"],
] as const)("shows the proposed assignment, workspace tools and payer in %s", async (locale, who, tools, payer) => {
  current = hiring("owner", "read");
  try {
    await appI18n.changeLanguage(locale);
    mount();
    expect(await screen.findByText(who)).toBeVisible();
    expect(screen.getByText(tools)).toBeVisible();
    expect(screen.getByText(text => text.includes(payer))).toBeVisible();
    expect(writes).toHaveLength(0);
  } finally {
    await act(async () => { await appI18n.changeLanguage("en"); });
  }
});

it("confirms the access proposed in private chat in one click", async () => {
  current = hiring("owner", "read_and_create");
  delete current.prepared_by;
  const u = mount();
  expect(await screen.findByText("Only me")).toBeVisible();
  expect(screen.getByText("Read and create work")).toBeVisible();
  expect(click("Edit access")).toBeEnabled();
  expect(writes).toHaveLength(0);
  await u.click(click("Create and share"));
  expect(writes).toEqual([{ path: "/" + id + "/create", data: {
    version: 1, digest: "server-1", confirm_team: true, confirm_coordinator: true, confirm_hire_access: true, start_goal: false,
  } }]);
});

it("confirms the revised assignment and tools only after a fresh review", async () => {
  current = hiring("owner", "read");
  current.can_choose_department = true;
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit access" }));
  const who = screen.getByRole("combobox", { name: "Who can assign work" });
  const tools = screen.getByRole("combobox", { name: "Workspace tools" });
  expect(who).toHaveValue("owner");
  expect(tools).toHaveValue("read");
  await u.selectOptions(who, "department");
  await u.selectOptions(tools, "read_and_create");
  expect(writes).toHaveLength(0);
  await u.click(click("Refresh review"));
  const create = await screen.findByRole("button", { name: "Create and share" });
  expect(writes[0]?.data.plan).toMatchObject({ agents: [{ access: "department", tools: "read_and_create" }] });
  expect(screen.getByText("The owner, department members and people who own an agent in the same department")).toBeVisible();
  expect(screen.getByText("Read and create work")).toBeVisible();
  await u.click(create);
  expect(writes[1]?.data).toMatchObject({ version: 2, digest: "server-2", confirm_team: true, confirm_hire_access: true });
});

it("keeps the legacy edit and confirmation format when only department assignment changes", async () => {
  current = hiring();
  current.can_choose_department = true;
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit access" }));
  await u.selectOptions(screen.getByRole("combobox", { name: "Who can assign work" }), "department");
  await u.click(click("Refresh review"));
  const create = await screen.findByRole("button", { name: "Create and share" });
  expect(writes[0]?.data.plan).toHaveProperty("agents.0.access", "department");
  expect(writes[0]?.data.plan).not.toHaveProperty("agents.0.tools");
  await u.click(create);
  expect(writes[1]?.data).toMatchObject({ confirm_team: true, version: 2 });
  expect(writes[1]?.data).not.toHaveProperty("confirm_hire_access");
});

it("offers Only me even when the department choice is unavailable", async () => {
  current = hiring();
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit access" }));
  expect(screen.queryByRole("option", { name: "The owner, department members and people who own an agent in the same department" })).toBeNull();
  await u.selectOptions(screen.getByRole("combobox", { name: "Who can assign work" }), "owner");
  await u.click(click("Refresh review"));
  expect(await screen.findByText("Only me")).toBeVisible();
  expect(writes[0]?.data.plan).toHaveProperty("agents.0.access", "owner");
  expect(writes[0]?.data.plan).not.toHaveProperty("agents.0.tools");
  expect(screen.getByText("Receive work only")).toBeVisible();
  await u.click(click("Create and share"));
  expect(writes[1]?.data.confirm_hire_access).toBe(true);
});

function workspaceAgent(name: string | null, payer: string) {
  const base = appointment();
  const agent = { ref: "chief", kind: "workspace_agent", id: "agt_00000000000000000000000003", job: "Coordinate the team" };
  return proposal.parse({
    ...base, plan: { ...base.plan, agents: [agent] },
    agents: [{ ...agent, name, payer, appointment: { replaces: "NyxBot" },
      ready: true, assigners: [], existing: empty, added: empty }],
  });
}

it.each([
  ["en", "Workspace agent", "Planner replaces NyxBot as coordinator and can read all work in this workspace.", "Its owner"],
  ["zh-CN", "工作区智能体", "Planner 将接替 NyxBot 担任协调员，并可查看此工作区的所有工作。", "智能体的所有者"],
  ["zh-TW", "工作區代理程式", "Planner 將接替 NyxBot 擔任協調員，並可檢視此工作區的所有工作。", "代理程式的擁有者"],
] as const)("reviews the workspace agent and payer in %s", async (locale, label, replacement, payer) => {
  current = workspaceAgent("Planner", "agent_owner");
  try {
    await appI18n.changeLanguage(locale);
    mount();
    expect(await screen.findByText(replacement)).toBeVisible();
    expect(screen.getByText(text => text.includes(label))).toBeVisible();
    expect(screen.getByText(text => text.includes(payer))).toBeVisible();
    expect(screen.getByText("Coordinate the team")).toBeVisible();
    expect(writes).toHaveLength(0);
  } finally {
    await act(async () => { await appI18n.changeLanguage("en"); });
  }
});

it.each(["agt_00000000000000000000000003", "agt_00000000000000000000000004"])(
  "shows the exact workspace agent ID next to Planner for %s", async agentId => {
    current = workspaceAgent("Planner", "agent_owner");
    current.plan.agents[0]!.id = current.agents[0]!.id = agentId;
    mount();
    expect(await screen.findByRole("heading", { name: /Planner.*Workspace agent/ })).toHaveTextContent(agentId);
  },
);

it.each([
  [{ type: "member", name: "Design lead" }, "Another member (Design lead)", "Its owner"],
  [{ type: "member" }, "Another member", "Its owner"],
  [{ type: "workspace" }, "The workspace", "Workspace owner"],
  [{ type: "you" }, "You", "You"],
] as const)("shows the checked workspace agent owner %j", async (agentOwner, label, payer) => {
  const card = workspaceAgent("Planner", agentOwner.type === "you" ? owner : "agent_owner");
  current = proposal.parse({ ...card, agents: [{ ...card.agents[0], owner: agentOwner }] });
  mount();
  expect(await screen.findByText(/Agent owner ·/)).toHaveTextContent("Agent owner · " + label);
  expect(screen.getByText("Who pays · " + payer)).toBeVisible();
  expect(screen.getByText("The coordinator can give out, move and stop work.")).toBeVisible();
});

it("lets the reviewer decline a stale workspace agent without confirming it", async () => {
  current = workspaceAgent("Planner", "agent_owner");
  current.needs_review = true;
  current.changed_agents = ["chief"];
  current.confirm_team = false;
  const u = mount();
  const decline = await screen.findByRole("button", { name: "Decline" });
  expect(screen.queryByRole("button", { name: /Appoint coordinator|Share and appoint|Create and share/ })).toBeNull();
  await u.click(decline);
  expect(writes).toEqual([{ path: "/" + id + "/stop", data: { version: 1, digest: "server-1" } }]);
});

it.each([
  ["en", "Checking the coordinator appointment…"],
  ["zh-CN", "正在核对协调员任命…"],
  ["zh-TW", "正在核對協調員任命…"],
] as const)("reports the final appointment check in %s", async (locale, title) => {
  current = workspaceAgent("Planner", "agent_owner");
  current.status = "approved";
  current.confirm_team = false;
  current.progress = { status: "running", workspace_id: current.audience.id, start_goal: false, steps: [
    { kind: "workspace_agent", index: 0, status: "done" },
    { kind: "coordinator", index: null, status: "done" },
    { kind: "hire_ready", index: null, status: "running" },
  ] };
  try {
    await appI18n.changeLanguage(locale);
    mount();
    expect(await screen.findByText(title)).toBeVisible();
  } finally {
    await act(async () => { await appI18n.changeLanguage("en"); });
  }
});

it("refreshes an appointment using only the four workspace agent fields", async () => {
  current = workspaceAgent("Planner", "agent_owner");
  current.refresh_required = true;
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Refresh review" }));
  expect(writes[0]?.data.plan).toHaveProperty("agents", [{
    ref: "chief", kind: "workspace_agent", id: "agt_00000000000000000000000003", job: "Coordinate the team",
  }]);
});

it("identifies an unnamed workspace agent without offering or claiming new grants", async () => {
  current = workspaceAgent(null, owner);
  const u = mount();
  const appoint = await screen.findByRole("button", { name: "Appoint coordinator" });
  expect(screen.getByText(/agt_00000000000000000000000003 replaces NyxBot/)).toBeVisible();
  expect(screen.getByText("Who pays · You")).toBeVisible();
  expect(screen.queryByText(/create work|assign work|Existing access|Requested access|Share and appoint|Edit access|Edit instructions/i)).toBeNull();
  await u.click(appoint);
  expect(writes).toEqual([{ path: "/" + id + "/create", data: { version: 1, digest: "server-1", confirm_team: true, confirm_coordinator: true, start_goal: false } }]);
});

function appointment(existing = false) {
  const base = hiring();
  const agent = {
    ref: "chief", access: "owner", job: "Coordinate the team",
    ...(existing ? { kind: "specialist", id: "local-clara" } : { kind: "new_specialist", name: "Clara" }),
  };
  return proposal.parse({
    ...base, prepared_by: undefined, plan: { ...base.plan, coordinator: "chief", agents: [agent] },
    agents: [{ ...base.agents[0], ...agent, id: "id" in agent ? agent.id : null, name: "Clara", department: undefined,
      appointment: { replaces: "NyxBot" },
      sharing: { tools: "read_and_create", description: agent.job, show_model: false, show_skills: false } }],
  });
}

it.each([false, true])("shows the replacement and its authority before appointing a specialist (existing %s)", async existing => {
  current = appointment(existing);
  const u = mount();
  const appoint = await screen.findByRole("button", { name: "Share and appoint" });
  expect(screen.getByText("Clara replaces NyxBot as coordinator and can read all work in this workspace.")).toBeVisible();
  expect(screen.getByText("The coordinator can create work and give it to other agents.")).toBeVisible();
  expect(screen.queryByText("NyxBot can use your account and give work to other agents.")).toBeNull();
  if (existing) expect(screen.queryByRole("button", { name: "Edit access" })).toBeNull();
  expect(writes).toHaveLength(0);
  await u.click(appoint);
  expect(writes).toEqual([{ path: "/" + id + "/create", data: { version: 1, digest: "server-1", confirm_team: true, confirm_coordinator: true, start_goal: false } }]);
});

it("reports the appointment without implying the team can assign work to an owner-only agent", async () => {
  current = appointment(true);
  current.status = "approved";
  current.confirm_team = current.create_ready = false;
  current.progress = { status: "complete", workspace_id: current.audience.id, start_goal: false, steps: [
    { kind: "coordinator", index: null, status: "done" },
    { kind: "hire_ready", index: null, status: "done" },
  ] };
  mount();
  expect(await screen.findByText("Coordinator appointed")).toBeVisible();
  expect(screen.queryByText("You can assign work now.")).toBeNull();
});

it("makes the replacement explicit when the current coordinator cannot be named", async () => {
  current = appointment();
  current.agents[0]!.appointment = { replaces: null, replaces_unnamed: true };
  mount();
  expect(await screen.findByText("Clara replaces the current coordinator and can read all work in this workspace.")).toBeVisible();
  expect(click("Share and appoint")).toBeEnabled();
});

function pausedAppointment() {
  const card = appointment();
  card.status = "approved";
  card.confirm_team = card.create_ready = false;
  card.progress = { status: "paused", workspace_id: card.audience.id, start_goal: false, steps: [
    { kind: "agent", index: 0, status: "done", live_coordinator: true, active_share: { access: "owner", tools: "read_and_create" } },
    { kind: "coordinator", index: null, status: "done" },
    { kind: "hire_ready", index: null, status: "blocked", reason: "changed" },
  ] };
  return card;
}

it("shows the appointment and surviving permissions after a last-step failure and lets the person stop safely", async () => {
  current = pausedAppointment();
  const u = mount();
  expect(await screen.findByText("Clara was appointed coordinator.")).toBeVisible();
  expect(screen.getByText("Clara is still shared.")).toBeVisible();
  expect(screen.getByText(/Workspace tools · Read and create work/)).toBeVisible();
  expect(screen.getByText(/Who can assign work · Only me/)).toBeVisible();
  expect(screen.getByText("Choose another coordinator before removing Clara.")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Remove created specialists" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Continue" })).toBeNull();
  await u.click(click("Stop setup"));
  expect(await screen.findByText("Setup stopped")).toBeVisible();
  expect(screen.getByText("Clara was appointed coordinator.")).toBeVisible();
  expect(screen.getByText("Clara is still shared.")).toBeVisible();
  expect(writes).toEqual([{ path: "/" + id + "/stop", data: { version: 1, digest: "server-1" } }]);
});

it("offers removal only for the other new specialist and refreshes a changed removal list", async () => {
  const other = hiring();
  current = pausedAppointment();
  current.plan.agents.push(other.plan.agents[0]!);
  current.agents.push(other.agents[0]!);
  current.progress!.steps.push({ kind: "agent", index: 1, status: "done", active_share: { tools: "off", access: "workspace" } });
  current.progress!.removal_review = "writer-only";
  const u = mount();
  const warning = await screen.findByText(/Removal deletes these specialists/);
  expect(warning).toHaveTextContent("Writer");
  expect(warning).not.toHaveTextContent("Clara");
  expect(screen.getByText("Writer is still shared.")).toBeVisible();
  expect(click("Stop setup")).toBeEnabled();
  current.progress!.steps[0]!.live_coordinator = false;
  current.progress!.steps[3]!.live_coordinator = true;
  current.progress!.removal_review = "clara-only";
  await u.click(click("Remove created specialists"));
  expect(await screen.findByText(/The team changed/)).toBeVisible();
  expect(screen.getByText("Choose another coordinator before removing Writer.")).toBeVisible();
  expect(screen.getByText(/Removal deletes these specialists/)).toHaveTextContent("Clara");
  expect(writes).toEqual([{ path: "/" + id + "/remove", data: { version: 1, digest: "server-1", removal_review: "writer-only" } }]);
});

it("keeps stop available when the live coordinator cannot be checked", async () => {
  current = pausedAppointment();
  current.progress!.steps[0]!.live_coordinator = undefined;
  current.progress!.coordinator_unavailable = true;
  mount();
  expect(await screen.findByText(/Removal is unavailable/)).toBeVisible();
  expect(click("Stop setup")).toBeEnabled();
  expect(click("Refresh")).toBeEnabled();
  expect(screen.queryByRole("button", { name: "Remove created specialists" })).toBeNull();
});

it("points to Workspace settings when setup stopped during an appointment", async () => {
  current = pausedAppointment();
  current.progress!.status = "running";
  current.progress!.steps[0]!.live_coordinator = undefined;
  current.progress!.steps[1] = { kind: "coordinator", index: null, status: "running" };
  current.progress!.steps[2] = { kind: "hire_ready", index: null, status: "pending" };
  const u = mount();
  const stop = await screen.findByRole("button", { name: "Stop setup" });
  current.progress!.steps[1] = { kind: "coordinator", index: null, status: "blocked", reason: "unknown" };
  await u.click(stop);
  expect(await screen.findByText("The appointment may have succeeded. Check the coordinator in Workspace settings.")).toBeVisible();
  expect(screen.getByRole("link", { name: "Open workspace settings" })).toHaveAttribute("href",
    "/assistant/workspaces?workspace=" + current.audience.id + "&settings=1");
  expect(screen.getByText("Clara is still shared.")).toBeVisible();
  expect(screen.queryByText("Clara was appointed coordinator.")).toBeNull();
  expect(screen.queryByRole("button", { name: "Continue" })).toBeNull();
});

it("directs the owner to choose a coordinator after removing the newly appointed hire", async () => {
  const other = hiring();
  current = pausedAppointment();
  current.plan.agents.push(other.plan.agents[0]!);
  current.agents.push(other.agents[0]!);
  current.progress!.steps[0]!.live_coordinator = undefined;
  current.progress!.steps.push({ kind: "agent", index: 1, status: "done", reason: "removed" });
  current.progress!.status = "stopped";
  current.progress!.coordinator_missing = true;
  mount();
  expect(await screen.findByText("This workspace has no coordinator. Choose one in Workspace settings.")).toBeVisible();
  expect(screen.getByRole("link", { name: "Open workspace settings" })).toHaveAttribute("href",
    "/assistant/workspaces?workspace=" + current.audience.id + "&settings=1");
  expect(screen.getByText(/Specialists removed/)).toHaveTextContent("Writer");
  expect(screen.getByText("Clara was appointed coordinator.")).toBeVisible();
});

it("reports a surviving share separately from a refused appointment on the stopped card", async () => {
  current = pausedAppointment();
  current.progress!.status = "stopped";
  current.progress!.steps[0]!.live_coordinator = undefined;
  current.progress!.steps[1]!.status = "blocked";
  current.progress!.steps[1]!.reason = "access";
  mount();
  expect(await screen.findByText("Clara is still shared.")).toBeVisible();
  expect(screen.getByText(/Workspace tools · Read and create work/)).toBeVisible();
  expect(screen.queryByText("Clara was appointed coordinator.")).toBeNull();
  expect(screen.queryByRole("button", { name: "Stop setup" })).toBeNull();
  expect(screen.queryByText(/appointment may have succeeded/)).toBeNull();
});

it("refuses an incomplete or mismatched appointment review", () => {
  const card = appointment(true);
  const row = card.agents[0]!;
  for (const change of [{ appointment: undefined }, { id: "someone-else" },
    { department: { id: "other", name: "Design" } }, { sharing: { ...row.sharing, tools: "read" } }]) {
    expect(proposal.safeParse({ ...card, agents: [{ ...row, ...change }] }).success).toBe(false);
  }
  expect(proposal.safeParse({ ...card, prepared_by: "Planner" }).success).toBe(false);
});

it("declines without sending any private explanation", async () => {
  current = hiring();
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Decline" }));
  expect(writes).toEqual([{ path: "/" + id + "/stop", data: { version: 1, digest: "server-1" } }]);
});

function pausedHire(review?: string) {
  const card = hiring();
  card.status = "approved";
  card.can_return = true;
  card.confirm_team = false;
  card.progress = { status: "paused", removal_review: review, workspace_id: card.audience.id, start_goal: false, steps: [
    { kind: "agent", index: 0, status: "done" },
    { kind: "department_membership", index: 0, status: "blocked", reason: "access" },
    { kind: "hire_ready", index: null, status: "pending" },
  ] };
  return card;
}

it("hides removal on a department hire until the card supplies a review", async () => {
  current = pausedHire();
  mount();
  expect(await screen.findByText(/Created in your account/)).toBeVisible();
  expect(click("Continue")).toBeEnabled();
  expect(click("Stop setup")).toBeEnabled();
  expect(click("Return to the connected app")).toBeEnabled();
  expect(screen.queryByRole("button", { name: "Remove created specialists" })).toBeNull();
  expect(writes).toHaveLength(0);
});

it("requires a new decision when another tab creates a second department hire", async () => {
  current = pausedHire("writer-only");
  current.plan.agents.push({ ...current.plan.agents[0]!, ref: "editor", name: "Editor" });
  current.agents.push({ ...current.agents[0]!, ref: "editor", name: "Editor" });
  current.progress!.steps.splice(1, 0, { kind: "agent", index: 1, status: "pending" });
  const u = mount();
  const warning = await screen.findByText(/Removal deletes these specialists/);
  expect(warning).toHaveTextContent("Writer");
  expect(warning).not.toHaveTextContent("Editor");

  // The other tab resumes and pauses again at the same version and digest.
  current.progress!.steps[1]!.status = "done";
  current.progress!.removal_review = "both";
  await u.click(click("Remove created specialists"));
  expect(await screen.findByText(/The team changed/)).toBeVisible();
  expect(screen.getByText(/Removal deletes these specialists/)).toHaveTextContent("Writer, Editor");
  expect(writes).toEqual([{ path: "/" + id + "/remove", data: { version: 1, digest: "server-1", removal_review: "writer-only" } }]);
  await u.click(click("Remove created specialists"));
  expect(writes[1]?.data).toEqual({ version: 1, digest: "server-1", removal_review: "both" });
});

it.each(["review-2", undefined])("rereads a rejected reviewed removal without retrying it automatically (review %s)", async review => {
  current = pausedHire("review-1");
  const u = mount();
  const remove = await screen.findByRole("button", { name: "Remove created specialists" });
  failure = 400;
  current.progress!.removal_review = review;
  await u.click(remove);
  expect(await screen.findByText("We couldn’t remove the specialists. Try again in a moment.")).toBeVisible();
  await waitFor(() => expect(reads.filter(path => path === "/" + id)).toHaveLength(2));
  expect(writes).toEqual([{ path: "/" + id + "/remove", data: { version: 1, digest: "server-1", removal_review: "review-1" } }]);
  expect(click("Remove created specialists")).toBeEnabled();
  failure = 0;
  await u.click(click("Remove created specialists"));
  expect(writes).toHaveLength(2);
  expect(writes[1]?.data).toEqual({ version: 1, digest: "server-1", removal_review: review ?? "review-1" });
});

it("protects a department hire who became coordinator after publication", async () => {
  current = hiring();
  current.status = "approved";
  current.confirm_team = false;
  current.plan.agents.push({ ...current.plan.agents[0]!, ref: "editor", name: "Editor" });
  current.agents.push({ ...current.agents[0]!, ref: "editor", name: "Editor" });
  current.progress = { status: "paused", removal_review: "editor-only", workspace_id: current.audience.id, start_goal: false, steps: [
    { kind: "agent", index: 0, status: "done", live_coordinator: true },
    { kind: "agent", index: 1, status: "done" },
    { kind: "hire_ready", index: null, status: "blocked", reason: "access" },
  ] };
  const u = mount();
  const warning = await screen.findByText(/Removal deletes these specialists/);
  expect(warning).toHaveTextContent("Editor");
  expect(warning).not.toHaveTextContent("Writer");
  await u.click(click("Remove created specialists"));
  expect(writes).toEqual([{ path: "/" + id + "/remove", data: { version: 1, digest: "server-1", removal_review: "editor-only" } }]);
});

it("rejects mismatched hire destinations, assignment and tools", () => {
  const card = hiring();
  for (const fields of [{ department_id: "other" }, { access: "owner" }]) {
    expect(proposal.safeParse({ ...card, plan: { ...card.plan, agents: [{ ...card.plan.agents[0], ...fields }] } }).success).toBe(false);
  }
  expect(proposal.safeParse({ ...card, plan: { ...card.plan, name: "Other" } }).success).toBe(false);
  const proposed = hiring("owner", "read");
  proposed.agents[0]!.sharing!.tools = "read_and_create";
  expect(proposal.safeParse(proposed).success).toBe(false);
  expect(() => hiring("owner", "unknown")).toThrow();
});

it("lets only the person choose service operations and department assignment before hiring", async () => {
  current = hiring();
  current.can_choose_department = true;
  const u = mount();
  await u.click(await screen.findByRole("button", { name: "Edit access" }));
  await u.selectOptions(screen.getByRole("combobox", { name: "Who can assign work" }), "department");
  await u.click(await screen.findByText("Additional access"));
  await u.click(screen.getByRole("checkbox", { name: /Read · GET/ }));
  expect(writes).toHaveLength(0);
  await u.click(click("Refresh review"));
  await screen.findByRole("button", { name: "Create and share" });
  expect(writes).toHaveLength(1);
  expect(writes[0]).toMatchObject({
    path: "/" + id + "/edit",
    data: { plan: { workspace_id: current.audience.id, agents: [{
      ref: "writer", department_id: current.agents[0]!.department!.id, access: "department",
      services: [{ id: "docs", endpoint_ids: ["read"] }],
    }] } },
  });
  expect(screen.getByText("Documents")).toBeVisible();
});

it("checks the return address on demand and refuses an unsafe response", async () => {
  current = hiring();
  current.status = "approved";
  current.confirm_team = false;
  current.can_return = true;
  current.progress = { status: "stopped", workspace_id: null, start_goal: false, steps: [] };
  const u = mount();
  const back = await screen.findByRole("button", { name: "Return to the connected app" });
  expect(reads).not.toContain("/" + id + "/return");
  await u.click(back);
  expect(await screen.findByText("The return address is unavailable.")).toBeVisible();
  expect(reads).toContain("/" + id + "/return");
  expect(writes).toHaveLength(0);
});

it("opens large proposals as graphs with connected department boxes and review buttons", async () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {}, removeEventListener() {} }));
  const team = structuredClone(plan);
  team.agents.push({ ...team.agents[2]!, ref: "editor", name: "Editor", job: "Edit" });
  team.departments.push(
    { name: "Design Content", lead: "writer", agents: [] },
    { name: "Publishing", lead: "editor", agents: [] },
  );
  current = fixture(1, team);
  current.confirmed_agents = ["chief"];
  current.agents[3]!.ready = false;
  const u = mount();
  const map = await screen.findByRole("region", { name: "Map" });
  const parent = within(map).getByRole("region", { name: "Design" });
  const child = within(map).getByRole("region", { name: "Design Content" });
  expect(parent).not.toContainElement(child);
  expect(child).toHaveAccessibleDescription("Part of Design");
  expect(child.previousElementSibling).toHaveAttribute("aria-hidden", "true");
  expect(within(map).getByRole("button", { name: /NyxBot.*Coordinator.*Ask every time.*Confirmed/ })).toBeVisible();
  expect(within(map).getByRole("button", { name: /Editor.*Lead/ })).toHaveClass("border-ask!");
  expect(click("Zoom in")).toBeEnabled();

  await u.click(click("Tree view"));
  expect(screen.queryByRole("region", { name: "Map" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Zoom in" })).toBeNull();
  expect(screen.getByRole("region", { name: "Design" })).toContainElement(screen.getByRole("region", { name: "Design Content" }));
  await u.click(click("Graph view"));
  const graph = screen.getByRole("region", { name: "Map" });
  await u.click(within(graph).getByRole("button", { name: /Writer.*Lead/ }));
  expect(await screen.findByRole("dialog", { name: /Writer/ })).toBeVisible();
});

it("steps a long chain of departments in only slightly below four levels", async () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {}, removeEventListener() {} }));
  const team = structuredClone(plan);
  const lead = (i: number) => ({ ...team.agents[2]!, ref: `lead-${i}`, name: `Lead ${i}`, job: "Edit" });
  team.agents.push(...Array.from({ length: 7 }, (_, i) => lead(i)));
  team.departments = Array.from({ length: 7 }, (_, i) => ({ name: `Level ${i}`, lead: `lead-${i}`, agents: i < 6 ? [`lead-${i + 1}`] : [] }));
  current = fixture(1, team);
  mount();
  const map = await screen.findByRole("region", { name: "Map" });
  const steps = [1, 2, 3, 4, 5, 6].map(i => within(map).getByRole("region", { name: `Level ${i}` }).closest("li")!.classList.contains("pl-6"));
  expect(steps).toEqual([true, true, true, true, false, false]);
});

it("shows the phone tree without controls until the card reaches desktop width", async () => {
  const media = Object.assign(new EventTarget(), { matches: false });
  vi.stubGlobal("matchMedia", () => media);
  mount();
  const group = await screen.findByRole("region", { name: "Design" });
  expect(within(group).getByRole("button", { name: /Writer.*Write/ })).toBeVisible();
  expect(screen.queryByRole("region", { name: "Map" })).toBeNull();
  expect(screen.queryByRole("button", { name: /Tree view|Graph view|Zoom in|Collapse all/ })).toBeNull();

  media.matches = true;
  act(() => { media.dispatchEvent(new Event("change")); });
  expect(click("Tree view")).toBeVisible();
  expect(screen.getByRole("region", { name: "Map" })).toBeVisible();
});

it("shows a full 16-department map and 32 roles on the setup card", async () => {
  const large = structuredClone(plan);
  large.agents = [large.agents[0]!, ...Array.from({ length: 31 }, (_, i) => ({
    ref: "r" + i, name: "Agent" + i, job: "Task " + i, kind: "new_specialist" as const,
    services: [], skill_ids: [], machine_ids: [],
  }))];
  large.departments = Array.from({ length: 16 }, (_, i) => ({
    name: "Group " + i, lead: "r" + i,
    agents: i < 4 ? [4, 5, 6].map(j => "r" + (3 * i + j)) : ["r" + (i + 12)],
  }));
  current = fixture(1, large);
  mount();
  expect(await screen.findByText("Studio")).toBeVisible();
  for (const d of large.departments) expect(screen.getAllByText(d.name).length).toBeGreaterThan(0);
  for (let i = 0; i < 31; i++) expect(screen.getAllByTitle("Task " + i).length).toBeGreaterThan(0);
  large.departments.push({ name: "Extra", lead: "r30", agents: [] });
  expect(proposal.safeParse({ ...current, plan: large }).success).toBe(false);
});

function longWriterTemplate(input: Plan) {
  allowTemplates();
  const original = "文".repeat(8001);
  current.template = {
    coordinating: [], purpose: "Publishing",
    plan: { name: "Studio", key_prefix: "ST", coordinator: "chief", departments: input.departments,
      agents: input.agents.map(a => ({ ref: a.ref, title: a.ref, job: a.job, instructions: a.ref === "writer" ? original : "",
        kind: a.kind === "nyxbot" ? "nyxbot" : a.kind === "connected" && a.ref !== "writer" ? "connected" : "specialist", needs: [], skills: [] })) },
  };
  return original;
}

it("offers the full skipped template instructions again when editing a filled draft", async () => {
  const original = longWriterTemplate(plan);
  current.agents[2]!.instructions_too_long = true;
  const u = mount();
  await u.click(await screen.findByRole("button", { name: /Writer.*Write/ }));
  expect(within(screen.getByRole("dialog")).getByText(/Template instructions are too long/)).toBeVisible();
  await u.click(click("Edit"));
  expect(await screen.findByLabelText("Private instructions for this workspace")).toHaveValue(original);
});

it("previews saved skills in role order when filling the last vacancy first", async () => {
  allowTemplates();
  const input = structuredClone(plan);
  input.agents = [plan.agents[0]!, ...["lead", "writer"].map(ref => ({
    ref, kind: "connected" as const, job: "Review " + ref, services: [], skill_ids: [], machine_ids: [],
  }))];
  current = fixture(1, input);
  current.open_roles = current.agents.slice(1).map(a => {
    a.open = true;
    a.ready = false;
    a.role_skills = Array.from({ length: 9 }, (_, i) => ({
      name: "Editing " + i, id: "edit-" + i, version: "1.0", state: "not_selected",
    }));
    return { ref: a.ref, title: a.ref, job: a.job, name: a.ref, needs: [],
      departments: [], coordinator: false, needs_computer: false, can_create_specialist: true };
  });
  const u = mount();
  await u.click((await screen.findAllByRole("button", { name: "Fill role" }))[1]!);
  await u.selectOptions(await screen.findByLabelText("Replace agent"), "new");
  await u.click(screen.getByRole("button", { name: /lead · Open role/ }));
  await u.selectOptions(screen.getByLabelText("Replace agent"), "new");
  await u.click(screen.getByText("Additional access"));
  expect(screen.getByLabelText(/Editing 8/)).toBeChecked();
  await u.click(click("Save new draft"));
  await waitFor(() => expect(writes[0]?.data).toHaveProperty("plan.agents[1].skill_ids", []));
  expect(writes[0]?.data).toHaveProperty("plan.agents[2].skill_ids", []);
});

it("keeps open roles optional and offers specialists only for roles without a computer", async () => {
  const input = structuredClone(plan);
  input.agents = [plan.agents[0]!, ...["lead", "writer"].map(ref => ({
    ref, kind: "connected" as const, job: "Review " + ref, services: [], skill_ids: [], machine_ids: [],
  }))];
  current = fixture(1, input);
  current.confirmed_agents = ["chief"];
  current.create_ready = current.can_approve = true;
  current.open_roles = current.agents.slice(1).map((a, i) => {
    a.ready = false;
    a.open = true;
    return { ref: a.ref, title: i ? "Writer" : "Art lead", job: a.job, needs: ["Checks proofs"], name: "June",
      departments: [{ name: "Design", lead: !i }], coordinator: false, needs_computer: !i, can_create_specialist: !!i };
  });
  const original = longWriterTemplate(input);
  current.agents[2]!.role_skills = [
    { name: "Editing", id: "edit", version: "1.0", state: "not_selected" },
    { name: "Proofreading", id: "proof", version: "2.0", state: "suggested" },
  ];
  const u = mount();
  expect(await screen.findByText("Open roles")).toBeVisible();
  expect(click("Review approval")).toBeEnabled();
  expect(screen.getByText(/Design · Checks proofs · Needs a computer/)).toBeVisible();
  await u.click(screen.getAllByRole("button", { name: "Fill role" })[0]!);
  const replace = await screen.findByLabelText("Replace agent");
  expect(within(replace).queryByText("New specialist")).toBeNull();
  expect(within(replace).getByText("Agent on your computer")).toBeInTheDocument();
  await u.type(screen.getByLabelText("Agent job"), " work");
  expect(screen.getByRole("button", { name: "Save new draft" })).toBeEnabled();
  await u.click(screen.getByRole("button", { name: /Writer · Open role/ }));
  await u.selectOptions(screen.getByLabelText("Replace agent"), "new");
  expect(screen.getByLabelText("Agent handle")).toHaveValue("June");
  await u.click(screen.getByText("Additional access"));
  expect(screen.getByLabelText(/Editing/)).toBeChecked();
  await u.click(screen.getByLabelText(/Proofreading/));
  const field = screen.getByLabelText("Private instructions for this workspace");
  expect(field).toHaveValue(original);
  expect(screen.getByRole("alert")).toHaveTextContent("Template instructions are too long");
  await u.clear(field);
  expect(field).toHaveValue("");
  await u.type(field, "Check the copy");
  expect(screen.queryByRole("alert")).toBeNull();
  await u.click(click("Save new draft"));
  await waitFor(() => expect(writes[0]?.data).toHaveProperty("plan.agents[2].instructions", "Check the copy"));
  expect(writes[0]?.data).toHaveProperty("plan.agents[2].skill_ids", ["edit", "proof"]);
});

it("reviews every template finding on the private card and cannot retain credentials", async () => {
  const button = "template-" + id;
  let full = true;
  useAuthStore.setState({ user: { ...user(), capabilities: { ...user().capabilities!,
    enabled_features: [...flags, "assistant:workspace-templates", "assistant:guild"] } } });
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (endpoint.startsWith(base + "?")) return Response.json({ proposals: [], template_button: button });
    const data = JSON.parse(String(init.body));
    writes.push({ path: endpoint, data });
    if (data.action === "decide") return full
      ? Response.json({ error: "invalid", path: "template_id", reason: "template_limit" }, { status: 400 })
      : Response.json({ template_id: id });
    return Response.json({
      decision: "save", digest: "reviewed", requires_confirmation: true,
      skill_publishers: { edit: { kind: "organization", label: "Editing studio" } },
      content: {
        plan: { name: "Design", key_prefix: "DES", coordinator: "chief", departments: [],
          agents: [{ ref: "chief", title: "Director", kind: "nyxbot", job: "Plan", instructions: "Removed", needs: [],
            skills: ["Editing"], skill_refs: [{ name: "Editing", id: "edit", version: "1.0" }] }] },
        purpose: "Ask a@example.org and b@example.org", coordinating: ["Review work"], daily_starts: "unlimited",
      },
      findings: [
        { path: "content.purpose", kind: "identifier", text: "a@example.org", start: 4, end: 17, choices: ["remove", "keep"] },
        { path: "content.purpose", kind: "identifier", text: "b@example.org", start: 22, end: 35, choices: ["remove", "keep"] },
        { path: "content.plan.agents[0].instructions", kind: "credential", action: "remove" },
      ],
    });
  };
  const u = mount();
  const save = await screen.findByRole("button", { name: "Save template" });
  expect(save).toBeDisabled();
  expect(screen.getByText(/Editing studio/)).toBeVisible();
  expect(screen.getAllByRole("radio")).toHaveLength(4);
  expect(screen.getByText(/Credential removed/)).toBeVisible();
  await u.click(screen.getAllByRole("radio", { name: "Remove" })[0]!);
  expect(save).toBeDisabled();
  await u.click(screen.getAllByRole("radio", { name: "Keep" })[1]!);
  await u.click(save);
  expect(await screen.findByText("You already have 100 templates. Delete one first.")).toBeVisible();
  full = false;
  writes.splice(1);
  await u.click(save);
  expect(await screen.findByText("Template saved")).toBeVisible();
  expect(writes.map(w => w.data)).toEqual([
    { action: "review", button_id: button, conversation_id: conversation },
    { action: "decide", button_id: button, conversation_id: conversation, digest: "reviewed", confirm: true, remove: [0], keep: [1] },
  ]);
});

it("keeps the template rules available on a filled draft and hides it when access changes", async () => {
  useAuthStore.setState({ user: { ...user(), capabilities: { ...user().capabilities!,
    enabled_features: [...flags, "assistant:workspace-templates", "assistant:guild"] } } });
  current.template = {
    coordinating: ["Review the outcome"], purpose: "Build a team",
    plan: {
      name: "Studio", key_prefix: "ST", coordinator: "chief", departments: plan.departments,
      agents: plan.agents.map(a => ({ ref: a.ref, title: a.ref, job: a.job, instructions: "Report progress",
        kind: a.kind === "nyxbot" ? "nyxbot" : "specialist", needs: [], skills: [] })),
    },
  };
  const u = mount();
  await u.click(await screen.findByText("Review template"));
  expect(screen.getByText("Review the outcome")).toBeVisible();
  expect(screen.getAllByText("Report progress")).toHaveLength(3);
  act(() => useAuthStore.setState({ user: { ...user(), capabilities: { ...user().capabilities!, enabled_features: flags } } }));
  expect(screen.queryByText("Review template")).toBeNull();
  expect(screen.queryByText("Review the outcome")).toBeNull();
});

const template = {
  template_id: id, version: 2, computers: 1,
  content: {
    plan: { name: "Studio", key_prefix: "ST", coordinator: "chief",
      departments: [{ name: "Editorial", lead: "writer", agents: [] }],
      agents: [
        { ref: "chief", kind: "nyxbot", title: "Director", job: "Plan", instructions: "", needs: [], skills: [] },
        { ref: "writer", kind: "connected", title: "Writer", job: "Write", instructions: "", needs: [], skills: [] },
      ] },
    purpose: "Prepare a report", coordinating: ["Review work"],
  },
};

function allowTemplates() {
  useAuthStore.setState({ user: { ...user(), capabilities: { ...user().capabilities!,
    enabled_features: [...flags, "assistant:workspace-templates", "assistant:guild"] } } });
}

it.each(["link", "renew", "stop", "organization"])("confirms template %s only on the private card", async operation => {
  allowTemplates();
  const button = "template-" + id;
  const secret = "a1".repeat(32);
  const creates = operation === "link" || operation === "renew";
  const change = { template_id: id, version: 2, operation, organization_id: operation === "organization" ? "org" : null };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (endpoint.startsWith(base + "?")) return Response.json({ proposals: [], template_button: button });
    const data = JSON.parse(String(init.body));
    writes.push({ path: endpoint, data });
    if (data.action === "decide") return Response.json({ updated: true, secret: creates ? secret : null });
    return Response.json({ decision: "share", change, organization: change.organization_id ? "Studio org" : null,
      content: template.content, digest: "review" });
  };
  const u = mount();
  const label = operation === "link" ? "Create link" : operation === "renew" ? "Renew link"
    : operation === "stop" ? "Stop sharing" : "Share with organization";
  const confirm = await screen.findByRole("button", { name: label });
  expect(screen.getByText("Prepare a report")).toBeVisible();
  expect(screen.getByText(operation === "organization" ? "Studio org" : "Anyone with the link")).toBeVisible();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(writes.map(w => w.data.action)).toEqual(["review"]);
  await u.click(confirm);
  if (creates) {
    const link = await screen.findByRole("textbox");
    expect(link).toHaveValue(window.location.origin + "/assistant/workspaces#workspace-template=" + secret);
    expect(JSON.stringify(client.getQueryCache().getAll().map(q => q.state))).not.toContain(secret);
    expect(JSON.stringify(client.getMutationCache().getAll().map(m => m.state))).not.toContain(secret);
    act(() => useAuthStore.setState({ user: { ...user(), capabilities: { ...user().capabilities!, enabled_features: flags } } }));
    expect(screen.queryByRole("textbox")).toBeNull();
  } else {
    expect(await screen.findByText(operation === "stop" ? "Sharing stopped" : "Template shared")).toBeVisible();
  }
  expect(writes.map(w => w.data)).toEqual([
    { action: "review", button_id: button, conversation_id: conversation },
    { action: "decide", button_id: button, conversation_id: conversation, digest: "review", confirm: true, keep: [], remove: [] },
  ]);
});

function library(workspace?: string) {
  const actor = userEvent.setup();
  render(<QueryClientProvider client={client}>
    <WorkspaceTemplates session={{ user: owner, revision: getAssistantIdentityRevision() }} workspace={workspace} />
  </QueryClientProvider>);
  return actor;
}

it("lists received designs, previews before use and opens the returned private chat", async () => {
  const received = { ...template, shared_by: "Rae" };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const data = JSON.parse(String(init.body));
    writes.push({ path: endpoint, data });
    if (data.action === "gallery") return Response.json({ templates: data.section === "shared" ? [received] : [] });
    return Response.json(data.action === "use" ? { conversation_id: conversation } : received);
  };
  const u = library();
  expect(screen.queryByText("Start from a template")).toBeNull();
  act(allowTemplates);
  await u.click(click("Start from a template"));
  expect(click("My organizations")).toBeVisible();
  expect(click("Built in")).toBeVisible();
  await u.click(click("Shared with me"));
  await u.click(await screen.findByRole("button", { name: "Preview" }));
  const use = await screen.findByRole("button", { name: "Use" });
  expect(screen.getByText("Shared by Rae")).toBeVisible();
  expect(screen.getByText("Departments 1 · Roles 2 · Need a computer 1")).toBeVisible();
  expect(click("Save a copy")).toBeVisible();
  expect(screen.queryByText("Share template")).toBeNull();
  expect(writes.at(-1)?.data).toEqual({ action: "read", template_id: id, version: 2 });
  await u.click(use);
  await waitFor(() => expect(navigate).toHaveBeenCalledWith({ to: "/assistant", search: { c: conversation, from: "workspaces" } }));
  expect(writes.at(-1)?.data).toEqual({ action: "use", template_id: id, version: 2 });
});

it("reviews findings before saving from settings and sends each choice to the server", async () => {
  allowTemplates();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const data = JSON.parse(String(init.body));
    writes.push({ path: endpoint, data });
    return Response.json(data.action === "save" ? template : { decision: "save", content: template.content,
      digest: "review", findings: [
        { kind: "identifier", text: "person@example.org", path: "content.purpose" },
        { kind: "credential", path: "content.plan.agents[0].job" },
      ] });
  };
  const u = library("workspace");
  await u.click(click("Save as template"));
  const save = await screen.findByRole("button", { name: "Save template" });
  expect(save).toBeDisabled();
  expect(screen.getByText(/Credential removed/)).toBeVisible();
  await u.click(screen.getByRole("radio", { name: "Remove" }));
  await u.click(save);
  expect(await screen.findByText("Template saved")).toBeVisible();
  expect(writes.map(w => w.data)).toEqual([
    { action: "preview", workspace_id: "workspace" },
    { action: "save", workspace_id: "workspace", content: template.content, digest: "review", confirm: true, keep: [], remove: [0] },
  ]);
});

it("edits roles and departments in the setup editor without selecting an agent or access", async () => {
  allowTemplates();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const data = JSON.parse(String(init.body));
    writes.push({ path: endpoint, data });
    if (data.action === "gallery") return Response.json({ templates: [template] });
    if (data.action === "preview") return Response.json({ decision: "save", digest: "edit", content: data.content, shared: true, findings: [] });
    return Response.json(template);
  };
  const u = library();
  await u.click(click("Start from a template"));
  await u.click(await screen.findByRole("button", { name: "Preview" }));
  await u.click(await screen.findByRole("button", { name: "Edit template" }));
  expect(screen.queryByLabelText("Replace agent")).toBeNull();
  await u.type(screen.getByLabelText("Department name"), " group");
  await u.type(screen.getByLabelText("Role title"), " general");
  await u.click(click("Review template"));
  expect(await screen.findByText("People with access will see the updated template.")).toBeVisible();
  await u.click(click("Save template"));
  expect(await screen.findByText("Template saved")).toBeVisible();
  const content = structuredClone(template.content);
  content.plan.departments[0]!.name = "Editorial group";
  content.plan.agents[0]!.title = "Director general";
  expect(writes.at(-1)?.data).toEqual({ action: "save", template_id: id, version: 2, digest: "edit",
    content, confirm: true, keep: [], remove: [] });
});

it("keeps only the identities of unchanged template skill names", async () => {
  allowTemplates();
  const existing = { name: "Editing", id, version: "1.1" };
  const source = structuredClone(template);
  Object.assign(source.content.plan.agents[0]!, {
    skills: ["Editing", "Publishing"],
    skill_refs: [existing, { name: "Publishing", id: "10000000-0000-4000-8000-000000000002", version: "2.0" }],
  });
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const data = JSON.parse(String(init.body));
    writes.push({ path: endpoint, data });
    if (data.action === "gallery") return Response.json({ templates: [source] });
    if (data.action === "preview") return Response.json({ decision: "save", digest: "edit", content: data.content, findings: [] });
    return Response.json(source);
  };
  const u = library();
  await u.click(click("Start from a template"));
  await u.click(await screen.findByRole("button", { name: "Preview" }));
  await u.click(await screen.findByRole("button", { name: "Edit template" }));
  const second = screen.getByLabelText("Public skill names 2");
  await u.clear(second);
  await u.type(second, "Proofreading");
  await u.click(click("Review template"));
  await screen.findByRole("button", { name: "Save template" });
  expect(writes.at(-1)?.data.content).toMatchObject({
    plan: { agents: [{ skills: ["Editing", "Proofreading"], skill_refs: [existing] }, {}] },
  });
});

it("reviews organization sharing and link renewal from an owner's gallery", async () => {
  allowTemplates();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const data = JSON.parse(String(init.body));
    writes.push({ path: endpoint, data });
    if (data.action === "gallery") return Response.json({ templates: [template] });
    if (data.action === "sharing") return Response.json({
      link: true, organizations: [{ id: "org", name: "Studio org", shared: false }],
    });
    if (data.action === "share") return Response.json(data.confirm ? { updated: true, secret: null } :
      { decision: "share", change: data.change, organization: data.change.organization_id ? "Studio org" : null,
        digest: "review", content: template.content });
    return Response.json(template);
  };
  const u = library();
  await u.click(click("Start from a template"));
  await u.click(await screen.findByRole("button", { name: "Preview" }));
  await u.click(await screen.findByRole("button", { name: "Share template" }));
  await u.click(await screen.findByRole("button", { name: "Renew link" }));
  expect(await screen.findByText("The old link will stop working.")).toBeVisible();
  expect(screen.queryByRole("textbox")).toBeNull();
  await u.click(click("Back"));
  await u.click(await screen.findByRole("button", { name: "Share with organization" }));
  expect(await screen.findByText(/They get no workspace access/)).toBeVisible();
  await u.click(click("Share with organization"));
  expect(await screen.findByText("Template shared")).toBeVisible();
  expect(writes.filter(w => w.data.confirm).map(w => w.data)).toEqual([{
    action: "share", change: { template_id: id, version: 2, operation: "organization", organization_id: "org" },
    digest: "review", confirm: true,
  }]);
});
