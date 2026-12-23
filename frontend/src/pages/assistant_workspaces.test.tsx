import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { useAuthStore } from "@/stores/auth-store";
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
let actions: unknown[];
let recipient: string;
let askKind: string;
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
  recipient = member;
  askKind = "review";
  actions = [];
  response = 200;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    seen.push(endpoint);
    if (endpoint.includes("/events?")) {
      signal = init.signal;
      return new Response(new ReadableStream({ start(controller) { stream = controller; event("live"); } }),
        { headers: { "content-type": "text/event-stream" } });
    }
    if (init.method === "POST") {
      const sent = JSON.parse(String(init.body));
      keys.push(sent.key);
      actions.push(sent.action);
      return Response.json(response === 409 ? { error: "already_answered" } :
        { id: sent.action.kind === "new_workspace" ? workspace : item }, { status: response });
    }
    const view = new URL(endpoint, "http://localhost").searchParams.get("view");
    if (view === "mine") return Response.json({
      workspaces: [{ ...place, name: useAuthStore.getState().user?.id, role }],
      can_create_for: [{ id: "org", name: "North" }], organizations: { org: "North" },
    });
    if (view === "identity") return Response.json(member);
    if (view === "workspace") return Response.json(place);
    if (view === "item") return Response.json({ ...entry, status });
    if (view === "questions") return Response.json({ items: [{
      id: "ask_00000000000000000000000000", state: "open", from: agent.owner, to: { type: "member", id: recipient },
      body: { kind: askKind, text: askKind === "question" ? "Ready?" : undefined },
    }] });
    return Response.json({ items: view === "work" ? [entry] : view === "agents" ? [agent] : [], as_of: position });
  };
});

afterEach(() => {
  cleanup();
  client.clear();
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
  location.item = item;
  show();
  expect(await screen.findByText(entry.goal)).toBeVisible();
  expect(screen.queryByRole("img")).toBeNull();
  expect(screen.queryByText("Add comment")).toBeNull();
  expect(screen.queryByText("Cancel work")).toBeNull();
  expect(screen.queryByText("Accept result")).toBeNull();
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
