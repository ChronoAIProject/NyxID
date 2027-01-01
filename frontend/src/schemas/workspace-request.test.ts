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
  for (const extra of [{ workspace_name: 1 }, { runtime_name: null }, { unreadable: "runtime" }, { unreadable: ["future"] }]) {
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

const specialist = {
  workspace_id: "wsp_team", workspace_name: "Design", agent_id: "a", agent_name: "editor",
  model: "Default model", mode: "nyxmode", current: { access: "department", tools: "off" },
  operation: "changeSpecialistTools", body: { tools: "read_and_create" },
};
const appReview = { ...review, requester: { ...review.requester, kind: "app" }, requests: [specialist] };

it("requires exactly one complete sharing decision before showing approval", () => {
  const ready = { ...appReview, digest: "tools" };
  expect(workspaceRequest.parse(ready)).toEqual(ready);
  for (const requests of [[specialist, entry], [{ ...specialist, current: null }],
    [{ ...specialist, body: { ...specialist.body, access: "workspace" } }],
    [{ ...specialist, agent_name: undefined }], [{ ...specialist, body: { tools: "write" } }]]) {
    expect(workspaceRequest.safeParse({ ...ready, requests }).success).toBe(false);
  }
  const pick = { operation: "shareSpecialist", workspace_name: "Design", workspace_id: "wsp_team",
    body: { tools: "read", access: "owner" }, choices: [{ id: "a", name: "editor" }] };
  expect(workspaceRequest.safeParse({ ...appReview, requests: [pick] }).success).toBe(true);
  expect(workspaceRequest.safeParse({ ...ready, requests: [pick] }).success).toBe(false);
  const preview = { ...specialist, ...pick };
  expect(workspaceRequest.safeParse({ ...ready, requests: [preview] }).success).toBe(true);
  for (const change of [{ agent_id: "other" }, { agent_name: "writer" }, { choices: [] }]) {
    expect(workspaceRequest.safeParse({ ...ready, requests: [{ ...preview, ...change }] }).success).toBe(false);
  }
  expect(workspaceRequest.safeParse({ ...appReview, status: "saved", requests: [preview] }).success).toBe(false);
});

it.each(["saved", "active"])("keeps the %s sharing status distinct from delivery", status => {
  expect(workspaceRequest.parse({ ...appReview, status }).status).toBe(status);
  expect(workspaceRequest.safeParse({ ...review, status }).success).toBe(false);
});

it("keeps approval acknowledgements, pauses and retained choices in their own states", () => {
  const saved = { ...appReview, status: "saved", approved_digest: "approved" };
  expect(workspaceRequest.parse(saved)).toEqual(saved);
  expect(workspaceRequest.safeParse({ ...saved, status: "waiting" }).success).toBe(false);
  const paused = { ...appReview, requests: [{ ...specialist, unavailable: true }] };
  expect(workspaceRequest.parse(paused)).toEqual(paused);
  expect(workspaceRequest.safeParse({ ...paused, digest: "stale" }).success).toBe(false);
  const refused = { ...appReview, status: "failed", reason_code: "registration_refused",
    requests: [{ ...specialist, retained: specialist.current }] };
  expect(workspaceRequest.parse(refused)).toEqual(refused);
  expect(workspaceRequest.safeParse({ ...refused, reason_code: "superseded" }).success).toBe(false);
});
