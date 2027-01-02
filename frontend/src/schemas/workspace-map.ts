import { z } from "zod";
import { actor, askTimes, heldLimit, memberId, page as listPage, approvalFields, localWait, id, itemId, position, serviceWork } from "./assistant_workspaces";

const page = {
  partial: z.boolean(), next_cursor: z.string().min(1).max(512).nullish(), as_of: position,
};
const count = z.number().int().nonnegative();
const named = z.object({
  id: id("agt"), name: z.string(),
  chat: z.object({ agent: z.string().min(1), kind: z.enum(["nyxbot", "specialist"]) }).nullish(),
});
const ask = z.object({ id: id("ask").optional(), kind: z.string(), to: actor, pass_reason: z.string().nullish() });
export const wait = ask.extend({ item: itemId, from: actor.optional(), ...askTimes });
const need = z.object({
  kind: z.enum(["question", "review", "routing", "decision", "permission"]),
  ask_id: id("ask").optional(), created_at: z.iso.datetime({ offset: true }), sentence: z.string(),
  item: itemId.optional(), key: z.string().optional(), title: z.string().optional(),
  department: z.string().optional(), department_id: id("dep").optional(),
  template: z.string().optional(), values: z.object({ name: z.string(), detail: z.string().optional() }).optional(), detail: z.string().optional(),
  passed_by: z.string().optional(), passed_role: z.enum(["lead", "coordinator"]).optional(),
  approval_review: approvalFields.approval_review,
}).refine(row => row.kind === "permission" ? !!row.item && !!row.approval_review && !row.ask_id
  : !!row.ask_id && !row.approval_review && (!!row.item || row.kind === "question"));
export const waitPage = listPage(wait).extend({
  needs_you: z.object({ member: memberId.nullish(), partial: z.boolean(), items: need.array().max(1230) }).optional(),
});
export type Need = z.infer<typeof need>;

export function personalNeeds(list: z.infer<typeof waitPage>["needs_you"], member: string | null | undefined,
  canRespond: (approval?: Need["approval_review"]) => boolean) {
  if (!list || !member) return;
  if (member !== list.member) return canRespond() ? { rows: [], partial: true } : undefined;
  const mine = list.items.filter(row => canRespond(row.approval_review));
  if (!canRespond() && !mine.length) return;
  const unique = new Map(mine.map(row => [row.ask_id ?? row.approval_review!.card, row]));
  const rows = [...unique.values()].sort((a, b) => Date.parse(a.created_at) - Date.parse(b.created_at));
  return { rows, partial: list.partial };
}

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
  departments: z.array(z.object({ id: id("dep"), name: z.string(), leader: id("agt").nullish(), person: z.boolean(), has_roles: z.boolean().optional(), unknown_leader: z.boolean().optional() })).max(30),
  agents: z.array(agent).max(30),
});
const item = z.object({
  ...serviceWork, ...approvalFields, local_wait: localWait,
  id: itemId, key: z.string(), title: z.string(), status: z.string(), closed: z.boolean().optional(), used_up_limit: heldLimit.nullish(),
  parent_id: itemId.nullish(), department_id: id("dep").nullish(),
  assignee: actor.nullish(), holder: actor.nullish(), holds: z.array(z.string()),
  blocked_by: z.array(itemId).max(50), asks: z.array(ask), asks_left_out: count.optional(), handoffs: count,
});
export const workTree = z.object({
  ...page, root_id: itemId, items: z.array(item).max(30), agents: z.array(named), left_out: count,
  outside: z.array(z.object({
    id: itemId, key: z.string().nullish(), title: z.string().nullish(), status: z.string().nullish(), closed: z.boolean().optional(),
  })),
});

export type Named = z.infer<typeof named>;
export type Team = z.infer<typeof team>;
export type WorkTree = z.infer<typeof workTree>;
export type TreeItem = z.infer<typeof item>;
export type Ask = z.infer<typeof ask>;
export type Wait = z.infer<typeof wait>;
