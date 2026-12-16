import { z } from "zod";

const nonnegative = z.number().int().nonnegative();
export const nyxbotLimitsSchema = z.object({
  max_auto_continuations: nonnegative,
  max_auto_continuations_limit: nonnegative,
  max_live_subagents: nonnegative,
  max_live_subagents_limit: nonnegative,
  max_concurrent_subagent_turns: nonnegative,
  max_concurrent_subagent_turns_limit: nonnegative,
  max_group_handoffs: nonnegative,
  max_group_handoffs_limit: nonnegative,
  max_group_handoffs_per_hour: nonnegative,
  max_group_handoffs_per_hour_limit: nonnegative,
});

export const limitFields = [
  ["max_auto_continuations", "Automatic continuations", 0],
  ["max_live_subagents", "Personal specialists", 0],
  ["max_concurrent_subagent_turns", "Concurrent specialist turns", 1],
  ["max_group_handoffs", "Group hand-offs per message", 0],
  ["max_group_handoffs_per_hour", "Group hand-offs per hour", 0],
] as const;
type LimitKey = (typeof limitFields)[number][0];
export type NyxbotLimits = z.infer<typeof nyxbotLimitsSchema>;
export type LimitDraft = Partial<Record<LimitKey, string>>;

export function limitsPatch(draft: LimitDraft, baseline: NyxbotLimits, latest: NyxbotLimits) {
  const patch: Partial<Record<LimitKey, number>> = {};
  for (const [field, , minimum] of limitFields) {
    const raw = draft[field];
    if (raw === undefined || raw === String(baseline[field])) continue;
    if (latest[field] !== baseline[field]) return { error: "conflict" } as const;
    const value = Number(raw);
    if (!/^\d+$/.test(raw) || !Number.isSafeInteger(value) || value < minimum || value > latest[`${field}_limit`])
      return { error: "range", field } as const;
    if (value !== latest[field]) patch[field] = value;
  }
  return { patch } as const;
}
