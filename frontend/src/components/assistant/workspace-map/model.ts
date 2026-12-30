import { agentAskLine, agentAsks, passReason, type EscalationContact } from "@/lib/assistant/workspace-question";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import type { Actor, Agent, Item } from "@/schemas/assistant_workspaces";
import type { Ask, Need, Team, TreeItem, Wait } from "@/schemas/workspace-map";
import type { PersonRequest, TeamAgent } from "./team";

// Only call for an explicit offline obstacle. The timestamp is display data.
export function offlineLabel(lastSeen?: string | null) {
  const minutes = lastSeen ? Math.floor((Date.now() - Date.parse(lastSeen)) / 60_000) : NaN;
  if (!Number.isFinite(minutes) || minutes < 1) return t("Offline");
  const unit = minutes >= 1440 ? "day" : minutes >= 60 ? "hour" : "minute";
  const value = Math.floor(minutes / { day: 1440, hour: 60, minute: 1 }[unit]);
  const time = new Intl.RelativeTimeFormat(getFormattingLocale()).format(-value, unit);
  return t("Offline · Last seen {{time}}", { time });
}

export function canAnswer(a: Ask, me?: string | null, unknownReview?: boolean) {
  return !!me && a.to.type === "member" && a.to.id === me &&
    (a.kind === "question" || a.kind === "routing" || a.kind === "decision" || (a.kind === "review" && !unknownReview));
}

export function myAsk(asks: Ask[], me?: string | null, unknownReview?: boolean) {
  return asks.find(a => a.id && canAnswer(a, me, unknownReview))?.id;
}

export type WaitViewer = {
  member: string | null;
  people: ReadonlyMap<string, string>;
  canRespond: (approval?: Item["approval_review"]) => boolean;
};

export function waiting(asks: Ask[], viewer: WaitViewer, who: (a: Actor) => string, unknownReview?: boolean) {
  if (!asks.length) return undefined;
  const { member, people } = viewer;
  const writable = viewer.canRespond();
  const mine = asks.filter(a => writable && canAnswer(a, member, unknownReview));
  const names = [...new Set(asks.map(({ to }) => to.type === "member" ? people.get(to.id ?? "") : who(to)).filter(Boolean))];
  const person = mine.length ? t("Waiting for you")
    : !names.length || asks.some(a => a.to.type === "member" && (!writable || a.to.id === member))
      ? [t("Waiting for a person"), ...names].join(" · ")
      : t("Waiting for {{name}}", { name: names.join(", ") });
  const reasons = new Set((mine.length ? mine : asks).map(a => passReason(a.pass_reason)).filter(Boolean));
  return [person, ...reasons].join(" · ");
}

const legacyDone = new Set(["completed", "canceled", "rejected"]);

// Guild names no reason in the plan. Work that is waiting without an open
// ask or hold waits for its parts. A NyxID coordinator keeps its run between
// turns, so it also waits whenever none of its turns is running.
export function awaitedParts(items: TreeItem[], nyxid: (agent: string) => boolean) {
  const rows = new Map(items.map(i => [i.id, i]));
  const waits = (i: TreeItem) => !i.local_working && !i.service_wait && !i.asks.length && !i.asks_left_out &&
    (i.status === "waiting" ? !i.holds.length && !i.approval_owner && !i.approval_review
      : i.status === "working" && i.holder?.type === "agent" && !!i.holder.id && nyxid(i.holder.id));
  return new Set(items.filter(i => {
    const parent = i.parent_id ? rows.get(i.parent_id) : undefined;
    return parent && parent !== i && waits(parent) && !(i.closed ?? legacyDone.has(i.status)) && i.status !== "failed";
  }).map(i => i.id));
}

// Who a piece of work waits for, once per person or agent.
export function askedParties(item: TreeItem) {
  const parties = new Map<string, { to: Actor; kinds: string[] }>();
  for (const ask of item.asks) {
    const key = ask.to.type + ":" + (ask.to.id ?? "");
    const party = parties.get(key) ?? { to: ask.to, kinds: [] };
    if (!party.kinds.includes(ask.kind)) party.kinds.push(ask.kind);
    parties.set(key, party);
  }
  return [...parties].map(([key, party]) => ({ id: `${item.id}/${key}`, ...party }));
}

// Only hide whole finished subtrees. A cycle cannot enter the leaf queue.
export function finishedParts(items: TreeItem[]) {
  const counts = new Map<string, number>();
  for (const item of items) if (item.parent_id) counts.set(item.parent_id, (counts.get(item.parent_id) ?? 0) + 1);
  const rows = new Map(items.map(i => [i.id, i]));
  const stack = items.filter(i => !counts.has(i.id));
  const finished = new Set<string>();
  while (stack.length) {
    const item = stack.pop()!;
    if (!item.parent_id || item.status === "failed" || !(item.closed ?? legacyDone.has(item.status)) || finished.has(item.id)) continue;
    finished.add(item.id);
    const parent = rows.get(item.parent_id);
    if (!parent) continue;
    const left = (counts.get(parent.id) ?? 0) - 1;
    counts.set(parent.id, left);
    if (!left) stack.push(parent);
  }
  return finished;
}

function roleFromDescription(name: string, description?: string) {
  let text = description?.trim() ?? "";
  if (text.startsWith(name + ", ") || text.startsWith(name + "，")) text = text.slice(name.length + 1).trimStart();
  return text.split(/[。！？]|[.!?](?=\s|$)|[\r\n]/u, 1)[0]!.trim();
}

export function teamModel(pages: Team[], directory: Agent[], work: Item[], waits: Wait[], viewer: WaitViewer,
  who: (actor: Actor) => string, label: (code: string) => string, nyxidRuntime?: string | null, needs: Need[] = [],
  contact?: EscalationContact, now = Date.now()) {
  const coordinator = pages[0]?.coordinator;
  const departments = new Map(pages.flatMap(p => p.departments).map(d =>
    [d.id, { ...d, lead: d.leader, agents: [] as string[], requests: [] as PersonRequest[] }]));
  const agents = new Map(pages.flatMap(p => p.agents).map(a => [a.id, a]));
  const records = new Map(directory.map(a => [a.id, a]));
  const hasComputers = directory.some(a => agents.has(a.id) && a.computer);
  const items = new Map(work.map(i => [i.id, i]));
  const asks = new Map<string, Wait[]>();
  for (const wait of waits) {
    const item = items.get(wait.item);
    if (item && (legacyDone.has(item.status) || item.status === "failed" || item.closed_at)) continue;
    const list = asks.get(wait.item) ?? [];
    list.push(wait);
    asks.set(wait.item, list);
  }
  const requested = agentAsks([...asks.values()].flat());
  // An open ask can outlive the three pages of recent work. Only an
  // explicit department on the item can place it in a particular branch.
  const requests: PersonRequest[] = [];
  function place(request: PersonRequest, department?: string | null) {
    const group = department ? departments.get(department) : undefined;
    group?.requests.push(request);
    if (!group?.lead || !agents.has(group.lead)) requests.push(request);
  }
  const shown = new Set<string>();
  for (const need of needs) {
    const item = need.item && items.get(need.item);
    if (item && (legacyDone.has(item.status) || item.status === "failed" || item.closed_at)) continue;
    if (item && item.unknown_review && need.kind === "review") continue;
    if (need.item) shown.add(need.item);
    place({ item: need.item, key: need.key, text: t("Waiting for you"), ask: need.ask_id, card: need.approval_review?.card },
      need.department_id);
  }
  const mine = new Set(waits.filter(a => viewer.canRespond() && canAnswer(a, viewer.member, items.get(a.item)?.unknown_review)).map(a => a.item));
  // Keep the viewer's items first, preserving service order within each group.
  for (const id of new Set([...mine, ...asks.keys(), ...items.keys()])) {
    if (shown.has(id)) continue;
    const item = items.get(id);
    const open = asks.get(id) ?? [];
    const members = open.filter(a => a.to.type === "member");
    const decision = item?.status === "waiting" && item.waiting_for?.type === "decision" &&
      !open.some(a => a.kind === "decision" && a.to.type === "agent");
    const permission = item?.status === "waiting" && (item.approval_review ? (viewer.canRespond(item.approval_review) ? t("Waiting for you") : t("Waiting for a person")) :
      item.approval_owner && t("Waiting for {{name}}", { name: item.approval_owner }));
    if (!members.length && !decision && !permission) continue;
    const text = permission || waiting(members, viewer, who, item?.unknown_review) || t("Decision needed");
    const request = { item: id, key: item?.key, text };
    const department = item?.department_id ?? (item?.assignee?.type === "department" ? item.assignee.id : undefined);
    place(request, department);
  }
  // Guild can omit work from the team page. Use only an explicit
  // server-projected wait on an item already visible to this viewer.
  const jobs = new Map(work.flatMap(i => i.service_wait ? [[i.service_wait.agent, i] as const] : []));
  const paused = new Map<string, Item>();
  for (const item of work) {
    if (item.assignee?.type !== "agent" || !item.assignee.id ||
        (!item.local_wait && !["waiting", "in_review"].includes(item.status))) continue;
    if (!paused.has(item.assignee.id) || asks.has(item.id)) paused.set(item.assignee.id, item);
  }
  let incomplete = pages.some(p => p.partial || p.coordinator !== coordinator) ||
    pages.reduce((n, p) => n + p.agents.length + p.departments.length, 0) !== agents.size + departments.size;
  const tasks = new Map<string, string>();
  const rows: TeamAgent[] = [];
  for (const agent of agents.values()) {
    for (const dept of agent.department_ids) {
      const group = departments.get(dept);
      if (group) group.agents.push(agent.id);
      else incomplete = true;
    }
    if (agent.department_count > agent.department_ids.length || agent.active_runs > (agent.work?.length ?? 0)) incomplete = true;
    const active = agent.work ?? [];
    const job = agent.service_wait ?? jobs.get(agent.id)?.service_wait;
    const jobItem = job && (active.find(i => i.id === job.item) ?? items.get(job.item));
    const assigned = jobItem ?? active.find(i => asks.has(i.id)) ?? active[0] ?? paused.get(agent.id);
    const request = requested.get(agent.id);
    const askedItem = request && items.get(request.oldest.item);
    const task = assigned ?? askedItem;
    const item = assigned && items.get(assigned.id);
    const open = assigned && asks.get(assigned.id);
    const pending = open && waiting(open.filter(a => a.to.type !== "member"), viewer, who);
    const personWait = (assigned && shown.has(assigned.id)) || (item?.status === "waiting" &&
      (item.approval_review || item.approval_owner || item.waiting_for?.type === "decision" ||
        (open?.length && (!item.waiting_for || item.waiting_for.type === "asks"))));
    const permissionWait = agent.local_wait?.work === "start" &&
      (agent.local_wait.reason === "review" || agent.local_wait.reason === "approval");
    const reviewing = agent.asks?.some(a => a.kind === "review" && a.count > 0);
    const row = records.get(agent.id);
    const role = roleFromDescription(agent.name, row?.description);
    const product = hasComputers && row && !row.computer
      ? row.runtime_id === nyxidRuntime ? t("NyxID") : row.cma ? t("CMA") : undefined
      : undefined;
    let activity: TeamAgent["activity"];
    if (agent.local_working || job) activity = { text: t("In progress"), tone: "working" };
    else if (!agent.connected) activity = { text: t("Disconnected"), tone: "offline" };
    else if (!agent.enabled || agent.state !== "active") activity = { text: agent.enabled ? label(agent.state) : t("Disabled"), tone: "paused" };
    else if (agent.offline) activity = { text: offlineLabel(agent.last_seen_at), tone: "offline" };
    else if (!pending && personWait) {
      activity = { text: t("Waiting"), tone: "paused" };
    } else if (pending || item?.waiting_for || item?.status === "in_review" || item?.status === "waiting") activity = {
      text: pending ?? label(item?.waiting_for?.type ?? item?.status ?? "waiting"), tone: "waiting",
    };
    else if (agent.active_runs) activity = { text: t("In progress"), tone: "working" };
    else if (agent.local_wait || request) activity = undefined;
    else if (reviewing) activity = { text: t("Review requested"), tone: "waiting" };
    else activity = { text: t("Idle"), tone: "idle" };
    if (task) tasks.set(agent.id, task.id);
    else if (request) tasks.set(agent.id, request.oldest.item);
    const more = agent.active_runs > 1 ? " +" + (agent.active_runs - 1) : "";
    rows.push({
      id: agent.id, name: agent.name, kind: agent.chat?.kind, role, computer: row?.computer, product, runsWith: row?.runs_with,
      task: task && (jobItem ? task.key + " · " : "") + task.title + more, activity, job,
      request: request && agentAskLine(request.oldest, askedItem?.key, contact, now) +
        (request.count > 1 ? " +" + (request.count - 1) : ""),
      wait: personWait && permissionWait ? undefined : agent.local_wait,
    });
  }
  return { agents, tasks, incomplete, data: { coordinator, requests, departments: [...departments.values()], agents: rows } };
}
