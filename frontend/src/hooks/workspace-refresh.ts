import type { InfiniteData, Query, QueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { itemId } from "@/schemas/assistant_workspaces";
import type { View } from "./use-assistant-workspaces";

const work = ["work", "item", "parts", "work_tree", "activity", "recurring", "github_issues"] as const;
const viewsByKind = {
  "work_item.created": work,
  "work_item.updated": work,
  "work_item.moved": [...work, "runs", "usage", "work_stats", "period_use"],
  "run.changed": ["team", "runs"],
  "run.progressed": ["runs"],
  "comment.created": ["comments", "item"],
  "guidance.sent": ["messages", "item", "activity"],
  "guidance.taken": ["messages", "item"],
  "ask.updated": ["questions", "waits", "item", "team", "work_tree", "activity", "mine"],
  "agent.updated": ["agents", "team", "workspace", "work_tree", "activity", "agent_keys"],
  "department.updated": ["departments", "agents", "team", "work_tree", "activity"],
  "connection.updated": ["connections", "agents", "workspace", "team", "activity"],
  "member.updated": ["members", "identity", "mine", "workspace", "roles", "agents", "team", "activity", "invitations"],
  "workspace.updated": ["workspace", "mine", "identity", "roles", "agents", "team", "period_use", "activity"],
  "trigger.updated": ["recurring", "github_issues"],
  "limit.reached": ["period_use", "activity", "usage", "item", "waits"],
} satisfies Record<string, readonly View[]>;

type Kind = keyof typeof viewsByKind;
const status = z.enum(["backlog", "queued", "working", "waiting", "in_review", "completed", "failed", "canceled", "rejected"]);
const hint = z.object({
  kind: z.enum(Object.keys(viewsByKind) as Kind[]),
  item: itemId.optional(), status: status.optional(), from: status.optional(),
}).refine(change => {
  switch (change.kind) {
    case "work_item.moved": return !!change.item && !!change.status && !!change.from;
    case "work_item.updated":
    case "work_item.created": return !!change.item && !!change.status;
    case "run.changed":
    case "comment.created":
    case "guidance.sent":
    case "guidance.taken": return !!change.item;
    default: return true;
  }
});
type Hint = z.infer<typeof hint>;
const hints = hint.array().nonempty();

export function changes(id?: string): Hint[] | undefined {
  if (!id) return;
  try {
    return hints.safeParse(JSON.parse(id)).data;
  } catch {
    return;
  }
}

function concerns({ queryKey, state }: Query, change: Hint) {
  const [, , , , view, item, filters] = queryKey;
  const views: readonly string[] = viewsByKind[change.kind];
  if (typeof view !== "string" || !views.includes(view)) return false;
  if (view === "work") {
    const status = (filters as { status?: string } | undefined)?.status;
    return !status || status === change.status || status === change.from;
  }
  if (view === "work_tree") return true;
  if (view === "parts") {
    const data = state.data as InfiniteData<{ items: { id: string }[] }> | undefined;
    return change.kind === "work_item.created" || !!data?.pages.some(page => page.items.some(row => row.id === change.item));
  }
  return !item || !change.item || item === change.item;
}

export function workspaceRefresh(client: QueryClient, account: readonly unknown[], workspace: string, snapshotOnly: () => boolean) {
  const pending = new Map<Query, number>();
  const last = new WeakMap<Query, number>();
  const cache = client.getQueryCache();

  function clear() {
    for (const timer of pending.values()) window.clearTimeout(timer);
    pending.clear();
  }

  function schedule(query: Query, immediate: boolean) {
    if (pending.has(query)) return;
    const delay = immediate ? 0 : Math.max(200, (last.get(query) ?? -Infinity) + 2000 - performance.now());
    const timer = window.setTimeout(function refresh() {
      if (pending.get(query) !== timer) return;
      // A change received during a read still needs a subsequent snapshot.
      if (!immediate && query.state.fetchStatus === "fetching" && query.promise) {
        void query.promise.then(refresh, refresh);
        return;
      }
      pending.delete(query);
      if (document.hidden || cache.get(query.queryHash) !== query) return;
      last.set(query, performance.now());
      void client.invalidateQueries({ queryKey: query.queryKey, exact: true });
    }, delay);
    pending.set(query, timer);
  }

  function request(batch?: Hint[], immediate = false, directory = true) {
    if (immediate) clear();
    if (document.hidden) return;
    for (const query of cache.findAll({ queryKey: account })) {
      const [, , , scope, view, , filters] = query.queryKey;
      if (scope !== workspace && !(directory && scope === undefined && view === "mine")) continue;
      if (batch && !batch.some(change => concerns(query, change))) continue;
      // The board uses the unfiltered list as its starting snapshot. Read
      // it again when returning to List, without replaying List here.
      if (batch && view === "work" && !filters && snapshotOnly()) {
        query.invalidate();
        continue;
      }
      schedule(query, immediate);
    }
  }
  return { request, clear };
}
