import type { Agent, Item } from "@/schemas/assistant_workspaces";
import type { Team, Wait } from "@/schemas/workspace-map";

export const columns = ["todo", "working", "waiting", "you", "review", "done"] as const;
export type Column = (typeof columns)[number];

/** Read one by one, so that finished work never hides older work that is still open. */
export const openStatuses = ["backlog", "queued", "working", "waiting", "in_review"] as const;
const closed = new Set(["completed", "failed", "canceled", "rejected", "closed"]);

/** The same work can be in two lists while they refresh. The later revision is the current one. */
export function latest(rows: Item[]) {
  const items = new Map<string, Item>();
  for (const row of rows) {
    const known = items.get(row.id);
    if (!known || (row.revision ?? 0) > (known.revision ?? 0)) items.set(row.id, row);
  }
  return items;
}

export function isClosed(item: Item) {
  return !!item.closed_at || closed.has(item.status);
}

export function columnOf(item: Item, needsMe: boolean): Column {
  if (isClosed(item)) return "done";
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

type Completeness = {
  statuses: ReadonlySet<string>;
  snapshot: boolean;
  asks: boolean;
  team: boolean;
  agents: boolean;
};
type Stuck = "no_open_parts" | "service_wait" | "holder_offline" | "agent_unavailable" | "department_unavailable";
export const waitGroups = ["people", "stuck", "work", "time"] as const;
export type WaitFacts = {
  group: typeof waitGroups[number];
  reason: string;
  source: Item;
  waiting_on: string | null;
  waiting_on_stuck: Stuck | null;
  until: string | null;
  position?: number;
  busy?: string;
  offline: boolean;
  since?: string | null;
  basis?: "ask" | "service" | "minimum" | "queue";
  stuck: Stuck | null;
  action: "continue_now" | "assign" | null;
};

const fraction = (time?: string | null) => Number("0." + (time?.match(/\.(\d+)/)?.[1] ?? "0"));

function created(a: Item, b: Item) {
  return Date.parse(a.created_at ?? "") - Date.parse(b.created_at ?? "") ||
    fraction(a.created_at) - fraction(b.created_at) || a.id.localeCompare(b.id);
}

const children = (item: Item) => item.waiting_for?.type === "children" || !!item.waits_for_parts;
const assigned = (item: Item) => item.assignee?.type === "agent" ? item.assignee.id : undefined;
const capacity = (item: Item) => item.status === "queued" && item.holds.length === 1 && item.holds[0] === "capacity";

const scheduled = (item: Item, now: number) => item.status === "queued" && Date.parse(item.not_before ?? "") > now;

export function canContinue(item: Item, now: number) {
  return item.can_continue_now === true && !item.closed_at &&
    (item.status === "waiting" && item.waiting_for?.type === "time" || scheduled(item, now));
}

function waitReason(item: Item, scheduled: boolean) {
  if (item.service_wait) return "service";
  if (scheduled) return "scheduled";
  if (children(item)) return "children";
  if (item.waiting_for) {
    const kind = item.waiting_for.type;
    return ["time", "asks", "authorization", "decision"].includes(kind) ? kind : "unknown";
  }
  if (item.holds.includes("blocked")) return "blocked";
  if (item.holds.includes("not_before")) return "scheduled";
  const hold = item.holds[0];
  if (hold === undefined) return item.status;
  return ["capacity", "unrouted", "limit"].includes(hold) ? hold : "unknown";
}

export function waitFacts(items: Item[], asks: Wait[], pages: Team[], agents: Agent[], complete: Completeness, now: number) {
  const open = items.filter(i => !isClosed(i)).sort(created);
  const rows = new Map(open.map(i => [i.id, i]));
  const parts = new Map<string, Item>();
  for (const row of open) if (row.parent_id && !parts.has(row.parent_id)) parts.set(row.parent_id, row);
  const questions = asksByItem(asks);
  const roster = pages.flatMap(p => p.agents);
  const team = new Map(roster.map(a => [a.id, a]));
  const directory = new Map(agents.map(a => [a.id, a]));
  const held = claims(pages);
  const departments = new Map(pages.flatMap(p => p.departments).map(d => [d.id, d]));
  const queues = new Map<string, Item[]>();
  const positions = new Map<string, number>();
  if (complete.statuses.has("queued")) for (const row of open) {
    const agent = assigned(row);
    if (!agent || !capacity(row)) continue;
    const queue = queues.get(agent) ?? [];
    queue.push(row);
    queues.set(agent, queue);
  }
  const priorities = ["urgent", "high", "normal", "low"];
  const rank = (row: Item) => priorities.indexOf(row.priority ?? "");
  for (const queue of queues.values()) {
    if (queue.some(row => rank(row) < 0)) continue;
    queue.sort((a, b) => rank(a) - rank(b)).forEach((row, i) => positions.set(row.id, i + 1));
  }

  function bottom(start: Item) {
    if (!complete.snapshot) return start;
    const seen = new Set<string>();
    let item = start;
    while (!seen.has(item.id)) {
      seen.add(item.id);
      let next = children(item) ? parts.get(item.id) : undefined;
      if (item.holds.includes("blocked")) for (const id of item.blocked_by) {
        const blocker = rows.get(id);
        if (blocker && (!next || created(blocker, next) < 0)) next = blocker;
      }
      if (!next) return item;
      item = next;
    }
    return start;
  }

  function offline(id: string) {
    // Work and run changes refresh Team while the directory can stay cached.
    const member = complete.team && team.get(id);
    return member ? !!member.offline : complete.agents && !!directory.get(id)?.may_start?.obstacles.includes("offline");
  }
  function unavailable(id: string) {
    const agent = directory.get(id);
    return offline(id) || (complete.team && team.get(id)?.enabled === false) ||
      (complete.agents && (agent?.removed || agent?.switched_off || agent?.enabled === false));
  }

  const age = (at?: string | null) => now - Date.parse(at ?? "");
  function evidence(item: Item): Stuck | null {
    if (!complete.statuses.has(item.status) || !complete.asks || item.local_wait) return null;
    const running = item.status === "working" && !children(item) || item.local_working;
    if (running && age(item.service_wait?.since) > 3_600_000) return "service_wait";
    if (running) {
      const holder = held.get(item.id);
      if (!holder || !complete.team || !offline(holder)) return null;
      const seen = [team.get(holder)?.last_seen_at, complete.agents && directory.get(holder)?.last_seen_at]
        .filter((s): s is string => !!s);
      return seen.length && seen.every(at => age(at) >= 3_600_000) ? "holder_offline" : null;
    }
    if (complete.snapshot && item.status === "waiting" && children(item) && !parts.has(item.id) && !questions.has(item.id) &&
        !item.holds.length && !item.approval_review && !item.approval_owner && !item.service_wait &&
        (!item.waiting_for || item.waiting_for.type === "children") && !item.waiting_for?.until && !item.not_before && age(item.updated_at) > 300_000) return "no_open_parts";
    if (item.status !== "queued" || scheduled(item, now) || item.waiting_for || questions.has(item.id) ||
        item.holds.some(hold => hold !== "capacity")) return null;
    const agent = assigned(item);
    if (agent && unavailable(agent)) return "agent_unavailable";
    if (item.assignee?.type === "department" && item.assignee.role === undefined && complete.team) {
      const department = departments.get(item.assignee.id ?? "");
      if (department?.has_roles === false && !department.person && roster.every(a => a.department_count === a.department_ids.length &&
          (!a.department_ids.includes(department.id) || unavailable(a.id)))) return "department_unavailable";
    }
    return null;
  }

  const facts = new Map<string, WaitFacts>();
  for (const item of open) {
    const source = bottom(item);
    const stuck = evidence(item);
    const cause = source === item ? stuck : evidence(source);
    const ask = cause === "service_wait" ? undefined : questions.get(source.id)?.slice().sort((a, b) => age(b.created_at) - age(a.created_at))[0];
    const schedule = scheduled(source, now);
    const until = schedule ? source.not_before : source.waiting_for?.until;
    const reason = ask ? "answer" : waitReason(source, schedule);
    const group = stuck ? "stuck" : source !== item ? "work" :
      reason === "time" || reason === "scheduled" ? "time" :
      ["answer", "asks", "authorization", "decision", "in_review", "unrouted"].includes(reason) ? "people" : "work";
    const timed = ask?.created_at ? { since: ask.created_at, basis: "ask" as const } :
      source.service_wait ? { since: source.service_wait.since, basis: "service" as const } :
      item.status === "queued" ? { since: item.updated_at, basis: "queue" as const } :
      item.status === "waiting" ? { since: item.updated_at, basis: "minimum" as const } : {};
    const assignee = assigned(source);
    const member = assignee ? team.get(assignee) : undefined;
    const busy = reason === "capacity" && !cause && member?.state === "active" && member.enabled
      ? member.work?.find(w => w.id !== source.id)?.key : undefined;
    facts.set(item.id, { group, reason, source, waiting_on: source === item ? null : source.key, until: until ?? null,
      waiting_on_stuck: source === item ? null : cause,
      offline: !!assignee && offline(assignee),
      ...timed, position: busy ? positions.get(source.id) : undefined, busy, stuck,
      action: item.contract ? null : stuck && !item.step ? "assign" : canContinue(item, now) ? "continue_now" : null });
  }
  return facts;
}
