import type { InfiniteData, Query, QueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { itemId } from "@/schemas/assistant_workspaces";
import type { View } from "./use-assistant-workspaces";

const work = ["work", "item", "parts", "work_tree", "team", "waits", "agents", "activity", "recurring", "github_issues"] as const;
const run = ["contract_run", "contract_graph", "contract_history"] as const;
const viewsByKind = {
  "contract.changed": ["contracts", "contract", "contract_versions", "contract_version"],
  "work_item.created": work,
  "work_item.updated": [...work, ...run, "usage"],
  "work_item.moved": [...work, ...run, "runs", "usage", "work_stats", "period_use", "cma-agents"],
  "run.changed": ["team", "runs"],
  "run.progressed": ["runs"],
} satisfies Record<string, readonly (View | "cma-agents")[]>;

type Kind = keyof typeof viewsByKind;
const status = z.enum(["backlog", "queued", "working", "waiting", "in_review", "completed", "failed", "canceled", "rejected"]);
const hint = z.object({
  kind: z.enum(Object.keys(viewsByKind) as Kind[]),
  item: itemId.optional(), status: status.optional(), from: status.optional(),
}).refine(change => {
  switch (change.kind) {
    case "contract.changed": return !change.item && !change.status && !change.from;
    case "work_item.moved": return !!change.item && !!change.status && !!change.from;
    case "work_item.updated":
    case "work_item.created": return !!change.item && !!change.status;
    case "run.changed": return !!change.item;
    case "run.progressed": return true;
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
  const filter = filters as { status?: string; may_start_for?: string; by?: string } | undefined;
  // A working goal can stop waiting for its parts without changing status.
  if (view === "work") {
    const status = filter?.status;
    return !status || status === "working" || status === change.status || status === change.from;
  }
  // The breakdown by goal includes its current name.
  if (view === "usage" && change.kind === "work_item.updated") return filter?.by === "root";
  // A detail includes the parent's state and costs from descendants.
  // Hints do not carry the tree, so any work change may affect it.
  if (view === "item" || view === "work_tree") return true;
  if (view === "agents") return filter?.may_start_for === change.item;
  if (view === "parts") {
    const data = state.data as InfiniteData<{ items: { id: string; status: string }[] }> | undefined;
    return !data || state.fetchStatus === "fetching" || change.kind === "work_item.created" ||
      data.pages.some(page => page.items.some(row => row.id === change.item || row.status === "working"));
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
      // Defer List until it opens, unless an in-flight read would clear
      // the invalidation. In that case schedule the usual trailing read.
      if (batch && view === "work" && !filters && snapshotOnly() && query.state.fetchStatus === "idle") {
        query.invalidate();
        continue;
      }
      schedule(query, immediate);
    }
  }
  return { request, clear };
}
