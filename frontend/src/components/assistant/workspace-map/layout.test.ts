import { expect, it } from "vitest";
import { arrange } from "./layout";
import { askedParties, awaitedParts, finishedParts } from "./model";
import type { TreeItem } from "@/schemas/workspace-map";

const node = (id: string, parent?: string, waits?: string[]) => ({ id, parent, waits, width: 220, height: 125 });

it("breaks disconnected cycles and marks missing parents, duplicate keys and unresolved waits", () => {
  const bad = [node("a", "b"), node("b", "a"), node("c", "gone", ["a", "missing"]), node("a", "b")];
  const graph = arrange(bad, true);
  expect(graph.incomplete).toBe(true);
  expect(graph.boxes.map(n => n.id)).toEqual(["c", "a", "b"]);
  expect(graph.edges.filter(e => !e.wait)).toHaveLength(1);
  expect(graph.edges.filter(e => e.wait)).toHaveLength(1);
  expect(arrange([node("self", "self")], true).incomplete).toBe(true);
});

it("draws blockers independently of split edges and folds whole branches", () => {
  const rows = [node("root"), node("one", "root", ["two", "outside"]), node("two", "root", ["one"]),
    { ...node("outside", "one"), outside: true }];
  const graph = arrange(rows, false);
  expect(graph.incomplete).toBe(false);
  expect(graph.edges.filter(e => !e.wait).map(e => e.id)).toEqual(["one", "two"]);
  expect(graph.edges.filter(e => e.wait).map(e => e.id)).toEqual(["one/two", "one/outside", "two/one"]);
  expect(arrange(rows, false, new Set(["root"])).boxes.map(n => n.id)).toEqual(["root"]);
});

it("keeps positions across status changes in a 200-agent team and a 300-item plan", () => {
  for (const total of [200, 300]) {
    const rows = Array.from({ length: total }, (_, i) =>
      node(String(i), i ? String(Math.floor((i - 1) / 4)) : undefined));
    const before = arrange(rows, total === 200);
    const after = arrange(rows.map(r => ({ ...r, status: "completed", waits: r.parent ? ["0"] : [] })), total === 200);
    const coords = (g: typeof before) => g.boxes.map(b => [b.id, b.x, b.y]);
    expect(coords(before)).toEqual(coords(after));
    expect(before.boxes).toHaveLength(total);
    expect(before.edges).toHaveLength(total - 1);
    expect(before.boxes.every(b => b.x >= 0 && b.x + b.width <= before.width && b.y + b.height <= before.height)).toBe(true);
  }
});

it("collapses only fully finished parts and never the goal or a cycle", () => {
  const row = (id: string, parent_id?: string, status = "completed"): TreeItem =>
    ({ id, parent_id, title: id, key: id, status, blocked_by: [], asks: [], handoffs: 0, holds: [] });
  expect([...finishedParts([row("goal"), row("a", "goal"), row("b", "a", "working"), row("c", "a"),
    row("loop", "loop"), row("d", "goal", "failed")])]).toEqual(["c"]);
});

const plan = (id: string, parent_id?: string, status = "working", more: Partial<TreeItem> = {}): TreeItem =>
  ({ id, parent_id, title: id, key: id, status, blocked_by: [], asks: [], handoffs: 0, holds: [], ...more });

it("marks the open parts that a waiting lead or a resting NyxID coordinator waits for", () => {
  const bot = { type: "agent", id: "bot" } as const;
  const rows = (parent: Partial<TreeItem>, status: string) => [plan("goal", undefined, status, parent),
    plan("open", "goal"), plan("done", "goal", "completed"), plan("ended", "goal", "unknown", { closed: true }),
    plan("broken", "goal", "failed"), plan("deep", "open")];
  const waits = (parent: Partial<TreeItem>, status: string) => [...awaitedParts(rows(parent, status), id => id === "bot")];
  expect(waits({}, "waiting")).toEqual(["open"]);
  expect(waits({ holder: bot }, "working")).toEqual(["open"]);
  expect(waits({ holder: bot, local_working: true }, "working")).toEqual([]);
  expect(waits({ holder: { type: "agent", id: "elsewhere" } }, "working")).toEqual([]);
  expect(waits({ holds: ["limit"] }, "waiting")).toEqual([]);
  expect(waits({ approval_owner: "Sam" }, "waiting")).toEqual([]);
  expect(waits({ asks: [{ kind: "question", to: { type: "member", id: "me" } }] }, "waiting")).toEqual([]);
  expect(waits({}, "completed")).toEqual([]);
});

it("draws a wait line to an awaited part and to everybody who was asked, without moving finished work", () => {
  const lina = { type: "agent", id: "lina" } as const;
  const asks = [{ kind: "review", to: lina }, { kind: "question", to: lina }, { kind: "question", to: { type: "member", id: "me" } as const }];
  const parties = askedParties(plan("part", "goal", "in_review", { asks }));
  expect(parties.map(p => [p.id, p.kinds])).toEqual([["part/agent:lina", ["review", "question"]], ["part/member:me", ["question"]]]);
  const graph = arrange([node("goal"), { ...node("part", "goal", parties.map(p => p.id)), awaited: true }, node("done", "goal"),
    ...parties.map(p => ({ ...node(p.id, "part"), outside: true }))], false);
  expect(graph.incomplete).toBe(false);
  expect(graph.edges.map(e => [e.id, e.wait])).toEqual([
    ["part", true], ["part/part/agent:lina", true], ["part/part/member:me", true], ["done", false]]);
});
