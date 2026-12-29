import { expect, it } from "vitest";
import { workspaceRequest } from "./workspace-request";

const entry = { operation: "createRuntime", status: "not_sent", body: { name: "Studio", delivery: { type: "stream" } } };
const review = {
  id: "approval", status: "waiting", expires_at: "2026-12-31T00:00:00Z",
  requester: { kind: "agent_key", id: "key", name: "Planner" },
  requests: [entry],
};

it("accepts approval expiry as a failure reason and rejects unknown reasons", () => {
  const failed = { ...review, status: "failed", reason_code: "approval_expired" };
  expect(workspaceRequest.parse(failed)).toEqual(failed);
  expect(workspaceRequest.safeParse({ ...failed, reason_code: "not_sent" }).success).toBe(false);
});

it("accepts reviewed names and only the known unreadable targets", () => {
  const connection = {
    operation: "putConnection", status: "not_sent", workspace_id: "wsp_team", runtime_id: "rtm_desk",
    body: { scopes: ["workspace_read"] },
  };
  const ready = { ...review, digest: "review", requests: [
    { ...connection, workspace_name: "Design", runtime_name: "Studio" },
  ] };
  const blocked = { ...review, requests: [
    { ...connection, unreadable: ["workspace", "runtime"] },
    { operation: "updateDepartment", status: "not_sent", workspace_id: "wsp_team", department_id: "dep_art",
      revision: 2, body: { name: "Art" }, unreadable: ["department"] },
  ] };
  expect(workspaceRequest.parse(ready)).toEqual(ready);
  expect(workspaceRequest.parse(blocked)).toEqual(blocked);
  for (const extra of [{ workspace_name: 1 }, { runtime_name: null }, { unreadable: "runtime" }, { unreadable: ["agent"] }]) {
    expect(workspaceRequest.safeParse({ ...review, requests: [{ ...connection, ...extra }] }).success).toBe(false);
  }
});

it("keeps service answers and unrecognized operations out of a page review", () => {
  const ready = { ...review, digest: "review" };
  expect(workspaceRequest.parse(ready)).toEqual(ready);
  for (const extra of [{ answer: {} }, { operation: "putMember" }]) {
    expect(workspaceRequest.safeParse({ ...review, requests: [{ ...entry, ...extra }] }).success).toBe(false);
  }
  expect(workspaceRequest.safeParse({ ...review, results: [] }).success).toBe(false);
});
