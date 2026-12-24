import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Actor, Item } from "@/schemas/assistant_workspaces";
import type { Ask, Team, TreeItem, Wait } from "@/schemas/workspace-map";
import type { TeamAgent } from "./team";

export function waiting(asks: Ask[], me: string | null | undefined, who: (a: Actor) => string) {
  if (me && asks.some(a => a.to.type === "member" && a.to.id === me)) return t("Waiting for you");
  const names = [...new Set(asks.map(a => who(a.to)))];
  return names.length ? t("Waiting for {{name}}", { name: names.join(", ") }) : undefined;
}

const done = new Set(["completed", "canceled", "rejected"]);

// Only hide whole finished subtrees. A cycle cannot enter the leaf queue.
export function finishedParts(items: TreeItem[]) {
  const counts = new Map<string, number>();
  for (const item of items) if (item.parent_id) counts.set(item.parent_id, (counts.get(item.parent_id) ?? 0) + 1);
  const rows = new Map(items.map(i => [i.id, i]));
  const stack = items.filter(i => !counts.has(i.id));
  const finished = new Set<string>();
  while (stack.length) {
    const item = stack.pop()!;
    if (!item.parent_id || !done.has(item.status) || finished.has(item.id)) continue;
    finished.add(item.id);
    const parent = rows.get(item.parent_id);
    if (!parent) continue;
    const left = (counts.get(parent.id) ?? 0) - 1;
    counts.set(parent.id, left);
    if (!left) stack.push(parent);
  }
  return finished;
}

export function teamModel(pages: Team[], work: Item[], waits: Wait[], me: string | null | undefined,
  who: (actor: Actor) => string, label: (code: string) => string) {
  const coordinator = pages[0]?.coordinator;
  const departments = new Map(pages.flatMap(p => p.departments).map(d =>
    [d.id, { ...d, lead: d.leader, agents: [] as string[] }]));
  const agents = new Map(pages.flatMap(p => p.agents).map(a => [a.id, a]));
  const split = new Set(work.map(item => item.parent_id));
  const asks = new Map<string, Wait[]>();
  const reviews = new Map<string, string>();
  for (const wait of waits) {
    if (wait.kind === "review" && wait.to.type === "agent" && wait.to.id) reviews.set(wait.to.id, wait.item);
    const list = asks.get(wait.item) ?? [];
    list.push(wait);
    asks.set(wait.item, list);
  }
  const items = new Map(work.map(i => [i.id, i]));
  const paused = new Map<string, Item>();
  for (const item of work) {
    if (item.assignee?.type !== "agent" || !item.assignee.id ||
        !["waiting", "in_review"].includes(item.status)) continue;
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
    const assigned = active.find(i => asks.has(i.id)) ?? active[0] ?? paused.get(agent.id);
    const review = reviews.get(agent.id);
    const task = assigned ?? (review ? items.get(review) : undefined);
    const item = assigned && items.get(assigned.id);
    const pending = assigned && waiting(asks.get(assigned.id) ?? [], me, who);
    const reviewing = review || agent.asks?.some(a => a.kind === "review" && a.count > 0);
    // Only a verified holder of split work earns the derived role.
    const coordinates = active.some(i => split.has(i.id));
    const role = [
      coordinates && agent.id !== coordinator && t("Coordinator"),
      reviewing && t("Reviewer"), ...agent.capabilities,
    ].filter(Boolean).join(" · ");
    let activity: TeamAgent["activity"];
    if (!agent.connected) activity = { text: t("Disconnected"), tone: "offline" };
    else if (!agent.enabled || agent.state !== "active") activity = { text: agent.enabled ? label(agent.state) : t("Disabled"), tone: "paused" };
    else if (pending || item?.waiting_for || item?.status === "in_review" || item?.status === "waiting") activity = {
      text: pending ?? label(item?.waiting_for?.type ?? item?.status ?? "waiting"), tone: "waiting",
    };
    else if (agent.active_runs) activity = { text: t("In progress"), tone: "working" };
    else if (reviewing) activity = { text: t("Review requested"), tone: "waiting" };
    else activity = { text: t("Idle"), tone: "idle" };
    if (task) tasks.set(agent.id, task.id);
    const more = agent.active_runs > 1 ? " +" + (agent.active_runs - 1) : "";
    rows.push({ id: agent.id, name: agent.name, kind: agent.chat?.kind, role, task: task && task.title + more, activity });
  }
  return { agents, tasks, incomplete, data: { coordinator, departments: [...departments.values()], agents: rows } };
}
