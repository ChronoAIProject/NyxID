import { z } from "zod";
import { actor, approvalFields, localWait, id, itemId, position, serviceWork } from "./assistant_workspaces";

const page = {
  partial: z.boolean(), next_cursor: z.string().min(1).max(512).nullish(), as_of: position,
};
const count = z.number().int().nonnegative();
const named = z.object({
  id: id("agt"), name: z.string(),
  chat: z.object({ agent: z.string().min(1), kind: z.enum(["nyxbot", "specialist"]) }).nullish(),
});
const ask = z.object({ id: id("ask").optional(), kind: z.string(), to: actor, pass_reason: z.string().nullish() });
export const wait = ask.extend({ item: itemId });
const work = z.object({ id: itemId, key: z.string(), title: z.string(), root_id: itemId });
const agent = named.extend({
  ...serviceWork, local_wait: localWait,
  offline: z.boolean().optional(), last_seen_at: z.string().nullish(),
  department_ids: z.array(id("dep")).max(10), department_count: count,
  capabilities: z.array(z.string()), state: z.string(), enabled: z.boolean(), connected: z.boolean(),
  active_runs: count, work: z.array(work).max(10).nullish(),
  asks: z.array(z.object({ kind: z.string(), count })).nullish(),
});
export const team = z.object({
  ...page, coordinator: id("agt").nullish(),
  departments: z.array(z.object({ id: id("dep"), name: z.string(), leader: id("agt").nullish(), person: z.boolean(), unknown_leader: z.boolean().optional() })).max(30),
  agents: z.array(agent).max(30),
});
const item = z.object({
  ...serviceWork, ...approvalFields, local_wait: localWait,
  id: itemId, key: z.string(), title: z.string(), status: z.string(),
  parent_id: itemId.nullish(), department_id: id("dep").nullish(),
  assignee: actor.nullish(), holder: actor.nullish(), holds: z.array(z.string()),
  blocked_by: z.array(itemId).max(50), asks: z.array(ask), asks_left_out: count.optional(), handoffs: count,
});
export const workTree = z.object({
  ...page, root_id: itemId, items: z.array(item).max(30), agents: z.array(named), left_out: count,
  outside: z.array(z.object({
    id: itemId, key: z.string().nullish(), title: z.string().nullish(), status: z.string().nullish(),
  })),
});

export type Named = z.infer<typeof named>;
export type Team = z.infer<typeof team>;
export type WorkTree = z.infer<typeof workTree>;
export type TreeItem = z.infer<typeof item>;
export type Ask = z.infer<typeof ask>;
export type Wait = z.infer<typeof wait>;
