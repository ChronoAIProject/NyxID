import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { candidateName } from "@/components/assistant/workspace-workflows/words";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { useAuthStore } from "@/stores/auth-store";
import { workflowExamples } from "@/test/fixtures/workflows";
import { useWorkflows } from "./use-workflows";

const workspace = "wsp_00000000000000000000000000";
const { contracts, versions } = workflowExamples(workspace);
const agents = Array.from({ length: 32 }, (_, i) => ({
  id: "agt_" + String(i).padStart(26, "0"), name: i < 2 ? "Writer" : "Agent " + i,
  runtime_id: "rtm_00000000000000000000000000", state: "active", enabled: true, owner: { type: "workspace" },
  ...(i >= 30 && { supports: ["commands"], capabilities: ["command:test"], description: "Runs the tests" }),
}));

function detail(read: (view: string, cursor: string | null, params: URLSearchParams) => unknown) {
  useAuthStore.setState({ user: {
    id: "reader", display_name: "Example", email: "reader@example.com", avatar_url: null,
    email_verified: true, mfa_enabled: false, is_admin: false, is_active: true, created_at: "2026-01-01T00:00:00Z",
    capabilities: { billing_available: false, enabled_features: ["assistant:workspaces", "assistant:workspace-contracts"] },
  } });
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    const params = new URL(endpoint, location.origin).searchParams;
    const view = params.get("view")!;
    if (view === "contract") return Response.json(contracts[1]);
    if (view === "contract_versions") return Response.json({ items: [versions[1]] });
    const value = read(view, params.get("cursor"), params);
    return value instanceof Response ? value : Response.json(value ?? { items: [] });
  };
  const board = { workspace, user: "reader", revision: getAssistantIdentityRevision() };
  const client = new QueryClient();
  return renderHook(() => useWorkflows(board, { id: contracts[1]!.id }, []), {
    wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
  }).result;
}

afterEach(() => {
  cleanup();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.setState({ user: null });
});

it("loads all three lists including both check agents after the first 30", async () => {
  const cursors: string[] = [];
  const result = detail((view, cursor) => {
    if (!["agents", "members", "departments"].includes(view)) return;
    if (!cursor) return { items: view === "agents" ? agents.slice(0, 30) : [], next_cursor: view };
    cursors.push(cursor);
    if (view === "agents") return { items: agents.slice(30) };
    if (view === "members") return { items: ["owner", "admin", "admin"].map((role, i) => ({
      id: "mem_" + String(i).padStart(26, "0"), display_name: "Alex", effective_role: role, active: true,
    })) };
    const lead = { type: "agent", id: agents[1]!.id };
    const runner = { type: "agent", id: agents[30]!.id };
    return { items: ["Engineering", "Testing"].map((name, i) => ({
      id: "dep_" + String(i).padStart(26, "0"), name, description: "", revision: 1, state: "active",
      routing: "open", leader: i ? lead : null, members: i ? [runner] : [lead, runner],
    })) };
  });
  await waitFor(() => expect(result.current.data?.people.filter(p => p.type === "agent")).toHaveLength(32));
  await waitFor(() => expect(result.current.roster).toBeUndefined());
  expect(cursors.sort()).toEqual(["agents", "departments", "members"]);
  const people = result.current.data!.people;
  const runners = people.filter(p => p.supports?.includes("commands"));
  expect(runners).toHaveLength(2);
  expect(runners[0]).toMatchObject({ eligible: true, description: "Runs the tests",
    departments: [{ name: "Testing" }, { name: "Engineering" }] });
  expect(people.filter(p => p.type === "member").map(p => p.name)).toEqual([
    "Alex · Owner", "Alex · Administrator · 0001", "Alex · Administrator · 0002",
  ]);
  expect(people.find(p => p.id === agents[0]!.id)?.name).toBe("Writer · 0000");
});

it("keeps a failed second page incomplete until retrying that cursor succeeds", async () => {
  const attempts: (string | null)[] = [];
  const result = detail((view, cursor) => {
    if (view !== "agents") return;
    attempts.push(cursor);
    if (!cursor) return { items: agents.slice(0, 30), next_cursor: "more" };
    if (attempts.length === 2) return Response.json({}, { status: 500 });
    return { items: agents.slice(30) };
  });
  await waitFor(() => expect(result.current.roster).toMatchObject({ loading: false, error: "incomplete" }));
  expect(result.current.data?.people).toHaveLength(30);
  expect(result.current.moreVersions).toBeUndefined();
  act(() => result.current.roster!.retry());
  await waitFor(() => expect(result.current.data?.people).toHaveLength(32));
  expect(result.current.roster).toBeUndefined();
  expect(attempts).toEqual([null, "more", "more"]);
});

it("stops at ten pages with a cursor and reloads from the start on retry", async () => {
  let count = 0;
  let shortened = false;
  const result = detail((view, cursor) => {
    if (view !== "members") return;
    count++;
    return { items: [], next_cursor: shortened ? null : String(Number(cursor) + 1) };
  });
  await waitFor(() => expect(result.current.roster).toMatchObject({ loading: false, error: "incomplete" }));
  expect(count).toBe(10);
  expect(result.current.moreVersions).toBeUndefined();
  shortened = true;
  act(() => result.current.roster!.retry());
  await waitFor(() => expect(result.current.roster).toBeUndefined());
  expect(count).toBe(11);
});

it("distinguishes displayed names after direction marks and matching ID endings", async () => {
  const endings = ["10000", "20000"];
  const result = detail(view => {
    if (view === "agents") return { items: endings.map((end, i) => ({
      ...agents[0], name: i ? "Wri\u202eter" : "Writer", id: "agt_" + end.padStart(26, "0"),
    })) };
    if (view === "members") return { items: endings.map(end => ({
      id: "mem_" + end.padStart(26, "0"), display_name: "Alex", active: true, effective_role: "member",
    })) };
  });
  await waitFor(() => expect(result.current.data?.people).toHaveLength(4));
  const names = result.current.data!.people.map(p => candidateName(p).replace(/\p{Bidi_Control}/gu, ""));
  expect(names).toEqual(["Alex · Member · 10000", "Alex · Member · 20000",
    "Writer · 10000, owned by the workspace", "Writer · 20000, owned by the workspace"]);
});

it("gives an agent's departments the same distinct names as the department choices", async () => {
  const ids = ["1", "2"].map(end => end.padStart(26, "0"));
  const result = detail(view => {
    if (view === "agents") return { items: ids.map((id, i) => ({ ...agents[0], name: "Agent " + i, id: "agt_" + id })) };
    if (view === "members") return { items: [] };
    if (view === "departments") return { items: ids.map((id, i) => ({ id: "dep_" + id, name: i ? "Re\u200fview" : "Review",
      description: "", members: [{ type: "agent", id: "agt_" + id }], routing: "open", revision: 1, state: "active" })) };
  });
  await waitFor(() => expect(result.current.data?.people).toHaveLength(4));
  await waitFor(() => expect(result.current.roster).toBeUndefined());
  const people = result.current.data!.people;
  const departments = people.filter(p => p.type === "department").map(p => p.name.replace(/\p{Bidi_Control}/gu, ""));
  expect(departments).toEqual(["Review · 0001", "Review · 0002"]);
  expect(people.filter(p => p.type === "agent").map(p => p.departments!.map(d => d.name.replace(/\p{Bidi_Control}/gu, ""))))
    .toEqual(departments.map(name => [name]));
});

it("uses the newest roster revision and the later page for ties before checking eligibility", async () => {
  const result = detail((view, cursor) => {
    const member = { id: "mem_" + "0".repeat(26), display_name: "Alex", active: !cursor, effective_role: "member" };
    const team = { id: "dep_" + "0".repeat(26), name: "Review", description: "", members: [], routing: "open",
      revision: cursor ? 1 : 2, state: cursor ? "active" : "archived" };
    const items = view === "members" ? [member] : view === "departments" ? [team] : view === "agents" ? [
      { ...agents[0], revision: cursor ? 2 : 1, enabled: !cursor },
      { ...agents[1], revision: cursor ? 1 : 2, enabled: !!cursor },
      { ...agents[2], revision: 1, enabled: !cursor },
    ] : [];
    return { items, next_cursor: !cursor && items.length ? "more" : null };
  });
  await waitFor(() => expect(result.current.data).toBeDefined());
  await waitFor(() => expect(result.current.roster).toBeUndefined());
  const people = result.current.data!.people;
  expect(people).toHaveLength(5);
  expect(people.filter(p => p.eligible)).toEqual([]);
});

it("excludes disconnected agents even when allowed, and honors a refusal to start", async () => {
  // The service reports connection and permission only to a list that asks for them.
  const result = detail((view, _, params) => view === "agents" ? { items: [
    { ...agents[0], may_start: { allowed: true, obstacles: ["disconnected"] } },
    { ...agents[1], may_start: { allowed: false, obstacles: [] } },
    { ...agents[2], supports_expected_values: true },
  ].map(a => params.get("may_start_for") === "new" ? a : { ...a, may_start: undefined }) } : undefined);
  await waitFor(() => expect(result.current.data?.people).toHaveLength(3));
  expect(result.current.data!.people.map(p => p.eligible)).toEqual([false, false, true]);
  expect(result.current.data!.people[2]!.supports).toContain("expected_values");
});
