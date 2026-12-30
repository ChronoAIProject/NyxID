import type { Item } from "@/schemas/assistant_workspaces";
import type { Team, Wait } from "@/schemas/workspace-map";

export const columns = ["todo", "working", "waiting", "you", "review", "done"] as const;
export type Column = (typeof columns)[number];

/** Read one by one, so that finished work never hides older work that is still open. */
export const openStatuses = ["backlog", "queued", "working", "waiting", "in_review"] as const;
const closed = new Set(["completed", "failed", "canceled", "rejected"]);

/** The same work can be in two lists while they refresh. The later revision is the current one. */
export function latest(rows: Item[]) {
  const items = new Map<string, Item>();
  for (const row of rows) {
    const known = items.get(row.id);
    if (!known || (row.revision ?? 0) > (known.revision ?? 0)) items.set(row.id, row);
  }
  return items;
}

export function columnOf(item: Item, needsMe: boolean): Column {
  if (closed.has(item.status)) return "done";
  if (needsMe) return "you";
  if (item.local_working) return "working";
  switch (item.status) {
    case "working": return item.waits_for_parts ? "waiting" : "working";
    case "in_review": return "review";
    case "backlog":
    case "queued": return "todo";
    default: return "waiting";
  }
}

/** The loaded parts that are still open, oldest first, by the work that waits for them. */
export function openParts(items: Item[]) {
  const parts = new Map<string, Item[]>();
  for (const item of items) {
    if (item.parent_id && !item.closed_at && !closed.has(item.status)) parts.set(item.parent_id, [...parts.get(item.parent_id) ?? [], item]);
  }
  for (const rows of parts.values()) rows.sort((a, b) => a.id < b.id ? -1 : 1);
  return parts;
}

export function asksByItem(waits: Wait[]) {
  const asks = new Map<string, Wait[]>();
  for (const wait of waits) asks.set(wait.item, [...asks.get(wait.item) ?? [], wait]);
  return asks;
}

/** Who has claimed what. Work for a department names only the department as its assignee. */
export function claims(pages: Team[]) {
  const held = new Map<string, string>();
  for (const agent of pages.flatMap(page => page.agents)) {
    for (const work of agent.work ?? []) held.set(work.id, agent.id);
  }
  return held;
}

const instant = (item: Item) => Date.parse(item.closed_at ?? item.updated_at ?? "") || 0;

/** Days that the Done column goes back. An empty choice shows everything, and "date" starts on a chosen day. */
export const periods = ["1", "7", "30", "date", ""] as const;
export type Period = (typeof periods)[number];
export const defaultPeriod: Period = "7";

/** Finished work of the chosen time. Everything stays visible until a day is chosen, and so does work without a known end. */
export function finishedIn(period: Period, day: string) {
  const from = period === "date" ? Date.parse(day + "T00:00") : period ? Date.now() - Number(period) * 86_400_000 : 0;
  return (item: Item) => !instant(item) || !(instant(item) < from);
}

/** The oldest goal waits longest, so it is first. Everywhere else the last change is first. */
export function sorted(column: Column, items: Item[]) {
  return [...items].sort((a, b) => column === "todo"
    ? (a.id < b.id ? -1 : 1)
    : instant(b) - instant(a) || (a.id < b.id ? 1 : -1));
}
