import { useWorkflows } from "@/hooks/use-workflows";
import { workflowExamples } from "@/test/fixtures/workflows";
import { reviewedHarness } from "@/test/fixtures/workflow-library";
import { useAssistantDraftStore } from "@/stores/assistant-draft-store";
import { workspaceDraftKey } from "@/lib/assistant/search";
import { NyxAgentAcknowledgementCard } from "@/components/assistant/nyxagent-acknowledgement-card";
import { CardLanguageContext } from "@/components/assistant/card-language";
import { passReason } from "@/lib/assistant/workspace-question";
import { RoleDecision } from "@/components/assistant/workspace-roles";
import { LeaveDecision } from "@/components/assistant/workspace-leave";
import { appI18n } from "@/i18n";
import { counter, id, page, position as streamPosition } from "@/schemas/assistant_workspaces";
import cmaCost from "@/schemas/fixtures/workspace-cma-cost.json";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeAll, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { z } from "zod";
import type { ReactNode } from "react";
import { CmaSseDecoder } from "@/lib/assistant/cma-session-events";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { useAuthStore } from "@/stores/auth-store";
import { captureTemplateLink, clearTemplateLink, templateLink } from "@/lib/workspace-template-link";
import { captureWorkspaceInvite, clearWorkspaceInvite, workspaceLink } from "@/lib/workspace-invite";
import { WorkspaceAgentPage, WorkspaceSharePage, WorkspacesPage } from "./assistant_workspaces";

const navigate = vi.hoisted(() => vi.fn());
const location = vi.hoisted(() => ({ workspace: "", item: "" } as { ask?: string; comment?: string; recurring?: string; agent?: string; tab?: string; client_id?: string; return_to?: string; workspace?: string; item?: string; map?: "team" | "work"; tree?: true; activity?: 1; workflows?: 1; run?: string; contract?: string; version?: number; assign?: string; board?: 1; settings?: 1 }));
vi.mock("@tanstack/react-router", async (load) => ({
  ...await load<typeof import("@tanstack/react-router")>(),
  useSearch: () => location,
  useNavigate: () => navigate,
  Link: ({ children, to, search, "aria-label": label }: { children: ReactNode; to: string; search?: Record<string, string>; "aria-label"?: string }) =>
    <a aria-label={label} href={to + "?" + new URLSearchParams(search)}>{children}</a>,
}));

vi.mock("@/components/assistant/nyxbot-agent-details", () => ({
  AgentDetailsSheet: ({ open, agents, tab, onOpenChange }: { open: boolean; agents: { name: string }[]; tab: string; onOpenChange: (open: boolean) => void }) =>
    open ? <div role="dialog">{agents[0]?.name} · {tab}<button onClick={() => onOpenChange(false)}>Close</button></div> : null,
}));

const workspace = "wsp_00000000000000000000000000";
const item = "wrk_00000000000000000000000000";
const position = "0000000000000000001";
const next = "0000000000000000002";
const place = { id: workspace, name: "Release team", state: "active", role: "member", entered: false, revision: 5, organization_access: "members", owner: { type: "organization", id: "org" } };
const agent = { id: "agt_00000000000000000000000000", name: "Editor", state: "active", enabled: true,
  may_start: { allowed: true, obstacles: [] },
  owner: { type: "workspace" }, runtime_id: "rtm_00000000000000000000000000" };
const entry = { id: item, title: "Prepare notes", key: "PR-42", goal: "<img src='https://example.invalid/test'>", status: "queued",
  holds: [], blocked_by: [], acceptance_criteria: [] };
const client = new QueryClient();
const seen: string[] = [];
const keys: string[] = [];
let role: string;
const member = "mem_00000000000000000000000000";
const pixel = { ...agent, name: "Pixel", id: agent.id.slice(0, -1) + "3" };
const lead = { type: "agent", id: pixel.id };
const person = { type: "member", id: member };
const editor = { type: "agent", id: agent.id };
const department = {
  id: "dep_00000000000000000000000000", name: "Editorial", description: "<img src='https://example.invalid/art'>",
  revision: 7, state: "active", routing: "leader", leader: lead, members: [lead, editor],
};
const second = { ...department, name: "Design", id: department.id.slice(0, -1) + "1", routing: "open" };
const archived = { ...department, name: "Archives", id: department.id.slice(0, -1) + "2", state: "archived" };
let departments: (typeof department)[];
let status: string;
let pausedRun: string | undefined;
let actions: unknown[];
let recipient: string;
let askKind: string;
let questionFields: Record<string, unknown>;
let askState: string;
let planning: Record<string, unknown>;
let options: string[];
let worker: boolean;
const link = { id: "inv_00000000000000000000000000", role: "member", expires_at: "2026-12-30T00:00:00Z" };
const secret = "b".repeat(43);
let refusal: string;
let response: number;
let failing: Partial<Record<string, number>>;
let effect: string | undefined;
let delivery: "none" | "told" | "not_told" | "cannot_hear";
let stream: ReadableStreamDefaultController<Uint8Array>;
let signal: AbortSignal | null | undefined;

function login(id: string, enabled = true, chat = false) {
  useAuthStore.setState({ user: {
    id, display_name: "Example", email: "reader@example.com", avatar_url: null,
    email_verified: true, mfa_enabled: false, is_admin: false, is_active: true,
    created_at: "2026-01-01T00:00:00Z",
    capabilities: { billing_available: false, enabled_features: enabled ? ["assistant:workspaces", ...(chat ? ["assistant:nyxagent-engine"] : [])] : [] },
  } });
}

function show() {
  return render(<QueryClientProvider client={client}><WorkspacesPage /></QueryClientProvider>);
}

function event(name: string, data = "none") {
  stream.enqueue(new TextEncoder().encode(`event: ${name}\ndata: ${data}\n\n`));
}

// The page loads these on demand. Loading them here keeps that time out of the
// first test that opens each one.
beforeAll(() => Promise.all([
  import("@/components/assistant/workspace-activity"),
  import("@/components/assistant/workspace-map"),
  import("@/components/assistant/workspace-agent-settings"),
]), 30_000);

vi.mock("@/hooks/use-public-config", () => ({
  usePublicConfig: () => ({ data: { workspace_erasure_enabled: true } }),
}));

beforeEach(() => {
  location.workspace = workspace;
  delete location.item;
  delete location.ask;
  delete location.comment;
  delete location.recurring;
  delete location.agent;
  delete location.tab;
  delete location.client_id;
  delete location.return_to;
  delete location.map;
  delete location.tree;
  delete location.activity;
  delete location.board;
  delete location.settings;
  delete location.contract;
  delete location.version;
  delete location.assign;
  delete location.workflows;
  delete location.run;
  login("first");
  seen.length = 0;
  keys.length = 0;
  departments = [];
  role = "member";
  status = "queued";
  pausedRun = undefined;
  recipient = member;
  questionFields = {};
  askKind = "review";
  askState = "open";
  worker = false;
  planning = {};
  options = [];
  actions = [];
  response = 200;
  failing = {};
  delivery = "none";
  effect = undefined;
  refusal = "already_answered";
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    seen.push(endpoint);
    if (endpoint.includes("/events?")) {
      signal = init.signal;
      return new Response(new ReadableStream({ start(controller) { stream = controller; event("live"); } }),
        { headers: { "content-type": "text/event-stream" } });
    }
    if (worker && endpoint.endsWith("/agents?include_destroyed=false")) {
      const local = {kind:"specialist",status:"idle",created_at:"2026-10-26T00:00:00Z",last_active_at:"2026-10-26T00:00:00Z"};
      return Response.json({ limits:{skip_destructive_confirmation:false,max_live_subagents:5,max_concurrent_subagent_turns:3,max_live_subagents_limit:10,max_concurrent_subagent_turns_limit:5}, agents:[
        {...local,id:"own",name:"Writer",owner_id:"first"},
        {...local,id:"org",name:"Company",owner_kind:"org"},
        {...local,id:"theirs",name:"Borrowed",share_role:"user"},
        {...local,id:"gone",name:"Gone",status:"destroyed"},
      ] });
    }
    if (worker && endpoint.endsWith("/agents/own/guild")) {
      return Response.json({enabled:false,workspace_id:null,tools:"off",status:"archived"});
    }
    if (init.method === "POST") {
      const sent = JSON.parse(String(init.body));
      keys.push(sent.key);
      actions.push(sent.action);
      if (sent.action.kind === "edit_work" && response === 0) throw new TypeError("Lost reply");
      if (sent.action.kind === "edit_work") {
        if (response !== 200) return Response.json({ error: refusal }, { status: response });
        return Response.json(delivery === "cannot_hear"
          ? { ok: true, agent: "not_told", reason: "cannot_hear" } : { ok: true, agent: delivery, effect });
      }
      if (sent.action.kind === "set_review" || (sent.action.kind === "copy" && response !== 200))
        return Response.json(response === 200 ? { ok: true } : { error: refusal }, { status: response });
      if (sent.action.kind === "create" && response === 0) throw new TypeError("Lost reply");
      if (sent.action.kind === "recurring") return Response.json(response === 200 ?
        sent.action.command?.action === "delete" ? { deleted: true } : { id: schedule.id, enabled: true, revision: 4 } : { error: refusal }, { status: response });
      if (["archive", "restore", "leave", "change_role", "remove_agent", "restore_agent"].includes(sent.action.kind) && response === 200) return Response.json({ ok: true });
      if (sent.action.kind === "switch_agent" && response === 200) {
        return Response.json({ ...agent, revision: sent.action.revision + 1, enabled: sent.action.enabled });
      }
      if (sent.action.kind === "continue_now" && response === 200) {
        return Response.json({ ok: true, item: { ...entry, id: sent.action.item, revision: sent.action.revision + 1,
          originator: member, holds: ["capacity"], can_continue_now: false } });
      }
      if (sent.action.kind === "preview_invitation") return Response.json({ ...link, workspace_name: "Team North" });
      if (response !== 200 && ["create_invitation", "accept_invitation"].includes(sent.action.kind))
        return Response.json({ error: refusal }, { status: response });
      if (sent.action.kind === "create_invitation") return Response.json({ token: secret, invitation: link });
      if (["accept_invitation","revoke_invitation"].includes(sent.action.kind)) return Response.json({ok:true});
      return Response.json([409,403].includes(response) ? { error: refusal } :
        { id: sent.action.kind === "new_workspace" ? workspace : item }, { status: response });
    }
    const view = new URL(endpoint, "http://localhost").searchParams.get("view");
    if (view === "mine") return Response.json({
      workspaces: [{ ...place, name: useAuthStore.getState().user?.id, role }],
      can_create_for: [{ id: "org", name: "North" }], organizations: { org: "North" },
    });
    if (view === "period_use") return Response.json({ used_up: false, limits: [] });
    if (view && failing[view] === 0) throw new TypeError("Connection lost");
    if (view && failing[view]) return Response.json({ error: "unavailable" }, { status: failing[view] });
    if (view === "departments") return Response.json({ items: departments });
    if (view === "members") return Response.json({ items: [
      { id: member, display_name: "Taylor", active: true },
      { id: member.slice(0, -1) + "1", display_name: "Former", active: false },
    ] });
    if (view === "identity") return Response.json(member);
    if (view === "work_stats") return Response.json({ status: "ok", items: [], next_cursor: null });
    if (view === "invitations") return Response.json({items:[link]});
    if (view === "connections" && worker) return Response.json({items:[{runtime_id:agent.runtime_id, delivery_state:"healthy", scopes:["work_create","work_perform","agents_manage"]}]});
    if (view === "workspace") return Response.json({...place,coordinator: agent.id,nyxid_runtime:agent.runtime_id,spend_unit:"credit"});
    if (view === "recurring") return Response.json(location.recurring
      ? { review: "bound", change: { ...schedule, action: "create", target_name: "Editor", member, owner_type: "organization",
        workspace, workspace_name: place.name }, expires_at: "2030-01-01T00:00:00Z" }
      : { items: [schedule, { ...schedule, id: schedule.id.slice(0, -1) + "2", enabled: false, name: "Paused triage",
        originator: member.slice(0, -1) + "1", switched_off: { reason: "admin", by: person, at: "2026-12-26T14:00:00Z" } }] });

    if (view === "item") return Response.json({ ...entry, status, resume_run: pausedRun,
      waiting_for: pausedRun ? { type: "authorization", reason: "Work was interrupted" } : undefined, ...planning });
    if (view === "questions" && location.ask && !endpoint.includes("ask=")) {
      return Response.json({ items: [], next_cursor: "next" });
    }
    if (view === "questions") return Response.json({ items: [{
      id: "ask_00000000000000000000000000", state: askState, from: agent.owner, to: { type: "member", id: recipient },
      body: { kind: askKind, options, text: askKind === "question" ? "Ready?" : undefined, ...questionFields },
    }] });
    return Response.json({ items: view === "work" ? [entry] : view === "agents" ? [agent, pixel] : [], as_of: position });
  };
});

afterEach(() => {
  cleanup();
  client.clear();
  navigate.mockClear();
  useAssistantDraftStore.getState().clear();
  sessionStorage.removeItem("nyxid:pending-work:v1");
  clearWorkspaceInvite();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.setState({ user: null });
});

it("keeps the workspace tabs and work details equally wide and the directory narrow", () => {
  const wide = "max-w-[104rem]";
  const narrow = "max-w-5xl";
  for (const [search, width] of [
    [{ workspace }, wide],
    [{ workspace, board: 1 }, wide],
    [{ workspace, activity: 1 }, wide],
    [{ workspace, map: "team" }, wide],
    [{ workspace, map: "work", item }, wide],
    [{ workspace, item }, wide],
    [{ workspace, board: 1, item }, wide],
    [{}, narrow],
  ] as const) {
    Object.assign(location, { workspace: undefined, board: undefined, activity: undefined, map: undefined, item: undefined }, search);
    const { container, unmount } = show();
    expect.soft(container.querySelector(".mx-auto.w-full"), JSON.stringify(search)).toHaveClass(width);
    unmount();
  }
});

const schedule = {
  id: "trg_00000000000000000000000001", revision: 3, name: "Daily triage", originator: member, enabled: true,
  title: "Check issues", goal: "Pick unclaimed issues", assignee: editor, cron: "30 2 * * *", time_zone: "America/New_York",
  missed: "skip", overlap: "skip", next_fire_at: "2027-03-14T07:00:00Z",
  last: { id: item, key: "PR-42", status: "completed", summary: "Reviewed three issues" },
};

const github = {
  repository: "octo/site", label: "agent", authors: ["owner"], others: "list",
  events: ["issue_opened", "issue_reopened", "issue_labeled"],
};

function enableIssues() {
  const account = useAuthStore.getState().user!;
  useAuthStore.setState({ user: { ...account, capabilities: {
    billing_available: false, enabled_features: ["assistant:workspaces", "assistant:guild"],
  } } });
  mapResponses(view => {
    if (view === "github_connections") return { items: [{ connection: "bound-personal", name: "Personal GitHub" }] };
    if (view === "github_issues") return { items: [{ ...schedule, github, name: "Website",
      last: { ...schedule.last, issue: 23, status: "backlog", outcome: "waiting" } }] };
    if (view === "recurring" && location.recurring) return { review: "bound", change: {
      github, name: "Website", title: "Triage", goal: "Evaluate", member, action: "create",
      workspace, workspace_name: place.name, target_name: agent.name, assignee: editor,
    }, expires_at: "2030-01-01T00:00:00Z" };
  });
}

it("shows the last GitHub issue and creates a label rule for a department in one click", async () => {
  departments = [department];
  enableIssues();
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Recurring work" }));
  expect(await screen.findByText("octo/site")).toBeVisible();
  expect(screen.getByRole("link", { name: /Last issue #23.*Waiting for a person/ })).toBeVisible();
  expect(actions).toHaveLength(0);
  await user.click(screen.getByRole("button", { name: "Set up GitHub issues" }));
  const dialog = within(await screen.findByRole("dialog"));
  await dialog.findByText("Personal GitHub");
  await user.type(dialog.getByLabelText("GitHub repository"), "org/another");
  await user.type(dialog.getByLabelText("Required label (optional)"), "agent");
  await user.selectOptions(dialog.getByLabelText("Who gets the work?"), department.id);
  await user.type(dialog.getByLabelText("Title"), "Review");
  await user.type(dialog.getByLabelText("Goal"), "Triage");
  expect(await dialog.findByText(/About 20 credits per goal and 100 credits per day/)).toBeVisible();
  expect(dialog.getByText(/organization pays/)).toBeVisible();
  await user.click(dialog.getByRole("checkbox", { name: "Collaborators" }));
  await user.click(dialog.getByRole("button", { name: "Set up GitHub issues" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "recurring", connection: "bound-personal",
    command: { action: "create", title: "Review", goal: "Triage", assignee: department.id, expected_lead: pixel.id,
      github: { repository: "org/another", label: "agent", authors: ["owner", "member"], others: "list" } },
  }]));
});

it("edits a GitHub proposal and keeps a one-time manual secret out of the query caches", async () => {
  location.recurring = "recurring-00000000-1234-4000-8000-000000000000";
  enableIssues();
  const request = globalThis.__nyxidAssistantHttpMock!;
  const once = "whsec_" + secret + "=";
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.init.method !== "POST") return request(args);
    actions.push(JSON.parse(String(args.init.body)).action);
    return Response.json({ id: schedule.id, enabled: true, revision: 1,
      manual: { url: "https://example.com/v1/hooks/" + schedule.id, secret: once } });
  };
  const user = userEvent.setup();
  show();
  expect(await screen.findByDisplayValue("octo/site")).toBeVisible();
  expect(await screen.findByText(/About 20 credits per goal and 100 credits per day/)).toBeVisible();
  expect(actions).toHaveLength(0);
  await user.click(screen.getByRole("checkbox", { name: "Repository owner" }));
  await user.type(screen.getByLabelText("Goal"), " changes");
  await user.click(screen.getByRole("button", { name: "Set up GitHub issues" }));
  expect(await screen.findByText(once)).toBeVisible();
  expect(screen.getByText(/admin:repo_hook/)).toBeVisible();
  expect(actions).toEqual([{ kind: "recurring", connection: "bound-personal", review: "bound", proposal: location.recurring,
    command: expect.objectContaining({ name: "Website", goal: "Evaluate changes", github: expect.objectContaining({ authors: [] }) }) }]);
  expect(JSON.stringify(client.getQueriesData({}))).not.toContain(once);
  expect(client.getMutationCache().getAll()).toHaveLength(0);
  await user.click(screen.getByRole("button", { name: "I have saved it" }));
  expect(screen.queryByText(once)).toBeNull();
});

it("allows a GitHub switch off without a connection and explains how to finish cleanup", async () => {
  enableIssues();
  mapResponses(view => view === "github_connections" ? { items: [] } : undefined);
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Recurring work" }));
  const row = (await screen.findByText("octo/site")).closest("li")!;
  await user.click(within(row).getByRole("button", { name: "Switch off" }));
  const dialog = within(await screen.findByRole("dialog"));
  expect(await dialog.findByText(/admin:repo_hook/)).toBeVisible();
  expect(dialog.getByText(/finish removing it/)).toBeVisible();
  await user.click(dialog.getByRole("button", { name: "Switch off" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "recurring", connection: "manual",
    command: { action: "pause", id: schedule.id, revision: schedule.revision } }]));
});

it("lists local starts and last results and schedules a department without rewriting the goal", async () => {
  departments = [department, archived];
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Recurring work" }));
  const mine = (await screen.findByText("Daily triage")).closest("li")!;
  expect(within(mine).getByText(/Every day at 02:30/)).toHaveTextContent("America/New_York");
  expect(mine.querySelector("time")).toHaveAttribute("datetime", schedule.next_fire_at);
  expect(within(mine).getByRole("link", { name: /Last result/ })).toHaveAttribute("href", expect.stringContaining(item));
  const other = screen.getByText("Paused triage").closest("li")!;
  expect(other).toHaveTextContent(/administrator switched it off/);
  expect(within(other).queryByRole("button")).toBeNull();
  await user.click(screen.getByRole("button", { name: "Add recurring work" }));
  const dialog = within(screen.getByRole("dialog"));
  const target = dialog.getByLabelText("Who gets the work?");
  expect(target).toHaveValue(agent.id);
  expect(dialog.queryByRole("option", { name: /Archives/ })).toBeNull();
  await user.selectOptions(target, department.id);
  await user.type(dialog.getByLabelText("Title"), "Triage");
  await user.type(dialog.getByLabelText("Goal"), "Check open issues");
  await user.selectOptions(dialog.getByLabelText("How often?"), "weekdays");
  expect(dialog.getByLabelText("Time zone")).toHaveValue(Intl.DateTimeFormat().resolvedOptions().timeZone);
  expect(dialog.getByText(/organization pays/)).toBeVisible();
  expect(dialog.getByText(/About 20 credits per goal and 100 credits per day/)).toBeVisible();
  expect(dialog.getByText(/your computer can only work/)).toBeVisible();
  await user.click(dialog.getByRole("button", { name: "Add recurring work" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "recurring", command: expect.objectContaining({
    action: "create", title: "Triage", goal: "Check open issues", assignee: department.id, expected_lead: lead.id, overlap: "skip", cron: "0 9 * * 1-5",
  }) }]));
});

it("reviews the lower daily cap before switching on a schedule from a private link", async () => {
  location.recurring = "recurring-00000000-1234-4000-8000-000000000000";
  mapResponses(view => {
    if (view === "recurring") return { review: "bound", change: { ...schedule, action: "resume",
      target_name: "Editor", member, owner_type: "organization", agent_owner: person,
      workspace, workspace_name: place.name }, expires_at: "2030-01-01T00:00:00Z" };
    if (view === "period_use") return { used_up: false, limits: [
      { metric: "spend", daily: true, seconds: 86400, limit: "49000000", used_up: false },
    ] };
  });
  show();
  expect(await screen.findByText(/About 20 credits per goal and 49 credits per day/)).toBeVisible();
  expect(screen.getByText("You pay for this agent’s work.")).toBeVisible();
  expect(screen.getByRole("button", { name: "Switch on" })).toBeEnabled();
  expect(actions).toEqual([]);
});

it("limits administrators to switching off and deleting another member’s recurring work", async () => {
  role = "admin";
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Recurring work" }));
  const other = within((await screen.findByText("Paused triage")).closest("li")!);
  expect(other.queryByRole("button", { name: "Edit" })).toBeNull();
  expect(other.queryByRole("button", { name: "Switch on" })).toBeNull();
  await user.click(other.getByRole("button", { name: "Delete schedule" }));
  expect(screen.getByRole("dialog")).toHaveTextContent(/Work it already started stays/);
  expect(actions).toEqual([]);
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Delete schedule" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "recurring", command: {
    action: "delete", id: schedule.id.slice(0, -1) + "2", revision: 3,
  } }]));
});

it.each([
  [400, "schedule_cron", /at least 5 minutes/],
  [409, "limit_triggers_per_workspace", /limit of 200/],
] as const)("explains the recurring work limit %s", async (status, code, message) => {
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Recurring work" }));
  const row = (await screen.findByText("Daily triage")).closest("li")!;
  await user.click(within(row).getByRole("button", { name: "Edit" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.selectOptions(dialog.getByLabelText("How often?"), "advanced");
  response = status;
  refusal = code;
  await user.clear(dialog.getByLabelText("Cron expression"));
  await user.type(dialog.getByLabelText("Cron expression"), "*/2 * * * *");
  await user.click(dialog.getByRole("button", { name: "Save changes" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent(message);
});

it("keeps existing work readable and permits only schedule deletion while stopped", async () => {
  mapResponses(view => view === "workspace" ? { ...place, stopped } : undefined);
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Recurring work" }));
  const row = within((await screen.findByText("Daily triage")).closest("li")!);
  expect(row.getByRole("link", { name: /Last result/ })).toBeVisible();
  expect(screen.queryByRole("button", { name: "Add recurring work" })).toBeNull();
  expect(row.getAllByRole("button")).toEqual([row.getByRole("button", { name: "Delete schedule" })]);
});

it("shows a coordinator on a later page and omits departments without an agent lead", async () => {
  const user = userEvent.setup();
  mapResponses((view, q) => {
    if (view === "agents") return q.has("cursor") ? { items: [agent] } : { items: [pixel], next_cursor: "more" };
    if (view === "departments") return { items: [department, { ...second, leader: person }] };
  });
  show();
  await user.click(await screen.findByRole("button", { name: "Recurring work" }));
  await user.click(screen.getByRole("button", { name: "Add recurring work" }));
  const dialog = within(screen.getByRole("dialog"));
  const target = dialog.getByLabelText("Who gets the work?");
  expect(target).toHaveValue(agent.id);
  expect(dialog.queryByRole("option", { name: /Design/ })).toBeNull();
  await user.click(dialog.getByRole("button", { name: "Load more agents" }));
  expect(await dialog.findByRole("option", { name: /Coordinator.*Editor/ })).toBeVisible();
  expect(target).toHaveValue(agent.id);
});

it("reviews the chat link without a form and sends only its bound decision", async () => {
  location.recurring = "recurring-00000000-1234-4000-8000-000000000000";
  show();
  expect(await screen.findByText(schedule.goal)).toBeVisible();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(actions).toEqual([]);
  await userEvent.click(screen.getByRole("button", { name: "Add recurring work" }));
  expect(await screen.findByText("Recurring work updated.")).toBeVisible();
  expect(actions).toEqual([{ kind: "recurring", proposal: location.recurring, review: "bound" }]);
});

it("says that a review link was already confirmed and shows the recurring work", async () => {
  location.recurring = "recurring-00000000-1234-4000-8000-000000000000";
  mapResponses((view, q) => view !== "recurring" ? undefined
    : q.has("proposal") ? { confirmed_at: "2026-12-26T14:00:00Z" } : { items: [schedule] });
  show();
  expect(await screen.findByText("You already confirmed this change. It won’t be applied again.")).toBeVisible();
  const recurring = await screen.findByText("Daily triage");
  expect(recurring).toBeVisible();
  expect(recurring.closest(".mx-auto.w-full")).toHaveClass("max-w-[104rem]");
  expect(screen.queryByText(/This review is unavailable/)).toBeNull();
  expect(actions).toEqual([]);
});

it("keeps one generic answer for an expired review and one of another account", async () => {
  location.recurring = "recurring-00000000-1234-4000-8000-000000000000";
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    seen.push(endpoint);
    return Response.json({ error: "missing" }, { status: 404 });
  };
  show();
  expect(await screen.findByText("This review is unavailable. It may have expired or belong to another account.")).toBeVisible();
  expect(screen.queryByText(/already confirmed/)).toBeNull();
  expect(seen).toHaveLength(1);
});

it("does not fetch for a disabled feature or an invalid path", () => {
  login("first", false);
  show();
  expect(screen.getByText(/not enabled/)).toBeVisible();
  cleanup();
  login("first");
  location.workspace = "../other";
  show();
  expect(screen.getByRole("alert")).toBeVisible();
  expect(seen).toEqual([]);
});

it("does not claim the workspace list is empty when the directory is partial", async () => {
  delete location.workspace;
  globalThis.__nyxidAssistantHttpMock = () => Response.json({ partial: true, workspaces: [], can_create_for: [], organizations: {} });
  show();
  expect(await screen.findByText(/Some workspaces may be missing/)).toBeVisible();
  expect(screen.queryByText("No workspaces yet")).toBeNull();
});

it("shows who reviews this work, the current round and the previous verdict", async () => {
  location.item = item;
  status = "in_review";
  const reviewer = { type: "agent", id: pixel.id };
  planning = { reviewer, revisions_requested: 1, key: "KSF-7" };
  mapResponses(view => view === "questions" ? { items: [
    { id: "ask_00000000000000000000000002", from: person, to: reviewer, state: "open",
      created_at: "2026-12-24T00:00:00Z", body: { kind: "review", round: 2 } },
    { id: "ask_00000000000000000000000003", from: person, to: editor, state: "open",
      created_at: "2026-12-24T00:01:00Z", body: { kind: "question", text: "Ready?" } },
    { id: "ask_00000000000000000000000001", from: person, to: reviewer, state: "answered",
      body: { kind: "review", round: 1 }, answer: { verdict: "request_changes" } },
  ] } : undefined);
  show();
  expect(await screen.findByText(/Reviewer: Pixel.*Round 2.*Last review \(round 1\): Changes requested/)).toBeVisible();
  expect(screen.getAllByText(/^Asked to review KSF-7 · since /)).toHaveLength(2);
  expect(screen.getByText(/^Asked a question about KSF-7 · since /)).toBeVisible();
});

it.each([
  ["member", { originator: member }, true],
  ["member", { leader: person }, true],
  ["admin", {}, true],
  ["owner", { reviewer: undefined, leader_review: true }, true],
  ["member", {}, false],
  ["viewer", { originator: member }, false],
  ["owner", { status: "completed" }, false],
  ["owner", { closed_at: "2026-12-24T00:00:00Z" }, false],
  ["owner", { revision: undefined }, false],
  ["owner", { unknown_review: true }, false],
  ["owner", { reviewer: undefined }, false],
] as const)("limits reviewer changes for %s with %j", async (access, fields, offered) => {
  role = access;
  location.item = item;
  planning = { reviewer: lead, revision: 7, ...fields };
  show();
  await screen.findByText(/Taylor · Open/);
  const button = { name: "Change reviewer" };
  if (offered) expect(await screen.findByRole("button", button)).toBeVisible();
  else expect(screen.queryByRole("button", button)).toBeNull();
});

async function openEdit() {
  location.item = item;
  planning = { originator: member, revision: 7, edit_work: "active", guidance, goal: "Draft",
    acceptance_criteria: ["First\nline"], ...planning };
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Edit" }));
  return within(await screen.findByRole("dialog", { name: "Edit work" }));
}

it("edits the assignment at the opened revision and starts again by default", async () => {
  status = "working";
  const dialog = await openEdit();
  const save = dialog.getByRole("button", { name: "Save" });
  expect(save).toBeDisabled();
  fireEvent.change(dialog.getByLabelText("Title"), { target: { value: "Edited" } });
  fireEvent.change(dialog.getByLabelText("Goal"), { target: { value: "Publish" } });
  await userEvent.click(dialog.getByRole("button", { name: "Add criterion" }));
  await userEvent.type(dialog.getByLabelText("Criterion 2"), "Second");
  expect(dialog.getByText("The agent stops and starts again with the new text.")).toBeVisible();
  await userEvent.click(save);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(actions).toEqual([{ kind: "edit_work", item, revision: 7, title: "Edited", goal: "Publish",
    acceptance_criteria: ["First\nline", "Second"], restart: true }]);
});

it("only tells the agent when the new start is not wanted", async () => {
  delivery = "told";
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), ".");
  await userEvent.click(dialog.getByLabelText("Start again with the new text"));
  expect(dialog.getByText("The agent will get the new text and continue working.")).toBeVisible();
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "edit_work", item, revision: 7, goal: "Draft." }]));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it("warns beside the restart choice when the active agent takes no messages", async () => {
  status = "working";
  planning = { guidance: undefined, accepts_guidance: false };
  const dialog = await openEdit();
  const restart = dialog.getByRole("checkbox", { name: "Start again with the new text" });
  expect(restart).toHaveAccessibleDescription(/can’t take messages while it works/);
  await userEvent.click(restart);
  expect(dialog.queryByText(/If the agent can’t take messages/)).toBeNull();
  expect(restart).toHaveAccessibleDescription(/can’t take messages while it works/);
  expect(dialog.queryByRole("button", { name: "Start again with the saved text" })).toBeNull();
});

it("restarts from the item linked in chat without changing the saved text", async () => {
  status = "working";
  planning = { revision: 8, goal: "Saved goal", guidance: undefined, accepts_guidance: false };
  const dialog = await openEdit();
  expect(dialog.getByRole("button", { name: "Save" })).toBeDisabled();
  await userEvent.click(dialog.getByRole("button", { name: "Start again with the saved text" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(actions).toEqual([{ kind: "edit_work", item, revision: 8, goal: "Saved goal", restart: true }]);
});

it("requires review if the saved text changed before restart", async () => {
  status = "working";
  planning = { guidance: undefined, accepts_guidance: false };
  const dialog = await openEdit();
  const restart = dialog.getByRole("button", { name: "Start again with the saved text" });
  response = 412;
  refusal = "changed";
  planning = { ...planning, revision: 8, goal: "Another edit" };
  await userEvent.click(restart);
  expect(await dialog.findByText("Another edit")).toBeVisible();
  expect(restart).toBeDisabled();
  expect(actions).toEqual([{ kind: "edit_work", item, revision: 7, goal: "Draft", restart: true }]);
});

it.each(["close", "restart"])("lets the person %s after saving an edit the agent cannot hear", async choice => {
  status = "working";
  delivery = "cannot_hear";
  const dialog = await openEdit();
  await userEvent.click(dialog.getByRole("checkbox"));
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  planning = { ...planning, revision: 8, goal: "Draft again", guidance: undefined, accepts_guidance: false };
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent("The new text was saved. This agent can’t take messages while it works. It will keep using the old text unless you start again.");
  expect(dialog.queryByText(/continue working|Tell the agent again/)).toBeNull();
  const restart = dialog.getByRole("button", { name: "Start again with the new text" });
  const patch = { kind: "edit_work", item, revision: 7, goal: "Draft again" };
  expect(actions).toEqual([patch]);
  if (choice === "close") {
    await userEvent.click(dialog.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(actions).toHaveLength(1);
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    expect(await screen.findByLabelText("Goal")).toHaveValue("Draft again");
    return;
  }
  delivery = "told";
  await userEvent.click(restart);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(actions).toEqual([patch, { ...patch, restart: true }]);
  expect(keys[1]).toBe(keys[0]);
});

it("avoids claiming that messages are unavailable when guidance is unknown", async () => {
  status = "working";
  planning = { guidance: undefined };
  const dialog = await openEdit();
  await userEvent.click(dialog.getByLabelText("Start again with the new text"));
  expect(dialog.getByText("If the agent can’t take messages now, it gets the new text on its next run.")).toBeVisible();
});

it("lets a planner retry an identity read without losing the edit", async () => {
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " more");
  failing = { identity: 503 };
  event("changed", next);
  expect(await dialog.findByRole("alert", {}, { timeout: 2000 })).toHaveTextContent("Workspaces cannot be reached right now");
  expect(dialog.queryByText(/unavailable at the current stage/)).toBeNull();
  expect(dialog.getByRole("button", { name: "Save" })).toBeDisabled();
  failing = {};
  await userEvent.click(dialog.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(dialog.getByRole("button", { name: "Save" })).toBeEnabled());
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft more");
  expect(actions).toEqual([]);
});

it.each([{ item: 503 }, { workspace: 503 }, { work: 429 }, { item: 0, workspace: 0, work: 0 }])("keeps the draft when a read fails after a stale edit %j", async reads => {
  response = 412;
  refusal = "changed";
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " kept");
  failing = reads;
  if (reads.item !== undefined) planning = { ...planning, revision: 8, goal: "Current goal" };
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await screen.findAllByRole("button", { name: "Retry", hidden: true });
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft kept");
  failing = {};
  if (reads.item === undefined) return;
  await userEvent.click(dialog.getByRole("button", { name: "Retry" }));
  expect(await dialog.findByText("Current goal")).toBeVisible();
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft kept");
});

it("reads again from the dialog without saving the draft", async () => {
  status = "working";
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " half a sen");
  failing = { item: 503 };
  event("changed", next);
  const retry = await dialog.findByRole("button", { name: "Retry" }, { timeout: 2000 });
  expect(dialog.getByRole("button", { name: "Save" })).toBeEnabled();
  failing = {};
  await userEvent.click(retry);
  await waitFor(() => expect(dialog.queryByRole("button", { name: "Retry" })).toBeNull());
  expect(actions).toEqual([]);
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft half a sen");
});

it.each([
  ["item", 404], ["item", 403], ["workspace", 403], ["workspace", 404], ["work", 403], ["work", 404],
] as const)("keeps refused work hidden until a successful %s read after %i", async (view, code) => {
  response = 412;
  refusal = "changed";
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " gone");
  failing = { [view]: code };
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(screen.queryByRole("heading", { name: entry.title })).toBeNull();
  failing = { [view]: 503 };
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText("Workspaces cannot be reached right now");
  expect(screen.queryByRole("heading", { name: entry.title })).toBeNull();
  failing = {};
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByRole("heading", { name: entry.title })).toBeVisible();
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("keeps a draft on Escape and drops it with Back", async () => {
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " later");
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await userEvent.click(screen.getByRole("button", { name: "Edit" }));
  const again = within(await screen.findByRole("dialog", { name: "Edit work" }));
  expect(again.getByLabelText("Goal")).toHaveValue("Draft later");
  await userEvent.click(again.getByRole("button", { name: "Back" }));
  await userEvent.click(screen.getByRole("button", { name: "Edit" }));
  expect(within(await screen.findByRole("dialog", { name: "Edit work" })).getByLabelText("Goal")).toHaveValue("Draft");
  expect(actions).toEqual([]);
});

it("says that the work ended while somebody edits it", async () => {
  response = 412;
  refusal = "changed";
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " late");
  planning = { ...planning, revision: 8, status: "completed" };
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  expect(await dialog.findByText("This action is unavailable at the current stage of work.")).toBeVisible();
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft late");
  expect(dialog.getByRole("button", { name: "Save" })).toBeDisabled();
});

it("saves at a newer live revision without another look when nobody changed the text", async () => {
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " two");
  planning = { ...planning, revision: 8, edit_work: "paused" };
  event("changed", next);
  await waitFor(() => expect(dialog.queryByRole("checkbox")).toBeNull());
  expect(dialog.queryByRole("alert")).toBeNull();
  expect(dialog.queryByText("Latest version")).toBeNull();
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions[0]).toEqual({ kind: "edit_work", item, revision: 8, goal: "Draft two" }));
});

it("requires review after a 412 even if only the run changed", async () => {
  response = 412;
  refusal = "changed";
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " two");
  planning = { ...planning, revision: 8, edit_work: "paused" };
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await userEvent.click(await dialog.findByRole("button", { name: "Keep my changes" }));
  expect(dialog.queryByRole("checkbox")).toBeNull();
  response = 200;
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions[1]).toEqual({ kind: "edit_work", item, revision: 8, goal: "Draft two" }));
});

it.each([true, false])("recovers a lost save reply after a live read with restart %s", async restart => {
  status = "working";
  response = 0;
  const dialog = await openEdit();
  if (!restart) await userEvent.click(dialog.getByRole("checkbox"));
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await dialog.findByRole("alert");
  planning = { ...planning, revision: 8, goal: "Draft again" };
  event("changed", next);
  expect(await dialog.findByText(/couldn’t confirm your save/)).toBeVisible();
  expect(dialog.queryByText("Latest version")).toBeNull();
  expect(actions).toHaveLength(1);
  response = 200;
  delivery = "told";
  await userEvent.click(dialog.getByRole("button", { name: restart ? "Start again with the new text" : "Tell the agent again" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  const patch = { kind: "edit_work", item, revision: 7, goal: "Draft again", ...(restart && { restart: true }) };
  expect(actions).toEqual([patch, patch]);
  expect(keys[1]).toBe(keys[0]);
});

it.each([
  [409, "idempotency_in_flight", true],
  [429, "busy", false],
] as const)("keeps an unconfirmed edit through a %i on Save before the live update", async (code, reason, restart) => {
  response = 0;
  const dialog = await openEdit();
  if (!restart) await userEvent.click(dialog.getByRole("checkbox"));
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  const save = dialog.getByRole("button", { name: "Save" });
  await userEvent.click(save);
  await dialog.findByRole("alert");
  response = code;
  refusal = reason;
  await userEvent.click(save);
  await dialog.findByText(code === 409 ? /still in progress/ : /Too many requests/);
  await userEvent.click(dialog.getByRole("checkbox"));
  planning = { ...planning, revision: 8, goal: "Draft again" };
  event("changed", next);
  expect(await dialog.findByText(/couldn’t confirm your save/)).toBeVisible();
  response = 200;
  delivery = "told";
  await userEvent.click(dialog.getByRole("button", { name: restart ? "Start again with the new text" : "Tell the agent again" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  const patch = { kind: "edit_work", item, revision: 7, goal: "Draft again", ...(restart && { restart: true }) };
  expect(actions).toEqual([patch, patch, patch]);
  expect(keys[0]).toBeTruthy();
  expect(new Set(keys).size).toBe(1);
});

it.each(["first save", "different edit"])("reviews matching text after a 429 on a %s", async attempt => {
  const dialog = await openEdit();
  const goal = dialog.getByLabelText("Goal");
  const save = dialog.getByRole("button", { name: "Save" });
  await userEvent.type(goal, " again");
  if (attempt === "different edit") {
    response = 0;
    await userEvent.click(save);
    await dialog.findByRole("alert");
    await userEvent.type(goal, "!");
  }
  response = 429;
  refusal = "busy";
  await userEvent.click(save);
  await dialog.findByText(/Too many requests/);
  if (attempt === "different edit") await userEvent.type(goal, "{backspace}");
  planning = { ...planning, revision: 8, goal: "Draft again" };
  event("changed", next);
  expect(await dialog.findByText("Latest version")).toBeVisible();
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft again");
});

it("returns to review when another planner saved the same text and the retry gets a 412", async () => {
  response = 0;
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await dialog.findByRole("alert");
  planning = { ...planning, revision: 8, goal: "Draft again" };
  event("changed", next);
  const retry = await dialog.findByRole("button", { name: "Start again with the new text" });
  expect.soft(dialog.getByRole("alert")).not.toHaveTextContent("The text was saved");
  response = 412;
  refusal = "changed";
  await userEvent.click(retry);
  expect(await dialog.findByText("Latest version")).toBeVisible();
  expect(dialog.getByText("Draft again", { selector: "p" })).toBeVisible();
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft again");
  expect(dialog.queryByRole("button", { name: "Start again with the new text" })).toBeNull();
  expect(dialog.getByRole("button", { name: "Save" })).toBeDisabled();
  expect(actions).toHaveLength(2);
  expect(keys[1]).toBe(keys[0]);
});

it.each([0, 200])("shows a later title change before retrying delivery after response %i", async code => {
  response = code;
  delivery = "not_told";
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  planning = { ...planning, revision: 8, goal: "Draft again" };
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await dialog.findByRole("alert");
  if (!code) event("changed", next);
  await dialog.findByRole("button", { name: "Start again with the new text" });
  planning = { ...planning, revision: 9, title: "New title" };
  event("gap", "0000000000000000003");
  expect(await dialog.findByText("New title")).toBeVisible();
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft again");
  expect(dialog.queryByRole("button", { name: "Start again with the new text" })).toBeNull();
  await userEvent.click(dialog.getByRole("button", { name: "Keep my changes" }));
  expect(dialog.getByLabelText("Title")).toHaveValue("New title");
  expect(dialog.getByRole("button", { name: "Save" })).toBeDisabled();
  expect(actions).toHaveLength(1);
});

it("describes the original restart even if the checkbox changed after the reply was lost", async () => {
  response = 0;
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await dialog.findByRole("alert");
  await userEvent.click(dialog.getByRole("checkbox"));
  planning = { ...planning, revision: 8, goal: "Draft again" };
  event("changed", next);
  const retry = await dialog.findByRole("button", { name: "Start again with the new text" });
  expect(dialog.getByText("The agent stops and starts again with the new text.")).toBeVisible();
  expect(dialog.queryByText(/continue working/)).toBeNull();
  response = 200;
  delivery = "told";
  await userEvent.click(retry);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(actions[1]).toEqual({ kind: "edit_work", item, revision: 7, goal: "Draft again", restart: true });
  expect(keys[1]).toBe(keys[0]);
});

it("keeps the conflict if another field changes after a lost save reply", async () => {
  response = 503;
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await dialog.findByRole("alert");
  planning = { ...planning, revision: 8, goal: "Draft again", acceptance_criteria: ["New check"] };
  event("changed", next);
  expect(await dialog.findByText("New check")).toBeVisible();
  expect(dialog.getByLabelText("Criterion 1")).toHaveValue("First\nline");
});

it("retries the saved edit with the original key and only the changed field", async () => {
  delivery = "not_told";
  let dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  planning = { ...planning, revision: 8, goal: "Draft again" };
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent("The text was saved, but the agent wasn’t told.");
  response = 409;
  await userEvent.keyboard("{Escape}");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await userEvent.click(screen.getByRole("button", { name: "Edit" }));
  dialog = within(await screen.findByRole("dialog", { name: "Edit work" }));
  const retry = dialog.getByRole("button", { name: "Start again with the new text" });
  await userEvent.click(retry);
  await waitFor(() => expect(actions).toHaveLength(2));
  await waitFor(() => expect(retry).toBeEnabled());
  response = 200;
  delivery = "told";
  await userEvent.click(retry);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  const patch = { kind: "edit_work", item, revision: 7, goal: "Draft again", restart: true };
  expect(actions).toEqual([patch, patch, patch]);
  expect(keys[0]).toBeTruthy();
  expect(new Set(keys).size).toBe(1);
});

it("shows the new text beside the entire draft after a stale edit", async () => {
  response = 412;
  refusal = "changed";
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Title"), " now");
  await userEvent.type(dialog.getByLabelText("Goal"), " updated");
  fireEvent.change(dialog.getByLabelText("Criterion 1"), { target: { value: "Keep me" } });
  planning = { ...planning, revision: 8, title: "Current title", goal: "Current goal", acceptance_criteria: ["Current check"] };
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  expect(await dialog.findByText("Current title")).toBeVisible();
  expect(dialog.getByText("Current goal")).toBeVisible();
  expect(dialog.getByText("Current check")).toBeVisible();
  expect(dialog.getByLabelText("Title")).toHaveValue("Prepare notes now");
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft updated");
  expect(dialog.getByLabelText("Criterion 1")).toHaveValue("Keep me");
  expect(actions).toHaveLength(1);
  expect(dialog.getByRole("button", { name: "Save" })).toBeDisabled();
  response = 200;
  await userEvent.click(dialog.getByRole("button", { name: "Keep my changes" }));
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions[1]).toEqual({ kind: "edit_work", item, revision: 8,
    title: "Prepare notes now", goal: "Draft updated", acceptance_criteria: ["Keep me"], restart: true }));
});

it("warns that a restart may wake a paused agent before saving", async () => {
  status = "waiting";
  planning = { edit_work: "paused" };
  const dialog = await openEdit();
  expect(dialog.getByText("A restart may wake the agent. Otherwise, it gets the new text on its next run.")).toBeVisible();
  expect(dialog.queryByRole("checkbox")).toBeNull();
  await userEvent.click(dialog.getByRole("button", { name: "Remove criterion 1" }));
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "edit_work", item, revision: 7, acceptance_criteria: [] }]));
});

it("allows a planner to edit during a decision and keeps refused text", async () => {
  status = "waiting";
  planning = { edit_work: "idle", waiting_for: { type: "decision" } };
  const dialog = await openEdit();
  response = 403;
  refusal = "refused";
  await userEvent.type(dialog.getByLabelText("Goal"), " later");
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent("You don’t have access to this workspace or action.");
  expect(dialog.getByLabelText("Goal")).toHaveValue("Draft later");
});

it.each([
  { originator: undefined }, { status: "completed" }, { status: "failed" }, { status: "canceled" }, { status: "archived" },
  { closed_at: "2026-12-24T00:00:00Z" }, { revision: undefined }, { edit_work: undefined },
])("hides Edit for closed or unsupported work and non-planners %j", async fields => {
  location.item = item;
  planning = { originator: member, revision: 7, edit_work: "idle", ...fields };
  show();
  await screen.findByRole("heading", { name: entry.title });
  expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
});

async function openReviewer() {
  location.item = item;
  planning = { originator: member, reviewer: lead, revision: 7, ...planning };
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Change reviewer" }));
  return within(await screen.findByRole("dialog", { name: "Change reviewer" }));
}

it("lets a planner take over an open review without removing review or choosing the worker", async () => {
  status = "in_review";
  planning = { assignee: editor };
  const dialog = await openReviewer();
  expect(dialog.getByText(/The round stays the same/)).toBeVisible();
  expect(dialog.queryByRole("option", { name: /No review|Editor|Pixel/ })).toBeNull();
  await userEvent.selectOptions(dialog.getByRole("combobox"), "Review it myself");
  await userEvent.click(dialog.getByRole("button", { name: "Change reviewer" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(actions).toEqual([{ kind: "set_review", item, revision: 7, reviewer: { type: "me" } }]);
});

it("offers removal before hand-in and names the replacement agent's owner", async () => {
  planning = { reviewer: person };
  const dialog = await openReviewer();
  expect(dialog.getByText("The new reviewer checks the result when it is handed in.")).toBeVisible();
  expect(dialog.getByRole("option", { name: "No review" })).toBeInTheDocument();
  expect(dialog.queryByRole("option", { name: "Review it myself" })).toBeNull();
  await userEvent.selectOptions(dialog.getByRole("combobox"), await dialog.findByRole("option", { name: /Editor/ }));
  expect(dialog.getByText("North")).toBeVisible();
  await userEvent.click(dialog.getByRole("button", { name: "Change reviewer" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "set_review", item, revision: 7, reviewer: editor }]));
});

it("loads the reviewer's owner from later item pages and hides choices after a refused refresh", async () => {
  let refused = false;
  mapResponses((view, params) => {
    if (view !== "agents") return;
    if (params.get("may_start_for") !== item) return { items: [pixel] };
    if (refused) return Response.json({ error: "refused" }, { status: 403 });
    return params.get("cursor") === "more" ? { items: [agent] } : { items: [pixel], next_cursor: "more" };
  });
  const dialog = await openReviewer();
  await userEvent.click(await dialog.findByRole("button", { name: "Load more agents" }));
  await userEvent.selectOptions(dialog.getByRole("combobox"), await dialog.findByRole("option", { name: /Editor/ }));
  expect(dialog.getByText("North")).toBeVisible();
  refused = true;
  changed([edited]);
  await dialog.findByText("Some entries couldn’t be loaded.");
  expect(dialog.queryByRole("option", { name: /Editor/ })).toBeNull();
  expect(dialog.getByRole("button", { name: "Change reviewer" })).toBeDisabled();
});

it.each([
  [412, "changed", "The work changed. Review the latest version before trying again."],
  [409, "invalid_state", "This action is unavailable at the current stage of work."],
  [409, "not_independent", "Someone who didn’t work on this item must review it."],
  [422, "reviewer_unavailable", "This reviewer is not available. Choose another one."],
  [403, "refused", "Only the person who started the work, its department lead or an administrator can change the reviewer, and the agent must accept requests from you."],
  [400, "invalid", "Check the details and try again."],
] as const)("explains reviewer refusal %s %s and refreshes the work", async (code, reason, message) => {
  response = code;
  refusal = reason;
  const dialog = await openReviewer();
  await userEvent.selectOptions(dialog.getByRole("combobox"), "No review");
  await userEvent.click(dialog.getByRole("button", { name: "Change reviewer" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent(message);
  expect(actions).toEqual([{ kind: "set_review", item, revision: 7, reviewer: { type: "none" } }]);
  await waitFor(() => expect(seen.filter(url => url.includes("view=item"))).toHaveLength(2));
});

it("offers as reviewer whoever may review, and nobody who works on it", async () => {
  const holder = "agt_00000000000000000000000004", above = "agt_00000000000000000000000005", paused = "agt_00000000000000000000000006";
  const refused = "agt_00000000000000000000000007";
  planning = { reviewer: person, assignee: { type: "department", id: department.id } };
  mapResponses((view, params) => view === "agents" ? { items: params.get("may_start_for") !== item
    ? [agent, { ...pixel, id: refused, name: "Refused" }] : [agent,
    { ...pixel, id: holder, name: "Holder" },
    { ...pixel, id: above, name: "Above", may_start: { allowed: false, obstacles: ["reviewer", "values"] } },
    { ...pixel, id: paused, name: "Resting", state: "paused", may_start: { allowed: true, obstacles: ["paused"] } },
    { ...pixel, id: refused, name: "Refused", may_start: { allowed: false, obstacles: ["values", "giver"] } },
  ] } : view === "runs" ? { items: [{ id: guidance.run, holder: { type: "agent", id: holder }, state: "active", started_at: receipt.created_at }] } : undefined);
  const dialog = await openReviewer();
  await dialog.findByRole("option", { name: /Editor/ });
  expect(dialog.queryByRole("option", { name: /Holder/ })).toBeNull();
  expect(dialog.getByRole("option", { name: /^Above/ })).not.toHaveTextContent("Work may have to wait");
  expect(dialog.getByRole("option", { name: /Resting.*Paused/ })).toBeInTheDocument();
  expect(dialog.queryByRole("option", { name: /Refused/ })).toBeNull();
});

it("leaves out a paused agent and the person who did the work during a review", async () => {
  status = "in_review";
  planning = { assignee: person };
  mapResponses(view => view === "agents" ? { items: [agent, { ...pixel, id: "agt_00000000000000000000000006", name: "Resting", state: "paused" }] } : undefined);
  const dialog = await openReviewer();
  await dialog.findByRole("option", { name: /Editor/ });
  expect(dialog.queryByRole("option", { name: /Resting|Review it myself/ })).toBeNull();
});

it.each([
  ["a person", editor, person],
  ["an agent", person, editor],
] as const)("leaves out both reviewers once an open review has moved on to %s", async (_, first, next) => {
  status = "in_review";
  planning = { reviewer: first };
  const other = "agt_00000000000000000000000005";
  mapResponses(view => view === "agents" ? { items: [agent, { ...pixel, id: other, name: "Somebody else" }] }
    : view === "questions" ? { items: [{ id: "ask_00000000000000000000000000", state: "open", from: agent.owner, to: next,
      created_at: receipt.created_at, body: { kind: "review", round: 1 } }] } : undefined);
  const dialog = await openReviewer();
  await dialog.findByRole("option", { name: /Somebody else/ });
  await waitFor(() => expect(dialog.queryByRole("option", { name: /Editor|Review it myself/ })).toBeNull());
});

it("never changes the reviewer of a state the person has not seen", async () => {
  const dialog = await openReviewer();
  await userEvent.selectOptions(dialog.getByRole("combobox"), "No review");
  planning = { ...planning, revision: 8 };
  await client.invalidateQueries();
  expect(await dialog.findByRole("alert")).toHaveTextContent("The work changed. Review the latest version before trying again.");
  expect(dialog.getByRole("button", { name: "Change reviewer" })).toBeDisabled();
  expect(actions).toEqual([]);
});

it("shows no warning while the person's own change arrives", async () => {
  let release = () => {};
  const slow = new Promise<void>(resolve => { release = resolve; });
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => {
    if (actions.length && args.endpoint.includes("view=item")) planning = { ...planning, revision: 8 };
    return actions.length && args.endpoint.includes("view=comments") ? slow.then(() => request(args)) : request(args);
  };
  const dialog = await openReviewer();
  await userEvent.selectOptions(dialog.getByRole("combobox"), "No review");
  await userEvent.click(dialog.getByRole("button", { name: "Change reviewer" }));
  await waitFor(() => expect(client.getQueryCache().getAll()
    .some(query => JSON.stringify(query.state.data ?? null).includes('"revision":8'))).toBe(true));
  await act(async () => {});
  expect(screen.getByRole("dialog", { name: "Change reviewer" })).toBeVisible();
  expect(screen.queryByText("The work changed. Review the latest version before trying again.")).toBeNull();
  release();
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it.each(["unknown", "review"])("shows an unfamiliar review and open %s ask without approving", async kind => {
  location.item = item;
  askKind = kind;
  status = "in_review";
  planning = { unknown_review: true };
  show();
  expect(await screen.findByText("Another kind of review")).toBeVisible();
  expect(await screen.findByText(/Taylor · Open/)).toBeVisible();
  expect(screen.queryByRole("button", { name: /Accept result|Answer question|Request changes/ })).toBeNull();
});

it("keeps departments with absent and unknown leaders on the page", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => args.endpoint.includes("view=departments")
    ? Response.json({ items: [{ ...department, leader: undefined }, { ...second, leader: { type: "unknown" } }] })
    : request(args);
  show();
  expect(await screen.findByText("No leader")).toBeVisible();
  expect(screen.getByText("Lead · Someone else")).toBeVisible();
});

it("orders entered workspaces newest first before slicing and collapses archived workspaces separately", async () => {
  delete location.workspace;
  const row = (n: number, entered = true, state = "active") => ({
    ...place, id: "wsp_" + String(n).padStart(26, "0"), name: "Studio " + n, state, entered,
  });
  const all = [
    ...Array.from({ length: 31 }, (_, i) => row(i + 50, true, "archived")),
    ...Array.from({ length: 30 }, (_, i) => row(i + 1)), row(49, false), row(42), row(41),
  ];
  globalThis.__nyxidAssistantHttpMock = () => Response.json({ workspaces: all, can_create_for: [], organizations: {} });
  const user = userEvent.setup();
  show();
  expect(await screen.findByText("Studio 42")).toBeVisible();
  expect(screen.getAllByText(/^Studio /).slice(0, 3).map((node) => node.textContent))
    .toEqual(["Studio 42", "Studio 41", "Studio 30"]);
  expect(screen.queryByText("Studio 49")).toBeNull();
  const archive = screen.getByText("Archived (31)");
  expect(archive.closest("details")).not.toHaveAttribute("open");
  expect(screen.getByText("Studio 80")).not.toBeVisible();
  await user.click(screen.getAllByRole("button", { name: "Load more" })[0]!);
  expect(screen.getByText("Studio 49")).toBeVisible();
  expect(screen.queryByText("Studio 50")).toBeNull();
  await user.click(archive);
  expect(screen.getByText("Studio 80")).toBeVisible();
  await user.click(within(archive.closest("details")!).getByRole("button", { name: "Load more" }));
  expect(screen.getByText("Studio 50")).toBeVisible();
});

it("separates directory answers when the account changes", async () => {
  delete location.workspace;
  show();
  expect(await screen.findByText("first")).toBeVisible();
  act(() => login("second"));
  expect(screen.queryByText("first")).toBeNull();
  expect(await screen.findByText("second")).toBeVisible();
  expect(seen).toHaveLength(2);
});

const leaving = { workspace, organization: false, name: "Studio", review: "d".repeat(64), last_owner: false, owners: [
  { id: member.slice(0, -1) + "1", name: "<b>Alex</b>" },
  { id: member.slice(0, -1) + "2", name: "Jo" },
] };

const roles = { workspace, name: "Studio", review: "f".repeat(64), members: [
  { id: member, name: "Taylor", role: "owner", owns: true, choices: [] },
  { id: leaving.owners[1]!.id, name: "Jo", role: "member", owns: false, choices: ["viewer", "admin", "owner"] },
] };

it("shows only permitted roles and explains a promotion before sending it", async () => {
  role = "owner";
  mapResponses(view => view === "roles" ? roles : undefined);
  show();
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  await user.click(await screen.findByRole("button", { name: "Change role" }));
  const dialog = within(await screen.findByRole("dialog", { name: "Change role" }));
  const send = dialog.getByRole("button", { name: "Change role" });
  expect(send).toBeDisabled();
  expect(dialog.queryByRole("option", { name: "Member" })).toBeNull();
  await user.selectOptions(dialog.getByRole("combobox"), "owner");
  expect(dialog.getByText(/Owners manage/)).toBeVisible();
  expect(actions).toHaveLength(0);
  await user.click(send);
  await waitFor(() => expect(actions).toEqual([{ kind: "change_role", member: roles.members[1]!.id, role: "owner", review: roles.review }]));
});

it.each([true, false])("requires the exact signed role click in chat, button %s", async button => {
  mapResponses(view => view === "roles" ? { ...roles, member: roles.members[1]!.id, role: "admin", conversation: "private", button } : undefined);
  render(<QueryClientProvider client={client}>
    <RoleDecision proposal="request" conversation="private" deny={button ? undefined : vi.fn()} />
  </QueryClientProvider>);
  expect(await screen.findByText(/Admins manage/)).toBeVisible();
  expect(screen.queryByRole("combobox")).toBeNull();
  expect(!!screen.queryByRole("button", { name: "Deny" })).toBe(!button);
  expect(actions).toHaveLength(0);
  await userEvent.click(screen.getByRole("button", { name: "Change role" }));
  expect(await screen.findByText("Role changed.")).toBeVisible();
  expect(actions).toEqual([{ kind: "change_role", proposal: "request", member: roles.members[1]!.id, role: "admin", review: roles.review }]);
});

it.each([1, 2])("offers a handover with %s candidates and explains a partial result", async count => {
  response = 409;
  refusal = "owner_added_leave_unconfirmed";
  mapResponses(view => view === "leave" ? { ...leaving, last_owner: true, candidates: leaving.owners.slice(0, count), owners: [] } : undefined);
  show();
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Leave workspace" }));
  const dialog = within(await screen.findByRole("dialog"));
  const send = await dialog.findByRole("button", { name: "Hand over and leave" });
  if (count === 2) {
    expect(send).toBeDisabled();
    await user.selectOptions(dialog.getByRole("combobox"), "Jo");
  }
  await user.click(send);
  expect(await dialog.findByText(/The new owner was added/)).toBeVisible();
  expect(actions).toEqual([{ kind: "leave", new_owner: leaving.owners[count - 1]!.id, review: leaving.review }]);
});

it("lets a person leave on the page after choosing a current owner", async () => {
  const user = userEvent.setup();
  mapResponses(view => view === "leave" ? leaving : undefined);
  show();
  await user.click(await screen.findByRole("button", { name: "Leave workspace" }));
  const prompt = within(await screen.findByRole("dialog"));
  const send = await prompt.findByRole("button", { name: "Leave workspace" });
  expect(send).toBeDisabled();
  expect(prompt.getByText(/your triggers will be disabled/i)).toBeVisible();
  expect(prompt.getByText("<b>Alex</b>")).toBeInTheDocument();
  await user.selectOptions(prompt.getByRole("combobox"), "Jo");
  await user.click(send);
  await waitFor(() => expect(actions).toEqual([{ kind: "leave", review: leaving.review, new_owner: leaving.owners[1]!.id }]));
});

it.each([false, true])("offers a reversible archive when alone, chat %s", async chat => {
  role = "owner";
  mapResponses(view => view === "leave" ? { ...leaving, alone: true, archive: true, last_owner: true, owners: [],
    ...chat && { conversation: "private", button: true } } : undefined);
  if (chat) render(<QueryClientProvider client={client}>
    <LeaveDecision proposal="request" conversation="private" />
  </QueryClientProvider>);
  else show();
  const user = userEvent.setup();
  if (!chat) await user.click(await screen.findByRole("button", { name: "Archive workspace" }));
  expect(await screen.findByText(/restore this workspace later/)).toBeVisible();
  expect(screen.getByText(/Open invitations end/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Leave workspace" })).toBeNull();
  expect(actions).toEqual([]);
  await user.click(screen.getByRole("button", { name: "Archive workspace" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "leave", archive: true, review: leaving.review,
    ...chat && { proposal: "request" } }]));
  if (chat) expect(await screen.findByText("Workspace archived.")).toBeVisible();
});

it("does not offer the last owner a departure that would fail", async () => {
  mapResponses(view => view === "leave" ? { ...leaving, last_owner: true, owners: [] } : undefined);
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Leave workspace" }));
  const prompt = within(await screen.findByRole("dialog"));
  expect(await prompt.findByText(/Make someone else an owner/)).toBeVisible();
  expect(prompt.queryByRole("button", { name: "Leave workspace" })).toBeNull();
  expect(actions).toHaveLength(0);
});

it.each([true, false])("requires only one click to leave in chat, full access %s", async button => {
  const deny = vi.fn();
  mapResponses((view, params) => view === "leave" && params.get("proposal") === "request"
    ? { ...leaving, owners: [], conversation: "private", button } : undefined);
  render(<QueryClientProvider client={client}>
    <LeaveDecision proposal="request" conversation="private" deny={button ? undefined : deny} />
  </QueryClientProvider>);
  const leave = await screen.findByRole("button", { name: "Leave workspace" });
  expect(!!screen.queryByRole("button", { name: "Deny" })).toBe(!button);
  expect(screen.queryByText("You left the workspace.")).toBeNull();
  await userEvent.click(leave);
  expect(await screen.findByText("You left the workspace.")).toBeVisible();
  expect(actions).toEqual([{ kind: "leave", proposal: "request", review: leaving.review }]);
  expect(deny).not.toHaveBeenCalled();
});

it("uses the chat language and lets the owner deny on the card without sending", async () => {
  await appI18n.loadLanguages("zh-CN");
  const decide = vi.fn();
  mapResponses(view => view === "leave" ? { ...leaving, owners: [], conversation: "private", button: false } : undefined);
  render(<QueryClientProvider client={client}><CardLanguageContext.Provider value="zh-CN">
    <NyxAgentAcknowledgementCard deciding={false} onDecision={decide} acknowledgement={{
      id: "request", kind: "action", status: "pending", summary: "Review leaving a workspace",
      decider: "user", decided_by: null, reason: null, service_slug: null, service_name: null,
      tool_name: "nyxid__workspace_leave", created_at: "2026-12-26T00:00:00Z", decided_at: null,
      expires_at: "2099-12-26T00:00:00Z",
    }} />
  </CardLanguageContext.Provider></QueryClientProvider>);
  expect(await screen.findByRole("button", { name: "退出工作区" })).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "拒绝" }));
  expect(decide).toHaveBeenCalledWith("deny");
  expect(actions).toEqual([]);
});

it("does not repeat an unconfirmed departure or show success", async () => {
  response = 503;
  mapResponses(view => view === "leave" ? { ...leaving, owners: [], conversation: "private", button: true } : undefined);
  render(<QueryClientProvider client={client}>
    <LeaveDecision proposal="request" conversation="private" />
  </QueryClientProvider>);
  await userEvent.click(await screen.findByRole("button", { name: "Leave workspace" }));
  expect(await screen.findByText(/couldn’t confirm/)).toBeVisible();
  expect(screen.queryByText("You left the workspace.")).toBeNull();
  expect(actions).toHaveLength(1);
});

it.each([
  ["owner", "member", true, false, true],
  ["owner", "admin", false, false, false],
  ["admin", "member", true, false, false],
  ["admin", "admin", false, false, true],
  ["new_owner", "admin", false, false, false],
  ["new_owner", "owner", false, true, true],
  ["future", "owner", true, true, false],
] as const)("respects the %s switch for a %s with personal ownership %s and billing %s", async (reason, access, mine, pays, allowed) => {
  role = access;
  const other = { type: "member", id: leaving.owners[0]!.id };
  mapResponses(view => {
    if (view === "agents") return { items: [{ ...agent, enabled: false, revision: 6,
      owner: reason === "new_owner" ? agent.owner : mine ? person : other, switched_off: { reason } }] };
    if (view === "workspace" && pays) return { ...place, owner: { type: "person", id: "first" } };
  });
  show();
  expect(await screen.findByText(/turn this agent|switched (this agent )?off/i)).toBeVisible();
  if (allowed) {
    await userEvent.click(await screen.findByRole("button", { name: "Turn on Editor" }));
    await waitFor(() => expect(actions).toEqual([{ kind: "switch_agent", agent: agent.id, revision: 6, enabled: true }]));
  } else {
    expect(screen.queryByRole("button", { name: "Turn on Editor" })).toBeNull();
  }
});

it("allows a stopped workspace viewer to leave but never to switch their agent", async () => {
  role = "viewer";
  mapResponses(view => {
    if (view === "workspace") return { ...place, stopped: { at: "2026-12-01T00:00:00Z", reason: "Maintenance" } };
    if (view === "agents") return { items: [{ ...agent, owner: person, revision: 3 }] };
    if (view === "leave") return { ...leaving, owners: [] };
  });
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Leave workspace" }));
  const prompt = within(await screen.findByRole("dialog"));
  expect(await prompt.findByRole("button", { name: "Leave workspace" })).toBeEnabled();
  expect(screen.queryByText("Stop new work")).toBeNull();
});

it.each([true, false])("reads back a lost browser reply once, organization %s", async organization => {
  response = 503;
  mapResponses(view => {
    if (view === "leave") return { ...leaving, owners: [], organization, conversation: "private", button: true };
    if (view === "identity") return null;
  });
  render(<QueryClientProvider client={client}>
    <LeaveDecision proposal="request" conversation="private" />
  </QueryClientProvider>);
  await userEvent.click(await screen.findByRole("button", { name: "Leave workspace" }));
  expect(await screen.findByText(organization ? /couldn’t confirm/ : "You left the workspace.")).toBeVisible();
  expect(seen.filter(path => path.includes("view=identity"))).toHaveLength(1);
  expect(actions).toHaveLength(1);
});

it("discards the selected successor when the review is stale", async () => {
  response = 412;
  mapResponses(view => view === "leave" ? { ...leaving, review: (actions.length ? "e" : "d").repeat(64) } : undefined);
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Leave workspace" }));
  const prompt = within(await screen.findByRole("dialog"));
  await userEvent.selectOptions(await prompt.findByRole("combobox"), "Jo");
  await userEvent.click(prompt.getByRole("button", { name: "Leave workspace" }));
  await userEvent.click(await prompt.findByRole("button", { name: "Refresh" }));
  expect(await prompt.findByRole("button", { name: "Leave workspace" })).toBeDisabled();
  expect(actions).toHaveLength(1);
});

it("lets the new payer consent to an archived agent and shows a remaining switch even if refreshing fails", async () => {
  role = "owner";
  let switched = false;
  mapResponses(view => {
    if (view === "workspace") return { ...place, owner: { type: "person", id: "first" } };
    if (view === "agents") return switched ? new Response(null, { status: 503 }) : { items: [
      { ...agent, state: "archived", enabled: false, revision: 6, switched_off: { reason: "new_owner" } },
    ] };
  });
  const read = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.init.method !== "POST") return read(args);
    switched = true;
    return Response.json({ ...agent, state: "archived", enabled: false, revision: 7, switched_off: { reason: "admin" } });
  };
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Turn on Editor" }));
  expect(await screen.findByText("An admin switched this agent off.")).toBeVisible();
  expect(screen.queryByText("Stop new work")).toBeNull();
});

it("lets an agent owner stop new work against the displayed revision", async () => {
  role = "member";
  mapResponses(view => view === "agents" ? { items: [{ ...agent, owner: person, revision: 9 }] } : undefined);
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Stop new work for Editor" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "switch_agent", agent: agent.id, revision: 9, enabled: false }]));
});

it("lists the facts an open work item has to report in plain words", async () => {
  location.item = item;
  mapResponses(view => view === "item" ? { ...entry, status: "working", expected_values: [
    { name: "pull_request", type: "number", description: "The number of the draft", required: true },
    { name: "priority", type: "choice", choices: ["high", "low"] },
  ] } : undefined);
  show();
  const section = (await screen.findByText("Facts to report")).closest("section")!;
  for (const text of ["When this work is done, its agent answers each of these.", "Pull request", "The number of the draft", "Priority", "high / low"]) {
    expect(within(section).getByText(text)).toBeVisible();
  }
  expect(within(section).getAllByText(/Optional/)).toHaveLength(1);
  expect(within(section).queryByText(/Number|pull_request|Not reported/)).toBeNull();
});

it("shows reported facts literally including zero, false and missing ones", async () => {
  location.item = item;
  mapResponses(view => {
    if (view === "item") return { ...entry, status: "completed", expected_values: [
      { name: "arrival", type: "future", description: "<a>Arrival</a>", required: true },
      { name: "priority", type: "choice", choices: ["high", "low"] },
    ], result: { summary: "Done", values: { arrival: "<b>Today</b>", price: 0, wasSent: false, PR_number: 7 } } };
  });
  show();
  const section = (await screen.findByText("Reported facts")).closest("section")!;
  for (const [name, value] of [["Arrival", "<b>Today</b>"], ["Priority", "Not reported"], ["Price", "0"], ["Was sent", "No"], ["PR number", "7"]] as const) {
    expect(within(section).getByText(name).closest("div")).toHaveTextContent(value);
  }
  expect(within(section).getByText("<a>Arrival</a>")).toBeVisible();
  expect(section.querySelector("a, b")).toBeNull();
});

it("ignores a workflow link when the personal feature is off", async () => {
  location.workflows = 1;
  show();
  const tabs = await screen.findByRole("navigation", { name: "Workspace view" });
  expect(within(tabs).getAllByRole("link")).toHaveLength(4);
  expect(screen.queryByText("Workflows")).toBeNull();
  expect(seen.some(path => path.includes("contract"))).toBe(false);
});

function enableWorkflows() {
  const user = useAuthStore.getState().user!;
  useAuthStore.setState({ user: { ...user, capabilities: { ...user.capabilities!,
    enabled_features: ["assistant:workspaces", "assistant:workspace-contracts"],
  } } });
}

it("opens workflows only for an enabled workspace reader", async () => {
  location.workflows = 1;
  enableWorkflows();
  show();
  expect(await screen.findByText("No workflows in this workspace yet.")).toBeVisible();
  expect(screen.getByRole("link", { name: "Workflows" })).toHaveAttribute("href", expect.stringContaining("workflows=1"));
  expect(seen.some(path => path.includes("view=contracts"))).toBe(true);
  expect(actions).toEqual([]);
});

it.each([
  [429, "stream_limit", "Live update limit reached. Retrying automatically."],
  [503, "unavailable", "Reconnecting"],
] as const)("shows the board stream status on Workflows after a %s response", async (status, error, message) => {
  enableWorkflows();
  location.workflows = 1;
  const original = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = request => request.endpoint.includes("/events?")
    ? Response.json({ error }, { status }) : original(request);
  show();
  expect(await screen.findByText(message)).toHaveAttribute("role", "status");
  expect(screen.getByRole("heading", { name: "Workflows" })).toHaveFocus();
});

it.each([true, false])("keeps choices exact and permits free text only on open questions (closed %s)", async closed => {
  const user = userEvent.setup();
  location.item = item;
  askKind = "question";
  questionFields = { choices: [" Yes ", "Later"], ...(closed && { closed }) };
  show();
  await user.click(await screen.findByRole("button", { name: "Answer" }));
  const dialog = within(await screen.findByRole("dialog"));
  if (closed) {
    expect(dialog.queryByRole("textbox")).toBeNull();
    expect(dialog.getByRole("button", { name: "Answer" })).toBeDisabled();
    await user.click(dialog.getByRole("button", { name: "Yes" }));
  } else {
    await user.click(dialog.getByRole("button", { name: "Later" }));
    const answer = dialog.getByRole("textbox");
    expect(answer).toHaveValue("Later");
    await user.clear(answer);
    await user.type(answer, "Tomorrow");
  }
  await user.click(dialog.getByRole("button", { name: "Answer" }));
  await waitFor(() => expect(actions).toContainEqual({ kind: "answer", ask: "ask_00000000000000000000000000", text: closed ? " Yes " : "Tomorrow" }));
});

it("shows a repeated goal once and keeps the full Markdown question in the answer dialog", async () => {
  location.item = item;
  askKind = "question";
  const text = "> Ready for review\n\n| Check | Result |\n| --- | --- |\n| Links | Passed |\n\n" +
    "![Preview](https://example.invalid/preview) <img src='ignored'>";
  planning = { goal: text, acceptance_criteria: ["Keep the references"] };
  questionFields = { text };
  show();
  const answer = await screen.findByRole("button", { name: "Answer" });
  expect(screen.getAllByText("Ready for review")).toHaveLength(1);
  expect(screen.getByText("Keep the references")).toBeVisible();
  await userEvent.click(answer);
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByRole("blockquote")).toHaveTextContent("Ready for review");
  expect(dialog.getByRole("table")).toHaveTextContent("LinksPassed");
  expect(dialog.getByText(/<img src='ignored'>/)).toBeVisible();
  expect(dialog.queryByRole("img")).toBeNull();
  expect(dialog.getByRole("textbox")).toBeVisible();
});

it("maps an unavailable workflow server to a retryable page with no sample fallback", async () => {
  enableWorkflows();
  location.workflows = 1;
  failing.contracts = 404;
  show();
  expect(await screen.findByRole("alert")).toHaveTextContent("Workflows are not available here.");
  expect(screen.queryByText("Write a text")).toBeNull();
  delete failing.contracts;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText("No workflows in this workspace yet.")).toBeVisible();
});

async function workflowAssignments() {
  enableWorkflows();
  location.workflows = 1;
  role = "owner";
  const { contracts, versions } = workflowExamples(workspace);
  location.contract = contracts[0]!.id;
  const v = versions[0]!;
  v.outline.roles[1]!.name = "review_id";
  v.approval = undefined;
  mapResponses(view => {
    if (view === "contract") return contracts[0];
    if (view === "contract_versions") return { items: [v] };
    if (view === "departments") return { items: [department, { ...second, routing: "unknown" }] };
    if (view === "members") return { items: [{ id: member, display_name: "Taylor", active: true, effective_role: "member" }] };
  });
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Approve" }));
  return within(screen.getByRole("dialog")).getAllByRole("combobox");
}

it("excludes departments with unknown routing from approval", async () => {
  const [, reviewer] = await workflowAssignments();
  expect(within(reviewer!).getByRole("option", { name: "Editorial" })).toBeInTheDocument();
  expect(within(reviewer!).queryByRole("option", { name: "Design" })).toBeNull();
});

it("keeps all assignments and marks the role named by Guild on an independence conflict", async () => {
  const [writer, reviewer, approver] = await workflowAssignments();
  const user = userEvent.setup();
  await user.selectOptions(writer!, member);
  await user.selectOptions(reviewer!, department.id);
  await user.selectOptions(approver!, member);
  const original = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = request => request.init.method === "POST"
    ? Response.json({ error: "not_independent", problems: [{ path: "/roles/review_id", reason: "not_independent" }] }, { status: 409 })
    : original(request);
  await user.click(screen.getByRole("button", { name: "Approve version" }));
  expect(await screen.findAllByText("Choose someone independent of the other role.")).toHaveLength(2);
  expect(reviewer).toHaveAccessibleDescription(/Choose someone independent/);
  expect(reviewer).toHaveAttribute("aria-invalid", "true");
  expect(writer).toHaveAttribute("aria-invalid", "false");
  expect(writer).toHaveValue(member);
  expect(reviewer).toHaveValue(department.id);
  expect(approver).toHaveValue(member);
});

function workflowRead(fixture: (view: string, params: URLSearchParams) => unknown) {
  enableWorkflows();
  location.workflows = 1;
  const { runs, versions, contracts, library } = workflowExamples(workspace);
  const current = runs[0]!;
  if (!location.contract) location.run = current.info.work_item_id;
  mapResponses((view, params) => {
    const custom = fixture(view, params);
    if (custom !== undefined) return custom;
    if (view === "contract") return contracts[0];
    if (view === "contract_versions") return { items: [versions[0]] };
    if (view === "contract_version") return versions[0];
    if (view === "built_in_contracts") return { items: library };
    if (view === "contract_run") return current.info;
    if (view === "contract_graph") return current.graph;
    if (view === "contract_history") return { items: current.history };
    if (view === "item") return { ...entry, id: current.info.work_item_id, title: current.title };
  });
  show();
}

const deniedWorkflow = "You don’t have access to this workspace or action.";
it("removes a prepared judge when only the owner's effective organization role drops", async () => {
  const { contracts } = workflowExamples(workspace);
  role = "owner";
  location.contract = contracts[0]!.id;
  location.version = 1;
  location.assign = "judge." + agent.id;
  let effective = "member";
  workflowRead(view => {
    if (view === "contract_versions") return { items: [{ ...reviewedHarness.version, contract_id: location.contract }] };
    if (view === "members") return { items: [{ id: member, display_name: "Taylor", active: true, role: "member", effective_role: effective }] };
    if (view === "agents") return { items: [{ ...agent, owner: person, supports: ["expected_values"] }] };
  });
  const judge = await screen.findByRole("combobox", { name: "judge" });
  await waitFor(() => expect(judge).toHaveValue(agent.id));
  effective = "viewer";
  await act(() => client.invalidateQueries());
  await waitFor(() => expect(judge).toHaveValue(""));
  expect(within(judge).queryByRole("option", { name: /Editor/ })).toBeNull();
  expect(judge).toBeDisabled();
});

it("links a waiting decision and a routing request to their own questions from one workspace read", async () => {
  const { graph } = workflowExamples(workspace).runs[0]!;
  const decision = graph.nodes.at(-1)!;
  const routing = graph.nodes[0]!;
  routing.state = "waiting";
  routing.waits_for = "unrouted";
  const routeAsk = "ask_00000000000000000000000002";
  const other = { type: "member", id: member.slice(0, -1) + "2" };
  workflowRead(view => {
    if (view === "contract_graph") return graph;
    if (view === "members") return { items: [{ ...other, active: true, display_name: "Project lead" }] };
    if (view === "waits") return { items: [
      { item: decision.work_item_id, kind: "question", id: decision.ask_id, to: person },
      { item: routing.work_item_id, kind: "routing", id: routeAsk, to: other },
    ] };
  });
  const mine = "Waiting for your decision";
  const theirs = /Project lead.*has to choose a worker/;
  expect(await screen.findByRole("link", { name: mine })).toHaveAttribute("href",
    expect.stringContaining(`item=${decision.work_item_id}&ask=${decision.ask_id}`));
  expect(await screen.findByRole("link", { name: theirs })).toHaveAttribute("href",
    expect.stringContaining(`item=${routing.work_item_id}&ask=${routeAsk}`));
  await userEvent.click(screen.getByRole("button", { name: "Step list" }));
  expect(screen.getByRole("link", { name: mine })).toBeVisible();
  expect(screen.getByRole("link", { name: theirs })).toBeVisible();
  expect(seen.filter(path => path.includes("view=waits"))).toHaveLength(1);
  expect(seen.some(path => path.includes("view=questions"))).toBe(false);
});

it("keeps the recipient’s name on a read-only run and ignores questions on completed steps", async () => {
  role = "viewer";
  const { graph } = workflowExamples(workspace).runs[0]!;
  const decision = graph.nodes.at(-1)!;
  workflowRead(view => {
    if (view === "waits") return { items: [
      { item: decision.work_item_id, kind: "question", id: decision.ask_id, to: person },
      { item: graph.nodes[0]!.work_item_id, kind: "routing", id: "ask_00000000000000000000000002", to: person },
    ] };
  });
  expect(await screen.findByRole("link", { name: /Taylor.*has to decide/ })).toBeVisible();
  expect(screen.queryByText("Waiting for your decision")).toBeNull();
  expect(screen.queryByText(/choose a worker/)).toBeNull();
});

it.each([
  ["work", 403, deniedWorkflow], ["contract", 403, deniedWorkflow], ["contract_run", 403, deniedWorkflow],
  ["contract", 404, "Workflow not found."], ["contract_versions", 404, "Workflow not found."],
  ["contract_run", 404, "Run not found."], ["contract_version", 404, "Version not found."],
] as const)("distinguishes workflow access and missing records for %s (%i)", async (view, status, message) => {
  if (view === "contract" || view === "contract_versions") location.contract = workflowExamples(workspace).contracts[0]!.id;
  workflowRead(name => name === view ? Response.json({ error: "refused" }, { status }) : undefined);
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
});

it("loads older workflow versions beside the version selector", async () => {
  const { versions, contracts } = workflowExamples(workspace);
  location.contract = contracts[0]!.id;
  workflowRead((view, params) => {
    if (view === "contract_versions") return params.has("cursor")
      ? { items: [{ ...versions[0], number: 2 }] } : { items: [versions[0]], next_cursor: "next" };
  });
  await userEvent.click(await screen.findByRole("button", { name: "Load more versions" }));
  expect(await screen.findByRole("option", { name: "Version 2" })).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Load more versions" })).toBeNull();
});

it("pages history and questions independently beside the run sections", async () => {
  const [first, second] = workflowExamples(workspace).runs[0]!.history;
  const reads: string[] = [];
  workflowRead((view, params) => {
    if (view === "contract_history") {
      if (!params.has("cursor")) return { items: [first], next_cursor: "older" };
      reads.push(view);
      return { items: [second] };
    }
    if (view === "waits") {
      const page = Number(params.get("cursor")) + 1;
      if (page === 6) reads.push(view);
      return { items: [], next_cursor: page < 6 ? String(page) : null };
    }
  });
  const history = (await screen.findByText("History")).closest("section")!;
  const questions = await screen.findByRole("button", { name: "Load more questions and reviews" });
  expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
  await userEvent.click(within(history).getByRole("button", { name: "Load more history" }));
  expect(await within(history).findByText(/Details removed/)).toBeVisible();
  expect(reads).toEqual(["contract_history"]);
  await userEvent.click(questions);
  await waitFor(() => expect(reads).toEqual(["contract_history", "waits"]));
});

it.each([[403, deniedWorkflow], [404, "Run not found."]] as const)("hides earlier rows on a refused workflow history read (%i)", async (status, message) => {
  const [first] = workflowExamples(workspace).runs[0]!.history;
  workflowRead((view, params) => {
    if (view === "contract_history") return params.has("cursor") ? Response.json({ error: "refused" }, { status })
      : { items: [first], next_cursor: "more" };
  });
  expect(await screen.findByText(/#1 · Started/)).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Load more history" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  expect(screen.queryByText(/#1 · Started/)).toBeNull();
  expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
});

it.each([[403, deniedWorkflow], [404, "Run not found."]] as const)("describes verify refusals (%i)", async (status, message) => {
  workflowRead(name => name === "contract_verification" ? Response.json({ error: "refused" }, { status }) : undefined);
  await userEvent.click(await screen.findByRole("button", { name: "Verify history" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
});

it("keeps history rows through a failed Load more and retries the same cursor", async () => {
  const rows = workflowExamples(workspace).runs[0]!.history;
  let attempts = 0;
  workflowRead((view, params) => {
    if (view !== "contract_history") return;
    if (!params.has("cursor")) return { items: rows.slice(0, 1), next_cursor: "more" };
    if (params.get("cursor") === "more" && ++attempts === 3) return { items: rows.slice(1) };
    return Response.json({}, { status: 503 });
  });
  await userEvent.click(await screen.findByRole("button", { name: "Load more history" }));
  const retry = await screen.findByRole("button", { name: "Retry" }, { timeout: 3000 });
  expect(screen.getByText(/#1 · Started/)).toBeVisible();
  await userEvent.click(retry);
  expect(await screen.findByText(/Details removed/)).toBeVisible();
  expect(screen.getByText(/#1 · Started/)).toBeVisible();
  expect(attempts).toBe(3);
});

it.each(["run", "check", "decide"])("omits the agent warning for unassignable workflow %s items", async kind => {
  enableWorkflows();
  location.item = item;
  const { info } = workflowExamples(workspace).runs[0]!;
  planning = kind === "run" ? { contract: { ...info, head: info.head.number } }
    : { step: { run_item_id: info.work_item_id, kind, number: 1, name: "Step" } };
  mapResponses(view => view === "work" ? { items: [{ ...entry, ...planning }], as_of: position } : undefined);
  show();
  expect(await screen.findByText("Goal")).toBeVisible();
  expect(screen.queryAllByText(/No one will start this work/)).toHaveLength(0);
});

function showClosedDecision(numbered: "item" | "node" | "both") {
  enableWorkflows();
  role = "owner";
  location.item = item;
  status = "waiting";
  pausedRun = "run_00000000000000000000000001";
  const { runs, versions, library } = workflowExamples(workspace);
  const current = runs[0]!;
  const node = current.graph.nodes.at(-1)!;
  node.work_item_id = item;
  node.ask_id = "ask_00000000000000000000000000";
  const step = versions[0]!.outline.steps.find(s => s.release)!.number;
  if (numbered !== "item") node.step = step;
  planning = { revision: 2, step: { run_item_id: current.info.work_item_id, number: node.number,
    step: numbered === "node" ? undefined : step, version: current.info.version, kind: "decide", name: "Earlier display name" } };
  askKind = "question";
  questionFields = { closed: true, choices: node.options, text: "Approve the text" };
  const original = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = request => {
    if (request.endpoint.includes("view=built_in_contracts")) return Response.json({ items: library });
    if (request.endpoint.includes("view=contract_graph")) return Response.json(current.graph);
    if (request.endpoint.includes("view=contract_version")) return Response.json(versions[0]);
    return original(request);
  };
  show();
  return node;
}

it.each(["item", "node"] as const)("checks the name when only the %s has an outline step number", async numbered => {
  showClosedDecision(numbered);
  const answer = await screen.findByRole("button", { name: "Answer" });
  await waitFor(() => expect(client.isFetching()).toBe(0));
  await userEvent.click(answer);
  const dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByRole("button", { name: "Approve" })).toBeVisible();
  expect(screen.queryAllByText(/Continues with/)).toHaveLength(0);
});

it("marks the exact releasing choice on a closed decision and hides refused operations", async () => {
  const node = showClosedDecision("both");
  expect(await screen.findByText(/Continues with .*Approve/)).toBeVisible();
  expect(screen.queryByText("Resume work")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Answer" }));
  const dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByText(/Continues with .*Approve/)).toBeVisible();
  expect(dialog.queryByRole("textbox")).toBeNull();
  onTestFinished(async () => { await appI18n.changeLanguage("en"); });
  await act(async () => { await appI18n.changeLanguage("zh-CN"); });
  expect(await dialog.findByText(/选择.*批准.*后继续/)).toBeVisible();
  expect(dialog.getByText("批准文稿")).toBeVisible();
  await userEvent.click(dialog.getByRole("button", { name: "批准" }));
  await userEvent.click(dialog.getByRole("button", { name: "回答" }));
  await waitFor(() => expect(actions).toContainEqual({ kind: "answer", ask: node.ask_id, text: "Approve" }));
});

it("keeps title edits but drops assignment, goal, criteria and restarts for a workflow run", async () => {
  role = "owner";
  location.item = item;
  const { info } = workflowExamples(workspace).runs[0]!;
  planning = { revision: 2, edit_work: "active", contract: { ...info, head: info.head.number } };
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Edit" }));
  const dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByLabelText("Title")).toBeVisible();
  expect(dialog.queryByLabelText("Goal")).toBeNull();
  expect(dialog.queryByText("Add criterion")).toBeNull();
  expect(dialog.queryByRole("checkbox")).toBeNull();
  expect(screen.queryByText("Assign work")).toBeNull();
});

it("sends typed workflow inputs through the page route and reuses only an uncertain request key", async () => {
  enableWorkflows();
  const board = { workspace, user: useAuthStore.getState().user!.id, revision: getAssistantIdentityRevision() };
  const { result } = renderHook(() => useWorkflows(board, {}, []), {
    wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
  });
  await waitFor(() => expect(result.current.data).toBeDefined());
  const id = workflowExamples(workspace).contracts[0]!.id;
  const command = { kind: "start", id, number: 1, needs: { "draft.v1": false, copies: 0, topic: "private input" } } as const;
  response = 503;
  await expect(result.current.change(command)).rejects.toThrow();
  expect(sessionStorage.getItem("nyxid:pending-work:v1")).not.toContain("private input");
  expect(seen).toContain("/assistant/nyxagent/workspaces");
  expect(actions).toEqual([{ kind: "workflow", command }]);
  response = 200;
  await act(async () => { expect(await result.current.change(command)).toBe(item); });
  expect(keys[0]).toBeTruthy();
  expect(keys[1]).toBe(keys[0]);
  await act(async () => { await result.current.change(command); });
  expect(keys[2]).not.toBe(keys[0]);
  const stale = result.current;
  login(board.user);
  await expect(stale.change(command)).rejects.toMatchObject({ name: "AbortError" });
  enableWorkflows();
  login("another-account");
  await expect(stale.change(command)).rejects.toMatchObject({ name: "AbortError" });
  expect(actions).toHaveLength(3);
});

it("keeps command agents out of ordinary assignments even when may_start permits work", async () => {
  location.item = item;
  role = "owner";
  mapResponses(view => view === "agents" ? { items: [agent, { ...pixel, supports: ["commands"], capabilities: ["command:check"] }] } : undefined);
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Assign work" }));
  const dialog = within(await screen.findByRole("dialog"));
  expect(await dialog.findByRole("option", { name: /Editor/ })).toBeInTheDocument();
  expect(dialog.queryByRole("option", { name: /Pixel/ })).toBeNull();
});

it("opens a direct run with its own title, retries history separately and reloads before verifying", async () => {
  enableWorkflows();
  location.workflows = 1;
  const current = workflowExamples(workspace).runs[0]!;
  location.run = current.info.work_item_id;
  const original = globalThis.__nyxidAssistantHttpMock!;
  const order: string[] = [];
  let versionUnavailable = true;
  let unavailable = true;
  globalThis.__nyxidAssistantHttpMock = request => {
    const url = new URL(request.endpoint, "http://localhost");
    const view = url.searchParams.get("view") ?? "";
    if (view === "contract_version") return versionUnavailable ? Response.json({}, { status: 503 })
      : Response.json(workflowExamples(workspace).versions[0]);
    if (url.searchParams.get("item") === current.info.work_item_id) {
      order.push(view);
      if (view === "item") return Response.json({ ...entry, id: location.run, title: "New run title" });
      if (view === "contract_run") return Response.json(current.info);
      if (view === "contract_graph") return Response.json(current.graph);
      if (view === "contract_history") return unavailable ? Response.json({ error: "unavailable" }, { status: 503 })
        : Response.json({ items: current.history });
      if (view === "contract_verification") return Response.json(current.verification);
    }
    return original(request);
  };
  show();
  expect(await screen.findByRole("heading", { name: "New run title" })).toBeVisible();
  expect(screen.getByText("Live")).toHaveAttribute("role", "status");
  expect(await screen.findByText(/History · Couldn’t load workflows/, {}, { timeout: 3000 })).toBeVisible();
  expect(screen.getByRole("button", { name: /Waiting for a decision/ })).toBeVisible();
  const failed = await screen.findByText(/Version · Couldn’t load workflows/, {}, { timeout: 3000 });
  versionUnavailable = false;
  await userEvent.click(within(failed).getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(failed).not.toBeInTheDocument());
  expect(screen.queryByText(/Continues with/)).toBeNull();
  unavailable = false;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText(/Details removed/)).toBeVisible();
  order.length = 0;
  await userEvent.click(screen.getByRole("button", { name: "Verify history" }));
  expect(await screen.findByText("The history does not match.")).toBeVisible();
  expect(order).toEqual(["contract_run", "contract_graph", "contract_verification"]);
});

it.each([
  ["member", "active", true, false], ["admin", "active", true, true], ["owner", "active", true, true],
  ["viewer", "active", false, false], ["admin", "archived", false, false], ["owner", "stopped", false, false],
] as const)("workflow permissions and status for %s in %s", async (access, state, write, manage) => {
  enableWorkflows();
  role = access;
  location.workflows = 1;
  const { contracts, versions } = workflowExamples(workspace);
  location.contract = contracts[0]!.id;
  mapResponses(view => {
    if (view === "workspace") return { ...place, state: state === "archived" ? "archived" : "active",
      stopped: state === "stopped" ? stopped : undefined };
    if (view === "contract") return contracts[0];
    if (view === "contract_versions") return { items: [versions[0]] };
  });
  show();
  expect(await screen.findByRole("heading", { name: "Write a text" })).toHaveFocus();
  if (state === "archived") expect(screen.getByText(/Organization .* Archived/)).toBeVisible();
  if (state === "stopped") expect(screen.getByText(/workspace is stopped by a platform administrator/)).toBeVisible();
  await waitFor(() => expect(screen.queryByText(/Roles · Loading/)).toBeNull());
  for (const name of ["Change assignments", "Revoke approval", "Start workflow"]) {
    expect(!!screen.queryByRole("button", { name })).toBe(name === "Start workflow" ? write : manage);
  }
});

it("hides Load more after a full page when the next pages contain no workflows or runs", async () => {
  enableWorkflows();
  location.workflows = 1;
  const { contracts, runs } = workflowExamples(workspace);
  const { info } = runs[0]!;
  const rows = Array.from({ length: 30 }, (_, i) => ({ ...entry, id: "wrk_" + String(i + 1).padStart(26, "0"),
    title: "Run " + i, contract: { ...info, head: info.head.number } }));
  mapResponses((view, params) => {
    if (view === "contracts") return params.has("cursor") ? { items: [] } : { items: contracts, next_cursor: "end" };
    if (view === "work") return params.has("cursor") ? { items: [entry] } : { items: rows, next_cursor: "older" };
  });
  show();
  expect(await screen.findByText("Run 29")).toBeVisible();
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
});

function workflowRuns() {
  return workflowExamples(workspace).runs.map(({ info, title }) => ({ ...entry, id: info.work_item_id, title,
    contract: { ...info, head: info.head.number } }));
}

it("names a recent workflow outside the directory without borrowing the current check agent", async () => {
  enableWorkflows();
  location.workflows = 1;
  const { contracts, versions } = workflowExamples(workspace);
  const [run] = workflowRuns();
  versions[0]!.approval!.checks = { test: agent.id };
  mapResponses(view => {
    if (view === "contracts") return { items: [] };
    if (view === "contract") return contracts[0];
    if (view === "contract_version") return versions[0];
    if (view === "work") return { items: [run] };
    if (view === "agents") return { items: [agent] };
  });
  show();
  expect(await screen.findByRole("button", { name: /Reading room guide.*Write a text/ })).toBeVisible();
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(screen.queryByText(/Checks by/)).toBeNull();
  expect(screen.getByText("No workflows in this workspace yet.")).toBeVisible();
});

it("uses the IDs on otherwise identical recent runs when their names cannot load", async () => {
  enableWorkflows();
  location.workflows = 1;
  const first = workflowRuns()[0]!;
  const items = ["10001", "20001"].map(end => ({ ...first, id: first.id.slice(0, -5) + end,
    contract: { ...first.contract, contract_id: first.contract.contract_id.slice(0, -5) + end } }));
  mapResponses(view => {
    if (view === "contracts") return { items: [] };
    if (view === "contract") return Response.json({}, { status: 404 });
    if (view === "work") return { items };
  });
  show();
  const runs = await screen.findAllByRole("button", { name: /Reading room guide/ });
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(runs).toHaveLength(2);
  items.forEach((row, i) => expect(runs[i]).toHaveTextContent(row.contract.contract_id));
});

it("compares directory copies on a loaded second page before showing it", async () => {
  enableWorkflows();
  location.workflows = 1;
  const { contracts, versions } = workflowExamples(workspace);
  const c = contracts[0]!;
  const other = { ...c, id: c.id.slice(0, -5) + "10001" };
  const first = workflowRuns()[0]!;
  const reads: string[] = [];
  mapResponses((view, params) => {
    if (view === "contracts") return params.has("cursor") ? { items: [other] } : { items: [c], next_cursor: "second" };
    if (view === "work") return { items: [{ ...first, contract: { ...first.contract, contract_id: other.id } }] };
    if (view === "contract") { reads.push(view); return Response.json({}, { status: 404 }); }
    if (view === "contract_version") return { ...versions[0], contract_id: params.get("contract") };
  });
  show();
  const more = await screen.findByRole("button", { name: "Load more" });
  expect(await screen.findByRole("button", { name: /Reading room guide.*Write a text.*10001/ })).toBeVisible();
  expect(screen.getByRole("button", { name: /Write a text.*approved/ })).toHaveTextContent("00001");
  expect(reads).toEqual([]);
  await userEvent.click(more);
  await waitFor(() => expect(screen.getAllByRole("button", { name: /Write a text.*approved/ })).toHaveLength(2));
  expect(screen.getAllByRole("button", { name: /Write a text.*approved/ })[1]).toHaveTextContent("10001");
});

it("keeps 30 recent workflow names visible and reads each once through five directory pages", async () => {
  enableWorkflows();
  location.workflows = 1;
  const example = workflowExamples(workspace).contracts[2]!;
  const first = workflowRuns()[0]!;
  const row = (n: number) => ({ ...example, id: "ctr_" + String(n).padStart(26, "0"), name: "Workflow " + n });
  const last = Array.from({ length: 30 }, (_, i) => row(i + 5));
  const runs = last.map(c => ({ ...first, id: c.id.replace("ctr_", "wrk_"),
    contract: { ...first.contract, contract_id: c.id } }));
  const reads: string[] = [];
  const pages: number[] = [];
  let resume: () => void;
  mapResponses((view, params) => {
    if (view === "work") return { items: runs, as_of: position };
    if (view === "contract") {
      const id = params.get("contract")!;
      reads.push(id);
      return last.find(c => c.id === id);
    }
    if (view === "contracts") {
      const page = Number(params.get("cursor") ?? 1);
      pages.push(page);
      const data = page === 5 ? { items: last } : { items: [row(page)], next_cursor: String(page + 1) };
      if (page <= 2) return data;
      return new Promise<Response>(resolve => { resume = () => resolve(Response.json(data)); });
    }
  });
  show();
  const names = () => screen.queryAllByText(/^Workflow \d+$/).map(node => node.textContent);
  const expected = last.map(c => c.name);
  await waitFor(() => expect(names()).toEqual(expect.arrayContaining(expected)));
  for (const page of [3, 4, 5]) {
    await userEvent.click(await screen.findByRole("button", { name: "Load more" }));
    await waitFor(() => expect(pages.at(-1)).toBe(page));
    expect.soft(names()).toEqual(expect.arrayContaining(expected));
    resume!();
    await waitFor(() => expect(client.isFetching()).toBe(0));
    await waitFor(() => expect(names()).toEqual(expect.arrayContaining(expected)));
  }
  expect(pages).toEqual([1, 2, 3, 4, 5]);
  expect.soft(reads).toHaveLength(30);
  expect(reads.sort()).toEqual(last.map(c => c.id));
});

it.each(["start", "run", "unavailable", "incomplete"])("keeps the copy ID on a direct workflow link (%s)", async mode => {
  const { contracts, versions } = workflowExamples(workspace);
  const c = contracts[0]!;
  const other = { ...c, id: c.id.slice(0, -5) + "10001" };
  const v = versions[0]!;
  v.approval!.checks = { test: agent.id };
  if (mode === "start" || mode === "unavailable") location.contract = c.id;
  workflowRead((view, params) => {
    if (view === "contracts" && mode === "incomplete") return { items: [c], next_cursor: "more" };
    if (view === "contracts") return mode === "unavailable" ? Response.json({}, { status: 500 }) : { items: [c, other] };
    if (view === "contract_versions") return { items: [v] };
    if (view === "contract_version") return { ...v, contract_id: params.get("contract") };
    if (view === "agents") return { items: [agent] };
  });
  if (mode === "run" || mode === "incomplete") {
    const title = await screen.findByRole("heading", { name: "Reading room guide" });
    await waitFor(() => expect(title.nextElementSibling).toHaveTextContent(mode === "incomplete" ? c.id : /00001 · Version 1/));
    expect(title.nextElementSibling).not.toHaveTextContent(/Checks by/);
  } else {
    const suffix = mode === "unavailable" ? new RegExp("Checks by .*Editor.* · " + c.id + "$") : /Checks by .*Editor.* · 00001$/;
    expect(await screen.findByText(suffix)).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "Start workflow" }));
    expect(screen.getByRole("dialog")).toHaveAccessibleDescription(mode === "unavailable" ? /0001 · Version/ : /00001 · Version/);
  }
});

it("offers another run only after finding it beyond ordinary work", async () => {
  enableWorkflows();
  location.workflows = 1;
  const [first, last] = workflowRuns();
  mapResponses((view, params) => {
    if (view !== "work") return;
    switch (params.get("cursor")) {
      case "older": return { items: [entry], next_cursor: "last" };
      case "last": return { items: [last] };
      default: return { items: [first], next_cursor: "older" };
    }
  });
  show();
  const more = await screen.findByRole("button", { name: "Load more" });
  expect(screen.queryByText(last!.title)).toBeNull();
  await userEvent.click(more);
  expect(await screen.findByText(last!.title)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
});

it("offers a returned page of workflows and stops at the end", async () => {
  enableWorkflows();
  location.workflows = 1;
  const { contracts } = workflowExamples(workspace);
  mapResponses((view, params) => {
    if (view === "contracts") return params.has("cursor") ? { items: contracts.slice(1) }
      : { items: contracts.slice(0, 1), next_cursor: "second" };
  });
  show();
  const more = await screen.findByRole("button", { name: "Load more" });
  expect(screen.queryByText("Prepare a brief")).toBeNull();
  await userEvent.click(more);
  expect(await screen.findByText("Prepare a brief")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
});

it("pauses after five pages of unrelated work and can look further for a run", async () => {
  enableWorkflows();
  location.workflows = 1;
  const [run] = workflowRuns();
  const pages: number[] = [];
  mapResponses((view, params) => {
    if (view !== "work") return;
    const page = Number(params.get("cursor"));
    pages.push(page);
    return page === 6 ? { items: [run] } : { items: [entry], next_cursor: String(page + 1) };
  });
  show();
  const search = await screen.findByRole("button", { name: "Check for more results" });
  expect(pages).toEqual([0, 1, 2, 3, 4, 5]);
  expect(screen.queryByText("No recent runs.")).toBeNull();
  expect(screen.getByText("No runs found so far. There are more pages to check.")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
  await userEvent.click(search);
  expect(await screen.findByText(run!.title)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Check for more results" })).toBeNull();
});

it("keeps a resumed search busy until the last page rules out any runs", async () => {
  enableWorkflows();
  location.workflows = 1;
  let finish!: (response: Response) => void;
  const last = new Promise<Response>(resolve => { finish = resolve; });
  mapResponses((view, params) => {
    if (view !== "work") return;
    const page = Number(params.get("cursor"));
    return page === 7 ? last : { items: [entry], next_cursor: String(page + 1) };
  });
  show();
  const search = { name: "Check for more results" };
  await userEvent.click(await screen.findByRole("button", search));
  await waitFor(() => expect(seen.some(path => path.includes("cursor=7"))).toBe(true));
  expect(screen.getByRole("button", search)).toHaveAttribute("aria-busy", "true");
  expect(screen.queryByText("No recent runs.")).toBeNull();
  finish(Response.json({ items: [] }));
  expect(await screen.findByText("No recent runs.")).toBeVisible();
  expect(screen.queryByRole("button", search)).toBeNull();
});

it("shows the next run after a paused search even when the first page had a run", async () => {
  enableWorkflows();
  location.workflows = 1;
  const [first, last] = workflowRuns();
  mapResponses((view, params) => {
    if (view !== "work") return;
    const page = Number(params.get("cursor"));
    return page === 6 ? { items: [last] } : { items: [page ? entry : first], next_cursor: String(page + 1) };
  });
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Check for more results" }));
  expect(await screen.findByText(last!.title)).toBeVisible();
  expect(screen.getByText(first!.title)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
});

it("keeps a paused workflow search separate from more runs and reports an empty directory only at the end", async () => {
  enableWorkflows();
  location.workflows = 1;
  const [first, last] = workflowRuns();
  mapResponses((view, params) => {
    const page = Number(params.get("cursor"));
    if (view === "contracts") return { items: [], next_cursor: page < 6 ? String(page + 1) : null };
    if (view === "work") return page ? { items: [last] } : { items: [first], next_cursor: "1" };
  });
  show();
  const more = await screen.findByRole("button", { name: "Load more" });
  const search = await screen.findByRole("button", { name: "Check for more results" });
  expect(screen.queryByText("No workflows in this workspace yet.")).toBeNull();
  expect(screen.getByText("No workflows found so far. There are more pages to check.")).toBeVisible();
  await userEvent.click(search);
  expect(await screen.findByText("No workflows in this workspace yet.")).toBeVisible();
  expect(screen.queryByText(last!.title)).toBeNull();
  await userEvent.click(more);
  expect(await screen.findByText(last!.title)).toBeVisible();
});

it("keeps a failed task list cursor out of Workflows", async () => {
  enableWorkflows();
  let cursor = "more-work";
  mapResponses((view, params) => {
    if (view !== "work") return;
    if (params.get("cursor") === "more-work") return Response.json({}, { status: 503 });
    if (params.get("cursor") === "older-runs") return { items: [] };
    return { items: [entry], as_of: position, next_cursor: cursor };
  });
  const app = show();
  await userEvent.click(await screen.findByRole("button", { name: "Load more" }));
  await screen.findByRole("button", { name: "Retry" }, { timeout: 3000 });
  cursor = "older-runs";
  location.workflows = 1;
  app.rerender(<QueryClientProvider client={client}><WorkspacesPage /></QueryClientProvider>);
  expect(await screen.findByText("No recent runs.")).toBeVisible();
  expect(seen.some(path => path.includes("cursor=older-runs"))).toBe(true);
  expect(screen.queryByRole("alert")).toBeNull();
});

it("can retry recent work without hiding the workflow directory", async () => {
  enableWorkflows();
  location.workflows = 1;
  failing.work = 503;
  show();
  expect(await screen.findByText("No workflows in this workspace yet.")).toBeVisible();
  expect(await screen.findByRole("alert", {}, { timeout: 3000 })).toHaveTextContent("Recent runs");
  expect(screen.queryByText("No recent runs.")).toBeNull();
  delete failing.work;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText("No recent runs.")).toBeVisible();
});

it("keeps the contract list readable while the built-in library is unavailable", async () => {
  enableWorkflows();
  location.workflows = 1;
  const rows = workflowExamples(workspace);
  failing.built_in_contracts = 404;
  mapResponses(view => view === "contracts" ? { items: rows.contracts } : view === "contract_version" ? rows.versions[0] : undefined);
  show();
  expect(await screen.findByRole("button", { name: /Write a text Version 1 approved/ })).toBeVisible();
  expect(await screen.findByText(/Templates you can add · Workflows are not available/)).toBeVisible();
});

it("keeps the view tabs in a row of their own in every view", async () => {
  mapResponses(() => undefined);
  show();
  const tabs = await screen.findByRole("navigation", { name: "Workspace view" });
  expect(tabs.parentElement).toHaveClass("w-full");
  expect(within(tabs.parentElement!).queryAllByRole("button")).toHaveLength(0);
});

it("leaves untrusted content as text and makes a viewer read-only", async () => {
  role = "viewer";
  status = "waiting";
  pausedRun = "run_00000000000000000000000001";
  location.item = item;
  show();
  expect(await screen.findByText(entry.goal)).toBeVisible();
  expect(screen.queryByRole("img")).toBeNull();
  expect(screen.queryByText("Add comment")).toBeNull();
  expect(screen.queryByText("Cancel work")).toBeNull();
  expect(screen.queryByText("Accept result")).toBeNull();
  expect(screen.queryByText("Resume work")).toBeNull();
});

it.each([
  [member, "Waiting for you"],
  [member.slice(0, -1) + "1", "Waiting for Former"],
])("identifies whose decision is pending for %s without offering a restart", async (owner, label) => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (args) => args.endpoint.includes("view=agents")
    ? Response.json({ items: [{ ...agent, owner: {type: "member", id: owner} }] })
    : request(args);
  location.item = item;
  status = "waiting";
  planning = { assignee: {type: "agent", id: agent.id}, waiting_for: { type: "authorization", reason: "Waiting for you" } };
  show();
  expect(await screen.findByText(label)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Resume work" })).toBeNull();
});

it("confirms a deliberate restart for the exact interrupted run and clears a stale confirmation", async () => {
  const user = userEvent.setup();
  location.item = item;
  status = "waiting";
  pausedRun = "run_00000000000000000000000001";
  show();
  const resume = { name: "Resume work" };
  await user.click(await screen.findByRole("button", resume));
  expect(screen.getByRole("dialog")).toHaveTextContent("Starting again may repeat those actions");
  expect(actions).toHaveLength(0);
  pausedRun = "run_00000000000000000000000002";
  await act(() => client.invalidateQueries());
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(actions).toHaveLength(0);
  await user.click(await screen.findByRole("button", resume));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", resume));
  await waitFor(() => expect(actions).toEqual([{ kind: "resume", item, run: pausedRun }]));
});

it("shows the organization payer and keeps a single action key on retry", async () => {
  const user = userEvent.setup();
  role = "member";
  show();
  await user.click(await screen.findByRole("button", { name: "Create work" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.type(dialog.getByLabelText("Title"), "Review");
  await user.type(dialog.getByLabelText("Goal"), "Review the release.");
  await user.selectOptions(dialog.getByRole("combobox"), agent.id);
  expect(dialog.getByText(/organization pays/)).toBeVisible();
  response = 503;
  await user.click(dialog.getByRole("button", { name: "Create work" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent("Workspaces cannot be reached right now");
  await user.click(dialog.getByRole("button", { name: "Create work" }));
  await waitFor(() => expect(keys).toHaveLength(2));
  expect(keys[0]).toBeTruthy();
  expect(keys[1]).toBe(keys[0]);
});

async function submitFromNewPage(status: number, goal = "Private request") {
  const view = show();
  const user = userEvent.setup();
  const button = { name: "Create work" };
  await user.click(await screen.findByRole("button", button));
  const dialog = within(screen.getByRole("dialog"));
  await user.type(dialog.getByLabelText("Title"), "Private title");
  await user.type(dialog.getByLabelText("Goal"), goal);
  response = status;
  await user.click(dialog.getByRole("button", button));
  if (status === 200) await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  else await dialog.findByRole("alert");
  view.unmount();
  client.clear();
  return keys.at(-1);
}

it("keeps the open work key across reload and clears it on a definite reply", async () => {
  const lost = await submitFromNewPage(0);
  expect(lost).toBeTruthy();
  expect(await submitFromNewPage(503)).toBe(lost);
  const saved = sessionStorage.getItem("nyxid:pending-work:v1");
  expect(saved).toContain(lost);
  for (const value of ["Private", "first", workspace]) expect(saved).not.toContain(value);
  expect(await submitFromNewPage(409)).toBe(lost);
  expect(sessionStorage.getItem("nyxid:pending-work:v1")).toBeNull();
  const retry = await submitFromNewPage(503);
  expect(retry).not.toBe(lost);
  expect(await submitFromNewPage(200)).toBe(retry);
  expect(sessionStorage.getItem("nyxid:pending-work:v1")).toBeNull();
});

it("separates unfinished work by account and exact request and expires old keys", async () => {
  const original = await submitFromNewPage(503);
  expect(await submitFromNewPage(503, "Changed")).not.toBe(original);
  login("second");
  expect(await submitFromNewPage(503)).not.toBe(original);
  login("first");
  expect(await submitFromNewPage(503)).toBe(original);
  const clock = vi.spyOn(Date, "now").mockReturnValue(Date.now() + 11 * 60_000);
  try {
    expect(await submitFromNewPage(503)).not.toBe(original);
  } finally {
    clock.mockRestore();
  }
});

it("renews a positioned board without rereading it and still handles changes and missing positions", async () => {
  vi.useFakeTimers();
  try {
    const view = show();
    const tick = () => act(async () => { await vi.advanceTimersByTimeAsync(500); });
    await tick();
    const initial = [...seen];
    for (let i = 0; i < 13; i++) {
      event("live");
      await tick();
    }
    expect(seen).toEqual(initial);
    event("changed", next);
    await tick();
    expect(seen.filter(url => url.includes("view=work&"))).toHaveLength(2);
    event("gap");
    event("live");
    await tick();
    expect(seen.filter(url => url.includes("view=work&"))).toHaveLength(3);
    expect(seen.filter(url => url.includes("view=mine"))).toHaveLength(3);
    view.unmount();
  } finally {
    vi.useRealTimers();
  }
});

it("backs off after stream limits, pauses hidden retries and refreshes only on recovery", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  let attempts = 0;
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.endpoint.includes("/events?") && ++attempts <= 3) {
      return Response.json({ error: "stream_limit" }, { status: 429 });
    }
    return request(args);
  };
  vi.useFakeTimers();
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
  const random = vi.spyOn(Math, "random").mockReturnValue(0.5);
  try {
    const view = show();
    const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    await tick(500);
    expect(screen.getByText(/Live update limit reached/)).toBeVisible();
    await tick(30_000);
    expect(attempts).toBe(1);
    await tick(4_000);
    expect(attempts).toBe(2);
    await tick(65_000);
    expect(attempts).toBe(2);
    await tick(3_000);
    expect(attempts).toBe(3);
    hidden.mockReturnValue(true);
    document.dispatchEvent(new Event("visibilitychange"));
    await tick(600_000);
    expect(attempts).toBe(3);
    expect(seen.filter(url => url.includes("view=work&"))).toHaveLength(1);
    expect(seen.filter(url => url.includes("view=mine"))).toHaveLength(1);
    hidden.mockReturnValue(false);
    document.dispatchEvent(new Event("visibilitychange"));
    await tick(500);
    expect(screen.getByText("Live")).toBeVisible();
    expect(attempts).toBe(4);
    expect(seen.filter(url => url.includes("view=work&"))).toHaveLength(2);
    expect(seen.filter(url => url.includes("view=mine"))).toHaveLength(2);
    view.unmount();
  } finally {
    hidden.mockRestore();
    random.mockRestore();
    vi.useRealTimers();
  }
});

it("closes a silent stream after 15 seconds and resumes without timing out an idle live stream", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  const attempts: string[] = [];
  const cancel = vi.fn();
  let first: AbortSignal | null | undefined;
  globalThis.__nyxidAssistantHttpMock = (args) => {
    if (args.endpoint.includes("/events?")) {
      attempts.push(args.endpoint);
      if (attempts.length === 1) {
        first = args.init.signal;
        return new Response(new ReadableStream({
          start(c) { c.enqueue(new TextEncoder().encode(": keep-alive\n\n")); }, cancel,
        }), { headers: { "content-type": "text/event-stream" } });
      }
    }
    return request(args);
  };
  vi.useFakeTimers();
  try {
    const view = show();
    const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    await tick(100);
    expect(screen.getByText("Connecting…")).toBeVisible();
    expect(first?.aborted).toBe(false);
    await tick(14_800);
    expect(cancel).not.toHaveBeenCalled();
    await tick(200);
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(first?.aborted).toBe(true);
    expect(screen.getByText("Reconnecting")).toBeVisible();
    await tick(1000);
    expect(attempts[0]).toContain(`after=${position}`);
    expect(attempts).toEqual([attempts[0], attempts[0]]);
    expect(screen.getByText("Live")).toBeVisible();
    await tick(45_000);
    expect(signal?.aborted).toBe(false);
    expect(attempts).toHaveLength(2);
    view.unmount();
    await tick(30_000);
    expect(attempts).toHaveLength(2);
  } finally {
    vi.useRealTimers();
  }
});

it("opens the next stream at once and backs off only consecutive failures", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  let tries = 0;
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.endpoint.includes("/events?") && [2, 3].includes(++tries)) {
      return Response.json({ error: "unavailable" }, { status: 503 });
    }
    return request(args);
  };
  vi.useFakeTimers();
  try {
    const view = show();
    const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    await tick(2000);
    expect(tries).toBe(1);
    await act(async () => { stream.close(); });
    await tick(10);
    expect(tries).toBe(2);
    await tick(1000);
    expect(tries).toBe(3);
    await tick(1500);
    expect(tries).toBe(3);
    await tick(500);
    expect(tries).toBe(4);
    await act(async () => { stream.close(); });
    await tick(500);
    expect(tries).toBe(4);
    await tick(500);
    expect(tries).toBe(5);
    await act(async () => { event("retry", "42000"); });
    await tick(41000);
    expect(tries).toBe(5);
    await tick(1000);
    expect(tries).toBe(6);
    view.unmount();
  } finally {
    vi.useRealTimers();
  }
});

it("reconnects after a draining server returns 503 and keeps the snapshot cursor", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  const attempts: string[] = [];
  globalThis.__nyxidAssistantHttpMock = (args) => {
    if (args.endpoint.includes("/events?")) {
      attempts.push(args.endpoint);
      if (attempts.length === 1) return Response.json({ error: "unavailable" }, { status: 503 });
    }
    return request(args);
  };
  show();
  expect(await screen.findByText("Reconnecting")).toBeVisible();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(await screen.findByText("Live", {}, { timeout: 3500 })).toBeVisible();
  expect(attempts).toHaveLength(2);
  expect(attempts[0]).toContain(`after=${position}`);
  expect(attempts[1]).toBe(attempts[0]);
});

it("reads only the runs of the open item again when an agent reports progress", async () => {
  location.item = item;
  const view = show();
  expect(await screen.findByText("Live")).toBeVisible();
  const runs = () => seen.filter(url => url.includes("view=runs")).length;
  await waitFor(() => expect(runs()).toBe(1));
  // Let the opening reads finish before counting what progress causes.
  await waitFor(() => expect(client.isFetching()).toBe(0));
  const others = () => seen.filter(url => !url.includes("view=runs") && !url.includes("/events?")).length;
  const before = others();
  event("progress", next);
  event("progress", "0000000000000000003");
  await waitFor(() => expect(runs()).toBe(2), { timeout: 3000 });
  expect(others()).toBe(before);
  stream.close();
  const streams = () => seen.filter(url => url.includes("/events?"));
  await waitFor(() => expect(streams()).toHaveLength(2), { timeout: 3000 });
  expect(streams()[1]).toContain("after=0000000000000000003");
  view.unmount();
});

it("starts at the snapshot, refreshes on gaps and resumes a single stream until refused", async () => {
  const view = show();
  expect(await screen.findByText("Live")).toBeVisible();
  const streams = () => seen.filter((url) => url.includes("/events?"));
  expect(streams()).toHaveLength(1);
  expect(streams()[0]).toContain(`after=${position}`);
  const reads = () => seen.filter((url) => url.includes("view=work&")).length;
  expect(reads()).toBe(1);
  const directories = () => seen.filter((url) => url.includes("view=mine")).length;
  event("changed", next);
  event("changed", next);
  await waitFor(() => expect(reads()).toBe(2));
  expect(directories()).toBe(2);
  event("gap", next);
  await waitFor(() => expect(reads()).toBe(3));
  expect(directories()).toBe(3);
  expect(streams()).toHaveLength(1);
  stream.close();
  await waitFor(() => expect(streams()).toHaveLength(2), { timeout: 3000 });
  await waitFor(() => expect(reads()).toBe(4), { timeout: 3000 });
  expect(directories()).toBe(3);
  expect(streams()[1]).toContain(`after=${next}`);
  event("refused");
  expect(await screen.findByRole("alert")).toBeVisible();
  expect(screen.queryByText("Prepare notes")).toBeNull();
  view.unmount();
  expect(signal?.aborted).toBe(true);
});

function firstVisit() {
  delete location.workspace;
  const account = useAuthStore.getState().user!;
  useAuthStore.setState({ user: { ...account, capabilities: {
    billing_available: false, enabled_features: ["assistant:workspaces", "assistant:guild", "assistant:nyxagent-engine", "assistant:workspace-setup"],
  } } });
  mapResponses(view => view === "mine" ? { workspaces: [], can_create_for: [], organizations: {} } : undefined);
}

it("opens a separate editable NyxBot draft without sending or losing either draft", async () => {
  firstVisit();
  const user = userEvent.setup();
  const drafts = useAssistantDraftStore.getState();
  drafts.saveDraft("first", "screen:nyxagent:assistant", "Unrelated draft");
  show();
  await user.click(await screen.findByRole("button", { name: "Set up with NyxBot" }));
  expect(screen.getByText(/you can see who does what/)).toBeVisible();
  expect(screen.getByText(/Chatting with NyxBot may use credits/)).toBeVisible();
  expectPanel("setup");
  expect(drafts.getDraft(workspaceDraftKey)).toContain("Help me set up");
  expect(drafts.getDraft("screen:nyxagent:assistant")).toBe("Unrelated draft");
  drafts.saveDraft("first", workspaceDraftKey, "My edited goal");
  await user.click(screen.getByRole("button", { name: "Set up with NyxBot" }));
  expect(drafts.getDraft(workspaceDraftKey)).toBe("My edited goal");
  expect(actions).toEqual([]);
});

it.each([["North Star", "NORTHSTAR"], ["工具", "WS"], ["42", "W42"]])("creates from the name %s alone", async (name, expected) => {
  firstVisit();
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Create it myself" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getAllByRole("textbox")).toHaveLength(1);
  expect(dialog.queryByRole("spinbutton")).toBeNull();
  await user.type(dialog.getByLabelText("Workspace name"), name!);
  await user.click(dialog.getByRole("button", { name: "Create workspace" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "new_workspace", name, key_prefix: expected }]));
});

it("offers a fresh prefix after invalid and taken values without submitting it automatically", async () => {
  firstVisit();
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Create it myself" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.type(dialog.getByLabelText("Workspace name"), "Ocean");
  await user.click(dialog.getByRole("button", { name: "More settings" }));
  const starts = dialog.getByRole("spinbutton");
  expect(starts).toHaveValue(200);
  expect(starts).toHaveAttribute("max", "100000");
  expect(starts).toHaveAccessibleDescription("Enter a whole number from 1 to 100,000.");
  await user.clear(starts);
  await user.type(starts, "100001");
  expect(starts).toBeInvalid();
  await user.click(dialog.getByRole("button", { name: "Create workspace" }));
  expect(actions).toEqual([]);
  await user.clear(starts);
  await user.type(starts, "100000");
  expect(starts).toBeValid();
  await user.click(dialog.getByRole("checkbox", { name: "No limit" }));
  expect(dialog.queryByRole("spinbutton")).not.toBeInTheDocument();
  const prefix = dialog.getByLabelText("Work item prefix");
  expect(prefix).toHaveValue("OCEAN");
  await user.clear(prefix);
  await user.type(prefix, "2!");
  const create = dialog.getByRole("button", { name: "Create workspace" });
  await user.click(create);
  expect(dialog.getByRole("alert")).toHaveTextContent("isn’t valid");
  expect(actions).toEqual([]);
  expect(prefix).toHaveValue("OCEAN");
  response = 409;
  refusal = "already_exists";
  await user.click(create);
  await waitFor(() => expect(prefix).toHaveValue("OCEAN2"));
  expect(actions).toHaveLength(1);
  expect(actions[0]).toMatchObject({ starts: 4294967295 });
  await user.click(create);
  await waitFor(() => expect(prefix).toHaveValue("OCEAN3"));
  expect(actions).toHaveLength(2);
});

it("shows both ways to add the first agent and explains unassigned work", async () => {
  firstVisit();
  location.workspace = workspace;
  mapResponses(view => {
    if (view === "mine") return { workspaces: [{ ...place, role: "owner" }], can_create_for: [], organizations: {} };
    if (view === "workspace") return { ...place, nyxid_runtime: agent.runtime_id, computer_runtimes: [], spend_unit: "credit" };
    if (view === "agents" || view === "work") return { items: [], as_of: position };
  });
  const user = userEvent.setup();
  show();
  expect(await screen.findByText(/Share an agent or connect your computer/)).toBeVisible();
  expect(screen.getByRole("button", { name: "Turn on agents" })).toBeVisible();
  expect(screen.getByRole("button", { name: "Add an agent from your computer" })).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Create work" }));
  expect(await screen.findByText(/No one will start this work/)).toBeVisible();
  expect(actions).toEqual([]);
});

it("uses live daily caps and separate rolling limits before settings, a goal and recurring work", async () => {
  role = "owner";
  mapResponses(view => {
    if (view === "workspace") return { ...place, coordinator: agent.id, spend_unit: "credit",
      limits: { period_seconds: 7200, goal: "5500000", period: "8200000", max_runs_per_period: 100 } };
    if (view === "period_use") return { used_up: false, limits: [
      { metric: "runs", daily: true, seconds: 86400, limit: "450", used_up: false },
      { metric: "spend", daily: true, seconds: 86400, limit: "17000000", used_up: false },
    ] };
  });
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  await waitFor(() => expect(screen.getByRole("spinbutton")).toHaveAttribute("max", "450"));
  expect(screen.getByRole("spinbutton")).toHaveAccessibleDescription("Enter a whole number from 1 to 450.");
  await user.keyboard("{Escape}");
  await user.click(screen.getByRole("button", { name: "Create work" }));
  await user.selectOptions(screen.getByLabelText("Assign to"), agent.id);
  expect(await screen.findByText(/About 5.5 credits per goal and 17 credits per day/)).toBeVisible();
  expect(screen.getByText(/8.2 credits in any 7200 seconds/)).toBeVisible();
  await user.keyboard("{Escape}");
  await user.click(screen.getByRole("button", { name: "Recurring work" }));
  await user.click(await screen.findByRole("button", { name: "Add recurring work" }));
  expect(await screen.findByText(/About 5.5 credits per goal and 17 credits per day/)).toBeVisible();
  expect(actions).toEqual([]);
});

it.each([
  ["zh-CN", "工作区设置", "请输入 1 到 1,200 之间的整数。"],
  ["zh-TW", "工作區設定", "請輸入 1 到 1,200 之間的整數。"],
])("shows the scaled Guild ceiling before saving in %s", async (language, settings, hint) => {
  role = "owner";
  mapResponses(view => {
    if (view === "workspace") return { ...place, limits: { period_seconds: 172800, max_runs_per_period: 30 } };
    if (view === "period_use") return { used_up: false, limits: [
      { metric: "runs", daily: true, seconds: 86400, limit: "600", used_up: false },
    ] };
  });
  const user = userEvent.setup();
  await appI18n.changeLanguage(language);
  try {
    show();
    await user.click(await screen.findByRole("button", { name: settings }));
    expect(await screen.findByText(hint!)).toBeVisible();
    const field = screen.getByRole("spinbutton");
    expect(field).toHaveAccessibleDescription(hint);
    expect(field).toHaveAttribute("max", "1200");
    await user.clear(field);
    await user.type(field, "1201");
    expect(field).toBeInvalid();
    await user.keyboard("{Enter}");
    expect(actions).toEqual([]);
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});

it.each([
  ["This work reached its time limit.", "Check the progress", "请检查进度", "請檢查進度"],
  ["The agent could not provide the requested result fields.", "Check the required fields", "请检查字段要求", "請檢查欄位要求"],
  ["This work needed confirmation. The action was not taken.", "Review the work details", "请查看工作详情", "請查看工作詳情"],
  ["This work could not be completed safely.", "Check the instructions", "请检查工作要求", "請檢查工作要求"],
] as const)("explains what to do after %s in each language", async (message, en, cn, tw) => {
  location.item = item;
  status = "failed";
  planning = { failure: { message } };
  for (const [language, next] of [["en", en], ["zh-CN", cn], ["zh-TW", tw]] as const) {
    await appI18n.changeLanguage(language);
    try {
      show();
      expect(await screen.findByText(new RegExp(next))).toBeVisible();
      if (language !== "en") expect(document.body.textContent).not.toContain(message);
    } finally {
      cleanup();
      await appI18n.changeLanguage("en");
    }
  }
});

it("explains a reused prefix and rotates keys only after final refusals", async () => {
  delete location.workspace;
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Create workspace" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.type(dialog.getByLabelText("Workspace name"), "Review");
  await user.click(dialog.getByRole("button", { name: "More settings" }));
  await user.clear(dialog.getByLabelText("Work item prefix"));
  await user.type(dialog.getByLabelText("Work item prefix"), "ops");
  const submit = dialog.getByRole("button", { name: "Create workspace" });
  for (const [status, code] of [
    [409, "already_exists"], [409, "idempotency_in_flight"], [403, "person_required"],
    [409, "workspace_stopped"], [429, "busy"], [503, "unavailable"], [409, "limit_reached"], [200, ""],
  ] as const) {
    response = status;
    refusal = code;
    await user.click(submit);
    if (code === "already_exists") expect(await dialog.findByRole("alert")).toHaveTextContent(
      "That prefix is already in use. Try REVIEW or enter another one.");
  }
  expect(keys).toHaveLength(8);
  expect(keys[1]).not.toBe(keys[0]);
  expect(new Set(keys.slice(1, 7)).size).toBe(1);
  expect(keys[7]).not.toBe(keys[6]);
});

it("only offers creation for organizations returned by the receiver", async () => {
  delete location.workspace;
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Create workspace" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.click(dialog.getByRole("button", { name: "More settings" }));
  expect(dialog.getAllByRole("option")).toHaveLength(2);
  await user.selectOptions(dialog.getByLabelText("Owner"), "org");
  await user.type(dialog.getByLabelText("Workspace name"), "Review");
  await user.clear(dialog.getByLabelText("Work item prefix"));
  await user.type(dialog.getByLabelText("Work item prefix"), "ops");
  await user.selectOptions(dialog.getByLabelText("Who can enter"), "invite_only");
  await user.click(dialog.getByRole("button", {name:"Create workspace"}));
  await waitFor(() => expect(actions).toEqual([{ kind: "new_workspace", name: "Review", key_prefix: "OPS", organization: "org", access: "invite_only" }]));
});

it.each(["viewer", "member", "admin", "owner"])("uses the effective %s role for board controls", async (effective) => {
  role = effective;
  show();
  expect(await screen.findByText("Live")).toBeVisible();
  const manage = role === "admin" || role === "owner";
  expect(!!screen.queryByText("Create department")).toBe(manage);
  expect(screen.queryByText("People with access")).toBeNull();
  expect(screen.queryByText("Invitations")).toBeNull();
  expect(!!screen.queryByText("Workspace settings")).toBe(manage);
  expect(!!screen.queryByText("Create work")).toBe(role !== "viewer");
  if (manage) {
    await userEvent.setup().click(screen.getByRole("button", { name: "Workspace settings" }));
    const settings = within(screen.getByRole("dialog"));
    expect(settings.getByText("People with access")).toBeVisible();
    expect(settings.getByText("Taylor")).toBeVisible();
    expect(settings.queryByText("Former")).toBeNull();
    expect(settings.getByRole("button", { name: "Invitations" })).toBeVisible();
  }
});

it.each([
  ["unknown", "Unknown"],
  [undefined, "Invitation only"],
])("preserves organization access %s when saving a new name", async (access, label) => {
  const user = userEvent.setup();
  role = "admin";
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => args.endpoint.includes("view=workspace&")
    ? Response.json({ ...place, organization_access: access }) : request(args);
  show();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByLabelText("Who can enter")).toHaveDisplayValue(label);
  await user.type(dialog.getByLabelText("Workspace name"), " East");
  await user.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "settings", name: place.name + " East", revision: 5 }]));
});

it("shows open work above finished work, whatever came last", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  const rows = ["completed", "working", "failed", "completed", "new_status"].map((state, n) => ({
    ...entry, id: `wrk_${String(n).padStart(26, "0")}`, key: `PR-${n}`, title: `Task ${n}`, status: state,
    failure: state === "failed" ? { message: "This work reached its time limit." } : null }));
  globalThis.__nyxidAssistantHttpMock = (args) =>
    /view=work&/.test(args.endpoint) ? Response.json({ items: rows, as_of: position }) : request(args);
  show();
  await screen.findByText("Task 0");
  // A failed task says why without being opened.
  expect(within(screen.getByRole("link", { name: /Task 2/ })).getByText(/^This work reached its time limit\. Check the progress/)).toBeVisible();
  const headings = screen.getAllByRole("heading", { level: 2 }).map((h) => h.textContent);
  expect(headings.filter((h) => /\d$/.test(h ?? ""))).toEqual(["In progress1", "Unknown1", "Completed2", "Failed1"]);
});

it("keeps an unfamiliar work status open without enabling start or reassignment", async () => {
  status = "unknown";
  role = "admin";
  location.item = item;
  show();
  expect(await screen.findByRole("button", { name: "Accept result" })).toBeVisible();
  expect(screen.getByRole("button", { name: "Cancel work" })).toBeVisible();
  expect(screen.queryByRole("button", { name: /Start work|Assign work/ })).toBeNull();
});

it.each(["owner", "admin"])("edits split limits at the displayed revision as %s and explains agent limits", async access => {
  role = access;
  mapResponses(view => view === "workspace" ? { ...place, limits: { max_depth: 4, max_children: 20 },
    agent_limits: { max_depth: 7, max_children: 25 } } : undefined);
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  const level = screen.getByRole("spinbutton", { name: "Levels below a goal" });
  const parts = screen.getByRole("spinbutton", { name: "Parts of one step" });
  expect(level).toHaveValue(4);
  expect(parts).toHaveValue(20);
  expect(level).toHaveAccessibleDescription(/1 to 10/);
  expect(parts).toHaveAccessibleDescription(/open and closed parts/);
  expect(level).not.toHaveAccessibleDescription(/NyxID agents/);
  expect(parts).not.toHaveAccessibleDescription(/NyxID agents/);
  for (const [input, max] of [[level, 10], [parts, 100]] as const) {
    for (const value of [0, max + 1, 1.5, 1, max]) {
      await user.clear(input);
      await user.type(input, String(value));
      if (value === 1 || value === max) expect(input).toBeValid();
      else expect(input).toBeInvalid();
    }
  }
  expect(level).toHaveAccessibleDescription(/NyxID agents.*7 levels/);
  expect(parts).toHaveAccessibleDescription(/NyxID agents.*25 parts/);
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "settings", revision: 5, name: place.name,
    max_depth: 10, max_children: 100 }]));
});

it("preserves split limits outside the editor ranges when changing only the name", async () => {
  role = "owner";
  mapResponses(view => view === "workspace" ? { ...place, limits: { max_depth: 0, max_children: 101 } } : undefined);
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  expect(screen.getByLabelText("Levels below a goal")).toHaveValue(0);
  expect(screen.getByLabelText("Parts of one step")).toHaveValue(101);
  await user.type(screen.getByLabelText("Workspace name"), " B");
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "settings", revision: 5, name: place.name + " B" }]));
});

it("sends only the split limit the server supplied and the person changed", async () => {
  role = "admin";
  mapResponses(view => view === "workspace" ? { ...place, limits: { max_children: 15 } } : undefined);
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  expect(screen.queryByLabelText("Levels below a goal")).toBeNull();
  const parts = screen.getByLabelText("Parts of one step");
  await user.clear(parts);
  await user.type(parts, "8");
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "settings", revision: 5, name: place.name, max_children: 8 }]));
});

it("updates both limits exactly and explains a service refusal", async () => {
  role = "owner";
  mapResponses(view => view === "workspace" ? { ...place, spend_unit: "credit",
    limits: { period_seconds: 86400, max_runs_per_period: 30 } } : undefined);
  const user = userEvent.setup();
  const previous = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.init.method !== "POST") return previous(args);
    actions.push(JSON.parse(String(args.init.body)).action);
    return Response.json({ error: "limit_spend_ceiling", maximum_micros: "123456789" }, { status: 400 });
  };
  show();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  const dialog = within(screen.getByRole("dialog"));
  const goal = dialog.getByLabelText("Credits per goal");
  const period = dialog.getByLabelText("Credits in 24 hours");
  const save = dialog.getByRole("button", { name: "Save" });
  expect(goal).toHaveValue("20");
  expect(period).toHaveValue("100");
  await user.clear(goal);
  await user.type(goal, "0");
  await user.clear(period);
  await user.type(period, "125.0000001");
  expect(period).toBeInvalid();
  expect(save).toBeDisabled();
  await user.clear(period);
  await user.type(period, "125.000001");
  await user.click(save);
  expect(await dialog.findByText(/Maximum for this period is 123.456789/)).toBeVisible();
  expect(actions).toEqual([{ kind: "settings", revision: 5, name: place.name, goal_credits: "0", period_credits: "125.000001" }]);
  expect(save).toBeDisabled();
  await user.clear(period);
  await user.type(period, "123.456789");
  expect(save).toBeEnabled();
});

it("scales a long window with integer micros and sends only the changed credit amount", async () => {
  role = "admin";
  mapResponses(view => {
    if (view === "workspace") return { ...place, spend_unit: "credit",
      limits: { period_seconds: 129600, goal: "10000001", period: "8200000", max_runs_per_period: 300000 } };
    if (view === "period_use") return { used_up: false, limits: [
      { metric: "spend", daily: true, seconds: 86400, limit: "17000001", used_up: false },
    ] };
  });
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  expect(await screen.findByText(/Maximum for this period is 25.500001/)).toBeVisible();
  expect(screen.getByLabelText("Credits per goal")).toHaveValue("10.000001");
  const period = screen.getByLabelText("Credits in 129600 seconds");
  expect(period).toHaveValue("8.2");
  await user.clear(period);
  await user.type(period, "25.500002");
  expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  await user.clear(period);
  await user.type(period, "25.500001");
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "settings", revision: 5, name: place.name, period_credits: "25.500001" }]));
});

it("keeps dollar amounts out of the credit editor", async () => {
  role = "owner";
  mapResponses(view => view === "workspace" ? { ...place, spend_unit: "USD", limits: { period_seconds: 86400, max_runs_per_period: 30 } } : undefined);
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Workspace settings" }));
  expect(screen.getByLabelText("Starts in 24 hours")).toBeVisible();
  expect(screen.queryByLabelText("Credits per goal")).toBeNull();
});

it.each([12, 400])("changes only the start limit to %s at the displayed revision", async starts => {
  role = "admin";
  const user = userEvent.setup();
  mapResponses(view => view === "workspace" ? { ...place, limits: { period_seconds: 86400, max_runs_per_period: 30 } } : undefined);
  show();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  const field = screen.getByRole("spinbutton", { name: "Starts in 24 hours" });
  expect(field).toHaveValue(30);
  expect(screen.queryByLabelText("Levels below a goal")).toBeNull();
  expect(screen.queryByLabelText("Parts of one step")).toBeNull();
  await user.clear(field);
  await user.type(field, String(starts));
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "settings", revision: 5, name: place.name, starts }]));
});

it.each([["en", "30 starts"], ["zh-CN", "30 次启动"], ["zh-TW", "30 次啟動"]])(
  "names the full start meter on held work in %s", async (language, count) => {
    location.item = item;
    role = "member";
    mapResponses(view => {
      if (view === "item") return { ...entry, holds: ["limit"], status: "queued" };
      if (view === "period_use") return { used_up: true, limits: [
        { metric: "runs", daily: false, seconds: 86400, limit: "30", used: "30", left: "0", used_up: true, resets_at: "2026-12-24T01:00:00Z" },
      ] };
    });
    await appI18n.changeLanguage(language);
    try {
      show();
      expect((await screen.findAllByText(new RegExp(count))).length).toBeGreaterThan(1);
      if (language === "en") {
        expect(screen.getByText(/Room again/)).toBeVisible();
        expect(screen.queryByRole("button", { name: "Workspace settings" })).toBeNull();
      }
    } finally {
      cleanup();
      await appI18n.changeLanguage("en");
    }
  },
);

it("keeps the original settings revision", async () => {
  const user = userEvent.setup();
  role = "admin";
  show();
  await user.click(await screen.findByRole("button", {name:"Workspace settings"}));
  await user.selectOptions(screen.getByLabelText("Who can enter"), "invite_only");
  await user.click(screen.getByRole("button", {name:"Save"}));
  await waitFor(() => expect(actions).toEqual([{kind:"settings", name:place.name, revision:5, access:"invite_only"}]));
});

const guidance = { run: "run_00000000000000000000000000", agent: agent.id };
const receipt = {
  id: "gdn_00000000000000000000000000", from: person, state: "pending",
  text: "Use <draft> instead", created_at: "2026-12-27T15:00:00Z",
};

function working() {
  location.item = item;
  status = "working";
  planning = { guidance, assignee: editor };
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.init.method !== "POST") return request(args);
    const sent = JSON.parse(String(args.init.body));
    if (sent.action.kind !== "guidance" || response !== 200) return request(args);
    actions.push(sent.action);
    keys.push(sent.key);
    return Response.json(receipt);
  };
}

it("sends guidance only on submit, retries the same key and shows pickup beyond the first page", async () => {
  working();
  const user = userEvent.setup();
  let taken = false;
  mapResponses(view => {
    if (view === "runs") return { items: [{ id: guidance.run, holder: editor, state: "active", started_at: receipt.created_at }] };
    if (view === "messages") return {
      items: taken ? [{ ...receipt, state: "taken", taken_by: guidance.run }] : [], next_cursor: "more",
    };
  });
  show();
  expect(await screen.findByRole("radio", { name: "Tell the agent now" })).toBeChecked();
  const field = await screen.findByRole("textbox", { name: /Message for Editor/ });
  expect(field).toHaveAccessibleDescription("The agent reads this while it works.");
  await user.type(field, receipt.text);
  expect(actions).toHaveLength(0);
  response = 503;
  await user.click(screen.getByRole("button", { name: "Send message" }));
  await screen.findByRole("alert");
  expect(field).toHaveValue(receipt.text);
  response = 200;
  await user.click(screen.getByRole("button", { name: "Send message" }));
  const row = (await screen.findByText(receipt.text)).closest("div[dir]")!.parentElement!;
  expect(row).toHaveTextContent(/Taylor.*→.*Editor.*Not received yet/);
  expect(keys).toHaveLength(2);
  expect(keys[1]).toBe(keys[0]);
  const action = { kind: "guidance", item, run: guidance.run, text: receipt.text };
  expect(actions).toEqual([action, action]);
  expect(field).toHaveValue("");
  taken = true;
  await act(async () => { await client.invalidateQueries(); });
  await waitFor(() => expect(screen.getByText(receipt.text).closest("div[dir]")!.parentElement).toHaveTextContent("Message received"));
  expect(screen.getAllByText(receipt.text)).toHaveLength(1);
});

it("keeps a guidance key through an unreadable receipt and disables a second send while waiting", async () => {
  working();
  const request = globalThis.__nyxidAssistantHttpMock!;
  let reply!: (response: Response) => void;
  const pending = new Promise<Response>(resolve => { reply = resolve; });
  globalThis.__nyxidAssistantHttpMock = args => {
    const result = request(args);
    return args.init.method === "POST" && keys.length === 1 ? pending : result;
  };
  const user = userEvent.setup();
  show();
  const field = await screen.findByRole("textbox", { name: /Message for Editor/ });
  const send = screen.getByRole("button", { name: "Send message" });
  expect(send).toBeDisabled();
  await user.type(field, receipt.text);
  await user.dblClick(send);
  expect(send).toBeDisabled();
  expect(keys).toHaveLength(1);
  reply(Response.json({ ...receipt, text: "Unrelated response" }));
  await screen.findByRole("alert");
  expect(screen.queryByText("Unrelated response")).toBeNull();
  expect(field).toHaveValue(receipt.text);
  await user.click(send);
  await screen.findByText(receipt.text);
  expect(keys).toEqual([keys[0], keys[0]]);
});

it("keeps an idle comment a comment when an agent starts working", async () => {
  location.item = item;
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Add comment" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.type(dialog.getByRole("textbox"), "For later");
  status = "working";
  planning = { guidance };
  await act(async () => { await client.invalidateQueries(); });
  await dialog.findByText("The agent reads this before it hands in its result.");
  await user.click(dialog.getByRole("button", { name: "Add comment" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "comment", item, text: "For later" }]));
  expect(await screen.findByRole("radio", { name: "Tell the agent now" })).toBeChecked();
});

it.each([
  [403, "refused", "You don’t have permission to message this agent."],
  [409, "limit_messages", "This work has reached its message limit. The agent will keep working."],
] as const)("explains %s %s, preserving the draft for an explicit comment", async (http, code, description) => {
  working();
  const user = userEvent.setup();
  show();
  const field = await screen.findByRole("textbox", { name: /Message for Editor/ });
  await user.type(field, "Keep this");
  response = http;
  refusal = code;
  await user.click(screen.getByRole("button", { name: "Send message" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(description);
  expect(field).toHaveValue("Keep this");
  expect(actions).toHaveLength(1);
  await user.click(screen.getByRole("radio", { name: "Comment" }));
  expect(field).toHaveAccessibleDescription("The agent reads this before it hands in its result.");
  response = 200;
  await user.click(screen.getByRole("button", { name: "Add comment" }));
  await waitFor(() => expect(actions[1]).toEqual({ kind: "comment", item, text: "Keep this" }));
  expect(keys[1]).not.toBe(keys[0]);
});

it.each(["guidance_ended", "invalid_state", "new run", "unavailable"])("keeps guidance from falling through to another run or a comment (%s)", async reason => {
  working();
  const user = userEvent.setup();
  show();
  const field = await screen.findByRole("textbox", { name: /Message for Editor/ });
  await user.type(field, "Read the update");
  const refreshed = reason === "new run" || reason === "unavailable";
  if (refreshed) {
    planning = reason === "unavailable" ? {} : { guidance: { ...guidance, run: guidance.run.slice(0, -1) + "1" } };
    await act(async () => { await client.invalidateQueries(); });
  } else {
    response = 409;
    refusal = reason;
    status = "completed";
    planning = {};
    await user.click(screen.getByRole("button", { name: "Send message" }));
  }
  expect(await screen.findByRole("alert")).toHaveTextContent(reason === "unavailable" ? /can’t receive messages/ : /run has ended/);
  expect(screen.queryByRole("button", { name: "Send message" })).toBeNull();
  response = 200;
  await user.click(screen.getByRole("button", { name: "Use as comment" }));
  expect(actions).toHaveLength(refreshed ? 0 : 1);
  expect(screen.getByRole("textbox")).toHaveValue("Read the update");
  await user.click(screen.getByRole("button", { name: "Add comment" }));
  await waitFor(() => expect(actions.at(-1)).toEqual({ kind: "comment", item, text: "Read the update" }));
});

it("identifies named and legacy recipients without assuming pickup or an active target", async () => {
  location.item = item;
  status = "working";
  mapResponses(view => view === "messages" ? { items: [
    { ...receipt, text: "For the lead", recipient: lead, to: agent.id, state: "future" },
    { ...receipt, id: receipt.id.slice(0, -1) + "1", text: "Legacy", to: agent.id, state: undefined },
  ] } : undefined);
  show();
  await waitFor(() => expect(screen.getByText("For the lead").closest("div[dir]")!.parentElement).toHaveTextContent(/→.*Pixel/));
  expect(screen.getByText("Legacy").closest("div[dir]")!.parentElement).toHaveTextContent(/→.*Editor/);
  expect(screen.queryByText(/Message received|Not received yet|Tell the agent now/)).toBeNull();
  expect(screen.getByRole("button", { name: "Add comment" })).toBeVisible();
});

it.each(["viewer", "stopped"])("offers no guidance or comment to a %s workspace reader", async state => {
  working();
  if (state === "viewer") role = "viewer";
  else mapResponses(view => view === "workspace" ? { ...place, stopped } : undefined);
  show();
  await screen.findByText("No messages yet.");
  expect(screen.queryByText(/Tell the agent now|Add comment/)).toBeNull();
});

it("hides cancellation on closed work and a review for another member", async () => {
  status = "completed";
  location.item = item;
  show();
  expect(await screen.findByText("Add comment")).toBeVisible();
  expect(screen.queryByText("Cancel work")).toBeNull();
  cleanup();
  status = "in_review";
  recipient = "mem_00000000000000000000000001";
  show();
  expect(await screen.findByText("Review the result")).toBeVisible();
  expect(screen.queryByText("Accept result")).toBeNull();
});

it("reports an answered review and refreshes the receiver’s decisions", async () => {
  const user = userEvent.setup();
  status = "in_review";
  location.item = item;
  response = 409;
  show();
  await user.click(await screen.findByRole("button", { name: "Accept result" }));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Accept result" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(/already answered/);
  await waitFor(() => expect(seen.filter((url) => url.includes("view=mine"))).toHaveLength(2));
});

it.each([
  ["Answer", "Your answer", {kind:"answer", text:"Ready", ask:"ask_00000000000000000000000000"}],
  ["Request changes", "What should change?", {kind:"review", approve:false, feedback:"Ready", ask:"ask_00000000000000000000000000"}],
  ["Add comment", "Comment", {kind:"comment", text:"Ready", item}],
  ["Cancel work", "Reason for canceling", {kind:"cancel", reason:"Ready", item}],
] as const)("submits %s to the selected work or question", async (button, field, action) => {
  const user = userEvent.setup();
  status = "in_review";
  if (action.kind === "answer") askKind = "question";
  location.item = item;
  show();
  await user.click(await screen.findByRole("button", {name:button}));
  const dialog = within(screen.getByRole("dialog"));
  await user.type(dialog.getByLabelText(field),"Ready");
  await user.click(dialog.getByRole("button", {name:button}));
  await waitFor(() => expect(actions).toEqual([action]));
});

it("identifies a missing linked question on a loaded workspace", async () => {
  location.ask = "ask_00000000000000000000000000";
  failing.questions = 404;
  show();
  expect(await screen.findByText("This question could not be found.")).toBeVisible();
  expect(screen.queryByText("This workspace or work item could not be found.")).toBeNull();
});

it.each(["mine", "other", "answered", "workspace"])("opens the linked answer field only for an open question to me (%s)", async mode => {
  const user = userEvent.setup();
  if (mode !== "workspace") location.item = item;
  location.ask = "ask_00000000000000000000000000";
  askKind = "question";
  status = "waiting";
  if (mode === "other") recipient = member.slice(0, -1) + "1";
  if (mode === "answered") askState = "answered";
  show();
  await waitFor(() => expect(seen.some(url => url.includes("view=questions") && url.includes("ask=" + location.ask))).toBe(true));
  if (mode === "workspace") expect(seen.some(url => url.includes("view=questions") && url.includes("item="))).toBe(false);
  if (mode === "other" || mode === "answered") {
    expect(await screen.findByText("Ready?")).toBeVisible();
    expect(screen.queryByRole("dialog")).toBeNull();
    return;
  }
  const dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByText("Ready?")).toBeVisible();
  expect(actions).toEqual([]);
  await user.type(dialog.getByLabelText("Your answer"), "Yes");
  await user.click(dialog.getByRole("button", { name: "Answer" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "answer", ask: location.ask, text: "Yes" }]));
});

it("opens a linked decision without choosing or sending an answer", async () => {
  location.item = item;
  location.ask = "ask_00000000000000000000000000";
  askKind = "decision";
  options = ["continue", "accept"];
  status = "waiting";
  show();
  const dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByLabelText("Decision")).toHaveValue("");
  expect(dialog.getByRole("button", { name: "Make a decision" })).toBeDisabled();
  expect(actions).toEqual([]);
});

it.each(["routing","decision"])("answers a %s ask with a worker and payer confirmation", async (kind) => {
  location.item = item;
  askKind = kind;
  options = ["continue","reassign","future"];
  status = "waiting";
  const user = userEvent.setup();
  show();
  const title = kind === "routing" ? "Choose a worker" : "Make a decision";
  await user.click(await screen.findByRole("button",{name:title}));
  const dialog = within(screen.getByRole("dialog"));
  if (kind === "decision") {
    expect(dialog.queryByText("Cancel work")).toBeNull();
    expect(dialog.queryByText("future")).toBeNull();
    await user.selectOptions(dialog.getByLabelText("Decision"),"reassign");
  }
  expect(dialog.getByRole("button",{name:title})).toBeDisabled();
  await user.selectOptions(dialog.getByLabelText("Assign to"), agent.id);
  expect(dialog.getByText(/organization pays/)).toBeVisible();
  await user.click(dialog.getByRole("button",{name:title}));
  await waitFor(() => expect(actions[0]).toEqual({
    kind:kind === "routing" ? "route":"decide", ask:"ask_00000000000000000000000000",assignee:agent.id,
    ...(kind === "decision" ? {choice:"reassign"} : {}),
  }));
});

it.each([["en", "within 24 hours"], ["zh-CN", "24 小时内"], ["zh-TW", "24 小時內"]])(
  "explains an organization delivery timeout in %s", async (language, phrase) => {
    location.item = item;
    status = "failed";
    planning = { failure: { code: "delivery_timeout", message: "Expired" } };
    await appI18n.changeLanguage(language);
    try {
      show();
      expect(await screen.findByText(new RegExp(phrase))).toBeVisible();
    } finally {
      cleanup();
      await appI18n.changeLanguage("en");
    }
  },
);

it.each([
  ["en", "The agent couldn’t complete this work"],
  ["zh-CN", "智能体未能完成这项工作"],
  ["zh-TW", "代理程式未能完成這項工作"],
])("shows a blocked task and the agent’s literal reason in %s", async (language, heading) => {
  location.item = item;
  status = "failed";
  planning = { failure: { code: "cannot_complete", message: "No stock [item_2]" } };
  await appI18n.changeLanguage(language);
  try {
    show();
    expect(await screen.findByRole("heading", { name: heading })).toBeVisible();
    expect(screen.getByText("No stock [item_2]")).toBeVisible();
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});

it.each(["failed","backlog"])("starts %s work for its originator with the same item id", async (state) => {
  location.item = item;
  status = state;
  planning = {originator:member, assignee:{type:"agent",id:agent.id}};
  const user = userEvent.setup();
  show();
  const title = state === "failed" ? "Start again" : "Start work";
  await user.click(await screen.findByRole("button",{name:title}));
  const dialog = within(screen.getByRole("dialog"));
  const warning = dialog.queryByText("Check what the agent already did. Starting again may repeat those actions.");
  if (state === "failed") expect(warning).toBeVisible();
  else expect(warning).toBeNull();
  expect(dialog.getByText(/organization pays/)).toBeVisible();
  await user.click(dialog.getByRole("button",{name:title}));
  await waitFor(() => expect(actions).toEqual([{kind:"start",item}]));
});

it("does not offer restart outside planning authority or below a closed parent", async () => {
  location.item = item;
  status = "failed";
  for (planning of [{}, {originator:member,parent_id:item,parent_open:false}]) {
    show();
    expect(await screen.findByText(entry.goal)).toBeVisible();
    expect(screen.queryByText("Start again")).toBeNull();
    cleanup();
  }
});

it("gives a department leader the assignment picker", async () => {
  location.item=item;
  planning={leader:{type:"member",id:member}};
  const user=userEvent.setup();
  show();
  await user.click(await screen.findByRole("button",{name:"Assign work"}));
  const dialog=within(screen.getByRole("dialog"));
  await user.selectOptions(dialog.getByLabelText("Assign to"),agent.id);
  await user.click(dialog.getByRole("button",{name:"Assign work"}));
  await waitFor(() => expect(actions[0]).toEqual({kind:"assign",item,assignee:agent.id}));
});

it("scrubs a link opened on the current directory before routing and allows dismissal", async () => {
  delete location.workspace;
  const user = userEvent.setup();
  show();
  await screen.findByText("first");
  act(() => {
    history.replaceState(null, "", workspaceLink(workspace, link.id, secret));
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  expect(window.location.hash).toBe("");
  expect(await screen.findByText("Team North")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(screen.queryByText("Team North")).toBeNull();
  expect(actions).toHaveLength(1);
  history.replaceState(null, "", "/");
});

it.each(["Create link", "Join workspace"])("retries %s with a new key only for a final refusal", async name => {
  const user = userEvent.setup();
  role = "owner";
  if (name === "Join workspace") {
    delete location.workspace;
    history.replaceState(null, "", workspaceLink(workspace, link.id, secret));
    captureWorkspaceInvite();
  }
  show();
  if (name === "Create link") {
    await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
    await user.click(await screen.findByRole("button", { name: "Invitations" }));
  }
  const submit = await screen.findByRole("button", { name });
  keys.length = 0;
  refusal = "limit_reached";
  for (response of [503, 409, 200]) await user.click(submit);
  expect(keys).toHaveLength(3);
  expect(keys[1]).toBe(keys[0]);
  expect(keys[2]).not.toBe(keys[1]);
  history.replaceState(null, "", "/");
});

it("previews before accepting and never caches or addresses an invitation by its secret", async () => {
  delete location.workspace;
  history.replaceState(null,"",workspaceLink(workspace,link.id,secret));
  captureWorkspaceInvite();
  const user = userEvent.setup();
  show();
  expect(await screen.findByText("Team North")).toBeVisible();
  expect(actions).toEqual([{kind:"preview_invitation",invitation:link.id,token:secret}]);
  expect(sessionStorage.getItem("nyxid:workspace-invitation:v1")).toBeNull();
  await user.click(screen.getByRole("button",{name:"Join workspace"}));
  await waitFor(() => expect(actions[1]).toEqual({kind:"accept_invitation",invitation:link.id,token:secret}));
  expect(JSON.stringify(seen)).not.toContain(secret);
  expect(JSON.stringify(client.getQueryCache().getAll().map((q) => [q.queryKey,q.state]))).not.toContain(secret);
  expect(client.getMutationCache().getAll()).toHaveLength(0);
  history.replaceState(null,"","/");
});

it.each(["admin","owner"])("allows %s to manage only the invitation roles they can offer", async (effective) => {
  role=effective;
  const user=userEvent.setup();
  show();
  await user.click(await screen.findByRole("button",{name:"Workspace settings"}));
  await user.click(await screen.findByRole("button",{name:"Invitations"}));
  const dialog = within(screen.getByRole("dialog"));
  expect(!!dialog.queryByRole("option",{name:"Admin"})).toBe(role==="owner");
  expect(dialog.queryByRole("option",{name:"Owner"})).toBeNull();
  await user.selectOptions(dialog.getByLabelText("Invitation role"),"member");
  await user.click(dialog.getByRole("button",{name:"Create link"}));
  expect(await dialog.findByLabelText("Invitation link")).toHaveValue(workspaceLink(workspace,link.id,secret));
  await user.click(dialog.getByRole("button",{name:"Revoke"}));
  await waitFor(() => expect(actions).toEqual([{kind:"create_invitation",role:"member"},{kind:"revoke_invitation",invitation:link.id}]));
  await waitFor(() => expect(dialog.queryByLabelText("Invitation link")).toBeNull());
});

function enableSharing() {
  const profile=useAuthStore.getState().user!;
  useAuthStore.setState({user:{...profile,capabilities:{...profile.capabilities!,enabled_features:["assistant:workspaces","assistant:guild","assistant:nyxagent-engine"]}}});
}

function emptyWorkspace() {
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (args) =>
    /view=(work|agents)&/.test(args.endpoint) ? Response.json({ items: [], as_of: position }) : request(args);
}

it.each(["owner", "admin", "member", "viewer"])("explains the next step on an empty board for a %s", async (effective) => {
  role = effective;
  enableSharing();
  emptyWorkspace();
  show();
  expect(await screen.findByText("No work items yet.")).toBeVisible();
  if (role === "owner" || role === "admin") {
    expect(await screen.findByRole("button", { name: "Turn on agents" })).toBeEnabled();
    expect(screen.getByText(/so people can share their NyxBot/)).toBeVisible();
  } else {
    expect(await screen.findByText(/Ask a workspace administrator/)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Turn on agents" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Share my agent" })).toBeNull();
  }
  expect(actions).toHaveLength(0);
});

it.each(["member", "owner"])("guides a %s through an empty assignment picker without submitting the work", async (effective) => {
  role = effective;
  enableSharing();
  emptyWorkspace();
  planning = { originator: member };
  location.item = item;
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Assign work" }));
  const picker = within(screen.getByRole("dialog"));
  expect(picker.queryByText("No available agents on this page.")).toBeNull();
  if (role === "member") {
    expect(picker.getByText(/Ask a workspace administrator to turn on agents/)).toBeVisible();
    expect(picker.queryByRole("button", { name: "Turn on agents" })).toBeNull();
    return;
  }
  await user.click(picker.getByRole("button", { name: "Turn on agents" }));
  const confirm = within(screen.getByRole("dialog", { name: "Turn on agents" }));
  expect(confirm.getByText(/Each person still chooses/)).toBeVisible();
  expect(actions).toHaveLength(0);
  worker = true;
  await user.click(confirm.getByRole("button", { name: "Turn on agents" }));
  expect(await picker.findByRole("button", { name: "Share my agent" })).toBeVisible();
  expect(actions).toEqual([{ kind: "connect_nyxid" }]);
  expect(picker.getByRole("button", { name: "Assign work" })).toBeDisabled();
});

it("keeps the open CMA dialog when the first agent joins the workspace", async () => {
  role = "owner";
  const profile = useAuthStore.getState().user!;
  useAuthStore.setState({ user: { ...profile, capabilities: { ...profile.capabilities!,
    enabled_features: ["assistant:workspaces", "assistant:guild", "assistant:workspace-cma-agents"],
  } } });
  let joined = false;
  mapResponses(view => {
    if (view === "work") return { items: [], as_of: position };
    if (view === "agents") return { items: joined ? [{ ...pixel, owner: person, cma: true }] : [], as_of: position };
  });
  const user = userEvent.setup();
  show();
  expect(await screen.findByText("No agents in this workspace.")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "CMA agent" }));
  const dialog = await screen.findByRole("dialog", { name: "CMA agent" });
  joined = true;
  await act(async () => { await client.invalidateQueries(); });
  await waitFor(() => expect(screen.queryByText("No agents in this workspace.")).toBeNull());
  expect(screen.getByRole("dialog", { name: "CMA agent" })).toBe(dialog);
  await user.keyboard("{Escape}");
  const button = await screen.findByRole("button", { name: "CMA agent" });
  await waitFor(() => expect(button).toHaveFocus());
});

it.each([true, false])("replaces setup with an account explanation when flags are off (stale flags %s)", async (stale) => {
  role = "admin";
  if (stale) enableSharing();
  emptyWorkspace();
  const user = userEvent.setup();
  show();
  if (stale) {
    response = 403;
    refusal = "agents_disabled";
    await user.click(await screen.findByRole("button", { name: "Turn on agents" }));
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Turn on agents" }));
  }
  expect(await screen.findByText(/Agent sharing isn’t enabled for your account/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Turn on agents" })).toBeNull();
  await user.click(screen.getByRole("button", { name: "Create work" }));
  const picker = within(screen.getByRole("dialog"));
  expect(picker.getByText(/Agent sharing isn’t enabled for your account/)).toBeVisible();
  expect(picker.queryByRole("button", { name: "Turn on agents" })).toBeNull();
  expect(actions).toHaveLength(stale ? 1 : 0);
});

it("aborts the personal agent read when the sharing dialog closes", async () => {
  worker = true;
  enableSharing();
  const request = globalThis.__nyxidAssistantHttpMock!;
  let read: AbortSignal | null | undefined;
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  globalThis.__nyxidAssistantHttpMock = async args => {
    if (args.endpoint.endsWith("/agents?include_destroyed=false")) {
      read = args.init.signal;
      await pending;
    }
    return request(args);
  };
  show();
  try {
    await userEvent.click(await screen.findByRole("button", { name: "Share my agent" }));
    await waitFor(() => expect(read?.aborted).toBe(false));
    await userEvent.keyboard("{Escape}");
    await waitFor(() => expect(read?.aborted).toBe(true));
  } finally {
    release();
  }
});

it("only offers the current person's live agents for sharing", async () => {
  worker = true;
  enableSharing();
  const user = userEvent.setup();
  show();
  expect(screen.queryByText("Turn on agents")).toBeNull();
  await user.click(await screen.findByRole("button",{name:"Share my agent"}));
  const dialog=within(screen.getByRole("dialog"));
  const own=await dialog.findByRole("button",{name:/Writer/});
  expect(dialog.queryByText(/Company|Borrowed|Gone/)).toBeNull();
  await user.click(own);
  expect(await screen.findByRole("button", { name: "Share" })).toBeEnabled();
  expect(screen.queryByRole("switch")).toBeNull();
  expect(screen.getByText(/You pay for its runs/)).toBeVisible();
});

type Share = { shares?: Share[]; can_share_multiple?: boolean; description?: string; generation?: number; can_describe?: boolean; enabled: boolean; workspace_id: string | null; tools: string; status: string };
const unshared: Share = { enabled: false, workspace_id: null, tools: "off", status: "archived" };
const shared: Share = { enabled: true, workspace_id: workspace, tools: "off", status: "active" };
const elsewhere = workspace.slice(0, -1) + "2";

function sharing(initial = unshared, nyxbot = false) {
  worker = true;
  enableSharing();
  const request = globalThis.__nyxidAssistantHttpMock!;
  const writes: unknown[] = [];
  const state = { choice: initial, withdrawal: unshared, error: 0, loadError: false, listError: false, writes, visible: false };
  globalThis.__nyxidAssistantHttpMock = async (args) => {
    const { endpoint, init } = args;
    if (endpoint.endsWith("/agents/own/guild")) {
      if (init.method === "GET" && !state.loadError) return Response.json(state.choice);
      if (init.method !== "GET") {
        writes.push([init.method, init.body ? JSON.parse(String(init.body)) : null]);
        if (!state.error && init.method === "DELETE") state.choice = state.withdrawal;
        if (!state.error) return new Response(null, { status: init.method === "PUT" ? 202 : 204 });
      }
      return Response.json({ message: "Guild internal failure" }, { status: state.error || 503 });
    }
    if (endpoint.includes("view=mine")) return Response.json({
      workspaces: [place, { ...place, id: elsewhere, name: "Design studio" }], organizations: {}, can_create_for: [],
    });
    if (endpoint.includes("view=agents") && state.listError) return new Response(null, { status: 503 });
    if (endpoint.includes("view=agents")) return Response.json({ items: state.visible
      ? [{ ...agent, name: nyxbot ? "NyxBot" : "Writer" }] : [] });
    if (nyxbot && endpoint.endsWith("/agents?include_destroyed=false")) {
      const result = await (await request(args))!.json();
      Object.assign(result.agents[0], { name: "NyxBot", kind: "nyxbot", access_mode_override: "nyxmode" });
      return Response.json(result);
    }
    return request(args);
  };
  return state;
}

it.each([true, false])("opens the correct disconnected agent for review with unchanged choices (NyxBot %s)", async nyxbot => {
  const name = nyxbot ? "NyxBot" : "Writer";
  const state = sharing({ ...shared, generation: 8, can_describe: true, description: "Reports", status: "blocked" }, nyxbot);
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => args.endpoint.includes("view=workspace")
    ? Response.json({ ...place, sharing_issues: [{ agent_id: "own", generation: 8, reason: "reconnect", name }] })
    : request(args);
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Reconnect " + name }));
  const dialog = within(screen.getByRole("dialog"));
  expect(await dialog.findByLabelText("Workspace description")).toHaveValue("Reports");
  expect(state.writes).toEqual([]);
  await user.click(dialog.getByRole("button", { name: "Reconnect" }));
  await waitFor(() => expect(state.writes).toEqual([["PUT", { workspace_id: workspace, generation: 8,
    description: "Reports", ...(!nyxbot && { tools: "off" }) }]]));
});

it("offers settings review without calling a paused organization agent disconnected", async () => {
  enableSharing();
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => args.endpoint.includes("view=workspace")
    ? Response.json({ ...place, sharing_issues: [{ agent_id: "own", organization_id: "studio", belongs_to: "Studio",
      generation: 5, reason: "confirmation", name: "Writer" }] })
    : request(args);
  show();
  expect(await screen.findByText(/An organization administrator needs to confirm/)).toBeVisible();
  expect(screen.getByRole("button", { name: "Review Writer of Studio" })).toBeVisible();
  expect(screen.queryByText(/no longer connected/)).toBeNull();
});

it("explains when a viewer can share again and never offers reconnection", async () => {
  enableSharing();
  role = "viewer";
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => args.endpoint.includes("view=workspace")
    ? Response.json({ ...place, sharing_issues: [{ agent_id: "own", generation: 5, reason: "reconnect", name: "Writer" }] })
    : request(args);
  show();
  expect(await screen.findByText(/Sharing resumes when you become a member again/)).toBeVisible();
  expect(screen.queryByRole("button", { name: /Reconnect/ })).toBeNull();
});

const address = "https://product.example:8443/back?next=%2Fjobs&tab=a+b";
const registered = { client_name: "<b>Studio</b>", return_to: address };

function showSharingLink(answer: unknown = registered, target = address) {
  const request = globalThis.__nyxidAssistantHttpMock!;
  location.client_id = "studio";
  location.return_to = target;
  globalThis.__nyxidAssistantHttpMock = (args) => {
    if (!args.endpoint.endsWith("/workspaces/share-return")) return request(args);
    return answer instanceof Response ? answer : Response.json(answer);
  };
  render(<QueryClientProvider client={client}><WorkspaceSharePage /></QueryClientProvider>);
}

async function checkBack() {
  const back = await screen.findByRole("link", { name: /Back to <b>Studio<\/b>.*product.example:8443/ });
  expect(back).toHaveAttribute("rel", "noreferrer");
  expect(back).toHaveAttribute("href", address);
  expect(back.querySelector("b")).toBeNull();
  expect(back.querySelector('[dir="ltr"]')).toHaveTextContent("product.example:8443");
}

it.each([true, false])("offers personal CMA linking in an organization workspace with local sharing %s", async local => {
  const state = sharing();
  const profile = useAuthStore.getState().user!;
  useAuthStore.setState({ user: { ...profile, capabilities: { ...profile.capabilities!,
    enabled_features: ["assistant:workspaces", "assistant:workspace-cma-agents",
      ...(local ? ["assistant:guild", "assistant:nyxagent-engine", "assistant:workspace-org-agents"] : [])],
  } } });
  showSharingLink();
  expect(await screen.findByRole("button", { name: "CMA agent" })).toBeVisible();
  if (local) expect(screen.getByRole("dialog", { name: "Add an agent" })).toBeVisible();
  else expect(seen.some(endpoint => endpoint.includes("/agents?") || endpoint.includes("view=connections"))).toBe(false);
  await checkBack();
  expect(state.writes).toEqual([]);
});

it("opens an unselected choice, keeps the exact return link on close and after explicit confirmation", async () => {
  const state = sharing();
  const user = userEvent.setup();
  showSharingLink();
  const picker = await screen.findByRole("dialog", { name: "Share my agent" });
  expect(await within(picker).findByRole("button", { name: /Writer/ })).toBeVisible();
  expect(within(picker).getByRole("heading")).toHaveFocus();
  expect(screen.queryByRole("combobox")).toBeNull();
  expect(state.writes).toEqual([]);
  await checkBack();
  await user.keyboard("{Escape}");
  await checkBack();
  const reopen = screen.getByRole("button", { name: "Share my agent" });
  await waitFor(() => expect(reopen).toHaveFocus());
  await user.click(reopen);
  await user.click(await screen.findByRole("button", { name: /Writer/ }));
  expect(await screen.findByRole("combobox", { name: "Workspace tools" })).toHaveValue("off");
  expect(state.writes).toEqual([]);
  await checkBack();
  state.choice = shared;
  await user.click(screen.getByRole("button", { name: "Share" }));
  expect(await screen.findByText("Sharing settings saved.")).toBeVisible();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(state.writes).toEqual([["PUT", { workspace_id: workspace, tools: "off" }]]);
  await checkBack();
  expect(actions).toEqual([]);
});

it.each(["missing", "bad", "workspaces off", "sharing off", "engine off"])("keeps a verified way back without reading workspaces for %s", async (reason) => {
  if (reason === "missing") delete location.workspace;
  if (reason === "bad") location.workspace = "../other";
  if (reason === "workspaces off") login("first", false);
  if (reason === "sharing off") login("first", true, true);
  if (reason === "engine off") {
    const user = useAuthStore.getState().user!;
    useAuthStore.setState({ user: { ...user, capabilities: { ...user.capabilities!, enabled_features: ["assistant:workspaces", "assistant:guild"] } } });
  }
  showSharingLink();
  await checkBack();
  expect(screen.getByRole("alert")).toHaveTextContent(reason.endsWith("off") ? /isn’t enabled/ : /valid workspace ID/);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(seen).toEqual([]);
});

it.each(["absent", "viewer", "forbidden", "missing", "wrong workspace", "connections refused"])("hides all workspace details for %s", async (reason) => {
  sharing();
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (args) => {
    if (args.endpoint.includes("view=mine") && ["absent", "viewer"].includes(reason)) {
      return Response.json({ workspaces: reason === "absent" ? [] : [{ ...place, role: "viewer" }], organizations: {}, can_create_for: [] });
    }
    if (args.endpoint.includes("view=workspace")) {
      if (reason === "wrong workspace") return Response.json({ ...place, id: elsewhere });
      if (reason !== "connections refused") return new Response(null, { status: reason === "missing" ? 404 : 403 });
    }
    if (args.endpoint.includes("view=connections")) return new Response(null, { status: 403 });
    return request(args);
  };
  showSharingLink();
  expect(await screen.findByRole("alert")).toHaveTextContent("You don’t have access to this workspace or action.");
  expect(screen.queryByText(/Release team|Writer/)).toBeNull();
  expect(seen.some((endpoint) => endpoint.includes("/agents?"))).toBe(false);
  await checkBack();
});

it("rechecks a cached membership before showing its name or sharing controls", async () => {
  sharing();
  const warm = new QueryClient({ defaultOptions: { queries: { staleTime: 60_000 } } });
  const key = ["assistant-workspaces", "first", getAssistantIdentityRevision()];
  warm.setQueryData([...key, undefined, "mine", undefined, undefined], { workspaces: [place], organizations: {}, can_create_for: [] });
  warm.setQueryData([...key, workspace, "workspace", undefined, undefined], place);
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    seen.push(endpoint);
    return Response.json({ workspaces: [], organizations: {}, can_create_for: [] });
  };
  render(<QueryClientProvider client={warm}><WorkspaceSharePage /></QueryClientProvider>);
  expect(screen.queryByText(/Release team/)).toBeNull();
  expect(await screen.findByRole("alert")).toHaveTextContent("You don’t have access");
  expect(seen).toEqual(["/assistant/nyxagent/workspaces?view=mine"]);
  warm.clear();
});

it.each(["unmatched", "different address", "old replica"])("keeps the picker usable without a link for %s", async (reason) => {
  sharing();
  showSharingLink(reason === "old replica" ? new Response(null, { status: 404 })
    : reason === "unmatched" ? null : { ...registered, return_to: address + "&extra=1" });
  expect(await screen.findByRole("button", { name: /Writer/ })).toBeVisible();
  expect(screen.queryByRole("link", { name: /Back to/ })).toBeNull();
});

it("shows the registered scheme for a native app without a host", async () => {
  const target = "com.example.client:/back";
  showSharingLink({ client_name: "Studio", return_to: target }, target);
  expect(await screen.findByRole("link", { name: /Back to Studio.*com.example.client:/ })).toHaveAttribute("href", target);
});

it.each(["javascript:alert(1)", "//example.org/home"])("ignores even an echoed unsafe destination %s", async (target) => {
  sharing();
  showSharingLink({ ...registered, return_to: target }, target);
  expect(await screen.findByRole("button", { name: /Writer/ })).toBeVisible();
  expect(screen.queryByRole("link", { name: /Back to/ })).toBeNull();
});

it("opens the choice without a return pair when the connection is on the next page", async () => {
  sharing();
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (args) => args.endpoint.includes("view=connections") && !args.endpoint.includes("cursor=")
    ? Response.json({ items: [], next_cursor: "next" }) : request(args);
  render(<QueryClientProvider client={client}><WorkspaceSharePage /></QueryClientProvider>);
  await userEvent.click(await screen.findByRole("button", { name: "Load more" }));
  expect(await screen.findByRole("button", { name: /Writer/ })).toBeVisible();
  expect(screen.queryByRole("link", { name: /Back to/ })).toBeNull();
  expect(actions).toEqual([]);
});

async function pickAgent(nyxbot = false) {
  const user = userEvent.setup();
  show();
  const opener = await screen.findByRole("button", { name: "Share my agent" });
  await user.click(opener);
  const dialog = screen.getByRole("dialog");
  await user.click(await within(dialog).findByRole("button", { name: nyxbot ? /NyxBot/ : /Writer/ }));
  return { user, opener, dialog };
}

it("shares NyxBot with one keyboard action and waits for workspace confirmation before refreshing the list", async () => {
  const state = sharing(unshared, true);
  const { user, dialog } = await pickAgent(true);
  const share = await screen.findByRole("button", { name: "Share" });
  expect(dialog).toHaveAccessibleName("Share NyxBot with Release team");
  expect(dialog).toHaveTextContent(/You and your agents can give it work/);
  expect(dialog).toHaveTextContent(/You pay/);
  expect(dialog).toHaveTextContent(/work history/);
  expect(dialog).toHaveTextContent(/Personal NyxID agent/);
  expect(dialog).toHaveTextContent(/Permission mode: Auto. It asks before sensitive or destructive actions./);
  expect(dialog).not.toHaveTextContent(/Guild|Review changes|Save changes/i);
  expect(screen.queryByRole("switch")).toBeNull();
  expect(screen.queryByRole("combobox")).toBeNull();
  expect(state.writes).toEqual([]);
  state.choice = { ...shared, tools: "read_and_create", status: "pending" };
  expect(screen.getByRole("heading", { name: "Share NyxBot with Release team" })).toHaveFocus();
  await user.tab();
  await user.tab();
  expect(share).toHaveFocus();
  await user.keyboard("{Enter}");
  expect(await screen.findByText("Updating workspace sharing…")).toBeVisible();
  expect(state.writes).toEqual([["PUT", { workspace_id: workspace }]]);
  expect(screen.getByRole("dialog")).toBe(dialog);
  expect(screen.queryByRole("button", { name: "Share" })).toBeNull();
  state.visible = true;
  state.choice = { ...shared, tools: "read_and_create" };
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull(), { timeout: 4000 });
  expect(await screen.findByText("NyxBot")).toBeVisible();
  expect(state.writes).toHaveLength(1);
});

it("retains a specialist’s tools and explains a failed share in place before retry", async () => {
  const state = sharing();
  const { user, dialog, opener } = await pickAgent();
  const tools = await screen.findByRole("combobox", { name: "Workspace tools" });
  expect(tools).toHaveValue("off");
  expect(dialog).toHaveAccessibleName("Share Writer with Release team");
  await user.selectOptions(tools, "read_and_create");
  state.error = 400;
  await user.click(screen.getByRole("button", { name: "Share" }));
  expect(await within(dialog).findByRole("alert")).toBeVisible();
  expect(dialog).not.toHaveTextContent(/Guild/i);
  expect(tools).toHaveValue("read_and_create");
  state.error = 0;
  state.choice = { ...shared, tools: "read_and_create" };
  await user.click(screen.getByRole("button", { name: "Share" }));
  await waitFor(() => expect(opener).toHaveFocus());
  expect(state.writes).toEqual(Array(2).fill(["PUT", { workspace_id: workspace, tools: "read_and_create" }]));
});

it("saves changed specialist tools directly for an existing share here", async () => {
  const state = sharing({ ...shared, tools: "read" });
  const { user, dialog } = await pickAgent();
  const tools = await screen.findByRole("combobox", { name: "Workspace tools" });
  expect(tools).toHaveValue("read");
  expect(dialog).toHaveTextContent("Shared with the workspace.");
  expect(screen.getByRole("button", { name: "Stop sharing" })).toBeEnabled();
  const save = screen.getByRole("button", { name: "Save" });
  expect(save).toBeDisabled();
  await user.selectOptions(tools, "off");
  state.choice = shared;
  await user.click(save);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(state.writes).toEqual([["PUT", { workspace_id: workspace, tools: "off" }]]);
});

it("shows a disabled NyxBot here and confirms withdrawal once, including keyboard cancellation", async () => {
  const state = sharing({ ...shared, status: "disabled" }, true);
  const { user, dialog } = await pickAgent(true);
  const stop = await screen.findByRole("button", { name: "Stop sharing" });
  expect(dialog).toHaveTextContent("This agent is disabled in the workspace.");
  expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
  await user.click(stop);
  expect(dialog).toHaveAccessibleName("Stop sharing NyxBot with Release team?");
  expect(state.writes).toEqual([]);
  expect(screen.getByRole("heading", { name: "Stop sharing NyxBot with Release team?" })).toHaveFocus();
  await user.tab();
  expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();
  await user.keyboard("{Enter}");
  await user.click(screen.getByRole("button", { name: "Stop sharing" }));
  expect(state.writes).toEqual([]);
  await user.click(screen.getByRole("button", { name: "Stop sharing" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(state.writes).toEqual([["DELETE", null]]);
});

it("starts fresh consent here while naming the agent’s other workspace", async () => {
  const other = { ...shared, workspace_id: elsewhere, tools: "read", generation: 4,
    description: "Internal", show_skills: true, show_model: true };
  const state = sharing({ ...other, shares: [other], can_share_multiple: true, can_describe: true });
  const { user, dialog } = await pickAgent();
  expect(await screen.findByText("Also shared with Design studio.")).toBeVisible();
  expect(dialog).toHaveAccessibleName("Share Writer with Release team");
  expect(screen.queryByRole("button", { name: "Stop sharing" })).toBeNull();
  expect(screen.getByLabelText("Workspace description")).toHaveValue("");
  expect(screen.getByRole("combobox")).toHaveValue("off");
  await user.click(screen.getByRole("button", { name: "Share" }));
  await waitFor(() => expect(state.writes).toEqual([["PUT", {
    workspace_id: workspace, generation: 0, description: "", tools: "off",
  }]]));
});

it.each([0, 1, 2])("omits inactive shares and counts %i unnamed workspaces", async count => {
  const rows = ["active", "pending", "paused", "blocked", "disabled", "retrying", "archiving", "archived"]
    .map((status, i) => ({ ...shared, workspace_id: workspace.slice(0, -2) + String(i + 10), status, generation: 1 }));
  rows[0]!.workspace_id = elsewhere;
  rows.splice(1 + count, 2 - count);
  sharing({ ...shared, generation: 1, shares: rows, can_share_multiple: true }, true);
  const { dialog } = await pickAgent(true);
  const suffix = ["", ", 1 other workspace", ", 2 other workspaces"][count];
  expect(await screen.findByText(`Also shared with Design studio${suffix}.`)).toBeVisible();
  expect(dialog).not.toHaveTextContent("wsp_");
});

it("does not describe blocked places as shared", async () => {
  const blocked = { ...shared, workspace_id: elsewhere, generation: 1, status: "blocked" };
  sharing({ ...blocked, shares: [blocked], can_share_multiple: true }, true);
  const { dialog } = await pickAgent(true);
  await screen.findByRole("button", { name: "Share" });
  expect(dialog).not.toHaveTextContent(/Also shared with|wsp_/);
});

it("explains why another workspace is unavailable while servers are updating", async () => {
  const other = { ...shared, workspace_id: elsewhere, generation: 3 };
  const state = sharing({ ...other, shares: [other], can_share_multiple: false });
  await pickAgent();
  expect(await screen.findByText(/another workspace is temporarily unavailable/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Share" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Stop sharing" })).toBeNull();
  expect(state.writes).toEqual([]);
});

it("names the other workspace, waits for archive and requires fresh consent before moving", async () => {
  const state = sharing({ ...shared, workspace_id: elsewhere, tools: "read" });
  const { user, dialog } = await pickAgent();
  const stop = await screen.findByRole("button", { name: "Stop sharing" });
  expect(dialog).toHaveTextContent("Design studio");
  expect(screen.queryByRole("button", { name: "Share" })).toBeNull();
  expect(screen.queryByRole("combobox")).toBeNull();
  await user.click(stop);
  expect(dialog).toHaveAccessibleName("Stop sharing Writer with Design studio?");
  state.withdrawal = { ...unshared, workspace_id: elsewhere, status: "archiving" };
  await user.click(screen.getByRole("button", { name: "Stop sharing" }));
  expect(await screen.findByText(/archiving the agent/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Share" })).toBeNull();
  state.choice = unshared;
  expect(await screen.findByRole("button", { name: "Share" }, { timeout: 4000 })).toBeEnabled();
  expect(dialog).toHaveAccessibleName("Share Writer with Release team");
  expect(screen.getByRole("combobox", { name: "Workspace tools" })).toHaveValue("off");
  expect(state.writes).toEqual([["DELETE", null]]);
});

it("can retry a failed sharing read without disclosing an inaccessible workspace ID", async () => {
  const hidden = elsewhere.slice(0, -1) + "8";
  const state = sharing({ ...shared, workspace_id: hidden });
  state.loadError = true;
  const { user, opener, dialog } = await pickAgent();
  expect(await within(dialog).findByRole("alert")).toBeVisible();
  expect(dialog).not.toHaveTextContent(/Guild/i);
  state.loadError = false;
  await user.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByRole("button", { name: "Stop sharing" })).toBeEnabled();
  expect(dialog).toHaveTextContent("Workspace name unavailable");
  expect(dialog).not.toHaveTextContent(hidden);
  await user.keyboard("{Escape}");
  await waitFor(() => expect(opener).toHaveFocus());
  expect(state.writes).toEqual([]);
});

it("retries a list refresh after confirmation without submitting a second share", async () => {
  const state = sharing();
  const { user, dialog } = await pickAgent();
  const share = await screen.findByRole("button", { name: "Share" });
  state.choice = shared;
  state.listError = true;
  await user.click(share);
  expect(await within(dialog).findByRole("alert")).toHaveTextContent("Couldn’t refresh the agent list.");
  state.listError = false;
  state.visible = true;
  await user.click(within(dialog).getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(screen.getByText("Writer")).toBeVisible();
  expect(state.writes).toEqual([["PUT", { workspace_id: workspace, tools: "off" }]]);
});

it("keeps the assignment draft and restores focus when a live event replaces its empty picker", async () => {
  const state = sharing();
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Create work" }));
  const assignment = screen.getByRole("dialog", { name: "Create work" });
  const title = within(assignment).getByRole("textbox", { name: "Title" });
  await user.type(title, "A draft");
  await user.click(await within(assignment).findByRole("button", { name: "Share my agent" }));
  await user.click(await screen.findByRole("button", { name: /Writer/ }));
  const share = await screen.findByRole("button", { name: "Share" });
  state.choice = { ...shared, status: "pending" };
  await user.click(share);
  state.visible = true;
  event("changed", next);
  await waitFor(() => expect(within(assignment).queryByText("Share my agent")).toBeNull());
  expect(screen.getByRole("dialog", { name: "Writer in Release team" })).toBeVisible();
  state.choice = shared;
  const assignee = await within(assignment).findByRole("combobox", { name: "Assign to" }, { timeout: 4000 });
  await waitFor(() => expect(assignee).toHaveFocus());
  expect(assignee).toHaveTextContent("Writer");
  expect(title).toHaveValue("A draft");
  expect(actions).toEqual([]);
  expect(state.writes).toHaveLength(1);
});

it("does not withdraw a different share that replaced the one under review", async () => {
  const state = sharing(shared);
  const { user, dialog } = await pickAgent();
  await user.click(await screen.findByRole("button", { name: "Stop sharing" }));
  state.choice = { ...shared, workspace_id: elsewhere };
  await user.click(screen.getByRole("button", { name: "Stop sharing" }));
  await waitFor(() => expect(dialog).toHaveAccessibleName("Writer in Design studio"));
  expect(state.writes).toEqual([]);
});

it("reloads a conflicting share and never replaces another workspace on retry", async () => {
  const state = sharing();
  const { user, dialog } = await pickAgent();
  const share = await screen.findByRole("button", { name: "Share" });
  state.choice = { ...shared, workspace_id: elsewhere };
  state.error = 409;
  await user.click(share);
  expect(await within(dialog).findByRole("button", { name: "Stop sharing" })).toBeVisible();
  expect(dialog).toHaveTextContent("Design studio");
  expect(dialog).not.toHaveTextContent(/Guild/i);
  expect(screen.queryByRole("button", { name: "Share" })).toBeNull();
  expect(state.writes).toHaveLength(1);
});

it.each(["admin","member"])("requires explicit admin confirmation to turn on agents as a %s", async (effective) => {
  role = effective;
  enableSharing();
  const user = userEvent.setup();
  show();
  await screen.findByText("Live");
  if (role === "member") {
    expect(await screen.findByText(/Ask a workspace administrator to turn on agents/)).toBeVisible();
    expect(screen.queryByText("Turn on agents")).toBeNull();
    return;
  }
  await user.click(await screen.findByRole("button", {name:"Turn on agents"}));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(/Each person still chooses/)).toBeVisible();
  expect(actions).toHaveLength(0);
  await user.click(dialog.getByRole("button", {name:"Turn on agents"}));
  await waitFor(() => expect(actions).toEqual([{kind:"connect_nyxid"}]));
});

it.each([
  [409, "invalid_state", /current state/],
  [403, "person_required", /Sign in again/],
] as const)("keeps failed work visible and refreshes after %i %s", async (code, reason, message) => {
  role = "admin";
  location.item = item;
  status = "failed";
  response = code;
  refusal = reason;
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", {name:"Start again"}));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", {name:"Start again"}));
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  await waitFor(() => expect(seen.filter((url) => url.includes("view=mine"))).toHaveLength(2));
  expect(actions).toEqual([{kind:"start", item}]);
});

it("distinguishes identical agent names in the assignment picker without changing the IDs", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  const other = { type: "member", id: member.slice(0, -1) + "2" };
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.endpoint.includes("view=members")) return Response.json({ items: [
      { ...person, display_name: "Taylor" }, { ...other, display_name: "Mara" },
    ] });
    if (args.endpoint.includes("view=agents")) return Response.json({ items: [
      { ...agent, name: "NyxBot", owner: person }, { ...pixel, name: "NyxBot", owner: other },
    ] });
    return request(args);
  };
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Create work" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(await dialog.findByRole("option", { name: /NyxBot.*You/ })).toHaveValue(agent.id);
  const target = dialog.getByRole("option", { name: /NyxBot.*Mara/ });
  expect(target).toHaveValue(pixel.id);
  await userEvent.selectOptions(dialog.getByRole("combobox", { name: "Assign to" }), pixel.id);
  expect(dialog.getByText("Mara")).toBeVisible();
});

it("uses the service decision for new work and shows the payer and waits", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (args) => {
    if (!args.endpoint.includes("view=agents")) return request(args);
    const old = new Date(Date.now() - 3.5 * 3_600_000).toISOString();
    const own = {...agent, last_seen_at:old, name:"My NyxBot", owner:{type:"member", id:member}, access:"owner"};
    return Response.json({items:[
      own,
      {...own, id:agent.id.slice(0,-1)+"1", owner:{type:"member", id:member.slice(0,-1)+"1"}, name:"Private", may_start:{allowed:false,obstacles:["giver"]}},
      {...agent, id:agent.id.slice(0,-1)+"2", runtime_id:agent.runtime_id.slice(0,-1)+"2", name:"Translator", access:"workspace"},
      {...agent, id:agent.id.slice(0,-1)+"3", access:"workspace", state:"paused", name:"Artist", may_start:{allowed:true,obstacles:["paused"]}},
      {...agent, id:agent.id.slice(0,-1)+"4", access:"workspace", name:"Reviewer", may_start:{allowed:false,obstacles:["reviewer"]}},
      {...agent, id:agent.id.slice(0,-1)+"5", access:"department", name:"Research", may_start:{allowed:true,obstacles:["disconnected"]}},
      {...agent, id:agent.id.slice(0,-1)+"6", access:"department", name:"Writer", may_start:{allowed:true,obstacles:["future"]}},
      {...agent, id:agent.id.slice(0,-1)+"8", state:"future", name:"Unfamiliar"},
      {...agent, id:agent.id.slice(0,-1)+"7", last_seen_at:old, name:"Editor", may_start:{allowed:true,obstacles:["offline"]}},
    ]});
  };
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", {name:"Create work"}));
  const dialog = within(screen.getByRole("dialog"));
  expect(await dialog.findByRole("option", {name:/My NyxBot.*NyxID/})).toBeVisible();
  expect(dialog.queryByRole("option", {name:/Private|Reviewer|Unfamiliar/})).toBeNull();
  expect(dialog.getByRole("option", {name:/Artist.*Paused/})).toBeVisible();
  expect(dialog.getByRole("option", {name:/Research.*Waiting for a workspace connection/})).toBeVisible();
  expect(dialog.getByRole("option", {name:/Writer.*Work may have to wait/})).toBeEnabled();
  expect(dialog.getByRole("option", {name:/Editor.*Offline.*Last seen 3 hours ago/})).toBeEnabled();
  expect(dialog.queryByRole("option", {name:/My NyxBot.*Offline/})).toBeNull();
  expect(dialog.getByRole("option", {name:/Translator.*Other product/})).toBeVisible();
  await user.selectOptions(dialog.getByLabelText("Assign to"), agent.id);
  expect(dialog.getByText(/You pay for this agent/)).toBeVisible();
});

it.each(["viewer", "member"])("shows departments and shared agents as plain text without management controls to a %s", async (effective) => {
  departments = [department, second, archived];
  role = effective;
  const user = userEvent.setup();
  show();
  for (const d of departments) await user.click(await screen.findByText(d.name));
  expect(screen.getAllByText(department.description)).toHaveLength(3);
  for (const d of departments) {
    const row = within(screen.getByText(d.name).closest("details")!);
    expect(row.getByRole("list")).toHaveTextContent("Pixel of NorthEditor of North");
  }
  expect(screen.queryByRole("img")).toBeNull();
  expect(screen.queryByRole("button", { name: /Create department|Edit|Archive/ })).toBeNull();
});

const grant = { status: "grant", review: "reviewed" };
const grantText = "This agent will be able to create work for others in this workspace.";

it("shows the creation grant before appointing a lead and blocks unavailable specialists", async () => {
  role = "admin";
  mapResponses(view => view === "agents" ? { items: [
    { ...agent, leadership: { status: "unavailable" } }, { ...pixel, owner: person, leadership: grant },
  ] } : undefined);
  const u = userEvent.setup();
  show();
  await u.click(await screen.findByRole("button", { name: "Create department" }));
  const dialog = within(screen.getByRole("dialog"));
  await u.type(dialog.getByLabelText("Department name"), "Design");
  const save = dialog.getByRole("button", { name: "Create department" });
  const lead = dialog.getByLabelText("Department lead");
  await u.selectOptions(lead, agent.id);
  expect(dialog.getByText(/can’t take this role/)).toBeVisible();
  expect(save).toBeDisabled();
  await u.selectOptions(lead, pixel.id);
  expect(dialog.getByText(grantText)).toBeVisible();
  expect(actions).toEqual([]);
  await u.click(save);
  await waitFor(() => expect(actions).toEqual([{ kind: "create_department", grant: grant.review,
    fields: { name: "Design", description: "", leader: pixel.id, members: [], routing: "leader" } }]));
});

it("opens the coordinator choice from a setup link without making a change", async () => {
  role = "owner";
  location.settings = 1;
  const u = userEvent.setup();
  show();
  const dialog = within(await screen.findByRole("dialog", { name: "Workspace settings" }));
  expect(dialog.getByLabelText("Coordinator")).toBeVisible();
  await u.click(dialog.getByRole("button", { name: "Back" }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(navigate).toHaveBeenCalledWith({ to: "/assistant/workspaces", search: { workspace }, replace: true });
  expect(actions).toEqual([]);
});

it.each([
  ["owner", "lead"], ["owner", "coordinator"],
  ["administrator", "lead"], ["administrator", "coordinator"],
])("shows who can grant creation without blocking the %s hint for a %s", async (status, roleName) => {
  role = "admin";
  const coordinator = roleName === "coordinator";
  mapResponses(view => view === "agents" ? { items: [agent, { ...pixel, leadership: { status } }] } : undefined);
  const u = userEvent.setup();
  show();
  await u.click(await screen.findByRole("button", { name: coordinator ? "Workspace settings" : "Create department" }));
  const dialog = within(screen.getByRole("dialog"));
  if (!coordinator) await u.type(dialog.getByLabelText("Department name"), "Design");
  await u.selectOptions(dialog.getByLabelText(coordinator ? "Coordinator" : "Department lead"), pixel.id);
  expect(dialog.getByText(status === "owner" ? /Its owner can allow/ : /An organization administrator can allow/)).toBeVisible();
  expect(dialog.queryByRole("alert")).toBeNull();
  const button = dialog.getByRole("button", { name: coordinator ? "Save" : "Create department" });
  expect(button).toBeEnabled();
  await u.click(button);
  await waitFor(() => expect(actions).toHaveLength(1));
  expect(actions[0]).toEqual(coordinator
    ? { kind: "settings", name: place.name, revision: place.revision, coordinator: { action: "appoint", agent: pixel.id, reads_all: true } }
    : { kind: "create_department", fields: { name: "Design", leader: pixel.id, description: "", routing: "leader", members: [] } });
});

it("shows saving without a refusal while a leadership grant syncs", async () => {
  role = "admin";
  mapResponses(view => view === "agents" ? { items: [agent, { ...pixel, leadership: { status: "saving" } }] } : undefined);
  const u = userEvent.setup();
  show();
  await u.click(await screen.findByRole("button", { name: "Create department" }));
  const dialog = within(screen.getByRole("dialog"));
  await u.type(dialog.getByLabelText("Department name"), "Design");
  await u.selectOptions(dialog.getByLabelText("Department lead"), pixel.id);
  expect(dialog.getByRole("status")).toHaveTextContent("Saving…");
  expect(dialog.queryByRole("alert")).toBeNull();
  expect(dialog.getByRole("button", { name: "Create department" })).toBeDisabled();
});

it("keeps the department key after a lost response when the grant is already active", async () => {
  role = "admin";
  let ready = false;
  mapResponses(view => view === "agents" ? { items: [
    { ...pixel, owner: person, leadership: ready ? { status: "ready" } : grant },
  ] } : undefined);
  const u = userEvent.setup();
  show();
  await u.click(await screen.findByRole("button", { name: "Create department" }));
  const dialog = within(screen.getByRole("dialog"));
  await u.type(dialog.getByLabelText("Department name"), "Design");
  await u.selectOptions(dialog.getByLabelText("Department lead"), pixel.id);
  const save = dialog.getByRole("button", { name: "Create department" });
  response = 503;
  await u.click(save);
  expect(await dialog.findByRole("alert")).toHaveTextContent("Workspaces cannot be reached");
  expect(actions[0]).toMatchObject({ grant: grant.review });
  ready = true;
  response = 200;
  act(() => event("changed", next));
  await waitFor(() => expect(dialog.queryByText(grantText)).toBeNull());
  await u.click(save);
  await waitFor(() => expect(keys).toHaveLength(2));
  expect(keys[1]).toBe(keys[0]);
  expect(actions[1]).not.toHaveProperty("grant");
});

it("shows read access and creation together before a coordinator change and keeps removal separate", async () => {
  role = "owner";
  mapResponses(view => view === "agents" ? { items: [agent, { ...pixel, owner: person, leadership: grant }] } : undefined);
  const u = userEvent.setup();
  show();
  const settings = await screen.findByRole("button", { name: "Workspace settings" });
  await u.click(settings);
  const dialog = within(screen.getByRole("dialog"));
  const select = dialog.getByLabelText("Coordinator");
  expect(select).toHaveValue(agent.id);
  await u.selectOptions(select, pixel.id);
  expect(dialog.getByText(/can read all work in this workspace/)).toBeVisible();
  expect(dialog.getByText(grantText)).toBeVisible();
  expect(actions).toEqual([]);
  await u.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "settings", name: place.name, revision: place.revision,
    coordinator: { action: "appoint", agent: pixel.id, reads_all: true, grant: grant.review } }]));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await u.click(settings);
  await u.selectOptions(screen.getByLabelText("Coordinator"), "");
  await u.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions[1]).toMatchObject({ coordinator: { action: "remove" } }));
});

it("offers an ordinary member the repair for their own department lead", async () => {
  role = "member";
  departments = [department];
  mapResponses(view => view === "agents" ? { items: [
    { ...agent, leadership: { status: "administrator" } }, { ...pixel, owner: person, leadership: grant },
  ] } : undefined);
  const u = userEvent.setup();
  show();
  const fix = await screen.findByRole("button", { name: "Allow creation of work" });
  expect(screen.getByText(/An organization administrator can allow/)).toBeVisible();
  expect(actions).toEqual([]);
  await u.click(fix);
  await waitFor(() => expect(actions).toEqual([{ kind: "grant_creation", agent: pixel.id, department: department.id, grant: grant.review }]));
});

it("creates a department with only agents to choose as lead and workers", async () => {
  role = "admin";
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Create department" }));
  const dialog = within(screen.getByRole("dialog"));
  const create = dialog.getByRole("button", { name: "Create department" });
  expect(create).toBeDisabled();
  await user.type(dialog.getByLabelText("Department name"), "Design");
  await user.type(dialog.getByLabelText("Description (optional)"), "Cover art");
  await user.selectOptions(dialog.getByLabelText("Department lead"), pixel.id);
  expect(dialog.queryByText(/Taylor|Former/)).toBeNull();
  expect(dialog.getByRole("checkbox", { name: /Pixel/ })).toBeChecked();
  expect(dialog.getByRole("checkbox", { name: /Pixel/ })).toBeDisabled();
  await user.click(dialog.getByRole("checkbox", { name: /Editor/ }));
  await user.selectOptions(dialog.getByLabelText("Who chooses the worker?"), "open");
  await user.click(create);
  await waitFor(() => expect(actions).toEqual([{ kind: "create_department",
    fields: { name: "Design", description: "Cover art", leader: pixel.id, members: [agent.id], routing: "open" } }]));
});

it("sends department instructions on creation and counts Unicode characters", async () => {
  role = "admin";
  show();
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Create department" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.type(dialog.getByLabelText("Department name"), "Delivery");
  await user.selectOptions(dialog.getByLabelText("Department lead"), pixel.id);
  const field = dialog.getByLabelText("Instructions");
  expect(field).toHaveAccessibleDescription(/What every agent of this department gets with its work/);
  const create = dialog.getByRole("button", { name: "Create department" });
  const instructions = "🧪".repeat(20000);
  fireEvent.change(field, { target: { value: instructions + "!" } });
  expect(create).toBeDisabled();
  expect(field).toHaveAccessibleErrorMessage(/20,000/);
  fireEvent.change(field, { target: { value: instructions } });
  await user.click(create);
  await waitFor(() => expect(actions[0]).toMatchObject({ kind: "create_department", fields: { instructions } }));
});

it.each(["owner", "admin", "member"])("shows department instructions as text and gates edits for %s", async current => {
  role = current;
  const instructions = "Read <b>every</b> change.\nCheck the results.";
  mapResponses(v => v === "departments" ? { items: [{ ...department, instructions }] } : undefined);
  show();
  const user = userEvent.setup();
  await user.click(await screen.findByText(department.name));
  const row = within(screen.getByText(department.name).closest("details")!);
  expect(row.getByText(/Read <b>every/)).toBeVisible();
  if (current === "member") {
    expect(row.queryByRole("button", { name: "Edit" })).toBeNull();
    return;
  }
  await user.click(row.getByRole("button", { name: "Edit" }));
  const dialog = within(screen.getByRole("dialog"));
  const field = dialog.getByLabelText("Instructions");
  expect(field).toHaveValue(instructions);
  await user.clear(field);
  if (current === "admin") await user.type(field, "Verify each part");
  await user.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "edit_department", department: department.id, revision: 7,
    fields: { instructions: current === "owner" ? "" : "Verify each part" } }]));
});

async function openDepartment(button = "Edit") {
  role = "owner";
  departments = [department, archived];
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByText(archived.name));
  const closed = within(screen.getByText(archived.name).closest("details")!);
  expect(closed.queryByRole("button", { name: "Edit" })).toBeNull();
  expect(closed.queryByRole("button", { name: "Archive" })).toBeNull();
  await user.click(screen.getByText(department.name));
  await user.click(screen.getByRole("button", { name: button }));
  return { user, dialog: within(screen.getByRole("dialog")) };
}

it("changes lead, retains the former lead until removed, and edits only changed fields", async () => {
  const { user, dialog } = await openDepartment();
  await user.selectOptions(dialog.getByLabelText("Department lead"), agent.id);
  const previous = dialog.getByRole("checkbox", { name: /Pixel/ });
  expect(previous).toBeChecked();
  await user.click(previous);
  await user.clear(dialog.getByLabelText("Description (optional)"));
  await user.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "edit_department", department: department.id, revision: 7,
    fields: { leader: agent.id, members: [], description: "" } }]));
});

it.each(["Edit", "Archive"])("blocks a stale %s after a live update without replacing the draft", async (button) => {
  const { user, dialog } = await openDepartment(button);
  if (button === "Edit") await user.type(dialog.getByLabelText("Department name"), " team");
  departments = [{ ...department, revision: 8, name: "Changed elsewhere" }];
  act(() => event("changed", next));
  expect(await dialog.findByRole("alert")).toHaveTextContent("This department changed");
  if (button === "Edit") expect(dialog.getByLabelText("Department name")).toHaveValue("Editorial team");
  expect(dialog.getByRole("button", { name: button === "Edit" ? "Save" : "Archive department" })).toBeDisabled();
  expect(actions).toHaveLength(0);
  await user.click(dialog.getByRole("button", { name: "Back" }));
  await user.click(screen.getByRole("button", { name: "Edit" }));
  expect(screen.getByLabelText("Department name")).toHaveValue("Changed elsewhere");
});

it("refreshes on a 412 and never applies an old edit to the new revision", async () => {
  const { user, dialog } = await openDepartment();
  await user.type(dialog.getByLabelText("Department name"), " team");
  departments = [{ ...department, revision: 9 }];
  response = 412;
  await user.click(dialog.getByRole("button", { name: "Save" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent("This department changed");
  await waitFor(() => expect(seen.filter((url) => url.includes("view=departments"))).toHaveLength(2));
  expect(dialog.getByRole("button", { name: "Save" })).toBeDisabled();
  expect(actions).toEqual([{ kind: "edit_department", department: department.id, revision: 7, fields: { name: "Editorial team" } }]);
});

it("confirms archive by revision and reuses the key after an uncertain result", async () => {
  const { user, dialog } = await openDepartment("Archive");
  expect(dialog.getByText(/Queued work waits/)).toBeVisible();
  expect(actions).toHaveLength(0);
  response = 503;
  const confirm = dialog.getByRole("button", { name: "Archive department" });
  await user.click(confirm);
  expect(await dialog.findByRole("alert")).toHaveTextContent("Workspaces cannot be reached");
  response = 200;
  await user.click(confirm);
  await waitFor(() => expect(keys).toHaveLength(2));
  expect(keys[1]).toBe(keys[0]);
  expect(actions[0]).toEqual({ kind: "archive_department", department: department.id, revision: 7 });
});

it("removes the department editor if the receiver withdraws the role", async () => {
  const { user, dialog } = await openDepartment();
  await user.type(dialog.getByLabelText("Department name"), " team");
  role = "viewer";
  response = 403;
  refusal = "refused";
  await user.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Create department" })).toBeNull();
});

it("keeps agents from unloaded pages when replacing the roster", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  const writer = { ...agent, name: "Writer", id: agent.id.slice(0, -1) + "2" };
  globalThis.__nyxidAssistantHttpMock = (args) => args.endpoint.includes("view=agents")
    ? Response.json({ items: [pixel, writer], next_cursor: "later" }) : request(args);
  const { user, dialog } = await openDepartment();
  expect(dialog.getByRole("button", { name: "Load more agents" })).toBeVisible();
  expect(dialog.getByRole("checkbox", { name: /Agent/ })).toBeChecked();
  await user.click(dialog.getByRole("checkbox", { name: /Writer/ }));
  await user.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "edit_department", department: department.id, revision: 7,
    fields: { members: [agent.id, writer.id] } }]));
});

it.each([false, true])("keeps an old person lead outside the choices and only replaces people on confirmation (%s)", async (replace) => {
  role = "owner";
  departments = [{ ...department, leader: person, members: [person, editor] }];
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByText("Lead · A person"));
  expect(screen.getByRole("list")).toHaveTextContent("Editor");
  expect(screen.getByRole("list")).not.toHaveTextContent("Taylor");
  await user.click(screen.getByRole("button", { name: "Edit" }));
  const dialog = within(screen.getByRole("dialog"));
  const save = dialog.getByRole("button", { name: "Save" });
  expect(dialog.queryByText(/Taylor/)).toBeNull();
  await user.clear(dialog.getByLabelText("Description (optional)"));
  if (replace) {
    await user.selectOptions(dialog.getByLabelText("Department lead"), pixel.id);
    expect(save).toBeDisabled();
    await user.click(dialog.getByRole("checkbox", { name: /Replace people/ }));
  }
  await user.click(save);
  await waitFor(() => expect(actions).toEqual([{ kind: "edit_department", department: department.id, revision: 7,
    fields: replace ? { description: "", leader: pixel.id, members: [agent.id] } : { description: "" } }]));
});

it("reads historical work assigned to a person and lets an agent take over", async () => {
  location.item = item;
  planning = { originator: member, assignee: person };
  const user = userEvent.setup();
  show();
  expect(await screen.findByText(/PR-42 · Queued · Taylor/)).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Reassign work" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.queryByRole("option", { name: /Taylor/ })).toBeNull();
  await user.selectOptions(dialog.getByLabelText("Assign to"), agent.id);
  await user.click(dialog.getByRole("button", { name: "Reassign work" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "assign", item, assignee: agent.id }]));
});

it("leaves the board usable without management controls when the department read fails", async () => {
  role = "owner";
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (args) => args.endpoint.includes("view=departments")
    ? Response.json({ error: "unavailable" }, { status: 503 }) : request(args);
  show();
  expect(await screen.findByRole("alert")).toHaveTextContent("Some entries couldn’t be loaded.");
  expect(screen.queryByText("Create department")).toBeNull();
  expect(screen.getByText(entry.title)).toBeVisible();
  expect(screen.getByRole("button", { name: "Create work" })).toBeEnabled();
  globalThis.__nyxidAssistantHttpMock = request;
  await userEvent.setup().click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText("No departments yet.")).toBeVisible();
  expect(screen.getByRole("button", { name: "Create department" })).toBeEnabled();
});

it("blocks saving a new department when its chosen lead is archived", async () => {
  role = "owner";
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Create department" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.type(dialog.getByLabelText("Department name"), "Design");
  await user.selectOptions(dialog.getByLabelText("Department lead"), pixel.id);
  const create = dialog.getByRole("button", { name: "Create department" });
  expect(create).toBeEnabled();
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (args) => args.endpoint.includes("view=agents")
    ? Response.json({ items: [agent, { ...pixel, state: "archived" }] }) : request(args);
  act(() => event("changed", next));
  expect(await dialog.findByRole("alert")).toHaveTextContent("A selected agent is no longer available.");
  expect(create).toBeDisabled();
  expect(dialog.queryByRole("option", { name: "Pixel" })).toBeNull();
  await user.selectOptions(dialog.getByLabelText("Department lead"), agent.id);
  expect(create).toBeEnabled();
  expect(actions).toHaveLength(0);
});

it("withholds department changes even from an owner in an archived workspace", async () => {
  role = "owner";
  departments = [department];
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (args) => args.endpoint.includes("view=workspace")
    ? Response.json({ ...place, state: "archived" }) : request(args);
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByText(department.name));
  expect(screen.queryByRole("button", { name: /Create department|Edit|Archive/ })).toBeNull();
});

it("does not submit an assignment after the chosen department is archived", async () => {
  departments = [department];
  planning = { originator: member };
  location.item = item;
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Assign work" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.selectOptions(dialog.getByLabelText("Assign to"), department.id);
  const assign = dialog.getByRole("button", { name: "Assign work" });
  expect(assign).toBeEnabled();
  departments = [{ ...department, revision: 8, state: "archived" }];
  act(() => event("changed", next));
  expect(await dialog.findByRole("alert")).toHaveTextContent("The assignee is no longer available.");
  expect(assign).toBeDisabled();
  expect(actions).toHaveLength(0);
});

it("marks sparse and failed department pages and retries without submitting the form", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  let pages = 0;
  globalThis.__nyxidAssistantHttpMock = (args) => {
    if (!args.endpoint.includes("view=departments")) return request(args);
    if (!args.endpoint.includes("cursor=more")) return Response.json({ items: [], next_cursor: "more" });
    if (pages++ < 2) return Response.json({ error: "unavailable" }, { status: 503 });
    return Response.json({ items: [second] });
  };
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Create work" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.click(await dialog.findByRole("button", { name: "Load more departments" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent("Some entries couldn’t be loaded.");
  await user.click(dialog.getByRole("button", { name: "Retry" }));
  expect(await dialog.findByRole("option", { name: second.name })).toBeInTheDocument();
  expect(actions).toHaveLength(0);
  expect(pages).toBe(3);
});

it.each(["create", "assign", "decide", "route"])("offers departments only for a supported %s target", async (kind) => {
  departments = [second, archived];
  if (kind !== "create") location.item = item;
  planning = { originator: member };
  askKind = kind === "route" ? "routing" : "decision";
  options = ["reassign"];
  const user = userEvent.setup();
  show();
  const title = kind === "create" ? "Create work" : kind === "assign" ? "Assign work" : kind === "decide" ? "Make a decision" : "Choose a worker";
  await user.click(await screen.findByRole("button", { name: title }));
  const dialog = within(screen.getByRole("dialog"));
  if (kind === "decide") await user.selectOptions(dialog.getByLabelText("Decision"), "reassign");
  const picker = dialog.getByLabelText("Assign to") as HTMLSelectElement;
  expect(seen.some((url) => url.includes("view=agents") && url.includes("may_start_for=" + (kind === "create" ? "new" : item)))).toBe(true);
  expect(Array.from(picker.options, (o) => o.value)).toEqual(kind === "route"
    ? ["", agent.id, pixel.id] : ["", second.id, agent.id, pixel.id]);
  if (kind === "route") {
    expect(dialog.queryByRole("option", { name: second.name })).toBeNull();
    return;
  }
  if (kind === "create") {
    await user.type(dialog.getByLabelText("Title"), "Launch");
    await user.type(dialog.getByLabelText("Goal"), "Cover");
  }
  expect(dialog.queryByRole("option", { name: archived.name })).toBeNull();
  await user.selectOptions(dialog.getByLabelText("Assign to"), second.id);
  expect(dialog.getByText(/first available/)).toBeVisible();
  expect(dialog.getByText(/organization pays for its agents/)).toHaveTextContent("personal agent’s owner pays");
  await user.click(dialog.getByRole("button", { name: title }));
  await waitFor(() => expect(actions[0]).toMatchObject({ kind, assignee: second.id }));
});

const mapAgent = { ...agent, name: "Writer <script>bad()</script>", department_ids: [department.id, second.id],
  department_count: 2, active_runs: 1, work: [{ ...entry, root_id: item }], capabilities: ["Writing"],
  connected: true, chat: { agent: "local", kind: "specialist" } };
const mapLead = { ...mapAgent, ...pixel, name: "Pixel", active_runs: 0, work: [], chat: null, asks: [{ kind: "review", count: 1 }] };
const chief = { ...mapAgent, name: "Atlas", id: agent.id.slice(0, -1) + "4", department_ids: [], department_count: 0,
  work: [], active_runs: 0, capabilities: [], chat: { agent: "chief", kind: "nyxbot" } };
const mapTeam = { as_of: position, partial: false, coordinator: chief.id, agents: [chief, mapLead, mapAgent],
  departments: [department, second].map(d => ({ ...d, leader: pixel.id, person: false })) };

function mapResponses(fixture: (view: string, params: URLSearchParams) => unknown) {
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => {
    const params = new URL(args.endpoint, "http://localhost").searchParams;
    const data = fixture(params.get("view") ?? "", params);
    if (data === undefined) return request(args);
    seen.push(args.endpoint);
    return data instanceof Response || data instanceof Promise ? data : Response.json(data);
  };
}

const ownJob = {
  local_working: true,
  service_wait: { item, agent: agent.id, service: "CMA", since: "2026-12-28T08:51:20Z" },
};

const agentAsk = { item, to: lead, kind: "review", from: editor,
  created_at: "2026-12-24T00:00:00Z", escalates_at: "2026-12-24T01:00:00Z" };

it.each([
  ["Disconnected", { connected: false }, "queued"],
  ["Offline", { offline: true }, "queued"],
  ["Disabled", { enabled: false }, "queued"],
  ["In progress", { active_runs: 1 }, "working"],
  ["Waiting", {}, "waiting"],
  ["In review", {}, "in_review"],
] as const)("keeps the agent request under its %s state on Team", async (state, flags, status) => {
  location.map = "team";
  const own = { ...entry, id: item.slice(0, -1) + "2", title: "Own work", key: "PR-43", root_id: item, status,
    waiting_for: status === "waiting" ? { type: "decision" } : undefined };
  const now = Date.now();
  const ask = { ...agentAsk, created_at: new Date(now - 20 * 60_000).toISOString(),
    escalates_at: new Date(now + 40 * 60_000).toISOString() };
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, agents: [chief, { ...mapLead, ...flags, work: [own] }] };
    if (view === "work") return { as_of: position, items: [entry, own] };
    if (view === "waits") return { items: [ask] };
  });
  show();
  const card = (await screen.findAllByText("Own work"))[0]!.closest("article")!;
  expect(within(card).getByText(state)).toBeVisible();
  expect(within(card).getByText(/^Asked to review PR-42 · since .+ · Moves on at /)).toBeVisible();
});

it.each(["graph", "tree"])("shows the oldest open ask per agent in the Team %s and keeps running jobs first", async mode => {
  location.map = "team";
  if (mode === "tree") location.tree = true;
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener: vi.fn(), removeEventListener: vi.fn() }));
  onTestFinished(() => { vi.unstubAllGlobals(); });
  const running = { ...mapAgent, work: [{ ...entry, id: item.slice(0, -1) + "2", root_id: item }] };
  const busy = { ...chief, id: agent.id.slice(0, -1) + "8", name: "Busy", local_working: true };
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, agents: [chief, mapLead, running, busy] };
    if (view === "work") return { as_of: position, items: [{ ...entry, key: "KSF-7" }] };
    if (view === "waits") return { items: [
      { ...agentAsk, kind: "routing", created_at: "2026-12-24T00:01:00Z", item: item.slice(0, -1) + "1" },
      agentAsk, { ...agentAsk, kind: "question", to: { type: "agent", id: chief.id } },
      { ...agentAsk, to: editor }, { ...agentAsk, to: { type: "agent", id: busy.id } },
    ] };
  });
  show();
  const review = (await screen.findAllByText(/^Asked to review KSF-7 · since .+ \+1$/))[0]!;
  const question = screen.getByText(/^Asked a question about KSF-7 · since /);
  for (const ask of [review, question]) {
    const card = ask.closest("article")!;
    expect(card).not.toHaveTextContent(/Idle|In progress/);
    expect(within(card).getByText(entry.title).closest("a")?.search).toContain("item=" + item);
  }
  for (const name of [mapAgent.name, busy.name]) {
    expect(screen.getAllByText(name)[0]!.closest("article")).toHaveTextContent("In progress");
  }
});

it.each(["viewer", "stopped"])("shows agent requests in a read-only List (%s) without personal actions", async mode => {
  enableReviews();
  role = mode === "viewer" ? "viewer" : "owner";
  mapResponses(view => {
    if (view === "workspace" && mode === "stopped") return { ...place,
      stopped: { at: "2026-12-24T00:00:00Z", reason: "Paused" } };
    if (view === "work") return { as_of: position, items: [{ ...entry, status: "waiting", approval_review: mode === "stopped" ? orgReview : review }] };
    if (view === "waits") return { items: [agentAsk, { item, id: askId, to: person, kind: "question" }],
      needs_you: { member, partial: false, items: [wideQuestion] } };
  });
  show();
  expect(await screen.findByRole("link", { name: /^Asked to review PR-42 · since / })).toBeVisible();
  expect(screen.queryByRole("list", { name: "Needs you" })).toBeNull();
  expect(screen.queryByText(/Waiting for you/)).toBeNull();
  expect(screen.queryByRole("button", { name: /Review|Answer|Create work/ })).toBeNull();
  expect(screen.queryByRole("link", { name: "Review" })).toBeNull();
});

it("links the agent's ask in List and updates its escalation without a reload", async () => {
  enableReviews();
  mapResponses(view => {
    if (view === "workspace") return { ...place, escalation_contact: member };
    if (view === "waits") return { items: [agentAsk] };
  });
  vi.useFakeTimers();
  try {
    vi.setSystemTime(new Date("2026-12-24T00:09:00Z"));
    show();
    await act(async () => { await vi.advanceTimersByTimeAsync(500); });
    const link = screen.getByRole("link", { name: /^Asked to review PR-42 · since / });
    expect(link.getAttribute("href")).toContain("item=" + item);
    expect(link).not.toHaveTextContent("Moves to");
    await act(async () => { await vi.advanceTimersByTimeAsync(120_000); });
    expect(link).toHaveTextContent("Moves to Taylor at");
    expect(seen.filter(url => url.includes("view=waits"))).toHaveLength(1);
  } finally {
    vi.useRealTimers();
  }
});

it.each([
  ["team", "working"], ["tree", "working"], ["work", "working"],
  ["team", "waiting"], ["tree", "waiting"], ["work", "waiting"],
] as const)("shows the job on the %s map while the item is %s with no active run count", async (view, phase) => {
  location.map = view === "work" ? "work" : "team";
  if (view === "tree") location.tree = true;
  if (view === "work") location.item = item;
  const asks = phase === "waiting" ? [{ kind: "question", to: person }] : [];
  const active = { ...entry, ...ownJob, status: phase, assignee: { type: "agent", id: agent.id },
    waiting_for: asks.length ? { type: "asks" } : undefined };
  mapResponses(v => {
    if (v === "work") return { as_of: position, items: [active] };
    if (v === "waits") return { items: asks.map(ask => ({ ...ask, item })) };
    if (v === "team") return { ...mapTeam, departments: [], coordinator: null, agents: [
      { ...mapAgent, department_ids: [], department_count: 0, active_runs: 0, work: [], local_working: true },
    ] };
    if (v === "work_tree") return { as_of: position, partial: false, left_out: 0, root_id: item,
      agents: [mapAgent], outside: [], items: [{ ...active, asks, handoffs: 0 }] };
  });
  show();
  const line = await screen.findByText(/Waiting for its job at CMA · Since .+\d/);
  const card = within(line.closest("article")!);
  expect(card.getByText("In progress")).toBeVisible();
  expect(card.getByText(/Prepare notes/)).toBeVisible();
  if (view === "work" && asks.length) expect(card.getByText(/Waiting for you/)).toBeVisible();
  expect(line.closest("a")).toBeNull();
  expect(screen.queryByText("Idle")).toBeNull();
});

it("shows only working when the service job is private", async () => {
  location.map = "team";
  location.tree = true;
  mapResponses(v => v === "team" ? { ...mapTeam, departments: [], coordinator: chief.id,
    agents: [{ ...chief, local_working: true }] } : undefined);
  show();
  const card = within((await screen.findByText("Atlas")).closest("article")!);
  expect(card.getByText("In progress")).toBeVisible();
  expect(card.queryByText(/CMA|Since|Prepare notes|Idle/)).toBeNull();
});

it.each([
  ["en", /Waiting for its job at CMA · Since/],
  ["zh-CN", /等待自己在 CMA 提交的任务完成/],
  ["zh-TW", /等待自己在 CMA 提交的工作完成/],
] as const)("names the service on the working item in %s", async (language, line) => {
  location.item = item;
  status = "working";
  planning = { ...ownJob, assignee: { type: "agent", id: agent.id } };
  await appI18n.changeLanguage(language);
  try {
    show();
    expect(await screen.findByText(line)).toBeVisible();
    expect(screen.getByText(/PR-42.*Editor/)).toBeVisible();
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});

it("shows only agents below the coordinator and opens owned chats and work from both departments", async () => {
  login("first", true, true);
  role = "viewer";
  location.map = "team";
  location.tree = true;
  mapResponses(view => {
    if (view === "team") return mapTeam;
    if (view === "waits") return { items: [{ item, to: person, kind: "decision" }] };
  });
  show();
  expect(await screen.findByText("Atlas")).toBeVisible();
  const request = await screen.findByText("Waiting for a person · Taylor");
  expect(request.closest("article")).toHaveTextContent("Atlas");
  expect(request.closest("a")?.search).toContain("item=" + item);
  expect(screen.queryByText("Needs a person")).toBeNull();
  expect(screen.getAllByText("Also in Design")).toHaveLength(2);
  expect(screen.getByText("Review requested")).toBeVisible();
  expect(screen.getByText("Chat unavailable here").closest("a")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Chat with Atlas" }));
  expectPanel("agent:chief");
  expect(screen.getByText(mapAgent.name).closest("a")?.search).toContain("item=" + item);
  expect(screen.getByText(entry.title).closest("a")?.search).toContain("map=work");
  await userEvent.click(screen.getByRole("button", { name: /Design/ }));
  expect(screen.getAllByText(mapAgent.name)).toHaveLength(2);
  expect(screen.getAllByText("Also in Editorial")).toHaveLength(2);
  expect(screen.queryByText("Taylor")).toBeNull();
  expect(screen.queryByText(/Create department|Edit department|Assign work/)).toBeNull();
  expect(document.querySelector("script")).toBeNull();
  expect(seen.some(u => /view=(work_tree|departments|runs)/.test(u))).toBe(false);
  expect(seen.filter(u => u.includes("view=agents"))).toHaveLength(1);
  expect(actions).toEqual([]);
});

function expectPanel(chat: string) {
  const navigation = navigate.mock.calls.at(-1)?.[0];
  expect(navigation).toMatchObject({ to: "/assistant/workspaces", resetScroll: false, replace: false });
  expect(navigation.search(location)).toEqual({ ...location, chat });
}

it("opens only the signed-in person's mapped chats from Agents and Departments", async () => {
  login("first", true, true);
  departments = [department];
  mapResponses(view => view === "team" ? mapTeam : undefined);
  show();
  await userEvent.click(await screen.findByText(department.name));
  const buttons = await screen.findAllByRole("button", { name: /^Chat with Editor/ });
  expect(buttons).toHaveLength(2);
  for (const button of buttons) {
    await userEvent.click(button);
    expectPanel("agent:local");
  }
  expect(screen.queryByRole("button", { name: /^Chat with Pixel/ })).toBeNull();
  expect(seen.filter(url => url.includes("view=team"))).toHaveLength(1);
  expect(seen.every(url => url.startsWith("/assistant/nyxagent/workspaces"))).toBe(true);
});

it("labels both NyxBots on the team map using their current owners", async () => {
  location.map = "team";
  location.tree = true;
  const other = { type: "member", id: member.slice(0, -1) + "2" };
  const agents = [{ ...chief, name: "NyxBot", owner: person }, { ...mapLead, name: "NyxBot", owner: other }];
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, agents };
    if (view === "members") return { items: [{ ...other, display_name: "Mara <b>Lee</b>", active: true }] };
    if (view === "agents") return { items: agents };
  });
  show();
  const mine = await screen.findByText("You");
  const theirs = await screen.findByText("Mara <b>Lee</b>");
  expect(mine.closest("article")).toHaveTextContent("NyxBot");
  expect(theirs.closest("article")).toHaveTextContent("NyxBot");
  expect(mine.closest("article")).not.toBe(theirs.closest("article"));
  expect(theirs.querySelector("b")).toBeNull();
});

it("shows the switch reason on the Team tree without a switch control", async () => {
  location.map = "team";
  location.tree = true;
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, agents: [{ ...chief, enabled: false }, mapLead, mapAgent] };
    if (view === "agents") return { items: [{ ...agent, id: chief.id, enabled: false, revision: 6, switched_off: { reason: "admin" } }] };
  });
  show();
  expect(await screen.findByText("An admin switched this agent off.")).toBeVisible();
  expect(screen.queryByRole("button", { name: /Turn on Atlas/ })).toBeNull();
});

it("shows the service offline mark only and reads the team once on opening", async () => {
  location.map = "team";
  const last_seen_at = new Date(Date.now() - 3.5 * 3_600_000).toISOString();
  mapResponses(view => view === "team" ? { ...mapTeam, agents: [
    { ...chief, last_seen_at, offline: true }, { ...mapLead, last_seen_at }, { ...mapAgent, connected: false },
  ] } : undefined);
  show();
  expect(await screen.findByText("Offline · Last seen 3 hours ago")).toBeVisible();
  expect(screen.getAllByText(/Offline/)).toHaveLength(1);
  expect(screen.getAllByText("Disconnected")[0]).toBeVisible();
  expect(seen.filter(u => u.includes("view=team"))).toHaveLength(1);
});

const product = { id: department.id, name: "North", leader: chief.id, person: false };
const engineering = { id: second.id, name: "North Engineering", leader: pixel.id, person: false };
const testing = { id: archived.id, name: "North Engineering QA", leader: agent.id, person: false };
const builder = { ...mapLead, name: "Felix", department_ids: [product.id, engineering.id] };
const tester = { ...mapAgent, name: "Iris", department_ids: [engineering.id, testing.id] };

it("marks a person needed on the department and its own lead, including while folded", async () => {
  location.map = "team";
  location.tree = true;
  let open = true;
  mapResponses(view => {
    if (view === "team") return mapTeam;
    if (view === "work") return { as_of: position, items: [{ ...entry, status: open ? "waiting" : "working",
      department_id: department.id, assignee: editor, waiting_for: open ? { type: "decision" } : null }] };
    if (view === "waits") return { items: open ? [
      { item, to: person, kind: "decision", pass_reason: "no_credit" },
      { item, to: person, kind: "question" },
    ] : [] };
  });
  show();
  const button = await screen.findByRole("button", { name: /Editorial.*Needs a person/ });
  const mark = screen.getByText("Waiting for you · Not enough credits");
  expect(mark.closest("article")).toHaveTextContent("Pixel");
  expect(mark.closest("article")).toHaveTextContent("Review requested");
  expect(mark.closest("a")?.search).toContain("item=" + item);
  const worker = screen.getByText(mapAgent.name).closest("article")!;
  expect(worker).toHaveTextContent(entry.title);
  expect(worker).not.toHaveTextContent(/Waiting for you|Decision needed|Not enough credits/);
  await userEvent.click(screen.getByRole("button", { name: /Design/ }));
  expect(screen.getAllByText(/Waiting for you/)).toHaveLength(1);
  expect(screen.getAllByText("Needs a person")).toHaveLength(1);
  await userEvent.click(button);
  expect(button).toHaveTextContent("Needs a person");
  expect(screen.queryByText(/Waiting for you/)).toBeNull();
  open = false;
  act(() => event("changed", next));
  await waitFor(() => expect(screen.queryByText("Needs a person")).toBeNull());
  expect(seen.some(url => /view=(questions|item|work_tree|departments)/.test(url))).toBe(false);
});

it("keeps a decision on the nested lead and rolls the marker up only when folded", async () => {
  location.map = "team";
  location.tree = true;
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, coordinator: null, departments: [product, engineering],
      agents: [chief, { ...builder, asks: [] }, { ...mapAgent, department_ids: [engineering.id], department_count: 1 }] };
    if (view === "work") return { as_of: position, items: [{ ...entry, status: "waiting",
      assignee: { type: "department", id: engineering.id }, waiting_for: { type: "decision" } }] };
  });
  show();
  const decision = await screen.findByText("Decision needed");
  expect(decision.closest("article")).toHaveTextContent("Felix");
  expect(decision.closest("article")).not.toHaveTextContent("Idle");
  expect(screen.getByText("Needs a person").closest("button")).toHaveTextContent("Engineering");
  const toggle = screen.getByRole("button", { name: /^North 3/ });
  await userEvent.click(toggle);
  expect(toggle).toHaveTextContent("Needs a person");
  expect(screen.queryByText("Decision needed")).toBeNull();
});

it("uses the coordinator for a missing lead or older work and keeps agent reviews on the worker", async () => {
  location.map = "team";
  location.tree = true;
  const older = item.slice(0, -1) + "7";
  const other = { type: "member", id: member.slice(0, -1) + "1" };
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, departments: [{ ...mapTeam.departments[0], leader: null }, mapTeam.departments[1]] };
    if (view === "work") return { as_of: position, items: [{ ...entry, status: "waiting", department_id: department.id, assignee: editor }] };
    if (view === "waits") return { items: [
      { item, to: other, kind: "question" }, { item, to: lead, kind: "review" },
      { item: older, to: person, kind: "question" },
    ] };
  });
  show();
  const mine = await screen.findByText("Waiting for you");
  const coordinator = mine.closest("article")!;
  expect(coordinator).toHaveTextContent("Atlas");
  expect(mine.closest("a")?.search).toContain("item=" + older);
  expect(mine).toBeVisible();
  await userEvent.click(within(coordinator).getByText("and 1 more"));
  expect(within(coordinator).getByText("Waiting for Former")).toBeVisible();
  expect(screen.getByText("Needs a person").closest("button")).toHaveTextContent("Editorial");
  for (const name of screen.getAllByText(mapAgent.name)) {
    expect(name.closest("article")).toHaveTextContent("Waiting for Pixel");
    expect(name.closest("article")).not.toHaveTextContent(/Former|Waiting for you/);
  }
});

it("keeps a member request visible without a coordinator or an identified viewer", async () => {
  location.map = "team";
  mapResponses(view => {
    if (view === "identity") return null;
    if (view === "team") return { ...mapTeam, coordinator: null, departments: [],
      agents: [{ ...mapAgent, department_ids: [], department_count: 0 }] };
    if (view === "waits") return { items: [{ item, to: person, kind: "question" }] };
  });
  show();
  const request = await screen.findByText("Waiting for Taylor");
  expect(request).toBeVisible();
  expect(request.closest("article")).toBeNull();
  expect(request.closest("a")?.search).toContain("item=" + item);
  expect(screen.queryByText(/Waiting for you|Coordinator details unavailable/)).toBeNull();
});

it("ignores closed work and does not turn agent questions or timer waits into person requests", async () => {
  location.map = "team";
  const closed = item.slice(0, -1) + "9";
  mapResponses(view => {
    if (view === "team") return mapTeam;
    if (view === "work") return { as_of: position, items: [
      { ...entry, status: "waiting", department_id: department.id, waiting_for: { type: "time" } },
      { ...entry, id: closed, status: "completed", department_id: department.id, waiting_for: { type: "decision" } },
    ] };
    if (view === "waits") return { items: [{ item, to: lead, kind: "question" }, { item: closed, to: person, kind: "decision" }] };
  });
  show();
  expect((await screen.findAllByText(/Waiting for Pixel/))[0]).toBeVisible();
  expect(screen.queryByText(/Needs a person|Decision needed|Waiting for you/)).toBeNull();
});

it("nests three levels across pages, folds the branch and labels names and roles", async () => {
  location.map = "team";
  location.tree = true;
  const first = { ...chief, department_ids: [product.id], department_count: 1 };
  const long = "checks every part of a release and verifies all the changes with the team";
  mapResponses((view, params) => {
    const more = params.has("cursor");
    if (view === "team") return { ...mapTeam, coordinator: null,
      departments: more ? [] : [product, testing, engineering], agents: more ? [builder, tester] : [first],
      next_cursor: more ? null : "team2" };
    if (view === "agents") return more ? { items: [
      { ...builder, description: "Felix, builder at North. Writes tests." },
      { ...tester, description: long + "。下一句。" },
    ] } : { items: [first], next_cursor: "agents2" };
    if (["members", "waits", "work"].includes(view)) return { items: [], as_of: position, next_cursor: more ? null : view };
  });
  show();
  const role = await screen.findByText("builder at North");
  expect(role.closest("article")).toHaveTextContent("Felix");
  expect(screen.getAllByText("Felix")).toHaveLength(1);
  expect(screen.getAllByText("Iris")).toHaveLength(1);
  expect(screen.queryByText(/Also in|Writes tests|下一句|map is incomplete|Load more/)).toBeNull();
  expect(screen.getByTitle(engineering.name)).toHaveTextContent("Engineering");
  expect(screen.getByTitle(testing.name)).toHaveTextContent("QA");
  expect(screen.getByText(long)).toHaveAttribute("tabindex", "0");
  expect(seen.filter(u => u.includes("cursor="))).toHaveLength(5);
  const toggle = screen.getByRole("button", { name: /North Engineering(?! QA)/ });
  await userEvent.click(toggle);
  expect(screen.queryByText("Iris")).toBeNull();
  expect(screen.queryByTitle(testing.name)).toBeNull();
  await userEvent.click(toggle);
  await userEvent.click(screen.getByRole("button", { name: /^North\s*\d/ }));
  expect(screen.queryByText("Felix")).toBeNull();
  expect(screen.queryByTitle(engineering.name)).toBeNull();
});

it.each([2, 3])("connects separate department boxes in parent-first keyboard order at %i levels", async levels => {
  location.map = "team";
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener: vi.fn(), removeEventListener: vi.fn() }));
  try {
    const first = { ...chief, department_ids: [product.id], department_count: 1 };
    const groups = [product, engineering, testing].slice(0, levels);
    mapResponses(view => view === "team" ? { ...mapTeam, coordinator: null,
      departments: [...groups].reverse(), agents: [first, builder, tester].slice(0, levels) } : undefined);
    show();
    const map = await screen.findByRole("region", { name: "Map" });
    const boxes = within(map).getAllByRole("region");
    expect(boxes.map(box => box.getAttribute("aria-label"))).toEqual(groups.map(d => d.name));
    const buttons = boxes.map(box => within(box).getByRole("button", { expanded: true }));
    for (const [i, box] of boxes.entries()) {
      expect(within(box).getAllByRole("article")).toHaveLength(1);
      expect(within(box).getByRole("article")).toHaveTextContent(["Atlas", "Felix", "Iris"][i]!);
      if (i) {
        const description = "Part of " + groups[i - 1]!.name;
        expect(box).toHaveAccessibleDescription(description);
        expect(buttons[i]).toHaveAccessibleDescription(description);
        expect(box.previousElementSibling).toHaveAttribute("aria-hidden", "true");
      }
    }
    const user = userEvent.setup();
    buttons[0]!.focus();
    for (const button of buttons.slice(1)) {
      await user.tab();
      expect(button).toHaveFocus();
    }
    buttons[0]!.focus();
    await user.keyboard("{Enter}");
    expect(within(map).getAllByRole("region")).toHaveLength(1);
    expect(buttons[0]).toHaveFocus();
    await user.keyboard(" ");
    expect(within(map).getAllByRole("region")).toHaveLength(levels);
  } finally {
    vi.unstubAllGlobals();
  }
});

it("shows the computer once for a whole branch even with two computers on one runtime", async () => {
  location.map = "team";
  const first = { ...chief, department_ids: [product.id], department_count: 1 };
  const elsewhere = { ...chief, id: chief.id.slice(0, -1) + "8", name: "Ben" };
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, coordinator: null, departments: [product, engineering, testing],
      agents: [first, builder, tester, elsewhere] };
    if (view === "agents") return { items: [first, builder, tester, elsewhere].map(a => ({
      ...a, runtime_id: agent.runtime_id, runtime_name: "Shared runtime",
      computer: a === elsewhere ? "Desk" : "Studio <b>Mac</b>",
    })) };
  });
  show();
  const line = await screen.findByText("Studio <b>Mac</b>");
  expect(line.closest("section")).toHaveAttribute("aria-label", product.name);
  expect(line.closest("article")).toBeNull();
  expect(screen.getByText("Desk").closest("article")).toHaveTextContent("Ben");
  expect(screen.getAllByLabelText("Computer")).toHaveLength(2);
  expect(screen.queryByText("Shared runtime")).toBeNull();
});

it.each([true, false])("shows product labels only alongside a named computer (%s)", async withComputer => {
  location.map = "team";
  const local = "rtm_00000000000000000000000005";
  const unknown = { ...chief, name: "Other", id: chief.id.slice(0, -1) + "8" };
  const rows = [chief, builder, tester, unknown].map(a => ({ ...a, department_ids: [product.id], department_count: 1 }));
  mapResponses(view => {
    if (view === "workspace") return { ...place, nyxid_runtime: local };
    if (view === "team") return { ...mapTeam, coordinator: null, agents: rows, departments: [product] };
    if (view === "agents") return { items: [
      { ...chief, runtime_id: local }, { ...builder, computer: withComputer ? "Studio" : undefined },
      { ...tester, cma: true }, { ...unknown, runtime_name: "Not a computer", extensions: { "nyxid.ai/computer": "Private" } },
    ] };
  });
  show();
  const atlas = (await screen.findByText("Atlas")).closest("article")!;
  const iris = screen.getByText("Iris").closest("article")!;
  const felix = screen.getByText("Felix").closest("article")!;
  expect(!!within(atlas).queryByText("NyxID")).toBe(withComputer);
  expect(!!within(iris).queryByText("CMA")).toBe(withComputer);
  expect(!!within(felix).queryByText("Studio")).toBe(withComputer);
  expect(screen.queryAllByLabelText("Computer")).toHaveLength(withComputer ? 1 : 0);
  expect(screen.queryByText(/Not a computer|Private/)).toBeNull();
});

it("chooses the first parent and keeps only the extra membership on the lead", async () => {
  location.map = "team";
  location.tree = true;
  const other = { ...testing, name: "Other", leader: null };
  mapResponses(v => v === "team" ? { ...mapTeam, coordinator: null, departments: [product, other, engineering],
    agents: [chief, { ...builder, department_count: 3, department_ids: [other.id, product.id, engineering.id] }] } : undefined);
  show();
  expect(await screen.findByText("Also in Other")).toBeVisible();
  expect(screen.queryByText("Also in North")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: /Other/ }));
  expect(screen.getAllByText("Felix")).toHaveLength(1);
  await userEvent.click(screen.getByRole("button", { name: /^North\s*\d/ }));
  expect(screen.queryByText("Felix")).toBeNull();
});

it("keeps every cyclic department and a missing lead at the top level", async () => {
  location.map = "team";
  location.tree = true;
  mapResponses(v => v === "team" ? { ...mapTeam, coordinator: null, departments: [product, engineering, testing],
    agents: [builder, { ...chief, department_ids: builder.department_ids, department_count: 2 }] } : undefined);
  show();
  await userEvent.click(await screen.findByRole("button", { name: /^North\s*\d/ }));
  expect(screen.getByText(engineering.name)).toBeVisible();
  expect(screen.getByText(testing.name)).toBeVisible();
  expect(screen.getByText(/map is incomplete/)).toBeVisible();
});

it("nests the department list without changing the editable roster", async () => {
  role = "owner";
  departments = [{ ...department, name: product.name }, { ...second, name: engineering.name, leader: editor, members: [editor] }];
  show();
  const parent = (await screen.findByTitle(product.name)).closest("details")!;
  await userEvent.click(within(parent).getByText(product.name));
  expect(within(parent).getByTitle(engineering.name)).toHaveTextContent("Engineering");
  expect(within(parent).getAllByRole("list")[0]).not.toHaveTextContent("Editor");
  await userEvent.click(within(parent).getAllByRole("button", { name: "Edit" })[0]!);
  expect(within(screen.getByRole("dialog")).getByRole("checkbox", { name: /Editor/ })).toBeChecked();
});

it("reads only three of 40 work pages on the team map and on each live refresh", async () => {
  location.map = "team";
  const cursors: number[] = [];
  mapResponses((view, params) => {
    if (view === "team") return { ...mapTeam, coordinator: chief.id, agents: [chief], departments: [] };
    if (view !== "work") return;
    const page = Number(params.get("cursor"));
    cursors.push(page);
    return { as_of: position, next_cursor: page < 39 ? String(page + 1) : null,
      items: Array.from({ length: 30 }, (_, i) => ({
        ...entry, id: "wrk_" + String(page * 30 + i).padStart(26, "0"), status: "completed",
      })) };
  });
  show();
  expect(await screen.findByText("Atlas", {}, { timeout: 5000 })).toBeVisible();
  expect(cursors).toEqual([0, 1, 2]);
  expect(screen.queryByText(/map is incomplete|Load more/)).toBeNull();
  act(() => event("changed", next));
  await waitFor(() => expect(cursors).toHaveLength(6));
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(cursors).toEqual([0, 1, 2, 0, 1, 2]);
  expect(screen.queryByText(/map is incomplete|Load more/)).toBeNull();
});

it("caps waits at three pages and marks outstanding open questions as incomplete", async () => {
  location.map = "team";
  mapResponses((view, params) => {
    if (view === "team") return mapTeam;
    if (view === "waits") return { items: [], next_cursor: String(Number(params.get("cursor")) + 1) };
  });
  show();
  expect(await screen.findByText("Atlas")).toBeVisible();
  expect(seen.filter(u => u.includes("view=waits"))).toHaveLength(3);
  expect(screen.getByText(/map is incomplete/)).toBeVisible();
});

it("stops at 200 agents even when the last page crosses the limit", async () => {
  location.map = "team";
  const rows = Array.from({ length: 211 }, (_, i) => ({ ...chief, id: "agt_" + String(i).padStart(26, "0"), name: "Worker " + i }));
  mapResponses((view, params) => {
    const start = Number(params.get("cursor"));
    const page = { next_cursor: String(start + 30), items: rows.slice(start, start + 30) };
    if (view === "team") return { ...mapTeam, coordinator: null, departments: [], agents: page.items, next_cursor: page.next_cursor };
    if (view === "agents") return page;
  });
  show();
  expect(await screen.findByText("Worker 199", {}, { timeout: 5000 })).toBeVisible();
  expect(screen.queryByText("Worker 200")).toBeNull();
  expect(screen.getByText(/map is incomplete/)).toBeVisible();
  expect(seen.filter(u => u.includes("view=team"))).toHaveLength(7);
  expect(screen.queryByText("Load more")).toBeNull();
});

it.each(["team", "waits", "work_stats", "agents", "members", "identity", "departments"])(
  "keeps the map hidden until the refused %s read succeeds", async view => {
    location.map = view === "departments" ? "work" : "team";
    location.tree = true;
    mapResponses(name => {
      if (failing[name] !== undefined) return;
      if (name === "team") return mapTeam;
      if (name === "work_tree") return { as_of: position, partial: false, left_out: 0, root_id: item,
        agents: [], outside: [], items: [{ ...entry, asks: [], handoffs: 0 }] };
    });
    show();
    const title = location.map === "team" ? "Atlas" : entry.title;
    expect(await screen.findByText(title)).toBeVisible();
    failing = { [view]: 403 };
    event("gap", next);
    await screen.findByText(/don’t have access to this workspace/);
    expect(screen.queryByText(title)).toBeNull();
    failing = { [view]: view === "waits" ? 0 : 503 };
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    await screen.findByText(/Workspaces cannot be reached right now/);
    expect(screen.queryByRole("navigation", { name: "Map view" })).toBeNull();
    expect(screen.queryByText(title)).toBeNull();
    failing = {};
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText(title)).toBeVisible();
  },
);

it("keeps the first Team page hidden while the refused next page is unavailable", async () => {
  location.map = "team";
  let status = 403;
  mapResponses((view, params) => {
    if (view !== "team") return;
    if (!params.has("cursor")) return { ...mapTeam, agents: [chief], next_cursor: "more" };
    if (status !== 200) return Response.json({ error: "unavailable" }, { status });
    return { ...mapTeam, departments: [], agents: [mapLead, mapAgent] };
  });
  show();
  await screen.findByText(/don’t have access to this workspace/);
  status = 503;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText(/Workspaces cannot be reached right now/);
  expect(screen.queryByText("Atlas")).toBeNull();
  status = 200;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText("Atlas")).toBeVisible();
  expect(screen.getAllByText(mapAgent.name)[0]).toBeVisible();
});

it.each(["work_tree", "item"])("does not carry a refused %s read to a different goal", async target => {
  location.map = "work";
  location.item = item;
  const other = boardWork(2);
  mapResponses((view, params) => {
    if (view === "work") return { as_of: position, items: [entry, other] };
    const goal = params.get("item") === item ? entry : other;
    if (view === target) return Response.json({ error: "unavailable" }, { status: goal === entry ? 404 : 503 });
    if (view === "item") return goal;
    if (view === "work_tree") return { as_of: position, partial: false, left_out: 0, root_id: goal.id,
      agents: [], outside: [], items: [{ ...goal, asks: [], handoffs: 0 }] };
  });
  const { rerender } = show();
  await screen.findByText(/could not be found/);
  location.item = other.id;
  rerender(<QueryClientProvider client={client}><WorkspacesPage /></QueryClientProvider>);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByLabelText("Goal")).toHaveValue(other.id);
  await screen.findByText(/Workspaces cannot be reached right now/);
  expect(screen.getByRole("navigation", { name: "Map view" })).toBeVisible();
  expect(screen.getByLabelText("Goal")).toHaveValue(other.id);
});

it("marks missing team pages, keeps the cursor after a failure and handles a live update without another stream", async () => {
  location.map = "team";
  let fail = true;
  let connected = true;
  mapResponses((view, params) => {
    if (view === "team") {
      if (!params.has("cursor")) return { ...mapTeam, agents: [chief], next_cursor: "more" };
      if (fail) return Response.json({ error: "unavailable" }, { status: 503 });
      return { ...mapTeam, departments: [], agents: [mapLead, { ...mapAgent, connected }] };
    }
  });
  show();
  expect(await screen.findByRole("alert")).toBeVisible();
  expect(screen.getByText(/map is incomplete/)).toBeVisible();
  fail = false;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect((await screen.findAllByText(mapAgent.name))[0]).toBeVisible();
  expect(screen.queryByText(/map is incomplete/)).toBeNull();
  expect(screen.queryByText("Chat")).toBeNull();
  connected = false;
  act(() => event("changed", next));
  expect((await screen.findAllByText("Disconnected"))[0]).toBeVisible();
  expect(seen.filter(u => u.includes("/events?"))).toHaveLength(1);
  act(() => event("refused"));
  expect(await screen.findByRole("alert")).toHaveTextContent(/don’t have access/);
  expect(screen.queryByText("Atlas")).toBeNull();
});

it.each([0, 2])("shows the newest 20 questions and counts extras with %i already omitted", async omitted => {
  location.map = "work";
  location.item = item;
  location.tree = true;
  const asks = Array.from({ length: 22 - omitted }, (_, n) => ({ kind: "question", to: n < 2 - omitted ? person : lead }));
  mapResponses(view => view === "work_tree" ? { as_of: position, partial: false, left_out: 0,
    root_id: item, agents: [mapLead], outside: [], items: [
      { ...entry, asks, asks_left_out: omitted || undefined, handoffs: 0 },
    ] } : undefined);
  show();
  expect(await screen.findByText(/2 more questions/)).toBeVisible();
  expect(screen.getByText(/Waiting for Pixel/)).toBeVisible();
  expect(screen.queryByText(/Waiting for you/)).toBeNull();
});

it("opens the mapped worker on Work without losing the selected goal or tree", async () => {
  login("first", true, true);
  location.map = "work";
  location.item = item;
  location.tree = true;
  mapResponses(view => view === "work_tree" ? {
    as_of: position, partial: false, left_out: 0, root_id: item, agents: [mapAgent], outside: [],
    items: [{ ...entry, assignee: editor, asks: [], handoffs: 0 }],
  } : undefined);
  show();
  await userEvent.click(await screen.findByRole("button", { name: /^Chat with Writer/ }));
  expectPanel("agent:local");
  expect(seen.some(url => url.includes("view=team"))).toBe(false);
});

it("keeps the question and item selected when chatting with the assignee or the asker", async () => {
  login("first", true, true);
  location.item = item;
  location.ask = "ask_00000000000000000000000000";
  mapResponses(view => {
    if (view === "team") return mapTeam;
    if (view === "item") return { ...entry, assignee: editor, reviewer: lead };
    if (view === "questions") return { items: [{
      id: location.ask, state: "open", from: editor, to: lead, body: { kind: "question", text: "Ready?" },
    }] };
  });
  show();
  const chats = await screen.findAllByRole("button", { name: /^Chat with Editor/ });
  expect(chats).toHaveLength(2);
  for (const button of chats) {
    await userEvent.click(button);
    expectPanel("agent:local");
  }
  expect(screen.queryByRole("button", { name: /^Chat with Pixel/ })).toBeNull();
  expect(actions).toEqual([]);
});

it("shows the goal from a child, hidden outside blockers, named waits and historical people without graph actions", async () => {
  role = "viewer";
  const child = item.slice(0, -1) + "4";
  const outside = item.slice(0, -1) + "9";
  location.map = "work";
  location.item = child;
  location.tree = true;
  const root = { ...entry, asks: [], handoffs: 0, holder: editor, assignee: person };
  mapResponses(view => view === "work_tree" ? { as_of: position, partial: false, left_out: 1,
    root_id: item, agents: [mapAgent, mapLead], outside: [{ id: outside }], items: [root,
      { ...root, id: child, title: "<img> Draft", key: "PR-43", parent_id: item, assignee: editor, blocked_by: [outside],
        asks: [{ kind: "review", to: lead }], handoffs: 2 }] } : undefined);
  show();
  expect(await screen.findByText(/Waiting for Pixel/)).toHaveTextContent(/Handoffs · 2/);
  expect(screen.getByText(/map is incomplete/)).toBeVisible();
  expect(screen.getByText(/Coordinator · Writer/)).toBeVisible();
  expect(screen.getByText("Taylor")).toBeVisible();
  expect(screen.getByText("<img> Draft").closest("a")?.search).toContain("item=" + child);
  expect(screen.getByText("Details unavailable").closest("a")).toBeNull();
  expect(document.body.textContent).not.toContain(outside);
  expect(seen.some(u => u.includes("view=work_tree") && u.includes(child))).toBe(true);
  expect(seen.some(u => /view=(team|waits|runs|questions)/.test(u))).toBe(false);
  expect(actions).toEqual([]);
});

it.each(["owner", "viewer"])("shows a department-free team to a %s and gates the existing create form", async current => {
  location.map = "team";
  role = current;
  mapResponses(view => view === "team" ? { ...mapTeam, coordinator: null, agents: [chief], departments: [] } : undefined);
  show();
  expect(await screen.findByText("No department")).toBeVisible();
  expect(screen.getByText("Atlas")).toBeVisible();
  const button = screen.queryByRole("button", { name: "Create department" });
  if (current === "viewer") expect(button).toBeNull();
  else {
    await userEvent.click(button!);
    expect(await screen.findByRole("dialog")).toBeVisible();
  }
  expect(actions).toEqual([]);
});

it("does not request a map snapshot on List or when Work has no goal", async () => {
  show();
  await screen.findByText(entry.title);
  expect(seen.some(u => /view=(team|waits|work_tree)/.test(u))).toBe(false);
  cleanup();
  client.clear();
  location.map = "work";
  mapResponses(view => view === "work" ? { items: [], as_of: position } : undefined);
  show();
  expect(await screen.findByText("No work to show yet.")).toBeVisible();
  expect(seen.some(u => /view=(team|waits|work_tree)/.test(u))).toBe(false);
});

it("shows an unknown lead without inferring the legacy agent on the map", async () => {
  location.map = "team";
  mapResponses(view => view === "team" ? { ...mapTeam, coordinator: null, agents: [],
    departments: [{ ...mapTeam.departments[0], leader: null, unknown_leader: true }] } : undefined);
  show();
  expect(await screen.findByText("Lead · Someone else")).toBeVisible();
});

it("does not infer a lead from a department member and marks a repeated page cursor", async () => {
  location.map = "team";
  const legacy = { ...mapTeam.departments[0], person: true, leader: null };
  mapResponses((view, params) => view === "team" ? {
    ...mapTeam, coordinator: null, agents: [], departments: params.has("cursor") ? [] : [legacy], next_cursor: "again",
  } : undefined);
  show();
  expect(await screen.findByText("No leader")).toBeVisible();
  expect(screen.queryByText("Taylor")).toBeNull();
  expect(await screen.findByText(/map is incomplete/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Load more" })).toBeNull();
  expect(seen.filter(u => u.includes("view=team"))).toHaveLength(2);
});

it("retries the missing board page in place and drops the whole map on a refused next page", async () => {
  location.map = "team";
  let error = 503;
  mapResponses((view, params) => {
    if (view === "team") return mapTeam;
    if (view !== "work") return;
    if (!params.has("cursor")) return { items: [entry], as_of: position, next_cursor: "again" };
    return error ? Response.json({ error: "unavailable" }, { status: error }) : { items: [], as_of: position };
  });
  show();
  expect(await screen.findByRole("alert")).toBeVisible();
  expect(screen.getByText("Atlas")).toBeVisible();
  error = 403;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByText("Atlas")).toBeNull());
  expect(seen.filter(u => u.includes("cursor=again"))).toHaveLength(3);
  expect(seen.filter(u => u.includes("/events?"))).toHaveLength(1);
  error = 503;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText(/Workspaces cannot be reached right now/);
  expect(screen.queryByText("Atlas")).toBeNull();
  expect(seen.filter(u => u.includes("view=work&") && !u.includes("cursor="))).toHaveLength(1);
  error = 0;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText("Atlas")).toBeVisible();
});

it("shows the actual holder on a department assignment and links only readable blockers", async () => {
  location.map = "work";
  departments = [department];
  const outside = item.slice(0, -1) + "8";
  mapResponses(view => view === "work_tree" ? { as_of: position, partial: false, left_out: 0,
    root_id: item, agents: [mapLead], outside: [{ id: outside, title: "Confirm date", key: "QA-2", status: "queued" }],
    items: [{ ...entry, status: "working", holder: lead, assignee: { type: "department", id: department.id },
      department_id: department.id, blocked_by: [outside], asks: [{ kind: "decision", to: person }], handoffs: 1 }] } : undefined);
  show();
  expect(await screen.findByText("Pixel · Editorial")).toBeVisible();
  expect(await screen.findByText(/Waiting for you/)).toHaveTextContent("Decision needed");
  expect(screen.getByText("Confirm date").closest("a")?.search).toContain("item=" + outside);
  expect(screen.queryByText(/map is incomplete/)).toBeNull();
});

it("shows goals and results as Markdown and keeps HTML as text", async () => {
  location.item = item;
  planning = { goal: "Wanted:\n- Keep `input`\n- <b>No bold</b>", acceptance_criteria: ["`main` is green"], status: "completed",
    result: { summary: "**Done.** See [#336](https://github.com/example/repo/pull/336).\n\n## What changed\n\n[open](javascript:alert)" } };
  show();
  const link = await screen.findByRole("link", { name: "#336" });
  expect(link).toHaveAttribute("href", "https://github.com/example/repo/pull/336");
  expect(link).toHaveAttribute("rel", "noopener noreferrer");
  expect(screen.getByText("input").tagName).toBe("CODE");
  expect(screen.getByText("main").tagName).toBe("CODE");
  expect(screen.getByText("Done.").tagName).toBe("STRONG");
  expect(screen.getByText("<b>No bold</b>").closest("li")).not.toBeNull();
  // The page's own sections are level 2, so a heading in the text goes below them.
  expect(screen.getByRole("heading", { name: "What changed", level: 3 })).toBeVisible();
  expect(screen.queryByRole("link", { name: "open" })).toBeNull();
});

it("keeps a complete goal's map free of warnings when the workspace has older goals", async () => {
  location.map = "work";
  location.item = item;
  const old = { ...entry, id: item.slice(0, -1) + "7", root_id: item.slice(0, -1) + "7", title: "Last month", key: "PR-3" };
  mapResponses((view, params) => view === "work_tree" ? { as_of: position, partial: false, left_out: 0,
    root_id: item, agents: [mapAgent], outside: [], items: [{ ...entry, asks: [], handoffs: 0, holder: editor }] } :
    view === "work" ? params.has("cursor") ? { items: [old], next_cursor: null, as_of: position } :
      { items: [entry], next_cursor: "next", as_of: position } : undefined);
  show();
  expect(await screen.findByText("Goal")).toBeVisible();
  const older = await screen.findByRole("button", { name: "Load older goals" });
  expect(screen.queryByText("Loading…")).toBeNull();
  expect(screen.queryByText(/map is incomplete/)).toBeNull();
  await userEvent.click(older);
  await waitFor(() => expect(screen.queryByRole("button", { name: "Load older goals" })).toBeNull());
  expect(screen.getByRole("option", { name: /Last month/ })).toBeInTheDocument();
});

it("draws a wait line from a waiting lead to its open part and from a part to its reviewer", async () => {
  location.map = "work";
  const part = item.slice(0, -1) + "6", done = item.slice(0, -1) + "7";
  mapResponses(view => view === "work_tree" ? { as_of: position, partial: false, left_out: 0,
    root_id: item, agents: [mapLead, mapAgent], outside: [], items: [
      { ...entry, status: "waiting", holder: lead, assignee: lead, asks: [], handoffs: 0 },
      { ...entry, id: part, key: "PR-43", title: "Write the text", parent_id: item, status: "in_review", assignee: editor,
        asks: [{ kind: "review", to: lead }], handoffs: 0 },
      { ...entry, id: done, key: "PR-44", title: "Collect facts", parent_id: item, status: "completed", assignee: editor, asks: [], handoffs: 0 },
    ] } : undefined);
  show();
  await screen.findByText("Write the text");
  const map = screen.getByRole("region", { name: "Map" });
  const lines = [...map.querySelectorAll("svg path[marker-end]")].map(line => line.hasAttribute("stroke-dasharray"));
  expect(lines).toEqual([true, true, false]);
  const asked = screen.getByText("Review the result", { selector: "span.block" }).closest("article")!;
  expect(asked).toHaveTextContent("Pixel");
  expect(screen.queryByText(/map is incomplete/)).toBeNull();
});

it("opens the conversation on the Map only after selecting its item", async () => {
  location.map = "work";
  mapResponses(view => view === "work_tree" ? { as_of: position, partial: false, left_out: 0,
    root_id: item, agents: [mapLead, mapAgent], outside: [],
    items: [{ ...entry, status: "working", holder: lead, asks: [], handoffs: 0 }] }
    : view === "messages" ? { items: [{ id: "gdn_00000000000000000000000000", from: editor, to: lead.id, text: "Compare the two drafts.", created_at: "2026-12-24T00:00:00Z" }] }
    : undefined);
  show();
  const open = await screen.findByRole("button", { name: "Messages on PR-42" });
  expect(seen.some(url => url.includes("view=messages"))).toBe(false);
  await userEvent.click(open);
  expect(await screen.findByText("Compare the two drafts.")).toBeVisible();
  expect(screen.getByRole("dialog")).toHaveTextContent("Pixel");
  expect(seen.some(url => url.includes("view=messages") && url.includes(item))).toBe(true);
});

it("keeps conversation text behind a fresh item check from activity", async () => {
  const calls = activityPage(view => view === "activity" ? Response.json({
    items: [{ position, time: "2026-12-24T00:00:00Z", kind: "message", actor: editor, target: lead, item: { ...entry, root_id: item } }],
  }) : view === "messages" ? Response.json({ detail: "private" }, { status: 403 }) : undefined);
  await userEvent.click(await screen.findByRole("button", { name: "Messages on PR-42" }));
  expect(await screen.findByText("Couldn’t load these messages.")).toBeVisible();
  expect(calls("messages")[0]?.get("item")).toBe(item);
  expect(screen.queryByText("private")).toBeNull();
});

function activityPage(change?: (v: string, params: URLSearchParams) => Response | undefined) {
  location.activity = 1;
  const fallback = globalThis.__nyxidAssistantHttpMock!;
  departments = [department];
  const requests: URLSearchParams[] = [];
  globalThis.__nyxidAssistantHttpMock = args => {
    const params = new URL(args.endpoint, "http://localhost").searchParams;
    const view = params.get("view") || "";
    requests.push(params);
    const reply = change?.(view, params);
    if (reply) return reply;
    if (view === "activity") return Response.json({
      items: [{ position, time: "2026-12-24T00:00:00Z", kind: "asked", actor: editor, target: person, item: { ...entry, root_id: item } }],
    });
    if (view === "period_use") return Response.json({ limits: [], used_up: false });
    if (view === "usage") return Response.json({ counted_since: "2026-01-01T00:00:00Z", items: [] });
    return fallback(args);
  };
  show();
  return (view: string) => requests.filter(p => p.get("view") === view);
}

const finishedStats = { id: agent.id, name: agent.name, completed: 4, timed: 3, failed: 2, canceled: 1, rejected: 0,
  mean_ms: 8_100_000.5, median_ms: 180_000 };
const singleStat = { ...finishedStats, id: department.id, name: department.name,
  completed: 1, timed: 1, mean_ms: 60_000, median_ms: 60_000 };

it.each([
  ["zh-CN", "已完成的任务", "3 项有用时记录", "2 小时 15 分钟", "3 分钟"],
  ["zh-TW", "已完成的任務", "3 項有耗時紀錄", "2 小時 15 分鐘", "3 分鐘"],
] as const)("shows the finished task sample size and durations in %s", async (language, name, timed, mean, median) => {
  await appI18n.changeLanguage(language);
  try {
    activityPage(view => view === "work_stats" ? Response.json({ status: "ok", items: [finishedStats] }) : undefined);
    const panel = within(await screen.findByRole("region", { name }));
    expect(await panel.findByText(timed)).toBeVisible();
    expect(panel.getByText(mean)).toBeVisible();
    expect(panel.getByText(median)).toBeVisible();
  } finally {
    await appI18n.changeLanguage("en");
  }
});

it("labels unnamed finished task rows from the directory or their group", async () => {
  activityPage((view, params) => {
    if (view !== "work_stats") return;
    const [known, missing] = params.get("by") === "agent" ? [agent, chief] : [department, second];
    const items = [known, missing].map(row => ({ ...finishedStats, id: row.id, name: "" }));
    return Response.json({ status: "ok", items, next_cursor: null });
  });
  const panel = within(await screen.findByRole("region", { name: "Finished tasks" }));
  expect(await panel.findByText(agent.name)).toBeVisible();
  expect(panel.getByText("Agent")).toBeVisible();
  await userEvent.selectOptions(panel.getByLabelText("Group by"), "department");
  expect(await panel.findByText(department.name)).toBeVisible();
  expect(panel.getByText("Department")).toBeVisible();
});

it.each(["From", "To"])("rejects an extended year in the finished task period’s %s field", async field => {
  const calls = activityPage();
  const panel = within(await screen.findByRole("region", { name: "Finished tasks" }));
  await userEvent.selectOptions(panel.getByLabelText("Task period"), "custom");
  fireEvent.change(panel.getByLabelText(field === "From" ? "To" : "From"), { target: { value: "2026-12-30" } });
  const input = panel.getByLabelText(field);
  // Happy DOM clears extended years that browsers allow in date inputs.
  input.setAttribute("type", "text");
  fireEvent.change(input, { target: { value: field === "From" ? "10000-01-01" : "99999-01-01" } });
  expect(calls("work_stats")).toHaveLength(1);
  expect(panel.getByRole("alert")).toHaveTextContent(/four-digit year/);
});

it("groups finished tasks independently of costs and keeps the period across pages", async () => {
  const calls = activityPage((view, params) => {
    if (view !== "work_stats") return;
    if (params.has("cursor")) return Response.json({ status: "ok", items: [{ ...finishedStats, id: "unattributed", name: "",
      completed: 2, timed: 0, mean_ms: null, median_ms: null }], next_cursor: null });
    return Response.json(params.get("by") === "department" ? { status: "ok", items: [singleStat], next_cursor: null }
      : { status: "ok", items: [finishedStats], next_cursor: "next" });
  });
  const panel = within(await screen.findByRole("region", { name: "Finished tasks" }));
  expect(await panel.findByText("2 h 15 min")).toBeVisible();
  expect(panel.getByText("3 min")).toBeVisible();
  expect(panel.getByText("3 timed")).toBeVisible();
  expect(panel.getByText("4")).toBeVisible();
  for (const [label, value] of [["Failed", "2"], ["Canceled", "1"], ["Rejected", "0"]] as const) {
    expect(panel.getByText(label, { selector: "dt" }).nextElementSibling).toHaveTextContent(value);
  }
  expect(panel.getByLabelText("Task period")).toHaveDisplayValue("Last 7 days");
  const latest = () => Object.fromEntries(calls("work_stats").at(-1)!);
  expect(latest()).toMatchObject({ by: "agent", workspace });
  await userEvent.selectOptions(panel.getByLabelText("Task period"), "30");
  await userEvent.click(await panel.findByRole("button", { name: "Load more" }));
  expect(await panel.findByText("Unattributed")).toBeVisible();
  expect(panel.getByText("No time recorded")).toBeVisible();
  expect(latest()).toMatchObject({ by: "agent", cursor: "next", from: daysAgo(29).slice(0, 10), to: daysAgo(0).slice(0, 10) });
  await userEvent.selectOptions(panel.getByLabelText("Group by"), "department");
  expect(await panel.findByText("1 min")).toBeVisible();
  expect(panel.getByText("Time taken")).toBeVisible();
  expect(panel.queryByText("Average time")).toBeNull();
  expect(latest()).not.toHaveProperty("cursor");
  await userEvent.selectOptions(panel.getByLabelText("Task period"), "all");
  expect(latest()).toMatchObject({ by: "department", all: "true" });
  expect(latest()).not.toHaveProperty("from");
  await userEvent.selectOptions(panel.getByLabelText("Task period"), "custom");
  const before = calls("work_stats").length;
  fireEvent.change(panel.getByLabelText("From"), { target: { value: "2026-04-05" } });
  fireEvent.change(panel.getByLabelText("To"), { target: { value: "2026-04-04" } });
  expect(calls("work_stats")).toHaveLength(before);
  fireEvent.change(panel.getByLabelText("To"), { target: { value: "2026-04-05" } });
  await waitFor(() => expect(latest()).toMatchObject({ from: "2026-04-05", to: "2026-04-05" }));
  expect(latest()).not.toHaveProperty("all");
  expect(calls("usage")).toHaveLength(4);
  expect(calls("activity")).toHaveLength(1);
});

it.each([
  ["unavailable", "This report isn’t available yet."],
  ["range_too_large", "Too many tasks. Choose a shorter period."],
  ["ok", "No finished tasks in this period."],
] as const)("explains the finished task report response %s without hiding events", async (status, text) => {
  activityPage(view => view === "work_stats"
    ? Response.json(status === "ok" ? { status, items: [], next_cursor: null } : { status })
    : undefined);
  expect(await screen.findByText(text)).toBeVisible();
  expect(screen.getByRole("heading", { name: "Events" })).toBeVisible();
});

it("clears earlier figures if a continuation returns an oversized report", async () => {
  activityPage((view, params) => view === "work_stats" ? Response.json(params.has("cursor")
    ? { status: "range_too_large" } : { status: "ok", items: [finishedStats], next_cursor: "more" }) : undefined);
  const panel = within(await screen.findByRole("region", { name: "Finished tasks" }));
  expect(await panel.findByText("2 h 15 min")).toBeVisible();
  await userEvent.click(panel.getByRole("button", { name: "Load more" }));
  expect(await panel.findByText("Too many tasks. Choose a shorter period.")).toBeVisible();
  expect(panel.queryByText("2 h 15 min")).toBeNull();
  expect(panel.queryByText("No finished tasks in this period.")).toBeNull();
});

it.each(["graph", "tree"])("shares the two weekly reports across the Team %s", async mode => {
  location.map = "team";
  if (mode === "tree") location.tree = true;
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener: vi.fn(), removeEventListener: vi.fn() }));
  onTestFinished(() => { vi.unstubAllGlobals(); });
  mapResponses((view, params) => {
    if (view === "team") return mapTeam;
    if (view === "work_stats") return { status: "ok", items: [params.get("by") === "agent" ? finishedStats : singleStat], next_cursor: null };
  });
  show();
  const times = await screen.findAllByText(/Average time · 2 h 15 min/);
  expect(times).toHaveLength(mode === "graph" ? 2 : 1);
  for (const time of times) expect(time.closest("article")).toHaveTextContent("4 finished · 3 timed");
  expect(screen.getByRole("region", { name: department.name })).toHaveTextContent("1 finished · Time taken · 1 min");
  expect(screen.getByText(chief.name).closest("article")).toHaveTextContent("0 finished");
  const requests = seen.filter(url => url.includes("view=work_stats")).map(url => new URLSearchParams(url.split("?")[1]));
  expect(requests.map(p => p.get("by")).sort()).toEqual(["agent", "department"]);
  expect(requests.every(p => p.get("limit") === "200" && !p.has("from") && !p.has("all"))).toBe(true);
});

it.each([false, true])("retries failed weekly reports with Team when the map also failed: %s", async together => {
  location.map = "team";
  failing = together ? { team: 503, work_stats: 503 } : { work_stats: 0 };
  mapResponses((view, params) => {
    if (view === "team" && !failing.team) return mapTeam;
    if (view === "work_stats" && failing.work_stats === undefined) {
      return { status: "ok", items: [params.get("by") === "agent" ? finishedStats : singleStat], next_cursor: null };
    }
  });
  show();
  if (!together) expect(await screen.findByText(chief.name)).toBeVisible();
  await waitFor(() => expect(client.isFetching()).toBe(0), { timeout: 2000 });
  const retry = await screen.findByRole("button", { name: "Retry" });
  failing = {};
  await userEvent.click(retry);
  expect((await screen.findAllByText(/Average time · 2 h 15 min/))[0]).toBeVisible();
  expect(screen.getByRole("region", { name: department.name })).toHaveTextContent("1 finished");
  expect(seen.filter(url => url.includes("view=work_stats"))).toHaveLength(together ? 6 : 4);
});

it.each([400, 404])("keeps Team visible when an older server rejects weekly reports with %i", async status => {
  location.map = "team";
  failing = { work_stats: status };
  mapResponses(view => view === "team" ? mapTeam : undefined);
  show();
  expect(await screen.findByText(chief.name)).toBeVisible();
  expect(screen.getByText(/This view isn’t available on this server yet/)).toBeVisible();
  expect(screen.queryByText("0 finished")).toBeNull();
});

it.each(["empty", "failures only"])("explains a week with no completions once for the whole team (%s)", async week => {
  location.map = "team";
  mapResponses((view, params) => {
    if (view === "team") return mapTeam;
    if (view !== "work_stats" || week === "empty") return;
    const row = params.get("by") === "agent" ? finishedStats : singleStat;
    return { status: "ok", items: [{ ...row, completed: 0, timed: 0, mean_ms: null, median_ms: null }], next_cursor: null };
  });
  show();
  expect(await screen.findByText(chief.name)).toBeVisible();
  expect(await screen.findByText(/Last 7 days · No finished tasks in this period/)).toBeVisible();
  expect(screen.queryByText("0 finished")).toBeNull();
});

it("keeps Team usable without inventing zeroes for missing or unavailable totals", async () => {
  location.map = "team";
  mapResponses((view, params) => {
    if (view === "team") return mapTeam;
    if (view !== "work_stats") return;
    if (params.get("by") === "department") return { status: "unavailable" };
    const items = Array.from({ length: 31 }, (_, n) => ({ ...finishedStats, id: "agt_" + String(n + 10).padStart(26, "0") }));
    return { status: "ok", items: [...items, finishedStats], next_cursor: "more" };
  });
  show();
  expect(await screen.findByText(chief.name)).toBeVisible();
  expect(await screen.findByText(/This report isn’t available yet/)).toBeVisible();
  expect(await screen.findByRole("link", { name: "See Activity for the full report." })).toHaveAttribute("href", expect.stringContaining("activity=1"));
  expect((await screen.findAllByText(/Average time · 2 h 15 min/))[0]).toBeVisible();
  expect(screen.queryByText("0 finished")).toBeNull();
  expect(seen.filter(url => url.includes("view=work_stats"))).toHaveLength(2);
});

it("opens activity links and refreshes history and costs over the single board stream", async () => {
  const calls = activityPage();
  const link = await screen.findByRole("link", { name: /Editor.*Asked you for a response.*Prepare notes/ });
  expect(link).toHaveAttribute("href", "/assistant/workspaces?workspace=" + workspace + "&item=" + item);
  expect(calls("usage")).toHaveLength(4);
  expect(calls("activity")).toHaveLength(1);
  expect(calls("work_stats")).toHaveLength(1);
  act(() => event("changed", next));
  await waitFor(() => expect(calls("activity")).toHaveLength(2));
  expect(calls("work_stats")).toHaveLength(2);
  expect(calls("usage")).toHaveLength(8);
  expect(calls("period_use")).toHaveLength(2);
  expect(seen.filter(s => s.includes("/events?"))).toHaveLength(1);
  act(() => event("refused"));
  expect(await screen.findByRole("alert")).toHaveTextContent("don’t have access");
  expect(screen.queryByText("Costs")).toBeNull();
});

it("keeps all three filters across an empty history page and resets its cursor on change", async () => {
  const u = userEvent.setup();
  const calls = activityPage((view, params) => view === "activity" && !params.get("cursor")
    ? Response.json({ items: [], next_cursor: next }) : undefined);
  await u.selectOptions(await screen.findByLabelText("All agents"), agent.id);
  await u.selectOptions(screen.getByLabelText("All goals"), item);
  await u.selectOptions(screen.getByLabelText("All events"), "asked");
  await u.click(await screen.findByRole("button", { name: "Load older events" }));
  expect(await screen.findByText(/Asked you for a response/)).toBeVisible();
  expect(Object.fromEntries(calls("activity").at(-1)!)).toMatchObject({ root: item, agent: agent.id, kind: "asked", cursor: next });
  await u.selectOptions(screen.getByLabelText("All agents"), "");
  expect(calls("activity").at(-1)!.has("cursor")).toBe(false);
  expect(screen.queryByText(/Asked you for a response/)).toBeNull();
});

it("keeps a mixed goal and all credit totals neutral and labels only the individual agents", async () => {
  const row = { name: "Example", spend_micros: "257000", runs: "5", runs_of_unknown_cost: "4" };
  const items = {
    workspace: [{ ...row, id: workspace }],
    root: [{ ...row, id: item }],
    department: [{ ...row, id: department.id }],
    agent: [
      { ...row, id: agent.id, runs: "2", spend_micros: "0", runs_of_unknown_cost: "2", credit_source: "own_plan", tokens: "1200000" },
      { ...row, id: pixel.id, runs: "3", runs_of_unknown_cost: "2", credit_source: "pending" },
    ],
  };
  activityPage((view, params) => view === "usage" ? Response.json({
    counted_since: "2026-01-01T00:00:00Z", items: items[params.get("by") as keyof typeof items],
  }) : undefined);
  expect(await screen.findByText("Own AI plan · 2 runs · 1.2M tokens")).toHaveClass("text-muted-foreground");
  expect(screen.getAllByText("0.257 credits")).toHaveLength(4);
  expect(screen.getAllByText("4 runs used no NyxID credits")).toHaveLength(3);
  expect(screen.getByText("2 runs not charged yet").parentElement).toHaveTextContent("0.257 credits");
  expect(screen.getByText("Agents that run on their own AI plan use no credits. A charge that NyxID still has to count appears here a little later.")).toBeVisible();
  expect(screen.getAllByText("Who pays today").length).toBeGreaterThan(0);
  expect(screen.queryByText(/Incomplete · cost missing/)).toBeNull();
});

it("keeps reported CMA spend beside the count of runs still missing an amount", async () => {
  activityPage((view, params) => view === "usage" && params.get("by") === "agent" ? Response.json({
    counted_since: "2026-11-01T00:00:00Z",
    items: [{ ...cmaCost, runs: "3", runs_of_unknown_cost: "2", spend_micros: "100000" }],
  }) : undefined);
  const note = await screen.findByText("Amount not reported yet · 2 runs");
  expect(note.parentElement).toHaveTextContent("0.1 credits");
});

it("lets an already open Costs page read a CMA agent with the old credit source schema", () => {
  const previous = page(z.object({
    id: id("agt"), name: z.string(), key: z.string().nullish(),
    spend_micros: counter.nullish(), runs: counter, runs_of_unknown_cost: counter,
    credit_source: z.enum(["own_plan", "pending"]).optional(), tokens: counter.optional(),
  })).extend({ counted_since: z.iso.datetime({ offset: true }) });
  const result = previous.parse({ counted_since: "2026-11-01T00:00:00Z", items: [cmaCost] });
  expect(result.items[0]?.credit_source).toBe("pending");
  expect(result.items[0]).not.toHaveProperty("amount_unreported");
});

it.each([
  ["en", "Own AI plan · 1 run", "1 run not charged yet", "Amount not reported yet · 1 run", "2 runs used no NyxID credits"],
  ["zh-CN", "自有 AI 套餐 · 1 次运行", "1 次运行尚未扣费", "金额尚未上报 · 1 次运行", "2 次运行未使用 NyxID 额度"],
  ["zh-TW", "自有 AI 方案 · 1 次執行", "1 次執行尚未扣款", "金額尚未回報 · 1 次執行", "2 次執行未使用 NyxID 額度"],
])("shows a neutral credit note with an older reader and exact agent notes in %s", async (language, own, pending, cma, neutral) => {
  await appI18n.changeLanguage(language);
  try {
    const row = { name: "Example", spend_micros: "0", runs: "2", runs_of_unknown_cost: "1" };
    activityPage((view, params) => {
      if (view !== "usage") return;
      const by = params.get("by");
      return Response.json({ counted_since: new Date().toISOString(), items: by === "root"
        ? [{ ...row, id: item, runs_of_unknown_cost: "2" }] : by === "agent"
        ? [{ ...row, id: agent.id, credit_source: "own_plan" }, { ...row, id: pixel.id, credit_source: "pending" }, cmaCost] : [] });
    });
    expect(await screen.findByText(own!)).toBeVisible();
    expect(screen.getByText(cma!)).toBeVisible();
    expect(screen.getByText(pending!)).toBeVisible();
    expect(screen.getByText(neutral!)).toHaveClass("text-muted-foreground");
    expect(document.getElementById("cost-heading")!.closest("section")!.querySelector(".text-warning")).toBeNull();
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});

it("keeps the unknown amount and warning for dollar costs", async () => {
  activityPage((view, params) => {
    if (view === "workspace") return Response.json({ ...place, spend_unit: "USD" });
    if (view === "usage" && params.get("by") === "workspace") return Response.json({
      counted_since: "2026-01-01T00:00:00Z",
      items: [{ id: workspace, name: "Example", spend_micros: "0", runs: "2", runs_of_unknown_cost: "2" }],
    });
  });
  expect(await screen.findByText("Incomplete · cost missing for 2 runs")).toHaveClass("text-warning");
  expect(screen.getByText("Unknown", { selector: ".tabular-nums" })).toBeVisible();
  expect(screen.queryByText(/Agents that run on their own/)).toBeNull();
});

it("renders private, incomplete, unknown and exact spend independently of rolling room", async () => {
  const u = userEvent.setup();
  const row = { runs: "2", runs_of_unknown_cost: "0", name: "Example" };
  const since = "2026-01-01T00:00:00Z";
  const calls = activityPage((view, params) => {
    if (view === "usage") {
      const items = {
        workspace: [{ ...row, id: workspace }],
        agent: [{ ...row, id: agent.id, spend_micros: "0", runs_of_unknown_cost: "2" },
          { ...row, id: pixel.id, spend_micros: "10000000000000000001", runs_of_unknown_cost: "1", name: "<img src=x>" }],
        root: [{ ...row, id: item, spend_micros: "0" }],
        department: [{ ...row, id: department.id, name: department.name, spend_micros: "17000000" }],
      };
      return Response.json({ counted_since: since, items: items[params.get("by") as keyof typeof items] });
    }
    if (view === "period_use") return Response.json({
      used_up: false, limits: [{ metric: "spend", seconds: 3600, daily: false, limit: "30000000", used_up: false,
        ...(params.get("department") ? { department: department.id, used: "6000000", left: "24000000", next_room_at: since } : {}) }],
    });
  });
  expect(await screen.findByText("10,000,000,000,000.000001 credits")).toBeVisible();
  expect(screen.getAllByText(/Not visible to you/)).toHaveLength(2);
  expect(screen.getAllByText("0 credits")).toHaveLength(2);
  expect(screen.getByText("2 runs used no NyxID credits")).toBeVisible();
  expect(screen.getByText("1 run used no NyxID credits")).toBeVisible();
  expect(screen.getByText("<img src=x>")).toBeVisible();
  expect(document.querySelector('img[src="x"]')).toBeNull();
  expect(screen.getAllByText("North").length).toBeGreaterThan(0);
  await u.selectOptions(screen.getByLabelText("Department limits"), department.id);
  expect(await screen.findByText("24 credits left")).toBeVisible();
  expect(screen.getByText(/More room/)).toBeVisible();
  await u.selectOptions(screen.getByLabelText("Cost period"), "92");
  await waitFor(() => expect(calls("usage")).toHaveLength(8));
  const dates = calls("usage").at(-1)!;
  expect(Date.parse(dates.get("to")!) - Date.parse(dates.get("from")!)).toBe(91 * 86400000);
  expect(calls("activity")).toHaveLength(1);
  expect(calls("period_use")).toHaveLength(2);
});

it.each([
  ["since the workspace was created", 0, false],
  ["later than its creation", 60_000, true],
])("reports costs as incomplete only when counting began %s", async (_, delay, incomplete) => {
  const created = Date.now() - 1000 * 60 * 60;
  activityPage(view => {
    if (view === "workspace") return Response.json({ ...place, created_at: new Date(created).toISOString() });
    if (view === "usage") return Response.json({
      counted_since: new Date(created + delay).toISOString(),
      items: [],
    });
  });
  const u = userEvent.setup();
  await u.selectOptions(await screen.findByLabelText("Cost period"), "7");
  await screen.findByText("No use reported for these dates.");
  expect(!!screen.queryByText(/counting began/)).toBe(incomplete);
});

it("keeps List and Map available with an older reader and never displays raw errors", async () => {
  activityPage(v => ["usage", "activity", "period_use"].includes(v)
    ? Response.json({ error: "private detail" }, { status: 400 }) : undefined);
  expect((await screen.findAllByText(/isn’t available on this server/)).length).toBeGreaterThan(0);
  for (const name of ["List", "Map"]) expect(screen.getByRole("link", { name })).toBeVisible();
  expect(screen.queryByText("private detail")).toBeNull();
});

it("paginates cost groups independently and shows only verified agent chats", async () => {
  login("first", true, true);
  const u = userEvent.setup();
  const calls = activityPage((v, params) => {
    if (v === "team") return Response.json(mapTeam);
    if (v === "agents") return Response.json({ items: [{ ...agent, owner: person }, pixel] });
    if (v !== "usage" || params.get("by") !== "agent") return;
    const next = params.get("cursor");
    return Response.json({ items: [{ ...(next ? pixel : agent), spend_micros: "37", runs: "1", runs_of_unknown_cost: "0" }],
      counted_since: "2020-01-01T00:00:00Z", next_cursor: next ? null : "a+b" });
  });
  const events = await screen.findByRole("region", { name: "Events" });
  const costs = screen.getByRole("region", { name: "Costs" });
  for (const area of [events, costs]) {
    const button = await within(area).findByRole("button", { name: /^Chat with Editor/ });
    await u.click(button);
    expectPanel("agent:local");
  }
  expect(calls("team")).toHaveLength(1);
  expect(screen.getByText("You")).toBeVisible();
  await u.click(screen.getByRole("button", { name: "Load more · Agents" }));
  await waitFor(() => expect(screen.getAllByText("0.000037 credits")).toHaveLength(2));
  expect(screen.queryByRole("button", { name: /^Chat with Pixel/ })).toBeNull();
  expect(calls("usage")).toHaveLength(5);
  expect(calls("usage").at(-1)!.get("cursor")).toBe("a+b");
});

it("shows unknown limits alongside known ones without assuming runs or spend", async () => {
  activityPage(v => v === "period_use" ? Response.json({ used_up: true, limits: [
    { metric: "runs", daily: true, seconds: 86400, limit: "12", used: "6", left: "6", used_up: false },
    ...Array.from({ length: 6 }, () => ({
      metric: "unknown", daily: false, seconds: 3600, limit: "7", used: "7", left: "0", used_up: true,
    })),
  ] }) : undefined);
  expect(await screen.findAllByText(/Limit · Unknown · 7/)).toHaveLength(6);
  await userEvent.setup().click(screen.getByText("Run limits and daily caps"));
  expect(screen.getByText(/12 starts/)).toBeVisible();
  expect(screen.queryByText(/7 starts/)).toBeNull();
});

it("describes reset times, hard stops and missing cost reports without inventing a balance", async () => {
  activityPage(v => v === "period_use" ? Response.json({ used_up: true, limits: [
    { metric: "runs", daily: false, seconds: 7200, limit: "1", used: "1", left: "0", used_up: true, resets_at: "2026-12-24T01:00:00Z" },
    { metric: "spend", daily: false, seconds: 3600, limit: "0", used: "0", left: "0", used_up: true },
  ] }) : undefined);
  expect(await screen.findByText(/Waiting alone won’t free up room/)).toBeVisible();
  expect(screen.getByText(/Room again/)).toBeVisible();
  expect(screen.getByText("No spend reported")).toBeVisible();
  expect(screen.getByText("No use reported for these dates.")).toBeVisible();
  expect(screen.queryByText(/^Reported spend/)).toBeNull();
});

it("labels the actor and the agent filter in Activity", async () => {
  activityPage();
  const actor = await screen.findByText("Editor", { selector: "strong" });
  expect(actor.closest("li")).toHaveTextContent("North");
  expect(screen.getByRole("option", { name: "Editor of North" })).toBeVisible();
});

it("never interprets an unknown event as markup or links a workspace-only change to work", async () => {
  activityPage(v => v === "activity" ? Response.json({ items: [
    { kind: "future.event", time: "2026-12-24T01:00:00Z", position },
    { kind: "access", time: "2026-12-24T00:59:00Z", position: next, target: editor },
  ] }) : undefined);
  expect(await screen.findByText("Workspace updated")).toBeVisible();
  expect(screen.queryByText(/future.event/)).toBeNull();
  expect(screen.getByText("Changed access for Editor of North").closest("a")).toBeNull();
});

it("lets the owner edit NyxBot's workspace description without changing tools or sending a profile", async () => {
  const state = sharing({ ...shared, description: "Original", generation: 4, can_describe: true, tools: "read_and_create" }, true);
  const { user } = await pickAgent(true);
  const text = await screen.findByLabelText("Workspace description");
  expect(text).toHaveValue("Original");
  const save = screen.getByRole("button", { name: "Save" });
  expect(save).toBeDisabled();
  await user.clear(text);
  await user.type(text, "  Reviews <scripts>  ");
  await user.click(save);
  await waitFor(() => expect(state.writes).toEqual([["PUT", { workspace_id: workspace, generation: 4, description: "Reviews <scripts>" }]]));
  expect(screen.getByRole("dialog")).toBeVisible();
});

const ownAgent = "66973522-e335-4028-98a3-ebeb9f9ee537";

function settings(tab: string | undefined, fields: Record<string, string | undefined> = {}) {
  login("first", true, true);
  Object.assign(location, { agent: ownAgent, tab, client_id: "studio", return_to: address });
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    seen.push(endpoint);
    if (endpoint.endsWith("/share-return")) return Response.json(registered);
    if (endpoint.endsWith("/agents/" + ownAgent) && init.method === "GET") return Response.json({
      agent: { id: ownAgent, name: "Agent name", kind: "specialist", owner_id: "first", owner_kind: "person", status: "idle",
        created_at: "2026-10-26T00:00:00Z", last_active_at: "2026-10-26T00:00:00Z", ...fields },
    });
    return new Response(null, { status: 403 });
  };
  render(<QueryClientProvider client={client}><WorkspaceAgentPage /></QueryClientProvider>);
}

it.each([undefined, "overview", "skills"])("opens only the requested personal agent tab %s and keeps Back after closing", async tab => {
  settings(tab);
  expect(await screen.findByRole("dialog")).toHaveTextContent("Agent name · " + (tab ?? "overview"));
  await userEvent.click(screen.getByRole("button", { name: "Close" }));
  expect(screen.queryByRole("dialog")).toBeNull();
  await checkBack();
  expect(seen.some(s => s.includes("/guild"))).toBe(false);
});

it.each([{ owner_id: "other" }, { owner_kind: "org" }, { share_role: "manager" }, { status: "destroyed" }, { id: "wrong" }])(
  "never opens an inaccessible agent %j but preserves the registered return", async fields => {
    settings("skills", fields);
    expect(await screen.findByRole("alert")).toHaveTextContent("This agent is not available to you.");
    expect(screen.queryByText(/Agent name/)).toBeNull();
    await checkBack();
  },
);

it("rejects unrelated settings tabs without looking up an agent", async () => {
  settings("grants");
  await checkBack();
  expect(seen.every(s => s.endsWith("/share-return"))).toBe(true);
});

it("shows the workspace description as text for agents with identical handles", async () => {
  const read = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => args.endpoint.includes("view=agents")
    ? Response.json({ items: [
        { ...agent, name: "NyxBot", description: "Reviews <scripts>", model: "Default model",
          skills: [{ name: "<em>Notes</em>", uri: "private" }] },
        { ...pixel, name: "NyxBot", description: "Approves releases" },
      ] }) : read(args);
  show();
  expect(await screen.findByText("Reviews <scripts>")).toBeVisible();
  expect(screen.getByText("Approves releases")).toBeVisible();
  expect(screen.getByText("Default model")).toBeVisible();
  expect(screen.getByText("<em>Notes</em>")).toBeVisible();
  expect(screen.queryByText(/private/)).toBeNull();
});

it("reads the run’s own model independently of the current agent", async () => {
  location.item = item;
  const read = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => args.endpoint.includes("view=runs")
    ? Response.json({ items: [{ id: "run_00000000000000000000000001", state: "submitted", holder: editor,
        started_at: "2026-12-24T00:00:00Z", model: "Chosen <model>" }] }) : read(args);
  show();
  expect(await screen.findByText("Chosen <model>")).toBeVisible();
});

const closedAt = "2026-12-24T10:15:30Z";
const firstRun = { id: "run_00000000000000000000000001", state: "submitted", holder: editor,
  started_at: "2026-12-24T09:00:00Z", ended_at: "2026-12-24T09:20:00Z" };

it.each(["Board", "List", "detail"])("uses the recorded first agent start on %s without extra reads", async view => {
  const end = new Date(Date.now() - 60_000);
  const timing = { closed_at: end.toISOString(), first_agent_started_at: new Date(end.getTime() - 28 * 3600_000).toISOString() };
  const task = boardWork(1, { ...timing, status: "completed" });
  if (view === "Board") {
    boardResponses(() => [task]);
    await showBoard(true);
  } else {
    if (view === "detail") {
      location.item = item;
      status = "completed";
      planning = timing;
    }
    mapResponses(name => name === "work" ? { items: [task] } : name === "runs" ? { items: [firstRun] } : undefined);
    show();
  }
  expect((await screen.findByText("Time taken")).parentElement).toHaveTextContent("1 d 4 h");
  expect(screen.queryByText("Working time")).toBeNull();
  expect(seen.filter(url => /view=(item|runs)&/.test(url))).toHaveLength(view === "detail" ? 2 : 0);
});

it("times a closed item from the first agent across handoffs as the person loads the run history", async () => {
  location.item = item;
  status = "completed";
  planning = { closed_at: closedAt };
  const before = { ...firstRun, id: "run_00000000000000000000000000", holder: person,
    started_at: "2026-12-24T08:30:00Z", ended_at: "2026-12-24T08:50:00Z" };
  const handoff = { ...firstRun, id: "run_00000000000000000000000002", holder: person,
    started_at: "2026-12-24T09:30:00Z", ended_at: "2026-12-24T09:35:00Z" };
  const last = { ...firstRun, id: "run_00000000000000000000000003", holder: lead,
    started_at: "2026-12-24T09:45:00Z", ended_at: "2026-12-24T10:00:00Z" };
  mapResponses((view, params) => {
    if (view !== "runs") return;
    if (params.get("cursor") === "last") return { items: [handoff, last] };
    if (params.has("cursor")) return { items: [firstRun], next_cursor: "last" };
    return { items: [before], next_cursor: "next" };
  });
  show();
  const more = { name: "Load more" };
  const reads = () => seen.filter(url => url.includes("view=runs"));
  const button = await screen.findByRole("button", more);
  expect(screen.queryByText("Time taken")).toBeNull();
  expect(reads()).toHaveLength(1);
  await userEvent.click(button);
  expect((await screen.findByText("Time taken")).parentElement).toHaveTextContent("1 h 15 min 30 s");
  expect(screen.queryByText("Working time")).toBeNull();
  expect(screen.queryByText("Waiting")).toBeNull();
  expect(reads()).toHaveLength(2);
  await userEvent.click(screen.getByRole("button", more));
  expect((await screen.findByText("Working time")).parentElement).toHaveTextContent("40 min");
  expect(screen.getByText("Waiting").parentElement).toHaveTextContent("35 min 30 s");
  expect(reads()).toHaveLength(3);
});

it.each([
  ["10:15:30.903", [["09:00:00.347", "09:20:00.812"], ["09:45:00.109", "10:00:00.522"]], ["1 h 15 min 30 s", "35 min", "40 min 30 s"]],
  ["09:20:00.501", [["09:00:00.500", "09:20:00.500"]], ["20 min", "20 min", "0 s"]],
  ["09:00:01.400", [["09:00:00.000", "09:00:00.600"], ["09:00:00.800", "09:00:01.400"]], ["1 s", "1 s", "0 s"]],
] as const)("shows whole seconds that add up when work closes at %s", async (end, intervals, expected) => {
  location.item = item;
  status = "completed";
  const at = (time: string) => `2026-12-24T${time}Z`;
  planning = { closed_at: at(end) };
  const items = intervals.map(([from, to], i) => ({
    ...firstRun, id: `run_0000000000000000000000000${i}`, started_at: at(from), ended_at: at(to),
  }));
  mapResponses(view => view === "runs" ? { items } : undefined);
  show();
  await screen.findByText("Working time");
  expect(["Time taken", "Working time", "Waiting"].map(label => screen.getByText(label).nextElementSibling?.textContent))
    .toEqual(expected);
});

it.each([
  ["missing end", [{ ...firstRun, ended_at: undefined }]],
  ["invalid end", [{ ...firstRun, ended_at: "invalid" }]],
  ["end before start", [{ ...firstRun, ended_at: "2026-12-24T08:59:59Z" }]],
  ["end after closure", [{ ...firstRun, ended_at: "2026-12-24T10:16:00Z" }]],
  ["overlap", [firstRun, { ...firstRun, id: "run_00000000000000000000000002", started_at: "2026-12-24T09:10:00Z" }]],
] as const)("shows only elapsed time for a run history with %s", async (_, items) => {
  location.item = item;
  status = "failed";
  planning = { closed_at: closedAt };
  mapResponses(view => view === "runs" ? { items } : undefined);
  show();
  expect((await screen.findByText("Time taken")).parentElement).toHaveTextContent("1 h 15 min 30 s");
  expect(screen.queryByText("Working time")).toBeNull();
  expect(screen.queryByText("Waiting")).toBeNull();
});

it.each([
  ["open work", "working", undefined, firstRun],
  ["missing closure", "completed", null, firstRun],
  ["early closure", "completed", "2026-12-24T08:59:59Z", firstRun],
  ["missing start", "completed", closedAt, { ...firstRun, started_at: undefined }],
  ["invalid start", "completed", closedAt, { ...firstRun, started_at: "invalid" }],
  ["person only", "completed", closedAt, { ...firstRun, holder: person }],
] as const)("omits task timing for %s", async (_, state, closed_at, run) => {
  location.item = item;
  status = state;
  planning = { closed_at };
  mapResponses(view => view === "runs" ? { items: [{ ...run, note: "Run loaded" }] } : undefined);
  show();
  expect(await screen.findByText("Run loaded")).toBeVisible();
  expect(screen.queryByText("Time taken")).toBeNull();
  expect(screen.queryByText("Working time")).toBeNull();
  expect(screen.queryByText("Waiting")).toBeNull();
});

it("shows the actual next recipient and the reason a routing question moved", async () => {
  login("first", true, true);
  location.item = item;
  mapResponses(view => view === "questions" ? { items: [{
    id: "ask_00000000000000000000000000", from: lead, to: person, state: "open",
    escalated_from: lead, pass_reason: "no_credit", body: { kind: "routing" },
  }] } : undefined);
  show();
  expect(await screen.findByText("Waiting for you · Passed on by Pixel of North · Not enough credits")).toBeVisible();
});

it("shows the pass reason from the current work map snapshot", async () => {
  login("first", true, true);
  location.map = "work";
  location.item = item;
  mapResponses(view => view === "work_tree" ? { as_of: position, partial: false, left_out: 0,
    root_id: item, agents: [mapLead], outside: [],
    items: [{ ...entry, status: "queued", blocked_by: [], asks: [{ kind: "routing", to: person, pass_reason: "no_credit" }], handoffs: 0 }] }
    : undefined);
  show();
  expect(await screen.findByText(/Waiting for you · Not enough credits/)).toBeVisible();
  expect(seen.some(u => /view=(waits|questions)/.test(u))).toBe(false);
});

it("explains each workspace move without guessing whether a computer is online", () => {
  expect(passReason("agent_stopped")).toBe("The agent is unavailable.");
  expect(passReason("no_answer_in_time")).toBe("No answer arrived in time.");
  expect(passReason("gone")).toBe("The agent or person is no longer available.");
  expect(passReason("no_access")).toBe("The agent did not have access.");
  expect(passReason("disconnected")).toBe("The agent was offline or had no working workspace connection.");
  expect(passReason("not_independent")).toBe("Someone who did not work on the result must review it.");
  expect(passReason("not_coordinator")).toBe("The agent is no longer the coordinator.");
  expect(passReason("future_reason")).toBe("The question moved.");
  expect(passReason(null)).toBeUndefined();
});

it("explains canceled questions and never shows unrecognized reason text", async () => {
  login("first", true, true);
  location.item = item;
  mapResponses(view => view === "questions" ? { items: [{
    id: "ask_00000000000000000000000000", from: person, to: lead, state: "canceled",
    pass_reason: "future_internal_code", pass_note: "<note>Choose size</note>", body: { kind: "question", text: "Status?" },
  }] } : undefined);
  show();
  expect(await screen.findByText("Pixel of North · The question moved.")).toBeVisible();
  expect(screen.queryByText(/future_internal_code/)).toBeNull();
  expect(screen.getByText("<note>Choose size</note>")).toBeVisible();
});

const stopped = { at: "2026-12-25T00:00:00Z", reason: "<img src=x> Maintenance" };
const stopMessage = "This workspace is stopped by a platform administrator.";

it("honors a live stop and resume without losing work or enabling refused controls", async () => {
  role = "owner";
  departments = [department];
  let paused = false;
  mapResponses(view => view === "workspace" ? { ...place, stopped: paused ? stopped : null } : undefined);
  show();
  expect(await screen.findByText("Live")).toBeVisible();
  expect(await screen.findByRole("button", { name: "Create work" })).toBeVisible();
  paused = true;
  act(() => event("changed", next));
  expect(await screen.findByText(stopMessage)).toBeVisible();
  expect(screen.getByText(stopped.reason)).toBeVisible();
  expect(document.querySelector("img")).toBeNull();
  expect(screen.getByText(/Nothing is lost/)).toBeVisible();
  expect(screen.getByText(/Prepare notes/)).toBeVisible();
  expect(screen.queryByRole("button", { name: /Create work|Create department|Edit department|Turn on agents|Share my agent/ })).toBeNull();
  paused = false;
  act(() => event("changed", "0000000000000000003"));
  expect(await screen.findByRole("button", { name: "Create work" }, { timeout: 3000 })).toBeVisible();
  expect(screen.queryByText(stopMessage)).toBeNull();
});

it("keeps previous comments readable during a stop and hides changes and answers", async () => {
  location.item = item;
  role = "admin";
  mapResponses(view => {
    if (view === "workspace") return { ...place, stopped: { ...stopped, reason: "" } };
    if (view === "item") return { ...entry, holds: ["stopped"], status: "failed" };
    if (view === "comments") return { items: [{ id: "cmt_00000000000000000000000000", author: person,
      text: "Approved earlier", created_at: stopped.at }] };
  });
  show();
  expect(await screen.findByText("Approved earlier")).toBeVisible();
  expect(screen.getByText(stopMessage)).toBeVisible();
  expect(screen.getByText(/Workspace stopped/)).toBeVisible();
  expect(screen.queryByRole("button", { name: /Add comment|Assign work|Start|Cancel work|Accept result|Request changes/ })).toBeNull();
});

it("allows only reading settings and revoking invitations when stopped", async () => {
  role = "owner";
  mapResponses(view => view === "workspace" ? { ...place, stopped } : undefined);
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Workspace settings" }));
  expect(screen.queryByLabelText("Workspace name")).toBeNull();
  await user.click(await screen.findByRole("button", { name: "Invitations" }));
  await user.click(await screen.findByRole("button", { name: "Revoke" }));
  expect(screen.queryByRole("button", { name: "Create link" })).toBeNull();
  expect(actions).toEqual([{kind:"revoke_invitation",invitation:link.id}]);
});

it.each([true, false])("allows withdrawal without sharing or editing during a stop, sharing address %s", async direct => {
  const state = sharing(shared, true);
  mapResponses(view => view === "workspace" ? { ...place, stopped, nyxid_runtime: agent.runtime_id, spend_unit:"credit" } : undefined);
  const user = userEvent.setup();
  if (direct) showSharingLink();
  else show();
  await user.click(await screen.findByRole("button", { name: "Manage sharing" }));
  await user.click(await screen.findByRole("button", { name: /NyxBot/ }));
  const stop = await screen.findByRole("button", { name: "Stop sharing" });
  expect(screen.queryByRole("button", { name: /^(Share|Save|Share my agent)$/ })).toBeNull();
  await user.click(stop);
  await user.click(screen.getByRole("button", { name: "Stop sharing" }));
  await waitFor(() => expect(state.writes).toEqual([["DELETE", null]]));
});

it.each(["team", "work"] as const)("shows a stop on the %s map and keeps navigation available", async mode => {
  role = "owner";
  location.map = mode;
  location.tree = true;
  mapResponses(view => {
    if (view === "workspace") return { ...place, stopped };
    if (view === "team") return { ...mapTeam, departments: [] };
    if (view === "work_tree") return { as_of: position, partial: false, left_out: 0, root_id: item,
      agents: [], outside: [], items: [{ ...entry, root_id: item, holds: ["stopped"], asks: [], handoffs: 0 }] };
  });
  show();
  expect(await screen.findByText(stopMessage)).toBeVisible();
  expect(screen.getByText(stopped.reason)).toBeVisible();
  expect(screen.getByRole("navigation", { name: "Map view" })).toBeVisible();
  if (mode === "work") expect(await screen.findByText(/Workspace stopped/)).toBeVisible();
  else expect(await screen.findByText("Atlas")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Create department" })).toBeNull();
  expect(document.body.textContent).not.toMatch(/Guild/i);
});

const fullHour = { work: "start", reason: "hour", limit: 120, resumes_at: "2026-12-25T14:20:00Z" };

it("shows the owner's rolling wait on work and the agent card and clears it on a local stream hint", async () => {
  let paused = true;
  mapResponses(view => {
    const local_wait = paused ? fullHour : undefined;
    if (view === "work") return { items: [{ ...entry, assignee: editor, local_wait }], as_of: position };
    if (view === "agents") return { items: [{ ...agent, local_wait }] };
  });
  show();
  await waitFor(() => expect(screen.getAllByText(/started work 120 times in the last hour.*The agent can continue around/)).toHaveLength(2));
  paused = false;
  act(() => event("capacity"));
  await waitFor(() => expect(screen.queryByText(/started work 120 times/)).toBeNull());
  expect(seen.filter(s => s.includes("/events?"))).toHaveLength(1);
  expect(seen.filter(s => s.includes("view=mine"))).toHaveLength(1);
});

it("shows the shared explanation without counts, and separates a question wait", async () => {
  location.item = item;
  planning = { local_wait: { work: "start", reason: "owner_limit" } };
  mapResponses(view => view === "questions" ? { items: [{
    id: "ask_00000000000000000000000000", state: "open", from: person, to: editor,
    body: { kind: "question", text: "Any changes?" }, local_wait: { work: "question", reason: "busy" },
  }] } : undefined);
  show();
  expect(await screen.findByText(/has reached its owner’s start limit/)).toBeVisible();
  expect(await screen.findByText(/busy with another question/)).toBeVisible();
  expect(screen.queryByText(/120 times|The agent can continue around/)).toBeNull();
});

it.each(["team", "work"] as const)("explains a local wait on the %s map", async mode => {
  location.map = mode;
  location.tree = mode === "team" || undefined;
  if (mode === "work") location.item = item;
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, agents: [{ ...chief, local_wait: fullHour }, mapAgent, mapLead] };
    if (view === "work_tree") return { as_of: position, partial: false, left_out: 0, root_id: item,
      agents: [mapAgent], outside: [], items: [{ ...entry, local_wait: fullHour, asks: [], handoffs: 0 }] };
  });
  show();
  expect(await screen.findByText(/started work 120 times.*The agent can continue around/)).toBeVisible();
});

it("shows the current question wait only once in activity", async () => {
  activityPage(v => v === "activity" ? Response.json({ items: [next, position].map(p => ({
    position: p, time: "2026-12-24T00:00:00Z", kind: "asked", actor: person, target: editor,
    item: { ...entry, root_id: item }, local_wait: { ...fullHour, work: "question", limit: 240 },
  })) }) : undefined);
  expect(await screen.findByText(/started answering 240 questions.*The agent can continue around/)).toBeVisible();
});

it("shows a wait in activity before an event is visible on this page", async () => {
  activityPage(v => v === "work" ? Response.json({ items: [{ ...entry, local_wait: fullHour }], as_of: position })
    : v === "activity" ? Response.json({ items: [] }) : undefined);
  expect(await screen.findByText(/started work 120 times/)).toBeVisible();
  expect(screen.queryByText("No matching events.")).toBeNull();
});

it("gives an administrator stop precedence over a wait estimate", async () => {
  mapResponses(v => v === "work" ? { items: [{ ...entry, local_wait: fullHour }], as_of: position }
    : v === "workspace" ? { ...place, stopped } : undefined);
  show();
  expect(await screen.findByText(stopMessage)).toBeVisible();
  expect(screen.queryByText(/The agent can continue around/)).toBeNull();
});

it.each([
  ["start", 48, "started work 48 times on this goal in the last 24 hours."],
  ["question", 64, "started answering 64 questions on this goal in the last 24 hours."],
] as const)("shows the owner when this goal can continue after the daily %s limit", async (work, limit, text) => {
  location.item = item;
  planning = { local_wait: { ...fullHour, work, reason: "root", limit } };
  show();
  expect(await screen.findByText(new RegExp(text + " The agent can continue around"))).toBeVisible();
});

function computerPage(configured = true, heca = false) {
  login("first", true, true);
  const user = useAuthStore.getState().user!;
  useAuthStore.setState({ user: { ...user, capabilities: { ...user.capabilities!, enabled_features: [
    "assistant:workspaces", "assistant:nyxagent-engine", "assistant:workspace-setup",
  ] } } });
  const previous = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.endpoint.endsWith("/proposals/pending")) return Response.json({ proposals: [] });
    if (args.init.method === "POST") {
      const sent = JSON.parse(String(args.init.body));
      expect(sent.workspace).toBe(sent.action.proposal ? undefined : workspace);
      actions.push(sent.action);
      if (["link_agent_key", "remove_agent_key"].includes(sent.action.kind)) return Response.json({ ok: true });
      return Response.json({ workspace, id: agent.id });
    }
    return previous(args);
  };
  mapResponses((view, params) => {
    if (view === "workspace") return { ...place, spend_unit: "credit", computer_runtimes: configured ? [agent.runtime_id] : undefined };
    if (view === "agents") return { items: [
      { ...agent, owner: person }, { ...pixel, owner: { type: "member", id: member.slice(0, -1) + "2" } },
    ] };
    if (view !== "computer") return;
    if (!params.get("agent")) return { keys: [{ id: "12345678-1234-4321-8765-123456789abc", name: "Heca desktop" }] };
    expect(params.get("agent")).toBe(agent.id);
    return heca ? { id: agent.id, heca: true } : {
      id: agent.id, name: agent.name, last_seen_at: actions.length ? "2026-12-25T00:00:00Z" : null,
      claude: { read: "claude-read", edit: "claude-edit" }, codex: { read: "codex-read", edit: "codex-edit" },
    };
  });
}

it("links a key before a separate removal and hides the controls for other owners", async () => {
  const user = userEvent.setup();
  computerPage(false);
  const old = { id: crypto.randomUUID(), name: "Old" };
  const next = { id: crypto.randomUUID(), name: "New", allowed: true };
  const denied = { id: crypto.randomUUID(), name: "Limited", allowed: false };
  mapResponses(view => {
    if (view === "workspace") return { ...place, key_runtimes: [agent.runtime_id] };
    if (view === "agent_keys") return { agent: agent.id, configured: true,
      linked: actions.length > 1 ? [next] : actions.length ? [old, next] : [old],
      available: actions.length ? [denied] : [next, denied] };
  });
  show();
  await user.click(await screen.findByRole("button", { name: /NyxID keys.*Editor/ }));
  expect(screen.queryByRole("button", { name: /NyxID keys.*Pixel/ })).toBeNull();
  const dialog = within(screen.getByRole("dialog"));
  expect(await dialog.findByRole("option", { name: /Limited.*No workspace service access/ })).toBeDisabled();
  await user.selectOptions(dialog.getByLabelText("Replace key"), next.id);
  await user.click(dialog.getByRole("button", { name: "Link key" }));
  expect(await dialog.findByRole("button", { name: /Remove key.*New/ })).toBeVisible();
  expect(actions).toEqual([{ kind: "link_agent_key", agent: agent.id, key_id: next.id }]);
  await user.click(dialog.getByRole("button", { name: /Remove key.*Old/ }));
  expect(actions).toHaveLength(1);
  await user.click(dialog.getByRole("button", { name: "Confirm removal" }));
  await waitFor(() => expect(dialog.queryByText(/Old ·/)).toBeNull());
  expect(actions[1]).toEqual({ kind: "remove_agent_key", agent: agent.id, key_id: old.id });
});

it("labels personal computers by owner and uses last contact, even with a healthy connection", async () => {
  computerPage();
  const other = member.slice(0, -1) + "2";
  const remote = pixel.runtime_id.slice(0, -1) + "4";
  mapResponses(view => {
    if (view === "members") return { items: [{ id: other, display_name: "Alex", active: true }] };
    if (view === "connections") return { items: [
      { runtime_id: agent.runtime_id, delivery_state: "healthy" },
      { runtime_id: remote, delivery_state: "healthy", computer: true },
    ] };
    if (view === "agents") return { items: [
      { ...agent, owner: person },
      { ...pixel, runtime_id: remote, owner: { type: "member", id: other }, last_seen_at: new Date().toISOString() },
    ] };
  });
  const u = userEvent.setup();
  show();
  expect(await screen.findByText(/Active · Not connected yet/)).toBeVisible();
  expect(await screen.findByText(/Active · Last seen a moment ago/)).toBeVisible();
  expect(screen.queryByText(/Active · Connected/)).toBeNull();
  await u.click(await screen.findByRole("button", { name: "Create work" }));
  expect(screen.getByRole("option", { name: "Editor · Your computer" })).toBeVisible();
  expect(screen.getByRole("option", { name: "Pixel · Alex’s computer" })).toBeVisible();
});

it("shows settings only for my agent, opens read only and copies the selected file without polling", async () => {
  const u = userEvent.setup();
  computerPage();
  show();
  expect(await screen.findByText(/Ask a workspace owner or administrator to connect/)).toBeVisible();
  expect(screen.queryByText("Add an agent from your computer")).toBeNull();
  await u.click(await screen.findByRole("button", { name: /Connect your computer.*Editor/ }));
  const dialog = within(screen.getByRole("dialog"));
  expect(await dialog.findByText("Not connected yet")).toBeVisible();
  expect(dialog.getByLabelText("guild-runner.toml")).toHaveTextContent("claude-read");
  expect(dialog.getByText(/Use owner for only you/)).toHaveTextContent(/department members and people who own an agent in the same department/);
  expect(dialog.getByText(/name, description and offered_by/)).toHaveTextContent(/restart/i);
  expect(dialog.getByRole("link", { name: "Get the runner" })).toHaveAttribute("href", expect.stringContaining("docs/runner.md#get-the-runner"));
  expect(dialog.queryByRole("option", { name: "Full access" })).toBeNull();
  await u.selectOptions(dialog.getByRole("combobox", { name: "Coding tool" }), "codex");
  await u.selectOptions(dialog.getByRole("combobox", { name: "Repository access" }), "edit");
  await u.click(dialog.getByRole("button", { name: "Copy settings" }));
  expect(await navigator.clipboard.readText()).toBe("codex-edit");
  expect(dialog.getByText(/guild-runner sign-in/)).toHaveTextContent("guild-runner sign-in guild-runner --check guild-runner");
  expect(seen.filter(path => path.includes("view=computer"))).toHaveLength(1);
  await u.keyboard("{Escape}");
  expect(screen.queryByRole("button", { name: /Connect your computer.*Pixel/ })).toBeNull();
});

it("hides computer setup and addition when no runner client is configured", async () => {
  role = "owner";
  computerPage(false);
  show();
  expect(await screen.findByText("Editor")).toBeVisible();
  expect(screen.queryByText("Connect your computer")).toBeNull();
  expect(screen.queryByText("Add an agent from your computer")).toBeNull();
});

it("adds a command-line agent with only a name and opens its settings", async () => {
  role = "admin";
  computerPage();
  const u = userEvent.setup();
  show();
  await u.click(await screen.findByRole("button", { name: "Add an agent from your computer" }));
  await u.click(screen.getByText(/I use Claude Code/));
  await u.type(screen.getByLabelText("Agent name"), "Editor");
  await u.click(screen.getByRole("button", { name: "Add agent" }));
  expect(await screen.findByText(/Last seen /)).toBeVisible();
  expect(screen.getByLabelText("guild-runner.toml")).toBeVisible();
  expect(actions).toEqual([{ kind: "add_computer", name: "Editor" }]);
});

it("offers Heca keys by ID and shows no settings file to a Heca user", async () => {
  role = "owner";
  computerPage(true, true);
  const u = userEvent.setup();
  show();
  await u.click(await screen.findByRole("button", { name: "Add an agent from your computer" }));
  await u.click(screen.getByText("I use the Heca app"));
  const option = await screen.findByRole("option", { name: "Heca desktop" });
  await u.selectOptions(screen.getByRole("combobox", { name: "Heca agent key" }), option);
  await u.click(screen.getByRole("button", { name: "Add agent" }));
  expect(await screen.findByText("Heca runs this agent. Keep Heca open on that computer.")).toBeVisible();
  expect(screen.queryByLabelText("guild-runner.toml")).toBeNull();
  expect(actions).toEqual([{ kind: "add_computer", heca_key: "12345678-1234-4321-8765-123456789abc" }]);
});

it.each([["zh-CN", "连接你的电脑", "尚未连接"], ["zh-TW", "連接你的電腦", "尚未連線"]])(
  "localizes computer setup and status in %s", async (language, label, status) => {
    computerPage();
    await appI18n.changeLanguage(language);
    try {
      show();
      await userEvent.click(await screen.findByRole("button", { name: new RegExp(label) }));
      expect(await screen.findByText(status)).toBeVisible();
    } finally {
      cleanup();
      await appI18n.changeLanguage("en");
    }
  });

it.each(["add", "deny", "heca"])("confirms a private computer proposal in chat with the owner's choice (%s)", async choice => {
  computerPage(true, choice === "heca");
  const decide = vi.fn();
  mapResponses((view, params) => view === "computer" && params.get("proposal") === "request"
    ? { workspace, name: "Team North", conversation: "private",
      ...(choice === "heca" ? { heca: true } : { add: "Desk" }) } : undefined);
  render(<QueryClientProvider client={client}>
    <NyxAgentAcknowledgementCard deciding={false} onDecision={decide} acknowledgement={{
      id: "request", kind: "action", status: "pending", summary: "Add an agent from your computer",
      decider: "user", decided_by: null, reason: null, service_slug: null, service_name: null,
      tool_name: "nyxid__workspace_add_computer", created_at: "2026-12-26T00:00:00Z", decided_at: null,
      expires_at: "2099-12-26T00:00:00Z",
    }} />
  </QueryClientProvider>);
  expect(await screen.findByText("Team North")).toBeVisible();
  expect(actions).toEqual([]);
  if (choice === "deny") {
    await userEvent.click(screen.getByRole("button", { name: "Deny" }));
    expect(decide).toHaveBeenCalledWith("deny");
    expect(actions).toEqual([]);
    return;
  }
  if (choice === "heca") {
    const key = await screen.findByRole("option", { name: "Heca desktop" });
    await userEvent.selectOptions(screen.getByRole("combobox", { name: "Heca agent key" }), key);
  } else {
    expect(screen.getByText("Desk")).toBeVisible();
  }
  await userEvent.click(screen.getByRole("button", { name: "Add agent" }));
  if (choice === "heca") {
    expect(await screen.findByText("Heca runs this agent. Keep Heca open on that computer.")).toBeVisible();
  } else {
    expect(await screen.findByLabelText("guild-runner.toml")).toBeVisible();
  }
  expect(decide).not.toHaveBeenCalled();
  expect(actions).toEqual([{ kind: "add_computer", proposal: "request",
    ...(choice === "heca" ? { heca_key: "12345678-1234-4321-8765-123456789abc" } : {}) }]);
});

it("searches every state by title words or key and resets the cursor when cleared", async () => {
  const u = userEvent.setup();
  const calls: string[][] = [];
  mapResponses((view, params) => {
    if (view !== "work" || !params.has("q")) return;
    calls.push([params.get("q")!, params.get("cursor") ?? ""]);
    return params.has("cursor") ? { items: [{ ...entry, key: "FIX-32", title: "Old issue", status: "canceled" }] }
      : { items: [], next_cursor: "older" };
  });
  show();
  const input = await screen.findByRole("searchbox", { name: "Search by title or key" });
  await u.type(input, "  FIX-32{Enter}");
  await u.click(await screen.findByRole("button", { name: "Load more" }));
  expect(await screen.findByText("Old issue")).toBeVisible();
  expect(screen.getByRole("heading", { name: /Canceled/ })).toBeVisible();
  await u.click(screen.getByRole("button", { name: "Clear search" }));
  expect(await screen.findByText("Prepare notes")).toBeVisible();
  expect(calls).toEqual([["FIX-32", ""], ["FIX-32", "older"]]);
});

for (const view of ["list", "item"]) {
  it.each(["work", "review", "check", "decide"])(`keeps the offline status without reassignment for a named %s step on the ${view}`, async kind => {
    role = "admin";
    if (view === "item") location.item = item;
    planning = { assignee: editor, step: { run_item_id: boardWork(1).id, kind, number: 1, name: "Step" } };
    mapResponses(name => {
      if (name === "agents") return { items: [{ ...agent, may_start: { allowed: false, obstacles: ["offline"] } }] };
      if (name === "work") return { items: [{ ...entry, ...planning }], as_of: position };
    });
    show();
    await screen.findByText(view === "item" ? "Goal" : entry.title);
    await waitFor(() => expect(client.isFetching()).toBe(0));
    expect(screen.getAllByText("Offline").length).toBeGreaterThan(0);
    expect(screen.queryAllByRole("button", { name: "Reassign work" })).toHaveLength(0);
    expect(screen.queryAllByText(/department lead or coordinator/)).toHaveLength(0);
  });
}

it("labels an offline computer on the list and offers reassignment beside its queued work", async () => {
  role = "owner";
  computerPage();
  mapResponses(view => {
    if (view === "agents") return { items: [
      { ...agent, owner: person, last_seen_at: new Date(Date.now() - 86400000).toISOString(), may_start: { allowed: true, obstacles: ["offline"] } },
      pixel,
    ] };
    if (view === "work") return { items: [{ ...entry, assignee: editor }] };
  });
  show();
  await waitFor(() => expect(screen.getAllByText(/Offline · Last seen 1 day ago/)).toHaveLength(2));
  expect(screen.queryByText(/Active · Last seen/)).toBeNull();
  expect(screen.getByText(/after about an hour/)).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Reassign work" }));
  expect(await screen.findByRole("dialog", { name: "Reassign work" })).toBeVisible();
  expect(actions).toEqual([]);
});

it.each(["detail", "map"])("qualifies the item and parts separately in the %s", async view => {
  location.item = item;
  planning = { cost: {
    item: { status: "unknown", spend_micros: "0", runs_of_unknown_cost: "2" },
    parts: { status: "incomplete", spend_micros: "257000" },
  } };
  if (view === "map") {
    location.map = "work";
    mapResponses(v => v === "work_tree" ? { as_of: position, partial: false, left_out: 0, root_id: item,
      agents: [], outside: [], items: [{ ...entry, asks: [], handoffs: 0 }] } : undefined);
  }
  show();
  const own = await screen.findByText("2 runs used no NyxID credits");
  expect(own.closest("div")).toHaveTextContent(/^This item\s*0 credits/);
  const parts = screen.getByText("Some runs may not be counted");
  expect(parts.closest("div")).toHaveTextContent(/^Its parts\s*0\.257 credits/);
  expect(own).toHaveClass("text-muted-foreground");
  expect(parts).toHaveClass("text-muted-foreground");
  expect(screen.getByText(/Agents that run on their own AI plan/)).toBeVisible();
  expect(screen.queryByText(/total may be higher/)).toBeNull();
});

it("keeps a partial credit amount from an older replica qualified and hides private parts", async () => {
  location.item = item;
  planning = { cost: { item: { status: "incomplete", spend_micros: "257000" },
    parts: { status: "hidden", runs_of_unknown_cost: "3" } } };
  show();
  expect((await screen.findByText("Some runs may not be counted")).closest("div")).toHaveTextContent(/^This item\s*0\.257 credits/);
  expect(screen.getByText("Its parts").closest("div")).toHaveTextContent(/Not visible to you$/);
  expect(screen.queryByText("3 runs used no NyxID credits")).toBeNull();
});

it("retries the selected item cost when the Map tree succeeded", async () => {
  location.item = item;
  location.map = "work";
  let reads = 0;
  mapResponses(v => {
    if (v === "work_tree") return { as_of: position, partial: false, left_out: 0, root_id: item,
      agents: [], outside: [], items: [{ ...entry, asks: [], handoffs: 0 }] };
    if (v === "item") return ++reads === 1 ? Response.json({ detail: "private" }, { status: 500 })
      : { ...entry, cost: { item: { status: "incomplete", spend_micros: "257000", runs_of_unknown_cost: "1" } } };
  });
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Retry" }));
  expect(await screen.findByText("1 run used no NyxID credits")).toBeVisible();
  expect(reads).toBe(2);
});

it("separates the cost of the item from incomplete parts without displaying a false zero", async () => {
  location.item = item;
  planning = { cost: { item: { status: "reported", spend_micros: "1" }, parts: { status: "unknown" } } };
  show();
  expect(await screen.findByText(/0\.000001 credits/)).toBeVisible();
  expect(screen.getByText("Its parts").closest("div")).toHaveTextContent(/Unknown$/);
});

it("directs a failed copy to Create work when the original reviewer is unavailable", async () => {
  location.item = item;
  status = "completed";
  planning = { revision: 12, reviewer: lead };
  response = 400;
  refusal = "copy_reviewer_unavailable";
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Use as new work" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.selectOptions(await dialog.findByRole("combobox"), agent.id);
  await user.click(dialog.getByRole("button", { name: "Create work" }));
  expect(await dialog.findByRole("alert")).toHaveTextContent(
    "The original reviewer is unavailable. Start a new item from the workspace page instead.",
  );
});

it.each(["canceled", "completed", "rejected", "failed"])("offers %s work as a new item, with a fresh assignee", async state => {
  location.item = item;
  status = state;
  const mock = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = request => request.endpoint.includes("view=agents")
    ? Response.json({ items: [{ ...agent, supports_expected_values: true }, pixel] }) : mock(request);
  planning = { revision: 12, parent_id: item, due_at: "2020-01-01T00:00:00Z", parent_open: false, assignee: editor,
    acceptance_criteria: ["Keep the notes"], expected_values: [{ name: "count", type: "number", required: true }] };
  const u = userEvent.setup();
  show();
  await u.click(await screen.findByRole("button", { name: "Use as new work" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(await dialog.findByText(entry.goal)).toBeVisible();
  expect(dialog.getByText("Keep the notes")).toBeVisible();
  expect(dialog.getByText(/count/)).toBeVisible();
  expect(dialog.queryByRole("option", { name: /Pixel/ })).toBeNull();
  expect(dialog.getByLabelText(/New due date/)).toHaveValue("");
  const button = dialog.getByRole("button", { name: "Create work" });
  expect(button).toBeDisabled();
  await u.selectOptions(dialog.getByRole("combobox"), agent.id);
  const date = dialog.getByLabelText(/New due date/);
  if (state === "completed") {
    await u.type(date, "2021-02-03T12:00");
    await u.click(button);
    expect(await dialog.findByText("Choose a future date or leave it blank.")).toBeVisible();
    expect(actions).toEqual([]);
    await u.clear(date);
  }
  await u.click(button);
  await waitFor(() => expect(actions).toEqual([{ kind: "copy", item, revision: 12, assignee: agent.id }]));
});

it("shows what archive ends before an owner confirms, with no action for an administrator", async () => {
  const u = userEvent.setup();
  for (role of ["admin", "owner"]) {
    show();
    await u.click(await screen.findByRole("button", { name: "Workspace settings" }));
    const dialog = within(screen.getByRole("dialog"));
    if (role === "admin") {
      expect(dialog.queryByText("Archive workspace")).toBeNull();
      cleanup();
      continue;
    }
    await u.click(dialog.getByRole("button", { name:"Archive workspace" }));
    expect(await screen.findByText(/Open invitations end/)).toBeVisible();
    expect(screen.getByText(/Running and queued work/)).toBeVisible();
    expect(actions).toEqual([]);
    await u.click(screen.getByRole("button",{name:"Confirm archive"}));
    await waitFor(() => expect(actions[0]).toMatchObject({kind:"archive"}));
  }
});

it("shows the source key as a link without including the original work", async () => {
  location.item = item;
  const original = item.slice(0, -1) + "2";
  planning = { started_from: { id: original, key: "PR-12" } };
  show();
  expect(await screen.findByRole("link", { name: "Started from PR-12" })).toBeVisible();
});

it("explains the active workspace limit on restore", async () => {
  role = "owner";
  response = 409;
  refusal = "limit_workspaces_per_owner";
  const mock = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = request => request.endpoint.includes("view=workspace")
    ? Response.json({ ...place, state: "archived" }) : mock(request);
  const u = userEvent.setup();
  show();
  await u.click(await screen.findByRole("button", { name: "Restore workspace" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(/Send new invitations/)).toBeVisible();
  await u.click(dialog.getByRole("button", { name: "Restore workspace" }));
  expect(await dialog.findByText(/Archive one first/)).toBeVisible();
  expect(actions).toEqual([{ kind: "restore", revision: 5 }]);
});

it("loads the current revision for the selected archived workspace only", async () => {
  delete location.workspace;
  const row = { ...place, state: "archived", role: "owner", entered: true };
  let reads = 0;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (init.method === "POST") {
      actions.push(JSON.parse(String(init.body)).action);
      return Response.json({ ok: true });
    }
    if (endpoint.includes("view=mine")) return Response.json({
      workspaces: [row, { ...row, id: workspace.slice(0, -1) + "2", role: "admin" }],
      organizations: {}, can_create_for: [],
    });
    reads++;
    return Response.json({ ...row, revision: 27 });
  };
  const u = userEvent.setup();
  show();
  await u.click(await screen.findByText("Archived (2)"));
  expect(reads).toBe(0);
  await u.click(screen.getByRole("button", { name: "Restore workspace" }));
  const dialog = within(screen.getByRole("dialog"));
  const submit = await dialog.findByRole("button", { name: "Restore workspace" });
  expect(reads).toBe(1);
  await u.click(submit);
  await waitFor(() => expect(actions).toEqual([{ kind: "restore", revision: 27 }]));
});

it("keeps empty detail pages open until the last cursor", async () => {
  location.item = item;
  const sections = [
    ["comments", "Comments", "No comments yet."],
    ["runs", "Runs", "No runs yet."],
    ["questions", "Questions and reviews", "No questions yet."],
    ["parts", "Plan parts", "No plan parts yet."],
  ] as const;
  mapResponses((view, params) => {
    if (!sections.some(([kind]) => kind === view)) return;
    return params.has("cursor") ? { items: [] } : { items: [], next_cursor: "next" };
  });
  show();
  for (const [, name, empty] of sections) {
    const section = within((await screen.findByRole("heading", { name })).closest("section")!);
    const more = await section.findByRole("button", { name: "Load more" });
    expect(section.queryByText(empty)).toBeNull();
    await userEvent.click(more);
    expect(await section.findByText(empty)).toBeVisible();
  }
});

it("reads a workspace total beyond an empty usage page", async () => {
  activityPage((v, params) => {
    if (v !== "usage" || params.get("by") !== "workspace") return;
    const more = params.get("cursor") !== "total";
    return Response.json({ items: more ? [] : [{ id: workspace, name: place.name, spend_micros: "37", runs: "1", runs_of_unknown_cost: "0" }],
      counted_since: "2020-01-01T00:00:00Z", next_cursor: more ? "total" : null });
  });
  await userEvent.click(await screen.findByRole("button", { name: "Load more · Workspace spend" }));
  expect(await screen.findByText("0.000037 credits")).toBeVisible();
});

const boardWork = (n: number, over: Record<string, unknown> = {}) => ({
  ...entry, id: "wrk_" + String(n).padStart(26, "0"), key: "PR-" + n, title: "Task " + n, revision: 1,
  updated_at: new Date(Date.now() - n * 60_000).toISOString(), ...over,
});

const daysAgo = (n: number) => new Date(Date.now() - n * 86_400_000).toISOString();

function boardResponses(rows: () => ReturnType<typeof boardWork>[], view?: (name: string, params: URLSearchParams) => unknown) {
  location.board = 1;
  departments = [department, second];
  mapResponses((name, params) => {
    const answer = view?.(name, params);
    if (answer !== undefined) return answer;
    if (name === "work") {
      const status = params.get("status");
      return { as_of: position, items: status ? rows().filter(row => row.status === status) : [] };
    }
    if (name === "team") return { ...mapTeam, coordinator: null, departments: [], agents: [
      { ...mapAgent, department_ids: [], department_count: 0, active_runs: 1,
        work: [{ id: boardWork(2).id, key: "PR-2", title: "Task 2", root_id: boardWork(1).id }] },
    ] };
  });
}

const lane = (name: string) => within(screen.getByRole("region", { name: new RegExp("^" + name) }));

async function showBoard(desktop: boolean) {
  const media = vi.spyOn(window, "matchMedia").mockImplementation(query => ({
    matches: desktop, media: query, onchange: null, addEventListener() {}, removeEventListener() {},
    addListener() {}, removeListener() {}, dispatchEvent: () => false,
  }));
  onTestFinished(() => media.mockRestore());
  show();
  await screen.findByRole("region", { name: desktop ? /^To do/ : /./ });
}

const moved = { kind: "work_item.moved", item: boardWork(1).id, from: "queued", status: "working" };
const agentUpdate = { kind: "agent.updated" };
const newComment = { kind: "comment.created", item: moved.item };
const changeFrame = (changes: object[], sequence = next) =>
  `event: changed\nid: ${JSON.stringify(changes)}\ndata: ${sequence}\n\n`;
function changed(changes: object[], sequence = next) {
  stream.enqueue(new TextEncoder().encode(changeFrame(changes, sequence)));
}
const tickWorkspace = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
function views() {
  return seen.map(url => {
    const params = new URL(url, "http://localhost").searchParams;
    return params.get("status") ?? params.get("view");
  }).sort();
}

async function liveBoard() {
  boardResponses(() => [boardWork(1)]);
  await showBoard(true);
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(screen.getByText("Live")).toBeVisible();
  vi.useFakeTimers();
  onTestFinished(() => { vi.useRealTimers(); });
  const initial = views().filter(Boolean);
  seen.length = 0;
  return initial;
}

it.each(["List", "Board", "Team", "Detail"] as const)("reads the affected views after a move on %s", async mode => {
  enableReviews();
  if (mode === "Board") {
    boardResponses(() => [boardWork(1, { id: item })]);
    await showBoard(true);
  } else {
    if (mode === "Team") {
      location.map = "team";
      mapResponses(view => view === "team" ? mapTeam : undefined);
    }
    if (mode === "Detail") location.item = item;
    show();
    await screen.findByText(mode === "Team" ? "Atlas" : mode === "Detail" ? "No comments yet." : entry.title);
  }
  await screen.findByText("Live");
  await waitFor(() => expect(client.isFetching()).toBe(0));
  vi.useFakeTimers();
  onTestFinished(() => { vi.useRealTimers(); });
  seen.length = 0;
  changed([{ ...moved, item }]);
  await tickWorkspace(11_000);
  const expected = {
    List: ["team", "waits", "work"],
    Board: ["queued", "team", "waits", "working"],
    Team: ["team", "waits", "work", "work_stats", "work_stats"],
    Detail: ["item", "runs", "team", "waits"],
  };
  expect(views()).toEqual(expected[mode]);
  expect(client.isFetching()).toBe(0);
});

it("checks the current item while Change reviewer is open and drops ineligible choices", async () => {
  location.item = item;
  role = "admin";
  planning = { revision: 7, reviewer: person };
  let allowed = true;
  mapResponses((view, params) => {
    if (view === "agents" && params.get("may_start_for") === item)
      return { items: [pixel, allowed ? agent : { ...agent, may_start: { allowed: false, obstacles: ["giver"] } }] };
  });
  show();
  const button = await screen.findByRole("button", { name: "Change reviewer" });
  const reads = () => seen.filter(url => url.includes("may_start_for=" + item));
  expect(reads()).toHaveLength(0);
  await userEvent.click(button);
  const dialog = within(screen.getByRole("dialog"));
  await dialog.findByRole("option", { name: /Editor/ });
  await userEvent.selectOptions(dialog.getByRole("combobox"), agent.id);
  expect(reads()).toHaveLength(1);
  allowed = false;
  changed([edited]);
  await waitFor(() => expect(dialog.queryByRole("option", { name: /Editor/ })).toBeNull());
  expect(dialog.getByRole("button", { name: "Change reviewer" })).toBeDisabled();
  expect(reads()).toHaveLength(2);
  await userEvent.click(dialog.getByRole("button", { name: "Back" }));
  event("gap", "0000000000000000003");
  await waitFor(() => expect(views().filter(v => v === "mine")).toHaveLength(2));
  expect(reads()).toHaveLength(2);
});

it.each([
  ["appears", "working", "waiting"],
  ["is answered elsewhere", "waiting", "working"],
  ["loses its canceled task", "waiting", "canceled"],
  ["gets a new task title", "waiting", "waiting"],
] as const)("refreshes Needs you when a permission %s without an ask event", async (_, from, status) => {
  enableReviews();
  let rows = from === "waiting" ? [oldPermission] : [];
  mapResponses(view => view === "waits" ? { items: [], needs_you: { member, partial: false, items: rows } } : undefined);
  show();
  await screen.findByRole("list", { name: "Needs you" });
  const list = () => screen.getByRole("list", { name: "Needs you" });
  const review = () => within(list()).queryByRole("link", { name: "Review" });
  expect(!!review()).toBe(rows.length > 0);
  rows = status === "waiting" ? [{ ...oldPermission, title: "Review the release" }] : [];
  changed([from === status ? { ...edited, status } : { ...moved, item, from, status }]);
  if (rows.length) {
    await waitFor(() => expect(list()).toHaveTextContent("Review the release"));
    expect(review()).toHaveAttribute("href", reviewHref);
  } else {
    await waitFor(() => expect(review()).toBeNull());
    expect(list().closest("details")).not.toHaveAttribute("open");
  }
});

it("rechecks the permission count on return to the directory within a minute", async () => {
  enableReviews();
  const defaults = client.getDefaultOptions();
  client.setDefaultOptions({ queries: { staleTime: 60_000 } });
  onTestFinished(() => client.setDefaultOptions(defaults));
  let count = 0;
  mapResponses(view => view === "mine" ? { workspaces: [{ ...place, entered: true, needs_you: count }],
    can_create_for: [], organizations: {} } : undefined);
  const page = show();
  await screen.findByText(entry.title);
  count = 1;
  changed([{ ...moved, item, from: "working", status: "waiting" }]);
  await waitFor(() => expect(views().filter(v => v === "work")).toHaveLength(2));
  delete location.workspace;
  page.rerender(<QueryClientProvider client={client}><WorkspacesPage /></QueryClientProvider>);
  expect(await screen.findByRole("link", { name: /Release team.*Needs you · 1/ })).toBeVisible();
});

it.each([["queued", "canceled"], ["waiting", "failed"]])("resumes the working goal when its last %s part becomes %s", async (from, status) => {
  const goal = boardWork(1, { status: "working" });
  const part = boardWork(2, { parent_id: goal.id, root_id: goal.id, status: from });
  let closed = false;
  boardResponses(() => [{ ...goal, waits_for_parts: !closed }, closed ? { ...part, status, revision: 2 } : part]);
  await showBoard(true);
  await lane("Waiting").findByText(goal.title);
  closed = true;
  changed([{ kind: "work_item.moved", item: part.id, from, status }]);
  expect(await lane("In progress").findByText(goal.title)).toBeVisible();
  expect(lane("Waiting").queryByText(goal.title)).toBeNull();
});

it("updates the wait on a visible part when a deeper part closes", async () => {
  location.item = item;
  let waiting = true;
  mapResponses(view => view === "parts" ? { items: [
    boardWork(1, { parent_id: item, status: "working", waits_for_parts: waiting }),
  ] } : undefined);
  show();
  await screen.findByText(/Waiting for plan parts/);
  waiting = false;
  changed([{ ...moved, item: boardWork(2).id, status: "canceled" }]);
  await waitFor(() => expect(screen.queryByText(/Waiting for plan parts/)).toBeNull());
  expect(screen.getByText("Task 1")).toBeVisible();
});

it("renames the goal in the spending breakdown when its title changes", async () => {
  let name = "First goal";
  const reads = activityPage((view, params) => view === "usage" && params.get("by") === "root" ? Response.json({
    counted_since: "2026-01-01T00:00:00Z", items: [{ name, id: item, spend_micros: "1", runs: "1", runs_of_unknown_cost: "0" }],
  }) : undefined);
  await screen.findByText(name);
  name = "Next goal";
  changed([edited]);
  expect(await screen.findByText(name)).toBeVisible();
  expect(reads("usage").filter(p => p.get("by") === "agent")).toHaveLength(1);
});

it("keeps a run's progress off Board and updates its starting and finishing columns", async () => {
  await liveBoard();
  const run = { kind: "run.changed", item: moved.item };
  changed([moved, run]);
  await tickWorkspace(1000);
  expect(views()).toEqual(["queued", "team", "waits", "working"]);
  for (let i = 0; i < 10; i++) {
    event("progress", String(i + 3).padStart(19, "0"));
    await tickWorkspace(1000);
  }
  expect(views()).toEqual(["queued", "team", "waits", "working"]);
  changed([{ ...moved, from: "working", status: "completed" }, run], "0000000000000000013");
  await tickWorkspace(11_000);
  expect(views()).toEqual(["completed", "queued", "team", "team", "waits", "waits", "working", "working"]);
});

it("drops a finished task from In progress even beyond the first Done page", async () => {
  const original = boardWork(1, { status: "working" });
  const done = { status: "completed", closed_at: daysAgo(1) };
  const recent = Array.from({ length: 30 }, (_, i) => boardWork(i + 2, done));
  let finished = false;
  boardResponses(() => finished ? [] : [original], (view, params) => {
    if (view !== "work") return;
    if (!params.has("status")) return { items: [original], as_of: position };
    if (params.get("status") === "completed") return params.has("cursor")
      ? { items: [boardWork(1, { ...done, revision: 2 })] }
      : { items: recent, next_cursor: finished ? "older" : null };
  });
  await showBoard(true);
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(lane("In progress").getByText("Task 1")).toBeVisible();
  finished = true;
  changed([{ ...moved, from: "working", status: "completed" }]);
  await waitFor(() => expect(lane("In progress").queryByText("Task 1")).toBeNull());
  await userEvent.click(lane("Done").getByRole("button", { name: "Load more" }));
  await userEvent.click(lane("Done").getByRole("button", { name: "Load more" }));
  expect(await lane("Done").findByText("Task 1")).toBeVisible();
});

it("shows a new limit hold on queued work without an item change", async () => {
  let holds: string[] = [];
  boardResponses(() => [boardWork(1, { holds })]);
  await showBoard(true);
  await lane("To do").findByText("Task 1");
  holds = ["limit"];
  changed([{ kind: "limit.reached" }]);
  expect(await lane("To do").findByText(/Limit reached/)).toBeVisible();
});

it("removes Start again when the parent goal closes", async () => {
  location.item = item;
  status = "failed";
  planning = { originator: member, parent_id: moved.item, parent_open: true };
  show();
  const restart = await screen.findByRole("button", { name: "Start again" });
  planning = { ...planning, parent_open: false };
  changed([{ ...moved, from: "working", status: "completed" }]);
  await waitFor(() => expect(restart).not.toBeInTheDocument());
});

it("removes planning controls when the department changes lead", async () => {
  location.item = item;
  planning = { department_id: department.id, leader: person };
  show();
  const assign = await screen.findByRole("button", { name: "Assign work" });
  planning = { ...planning, leader: lead };
  changed([{ kind: "department.updated" }]);
  await waitFor(() => expect(assign).not.toBeInTheDocument());
});

const edited = { kind: "work_item.updated", item, status: "queued" };

it("updates a renamed active task on the Team map", async () => {
  location.map = "team";
  let title = "Old title";
  mapResponses(view => view === "team" ? { ...mapTeam, agents: [chief, mapLead,
    { ...mapAgent, work: [{ ...entry, title, root_id: item }] }] } : undefined);
  show();
  await screen.findAllByText(title);
  title = "Revised title";
  changed([{ ...edited, status: "working" }]);
  await screen.findAllByText(title);
  expect(screen.queryByText("Old title")).toBeNull();
});

it("checks eligibility for the changed item only while Assign to is open", async () => {
  location.item = item;
  planning = { originator: member };
  let eligible = true;
  mapResponses((view, params) => {
    if (view === "agents" && params.get("may_start_for") === item)
      return { items: [pixel, eligible ? agent : { ...agent, may_start: { allowed: false, obstacles: ["reviewer"] } }] };
  });
  show();
  const assign = await screen.findByRole("button", { name: "Assign work" });
  await waitFor(() => expect(client.isFetching()).toBe(0));
  seen.length = 0;
  changed([edited]);
  await waitFor(() => expect(views()).toContain("item"));
  expect(views()).not.toContain("agents");
  await userEvent.click(assign);
  const options = within(screen.getByLabelText("Assign to"));
  await options.findByRole("option", { name: /Editor/ });
  await waitFor(() => expect(client.isFetching()).toBe(0));
  seen.length = 0;
  vi.useFakeTimers();
  onTestFinished(() => { vi.useRealTimers(); });
  changed([moved], "0000000000000000003");
  await tickWorkspace(2500);
  expect(views()).not.toContain("agents");
  eligible = false;
  changed([edited], "0000000000000000004");
  await tickWorkspace(2500);
  expect(views().filter(v => v === "agents")).toHaveLength(1);
  expect(options.queryByRole("option", { name: /Editor/ })).toBeNull();
  expect(options.getByRole("option", { name: /Pixel/ })).toBeVisible();
  eligible = true;
  changed([{ ...moved, item }], "0000000000000000005");
  await tickWorkspace(2500);
  expect(options.getByRole("option", { name: /Editor/ })).toBeVisible();
});

it("keeps the changed position readable by a page that ignores hints", () => {
  const [frame] = new CmaSseDecoder().push(changeFrame([moved]));
  expect(frame?.event).toBe("changed");
  expect(streamPosition.parse(frame?.data)).toBe(next);
});

it.each([
  ["a status change", moved, 1, ["queued", "team", "waits", "working"]],
  ["successive changes", moved, 20, ["queued", "team", "waits", "working", "queued", "team", "waits", "working"]],
] as const)("refreshes only the board lists concerned by %s", async (_, hint, count, expected) => {
  await liveBoard();
  for (let i = 0; i < count; i++) {
    changed([hint], String(i + 2).padStart(19, "0"));
    await tickWorkspace(50);
  }
  await tickWorkspace(11_000);
  expect(views()).toEqual([...expected].sort());
});

it.each([
  ["an agent change", agentUpdate],
  ["a comment", newComment],
  ["a role change", { kind: "role.updated" }],
] as const)("refreshes the whole board for %s", async (_, hint) => {
  const initial = await liveBoard();
  changed([hint]);
  await tickWorkspace(300);
  expect(views()).toEqual(initial);
});

it.each(["unrecognized", "missing", "incomplete"])("refreshes the whole board for %s hints", async mode => {
  const initial = await liveBoard();
  if (mode === "missing") event("changed", next);
  else changed([moved, mode === "unrecognized" ? { kind: "future" } : { ...moved, from: undefined }]);
  await tickWorkspace(300);
  expect(views()).toEqual(initial);
});

it("joins changes by view and lets a gap supersede pending work immediately", async () => {
  const initial = await liveBoard();
  changed([moved]);
  await tickWorkspace(300);
  const recent = ["queued", "team", "waits", "working"];
  expect(views()).toEqual(recent);
  seen.length = 0;
  changed([moved, agentUpdate]);
  await tickWorkspace(300);
  expect(views()).toEqual(initial.filter(view => view && !recent.includes(view)));
  seen.length = 0;
  event("gap", next);
  await tickWorkspace(5);
  expect(views()).toEqual(initial);
  await tickWorkspace(3000);
  expect(views()).toEqual(initial);
});

it("pauses pending board refreshes while hidden and catches up once on return", async () => {
  const initial = await liveBoard();
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
  onTestFinished(() => hidden.mockRestore());
  changed([moved]);
  await tickWorkspace(50);
  hidden.mockReturnValue(true);
  document.dispatchEvent(new Event("visibilitychange"));
  event("gap", next);
  changed([agentUpdate]);
  await tickWorkspace(12_000);
  expect(seen).toEqual([]);
  hidden.mockReturnValue(false);
  document.dispatchEvent(new Event("visibilitychange"));
  await tickWorkspace(3000);
  expect(views()).toEqual(initial);
});

it("refreshes an open discussion and the other views for a comment", async () => {
  location.item = item;
  show();
  await screen.findByText("No comments yet.");
  await waitFor(() => expect(client.isFetching()).toBe(0));
  vi.useFakeTimers();
  onTestFinished(() => { vi.useRealTimers(); });
  const initial = views().filter(Boolean);
  seen.length = 0;
  changed([newComment]);
  await tickWorkspace(300);
  expect(views()).toEqual(initial);
  expect(views()).toContain("comments");
});

it("checks a changed part again after its first page arrives", async () => {
  location.item = item;
  const request = globalThis.__nyxidAssistantHttpMock!;
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  let reads = 0;
  globalThis.__nyxidAssistantHttpMock = async args => {
    if (!args.endpoint.includes("view=parts")) return request(args);
    if (++reads === 1) await pending;
    return Response.json({ items: [boardWork(1, { title: reads === 1 ? "Old part" : "Updated part" })] });
  };
  show();
  await waitFor(() => expect(reads).toBe(1));
  changed([moved]);
  await waitFor(() => expect(views().filter(v => v === "item")).toHaveLength(2));
  release();
  expect(await screen.findByText("Updated part")).toBeVisible();
  expect(reads).toBe(2);
});

it("catches up on returning to List during a work read", async () => {
  boardResponses(() => [boardWork(1)]);
  const page = show();
  await screen.findByText("Task 1");
  await waitFor(() => expect(client.isFetching()).toBe(0));
  const request = globalThis.__nyxidAssistantHttpMock!;
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  let reads = 0;
  globalThis.__nyxidAssistantHttpMock = async args => {
    const params = new URL(args.endpoint, "http://localhost").searchParams;
    if (params.get("view") !== "work" || params.has("status")) return request(args);
    if (++reads === 1) await pending;
    return Response.json({ items: [boardWork(1, { title: reads === 1 ? "Old title" : "New title" })] });
  };
  vi.useFakeTimers();
  onTestFinished(() => { vi.useRealTimers(); });
  event("gap", next);
  await tickWorkspace(50);
  expect(reads).toBe(1);
  changed([moved], "0000000000000000003");
  await tickWorkspace(250);
  delete location.board;
  page.rerender(<QueryClientProvider client={client}><WorkspacesPage /></QueryClientProvider>);
  release();
  await tickWorkspace(2500);
  expect(reads).toBe(2);
  expect(screen.getByText("New title")).toBeVisible();
});

it("shows a moved task in its new column and reads List on return", async () => {
  let row = boardWork(1);
  boardResponses(() => [row], (view, params) => {
    if (view === "work" && !params.has("status")) return { items: [row], as_of: position };
  });
  const page = show();
  await screen.findByRole("link", { name: "Task 1" });
  await waitFor(() => expect(client.isFetching()).toBe(0));
  row = boardWork(1, { revision: 2, status: "working", title: "In editing" });
  changed([moved]);
  await screen.findByRole("link", { name: "In editing" });
  expect(screen.queryByText("Task 1")).toBeNull();
  delete location.board;
  page.rerender(<QueryClientProvider client={client}><WorkspacesPage /></QueryClientProvider>);
  await screen.findByText("In editing");
  expect(views().filter(v => v === "work")).toHaveLength(2);
});

it("keeps a task visible through a retry at the requested time", async () => {
  await liveBoard();
  let tries = 0;
  mapResponses((view, params) => {
    if (view !== "work" || params.get("status") !== "queued") return;
    if (++tries === 1) return Response.json({}, { status: 503, headers: { "Retry-After": "2" } });
    return { as_of: next, items: [boardWork(1, { title: "Ready" })] };
  });
  changed([{ kind: "work_item.updated", item: moved.item, status: "queued" }]);
  await tickWorkspace(2100);
  expect(tries).toBe(1);
  expect(screen.getByText("Task 1")).toBeVisible();
  expect(screen.queryByRole("alert")).toBeNull();
  await tickWorkspace(200);
  expect(tries).toBe(2);
  expect(screen.getByText("Ready")).toBeVisible();
});

it("includes the final change while a previous refresh is still running", async () => {
  await liveBoard();
  let release!: () => void;
  const hold = new Promise<void>(resolve => { release = resolve; });
  const request = globalThis.__nyxidAssistantHttpMock!;
  let calls = 0;
  globalThis.__nyxidAssistantHttpMock = async args => {
    if (args.endpoint.includes("status=working") && ++calls === 1) await hold;
    return request(args);
  };
  changed([moved]);
  await tickWorkspace(300);
  changed([moved]);
  await tickWorkspace(2200);
  expect(calls).toBe(1);
  expect(views()).toEqual(["queued", "queued", "team", "team", "waits", "waits"]);
  release();
  await tickWorkspace(50);
  expect(calls).toBe(2);
  expect(views()).toEqual(["queued", "queued", "team", "team", "waits", "waits", "working", "working"]);
});

it("shares the team read between the board and chat links", async () => {
  login("first", true, true);
  await liveBoard();
  expect(client.getQueryCache().findAll({ predicate: q => q.queryKey[4] === "team" })).toHaveLength(1);
  changed([agentUpdate]);
  await tickWorkspace(300);
  expect(views().filter(view => view === "team")).toHaveLength(1);
});

it("sends a write immediately and only once while reads are waiting", async () => {
  const dialog = await openEdit();
  fireEvent.change(dialog.getByLabelText("Goal"), { target: { value: "Publish" } });
  await waitFor(() => expect(client.isFetching()).toBe(0));
  const request = globalThis.__nyxidAssistantHttpMock!;
  const pending: (() => void)[] = [];
  response = 503;
  globalThis.__nyxidAssistantHttpMock = async args => {
    if (args.init.method === "GET") await new Promise<void>(resolve => pending.push(resolve));
    return request(args);
  };
  vi.useFakeTimers();
  onTestFinished(() => { vi.useRealTimers(); });
  try {
    event("gap", next);
    await tickWorkspace(10);
    expect(pending).toHaveLength(6);
    fireEvent.click(dialog.getByRole("button", { name: "Save" }));
    await tickWorkspace(10);
    expect(actions).toHaveLength(1);
    await tickWorkspace(6000);
    expect(actions).toHaveLength(1);
  } finally {
    globalThis.__nyxidAssistantHttpMock = request;
    for (const release of pending) release();
    await tickWorkspace(10);
  }
});

for (const code of [403, 404]) {
  it.each(["board column", "search", "map item"])("hides a refused %s through a later outage after " + code, async source => {
    const title = "Pending draft";
    let failure = 0;
    const denied = () => Response.json({ error: "unavailable" }, { status: failure });
    if (source === "board column") {
      boardResponses(() => [boardWork(1, { title })], (view, params) => {
        if (view === "work" && params.get("status") === "queued" && failure) return denied();
      });
      await showBoard(true);
    } else if (source === "search") {
      mapResponses((view, params) => {
        if (view === "work" && params.has("q")) return failure ? denied() : { items: [{ ...entry, title }] };
      });
      show();
      await userEvent.type(await screen.findByRole("searchbox"), "draft{Enter}");
    } else {
      location.map = "work";
      location.item = item;
      location.tree = true;
      mapResponses(view => {
        if (view === "item" && failure) return denied();
        if (view === "work_tree") return { as_of: position, partial: false, left_out: 0, root_id: item,
          agents: [], outside: [], items: [{ ...entry, title, asks: [], handoffs: 0 }] };
      });
      show();
    }
    expect(await screen.findByText(title)).toBeVisible();
    failure = code;
    event("gap", next);
    const retry = await screen.findByRole("button", { name: "Retry" });
    expect(screen.queryByText(title)).toBeNull();
    failure = 503;
    await userEvent.click(retry);
    await screen.findByText(/Workspaces cannot be reached right now/);
    expect(screen.queryByText(title)).toBeNull();
    failure = 0;
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText(title)).toBeVisible();
  });
}

it.each(["List", "search", "Done"])("retries the refused %s page at its cursor until it loads", async source => {
  const done = { status: "completed", closed_at: daysAgo(1) };
  let failure = 403;
  function pages(view: string, params: URLSearchParams) {
    if (view !== "work" || (source === "Done" && params.get("status") !== "completed") ||
        (source === "search" && !params.has("q"))) return;
    if (!params.has("cursor")) return { as_of: position, items: [boardWork(1, done)], next_cursor: "more" };
    if (failure) return Response.json({ error: "unavailable" }, { status: failure });
    return { as_of: position, items: [boardWork(2, done)] };
  }
  if (source === "Done") {
    boardResponses(() => [], pages);
    await showBoard(true);
  } else {
    mapResponses(pages);
    show();
    if (source === "search") await userEvent.type(await screen.findByRole("searchbox"), "Task{Enter}");
  }
  expect(await screen.findByText("Task 1")).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Load more" }));
  await screen.findByText(/don’t have access to this workspace/);
  expect(screen.queryByText("Task 1")).toBeNull();
  failure = 503;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText(/Workspaces cannot be reached right now/);
  expect(screen.queryByText("Task 1")).toBeNull();
  failure = 0;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText("Task 2")).toBeVisible();
  expect(screen.getByText("Task 1")).toBeVisible();
});

it.each(["Board", "Team map", "Work map"])("retries all refused reads on the %s with one click", async source => {
  let failure = 0;
  const title = source === "Board" ? "Task 1" : source === "Team map" ? "Atlas" : entry.title;
  if (source === "Board") {
    boardResponses(() => [boardWork(1)], (view, params) => {
      if (failure && (params.has("status") || view === "team" || view === "waits"))
        return Response.json({ error: "unavailable" }, { status: failure });
    });
    await showBoard(true);
  } else {
    location.map = source === "Team map" ? "team" : "work";
    location.tree = true;
    mapResponses(view => {
      if (failure && ["team", "waits", "agents", "members", "identity", "departments", "item", "work_tree"].includes(view))
        return Response.json({ error: "unavailable" }, { status: failure });
      if (view === "team") return mapTeam;
      if (view === "work_tree") return { as_of: position, partial: false, left_out: 0, root_id: item,
        agents: [], outside: [], items: [{ ...entry, asks: [], handoffs: 0 }] };
    });
    show();
  }
  expect(await screen.findByText(title)).toBeVisible();
  failure = 403;
  event("gap", next);
  await screen.findByText(/don’t have access to this workspace/);
  expect(screen.queryByText(title)).toBeNull();
  failure = 503;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText(/Workspaces cannot be reached right now/);
  expect(screen.queryByText(title)).toBeNull();
  failure = 0;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText(title)).toBeVisible();
  expect(screen.queryByRole("alert")).toBeNull();
});

it.each(["Board", "Team map", "Board lookups"])("offers one retry for all refused %s reads and waits for identity", async source => {
  enableReviews();
  const title = source === "Team map" ? "Atlas" : "Task 1";
  if (source === "Team map") {
    location.map = "team";
    mapResponses(view => view === "team" ? mapTeam : undefined);
    show();
  } else {
    boardResponses(() => [boardWork(1)]);
    await showBoard(true);
  }
  expect(await screen.findByText(title)).toBeVisible();
  const request = globalThis.__nyxidAssistantHttpMock!;
  let release!: () => void;
  const identity = new Promise<void>(resolve => { release = resolve; });
  const refused = new Set<string>();
  const retried = new Set<string>();
  let failure = 403;
  globalThis.__nyxidAssistantHttpMock = args => {
    const params = new URL(args.endpoint, "http://localhost").searchParams;
    const view = params.get("view");
    if (!view || (params.get("workspace") !== workspace && !(source === "Team map" && view === "mine"))) return request(args);
    if (source === "Board lookups" && (view === "workspace" || (view === "work" && !params.has("status")))) return request(args);
    if (failure) {
      if (failure === 403) refused.add(args.endpoint);
      return Response.json({ error: "unavailable" }, { status: failure });
    }
    retried.add(args.endpoint);
    return view === "identity" ? identity.then(() => request(args)) : request(args);
  };
  event("gap", next);
  await screen.findAllByText(/don’t have access to this workspace/);
  expect(screen.getAllByRole("alert")).toHaveLength(1);
  expect(screen.queryByText(title)).toBeNull();
  failure = 503;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText(/Workspaces cannot be reached right now/);
  expect(screen.queryByText(title)).toBeNull();
  failure = 0;
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(retried).toEqual(refused));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByText(title)).toBeNull();
  release();
  expect(await screen.findByText(title)).toBeVisible();
  expect(screen.queryByRole("alert")).toBeNull();
});

it.each(["waits", "team"])("keeps refused %s data off the board until that read succeeds", async view => {
  enableReviews();
  const row = boardWork(2, { status: "working", assignee: { type: "department", id: department.id } });
  let failure = 0;
  boardResponses(() => [row], name => {
    if (name === view && failure) return Response.json({ error: "unavailable" }, { status: failure });
    if (name === "waits") return { items: [{ id: askId, item: row.id, kind: "review", to: person }] };
  });
  await showBoard(true);
  const result = () => view === "waits" ? screen.queryByRole("link", { name: "Review" })
    : screen.queryByText(/^Editor of /, { selector: "bdi" });
  await waitFor(() => expect(result()).toBeVisible());
  failure = 403;
  event("gap", next);
  const denied = await screen.findByText(/don’t have access to this workspace/);
  expect(result()).toBeNull();
  failure = 503;
  await userEvent.click(within(denied).getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryByText(/don’t have access to this workspace/)).toBeNull());
  expect(result()).toBeNull();
  const outage = await screen.findByText(/Workspaces cannot be reached right now/);
  failure = 0;
  await userEvent.click(within(outage).getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(result()).toBeVisible());
});

it("shows a goal as waiting while its agent only waits for the open parts", async () => {
  const part = (n: number, extra: object = {}) => boardWork(n, { status: "queued", parent_id: boardWork(1).id, root_id: boardWork(1).id, assignee: editor, ...extra });
  let rows = [
    boardWork(1, { status: "working", waits_for_parts: true, assignee: lead }),
    part(2), part(3), part(4), part(5), part(6, { status: "completed", closed_at: daysAgo(1) }),
    boardWork(7, { status: "working", waits_for_parts: true, assignee: lead }),
    boardWork(8, { status: "working", assignee: lead }),
  ];
  boardResponses(() => rows);
  await showBoard(true);
  expect(await lane("Waiting").findByRole("link", { name: "Task 1" })).toBeVisible();
  expect(await lane("Waiting").findByText(/^Waits for PR-2 .*in the queue/)).toBeVisible();
  const goal = within(lane("Waiting").getByRole("link", { name: "Task 7" }).closest("li")!);
  expect(goal.getByText("Waiting for plan parts")).toBeVisible();
  expect(goal.queryByText(/No open parts|Paused for at least|Stuck/)).toBeNull();
  expect(lane("In progress").getByRole("link", { name: "Task 8" })).toBeVisible();
  expect(lane("In progress").queryByRole("link", { name: "Task 1" })).toBeNull();

  rows = [boardWork(1, { status: "working", revision: 2, assignee: lead }), ...rows.slice(1)];
  act(() => { event("live"); event("changed", next); });
  expect(await lane("In progress").findByRole("link", { name: "Task 1" })).toBeVisible();
  expect(lane("Waiting").queryByRole("link", { name: "Task 1" })).toBeNull();
});

it("shows on the board who claimed what, what waits and what needs this person, and moves work live", async () => {
  let rows = [
    boardWork(1, { status: "waiting", waiting_for: { type: "children" } }),
    boardWork(2, { status: "working", parent_id: boardWork(1).id, root_id: boardWork(1).id,
      department_id: department.id, assignee: { type: "department", id: department.id } }),
    boardWork(3, { status: "waiting", waiting_for: { type: "asks" }, assignee: editor }),
    boardWork(4, { status: "queued", holds: ["blocked"], assignee: editor }),
    boardWork(5, { status: "in_review", assignee: lead }),
    boardWork(6, { status: "failed", assignee: lead, closed_at: daysAgo(2),
      failure: { code: "cannot_complete", message: "The repair moved to another task." } }),
  ];
  boardResponses(() => rows, name => name === "waits" ? { as_of: position, items: [
    { item: boardWork(3).id, kind: "question", to: person, pass_reason: "needs_person" },
    { item: boardWork(5).id, kind: "review", to: lead },
  ] } : undefined);
  await showBoard(true);
  expect(await lane("In progress").findByRole("link", { name: "Task 2" })).toHaveAttribute("href", expect.stringContaining("board=1"));
  // The department has the work, and the agent that claimed it is named.
  expect(await lane("In progress").findByText(/^Editor of /)).toBeVisible();
  expect(lane("In progress").getByText("Editorial")).toBeVisible();
  expect(lane("In progress").getByText("PR-2 · Part of PR-1")).toBeVisible();
  expect(lane("Waiting").getByText(/^Waits for PR-2 .*Editor of .*in progress/)).toBeVisible();
  expect(lane("Waiting").queryByRole("link", { name: "Task 3" })).toBeNull();
  expect(lane("Needs you").getByRole("link", { name: "Task 3" })).toBeVisible();
  expect(lane("Needs you").getByText(/Waiting for you · A person needs to decide\. · Question/)).toBeVisible();
  expect(lane("To do").getByText(/Blocked/)).toBeVisible();
  expect(lane("In review").getByText(/Waiting for Pixel of .+ · Review the result/)).toBeVisible();
  expect(lane("Done").getByText("Failed")).toBeVisible();
  expect(lane("Done").getByText("The repair moved to another task.")).toBeVisible();

  rows = rows.map(row => row.key === "PR-2" ? { ...row, revision: 2, status: "completed", closed_at: new Date().toISOString() } : row);
  act(() => { event("live"); event("changed", next); });
  expect(await lane("Done").findByRole("link", { name: "Task 2" })).toBeVisible();
  expect(lane("In progress").queryByRole("link", { name: "Task 2" })).toBeNull();
});

it("keeps department work that needs its owner's approval in Needs you", async () => {
  const wait = { status: "waiting", assignee: { type: "department", id: second.id },
    waiting_for: { type: "authorization", reason: "Waiting for you" } };
  boardResponses(() => [boardWork(7, { ...wait, approval_agent: agent.id }), boardWork(8, wait)],
    name => name === "agents" ? { items: [{ ...agent, owner: person }] } : undefined);
  await showBoard(true);
  const mine = (await lane("Needs you").findByRole("link", { name: "Task 7" })).closest("li")!;
  expect(within(mine).getByText("Waiting for you")).toBeVisible();
  expect(within(mine).getByText(agent.name)).toBeVisible();
  expect(lane("Waiting").queryByRole("link", { name: "Task 7" })).toBeNull();
  // Somebody else has to approve this one, and the server says so by leaving the agent out.
  expect(lane("Waiting").getByRole("link", { name: "Task 8" })).toBeVisible();
  expect(lane("Waiting").getByText("Decision needed")).toBeVisible();
});

it("keeps a department job that needs its owner's approval in Needs you", async () => {
  const task = boardWork(7, {
    status: "waiting", assignee: { type: "department", id: second.id },
    waiting_for: { type: "authorization", reason: "Waiting for you" },
    local_working: true, service_wait: { ...ownJob.service_wait, item: boardWork(7).id },
  });
  boardResponses(() => [task], name => name === "agents" ? { items: [{ ...agent, owner: person }] } : undefined);
  await showBoard(true);
  expect(await lane("Needs you").findByRole("link", { name: "Task 7" })).toBeVisible();
  expect(lane("Needs you").getByText(/Waiting for its job at CMA/)).toBeVisible();
  expect(lane("In progress").queryByRole("link", { name: "Task 7" })).toBeNull();
});

it("prefers the approval agent over the running job and falls back to the assignee without a job", async () => {
  const wait = { status: "waiting", waiting_for: { type: "authorization", reason: "Waiting for you" } };
  boardResponses(() => [
    boardWork(7, { ...wait, assignee: { type: "department", id: second.id }, approval_agent: agent.id,
      local_working: true, service_wait: { ...ownJob.service_wait, item: boardWork(7).id, agent: pixel.id } }),
    boardWork(8, { ...wait, assignee: editor }),
  ], name => name === "agents" ? { items: [{ ...agent, owner: person }, pixel] } : undefined);
  await showBoard(true);
  const task = (await lane("Needs you").findByRole("link", { name: "Task 7" })).closest("li")!;
  expect(within(task).getByText(agent.name)).toBeVisible();
  expect(lane("Needs you").getByRole("link", { name: "Task 8" })).toBeVisible();
});

it("continues In progress through a fifth page of waiting work", async () => {
  boardResponses(() => [], (name, params) => {
    if (name !== "work" || params.get("status") !== "waiting") return;
    const page = Number(params.get("cursor") ?? "1");
    if (page < 5) return { as_of: position, items: [], next_cursor: String(page + 1) };
    return { as_of: position, items: [boardWork(9, { status: "waiting", local_working: true })] };
  });
  await showBoard(true);
  const column = lane("In progress");
  const more = await column.findByRole("button", { name: "Load more" });
  expect(column.getByRole("heading")).toHaveTextContent("In progress0+");
  await userEvent.click(more);
  expect(await column.findByRole("link", { name: "Task 9" })).toBeVisible();
  expect(column.getByRole("heading")).toHaveTextContent(/^In progress1$/);
  expect(column.queryByRole("button", { name: "Load more" })).toBeNull();
});

it("filters the board by department, agent and goal, and can hide the parts", async () => {
  boardResponses(() => [
    boardWork(1, { status: "working", assignee: editor, department_id: department.id }),
    boardWork(2, { status: "queued", assignee: lead, department_id: second.id, parent_id: boardWork(1).id, root_id: boardWork(1).id }),
    boardWork(3, { status: "queued", assignee: lead, department_id: second.id }),
  ]);
  const user = userEvent.setup();
  await showBoard(true);
  const shown = () => screen.queryAllByRole("link", { name: /^Task / }).map(link => link.textContent).sort();
  await waitFor(() => expect(shown()).toEqual(["Task 1", "Task 2", "Task 3"]));
  await user.selectOptions(screen.getByLabelText("Department"), "Design");
  expect(shown()).toEqual(["Task 2", "Task 3"]);
  await user.selectOptions(screen.getByLabelText("Goal"), "PR-1 · Task 1");
  expect(shown()).toEqual(["Task 2"]);
  await user.click(screen.getByRole("button", { name: "Clear filters" }));
  await user.click(screen.getByRole("button", { name: "Goals only" }));
  expect(shown()).toEqual(["Task 1", "Task 3"]);
  await user.selectOptions(screen.getByLabelText("Agent"), pixel.id);
  expect(shown()).toEqual(["Task 3"]);
});

it("shows the last week of finished work and lets the person choose another time", async () => {
  boardResponses(() => [
    boardWork(1, { status: "completed", closed_at: daysAgo(0.5) }),
    boardWork(2, { status: "canceled", closed_at: daysAgo(6) }),
    boardWork(3, { status: "completed", closed_at: daysAgo(20) }),
    boardWork(4, { status: "completed", closed_at: daysAgo(400) }),
    boardWork(5, { status: "working", updated_at: daysAgo(400) }),
  ]);
  const user = userEvent.setup();
  await showBoard(true);
  const shown = () => lane("Done").queryAllByRole("link").map(link => link.textContent);
  const choose = (time: string) => user.selectOptions(screen.getByLabelText("Finished in"), "Done: " + time);
  await waitFor(() => expect(shown()).toEqual(["Task 1", "Task 2"]));
  expect(screen.getByLabelText("Finished in")).toHaveDisplayValue("Done: Last 7 days");
  expect(lane("Done").getByText("Last 7 days")).toBeVisible();
  expect(lane("Done").getByRole("heading")).toHaveTextContent(/^Done2$/);
  // Only finished work has an age here.
  expect(lane("In progress").getByRole("link", { name: "Task 5" })).toBeVisible();
  await choose("Last 24 hours");
  expect(shown()).toEqual(["Task 1"]);
  await choose("Last 30 days");
  expect(shown()).toEqual(["Task 1", "Task 2", "Task 3"]);
  await choose("Any time");
  expect(shown()).toEqual(["Task 1", "Task 2", "Task 3", "Task 4"]);
  await choose("Since a date");
  expect(shown()).toHaveLength(4);
  const date = new Date(Date.now() + 86_400_000);
  const day = [date.getFullYear(), date.getMonth() + 1, date.getDate()].map(n => String(n).padStart(2, "0")).join("-");
  fireEvent.change(screen.getByLabelText("Finished since"), { target: { value: day } });
  expect(shown()).toEqual([]);
  expect(lane("Done").getByText("Nothing finished in this time")).toBeVisible();
});

it("reads every page of open work, and says when a column is not complete", async () => {
  let broken = true;
  boardResponses(() => [], (name, params) => {
    if (name !== "work") return;
    if (params.get("status") === "queued") return params.get("cursor")
      ? { as_of: position, items: [boardWork(41, { status: "queued" })] }
      : { as_of: position, items: [boardWork(40, { status: "queued" })], next_cursor: "more" };
    if (params.get("status") === "working" && broken) return Response.json({ error: "unavailable" }, { status: 503 });
    if (params.get("status") === "working") return { as_of: position, items: [boardWork(42, { status: "working" })] };
  });
  const user = userEvent.setup();
  await showBoard(true);
  expect(await lane("To do").findByRole("link", { name: "Task 41" })).toBeVisible();
  expect(lane("To do").getByRole("heading")).toHaveTextContent("To do2");
  expect(await screen.findByRole("alert")).toHaveTextContent("Some work couldn’t be loaded.");
  expect(lane("In progress").getByRole("heading")).toHaveTextContent("In progress0+");
  broken = false;
  await user.click(within(screen.getByRole("alert")).getByRole("button", { name: "Retry" }));
  expect(await lane("In progress").findByRole("link", { name: "Task 42" })).toBeVisible();
  expect(screen.queryByRole("alert")).toBeNull();
});

it("shows one column at a time on a phone and starts with what is going on", async () => {
  boardResponses(() => [boardWork(1, { status: "working", assignee: editor }), boardWork(2, { status: "completed" })]);
  const user = userEvent.setup();
  await showBoard(false);
  expect(await screen.findByRole("link", { name: "Task 1" })).toBeVisible();
  expect(screen.queryByRole("link", { name: "Task 2" })).toBeNull();
  await user.click(screen.getByRole("button", { name: "Done 1" }));
  expect(await screen.findByRole("link", { name: "Task 2" })).toBeVisible();
  expect(screen.queryByRole("link", { name: "Task 1" })).toBeNull();
});

const review = { conversation: "nyxa-" + "1".repeat(32), card: "abdc1234-1234-4000-8000-111111111111" };
const orgReview = { card: review.card, agent_id: "specialist", organization_id: "org" };
const reviewHref = "/assistant?c=" + review.conversation + "&card=" + review.card;
const askId = "ask_00000000000000000000000009";

function enableReviews() {
  const user = useAuthStore.getState().user!;
  useAuthStore.setState({ user: { ...user, capabilities: { ...user.capabilities!,
    enabled_features: ["assistant:workspaces", "assistant:guild", "assistant:nyxagent-engine", "assistant:workspace-org-agents"] } } });
}

it.each(["viewer", "stopped"])("keeps read-only requests out of Needs you on the board (%s)", async mode => {
  enableReviews();
  role = mode === "viewer" ? "viewer" : "member";
  const question = boardWork(1, { status: "waiting" });
  boardResponses(() => [question, boardWork(2, { status: "waiting", approval_review: mode === "stopped" ? orgReview : review }),
    boardWork(3, { status: "waiting", local_wait: { work: "start", reason: "review" } })], view => {
    if (view === "workspace" && mode === "stopped") return { ...place, stopped: { at: "2026-12-24T00:00:00Z", reason: "Paused" } };
    if (view === "waits") return { items: [{ item: question.id, id: askId, to: person, kind: "question" }] };
  });
  await showBoard(true);
  expect(await lane("Waiting").findByText(/Waiting for a person · Taylor/)).toBeVisible();
  expect(lane("Waiting").getAllByText(/^Waiting for a person/)).toHaveLength(3);
  expect(lane("Needs you").queryByRole("link")).toBeNull();
  expect(screen.queryByText(/Waiting for you/)).toBeNull();
});

it.each(["viewer", "stopped"])("keeps read-only decisions and approvals visible on Team (%s)", async mode => {
  enableReviews();
  role = mode === "viewer" ? "viewer" : "member";
  location.map = "team";
  location.tree = true;
  mapResponses(view => {
    if (view === "workspace" && mode === "stopped") return { ...place, stopped: { at: "2026-12-24T00:00:00Z", reason: "Paused" } };
    if (view === "team") return mapTeam;
    if (view === "work") return { as_of: position, items: [
      { ...entry, status: "waiting", department_id: department.id, waiting_for: { type: "decision" } },
      boardWork(2, { status: "waiting", approval_review: mode === "stopped" ? orgReview : review }),
    ] };
    if (view === "waits") return { items: [{ item, id: askId, to: person, kind: "decision" }] };
  });
  show();
  expect(await screen.findByText(/Waiting for a person · Taylor/)).toBeVisible();
  expect(screen.getByText("Waiting for a person")).toBeVisible();
  expect(screen.queryByText(/Waiting for you/)).toBeNull();
  expect(screen.queryByRole("link", { name: "Review" })).toBeNull();
});

const partialDirectory = { partial: true, workspaces: [], can_create_for: [], organizations: {} };

it.each(["question", "routing", "decision", "review", "permission"])("shows my %s on the board when the directory omits this workspace", async kind => {
  enableReviews();
  const permission = kind === "permission";
  const row = boardWork(1, { status: "waiting", approval_review: permission ? review : undefined });
  boardResponses(() => [row], view => {
    if (view === "mine") return partialDirectory;
    if (view === "waits") return { items: permission ? [] : [{ item: row.id, id: askId, to: person, kind }] };
  });
  await showBoard(true);
  const mine = lane("Needs you");
  expect(await mine.findByText(/Waiting for you/)).toBeVisible();
  expect(mine.getByRole("link", { name: "Review" })).toHaveAttribute("href", permission ? reviewHref :
    "/assistant/workspaces?workspace=" + workspace + "&item=" + row.id + "&ask=" + askId + "&board=1");
  expect(screen.queryByRole("button", { name: "Create work" })).toBeNull();
});

it("keeps the personal list when identity succeeds and the directory is partial", async () => {
  enableReviews();
  mapResponses(view => {
    if (view === "mine") return partialDirectory;
    if (view === "waits") return { items: [], needs_you: { member, partial: false, items: [wideQuestion] } };
  });
  show();
  const list = within(await screen.findByRole("list", { name: "Needs you" }));
  expect(list.getByText(wideQuestion.sentence)).toBeVisible();
  expect(list.getByRole("link", { name: "Review" })).toHaveAttribute("href", "/assistant/workspaces?workspace=" + workspace + "&ask=" + askId);
});

it("opens the addressed question without granting other writes when the directory is partial", async () => {
  enableReviews();
  location.item = item;
  askKind = "question";
  mapResponses(view => view === "mine" ? partialDirectory : undefined);
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Review" }));
  expect(within(await screen.findByRole("dialog")).getByLabelText("Your answer")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Add comment", hidden: true })).toBeNull();
});

it("withdraws the partial directory prompt if the identity read fails", async () => {
  enableReviews();
  const row = boardWork(1, { status: "waiting", approval_review: review });
  boardResponses(() => [row], view => view === "mine" ? partialDirectory : undefined);
  await showBoard(true);
  expect(await lane("Needs you").findByRole("link", { name: "Review" })).toHaveAttribute("href", reviewHref);
  failing = { identity: 503 };
  event("gap", next);
  expect(await lane("Waiting").findByText("Waiting for a person")).toBeVisible();
  expect(screen.queryByRole("link", { name: "Review" })).toBeNull();
});

it("uses a neutral wait without a name when the directory lacks the recipient", async () => {
  role = "viewer";
  const row = boardWork(1, { status: "waiting" });
  boardResponses(() => [row], view => {
    if (view === "members") return { items: [] };
    if (view === "waits") return { items: [{ item: row.id, id: askId, to: person, kind: "question" }] };
  });
  await showBoard(true);
  expect(await lane("Waiting").findByText("Waiting for a person · Question")).toBeVisible();
});

it("keeps an unsupported review out of Needs you for its recipient", async () => {
  enableReviews();
  const row = boardWork(1, { status: "in_review", unknown_review: true });
  boardResponses(() => [row], view => view === "waits"
    ? { items: [{ item: row.id, id: askId, to: person, kind: "review" }] } : undefined);
  await showBoard(true);
  expect(await lane("In review").findByText(/Waiting for a person · Taylor/)).toBeVisible();
  expect(lane("Needs you").queryByRole("link")).toBeNull();
});

it("links only the owner's exact permission from Needs you until a live decision", async () => {
  enableReviews();
  let pending = true;
  const wait = { status: "waiting", waiting_for: { type: "authorization", reason: "Waiting for you" } };
  boardResponses(() => [
    boardWork(1, pending ? { ...wait, assignee: { type: "department", id: second.id }, approval_agent: agent.id, approval_review: review }
      : { revision: 2, status: "working" }),
    boardWork(2, { ...wait, assignee: { type: "department", id: second.id }, approval_owner: "Taylor" }),
  ]);
  await showBoard(true);
  expect(await lane("Needs you").findByRole("link", { name: "Review" })).toHaveAttribute("href", reviewHref);
  expect(lane("Waiting").getByText("Waiting for Taylor")).toBeVisible();
  expect(lane("Waiting").queryByRole("link", { name: "Review" })).toBeNull();
  pending = false;
  act(() => { event("live"); event("changed", next); });
  expect(await lane("In progress").findByRole("link", { name: "Task 1" })).toBeVisible();
  expect(lane("Needs you").queryByRole("link", { name: "Review" })).toBeNull();
});

it.each(["list", "detail", "work", "team"])("links a direct permission to the same hidden card from %s", async view => {
  enableReviews();
  if (view === "detail" || view === "work") location.item = item;
  if (view === "work" || view === "team") location.map = view;
  const task = { ...entry, status: "waiting", assignee: editor, approval_agent: agent.id, approval_review: review,
    waiting_for: { type: "authorization", reason: "Waiting for you" } };
  mapResponses(v => {
    if (v === "work") return { as_of: position, items: [task] };
    if (v === "item") return task;
    if (v === "questions") return { items: [] };
    if (v === "team") return mapTeam;
    if (v === "work_tree") return { root_id: item, partial: false, left_out: 0, as_of: position,
      items: [{ ...task, waiting_for: undefined, asks: [], handoffs: 0 }], agents: [], outside: [] };
  });
  show();
  expect(await screen.findByRole("link", { name: "Review" })).toHaveAttribute("href", reviewHref);
  expect(actions).toEqual([]);
});

it.each(["list", "detail", "work", "team", "board"])("keeps a personal approval actionable in %s during a stop", async view => {
  enableReviews();
  const task = { ...entry, status: "waiting", assignee: editor, approval_agent: agent.id, approval_review: review };
  if (view === "detail" || view === "work") location.item = item;
  if (view === "work" || view === "team") location.map = view;
  if (view === "board") location.board = 1;
  mapResponses((v, params) => {
    if (v === "workspace") return { ...place, stopped };
    if (v === "work") return { as_of: position, items: !params.has("status") || params.get("status") === task.status ? [task] : [] };
    if (v === "item") return task;
    if (v === "questions") return { items: [] };
    if (v === "team") return mapTeam;
    if (v === "work_tree") return { root_id: item, partial: false, left_out: 0, as_of: position,
      items: [{ ...task, asks: [], handoffs: 0 }], agents: [], outside: [] };
  });
  if (view === "board") await showBoard(true);
  else show();
  expect(await screen.findByText(/Waiting for you/)).toBeVisible();
  expect(screen.getByRole("link", { name: "Review" })).toHaveAttribute("href", reviewHref);
  expect(actions).toEqual([]);
});

it.each(["question", "routing", "decision", "review"])("reviews an open %s for this member from the list", async kind => {
  enableReviews();
  mapResponses(v => {
    if (v === "work") return { as_of: position, items: [{ ...entry, status: "waiting" }, boardWork(2, { status: "in_review" })] };
    if (v === "waits") return { items: [{ id: askId, item, kind, to: person },
      { id: askId.slice(0, -1) + "8", item: boardWork(2).id, kind, to: lead }] };
  });
  show();
  expect(await screen.findByRole("link", { name: "Review" })).toHaveAttribute("href",
    "/assistant/workspaces?workspace=" + workspace + "&item=" + item + "&ask=" + askId);
  expect(actions).toEqual([]);
});

it("opens the existing organization request in place and sends only the reviewed decision", async () => {
  enableReviews();
  location.item = item;
  status = "waiting";
  const target = { card: review.card, agent_id: "specialist", organization_id: "org" };
  planning = { assignee: editor, local_wait: { work: "start", reason: "review" }, approval_review: target };
  const request = globalThis.__nyxidAssistantHttpMock!;
  const path = "/assistant/nyxagent/workspaces/reviews/" + target.card;
  const decisions: unknown[] = [];
  globalThis.__nyxidAssistantHttpMock = args => {
    if (args.endpoint !== path) return request(args);
    if (args.init.method === "POST") {
      decisions.push(JSON.parse(String(args.init.body)));
      return new Response(null, { status: 204 });
    }
    return Response.json({ ...target, id: target.card, workspace_id: workspace, item, agent: "Editor",
      confirmation: { risk: "sensitive", reason: "access_mode", access_mode: "ask_every_time" },
      version: "current", summary: "Publish notes", request: '{"name":"publish","arguments":{"title":"Full draft"}}' });
  };
  mapResponses(v => v === "questions" ? { items: [] } : undefined);
  show();
  const button = await screen.findByRole("button", { name: "Review" });
  expect(screen.queryByText(/Open Approvals/)).toBeNull();
  await userEvent.click(button);
  const dialog = within(await screen.findByRole("dialog"));
  expect(await dialog.findByText(/Full draft/)).not.toBeVisible();
  await userEvent.click(dialog.getByText("Details"));
  expect(dialog.getByText(/Full draft/)).toBeVisible();
  expect(dialog.getByText(/Your access mode/)).toBeVisible();
  expect(dialog.getByRole("button", { name: "Allow" })).toBeEnabled();
  await userEvent.click(dialog.getByRole("button", { name: "Deny" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(decisions).toEqual([{ version: "current", allow: false }]);
  expect(actions).toEqual([]);
});

it.each(["question", "routing", "decision", "review"])("opens the existing %s controls from Review on the work page", async kind => {
  enableReviews();
  location.item = item;
  status = "waiting";
  askKind = kind;
  options = ["continue", "cancel"];
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Review" }));
  if (kind === "review") {
    expect(screen.getByRole("button", { name: "Request changes" }).closest("article")).toHaveFocus();
    expect(screen.queryByRole("dialog")).toBeNull();
  } else {
    const dialog = within(await screen.findByRole("dialog"));
    if (kind === "question") expect(dialog.getByLabelText("Your answer")).toBeVisible();
    if (kind === "routing") expect(dialog.getByRole("heading", { name: "Choose a worker" })).toBeVisible();
    if (kind === "decision") expect(dialog.getByLabelText("Decision")).toHaveValue("");
  }
  expect(actions).toEqual([]);
});

it("keeps the board return path on a question addressed to me", async () => {
  enableReviews();
  const row = boardWork(1, { status: "waiting" });
  boardResponses(() => [row], name => name === "waits" ? { items: [{ id: askId, item: row.id, kind: "question", to: person }] } : undefined);
  await showBoard(true);
  expect(await lane("Needs you").findByRole("link", { name: "Review" })).toHaveAttribute("href",
    "/assistant/workspaces?workspace=" + workspace + "&item=" + row.id + "&ask=" + askId + "&board=1");
});

it("shows the spending limit and detail inside the linked decision before any choice", async () => {
  enableReviews();
  location.item = item;
  location.ask = askId;
  status = "waiting";
  mapResponses(view => view === "questions" ? { items: [{
    id: askId, state: "open", from: agent.owner, to: person,
    body: { kind: "decision", reason: "spend_per_root", detail: "Check the draft budget.", options: ["continue", "cancel"] },
  }] } : undefined);
  show();
  const dialog = within(await screen.findByRole("dialog"));
  expect(dialog.getByText(/The spending limit for this work was reached\./)).toBeVisible();
  expect(dialog.getByText(/Check the draft budget\./)).toBeVisible();
  expect(dialog.getByLabelText("Decision")).toHaveValue("");
  expect(dialog.getByRole("button", { name: "Make a decision" })).toBeDisabled();
  expect(actions).toEqual([]);
});

it("does not show Review without the workspace agent feature, even for a cached approval", async () => {
  location.item = item;
  status = "waiting";
  planning = { assignee: editor, approval_review: review };
  askKind = "question";
  show();
  expect(await screen.findByRole("button", { name: "Answer" })).toBeVisible();
  expect(screen.queryByRole("link", { name: "Review" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Review" })).toBeNull();
});

const oldPermission = {
  kind: "permission", item, key: entry.key, title: entry.title, department_id: department.id, department: department.name,
  sentence: "Permission to use GitHub", template: "Permission to use {{name}}", values: { name: "GitHub" }, created_at: "2026-12-27T15:00:00Z", approval_review: review,
};
const wideQuestion = {
  kind: "question", ask_id: askId, sentence: "Which branch?", created_at: "2026-12-28T15:00:00Z",
  passed_by: "Atlas", passed_role: "coordinator",
};

it("shows only the personal permission in Needs you during a stop", async () => {
  enableReviews();
  const organization = { ...oldPermission, approval_review: { ...orgReview, card: "b".repeat(8) + review.card.slice(8) } };
  mapResponses(view => {
    if (view === "workspace") return { ...place, stopped };
    if (view === "waits") return { items: [], needs_you: { member, partial: false, items: [wideQuestion, oldPermission, organization] } };
  });
  show();
  const list = within(await screen.findByRole("list", { name: "Needs you" }));
  expect(list.getAllByRole("listitem")).toHaveLength(1);
  expect(list.getByRole("link", { name: "Review" })).toHaveAttribute("href", reviewHref);
  expect(list.queryByRole("button", { name: "Review" })).toBeNull();
});

it("shows the published operation and its literal target in Needs you", async () => {
  enableReviews();
  mapResponses(view => {
    if (view === "waits") return { items: [], needs_you: { member, partial: false, items: [{
      ...oldPermission, sentence: "List repository issues · acme/docs",
      template: "{{name}} · {{detail}}", values: { name: "List repository issues", detail: "acme/docs" },
    }] } };
  });
  show();
  const list = await screen.findByRole("list", { name: "Needs you" });
  expect(list).toHaveTextContent("List repository issues · acme/docs");
  expect(within(list).getByRole("link", { name: "Review" })).toHaveAttribute("href", reviewHref);
});

it("translates a file action in Needs you while leaving its path alone", async () => {
  enableReviews();
  mapResponses(view => {
    if (view === "waits") return { items: [], needs_you: { member, partial: false, items: [{
      ...oldPermission, sentence: "Read a file · docs/Read a file",
      template: "{{name}} · {{detail}}", values: { name: "Read a file", detail: "docs/Read a file" },
    }, {
      kind: "review", ask_id: askId, item, sentence: "Review the result", created_at: oldPermission.created_at,
    }] } };
  });
  await appI18n.changeLanguage("zh-CN");
  try {
    show();
    expect(await screen.findByText("读取文件 · docs/Read a file")).toBeVisible();
    expect(screen.getByText("审核结果")).toBeVisible();
  } finally {
    await act(() => appI18n.changeLanguage("en"));
  }
});

it("shows the number beside an entered active workspace only", async () => {
  enableReviews();
  delete location.workspace;
  mapResponses(view => view === "mine" ? { workspaces: [
    { ...place, entered: true, needs_you: 3 },
    { ...place, name: "Other", id: workspace.slice(0, -1) + "2", needs_you: 4 },
  ], can_create_for: [], organizations: {} } : undefined);
  show();
  expect(await screen.findByRole("link", { name: /Release team.*Needs you · 3/ })).toBeVisible();
  expect(screen.getByRole("link", { name: /Other/ })).not.toHaveTextContent("Needs you");
});

it("lists each personal request oldest first even with no recent work and closes on live resolution", async () => {
  enableReviews();
  let open = true;
  mapResponses(view => {
    if (view === "work") return { as_of: position, items: [] };
    if (view === "waits") return { items: [], needs_you: { member, partial: false,
      items: open ? [wideQuestion, oldPermission, wideQuestion] : [] } };
  });
  show();
  const list = await screen.findByRole("list", { name: "Needs you" });
  const rows = within(list).getAllByRole("listitem");
  expect(rows).toHaveLength(2);
  expect(rows[0]).toHaveTextContent("Permission to use GitHub");
  expect(rows[0]).toHaveTextContent("PR-42 · Prepare notes");
  expect(rows[0]).toHaveTextContent("Editorial");
  expect(rows[0]!.querySelector("time")).toHaveAttribute("datetime", oldPermission.created_at);
  expect(within(rows[0]!).getByRole("link", { name: "Review" })).toHaveAttribute("href", reviewHref);
  expect(rows[1]).toHaveTextContent("Which branch?");
  expect(rows[1]).toHaveTextContent("Passed on by Atlas (Coordinator)");
  expect(within(rows[1]!).getByRole("link")).toHaveAttribute("href", "/assistant/workspaces?workspace=" + workspace + "&ask=" + askId);
  expect(seen.filter(url => url.includes("view=waits"))).toHaveLength(1);
  open = false;
  act(() => { event("live"); event("changed", next); });
  const empty = await screen.findByText("Nothing needs you right now");
  expect(empty.closest("details")).not.toHaveAttribute("open");
  expect(screen.queryByText("Which branch?")).toBeNull();
});

it("withholds the personal list when membership changes and marks the read incomplete", async () => {
  enableReviews();
  mapResponses(view => view === "waits" ? { items: [], needs_you: { member: member.slice(0, -1) + "9",
    partial: false, items: [wideQuestion, oldPermission] } } : undefined);
  show();
  expect(await screen.findByText(/Some workspace requests couldn’t be checked/)).toBeVisible();
  expect(screen.queryByText("Which branch?")).toBeNull();
  expect(screen.queryByRole("link", { name: "Review" })).toBeNull();
  expect(screen.queryByText("Nothing needs you right now")).toBeNull();
});

it("opens the exact older permission on the lead and the workspace question on the coordinator", async () => {
  enableReviews();
  location.map = "team";
  location.tree = true;
  mapResponses(view => {
    if (view === "team") return mapTeam;
    if (view === "work") return { as_of: position, items: [] };
    if (view === "waits") return { items: [], needs_you: { member, partial: false, items: [wideQuestion, oldPermission] } };
  });
  show();
  expect(await screen.findByRole("button", { name: /Editorial.*Needs a person/ })).toBeVisible();
  const older = screen.getByRole("link", { name: /Waiting for you.*PR-42/ });
  expect(older).toHaveAttribute("href", reviewHref);
  expect(older.closest("article")).toHaveTextContent("Pixel");
  const question = screen.getByRole("link", { name: "Waiting for you" });
  expect(question).toHaveAttribute("href", "/assistant/workspaces?workspace=" + workspace + "&ask=" + askId);
  expect(question.closest("article")).toHaveTextContent("Atlas");
  expect(screen.getByText(mapAgent.name).closest("article")).not.toHaveTextContent("Waiting for you");
});

it("keeps organization permission prompts on the lead and off the worker", async () => {
  enableReviews();
  location.map = "team";
  location.tree = true;
  const approval_review = { card: review.card, agent_id: "specialist", organization_id: "org" };
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, agents: [chief, mapLead,
      { ...mapAgent, local_wait: { work: "start", reason: "review" } }] };
    if (view === "work") return { as_of: position, items: [] };
    if (view === "waits") return { items: [], needs_you: { member, partial: false, items: [{ ...oldPermission, approval_review }] } };
  });
  show();
  const action = await screen.findByRole("button", { name: /Waiting for you.*PR-42/ });
  expect(action.closest("article")).toHaveTextContent("Pixel");
  expect(action).toHaveAttribute("aria-haspopup", "dialog");
  const worker = screen.getByText(mapAgent.name).closest("article")!;
  expect(worker).not.toHaveTextContent(/Waiting for you|Open Approvals/);
  expect(worker).toHaveTextContent("Waiting");
});

it("marks a future work status with closed_at as ended", async () => {
  location.item = item;
  status = "unknown";
  planning = { closed_at: "2026-12-28T09:00:00Z" };
  show();
  expect(await screen.findByText(/· Work ended ·/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Cancel work" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Accept result" })).toBeNull();
});

it("uses the exact unclaimed time on a queued offer", async () => {
  mapResponses(view => {
    if (view === "agents") return { items: [{ ...agent, may_start: { allowed: true, obstacles: ["offline"] } }] };
    if (view === "work") return { items: [{ ...entry, assignee: editor, unclaimed_until: "2026-12-28T06:00:00Z" }] };
  });
  show();
  expect(await screen.findByText(/still unclaimed at .*2026/)).toBeVisible();
  expect(screen.queryByText(/after about an hour/)).toBeNull();
});

it("prefers the specific agent budget to the general workspace limit", async () => {
  location.item = item;
  planning = { holds: ["limit"], used_up_limit: { reason: "spend_per_root", limit: "9007199254740993",
    work_item_id: item, agent_id: agent.id } };
  show();
  expect(await screen.findByText(/Spend limit for the whole goal · Editor/)).toBeVisible();
  expect(screen.getByText(/9,007,199,254.740993.*Not visible to you/)).toBeVisible();
  expect(screen.getByText("Waiting won’t free up room.")).toBeVisible();
});

it("sends the selected agent only with a comment", async () => {
  location.item = item;
  planning = { can_mention_agents: true };
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Add comment" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.click(dialog.getByText(/For agents/));
  await user.click(await dialog.findByRole("checkbox", { name: /Editor/ }));
  await user.type(dialog.getByRole("textbox"), "For later");
  await user.click(dialog.getByRole("button", { name: "Add comment" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "comment", item, text: "For later", mentioned_agents: [agent.id] }]));
});

const note = {
  id: "cmt_00000000000000000000000000", author: person, created_at: receipt.created_at,
  text: "  Keep **both** lines\n\n原文  {{name}}  \n", mentioned_agents: [pixel.id],
};

it.each(["completed", "canceled", "failed", "rejected", "closed", "future"])(
  "explains closed comments on %s work without implying delivery", async state => {
    location.item = item;
    status = state;
    planning = { revision: 12, originator: member, assignee: editor, can_mention_agents: true,
      closed_at: state === "future" ? receipt.created_at : undefined };
    mapResponses(view => view === "comments" ? { items: [note] } : undefined);
    show();
    expect(await screen.findByText(/^Mentions Pixel/)).toBeVisible();
    expect(screen.queryByText(/For agents/)).toBeNull();
    const next = screen.queryByRole("button", { name: "Continue as new work" });
    if (state === "completed" || state === "canceled") expect(next).toBeVisible();
    else expect(next).toBeNull();
    if (state === "failed") {
      expect(screen.getByRole("button", { name: "Start again" })).toBeVisible();
      expect(screen.getByText(/Choose Start again above/)).toBeVisible();
    } else expect(screen.queryByText(/Choose Start again above/)).toBeNull();
    const hint = "This work is finished. Agents won't act on new comments.";
    expect(screen.getByText(hint)).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "Add comment" }));
    const dialog = within(screen.getByRole("dialog"));
    expect(dialog.getByText(hint)).toBeVisible();
    expect(dialog.queryByText(/For agents/)).toBeNull();
    expect(actions).toEqual([]);
  },
);

it("posts a closed comment exactly as written without starting work", async () => {
  location.item = item;
  status = "completed";
  planning = { can_mention_agents: true };
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Add comment" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.click(dialog.getByText(/Mentions/));
  await user.click(await dialog.findByRole("checkbox", { name: /Pixel/ }));
  fireEvent.change(dialog.getByRole("textbox"), { target: { value: note.text } });
  await user.click(dialog.getByRole("button", { name: "Add comment" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "comment", item, text: note.text, mentioned_agents: [pixel.id] }]));
});

it.each(["completed", "canceled"])("continues a comment on %s work with the exact reviewed goal and revision", async state => {
  location.item = item;
  status = state;
  planning = { revision: 12, assignee: editor };
  mapResponses(view => view === "comments" ? { items: [note] } : undefined);
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Continue as new work" }));
  const dialog = within(screen.getByRole("dialog", { name: /Use as new work/ }));
  const field = dialog.getByRole("textbox", { name: "Goal" });
  const select = dialog.getByRole("combobox");
  await waitFor(() => expect(select).toHaveValue(pixel.id));
  let goal = "About PR-42 · Prepare notes\n" + note.text;
  expect(field).toHaveValue(goal);
  const create = dialog.getByRole("button", { name: "Create work" });
  if (state === "canceled") {
    for (const value of [" \n ", "文".repeat(20001)]) {
      fireEvent.change(field, { target: { value } });
      expect(create).toBeDisabled();
    }
    expect(dialog.getByRole("alert")).toHaveTextContent(/20000/);
    goal = "  Revised heading\n  New instructions  \n";
    fireEvent.change(field, { target: { value: goal } });
    await user.selectOptions(select, agent.id);
    planning = { ...planning, revision: 13, title: "Updated title" };
    await act(async () => { await client.invalidateQueries(); });
    expect(field).toHaveValue(goal);
  }
  expect(actions).toEqual([]);
  await waitFor(() => expect(create).toBeEnabled());
  await user.click(create);
  const assignee = state === "completed" ? pixel.id : agent.id;
  await waitFor(() => expect(actions).toEqual([{ kind: "copy", item, revision: 12, assignee, goal }]));
});

it.each(["viewer", "no mention", "closed parent"])("withholds inapplicable comment actions for %s", async reason => {
  location.item = item;
  if (reason === "viewer") role = "viewer";
  status = reason === "closed parent" ? "failed" : "completed";
  planning = { revision: 12, originator: member, parent_id: item, parent_open: false };
  mapResponses(view => view === "comments" ? { items: [{ ...note, text: "Check again",
    mentioned_agents: reason === "no mention" ? [] : note.mentioned_agents }] } : undefined);
  show();
  expect(await screen.findByText("Check again")).toBeVisible();
  if (reason === "viewer") expect(screen.getByText(/^Mentions Pixel/)).toBeVisible();
  expect(screen.queryByRole("button", { name: /Continue as new work|Start again/ })).toBeNull();
  expect(screen.queryByText(/Choose Start again above/)).toBeNull();
});

it.each(["NyxID", "CMA", "connected", "waiting", "person's"])("describes comment timing for %s work", async kind => {
  location.item = item;
  status = kind === "waiting" ? "waiting" : "working";
  planning = { assignee: kind === "person's" ? person : editor, revision: 12 };
  const runtime = kind === "CMA" || kind === "connected" ? agent.runtime_id.slice(0, -1) + "1" : agent.runtime_id;
  mapResponses(view => {
    if (view === "agents") return { items: [{ ...agent, runtime_id: runtime, cma: kind === "CMA" }, pixel] };
    if (view === "comments") return { items: [note] };
  });
  show();
  expect(await screen.findByText(/For agents/)).toHaveTextContent(/For agents · Pixel/);
  expect(screen.queryByRole("button", { name: "Continue as new work" })).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Add comment" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(kind === "NyxID" ? "The agent reads this before it hands in its result."
    : kind === "person's" ? "People and later runs can read this comment."
    : "The agent reads this when it continues.")).toBeVisible();
});

it("searches a discussion and links to the matching comment without putting search text in the link", async () => {
  location.item = item;
  planning = { comment_count: 14 };
  const id = "cmt_00000000000000000000000000";
  mapResponses((view, params) => {
    if (view === "comments") return { items: params.get("q") === "方向" ? [
      { id, author: person, text: "方向一致", created_at: "2026-12-28T09:00:00Z" }] : [] };
  });
  show();
  const search = await screen.findByRole("searchbox", { name: "Search comments" });
  await userEvent.type(search, "方向{enter}");
  expect(await screen.findByText("方向一致")).toBeVisible();
  const link = screen.getByRole("link", { name: "Open at this comment" });
  expect(link.getAttribute("href")).toBe(`/assistant/workspaces?workspace=${workspace}&item=${item}&comment=${id}`);
});

it("opens the discussion at a linked comment on this item", async () => {
  location.item = item;
  location.comment = "cmt_00000000000000000000000001";
  planning = { comment_count: 14 };
  mapResponses((view, params) => {
    if (view === "comments" && params.get("from_comment_id") === location.comment && params.get("item") === item)
      return { items: [{ id: location.comment, author: person, text: "A linked note", created_at: "2026-12-28T09:00:00Z" }] };
  });
  show();
  expect(await screen.findByText("A linked note")).toBeVisible();
  expect(screen.getByRole("link", { name: "Show all comments" })).toHaveAttribute("href", `/assistant/workspaces?workspace=${workspace}&item=${item}`);
});

it("names the limit of the parent on the work map without requesting period estimates", async () => {
  location.map = "work";
  location.item = item;
  location.tree = true;
  const root = { ...entry, asks: [], handoffs: 0 };
  mapResponses(view => view === "work_tree" ? { as_of: position, partial: false, left_out: 0,
    root_id: item, agents: [], outside: [], items: [root,
      { ...root, id: item.slice(0, -1) + "7", key: "PR-44", parent_id: item,
        holds: ["limit"], used_up_limit: { reason: "spend_per_root", limit: "99", work_item_id: item } }] } : undefined);
  show();
  const label = await screen.findByText(/Spend limit for the whole goal/);
  expect(label).toHaveTextContent(entry.key);
  expect(label).toHaveTextContent("Waiting won’t free up room.");
  expect(seen.some(u => u.includes("view=period_use"))).toBe(false);
});

it("lands on a shared template preview even when the directory has no workspaces", async () => {
  firstVisit();
  const account = useAuthStore.getState().user!;
  useAuthStore.setState({ user: { ...account, capabilities: {
    ...account.capabilities!, enabled_features: [...(account.capabilities!.enabled_features ?? []), "assistant:workspace-templates"],
  } } });
  const token = "abcdef01".repeat(8);
  history.replaceState(null, "", templateLink(token));
  captureTemplateLink();
  onTestFinished(() => { clearTemplateLink(); history.replaceState(null, "", "/"); });
  const request = globalThis.__nyxidAssistantHttpMock!;
  const calls: unknown[] = [];
  globalThis.__nyxidAssistantHttpMock = args => {
    if (!args.endpoint.endsWith("/workspaces/templates")) return request(args);
    calls.push(JSON.parse(String(args.init.body)));
    return Response.json({ template_id: "66973522-e335-4028-98a3-ebeb9f9ee537", version: 2, shared_by: "Rae", computers: 0,
      content: {
        plan: { name: "Studio", key_prefix: "ST", coordinator: "chief", departments: [],
          agents: [{ ref: "chief", title: "Director", kind: "nyxbot", job: "Plan", instructions: "", needs: [], skills: [] }] },
        purpose: "Prepare reports", coordinating: [],
      } });
  };
  show();
  expect(await screen.findByText("Shared by Rae")).toBeVisible();
  expect(screen.getByRole("button", { name: "Use" })).toBeVisible();
  expect(screen.getByRole("button", { name: "Save a copy" })).toBeVisible();
  expect(window.location.hash).toBe("");
  expect(JSON.stringify(sessionStorage)).not.toContain(token);
  expect(calls).toEqual([{ action: "redeem", secret: token }]);
});

it("keeps the revision seen when assigning, reads a conflict once and waits for another choice", async () => {
  location.item = item;
  planning = { leader: person, revision: 9 };
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Assign work" }));
  const dialog = within(screen.getByRole("dialog"));
  await user.selectOptions(dialog.getByLabelText("Assign to"), agent.id);
  planning = { ...planning, revision: 10 };
  await act(() => client.invalidateQueries());
  const reads = () => seen.filter(path => path.includes("view=item&")).length;
  const before = reads();
  response = 412;
  refusal = "revision_mismatch";
  status = "completed";
  await user.click(dialog.getByRole("button", { name: "Assign work" }));
  expect(await screen.findByText("This work has changed and its current status is Completed.")).toBeVisible();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(reads()).toBe(before + 1);
  expect(actions).toEqual([{ kind: "assign", item, assignee: agent.id, revision: 9 }]);
});

it.each([
  ["en", "Remove from workspace", "The agent and its Sandbox stay in CMA."],
  ["zh-CN", "从工作区移除", "智能体和它的沙盒会保留在 CMA 中。"],
  ["zh-TW", "從工作區移除", "代理程式和它的沙箱會保留在 CMA 中。"],
] as const)("explains that the agent and Sandbox stay in CMA on removal in %s", async (language, remove, notice) => {
  role = "owner";
  enableIssues();
  mapResponses(view => {
    if (view === "workspace") return { ...place, agent_changes: true };
    if (view === "agents") return { items: [{ ...pixel, owner: person, cma: true, revision: 4 }] };
  });
  await appI18n.changeLanguage(language);
  try {
    show();
    fireEvent.click(await screen.findByRole("button", { name: remove }));
    expect(await screen.findByRole("dialog")).toHaveAccessibleDescription(expect.stringContaining(notice));
    expect(actions).toEqual([]);
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});

it.each(["admin", "member"])("removes one agent as a %s and only lets an admin bring it back", async effective => {
  role = effective;
  enableIssues();
  departments = [department];
  mapResponses(view => {
    if (view === "workspace") return { ...place, agent_changes: true, coordinator: pixel.id };
    if (view === "agents") {
      const removed = actions.length === 1;
      return { items: [{ ...agent, revision: 1 }, { ...pixel, owner: person, revision: removed ? 5 : 4,
        state: removed ? "archived" : "active",
        removed: removed ? { by: member, at: "2026-12-28T07:00:00Z", on_restore: "active" } : null }] };
    }
  });
  show();
  const user = userEvent.setup();
  const remove = await screen.findAllByRole("button", { name: "Remove from workspace" });
  expect(remove).toHaveLength(role === "member" ? 1 : 2);
  await user.click(remove.at(-1)!);
  const question = within(await screen.findByRole("dialog"));
  expect(question.getByText("This workspace will need a new coordinator.")).toBeVisible();
  expect(question.getByText("Editorial will need a new lead.")).toBeVisible();
  expect(question.getByText(/Active runs end and open work goes back/)).toBeVisible();
  expect(question.queryByText(/stay in CMA/)).toBeNull();
  expect(actions).toEqual([]);
  await user.click(question.getByRole("button", { name: "Remove from workspace" }));
  const list = await screen.findByText("Removed agents");
  expect(list.closest("details")).not.toHaveAttribute("open");
  await user.click(list);
  expect(screen.getByText(/Removed by Taylor on/)).toBeVisible();
  expect(actions).toEqual([{ kind: "remove_agent", agent: pixel.id, revision: 4 }]);
  if (role === "member") {
    expect(screen.queryByText("Bring back")).toBeNull();
    return;
  }
  await user.click(screen.getByRole("button", { name: "Bring back" }));
  const back = within(await screen.findByRole("dialog"));
  expect(back.getByText(/Its computer may have to share it again/)).toBeVisible();
  await user.click(back.getByRole("button", { name: "Bring back" }));
  await waitFor(() => expect(screen.queryByText("Removed agents")).toBeNull());
  expect(actions[1]).toEqual({ kind: "restore_agent", agent: pixel.id, revision: 5 });
});

it.each([false, true])("requires the workspace capability and guild feature for removal (capability %s)", async supported => {
  role = "owner";
  if (!supported) enableIssues();
  mapResponses(view => {
    if (view === "workspace") return { ...place, agent_changes: supported };
    if (view === "agents") return { items: [{ ...agent, revision: 3, name: "Page agent" }] };
  });
  show();
  await screen.findByText("Page agent");
  expect(screen.queryByText("Remove from workspace")).toBeNull();
});

const connectedSetup = { model: "GPT-6.3 Astra", effort: "xhigh", permission: "full_access", future: "ignored" };
const connectedLine = "GPT-6.3 Astra · Extra high · Full access";

it.each([true, false])("shows the agent setup below its computer in the Team map and tree (%s)", async tree => {
  location.map = "team";
  if (tree) location.tree = true;
  mapResponses(view => {
    if (view === "team") return { ...mapTeam, departments: [], agents: [
      chief, { ...mapLead, department_ids: [], department_count: 0 },
    ] };
    if (view === "agents") return { items: [
      { ...chief, computer: "Studio", runs_with: connectedSetup },
      { ...pixel, extensions: { "nyxid.ai/runs_with": connectedSetup } },
    ] };
  });
  show();
  const card = (await screen.findByText("Atlas")).closest("article")!;
  const line = within(card).getByTitle(connectedLine);
  expect(line).toHaveClass("truncate", "text-text-tertiary");
  expect(line).toHaveTextContent(connectedLine);
  expect(card).toHaveTextContent(/Studio.*GPT-6.3 Astra/);
  expect(screen.getAllByTitle(connectedLine)).toHaveLength(1);
  expect(screen.queryByText(/ignored/)).toBeNull();
});

it("joins Work map workers and question recipients to their own setup by ID", async () => {
  location.map = "work";
  location.item = item;
  mapResponses(view => {
    if (view === "agents") return { items: [
      { ...pixel, runs_with: { permission: "read_only" } },
      { ...agent, runs_with: connectedSetup },
    ] };
    if (view === "work_tree") return {
      as_of: position, partial: false, left_out: 0, root_id: item, agents: [mapAgent, mapLead], outside: [],
      items: [{ ...entry, assignee: editor, asks: [{ kind: "review", to: lead }], handoffs: 0 }],
    };
  });
  show();
  expect((await screen.findByTitle(connectedLine)).closest("article")).toHaveTextContent(entry.title);
  expect(screen.getByTitle("Read only").closest("article")).toHaveTextContent(pixel.name);
});

it("shows current setup for agent costs, event actors and recipients in Activity", async () => {
  activityPage((view, params) => {
    if (view === "agents") return Response.json({ items: [
      { ...agent, runs_with: connectedSetup }, { ...pixel, runs_with: { effort: "persistent" } },
    ] });
    if (view === "usage" && params.get("by") === "agent") return Response.json({
      counted_since: "2026-01-01T00:00:00Z",
      items: [{ id: agent.id, name: "Editor", runs: "1", runs_of_unknown_cost: "0" }],
    });
    if (view === "activity") return Response.json({ items: [
      { position, time: "2026-12-24T00:00:00Z", kind: "started", actor: editor },
      { position: next, time: "2026-12-24T00:01:00Z", kind: "assigned", actor: person, target: lead },
    ] });
  });
  await waitFor(() => expect(screen.getAllByTitle(connectedLine)).toHaveLength(2));
  const events = screen.getByRole("list");
  expect(within(events).getByTitle(connectedLine).closest("li")).toHaveTextContent("Editor");
  expect(within(events).getByTitle("persistent").closest("li")).toHaveTextContent("Pixel");
});

it("shows setup in the agent list and selected agent details without repeating the shared model", async () => {
  mapResponses(view => view === "agents" ? { items: [
    { ...agent, runs_with: connectedSetup, model: connectedSetup.model }, pixel,
  ] } : undefined);
  show();
  expect(await screen.findByTitle(connectedLine)).toBeVisible();
  expect(screen.queryByText(connectedSetup.model)).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Create work" }));
  const dialog = within(screen.getByRole("dialog"));
  await userEvent.selectOptions(dialog.getByLabelText("Assign to"), agent.id);
  expect(dialog.getByTitle(connectedLine)).toBeVisible();
  await userEvent.selectOptions(dialog.getByLabelText("Assign to"), pixel.id);
  expect(dialog.queryByTitle(connectedLine)).toBeNull();
});

it("keeps unknown efforts, ignores bad and extra fields and omits empty agent setups", async () => {
  const efforts = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent", "future"];
  const labels = ["none", "minimal", "Low", "Medium", "High", "Extra high", "Maximum", "ultra", "persistent", "future"];
  const setups = [...efforts.map(effort => ({ effort, model: 42, permission: "root", extra: "private" })),
    undefined, {}, { extra: "private" }, { model: " ", effort: false }, "bad"];
  mapResponses(view => view === "agents" ? { items: setups.map((runs_with, i) => ({
    ...agent, id: "agt_" + String(i).padStart(26, "0"), name: "Agent " + i, runs_with,
  })) } : undefined);
  show();
  expect(await screen.findByText("Agent 14")).toBeVisible();
  for (const label of labels) expect(screen.getByTitle(label)).toHaveTextContent(label);
  expect(screen.queryByText(/private|root|undefined|·\s+·/)).toBeNull();
  expect(document.querySelectorAll("bdi.truncate[title]")).toHaveLength(labels.length);
});

it.each([
  ["en", "Default model · Maximum · Ask every time", "Extra high · Read only"],
  ["zh-CN", "默认模型 · 最高 · 每次询问", "超高 · 只读"],
  ["zh-TW", "預設模型 · 最高 · 每次詢問", "超高 · 唯讀"],
])("localizes setup without revealing a default model in %s", async (language, first, second) => {
  await appI18n.changeLanguage(language);
  try {
    mapResponses(view => view === "agents" ? { items: [
      { ...agent, runs_with: { model: "private", default_model: true, effort: "max", permission: "ask" } },
      { ...pixel, runs_with: { effort: "xhigh", permission: "read_only" } },
    ] } : undefined);
    show();
    expect(await screen.findByTitle(first)).toHaveTextContent(first);
    expect(screen.getByTitle(second)).toHaveTextContent(second);
    expect(screen.queryByText(/private/)).toBeNull();
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});

it.each([
  ["woken", "The agent can continue now with the new text."],
  ["told", "The agent was sent the new text."],
  ["restarted", "The agent started again with the new text."],
  ["next_start", "The new text was saved."],
])("reports the confirmed edit effect %s", async (code, message) => {
  status = "working";
  delivery = "told";
  effect = code;
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  expect(await screen.findByText(message)).toBeVisible();
});

it("uses the live team when the directory still shows a returning agent offline", async () => {
  let offline = true;
  boardResponses(() => [boardWork(3, { assignee: editor, holds: ["capacity"], priority: "normal" }),
    boardWork(4, { assignee: editor })], view => {
    if (view === "agents") return { items: [{ ...agent, may_start: { allowed: false, obstacles: ["offline"] } }] };
    if (view === "team" && offline) return { ...mapTeam, agents: [{ ...mapAgent, offline }] };
  });
  await showBoard(true);
  await waitFor(() => expect(lane("To do").getAllByText("Stuck")).toHaveLength(2));
  offline = false;
  seen.length = 0;
  changed([moved]);
  expect(await lane("To do").findByText(/Number 1 in line at Editor .*working on PR-2/)).toBeVisible();
  expect(lane("To do").queryAllByText(/Stuck|Offline|administrator to reassign/)).toHaveLength(0);
  expect(views()).toEqual(["queued", "team", "waits", "working"]);
});

it("keeps an unavailable agent marked when another task moves on the live board", async () => {
  let movedTask = false;
  boardResponses(() => [], (view, params) => {
    if (view === "agents") return { items: [{ ...agent, enabled: false }] };
    if (view === "work") {
      const rows = [boardWork(1, { status: movedTask ? "working" : "queued" }), boardWork(3, { assignee: editor })];
      return { as_of: movedTask ? next : position, items: rows.filter(row => row.status === params.get("status")) };
    }
  });
  await showBoard(true);
  expect(await lane("To do").findByText("Stuck")).toBeVisible();
  movedTask = true;
  changed([moved]);
  expect(await lane("In progress").findByText("Task 1")).toBeVisible();
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(lane("To do").queryByText("Stuck")).toBeVisible();
  expect(lane("To do").getByText("The assigned agent is unavailable.")).toBeVisible();
});

it("keeps a stuck card without reassignment or advice in a stopped workspace", async () => {
  role = "admin";
  boardResponses(() => [boardWork(8, { status: "waiting", waiting_for: { type: "children" }, assignee: editor })],
    view => view === "workspace" ? { ...place, stopped } : undefined);
  await showBoard(true);
  const waiting = lane("Waiting");
  expect(await waiting.findByText("Stuck")).toBeVisible();
  expect(waiting.queryByRole("button", { name: "Give it to somebody else" })).toBeNull();
  expect(waiting.queryByText(/administrator to reassign/)).toBeNull();
});

it("hides Continue now on the board for a pause without a run and a schedule from an older server", async () => {
  role = "admin";
  boardResponses(() => [
    boardWork(1, { status: "waiting", waiting_for: { type: "time", until: "2099-01-01T08:00:00Z" }, can_continue_now: false }),
    boardWork(2, { not_before: "2099-01-01T08:00:00Z" }),
  ]);
  await showBoard(true);
  expect(await lane("Waiting").findByText(/Waits until .*2099/)).toBeVisible();
  expect(await lane("To do").findByText(/can start no earlier than .*2099/)).toBeVisible();
  expect(screen.queryAllByRole("button", { name: "Continue now" })).toHaveLength(0);
});

it.each([false, undefined])("hides Continue now on the item page when the server reports %s", async allowed => {
  location.item = item;
  status = "waiting";
  planning = { originator: member, revision: 7, can_continue_now: allowed,
    waiting_for: { type: "time", until: "2099-01-01T08:00:00Z" } };
  show();
  expect(await screen.findByText("Goal")).toBeVisible();
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(screen.queryByRole("button", { name: "Continue now" })).toBeNull();
});

it("explains the deepest wait, groups waiting work and offers only guarded repairs", async () => {
  role = "admin";
  const rows = [
    boardWork(1, { status: "waiting", waiting_for: { type: "children" } }),
    boardWork(2, { parent_id: boardWork(1).id, holds: ["blocked"], blocked_by: [boardWork(3).id] }),
    boardWork(3, { assignee: editor, can_continue_now: true, holds: ["not_before", "blocked"], not_before: "2099-06-20T08:30:00Z" }),
    boardWork(4, { holds: ["not_before"] }),
    boardWork(5, { status: "waiting", can_continue_now: true, waiting_for: { type: "time", until: "2099-06-20T08:30:00Z" } }),
    boardWork(6, { status: "waiting", waiting_for: { type: "children" }, assignee: editor }),
    boardWork(7, { status: "waiting", waiting_for: { type: "asks" } }),
    boardWork(8, { status: "working", ...ownJob, service_wait: { ...ownJob.service_wait, since: daysAgo(1), item: boardWork(8).id } }),
    boardWork(9, { holds: ["blocked"], blocked_by: [boardWork(6).id] }),
  ];
  boardResponses(() => rows);
  await showBoard(true);
  const waiting = lane("Waiting");
  expect(await waiting.findByText(/Waits for PR-3 .*Editor.*can start no earlier than .*2099/)).toBeVisible();
  expect(lane("To do").getByText(/Work can start no earlier than .*2099/)).toBeVisible();
  expect(waiting.getByText(/at least 6 min/)).toBeVisible();
  expect(waiting.getByText("Stuck")).toBeVisible();
  expect(lane("To do").getByText(/Waits for PR-6 .*No open parts remain/)).toBeVisible();
  expect(lane("To do").queryByText("Stuck")).toBeNull();
  expect(lane("In progress").getByText("Stuck")).toBeVisible();
  expect(lane("To do").getAllByRole("button", { name: "Continue now" })).toHaveLength(1);
  expect(views().filter(view => view === "team" || view === "waits")).toEqual(["team", "waits"]);
  expect(views()).not.toContain("item");
  for (const status of ["backlog", "queued", "working", "waiting", "in_review", "completed", "failed", "canceled", "rejected"]) {
    expect(views().filter(view => view === status)).toHaveLength(1);
  }
  expect(seen.filter(url => new URL(url, "http://localhost").searchParams.get("may_start_for")?.startsWith("wrk_"))).toHaveLength(0);
  await userEvent.click(waiting.getByRole("button", { name: "Group by reason" }));
  expect(waiting.getAllByRole("heading", { level: 3 }).map(x => x.textContent))
    .toEqual(["Needs somebody", "Stuck", "Waits for other work", "Waits for a time"]);
  await userEvent.click(waiting.getByRole("button", { name: "Give it to somebody else" }));
  expect(await screen.findByRole("dialog")).toHaveTextContent("Reassign work");
  await userEvent.keyboard("{Escape}");
  await userEvent.click(waiting.getByRole("button", { name: "Continue now" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "continue_now", item: rows[4]!.id, revision: 1 }]));
});

it.each(["work", "review", "check", "run"])("offers no reassignment or advice for stuck workflow work (%s)", async kind => {
  role = "admin";
  const { info } = workflowExamples(workspace).runs[0]!;
  boardResponses(() => [boardWork(8, { status: "waiting", waiting_for: { type: "children" }, assignee: editor,
    ...kind === "run" ? { contract: { ...info, head: info.head.number } }
      : { step: { run_item_id: item, kind, number: 1, name: "Step" } } })]);
  await showBoard(true);
  const waiting = lane("Waiting");
  expect(await waiting.findByText("Stuck")).toBeVisible();
  expect(waiting.queryByRole("button", { name: "Give it to somebody else" })).toBeNull();
  expect(waiting.queryByText(/administrator to reassign/)).toBeNull();
});

it.each([null, "0000000000000000002"])("requires a common position across all open pages, including working at %s", async as_of => {
  boardResponses(() => [boardWork(8, { status: "waiting", waiting_for: { type: "children" } })], (_, params) => {
    if (params.get("status") === "working") return params.has("cursor")
      ? { items: [], as_of } : { items: [], as_of: position, next_cursor: "more" };
  });
  await showBoard(true);
  expect(await lane("Waiting").findByText("Task 8")).toBeVisible();
  await waitFor(() => expect(views().filter(view => view === "working")).toHaveLength(2));
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(lane("Waiting").queryByText(/No open parts|Stuck/)).toBeNull();
});

it("keeps a partial list from proving no parts and uses an ask’s actual age", async () => {
  boardResponses(() => [boardWork(9, { status: "waiting", waiting_for: { type: "children" } }),
    boardWork(10, { status: "waiting", waiting_for: { type: "asks" } })], (name, params) => {
    if (params.get("status") === "backlog") return { items: [], next_cursor: "again" };
    if (name === "waits") return { items: [{ item: boardWork(10).id, kind: "question", to: person, created_at: new Date(Date.now() - 86_410_000).toISOString() }] };
  });
  await showBoard(true);
  expect(await lane("Needs you").findByText(/Waiting for you.*1 d/)).toBeVisible();
  expect(lane("Waiting").queryByText("Stuck")).toBeNull();
  expect(screen.queryByRole("button", { name: "Give it to somebody else" })).toBeNull();
});

it("uses the full queue before filtering and names the team’s current work", async () => {
  const queued = { assignee: editor, holds: ["capacity"], priority: "normal" };
  boardResponses(() => [boardWork(4, queued), boardWork(1, queued),
    boardWork(3, { ...queued, holds: ["blocked", "capacity"] })]);
  await showBoard(true);
  expect(await lane("To do").findByText(/Number 2 in line at Editor .*working on PR-2/)).toBeVisible();
  await userEvent.selectOptions(screen.getByRole("combobox", { name: "Goal" }), boardWork(4).id);
  expect(lane("To do").queryByText("Task 1")).toBeNull();
  expect(lane("To do").getByText(/Number 2 in line at Editor .*working on PR-2/)).toBeVisible();
});

it.each([
  ["zh-CN", /工作最早可于.*2099.*开始/, "智能体现在可以按新内容继续工作。"],
  ["zh-TW", /工作最早可於.*2099.*開始/, "代理程式現在可以依新內容繼續工作。"],
] as const)("uses workspace copy for scheduled work in %s", async (language, start, woken) => {
  await appI18n.changeLanguage(language);
  try {
    location.item = item;
    planning = { not_before: "2099-01-01T08:00:00Z" };
    show();
    expect(await screen.findByText(start)).toBeVisible();
    expect(appI18n.t("The agent can continue now with the new text.", { ns: "app" })).toBe(woken);
  } finally {
    cleanup();
    await appI18n.changeLanguage("en");
  }
});

it("hides Continue now at each planned start while the board stays open", async () => {
  role = "admin";
  await liveBoard();
  const rows = [1, 2].map(n => boardWork(n, { can_continue_now: true,
    not_before: new Date(Date.now() + n * 2000).toISOString() }));
  mapResponses((view, params) => view === "work" && params.get("status") === "queued"
    ? { as_of: next, items: rows } : undefined);
  changed([moved]);
  const buttons = () => screen.queryAllByRole("button", { name: "Continue now" });
  await tickWorkspace(1000);
  expect(buttons()).toHaveLength(2);
  await tickWorkspace(1000);
  expect(buttons()).toHaveLength(1);
  await tickWorkspace(2000);
  expect(buttons()).toHaveLength(0);
});

const pausedWork = () => boardWork(1, { status: "waiting", originator: member, revision: 7, can_continue_now: true,
  waiting_for: { type: "time", until: "2099-01-01T08:00:00Z" } });

it("keeps continued work visible when To do has never loaded and the refresh fails", async () => {
  role = "admin";
  const paused = pausedWork();
  boardResponses(() => [paused], (view, params) => {
    if (view === "work" && (params.get("status") === "queued" || actions.length)) {
      return Response.json({}, { status: 503 });
    }
  });
  await showBoard(true);
  await waitFor(() => expect(client.isFetching()).toBe(0), { timeout: 3000 });
  const work = ["assistant-workspaces", "first", getAssistantIdentityRevision(), workspace, "work", undefined];
  expect(client.getQueryData([...work, undefined])).toMatchObject({ pages: [{ items: [] }] });
  expect(client.getQueryData([...work, { status: "queued" }])).toBeUndefined();
  await userEvent.click(lane("Waiting").getByRole("button", { name: "Continue now" }));
  await waitFor(() => expect(client.isMutating()).toBe(0), { timeout: 3000 });
  expect(lane("To do").getByText(/Waiting for capacity/)).toBeVisible();
  expect(client.getQueryData([...work, { status: "waiting" }])).toMatchObject({ pages: [{ items: [
    { id: paused.id, status: "queued", revision: 8 },
  ] }] });
});

it("ignores a delayed Continue now response after a live move to In progress", async () => {
  role = "admin";
  let row = pausedWork();
  boardResponses(() => [row], (view, params) => {
    if (view === "work" && actions.length && ["queued", "completed"].includes(params.get("status") ?? "")) {
      return Response.json({}, { status: 503 });
    }
  });
  await showBoard(true);
  await waitFor(() => expect(client.isFetching()).toBe(0));
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = async args => {
    const response = request(args);
    if (args.init.method === "POST") await pending;
    return response;
  };
  await userEvent.click(lane("Waiting").getByRole("button", { name: "Continue now" }));
  expect(actions).toEqual([{ kind: "continue_now", item: row.id, revision: 7 }]);
  vi.useFakeTimers();
  onTestFinished(() => { vi.useRealTimers(); });
  row = boardWork(1, { status: "working", revision: 9 });
  changed([{ ...moved, from: "waiting" }]);
  await tickWorkspace(300);
  expect(lane("In progress").getByText(row.title)).toBeVisible();
  release();
  await tickWorkspace(1100);
  expect(client.isMutating()).toBe(0);
  expect(lane("In progress").getByText(row.title)).toBeVisible();

  seen.length = 0;
  row = boardWork(1, { status: "completed", revision: 10 });
  changed([{ ...moved, from: "working", status: "completed" }], "0000000000000000003");
  await tickWorkspace(3000);
  expect(views()).toContain("working");
  expect(views()).not.toContain("queued");
  expect(lane("In progress").queryByText(row.title)).toBeNull();
  expect(lane("To do").queryByText(/Waiting for capacity/)).toBeNull();
  const key = ["assistant-workspaces", "first", getAssistantIdentityRevision(), workspace];
  expect(client.getQueryData([...key, "work", undefined, { status: "queued" }])).toMatchObject({ pages: [{ items: [] }] });
  expect(client.getQueryData([...key, "item", row.id, undefined])).toBeUndefined();
});

it.each(["work", "parts", "item"])("ignores Continue now when a cached %s read is newer", async view => {
  role = "admin";
  const paused = pausedWork();
  boardResponses(() => [paused]);
  await showBoard(true);
  const key = ["assistant-workspaces", "first", getAssistantIdentityRevision(), workspace];
  const newer = { ...paused, status: "working", revision: 9 };
  const detail = [...key, "item", paused.id, undefined];
  client.setQueryData(detail, view === "item" ? newer : paused);
  const list = view === "parts" ? [...key, "parts", item, undefined] : [...key, "work", undefined, { q: "notes" }];
  const pages = [{ items: [paused] }, { items: view === "item" ? [] : [newer] }];
  client.setQueryData(list, { pages });
  await userEvent.click(lane("Waiting").getByRole("button", { name: "Continue now" }));
  await waitFor(() => expect(client.isMutating()).toBe(0));
  expect(client.getQueryData(list)).toEqual({ pages });
  expect(client.getQueryData(detail)).toEqual(view === "item" ? newer : paused);
});

it("keeps continued work in To do when both queued reads fail and Waiting refreshes", async () => {
  role = "admin";
  const paused = pausedWork();
  let failures = 0;
  boardResponses(() => actions.length ? [] : [paused], (view, params) => {
    if (view === "work" && params.get("status") === "queued" && actions.length && failures < 2) {
      failures++;
      return Response.json({}, { status: 503 });
    }
  });
  await showBoard(true);
  await waitFor(() => expect(client.isFetching()).toBe(0));
  const work = ["assistant-workspaces", "first", getAssistantIdentityRevision(), workspace, "work", undefined];
  const queued = [...work, { status: "queued" }];
  expect(client.getQueryData(queued)).toMatchObject({ pages: [{ items: [] }] });
  const filtered = ["root", "agent", "department", "q"].map(name => [...work, { status: "queued", [name]: "other" }]);
  for (const key of filtered) client.setQueryData(key, { pages: [{ items: [] }] });
  const waiting = [...work, { status: "waiting", q: "notes" }];
  const sibling = boardWork(2, { status: "waiting", revision: 9 });
  client.setQueryData(waiting, { pages: [{ items: [paused] }, { items: [sibling] }] });
  await userEvent.click(lane("Waiting").getByRole("button", { name: "Continue now" }));
  await waitFor(() => expect(failures).toBe(2), { timeout: 3000 });
  await waitFor(() => expect(client.isMutating()).toBe(0));
  expect(lane("To do").getByText(/Waiting for capacity/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Continue now" })).toBeNull();
  expect(client.getQueryData(queued)).toMatchObject({ pages: [{ items: [
    { id: paused.id, status: "queued", revision: 8, holds: ["capacity"] },
  ] }] });
  expect(client.getQueryData([...work, { status: "waiting" }])).toMatchObject({ pages: [{ items: [] }] });
  expect(client.getQueryData(waiting)).toMatchObject({ pages: [{ items: [] }, { items: [sibling] }] });
  for (const key of filtered) expect(client.getQueryData(key)).toMatchObject({ pages: [{ items: [] }] });
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(lane("To do").queryByText(/Waiting for capacity/)).toBeNull());
  expect(client.getQueryData(queued)).toMatchObject({ pages: [{ items: [] }] });
});

it.each(["board", "item"])("shows the confirmed hold on the %s if the refresh after Continue now fails", async view => {
  role = "admin";
  planning = { originator: member, revision: 7, can_continue_now: true, not_before: "2099-01-01T08:00:00Z" };
  if (view === "board") {
    boardResponses(() => [boardWork(1, planning)]);
    await showBoard(true);
  } else {
    location.item = item;
    show();
  }
  const button = await screen.findByRole("button", { name: "Continue now" });
  const key = ["assistant-workspaces", "first", getAssistantIdentityRevision(), workspace];
  const id = view === "board" ? boardWork(1).id : item;
  const search = [...key, "work", undefined, { q: "notes" }];
  const sibling = boardWork(2);
  client.setQueryData(search, { pages: [{ items: [sibling] }, { items: [{ ...entry, id, revision: 7 }] }] });
  const detail = [...key, "item", id, undefined];
  const read = view === "board" ? "work" : "item";
  mapResponses(name => name === read ? Response.json({}, { status: 503 }) : undefined);
  await userEvent.click(button);
  await waitFor(() => expect(actions).toHaveLength(1));
  await waitFor(() => expect(client.isMutating()).toBe(0), { timeout: 3000 });
  expect(screen.queryByRole("button", { name: "Continue now" })).toBeNull();
  expect(screen.queryByText(/Work can start no earlier/)).toBeNull();
  expect(screen.getByText(/Waiting for capacity/)).toBeVisible();
  expect(client.getQueryData(search)).toMatchObject({ pages: [
    { items: [sibling] }, { items: [{ id, revision: 8, holds: ["capacity"] }] },
  ] });
  expect(client.getQueryData(detail)).toMatchObject({ id, revision: 8, holds: ["capacity"] });
});

it.each([
  ["queued", { not_before: "2099-01-01T08:00:00Z" }],
  ["waiting", { waiting_for: { type: "time", until: "2099-01-01T08:00:00Z" } }],
] as const)("continues %s work from its item page at the displayed revision", async (state, fields) => {
  location.item = item;
  status = state;
  planning = { ...fields, originator: member, revision: 7, can_continue_now: true };
  show();
  await userEvent.click(await screen.findByRole("button", { name: "Continue now" }));
  await waitFor(() => expect(actions).toEqual([{ kind: "continue_now", item, revision: 7 }]));
});

it.each([
  [403, "refused", "You don’t have access to this workspace or action."],
  [409, "invalid_state", "This action is unavailable at the current stage of work."],
] as const)("keeps the %i refusal when refresh removes the scheduled card", async (code, reason, message) => {
  role = "admin";
  response = code;
  refusal = reason;
  boardResponses(() => actions.length ? [] : [boardWork(1, { not_before: "2099-01-01T08:00:00Z", can_continue_now: true })]);
  await showBoard(true);
  await userEvent.click(await screen.findByRole("button", { name: "Continue now" }));
  await waitFor(() => expect(screen.queryByText("Task 1")).toBeNull());
  expect(screen.getByText(message)).toBeVisible();
});

it.each(["failed", "decision"])("clears the saved edit notice after refresh to %s", async state => {
  status = "working";
  delivery = "told";
  effect = "next_start";
  const dialog = await openEdit();
  await userEvent.type(dialog.getByLabelText("Goal"), " again");
  await userEvent.click(dialog.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  status = state === "decision" ? "waiting" : "failed";
  planning = { ...planning, revision: 8, waiting_for: state === "decision" ? { type: "decision" } : undefined };
  await act(() => client.invalidateQueries());
  await waitFor(() => expect(screen.queryByText(/The new text was saved|The agent will get the new text/)).toBeNull());
});

function showPlanDecision(scenario?: "last" | "contract_graph" | "contract_version" | "missing version") {
  enableWorkflows();
  role = "owner";
  location.item = item;
  status = "waiting";
  const { runs } = workflowExamples(workspace);
  const current = runs[0]!;
  const node = current.graph.nodes.at(-1)!;
  node.work_item_id = item;
  node.ask_id = "ask_00000000000000000000000000";
  const version = { ...reviewedHarness.version, contract_id: current.info.contract_id };
  current.graph.contract.hash = version.hash;
  const step = version.outline.steps.find(s => s.number === 17)!;
  node.options = scenario === "last" ? ["Stop", "Build it"] : step.options;
  node.step = step.number;
  node.ordered_in = 16;
  node.subject = { of: "1" };
  for (const [index, name] of ["Check risk", "Passed check", "Other result"].entries()) {
    current.graph.nodes.push({ id: name, number: index + 10, name, kind: "check", wave: 2, state: "done",
      subject: { of: index === 2 ? "2" : "1" }, outcome: index === 1 ? "passed" : "failed" });
  }
  planning = { revision: 2, step: { run_item_id: current.info.work_item_id, number: node.number,
    step: step.number, version: 1, kind: "decide", name: node.name } };
  askKind = "question";
  questionFields = { closed: true, choices: node.options, text: "First line\nSecond line" };
  const original = globalThis.__nyxidAssistantHttpMock!;
  const sent: unknown[] = [];
  globalThis.__nyxidAssistantHttpMock = request => {
    if (sent.length && scenario && request.endpoint.includes("view=" + scenario)) return Response.json({}, { status: 500 });
    if (request.endpoint.includes("view=built_in_contracts")) return Response.json({ items: [] });
    if (request.endpoint.includes("view=contract_graph")) return Response.json(current.graph);
    if (request.endpoint.includes("view=contract_version")) return scenario === "missing version"
      ? Response.json({}, { status: 404 }) : Response.json(version);
    if (request.init.method === "POST") {
      sent.push(JSON.parse(String(request.init.body)).action);
      return Response.json({ error: "invalid_request", problems: [{ path: "/answer/note", reason: "invalid_value" }] }, { status: 422 });
    }
    return original(request);
  };
  show();
  return { node, sent };
}

it("keeps failed checks in the question and dialog without the version", async () => {
  showPlanDecision("missing version");
  expect(await screen.findByText(/Check failed: .*Check risk/)).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Answer" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(/Check failed: .*Check risk/)).toBeVisible();
  expect(dialog.queryByText(/Other result|Passed check|Continues with/)).toBeNull();
  expect(dialog.queryByRole("textbox")).toBeNull();
});

it("keeps the continuation on the last plan question without offering another plan or note", async () => {
  showPlanDecision("last");
  expect(await screen.findByText(/Continues with .*Build it/)).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Answer" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(/Continues with .*Build it/)).toBeVisible();
  expect(dialog.queryByRole("button", { name: "Plan again" })).toBeNull();
  expect(dialog.queryByRole("textbox")).toBeNull();
});

it.each(["contract_graph", "contract_version"] as const)("retries a refused note after the %s refresh fails", async view => {
  const { node, sent } = showPlanDecision(view);
  await screen.findByText(/Continues with .*Build it/);
  await userEvent.click(screen.getByRole("button", { name: "Answer" }));
  const dialog = within(screen.getByRole("dialog"));
  await userEvent.click(dialog.getByRole("button", { name: "Plan again" }));
  fireEvent.change(dialog.getByRole("textbox"), { target: { value: "Keep this" } });
  const answer = dialog.getByRole("button", { name: "Answer" });
  await userEvent.click(answer);
  await dialog.findByText("Check your answer and try again.");
  await waitFor(() => expect(dialog.queryByText(/Continues with/)).toBeNull());
  expect(dialog.getByRole("textbox", { name: /Note to the planner/ })).toHaveValue("Keep this");
  await userEvent.click(answer);
  const action = { kind: "answer", ask: node.ask_id, text: "Plan again", note: "Keep this" };
  await waitFor(() => expect(sent).toEqual([action, action]));
});

it("marks only failed checks for this decision, keeps a refused note and drops it on another choice", async () => {
  const { node, sent } = showPlanDecision();
  expect(await screen.findByText(/Check failed: .*Check risk/)).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Answer" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(/Check failed: .*Check risk/)).toBeVisible();
  expect(dialog.queryByText(/Other result|Passed check/)).toBeNull();
  expect(dialog.getByText(/First line/).textContent).toBe("First line\nSecond line");
  await userEvent.click(dialog.getByRole("button", { name: "Plan again" }));
  const note = dialog.getByRole("textbox", { name: /Note to the planner/ });
  fireEvent.change(note, { target: { value: "x".repeat(2001) } });
  const answer = dialog.getByRole("button", { name: "Answer" });
  expect(answer).toBeDisabled();
  fireEvent.change(note, { target: { value: "Keep this" } });
  await userEvent.click(answer);
  expect(await dialog.findByText("Check your answer and try again.")).toBeVisible();
  expect(note).toHaveValue("Keep this");
  expect(sent).toEqual([{ kind: "answer", ask: node.ask_id, text: "Plan again", note: "Keep this" }]);
  await userEvent.click(dialog.getByRole("button", { name: "Build it" }));
  expect(dialog.queryByRole("textbox")).toBeNull();
  await userEvent.click(answer);
  await waitFor(() => expect(sent[1]).toEqual({ kind: "answer", ask: node.ask_id, text: "Build it" }));
});

it("shows the stopped run's open points and earlier merges on its work item", async () => {
  enableWorkflows();
  location.item = item;
  const { info, graph } = workflowExamples(workspace).runs[0]!;
  graph.run!.work_item_id = item;
  graph.run!.state = "stopped";
  graph.nodes[0]!.evidence = { kind: "work", values: { link: "https://github.com/sample/project/pull/7" } };
  planning = { contract: { ...info, state: "stopped", head: info.head.number }, result: {
    summary: "Stopped", open_points: [{ step: "Review", findings: "Check the result", reason: "Missing input",
      report: "Not ready", commit: "a".repeat(40) }], merges: [{ step: "Earlier change" }],
  } };
  mapResponses(view => view === "contract_graph" ? graph : undefined);
  show();
  expect(await screen.findByText("Open points")).toBeVisible();
  await waitFor(() => expect(screen.getByText("aaaaaaaaaa").closest("a"))
    .toHaveAttribute("href", "https://github.com/sample/project/commit/" + "a".repeat(40)));
  for (const text of ["Check the result", "Missing input", "Not ready", "aaaaaaaaaa", "Earlier merges", "Earlier change"]) {
    expect(screen.getByText(text)).toBeVisible();
  }
});
