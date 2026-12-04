import { z } from "zod";
import { historyEnum } from "./assistantHistoryCompat";

/**
 * Skill cards and skill runs (#2331), the same contract as the web. Readers
 * are tolerant: unknown states, wait kinds and action kinds read as
 * `unknown`; outcome, stale, blocked and step codes stay plain strings. Skill
 * text (names, outlines, reasons, step titles and details) is untrusted plain
 * text.
 */

const pinSchema = z.object({
  skill_id: z.string(),
  name: z.string(),
  version: z.string(),
});

const skillReferenceSchema = z.object({
  skill_id: z.string(),
  name: z.string(),
  version: z.string(),
  sha256: z.string().default(""),
  dependencies: z.array(pinSchema).default([]),
});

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
    steps: z
      .array(
        z.object({
          id: z.string(),
          title: z.string(),
          text: z.string().default(""),
          uses: pinSchema.nullish(),
          asks_you: z.boolean().default(false),
        }),
      )
      .default([]),
    needs: z.string().nullish(),
    produces: z.string().nullish(),
  }),
  reason: z.string().default(""),
  status: historyEnum([
    "open",
    "starting",
    "attaching",
    "started",
    "dismissed",
    "replaced",
    "stale",
  ]),
  start_mode: historyEnum(["start", "add_and_start"]).nullish(),
  /** Why the card is stale or left an in-flight state (fixed code). */
  outcome: z.string().nullish(),
  /** Why Start is not offered while the thread is busy (fixed code). */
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

const runStepSchema = z.object({
  id: z.string(),
  title: z.string(),
  state: historyEnum([
    "to_do",
    "running",
    "waiting",
    "paused",
    "done",
    "skipped",
    "failed",
    "cancelled",
  ]),
  detail: z.string().nullish(),
  uses: pinSchema.nullish(),
  asks_you: z.boolean().default(false),
  outcome: z
    .object({ code: z.string(), reason: z.string().nullish() })
    .nullish(),
  /** What the step waits for: the action card, approval or connect link by ID. */
  wait: z
    .object({
      kind: historyEnum([
        "acknowledgement",
        "approval",
        "connect_link",
        "question",
      ]),
      id: z.string().nullish(),
    })
    .nullish(),
  /** While the step runs: when it last became running (display only). */
  running_since: z.string().nullish(),
});
export type SkillRunStep = z.infer<typeof runStepSchema>;

export const skillRunSchema = z.object({
  id: z.string(),
  card_id: z.string(),
  agent_id: z.string(),
  skill: skillReferenceSchema,
  state: historyEnum([
    "running",
    "waiting",
    "paused",
    "done",
    "failed",
    "cancelled",
  ]),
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

export const skillActionSchema = z.object({
  kind: historyEnum([
    "started",
    "attach_requested",
    "refresh_requested",
    "resumed",
    "retried",
  ]),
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
export type SkillCardActionResponse = z.infer<
  typeof skillCardActionResponseSchema
>;

/** `POST …/skill-runs/{run_id}/{stop,resume,retry}`. */
export const skillRunActionResponseSchema = z.object({
  outcome: z.string(),
  reason: z.string().nullish(),
  run: skillRunSchema,
});
export type SkillRunActionResponse = z.infer<
  typeof skillRunActionResponseSchema
>;

export type SkillCardActionKind = "start" | "dismiss" | "refresh";
export type SkillRunActionKind = "stop" | "resume" | "retry";
