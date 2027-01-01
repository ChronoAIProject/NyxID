import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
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

function detail(read: (view: string, cursor: string | null) => unknown) {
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
    const value = read(view, params.get("cursor"));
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
  expect(result.current.pages).toHaveLength(0);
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
  expect(result.current.pages).toHaveLength(0);
  shortened = true;
  act(() => result.current.roster!.retry());
  await waitFor(() => expect(result.current.roster).toBeUndefined());
  expect(count).toBe(11);
});
