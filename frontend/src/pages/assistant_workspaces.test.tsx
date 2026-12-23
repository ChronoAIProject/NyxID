import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { useAuthStore } from "@/stores/auth-store";
import { captureWorkspaceInvite, clearWorkspaceInvite, workspaceLink } from "@/lib/workspace-invite";
import { WorkspacesPage } from "./assistant_workspaces";

const location = vi.hoisted(() => ({ workspace: "", item: "" } as { workspace?: string; item?: string }));
vi.mock("@tanstack/react-router", async (load) => ({
  ...await load<typeof import("@tanstack/react-router")>(),
  useSearch: () => location,
  useNavigate: () => vi.fn(),
  Link: ({ children }: { children: ReactNode }) => <a>{children}</a>,
}));

const workspace = "wsp_00000000000000000000000000";
const item = "wrk_00000000000000000000000000";
const position = "0000000000000000001";
const next = "0000000000000000002";
const place = { id: workspace, name: "Release team", state: "active", role: "member", entered: false, revision: 5, organization_access: "members", owner: { type: "organization", id: "org" } };
const agent = { id: "agt_00000000000000000000000000", name: "Editor", state: "active", enabled: true,
  owner: { type: "workspace" }, runtime_id: "rtm_00000000000000000000000000" };
const entry = { id: item, title: "Prepare notes", key: "PR-42", goal: "<img src='https://example.invalid/test'>", status: "queued",
  holds: [], blocked_by: [], acceptance_criteria: [] };
const client = new QueryClient();
const seen: string[] = [];
const keys: string[] = [];
let role: string;
const member = "mem_00000000000000000000000000";
let status: string;
let pausedRun: string | undefined;
let actions: unknown[];
let recipient: string;
let askKind: string;
let planning: Record<string, unknown>;
let options: string[];
let worker: boolean;
const link = { id: "inv_00000000000000000000000000", role: "member", expires_at: "2026-12-30T00:00:00Z" };
const secret = "b".repeat(43);
let refusal: string;
let response: number;
let stream: ReadableStreamDefaultController<Uint8Array>;
let signal: AbortSignal | null | undefined;

function login(id: string, enabled = true) {
  useAuthStore.setState({ user: {
    id, display_name: "Example", email: "reader@example.com", avatar_url: null,
    email_verified: true, mfa_enabled: false, is_admin: false, is_active: true,
    created_at: "2026-01-01T00:00:00Z",
    capabilities: { billing_available: false, enabled_features: enabled ? ["assistant:workspaces"] : [] },
  } });
}

function show() {
  return render(<QueryClientProvider client={client}><WorkspacesPage /></QueryClientProvider>);
}

function event(name: string, data = "none") {
  stream.enqueue(new TextEncoder().encode(`event: ${name}\ndata: ${data}\n\n`));
}

beforeEach(() => {
  location.workspace = workspace;
  delete location.item;
  login("first");
  seen.length = 0;
  keys.length = 0;
  role = "member";
  status = "queued";
  pausedRun = undefined;
  recipient = member;
  askKind = "review";
  worker = false;
  planning = {};
  options = [];
  actions = [];
  response = 200;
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
      if (sent.action.kind === "preview_invitation") return Response.json({ ...link, workspace_name: "Team North" });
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
    if (view === "identity") return Response.json(member);
    if (view === "invitations") return Response.json({items:[link]});
    if (view === "connections" && worker) return Response.json({items:[{runtime_id:agent.runtime_id, delivery_state:"healthy", scopes:["work_create","work_perform","agents_manage"]}]});
    if (view === "workspace") return Response.json({...place,nyxid_runtime:agent.runtime_id,spend_unit:"credit"});
    if (view === "item") return Response.json({ ...entry, status, ...planning, resume_run: pausedRun,
      waiting_for: pausedRun ? { type: "authorization", reason: "Work was interrupted" } : undefined });
    if (view === "questions") return Response.json({ items: [{
      id: "ask_00000000000000000000000000", state: "open", from: agent.owner, to: { type: "member", id: recipient },
      body: { kind: askKind, options, text: askKind === "question" ? "Ready?" : undefined },
    }] });
    return Response.json({ items: view === "work" ? [entry] : view === "agents" ? [agent] : [], as_of: position });
  };
});

afterEach(() => {
  cleanup();
  client.clear();
  clearWorkspaceInvite();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.setState({ user: null });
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

it("separates directory answers when the account changes", async () => {
  delete location.workspace;
  show();
  expect(await screen.findByText("first")).toBeVisible();
  act(() => login("second"));
  expect(screen.queryByText("first")).toBeNull();
  expect(await screen.findByText("second")).toBeVisible();
  expect(seen).toHaveLength(2);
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
  expect(directories()).toBe(1);
  event("gap", next);
  await waitFor(() => expect(reads()).toBe(3));
  expect(directories()).toBe(2);
  expect(streams()).toHaveLength(1);
  stream.close();
  await waitFor(() => expect(streams()).toHaveLength(2), { timeout: 3000 });
  expect(streams()[1]).toContain(`after=${next}`);
  event("refused");
  expect(await screen.findByRole("alert")).toBeVisible();
  expect(screen.queryByText("Prepare notes")).toBeNull();
  view.unmount();
  expect(signal?.aborted).toBe(true);
});

it("only offers creation for organizations returned by the receiver", async () => {
  delete location.workspace;
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", { name: "Create workspace" }));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getAllByRole("option")).toHaveLength(2);
  await user.selectOptions(dialog.getByLabelText("Owner"), "org");
  await user.type(dialog.getByLabelText("Workspace name"), "Review");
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
  expect(!!screen.queryByText("People")).toBe(manage);
  expect(!!screen.queryByText("Invitations")).toBe(manage);
  expect(!!screen.queryByText("Workspace settings")).toBe(manage);
  expect(!!screen.queryByText("Create work")).toBe(role !== "viewer");
});

it("keeps the original settings revision", async () => {
  const user = userEvent.setup();
  role = "admin";
  show();
  await user.click(await screen.findByRole("button", {name:"Workspace settings"}));
  await user.selectOptions(screen.getByLabelText("Who can enter"), "invite_only");
  await user.click(screen.getByRole("button", {name:"Save"}));
  await waitFor(() => expect(actions).toEqual([{kind:"settings", name:place.name, revision:5, access:"invite_only"}]));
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

it("only offers the current person's live agents for sharing", async () => {
  worker = true;
  enableSharing();
  const user = userEvent.setup();
  show();
  expect(screen.queryByText("Connect NyxID")).toBeNull();
  await user.click(await screen.findByRole("button",{name:"Share my agent"}));
  const dialog=within(screen.getByRole("dialog"));
  const own=await dialog.findByRole("button",{name:/Writer/});
  expect(dialog.queryByText(/Company|Borrowed|Gone/)).toBeNull();
  await user.click(own);
  expect(await screen.findByRole("switch")).not.toBeChecked();
  expect(screen.getByText(/You pay for its runs/)).toBeVisible();
});

it.each(["admin","member"])("requires explicit admin confirmation to connect NyxID as a %s", async (effective) => {
  role = effective;
  enableSharing();
  const user = userEvent.setup();
  show();
  await screen.findByText("Live");
  if (role === "member") {
    expect(await screen.findByText(/Ask a workspace administrator to connect/)).toBeVisible();
    expect(screen.queryByText("Connect NyxID")).toBeNull();
    return;
  }
  await user.click(await screen.findByRole("button", {name:"Connect NyxID"}));
  const dialog = within(screen.getByRole("dialog"));
  expect(dialog.getByText(/Each person still chooses/)).toBeVisible();
  expect(actions).toHaveLength(0);
  await user.click(dialog.getByRole("button", {name:"Connect NyxID"}));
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

it("filters owner-only agents and shows the payer for a personal or external worker", async () => {
  const request = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (args) => {
    if (!args.endpoint.includes("view=agents")) return request(args);
    const own = {...agent, name:"My NyxBot", owner:{type:"member", id:member}, access:"owner"};
    return Response.json({items:[
      own,
      {...own, id:agent.id.slice(0,-1)+"1", owner:{type:"member", id:member.slice(0,-1)+"1"}, name:"Private"},
      {...agent, id:agent.id.slice(0,-1)+"2", runtime_id:agent.runtime_id.slice(0,-1)+"2", name:"Translator", access:"workspace"},
      {...agent, id:agent.id.slice(0,-1)+"3", access:"workspace", state:"paused", name:"Paused"},
    ]});
  };
  const user = userEvent.setup();
  show();
  await user.click(await screen.findByRole("button", {name:"Create work"}));
  const dialog = within(screen.getByRole("dialog"));
  expect(await dialog.findByRole("option", {name:/My NyxBot.*NyxID/})).toBeVisible();
  expect(dialog.queryByRole("option", {name:/Private|Paused/})).toBeNull();
  expect(dialog.getByRole("option", {name:/Translator.*Other product/})).toBeVisible();
  await user.selectOptions(dialog.getByLabelText("Assign to"), agent.id);
  expect(dialog.getByText(/You pay for this agent/)).toBeVisible();
});
