import { z } from "zod";
import { actor, localWait, counter, id, itemId, page, position } from "./assistant_workspaces";

const time = z.iso.datetime({ offset: true });
const event = z.object({
  local_wait: localWait,
  position, time, kind: z.string(), actor: actor.nullish(), target: actor.nullish(),
  item: z.object({ id: itemId, key: z.string(), title: z.string(), root_id: itemId }).nullish(),
});
export const history = page(event).extend({ next_cursor: position.nullish() });
export type Entry = z.infer<typeof event>;

const row = z.object({
  id: z.string(), name: z.string(), key: z.string().nullish(),
  spend_micros: counter.nullish(), runs: counter, runs_of_unknown_cost: counter,
  credit_source: z.enum(["own_plan", "pending"]).optional(),
  amount_unreported: z.boolean().optional(), tokens: counter.optional(),
});
export type Usage = z.infer<typeof row>;
export const breakdowns = { workspace: "wsp", root: "wrk", department: "dep", agent: "agt" } as const;
export type Group = keyof typeof breakdowns;
export function report(by: Group) {
  return page(row.extend({ id: id(breakdowns[by]) })).extend({ counted_since: time });
}

const count = z.number().int().nonnegative();
const milliseconds = z.number().nonnegative().nullable();
const stats = z.object({
  id: z.string(), name: z.string(), completed: count, timed: count,
  failed: count, canceled: count, rejected: count, mean_ms: milliseconds, median_ms: milliseconds,
});
export type WorkStats = z.infer<typeof stats>;
export type StatsGroup = "agent" | "department";
export function workStats(by: StatsGroup) {
  const item = stats.extend({ id: id(breakdowns[by]).or(z.literal("unattributed")) })
    .refine(r => r.timed <= r.completed && (r.timed > 0) === (r.mean_ms != null) && (r.timed > 0) === (r.median_ms != null));
  return z.discriminatedUnion("status", [
    page(item).extend({ status: z.literal("ok"), items: item.array().max(200) }),
    z.object({ status: z.enum(["unavailable", "range_too_large"]), next_cursor: z.null().optional() }),
  ]);
}

const meter = z.object({
  department: id("dep").nullish(), daily: z.boolean(), metric: z.enum(["runs", "spend", "unknown"]),
  seconds: z.number().int().positive(), limit: counter, used: counter.nullish(), left: counter.nullish(),
  used_up: z.boolean(), resets_at: time.nullish(), next_room_at: time.nullish(),
});
export const period = z.object({ limits: meter.array().max(30), used_up: z.boolean(), resets_at: time.nullish() });
export type Meter = z.infer<typeof meter>;
