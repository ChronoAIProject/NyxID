import type { ComponentProps } from "react";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { onlineManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, vi } from "vitest";
import { AgentSkills } from "./agent-skills";
import { useAuthStore } from "@/stores/auth-store";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import type { User } from "@/types/api";

// The real hooks, schemas and request path (assistantJson -> fetch -> ApiError);
// only fetch, routing and the signed-in user are stubbed.
vi.mock("@tanstack/react-router", () => ({
  Link: ({ to, search, ...props }: ComponentProps<"a"> & { to: string; search?: Record<string, string> }) =>
    <a href={to + (search ? `?${new URLSearchParams(search)}` : "")} {...props} />,
}));

const api = "/api/v1/assistant/nyxagent/agents/agent";
const pin = { source: "ornn", skill_id: "skill-id", name: "research", version: "1.0.0", sha256: "a".repeat(64), dependencies: [] };
const authored = {
  source: "authored", id: "draft-1", agent_id: "agent", status: "pending", revision: 0, config_revision: 0,
  agent_skills_revision: 4, evidence_count: 0, body_bytes: 120, created_at: "2026-10-01T00:00:00Z",
  updated_at: "2026-10-01T00:00:00Z", card_conversation_id: "home-thread",
  draft: {
    schema_version: 1, kind: "improve", name: "research", description: "Research guide", skill_md: "# Research",
    files: [], rationale: "Owner edit", safety_notes: "None",
    base_skill: { source: "ornn", skill_id: "skill-id", name: "research", version: "1.0.0", sha256: "a".repeat(64) },
  },
};
type Reply = { status: number; body: unknown };
let replies: Record<string, Reply[]>;
let proposals: unknown[];
type MockFetch = (url: string, init?: RequestInit) => Promise<Response>;
let fetchMock: ReturnType<typeof vi.fn<MockFetch>>;

const json = ({ status, body }: Reply) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
const failure = (status: number, error: string, message: string): Reply =>
  ({ status, body: { error, error_code: 1000, message } });

function signIn(features: string[]) {
  useAuthStore.setState({ user: { id: "owner", capabilities: { enabled_features: features } } as unknown as User });
}

beforeEach(() => {
  onlineManager.setOnline(true);
  globalThis.__nyxidAssistantHttpMock = undefined;
  signIn([FEATURE_FLAG.AGENT_LEARNING]);
  replies = {};
  proposals = [];
  fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
    const key = `${init?.method ?? "GET"} ${url}`;
    const queued = replies[key]?.shift();
    if (queued) return json(queued);
    if (key === `GET ${api}/skills`) {
      return json({ status: 200, body: { agent_id: "agent", revision: 4, skills: [pin], metadata: { "skill-id": { description: "Research guide", size_bytes: 1000 } } } });
    }
    if (key === `GET ${api}/skills/history`) return json({ status: 200, body: { items: [] } });
    if (key === `POST ${api}/skills/skill-id/improve`) {
      proposals = [authored];
      return json({ status: 201, body: { proposal_id: "draft-1", acknowledgement_id: "card-1" } });
    }
    if (key === `GET ${api}/learning/proposals`) return json({ status: 200, body: { proposals } });
    if (key === `PUT ${api}/learning/proposals/draft-1`) return json({ status: 200, body: { status: "updated" } });
    if (url.includes("/skills/catalog")) return json({ status: 200, body: { page: 1, total_pages: 1, items: [] } });
    return json({ status: 404, body: { error: "not_found", error_code: 1004, message: "Not found" } });
  });
  vi.stubGlobal("fetch", fetchMock);
});
afterEach(() => {
  cleanup();
  onlineManager.setOnline(true);
  vi.unstubAllGlobals();
  useAuthStore.setState({ user: null });
});

async function show(readOnly = false) {
  // Match app-entry.tsx: authority reads must override the one-minute cache.
  render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { staleTime: 60_000, retry: false, gcTime: 0 }, mutations: { retry: false } } })}>
    <AgentSkills agentId="agent" readOnly={readOnly} />
  </QueryClientProvider>);
  const name = await screen.findByText("research");
  await userEvent.setup().click(name.closest("button")!);
}

function calls(method: string, url: string) {
  return fetchMock.mock.calls.filter(([u, init]) => u === url && ((init as RequestInit | undefined)?.method ?? "GET") === method);
}

export { api, authored, calls, failure, fetchMock, json, pin, proposals, replies, show, signIn };
