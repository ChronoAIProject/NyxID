import { focusManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { z } from "zod";
import { cmaQueryKeys } from "@/hooks/use-assistant-cma-sandboxes";
import { accountKey, useWorkspaceChange, useWorkspacePages } from "@/hooks/use-assistant-workspaces";
import { changes, workspaceRefresh } from "@/hooks/workspace-refresh";
import { appI18n } from "@/i18n";
import { getAssistantIdentityRevision, transitionAssistantIdentity } from "@/lib/assistant/identity";
import { connection } from "@/schemas/assistant_workspaces";
import { useAuthStore } from "@/stores/auth-store";
import { PersonalWorkspaceAgents } from "./workspace-agents";
import { CmaAgentsButton, WorkspaceCmaAgents } from "./workspace-cma-agents";
import { catalog, type places, type Progress, type Review } from "./workspace-cma-creation";

const base = "/assistant/nyxagent/workspaces/cma-creations";
const workspace = "wsp_00000000000000000000000000";
const destination = { workspace, workspace_name: "Studio", payer: "self", connects: true } as const;
const started_at = "2030-01-01T10:00:00Z";
const expiry = "2030-01-08T10:00:00Z";
const running: Progress = {
  check_first: false, slot_reason: null, workspace, name: "Writer", job: "job", revision: 1, started_at, elapsed_seconds: 18,
  status: "running", step: "cma_agent", phase: "sandbox_startup", can_cancel: true, poll_after_seconds: 2,
  permission: "none", login_url: null, action: null, reason: null, agent_id: null, registration_id: null, expires_at: null,
};
const ready: Progress = { ...running, status: "ready", step: "cma_registration", phase: null, elapsed_seconds: 30,
  permission: "granted", agent_id: "agent", registration_id: "registration", expires_at: expiry, poll_after_seconds: null, can_cancel: false };
const waiting: Progress = { ...running, status: "waiting", action: "review", agent_id: "agent", step: "cma_permission",
  phase: null, poll_after_seconds: null, reason: "permission_expired" };
const place = (name: string) => ({
  parent: { kind: "workspace" as const, sandbox_id: "box", workspace_id: name },
  label: name, blocked_by: [] as string[], review: "use-" + name,
});
const client = new QueryClient();
let catalogData: z.infer<typeof catalog>;
let choices: z.infer<typeof places>["choices"];
let details: Extract<Review, { session_only: false }>;
let current: Progress;
let deletedOnReview: boolean;
let jobs: Progress[];
let reads: string[];
let writes: { path: string; body: unknown; key: string | null }[];
let post: () => Response | Promise<Response>;
const button = (name: string) => screen.getByRole("button", { name });
const create = () => button("Create and link agent");
const radio = (name: RegExp) => screen.getByRole("radio", { name });

/** As on the workspace page: the button is elsewhere and only sets the state of the dialog. */
function FromPage() {
  const [open, onOpenChange] = useState(false);
  return <>
    <CmaAgentsButton onClick={() => onOpenChange(true)} />
    <WorkspaceCmaAgents board={{ user: "owner", revision: getAssistantIdentityRevision(), workspace }} name="Studio" stopped={false}
      control={{ open, onOpenChange }} />
  </>;
}

function show(trigger = "CMA agent", queryClient = client) {
  render(<QueryClientProvider client={queryClient}>
    <WorkspaceCmaAgents board={{ user: "owner", revision: getAssistantIdentityRevision(), workspace }} name="Studio" stopped={false} />
  </QueryClientProvider>);
  fireEvent.click(button(trigger));
}

async function fill(rules = true) {
  show();
  await fillFields(rules);
}

async function fillFields(rules = true) {
  await screen.findByText("Where should it work?");
  await screen.findByText("In an existing Sandbox");
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Writer" } });
  fireEvent.change(screen.getByLabelText("What should it do?"), { target: { value: "Review changes." } });
  if (rules) fireEvent.click(radio(/Guarded/));
}

beforeEach(() => {
  transitionAssistantIdentity("owner");
  useAuthStore.setState({ user: { id: "owner", capabilities: { enabled_features: [
    "assistant:workspaces", "assistant:guild", "assistant:workspace-cma-agents", "assistant:workspace-setup", "assistant:nyxagent-engine",
  ] } } as never });
  catalogData = { ...destination, slot: { used: 0, limit: 1 }, quota: { used: 5, limit: 8, free: 3 },
    choices: [{ parent: { kind: "new" }, label: "New Sandbox", blocked_by: [], review: "fresh" }],
    manage_url: "https://cma.example/", sandboxes: [{ id: "box", name: "Build", status: "paused" }], next_cursor: null };
  choices = [place("Tools")];
  current = running;
  deletedOnReview = false;
  details = { ...destination, session_only: false, owner: { type: "person", id: "owner" }, role: "member", place: "Tools", agent_id: "agent", name: "Edited", preset: "autonomous", duration_days: 14,
    access: "owner", connects: false, active_until: null, can_confirm: true, review: "current" };
  jobs = [];
  reads = [];
  writes = [];
  post = () => Response.json(current, { status: 202 });
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (init.method === "POST") {
      writes.push({ path: endpoint, body: JSON.parse(String(init.body)), key: new Headers(init.headers).get("Idempotency-Key") });
      return post();
    }
    reads.push(endpoint);
    if (endpoint === base.replace("creations", "agents") + "?workspace=" + workspace)
      return Response.json({ items: [], now: started_at, next_cursor: null });
    switch (endpoint.slice(base.length)) {
      case "?workspace=" + workspace: return Response.json(catalogData);
      case "/places?workspace=" + workspace + "&sandbox=box": return Response.json({ ...destination, choices });
      case "/jobs?workspace=" + workspace: return Response.json({
        jobs: jobs.map(({ job, name, status, started_at, check_first }) => ({ job, name, status, started_at, check_first })), next_cursor: null,
      });
      case "/jobs?open=true": return Response.json({ limit: 3, jobs: jobs.map(({ job, name, status, started_at, workspace, can_cancel }) =>
        ({ job, name, status, started_at, workspace, can_cancel, workspace_name: "Another team" })) });
      case "/job": return Response.json(current);
      case "/job/review":
        if (deletedOnReview) {
          current = { ...current, status: "failed", reason: "cma_agent_deleted", action: null, check_first: true, can_cancel: false };
          return Response.json({ error: "cma_agent_deleted" }, { status: 409 });
        }
        return Response.json(current.reason === "session_review_required"
          ? { workspace, review: "same", session_only: true } : details);
      default: throw new Error("Unexpected request");
    }
  };
});

afterEach(async () => {
  cleanup();
  client.clear();
  vi.useRealTimers();
  focusManager.setFocused(undefined);
  sessionStorage.clear();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.setState({ user: null });
  await appI18n.changeLanguage("en");
});

it("refreshes the open CMA inventory and creation choices on a connection change", async () => {
  await fill();
  await waitFor(() => expect(client.isFetching()).toBe(0));
  reads.length = 0;
  const account = accountKey({ user: "owner", revision: getAssistantIdentityRevision() });
  const refresh = workspaceRefresh(client, account, workspace, () => false);
  refresh.request(changes(JSON.stringify([{ kind: "connection.updated" }])));
  await waitFor(() => expect(reads).toEqual(expect.arrayContaining([
    base.replace("creations", "agents") + "?workspace=" + workspace,
    base + "?workspace=" + workspace,
  ])));
  expect(screen.getByLabelText("Name")).toHaveValue("Writer");
});

it("keeps the CMA dialog and draft as connections load and the running job when sharing becomes ready", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  const board = { user: "owner", revision: getAssistantIdentityRevision(), workspace };
  const runtime = "rtm_00000000000000000000000000";
  const request = globalThis.__nyxidAssistantHttpMock!;
  let finish!: (reply: Response) => void;
  const pending = new Promise<Response>(resolve => { finish = resolve; });
  globalThis.__nyxidAssistantHttpMock = args => args.endpoint.includes("view=connections") ? pending : request(args);
  function Sharing() {
    const connections = useWorkspacePages({ ...board, view: "connections" }, connection);
    const connect = useWorkspaceChange(board);
    return <PersonalWorkspaceAgents board={board} workspace={{ id: workspace, name: "Studio", state: "active",
      revision: 1, owner: { type: "person", id: board.user }, nyxid_runtime: runtime, spend_unit: "credit" }}
      connections={connections.rows} complete={connections.isSuccess && !connections.hasNextPage}
      connect={connect} empty manage onShare={vi.fn()} />;
  }
  render(<QueryClientProvider client={client}><Sharing /></QueryClientProvider>);
  expect(screen.getByText("Load the remaining connections to check sharing.")).toBeVisible();
  fireEvent.click(button("CMA agent"));
  await fillFields();
  const dialog = screen.getByRole("dialog");
  finish(Response.json({ items: [] }));
  await screen.findByText("Turn on agents");
  expect(screen.queryByRole("dialog")).toBe(dialog);
  expect(screen.getByLabelText("Name")).toHaveValue("Writer");
  fireEvent.click(radio(/New Sandbox/));
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  globalThis.__nyxidAssistantHttpMock = args => args.endpoint.includes("view=connections")
    ? Response.json({ items: [{ runtime_id: runtime, delivery_state: "healthy", scopes: ["work_create", "work_perform", "agents_manage"] }] })
    : request(args);
  await act(() => client.invalidateQueries({ queryKey: [...accountKey(board), workspace, "connections"] }));
  await screen.findByText("Add an agent");
  expect(screen.queryByRole("button", { name: "CMA agent", hidden: true })).toBeNull();
  expect(screen.queryByRole("dialog")).toBe(dialog);
  current = ready;
  await act(() => vi.advanceTimersByTimeAsync(2000));
  expect(await screen.findByText("Your agent is ready to take work.")).toBeVisible();
  expect(writes).toHaveLength(1);
  vi.useRealTimers();
  fireEvent.click(button("Close"));
  await waitFor(() => expect(button("Add an agent")).toHaveFocus());
});

it("requires an explicit rules choice and submits exactly the reviewed new Sandbox", async () => {
  await fill(false);
  expect(screen.getByRole("heading", { name: "New CMA agent" })).toHaveFocus();
  expect(screen.getByText("Use one I already have")).toBeVisible();
  expect(screen.getByText("No CMA agents found.")).toBeVisible();
  expect(screen.getByText("You use 5 of 8 CMA Sandboxes. Paused ones count too.")).toBeVisible();
  expect(screen.queryByText(/NyxID/)).toBeNull();
  expect(screen.getByText(/Your CMA account pays.*7 days/)).toBeVisible();
  expect(screen.getByText(/Only you can give/)).toBeVisible();
  expect(screen.getByText(/Confirming also connects/)).toBeVisible();
  expect(screen.getByText(/Earlier chats/)).toBeVisible();
  expect(screen.getByText(/final answers/)).toBeVisible();
  fireEvent.click(radio(/New Sandbox/));
  expect(radio(/Guarded/)).not.toBeChecked();
  expect(radio(/Full access/)).not.toBeChecked();
  expect(create()).toBeDisabled();
  fireEvent.submit(create().closest("form")!);
  await act(async () => {});
  expect(writes).toHaveLength(0);
  fireEvent.click(radio(/Full access/));
  const days = screen.getByRole("combobox");
  expect([...days.querySelectorAll("option")].map(o => o.value)).toEqual(["1", "7", "14", "30"]);
  fireEvent.change(days, { target: { value: "14" } });
  fireEvent.click(create());
  expect(await screen.findByText(/Starting the Sandbox/)).toBeVisible();
  expect(writes).toEqual([{ path: base, key: expect.stringMatching(/^[\da-f-]{36}$/), body: {
    workspace, name: "Writer", system_prompt: "Review changes.", preset: "autonomous", duration_days: 14,
    connects: true, payer: "self", parent: { kind: "new" }, review: "fresh",
  } }]);
  expect(reads.some(p => p.includes("/places"))).toBe(false);
});

it.each([
  ["cma_sandbox_account_slot_occupied", "NyxID has already created a Sandbox for you. Choose an existing Sandbox."],
  ["sandbox_limit_reached", "You’ve reached your CMA Sandbox limit."],
  ["cma_sandbox_slot_held", "An earlier creation still holds your Sandbox place. Choose an existing Sandbox, or check CMA."],
])("explains %s and opens a paused Sandbox with one place on demand", async (code, message) => {
  catalogData.choices[0].blocked_by = [code];
  catalogData.choices[0].review = null;
  if (code === "cma_sandbox_account_slot_occupied") catalogData.slot.used = 1;
  if (code === "sandbox_limit_reached") catalogData.quota = { used: 8, free: 0, limit: 8 };
  if (code === "cma_sandbox_slot_held") catalogData.slot.used = 1;
  await fill();
  expect(screen.getByText(message, { exact: false })).toBeVisible();
  expect(screen.getByRole("link", { name: "Manage Sandboxes in CMA" })).toHaveAttribute("href", catalogData.manage_url);
  expect(screen.queryByText("New Sandbox")).toBeNull();
  expect(create()).toBeDisabled();
  expect(reads.some(p => p.includes("/places"))).toBe(false);
  fireEvent.click(radio(/Build.*Paused/));
  await waitFor(() => expect(create()).toBeEnabled());
  expect(screen.queryByText("Tools")).toBeNull();
  fireEvent.click(create());
  await waitFor(() => expect(writes).toHaveLength(1));
  expect(writes[0]?.body).toEqual({ workspace, parent: place("Tools").parent, review: "use-Tools",
    name: "Writer", system_prompt: "Review changes.", preset: "guarded", duration_days: 7, payer: "self", connects: true });
});

it("refreshes the Sandbox list and quota on return from CMA within the default minute", async () => {
  const appClient = new QueryClient({ defaultOptions: { queries: { staleTime: 60000 } } });
  catalogData.quota = { used: 8, limit: 8, free: 0 };
  show("CMA agent", appClient);
  await fillFields();
  expect(screen.queryByText("New Sandbox")).toBeNull();
  expect(screen.getByRole("link", { name: "Manage Sandboxes in CMA" })).toHaveAttribute("target", "_blank");
  focusManager.setFocused(false);
  catalogData.quota = { used: 7, limit: 8, free: 1 };
  catalogData.sandboxes = [];
  focusManager.setFocused(true);
  expect(await screen.findByText("New Sandbox")).toBeVisible();
  expect(screen.queryByText(/You’ve reached your CMA Sandbox limit/)).toBeNull();
  expect(screen.queryByText("In an existing Sandbox")).toBeNull();
  expect(screen.getByLabelText("Name")).toHaveValue("Writer");
  expect(reads.filter(p => p === base + "?workspace=" + workspace)).toHaveLength(2);
  expect(reads.filter(p => p.includes("/jobs?"))).toHaveLength(1);
  expect(writes).toHaveLength(0);
});

it("requires a named place when there are several and never changes it after a stale review", async () => {
  choices = [place("Tools"), { ...place("Busy"), blocked_by: ["cma_parent_unavailable"], review: null }];
  await fill();
  fireEvent.click(radio(/Build/));
  await screen.findByText("Tools");
  expect(create()).toBeDisabled();
  expect(radio(/Busy/)).toBeDisabled();
  fireEvent.click(radio(/Tools/));
  post = () => {
    choices = [place("Other")];
    return Response.json({ error: "changed" }, { status: 412 });
  };
  fireEvent.click(create());
  await screen.findByText("Other");
  expect(radio(/Other/)).not.toBeChecked();
  expect(create()).toBeDisabled();
  fireEvent.click(radio(/Other/));
  expect(create()).toBeEnabled();
});

it("keeps the key across a lost reply and retry but changes it for an edited request", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => { throw new Error("private failure"); };
  for (let i = 0; i < 2; i++) {
    fireEvent.click(create());
    await screen.findByRole("alert");
    await waitFor(() => expect(create()).toBeEnabled());
    expect(screen.queryByText(/private failure/)).toBeNull();
  }
  expect(reads.filter(p => p.includes("/jobs"))).toHaveLength(3);
  expect(writes[0]).toEqual(writes[1]);
  post = () => Response.json(ready);
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Editor" } });
  fireEvent.click(create());
  await screen.findByText("Your agent is ready to take work.");
  expect(writes[2]?.key).not.toBe(writes[0]?.key);
});

it.each(["direct", "reload before polling", "ready in history"] as const)("uses a new key after ready for identical text (%s)", async path => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  if (path === "direct") current = ready;
  fireEvent.click(create());
  if (path !== "direct") {
    await screen.findByText(/Starting the Sandbox/);
    expect(JSON.stringify(sessionStorage)).not.toContain("Review changes.");
    cleanup();
    client.clear();
    current = ready;
    jobs = [path === "ready in history" ? ready : running];
    show();
  }
  if (path !== "ready in history") {
    await screen.findByText("Your agent is ready to take work.");
    fireEvent.click(button("Back"));
  }
  await fillFields();
  fireEvent.click(radio(/New Sandbox/));
  current = { ...running, job: "second" };
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes).toHaveLength(2);
  expect(writes[1]?.body).toEqual(writes[0]?.body);
  expect(writes[1]?.key).toMatch(/^[\da-f-]{36}$/);
  expect(writes[1]?.key).not.toBe(writes[0]?.key);
});

it("keeps a running request key when another job is ready", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  jobs = [{ ...ready, job: "other" }, running];
  cleanup();
  client.clear();
  show();
  await screen.findByText(/Starting the Sandbox/);
  fireEvent.click(button("Back"));
  await fillFields();
  fireEvent.click(radio(/New Sandbox/));
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes).toHaveLength(2);
  expect(writes[1]).toEqual(writes[0]);
});

it.each([true, false])("only resumes a check_first failure when it is newest (%s)", async newest => {
  current = { ...ready, status: "failed", check_first: true, reason: "cma_link_changed", permission: "unknown" };
  const other = { ...ready, job: "other", name: "Other" };
  jobs = newest ? [current, other] : [other, current];
  show();
  if (!newest) {
    expect(await screen.findByRole("heading", { name: "New CMA agent" })).toBeVisible();
    expect(reads).not.toContain(base + "/job");
    fireEvent.click(screen.getByRole("button", { name: /Writer.*Failed/ }));
  }
  expect(await screen.findByRole("alert")).toHaveTextContent("The link changed after you confirmed. Check the agent’s link in this workspace.");
  expect(screen.queryByText("Create again")).toBeNull();
});

it.each([
  ["cma_agent_deleted", "This agent was deleted in CMA."],
  ["cma_permission_absent", "The agent exists in CMA and has no active permission."],
])("explains %s without offering a duplicate", async (reason, message) => {
  current = { ...ready, status: "failed", reason, check_first: true, permission: reason === "cma_agent_deleted" ? "unknown" : "none" };
  jobs = [current];
  show();
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  expect(screen.queryByText(/Permission ends/)).toBeNull();
  expect(screen.queryByText("Create again")).toBeNull();
});

it("keeps focus on Cancel through a step change and moves it to the sign-in title when needed", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  current = { ...running, step: "workspace", phase: null, elapsed_seconds: 16 };
  jobs = [current];
  show();
  const cancel = await screen.findByRole("button", { name: "Cancel" });
  cancel.focus();
  expect(cancel).toHaveFocus();
  current = running;
  await act(() => vi.advanceTimersByTimeAsync(2000));
  await screen.findByText(/Starting the Sandbox/);
  expect(cancel).toHaveFocus();
  expect(screen.getByRole("status")).toHaveTextContent("Creating your agent in CMA.");
  expect(screen.getByText("Time elapsed · 18 s").closest('[role="status"]')).toBeNull();
  current = { ...running, status: "waiting", action: "sign_in", login_url: "https://cma.example/auth/login" };
  await act(() => vi.advanceTimersByTimeAsync(2000));
  expect(await screen.findByRole("heading", { name: "Sign in to CMA" })).toHaveFocus();
});

it.each(["its own button", "the button of the page"])("polls at the observed delay, pauses on Escape and resumes through sign-in to ready, opened by %s", async opener => {
  const user = userEvent.setup();
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  const tick = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
  const polls = () => reads.filter(p => p === base + "/job").length;
  const open = vi.spyOn(window, "open").mockReturnValue(null);
  if (opener === "its own button") show();
  else {
    render(<QueryClientProvider client={client}><FromPage /></QueryClientProvider>);
    fireEvent.click(button("CMA agent"));
  }
  await fillFields();
  fireEvent.click(radio(/New Sandbox/));
  fireEvent.click(create());
  expect(await screen.findByText(/Time elapsed · 18 s/)).toBeVisible();
  expect(screen.getByRole("heading", { name: "Creating agent" })).toHaveFocus();
  expect(screen.queryByRole("progressbar")).toBeNull();
  await tick(1999);
  expect(polls()).toBe(0);
  current = { ...running, status: "waiting", action: "sign_in", reason: "sandbox_credential_setup_required",
    login_url: "https://cma.example/auth/login", poll_after_seconds: 6, elapsed_seconds: 23 };
  await tick(1);
  const link = await screen.findByRole("link", { name: "Sign in to CMA" });
  expect(link).toHaveAttribute("href", current.login_url);
  expect(link).toHaveAttribute("target", "_blank");
  expect(open).not.toHaveBeenCalled();
  open.mockRestore();
  expect(screen.getByRole("heading", { name: "Sign in to CMA" })).toHaveFocus();
  expect(polls()).toBe(1);
  focusManager.setFocused(false);
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
  try {
    await tick(6000);
    expect(polls()).toBe(1);
  } finally {
    hidden.mockRestore();
    document.dispatchEvent(new Event("visibilitychange"));
  }
  focusManager.setFocused(true);
  await waitFor(() => expect(polls()).toBe(2));
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog")).toBeNull();
  await tick(60000);
  expect(polls()).toBe(2);
  fireEvent.click(button("CMA agent"));
  await screen.findByRole("link", { name: "Sign in to CMA" });
  expect(polls()).toBe(3);
  current = ready;
  await tick(6000);
  await screen.findByText("Your agent is ready to take work.");
  expect(screen.getByRole("status")).toHaveTextContent("Your agent is ready to take work.");
  expect(screen.getByRole("heading", { name: "Ready" })).toHaveFocus();
  expect(screen.getByText(/Permission ends/)).toBeVisible();
  expect(screen.queryByText("Cancel")).toBeNull();
  await tick(60000);
  expect(polls()).toBe(4);
  expect(writes).toHaveLength(1);
});

it.each([null, expiry])("recovers from history and confirms only signed review fields, active until %s", async until => {
  current = waiting;
  jobs = [current];
  details.active_until = until;
  post = () => Response.json(ready);
  show();
  await screen.findByText(/Your confirmation expired after 30 minutes/);
  expect(screen.getByText("Edited")).toBeVisible();
  expect(screen.getByText(/Full access/)).toBeVisible();
  expect(screen.getByText(/CMA is already connected/)).toBeVisible();
  expect(screen.getByText(until ? /Permission ends.*2030/ : /Permission ends 14 days/)).toBeVisible();
  expect(writes).toHaveLength(0);
  fireEvent.click(button(until ? "Use existing permission" : "Confirm"));
  await screen.findByText("Your agent is ready to take work.");
  expect(writes).toEqual([{ path: base + "/job/review", key: null, body: {
    review: "current", ...(!until && { duration_days: 14 }),
  } }]);
});

it("refreshes changed consent and withholds confirmation when the latest review forbids it", async () => {
  current = { ...waiting, agent_id: null, reason: "permission_review_required" };
  details.agent_id = null;
  jobs = [current];
  show();
  await screen.findByText(/Confirm to finish creating.*valid for 30 minutes/);
  post = () => {
    details = { ...details, name: "Changed", can_confirm: false, review: "different" };
    return Response.json({ error: "changed" }, { status: 412 });
  };
  fireEvent.click(button("Confirm"));
  expect(await screen.findByText("Changed")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Confirm" })).toBeNull();
  expect(writes).toHaveLength(1);
});

it("cancels only while allowed and reports that creation may still finish", async () => {
  jobs = [current];
  show();
  post = () => {
    current = { ...running, status: "cancelled", reason: "creation_cancellation_unavailable",
      can_cancel: false, poll_after_seconds: null };
    return Response.json(current);
  };
  fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
  await screen.findByText("Linking stopped. Creation may still finish in CMA.");
  expect(screen.getByRole("heading", { name: "Cancelled" })).toHaveFocus();
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  expect(writes).toEqual([{ path: base + "/job/cancel", body: {}, key: null }]);
});

it.each([
  ["cma_refused", "CMA declined the request. Check your account in CMA."],
  ["cma_permission_unknown", "We couldn’t verify permission. Check the agent’s link before trying again."],
  ["untrusted_reason", "Check CMA before trying again."],
])("keeps the draft after %s without printing the server reason", async (code, message) => {
  current = { ...running, status: "failed", reason: code, can_cancel: false, poll_after_seconds: null };
  await fill();
  fireEvent.click(radio(/Build/));
  await waitFor(() => expect(create()).toBeEnabled());
  fireEvent.click(create());
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  expect(screen.getByRole("heading", { name: "Failed" })).toHaveFocus();
  expect(screen.queryByText(code)).toBeNull();
  fireEvent.click(button("Create again"));
  await screen.findByText("In an existing Sandbox");
  expect(screen.getByLabelText("Name")).toHaveValue("Writer");
  expect(screen.getByLabelText("What should it do?")).toHaveValue("Review changes.");
  expect(radio(/Guarded/)).toBeChecked();
  expect(radio(/Build/)).toBeChecked();
  expect(screen.getByRole("combobox")).toHaveValue("7");
  await waitFor(() => expect(create()).toBeEnabled());
  current = { ...running, job: "second" };
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes).toHaveLength(2);
  expect(writes[1]?.body).toEqual(writes[0]?.body);
  expect(writes[1]?.key === writes[0]?.key).toBe(false);
});

it("rejects a foreign workspace and unsafe login destination", async () => {
  jobs = [running];
  current = { ...running, action: "sign_in", status: "waiting", login_url: "javascript:alert(1)" };
  show();
  await screen.findByRole("alert");
  expect(screen.queryByRole("link")).toBeNull();
  current = { ...ready, workspace: "different" };
  fireEvent.click(button("Refresh"));
  await waitFor(() => expect(reads.filter(p => p === base + "/job")).toHaveLength(2));
  expect(screen.queryByText("Your agent is ready to take work.")).toBeNull();
});

it.each([
  ["zh-CN", "CMA 智能体", "新 CMA 智能体", "使用已有的智能体", "新沙盒"],
  ["zh-TW", "CMA 代理程式", "新 CMA 代理程式", "使用現有的代理程式", "新沙箱"],
])("keeps the form before the existing link path in %s", async (lang, trigger, title, existing, box) => {
  await appI18n.changeLanguage(lang);
  show(trigger);
  await screen.findByText(box);
  const headings = screen.getAllByRole("heading").map(h => h.textContent);
  expect(headings).toEqual([trigger, title, existing]);
});

it("reuses the exact request after a server error and page reload without storing the prompt", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => Response.json({ error: "unavailable" }, { status: 503 });
  fireEvent.click(create());
  await screen.findByRole("alert");
  expect(JSON.stringify(sessionStorage)).not.toContain("Review changes.");
  cleanup();
  client.clear();
  // A passive history read can't turn a retry into another creation.
  jobs = [ready];
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => Response.json(ready, { status: 200 });
  fireEvent.click(create());
  await screen.findByText("Your agent is ready to take work.");
  expect(writes).toHaveLength(2);
  expect(writes[0]).toEqual(writes[1]);
});

it.each(["failed", "cancelled"] as const)("opens an unresolved %s job first and offers no repeat creation", async status => {
  current = { ...running, status, can_cancel: false, poll_after_seconds: null, check_first: true,
    slot_reason: "cma_sandbox_slot_held", reason: status === "failed" ? "expired" : "creation_cancellation_unavailable" };
  jobs = [current];
  show();
  expect(await screen.findByText(/An agent may already exist in CMA/)).toBeVisible();
  expect(screen.getByText(/An earlier creation still holds/)).toBeVisible();
  expect(screen.getByRole("heading", { name: "Use one I already have" })).toBeVisible();
  expect(screen.queryByText("Create again")).toBeNull();
  fireEvent.click(button("Back"));
  await screen.findByText("New Sandbox");
  expect(create()).toBeDisabled();
  expect(writes).toHaveLength(0);
});

it.each(["granted","unknown"] as const)("names the known agent and %s permission at expiry", async permission => {
  current = { ...ready, status: "failed", reason: "expired", permission, check_first: true };
  jobs = [current];
  show();
  expect(await screen.findByText("Writer exists in CMA. Setup timed out.")).toBeVisible();
  expect(screen.getByText(permission === "granted" ? /Access was granted until.*2030/ : /We couldn’t verify access/)).toBeVisible();
  expect(screen.getByText("Use one I already have")).toBeVisible();
  expect(screen.queryByText("Create again")).toBeNull();
});

it("allows selection when the Sandbox count is missing", async () => {
  catalogData.quota = null;
  await fill();
  expect(screen.getByText("We couldn’t check your CMA Sandbox limit.")).toBeVisible();
  fireEvent.click(radio(/New Sandbox/));
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes).toHaveLength(1);
});

it("resumes a spent job without asking for a new duration", async () => {
  current = { ...waiting, reason: "session_review_required", permission: "unknown", can_cancel: false };
  jobs = [current];
  post = () => Response.json(ready);
  show();
  expect(await screen.findByText(/This won’t give new permission/)).toBeVisible();
  expect(screen.queryByText(/Permission ends/)).toBeNull();
  fireEvent.click(button("Continue"));
  await screen.findByText("Your agent is ready to take work.");
  expect(writes).toEqual([{ path: base + "/job/review", key: null, body: { review: "same" } }]);
});

it("opens and cancels a job in its own workspace at the limit and returns to the draft", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => {
    current = { ...running, workspace: "wsp_00000000000000000000000001" };
    jobs = [current, { ...running, job: "other", name: "Other" }, { ...waiting, job: "third", name: "Third" }];
    return Response.json({ error: "cma_creation_limit_reached" }, { status: 409 });
  };
  fireEvent.click(create());
  await screen.findByText(/You already have 3 agent creations in progress/);
  fireEvent.click(button("Another team · Writer Creating agent · View or cancel"));
  post = () => {
    jobs = jobs.slice(1);
    return Response.json({ ...current, status: "cancelled", can_cancel: false, poll_after_seconds: null });
  };
  fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
  await screen.findByRole("heading", { name: "Cancelled" });
  fireEvent.click(button("Back"));
  await screen.findByText("New Sandbox");
  expect(screen.getByLabelText("Name")).toHaveValue("Writer");
  expect(screen.queryByText(/You already have/)).toBeNull();
  expect(reads.filter(p => p.endsWith("?open=true"))).toHaveLength(2);
  expect(writes.map(w => w.path)).toEqual([base, base + "/job/cancel"]);
});

it("keeps a credential wait cancellable and polls the same job after sign-in", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  current = { ...running, status: "waiting", action: "sign_in", phase: null,
    reason: "sandbox_credential_setup_required", login_url: "https://cma.example/auth/login" };
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  fireEvent.click(create());
  expect(await screen.findByRole("link", { name: "Sign in to CMA" })).toHaveAttribute("href", current.login_url);
  expect(screen.getByText(/automatically/)).toBeVisible();
  expect(button("Cancel")).toBeEnabled();
  expect(screen.queryByText("Create again")).toBeNull();
  current = ready;
  await act(() => vi.advanceTimersByTimeAsync(2000));
  await screen.findByText("Your agent is ready to take work.");
  expect(writes).toHaveLength(1);
});

it.each([false, true])("cancels during CMA sign-in and retries only a certain refusal (uncertain = %s)", async uncertain => {
  current = { ...running, status: "waiting", action: "sign_in", phase: null, check_first: uncertain,
    reason: "sandbox_credential_setup_required", login_url: "https://cma.example/auth/login" };
  await fill();
  fireEvent.click(radio(/Build/));
  await waitFor(() => expect(create()).toBeEnabled());
  fireEvent.click(create());
  await screen.findByRole("link", { name: "Sign in to CMA" });
  post = () => {
    current = { ...running, status: "cancelled", phase: null, can_cancel: false, poll_after_seconds: null,
      reason: uncertain ? "creation_cancellation_unavailable" : null, check_first: uncertain };
    return Response.json(current);
  };
  fireEvent.click(button("Cancel"));
  await screen.findByRole("heading", { name: "Cancelled" });
  expect(writes[1]).toEqual({ path: base + "/job/cancel", body: {}, key: null });
  expect(screen.queryByRole("link", { name: "Sign in to CMA" })).toBeNull();
  if (uncertain) {
    expect(screen.getByText("Linking stopped. Creation may still finish in CMA.")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Create again" })).toBeNull();
    expect(writes).toHaveLength(2);
    return;
  }
  fireEvent.click(button("Create again"));
  await waitFor(() => expect(create()).toBeEnabled());
  post = () => writes.at(-1)?.key === writes[0]?.key
    ? Response.json(current)
    : Response.json({ ...running, job: "second" }, { status: 202 });
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes).toHaveLength(3);
  expect(writes[2]?.path).toBe(base);
  expect(writes[2]?.body).toEqual(writes[0]?.body);
  expect(writes[2]?.key).toMatch(/^[\da-f-]{36}$/);
  expect(writes[2]?.key === writes[0]?.key).toBe(false);
});

async function startCredentialWait() {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  current = { ...running, status: "waiting", action: "sign_in", phase: null,
    reason: "sandbox_credential_setup_required", login_url: "https://cma.example/auth/login" };
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  fireEvent.click(create());
  await screen.findByRole("link", { name: "Sign in to CMA" });
}

async function cancelHeld() {
  await startCredentialWait();
  current = { ...running, status: "cancelled", phase: null, can_cancel: false, poll_after_seconds: null,
    reason: "creation_cancellation_unavailable", slot_reason: "cma_sandbox_slot_held", check_first: true };
  fireEvent.click(button("Cancel"));
  await screen.findByText(/An earlier creation still holds/);
  expect(screen.queryByText("Create again")).toBeNull();
  expect(writes.map(w => w.path)).toEqual([base, base + "/job/cancel"]);
}

async function createWithFreshKey() {
  fireEvent.click(await screen.findByRole("button", { name: "Create again" }));
  await waitFor(() => expect(create()).toBeEnabled());
  post = () => Response.json({ ...running, job: "second" }, { status: 202 });
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes.at(-1)?.body).toEqual(writes[0]?.body);
  expect(writes.at(-1)?.key).toMatch(/^[\da-f-]{36}$/);
  expect(writes.at(-1)?.key).not.toBe(writes[0]?.key);
}

const progressReads = () => reads.filter(path => path === base + "/job").length;

it("reads a held cancellation slowly until recovery proves absence without a second cancel", async () => {
  await cancelHeld();
  await act(() => vi.advanceTimersByTimeAsync(59999));
  expect(progressReads()).toBe(0);
  await act(() => vi.advanceTimersByTimeAsync(1));
  expect(progressReads()).toBe(1);
  expect(screen.queryByText("Create again")).toBeNull();
  current = { ...current, reason: null, slot_reason: null, check_first: false };
  await act(() => vi.advanceTimersByTimeAsync(60000));
  await screen.findByRole("button", { name: "Create again" });
  expect(screen.queryByText(/An agent may already exist/)).toBeNull();
  await act(() => vi.advanceTimersByTimeAsync(120000));
  expect(progressReads()).toBe(2);
  expect(writes).toHaveLength(2);
  await createWithFreshKey();
  expect(writes).toHaveLength(3);
});

it("keeps reading when recovery binds the Sandbox before reporting the agent ID", async () => {
  await cancelHeld();
  current = { ...current, slot_reason: null };
  await act(() => vi.advanceTimersByTimeAsync(60000));
  await waitFor(() => expect(screen.queryByText(/An earlier creation still holds/)).toBeNull());
  expect(progressReads()).toBe(1);
  expect(screen.getByText(/An agent may already exist/)).toBeVisible();
  expect(screen.queryByText("Create again")).toBeNull();
  current = { ...current, agent_id: "writer" };
  await act(() => vi.advanceTimersByTimeAsync(60000));
  expect(progressReads()).toBe(2);
  expect(await screen.findByText("writer")).toBeVisible();
  expect(screen.getByText("CMA reported an agent. Linking stopped.")).toBeVisible();
  await act(() => vi.advanceTimersByTimeAsync(120000));
  expect(progressReads()).toBe(2);
  expect(writes).toHaveLength(2);
});

it.each([false, true])("stops after fifteen slow reads across recovery (Sandbox bound = %s)", async bound => {
  await cancelHeld();
  await act(() => vi.advanceTimersByTimeAsync(60000));
  if (bound) current = { ...current, slot_reason: null };
  for (let i = 1; i < 15; i++) await act(() => vi.advanceTimersByTimeAsync(60000));
  expect(progressReads()).toBe(15);
  await act(() => vi.advanceTimersByTimeAsync(300000));
  expect(progressReads()).toBe(15);
  expect(screen.queryByText("Create again")).toBeNull();
  expect(writes).toHaveLength(2);
});

it.each([false, true])("keeps the agent and link controls after cancellation (later recovery = %s)", async recovered => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  await fill();
  fireEvent.click(radio(recovered ? /New Sandbox/ : /Build/));
  await waitFor(() => expect(create()).toBeEnabled());
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  current = { ...running, status: "cancelled", phase: null, can_cancel: false, poll_after_seconds: null,
    reason: recovered ? null : "creation_cancellation_unavailable", check_first: true,
    slot_reason: recovered ? "cma_sandbox_slot_held" : null,
    agent_id: recovered ? null : "writer" };
  fireEvent.click(button("Cancel"));
  if (recovered) {
    await screen.findByText(/An earlier creation still holds/);
    current = { ...current, slot_reason: null, agent_id: "writer" };
    await act(() => vi.advanceTimersByTimeAsync(60000));
  }
  expect(await screen.findByText("writer")).toBeVisible();
  expect(screen.getByText("CMA reported an agent. Linking stopped.")).toBeVisible();
  expect(screen.queryByText(/Creation may still finish/)).toBeNull();
  expect(screen.getByText(/CMA agent ID/)).toBeVisible();
  expect(screen.getByText("Use one I already have")).toBeVisible();
  expect(screen.queryByText("Create again")).toBeNull();
  await act(() => vi.advanceTimersByTimeAsync(120000));
  expect(progressReads()).toBe(recovered ? 1 : 0);
  expect(writes.map(w => w.path)).toEqual([base, base + "/job/cancel"]);
});

it("waits for a held expired job to prove absence before offering a fresh confirmation", async () => {
  await startCredentialWait();
  current = { ...running, status: "failed", phase: null, reason: "expired", check_first: true,
    can_cancel: false, poll_after_seconds: null, slot_reason: "cma_sandbox_slot_held" };
  await act(() => vi.advanceTimersByTimeAsync(2000));
  await screen.findByText(/An earlier creation still holds/);
  expect(screen.queryByText("Create again")).toBeNull();
  current = { ...current, slot_reason: null, check_first: false };
  await act(() => vi.advanceTimersByTimeAsync(60000));
  await screen.findByText("Request expired");
  await act(() => vi.advanceTimersByTimeAsync(120000));
  expect(progressReads()).toBe(2);
  expect(screen.queryByText(/An agent may already exist/)).toBeNull();
  await createWithFreshKey();
  expect(writes).toHaveLength(2);
});

it.each([false, true])("keeps the expiry warning only for an uncertain sign-in wait (%s)", async uncertain => {
  await startCredentialWait();
  current = { ...running, status: "failed", phase: null, reason: "expired", check_first: uncertain,
    can_cancel: false, poll_after_seconds: null };
  await act(() => vi.advanceTimersByTimeAsync(2000));
  if (uncertain) {
    expect(await screen.findByRole("alert")).toHaveTextContent("The request expired. Check CMA before trying again.");
    expect(screen.getByText(/An agent may already exist/)).toBeVisible();
    expect(screen.queryByText("Create again")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(120000));
    expect(progressReads()).toBe(1);
    return;
  }
  expect(await screen.findByText("Request expired")).toBeVisible();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByText(/An agent may already exist/)).toBeNull();
  await createWithFreshKey();
  expect(writes).toHaveLength(2);
});

const startFailed: Progress = { ...running, status: "failed", reason: "cma_agent_start_failed", phase: null,
  agent_id: "failed-agent", poll_after_seconds: null, can_cancel: false, check_first: true };

it("offers a new key after a final CMA start failure and keeps the unlinked agent ID", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  await fill();
  fireEvent.click(radio(/Build/));
  await waitFor(() => expect(create()).toBeEnabled());
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  current = startFailed;
  await act(() => vi.advanceTimersByTimeAsync(2000));
  expect(await screen.findByText("failed-agent")).toBeVisible();
  expect(screen.getByRole("alert")).toHaveTextContent("CMA couldn’t start this agent. It wasn’t linked to this workspace.");
  expect(screen.queryByText(/An agent may already exist/)).toBeNull();
  expect(await screen.findByRole("link", { name: "Manage Sandboxes in CMA" })).toHaveAttribute("href", catalogData.manage_url);
  expect(writes).toHaveLength(1);
  await createWithFreshKey();
  expect(writes).toHaveLength(2);
});

it.each([
  ["zh-CN", "CMA 智能体", "CMA 无法启动此智能体。它没有关联到此工作区。"],
  ["zh-TW", "CMA 代理程式", "CMA 無法啟動此代理程式。它並未連結到此工作區。"],
] as const)("shows a final CMA start failure without a valid catalog link in %s", async (language, trigger, message) => {
  current = startFailed;
  jobs = [current];
  catalogData.manage_url = "javascript:invalid";
  await appI18n.changeLanguage(language);
  show(trigger);
  expect(await screen.findByText(message)).toBeVisible();
  await waitFor(() => expect(reads).toContain(base + "?workspace=" + workspace));
  expect(screen.queryByRole("link")).toBeNull();
  expect(screen.getByText("failed-agent")).toBeVisible();
});

it("keeps the draft and refusal visible after Create again while the previous job is still newest", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  current = startFailed;
  jobs = [current];
  fireEvent.click(create());
  fireEvent.click(await screen.findByRole("button", { name: "Create again" }));
  await screen.findByRole("button", { name: /Writer.*Failed/ });
  await waitFor(() => expect(create()).toBeEnabled());
  post = () => Response.json({ error: "cma_sandbox_account_slot_occupied" }, { status: 409 });
  fireEvent.click(create());
  await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("NyxID has already created a Sandbox for you."));
  expect(screen.getByLabelText("Name")).toHaveValue("Writer");
  expect(screen.getByLabelText("What should it do?")).toHaveValue("Review changes.");
  expect(screen.queryByText("failed-agent")).toBeNull();
  expect(progressReads()).toBe(0);
  expect(writes).toHaveLength(2);
  expect(writes[1]?.key).not.toBe(writes[0]?.key);
  fireEvent.click(screen.getByRole("button", { name: /Writer.*Failed/ }));
  expect(await screen.findByText("failed-agent")).toBeVisible();
});

it.each(["same", "different", "uncertain"])("verifies a lost confirmation after a final CMA start failure (%s replay)", async replay => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => {
    current = startFailed;
    jobs = [current];
    throw new Error("lost");
  };
  fireEvent.click(create());
  fireEvent.click(await screen.findByRole("button", { name: "Create again" }));
  await waitFor(() => expect(create()).toBeEnabled());
  expect(writes).toHaveLength(1);
  if (replay === "different") current = { ...current, job: "other" };
  if (replay === "uncertain") current = { ...current, reason: "expired" };
  post = () => writes.at(-1)?.key === writes[0]?.key
    ? Response.json(current)
    : Response.json({ ...running, job: "second" }, { status: 202 });
  fireEvent.click(create());
  if (replay !== "same") {
    await screen.findByText("failed-agent");
    expect(writes).toHaveLength(2);
    expect(writes[1]).toEqual(writes[0]);
    return;
  }
  await screen.findByText(/Starting the Sandbox/);
  expect(writes).toHaveLength(3);
  expect(writes[1]).toEqual(writes[0]);
  expect(writes[2]?.body).toEqual(writes[0]?.body);
  expect(writes[2]?.key).not.toBe(writes[0]?.key);
});

it.each([
  { permission: "unknown" }, { permission: "granted" }, { registration_id: "registration" },
  { status: "cancelled" }, { step: "cma_permission" }, { agent_id: null },
] as const)("guards a conflicting final CMA start failure (%j)", async override => {
  current = { ...startFailed, ...override };
  jobs = [current];
  show();
  await screen.findByRole("heading", { name: current.status === "cancelled" ? "Cancelled" : "Failed" });
  expect(screen.queryByText("Create again")).toBeNull();
  expect(screen.queryByText(/It wasn’t linked/)).toBeNull();
  expect(writes).toHaveLength(0);
});

it("shows the ID from a failed operation before another creation", async () => {
  current = { ...running, status: "failed", reason: "cma_creation_failed", agent_id: "agent-from-failure",
    poll_after_seconds: null, can_cancel: false, check_first: true };
  jobs = [current];
  show();
  expect(await screen.findByText("agent-from-failure")).toBeVisible();
  expect(screen.getByText(/An agent may already exist in CMA/)).toBeVisible();
  expect(screen.getByText("Use one I already have")).toBeVisible();
  expect(screen.queryByText("Create again")).toBeNull();
});

it("refreshes progress when opening a review discovers a deleted agent", async () => {
  current = waiting;
  jobs = [current];
  deletedOnReview = true;
  show();
  await screen.findByRole("heading", { name: "Failed" });
  expect(screen.getByRole("alert")).toHaveTextContent("This agent was deleted in CMA.");
  expect(screen.queryByText("Confirm")).toBeNull();
  expect(reads.filter(p => p.endsWith("/review"))).toHaveLength(1);
  expect(writes).toHaveLength(0);
});

it("shows just the terminal result if the agent is deleted while confirming a review", async () => {
  current = waiting;
  jobs = [current];
  post = () => {
    current = { ...waiting, status: "failed", action: null, reason: "cma_agent_deleted", can_cancel: false, check_first: true };
    return Response.json({ error: "cma_agent_deleted" }, { status: 409 });
  };
  show();
  fireEvent.click(await screen.findByRole("button", { name: "Confirm" }));
  await screen.findByRole("heading", { name: "Failed" });
  expect(screen.getByRole("alert")).toHaveTextContent("This agent was deleted in CMA.");
  expect(screen.queryByText("Confirm")).toBeNull();
  expect(reads.filter(p => p.endsWith("/review"))).toHaveLength(1);
  expect(writes).toHaveLength(1);
});

it("honors Retry-After and uses the same request on a manual retry", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => Response.json({ error: "busy" }, { status: 429, headers: { "Retry-After": "1" } });
  fireEvent.click(create());
  await screen.findByRole("alert");
  expect(create()).toBeDisabled();
  await waitFor(() => expect(create()).toBeEnabled(), { timeout: 3000 });
  expect(writes).toHaveLength(1);
  post = () => Response.json(ready);
  fireEvent.click(create());
  await screen.findByText("Your agent is ready to take work.");
  expect(writes[0]).toEqual(writes[1]);
});

it("keeps the running request key when Create again belongs to an older failure", async () => {
  await fill();
  fireEvent.click(radio(/Build/));
  await waitFor(() => expect(create()).toBeEnabled());
  current = { ...running, job: "running-request" };
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  const active = current;
  current = { ...running, status: "failed", reason: "cma_refused", name: "Older", can_cancel: false, poll_after_seconds: null };
  jobs = [active, current];
  fireEvent.click(button("Back"));
  fireEvent.click(await screen.findByRole("button", { name: /Older.*Failed/ }));
  fireEvent.click(await screen.findByRole("button", { name: "Create again" }));
  await fillFields();
  fireEvent.click(radio(/Build/));
  await waitFor(() => expect(create()).toBeEnabled());
  current = active;
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes).toHaveLength(2);
  expect(writes[1]?.body).toEqual(writes[0]?.body);
  expect(writes[1]?.key === writes[0]?.key).toBe(true);
});

it("recognizes an acknowledged ready job after a lost reply before starting another", async () => {
  await fill();
  fireEvent.click(radio(/Build/));
  await waitFor(() => expect(create()).toBeEnabled());
  post = () => {
    jobs = [running];
    current = ready;
    throw new Error("lost");
  };
  fireEvent.click(create());
  await screen.findByText("Your agent is ready to take work.");
  expect(writes).toHaveLength(1);
  jobs = [ready];
  fireEvent.click(button("Back"));
  await fillFields();
  fireEvent.click(radio(/Build/));
  await waitFor(() => expect(create()).toBeEnabled());
  post = () => writes.at(-1)?.key === writes[0]?.key
    ? Response.json(ready)
    : Response.json({ ...running, job: "second" }, { status: 202 });
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes).toHaveLength(3);
  expect(writes[1]).toEqual(writes[0]);
  expect(writes[2]?.key === writes[0]?.key).toBe(false);
  expect(writes[2]?.body).toEqual(writes[0]?.body);
});

it("recovers a failed job after losing the reply and starts fresh only on Create again", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => {
    current = { ...running, status: "failed", can_cancel: false, poll_after_seconds: null, reason: "cma_refused" };
    jobs = [current];
    throw new Error("lost");
  };
  fireEvent.click(create());
  fireEvent.click(await screen.findByRole("button", { name: /Writer.*Failed/ }));
  fireEvent.click(await screen.findByRole("button", { name: "Create again" }));
  await screen.findByText("New Sandbox");
  await waitFor(() => expect(create()).toBeEnabled());
  expect(writes).toHaveLength(1);
  post = () => writes.at(-1)?.key === writes[0]?.key
    ? Response.json(current)
    : Response.json({ ...ready, job: "second" }, { status: 202 });
  fireEvent.click(create());
  await screen.findByText("Your agent is ready to take work.");
  expect(writes).toHaveLength(3);
  expect(writes[1]).toEqual(writes[0]);
  expect(writes[2]?.key === writes[0]?.key).toBe(false);
  expect(writes[2]?.body).toEqual(writes[0]?.body);
});

it("rechecks a refused cancellation and leaves existing agent controls available", async () => {
  jobs = [current];
  show();
  post = () => {
    current = ready;
    return Response.json({ error: "conflict" }, { status: 409 });
  };
  fireEvent.click(await screen.findByRole("button", { name: "Cancel" }));
  await screen.findByText("Your agent is ready to take work.");
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  expect(screen.getByText("Use one I already have")).toBeVisible();
  expect(writes).toHaveLength(1);
});

it("refreshes the incomplete workspace directory and options without resubmitting", async () => {
  await fill();
  const directory = [...accountKey({ user: "owner", revision: getAssistantIdentityRevision() }), undefined, "mine"];
  client.setQueryData(directory, { partial: true });
  fireEvent.click(radio(/New Sandbox/));
  post = () => Response.json({ error: "partial" }, { status: 409 });
  fireEvent.click(create());
  await screen.findByRole("alert");
  expect(client.getQueryState(directory)?.isInvalidated).toBe(true);
  expect(reads.filter(path => path === base + "?workspace=" + workspace)).toHaveLength(2);
  expect(screen.getByLabelText("Name")).toHaveValue("Writer");
  expect(radio(/New Sandbox/)).toBeChecked();
  expect(writes).toHaveLength(1);
});

it("uses the existing link message for an HTTP refusal", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => Response.json({ error: "cma_refused" }, { status: 503 });
  fireEvent.click(create());
  expect(await screen.findByRole("alert")).toHaveTextContent("CMA couldn’t complete the request. Try again later.");
});

it("focuses recent requests on a key conflict and opens only the job the person chooses", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => {
    jobs = [{ ...running, job: "unrelated" }, ready];
    current = ready;
    return Response.json({ error: "cma_creation_idempotency_conflict" }, { status: 409 });
  };
  fireEvent.click(create());
  await screen.findByText("This request already started. Check its progress below.");
  expect(await screen.findByRole("heading", { name: "Recent requests" })).toHaveFocus();
  expect(reads).not.toContain(base + "/unrelated");
  fireEvent.click(await screen.findByRole("button", { name: /Writer.*Ready/ }));
  await screen.findByText("Your agent is ready to take work.");
  expect(reads).toContain(base + "/job");
  expect(writes).toHaveLength(1);
});

it("checks character limits, hidden controls and credential markers before sending", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  const name = screen.getByLabelText("Name");
  const prompt = screen.getByLabelText("What should it do?");
  const change = (input: HTMLElement, value: string) => fireEvent.change(input, { target: { value } });
  for (const value of ["x".repeat(65), "文".repeat(27), "📝".repeat(21)]) {
    change(name, value);
    expect(screen.getByRole("alert")).toHaveTextContent("Use a shorter name: up to 64 characters, about 26 in Chinese.");
    expect(create()).toBeDisabled();
  }
  for (const value of ["Line\tbreak", "Line\u2028break"]) {
    change(name, value);
    expect(screen.getByRole("alert")).toHaveTextContent("Remove any secrets or hidden characters.");
    expect(create()).toBeDisabled();
  }
  for (const value of ["x".repeat(64), "文".repeat(26) + "ab", "📝".repeat(20)]) {
    change(name, " " + value + " ");
    expect(create()).toBeEnabled();
  }
  change(prompt, "文".repeat(8193));
  expect(create()).toBeDisabled();
  for (const value of ["Read\u202eonly", "\u200b", "password:"]) {
    change(prompt, value);
    expect(screen.getByRole("alert")).toHaveTextContent("Remove any secrets or hidden characters.");
    expect(create()).toBeDisabled();
  }
  expect(writes).toHaveLength(0);
  const instructions = "📝".repeat(8190) + "\n\t";
  change(prompt, instructions);
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes[0]?.body).toMatchObject({ name: "📝".repeat(20), system_prompt: instructions });
});

it("checks the catalog cursor in bytes and rejects control characters", () => {
  const accepts = (next_cursor: string) => catalog.safeParse({ ...catalogData, next_cursor }).success;
  expect(accepts("文".repeat(341) + "x")).toBe(true);
  expect(accepts("文".repeat(342))).toBe(false);
  expect(accepts("next\npage")).toBe(false);
});

it("returns to the same uncertain job after a lost confirmation response", async () => {
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  post = () => {
    current = { ...running, check_first: true };
    jobs = [current];
    return Response.json({ error: "unavailable" }, { status: 503 });
  };
  fireEvent.click(create());
  expect(await screen.findByText(/An agent may already exist in CMA/)).toBeVisible();
  expect(screen.queryByText("Create again")).toBeNull();
  expect(screen.getByText("Use one I already have")).toBeVisible();
  fireEvent.click(button("Back"));
  await screen.findByText("New Sandbox");
  expect(create()).toBeDisabled();
  expect(writes).toHaveLength(1);
});

const consent = {
  client_name: "CMA", scopes: "proxy", review: "signed",
  services: [{ id: "first", name: "Model connection", slug: "model" },
             { id: "second", name: "Storage", slug: "disk" }],
};

it.each([
  ["create", false], ["create", true], ["allow", false], ["allow", true],
] as const)("retries only the workspace access call after %s (left = %s)", async (action, left) => {
  const cached = { sandboxes: [{ setup_requirement: { login_url: "https://cma.example/auth/login" } }] };
  client.setQueryData(cmaQueryKeys.sandboxes("owner"), cached);
  client.setQueryData(cmaQueryKeys.sandboxes("other"), cached);
  client.setQueryData(cmaQueryKeys.sandbox("owner", "box"), cached.sandboxes[0]);
  client.setQueryData(cmaQueryKeys.sandbox("other", "box"), cached.sandboxes[0]);
  if (action === "create") choices = [{ ...place("Tools"), consent }];
  else current = { ...running, status: "waiting", action: "allow", consent, poll_after_seconds: null };
  await fill();
  fireEvent.click(radio(action === "create" ? /Build/ : /New Sandbox/));
  if (action === "allow") fireEvent.click(create());
  await screen.findByText("Model connection");
  const press = action === "create" ? create() : button("Allow");
  const id = "1de80dbc-c973-46e9-bad4-fe607fa0ad48";
  const send = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 204 }));
  post = async () => {
    await new Promise(resolve => window.setTimeout(resolve, 5000));
    return Response.json(ready, { headers: { "X-NyxID-App-Access": id } });
  };
  vi.useFakeTimers();
  try {
    await act(async () => { fireEvent.click(press); });
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(client.getQueryData(cmaQueryKeys.sandboxes("owner"))).toEqual(cached);
    expect(client.getQueryData(cmaQueryKeys.sandbox("owner", "box"))).toEqual(cached.sandboxes[0]);
    if (left) window.dispatchEvent(new PopStateEvent("popstate"));
    await act(async () => { await vi.advanceTimersByTimeAsync(6000); });
    expect(writes.map(w => w.path)).toEqual(action === "create" ? [base] : [base, base + "/job/consent"]);
    if (left) expect(send).not.toHaveBeenCalled();
    else expect(send).toHaveBeenCalledExactlyOnceWith("/api/v1/users/me/app-consent/retry",
      expect.objectContaining({ body: JSON.stringify({ retry_id: id }) }));
    expect(client.getQueryData(cmaQueryKeys.sandboxes("owner"))).toBeUndefined();
    expect(client.getQueryData(cmaQueryKeys.sandbox("owner", "box"))).toBeUndefined();
    expect(client.getQueryData(cmaQueryKeys.sandboxes("other"))).toEqual(cached);
    expect(client.getQueryData(cmaQueryKeys.sandbox("other", "box"))).toEqual(cached.sandboxes[0]);
  } finally {
    send.mockRestore();
  }
});

it("keeps polling an approved creation while there is no review or sign-in link", async () => {
  choices = [{ ...place("Tools"), consent }];
  await fill();
  fireEvent.click(radio(/Build/));
  await screen.findByText("Model connection");
  current = { ...running, status: "waiting", action: "allow" };
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  fireEvent.click(create());
  await screen.findByText(/Starting the Sandbox/);
  expect(writes[0]?.body).toMatchObject({ consent_review: "signed" });
  expect(screen.queryByText(/couldn’t verify the services/)).toBeNull();
  expect(screen.queryByRole("link", { name: /Sign in/ })).toBeNull();
  expect(screen.queryByRole("button", { name: "Allow" })).toBeNull();
  current = ready;
  await act(() => vi.advanceTimersByTimeAsync(2000));
  expect(await screen.findByText("Your agent is ready to take work.")).toBeVisible();
});

it("shows both services for the selected place and sends only its signed proof", async () => {
  choices = [{ ...place("Tools"), consent }];
  await fill();
  fireEvent.click(radio(/Build/));
  await screen.findByText("Model connection");
  expect(screen.getByText("Storage")).toBeInTheDocument();
  expect(screen.getByText(/even if creation fails/)).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Access & Authorizations" })).toHaveAttribute("href", "/settings/consents");
  fireEvent.click(create());
  await waitFor(() => expect(writes).toHaveLength(1));
  expect(writes[0]?.body).toMatchObject({ review: "use-Tools", consent_review: "signed" });
  expect(writes[0]?.body).not.toHaveProperty("services");
});

it.each([false, true])("offers consent and sign-in for the same waiting job (replacement = %s)", async replaces_all => {
  current = { ...running, status: "waiting", action: "allow", login_url: "https://cma.example/auth/login", consent: { ...consent, replaces_all }, poll_after_seconds: null };
  await fill();
  fireEvent.click(radio(/New Sandbox/));
  fireEvent.click(create());
  await screen.findByText("Model connection");
  expect(screen.getByRole("link", { name: "Sign in to CMA" })).toHaveAttribute("href", "https://cma.example/auth/login");
  expect(Boolean(screen.queryByText("Or sign in to CMA again and keep access to all services."))).toBe(replaces_all);
  current = ready;
  expect(writes[0]?.body).not.toHaveProperty("consent_review");
  if (replaces_all) {
    expect(screen.getByText(/You allowed CMA to use all your services before/)).toBeVisible();
    expect(screen.getByText("Your earlier sign-in to CMA ends with this, so you may have to sign in there again.")).toBeVisible();
  }
  fireEvent.click(button(replaces_all ? "Allow only these" : "Allow"));
  await screen.findByText("Your agent is ready to take work.");
  expect(writes.map(w => w.path)).toEqual([base, base + "/job/consent"]);
  expect(writes[1]?.body).toEqual({ review: "signed" });
});
