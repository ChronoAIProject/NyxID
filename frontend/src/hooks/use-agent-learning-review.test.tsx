import { toast } from "sonner";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook } from "@testing-library/react";
import type { PropsWithChildren } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { useAgentLearningReview } from "./use-agent-learning-review";
import { useAuthStore } from "@/stores/auth-store";

const { assistantJson } = vi.hoisted(() => ({ assistantJson: vi.fn() }));
vi.mock("@/lib/assistant/assistant-http", () => ({ assistantJson }));

function wrapper({ children }: PropsWithChildren) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

beforeEach(() => {
  assistantJson.mockReset().mockResolvedValue({ status: "rejected" });
});

it("rejects the proposal at its current revision", async () => {
  const { result } = renderHook(() => useAgentLearningReview("agent", false), { wrapper });
  await result.current.reject.mutateAsync({ proposalId: "proposal", revision: 3 });
  expect(assistantJson).toHaveBeenCalledWith(
    "/assistant/nyxagent/agents/agent/learning/proposals/proposal/reject",
    { method: "POST", body: { revision: 3 } },
  );
});


it("sends the revision and draft when editing a proposal", async () => {
  const { result } = renderHook(() => useAgentLearningReview("agent", false), { wrapper });
  const draft = {
    schema_version: 1, kind: "new", name: "updated", description: "Updated", skill_md: "# Updated",
    files: [], base_skill: null, rationale: "Reusable", safety_notes: "None",
  };
  await result.current.edit.mutateAsync({ proposalId: "proposal", revision: 4, draft });
  expect(assistantJson).toHaveBeenCalledWith(
    "/assistant/nyxagent/agents/agent/learning/proposals/proposal",
    { method: "PUT", body: { revision: 4, draft } },
  );
});

it("invalidates the authored card preview when the proposal is edited in the details sheet", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const key = ["authored-skill-review", useAuthStore.getState().user?.id, "proposal", "old-card"];
  client.setQueryData(key, { state: "active", actions: ["publish"] });
  const { result } = renderHook(() => useAgentLearningReview("agent", false), {
    wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
  });
  await result.current.edit.mutateAsync({ proposalId: "proposal", revision: 0, draft: {
    schema_version: 1, kind: "new", name: "updated", description: "Updated", skill_md: "# Updated",
    files: [], base_skill: null, rationale: "Reusable", safety_notes: "None",
  } });
  expect(client.getQueryState(key)?.isInvalidated).toBe(true);
});

it("sends the enabled consent body", async () => {
  const { result } = renderHook(() => useAgentLearningReview("agent", false), { wrapper });
  await result.current.consent.mutateAsync(true);
  expect(assistantJson).toHaveBeenCalledWith(
    "/assistant/nyxagent/agents/agent/learning/consent",
    { method: "PUT", body: { enabled: true, threshold: 1 } },
  );
});

it("posts the draft to the proposal's validate route and parses the result", async () => {
  assistantJson.mockResolvedValueOnce({ valid: true, bytes: 87 });
  const { result } = renderHook(() => useAgentLearningReview("agent", false), { wrapper });
  const draft = {
    schema_version: 1, kind: "new", name: "checked", description: "Checked", skill_md: "# Checked",
    files: [], base_skill: null, rationale: "Reusable", safety_notes: "None",
  };
  await expect(result.current.validate.mutateAsync({ proposalId: "proposal", draft })).resolves.toEqual({ valid: true, bytes: 87 });
  expect(assistantJson).toHaveBeenCalledWith(
    "/assistant/nyxagent/agents/agent/learning/proposals/proposal/validate",
    { method: "POST", body: { draft } },
  );
});

it("returns authoritative readback when learning configuration changes concurrently", async () => {
  assistantJson.mockImplementation(async (_path, init) => init?.method === "PUT" ? { enabled: true, threshold: 20 } : { enabled: true, threshold: 30 });
  const { result } = renderHook(() => useAgentLearningReview("agent", false), { wrapper });
  await expect(result.current.configure.mutateAsync({ enabled: true, threshold: 20 })).resolves.toEqual({ enabled: true, threshold: 30 });
});

it("reports the files that no longer fit when a proposal is published", async () => {
  const notify = vi.spyOn(toast, "info").mockReturnValue("notice");
  const { result } = renderHook(() => useAgentLearningReview("agent", false), { wrapper });
  assistantJson.mockResolvedValueOnce({
    status: "pinned", preload_drops: [{ skill_id: "skill", paths: ["SKILL.md", "details.txt"], reason: "byte_limit" }],
  });
  try {
    await result.current.approve.mutateAsync({ proposalId: "proposal" });
    expect(notify).toHaveBeenCalledWith(expect.stringContaining("64 KiB"), expect.objectContaining({
      description: "SKILL.md, details.txt",
    }));
  } finally {
    notify.mockRestore();
  }
});
