import { z } from "zod";
import { historyEnum } from "./assistant-history-compat";

/**
 * Skill cards and skill runs (#2331). Readers are tolerant: unknown states,
 * wait kinds and action kinds read as `unknown`, and outcome, stale and step
 * codes stay plain strings, so a newer server never breaks parsing. Skill
 * text (names, outlines, reasons, step titles and details) is untrusted plain
 * text.
 */

const pinSchema = z.object({
  skill_id: z.string(),
  name: z.string(),
  version: z.string(),
});

export const skillReferenceSchema = z.object({
  skill_id: z.string(),
  name: z.string(),
  version: z.string(),
  sha256: z.string().default(""),
  dependencies: z.array(pinSchema).default([]),
});

const outlineStepSchema = z.object({
  id: z.string(),
  title: z.string(),
  text: z.string().default(""),
  uses: pinSchema.nullish(),
  asks_you: z.boolean().default(false),
});

export const skillCardStatusValues = [
  "open",
  "starting",
  "attaching",
  "started",
  "dismissed",
  "replaced",
  "stale",
] as const;

export const skillCardSchema = z.object({
  id: z.string(),
  proposal_id: z.string(),
  agent_id: z.string(),
  turn_id: z.string(),
  role: historyEnum(["main", "alternative"]),
  position: z.number().int().default(0),
  skill: skillReferenceSchema,
  outline: z.object({
    overview: z.string().default(""),
    steps: z.array(outlineStepSchema).default([]),
    needs: z.string().nullish(),
    produces: z.string().nullish(),
  }),
  reason: z.string().default(""),
  status: historyEnum(skillCardStatusValues),
  start_mode: historyEnum(["start", "add_and_start"]).nullish(),
  /** Why the card is stale or left an in-flight state (fixed code). */
  outcome: z.string().nullish(),
  /** Why Start is not offered while the thread is busy with another skill (fixed code). */
  start_blocked: z.string().nullish(),
  run_id: z.string().nullish(),
  refresh_pending: z.boolean().default(false),
  revision: z.number().int(),
  actions: z.object({
    start: z.boolean().default(false),
    dismiss: z.boolean().default(false),
    refresh: z.boolean().default(false),
  }),
  created_at: z.string(),
  updated_at: z.string(),
});
export type SkillCard = z.infer<typeof skillCardSchema>;

export const skillStepStateValues = [
  "to_do",
  "running",
  "waiting",
  "paused",
  "done",
  "skipped",
  "failed",
  "cancelled",
] as const;

export const skillWaitKindValues = ["acknowledgement", "approval", "connect_link", "question"] as const;

const runStepSchema = z.object({
  id: z.string(),
  title: z.string(),
  state: historyEnum(skillStepStateValues),
  detail: z.string().nullish(),
  uses: pinSchema.nullish(),
  asks_you: z.boolean().default(false),
  outcome: z.object({ code: z.string(), reason: z.string().nullish() }).nullish(),
  /** What the step waits for: the action card, approval or connect link by ID. */
  wait: z.object({ kind: historyEnum(skillWaitKindValues), id: z.string().nullish() }).nullish(),
  /** While the step runs: when it last became running (display only). */
  running_since: z.string().nullish(),
});
export type SkillRunStepRecord = z.infer<typeof runStepSchema>;

export const skillRunStateValues = ["running", "waiting", "paused", "done", "failed", "cancelled"] as const;

export const skillRunSchema = z.object({
  id: z.string(),
  card_id: z.string(),
  agent_id: z.string(),
  skill: skillReferenceSchema,
  state: historyEnum(skillRunStateValues),
  steps: z.array(runStepSchema),
  started_turn_id: z.string(),
  attempts: z.number().int().default(1),
  resume_pending: z.boolean().default(false),
  revision: z.number().int(),
  actions: z.object({
    stop: z.boolean().default(false),
    resume: z.boolean().default(false),
    retry: z.boolean().default(false),
  }),
  /** An ended run that can no longer continue as it was (fixed code). */
  stale: z.string().nullish(),
  created_at: z.string(),
  updated_at: z.string(),
  ended_at: z.string().nullish(),
});
export type SkillRun = z.infer<typeof skillRunSchema>;

export const skillActionKindValues = [
  "started",
  "attach_requested",
  "refresh_requested",
  "resumed",
  "retried",
] as const;

export const skillActionSchema = z.object({
  kind: historyEnum(skillActionKindValues),
  card_id: z.string(),
  run_id: z.string().nullish(),
});
export type SkillAction = z.infer<typeof skillActionSchema>;

/**
 * Keep the entries that parse; a malformed one never breaks its message.
 * `null` reads as empty; wrap in `.optional()` to keep an absent field absent.
 */
export function tolerantArray<T extends z.ZodType>(schema: T) {
  return z
    .array(z.unknown())
    .nullable()
    .transform((items): z.output<T>[] =>
      (items ?? []).flatMap((item) => {
        const parsed = schema.safeParse(item);
        return parsed.success ? [parsed.data] : [];
      }),
    );
}

/** `POST …/skill-cards/{card_id}/{start,dismiss,refresh}`. */
export const skillCardActionResponseSchema = z.object({
  outcome: z.string(),
  card: skillCardSchema,
  run: skillRunSchema.nullish(),
});
export type SkillCardActionResponse = z.infer<typeof skillCardActionResponseSchema>;

/** `POST …/skill-runs/{run_id}/{stop,resume,retry}`. */
export const skillRunActionResponseSchema = z.object({
  outcome: z.string(),
  reason: z.string().nullish(),
  run: skillRunSchema,
});
export type SkillRunActionResponse = z.infer<typeof skillRunActionResponseSchema>;

/** The live stream's identifier-only change frame. */
export const skillLiveFrameSchema = z.object({
  type: z.literal("skill"),
  conversation_id: z.string(),
  kind: historyEnum(["card", "run"]),
  id: z.string(),
  revision: z.number().int(),
});
