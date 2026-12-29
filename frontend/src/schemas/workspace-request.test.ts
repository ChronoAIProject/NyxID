import { expect, it } from "vitest";
import { workspaceRequest } from "./workspace-request";

it("keeps service answers and unrecognized operations out of a page review", () => {
  const entry = { operation: "createRuntime", status: "not_sent", body: { name: "Studio", delivery: { type: "stream" } } };
  const review = {
    id: "approval", status: "waiting", expires_at: "2026-12-31T00:00:00Z",
    requester: { kind: "agent_key", id: "key", name: "Planner" },
    digest: "review", requests: [entry],
  };
  expect(workspaceRequest.parse(review)).toEqual(review);
  for (const extra of [{ answer: {} }, { operation: "putMember" }]) {
    expect(workspaceRequest.safeParse({ ...review, requests: [{ ...entry, ...extra }] }).success).toBe(false);
  }
  expect(workspaceRequest.safeParse({ ...review, results: [] }).success).toBe(false);
});
