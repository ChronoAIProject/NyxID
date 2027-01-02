import { expect, it } from "vitest";
import { agent as directoryAgent, workItem } from "@/schemas/assistant_workspaces";
import { latest, openStatuses, waitFacts } from "./model";
import cases from "./waits.json";

const agent = "agt_00000000000000000000000001";
const now = Date.parse("2026-01-01T12:00:00Z");
const assignee = { type: "agent", id: agent };
const complete = { statuses: new Set<string>(openStatuses), snapshot: true, asks: true, team: true, agents: true };
function item(fields: object, index = 0) {
  return workItem.parse({
    id: "wrk_" + String(index + 1).padStart(26, "0"), key: "T-" + (index + 1),
    title: "Notes", goal: "Read", priority: "normal", holds: [], blocked_by: [], acceptance_criteria: [], assignee,
    created_at: "2019-01-01T00:00:00Z", updated_at: "2020-01-01T00:00:00Z", ...fields,
  });
}

it.each(cases)("$name", test => {
  const rows = [...latest(test.items.map(item)).values()];
  const work = test.busy ? [{ id: "other", root_id: "other", key: "T-9", title: "Other" }] : [];
  const agents = [{ id: test.directory_offline ?? agent, name: "Editor", department_ids: [], department_count: 0, enabled: !test.paused,
    connected: true, capabilities: [], state: test.paused ? "paused" : "active", active_runs: work.length, work, offline: test.offline }];
  const asks = test.question ? [{ item: test.question, kind: "question", to: assignee, created_at: "2020-01-03T00:00:00Z" }] : [];
  const departments = test.department ? [test.department] : [];
  const directory = test.directory_offline ? [directoryAgent.parse({
    ...agents[0], runtime_id: "rtm_00000000000000000000000001", owner: { type: "workspace" },
    may_start: { allowed: false, obstacles: ["offline"] },
  })] : [];
  const facts = waitFacts(rows, asks, [{ agents, departments, partial: false, as_of: "1" }], directory, {
    ...complete, snapshot: !test.partial && !("working_as_of" in test), asks: !test.more_asks,
  }, now);
  const actual = facts.get(rows[0]!.id)!;
  for (const [key, value] of Object.entries(test.expected)) {
    expect(actual[key as keyof typeof actual] ?? null, key).toEqual(value);
  }
});

it("requires explicit offline evidence and an hour for a holder, even on an old task", () => {
  const work = item({ status: "working" });
  const holder = { id: agent, name: "Editor", department_ids: [], department_count: 0, enabled: true, connected: true,
    capabilities: [], state: "active", active_runs: 1, work: [{ ...work, root_id: work.id }] };
  function evidence(offline: boolean, minutes: number, team = true) {
    const agents = [{ ...holder, offline, last_seen_at: new Date(now - minutes * 60000).toISOString() }];
    return waitFacts([work], [], [{ agents, departments: [], partial: false, as_of: "1" }], [], { ...complete, team }, now).get(work.id)?.stuck;
  }
  expect(evidence(false, 120)).toBeNull();
  expect(evidence(true, 59)).toBeNull();
  expect(evidence(true, 61, false)).toBeNull();
  expect(evidence(true, 61)).toBe("holder_offline");
});

it("counts a person and unknown memberships before declaring a department unavailable", () => {
  const department = "dep_00000000000000000000000001";
  const work = item({ status: "queued", assignee: { type: "department", id: department } });
  function evidence(person: boolean, count: number) {
    const agents = [{ id: agent, name: "Editor", department_ids: [department], department_count: count, enabled: false,
      connected: true, capabilities: [], state: "active", active_runs: 0 }];
    const departments = [{ id: department, name: "Writing", person, has_roles: false }];
    return waitFacts([work], [], [{ agents, departments, partial: false, as_of: "1" }], [], complete, now).get(work.id)?.stuck;
  }
  expect(evidence(true, 1)).toBeNull();
  expect(evidence(false, 2)).toBeNull();
  expect(evidence(false, 1)).toBe("department_unavailable");
});

it("does not rank a partial queue and excludes a short wait or an outstanding question", () => {
  const queued = item({ status: "queued", holds: ["capacity"] });
  const partial = waitFacts([queued], [], [], [], { ...complete, statuses: new Set<string>(), snapshot: false }, now);
  expect(partial.get(queued.id)?.position).toBeUndefined();
  const waiting = item({ status: "waiting", waiting_for: { type: "children" } });
  const recent = { ...waiting, updated_at: new Date(now - 300_000).toISOString() };
  expect(waitFacts([recent], [], [], [], complete, now).get(recent.id)?.stuck).toBeNull();
  const question = { item: waiting.id, kind: "question", to: assignee, created_at: "2026-01-01T11:49:00Z" };
  const withAsk = waitFacts([waiting], [question], [], [], complete, now);
  expect(withAsk.get(waiting.id)).toMatchObject({ stuck: null, reason: "answer", since: question.created_at });
  expect(waitFacts([waiting], [], [], [], { ...complete, asks: false }, now).get(waiting.id)?.stuck).toBeNull();
});
