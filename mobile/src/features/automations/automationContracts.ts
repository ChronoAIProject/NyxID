import { translateApp, appLocale } from "../../i18n/appTranslation";
import { z } from "zod";

export function utf8Length(value: string): number {
  let length = 0;
  for (const character of value) {
    const code = character.codePointAt(0)!;
    length += code <= 0x7f ? 1 : code <= 0x7ff ? 2 : code <= 0xffff ? 3 : 4;
  }
  return length;
}

export const automationIdSchema = z.string().uuid();
export const automationReferenceSchema = z
  .string()
  .min(1)
  .max(256)
  .refine((value) => !/[\s\u0000-\u001f\u007f]/.test(value), {
    get error() {
      return () => translateApp("Enter a valid reference");
    },
  });
export const automationInstantSchema = z.string().datetime({ offset: true });
export const automationTimezoneSchema = z
  .string()
  .trim()
  .min(1)
  .max(100)
  .refine(
    (value) => {
      try {
        new Intl.DateTimeFormat(appLocale(), { timeZone: value });
        return true;
      } catch {
        return false;
      }
    },
    {
      get error() {
        return () => translateApp("Enter an IANA timezone");
      },
    },
  );
const scheduleOptions = {
  start: automationInstantSchema.nullish(),
  end: automationInstantSchema.nullish(),
  max_runs: z.number().int().min(1).max(1_000_000).nullish(),
  grace_seconds: z.number().int().min(1).max(86_400).nullish(),
};
export const scheduleSchema = z.discriminatedUnion("kind", [
  z.object({
    kind: z.literal("cron"),
    expression: z.string().min(1).max(256),
    timezone: automationTimezoneSchema,
    ...scheduleOptions,
  }),
  z.object({
    kind: z.literal("every"),
    amount: z.number().int().min(1).max(4_294_967_295),
    unit: z.enum(["minutes", "hours", "days"]),
    anchor: automationInstantSchema,
    ...scheduleOptions,
  }),
  z.object({
    kind: z.literal("at"),
    at: automationInstantSchema,
    ...scheduleOptions,
  }),
]);

export const automationStatusSchema = z.enum(["active", "disabled"]);
const automationOverlapSchema = z.enum(["skip", "queue"]);
export type AutomationSchedule = z.infer<typeof scheduleSchema>;

export const automationVerificationSchema = z.discriminatedUnion("mode", [
  z.object({ mode: z.literal("schedule") }),
  z.object({ mode: z.literal("token"), location: z.enum(["bearer", "query"]) }),
  z.object({
    mode: z.literal("hmac_sha256"),
    header_name: z.string().min(1).max(128),
  }),
]);
export type AutomationVerification = z.infer<
  typeof automationVerificationSchema
>;
export const deliverToSchema = z.discriminatedUnion("type", [
  z.object({ type: z.literal("thread") }),
  z.object({ type: z.literal("notification") }),
  z.object({ type: z.literal("chat"), chat_id: automationReferenceSchema }),
]);
export const automationDeliverySchema = z.discriminatedUnion("type", [
  z.object({
    type: z.literal("assistant"),
    agent_id: automationReferenceSchema,
    thread_policy: z.enum(["home", "dedicated", "new"]).nullish(),
    get instruction() {
      return z
        .string()
        .min(1)
        .refine(
          (value) => !!value.trim() && utf8Length(value) <= 8192,
          translateApp("Enter an instruction of up to 8 KB"),
        );
    },
    confirmation_policy: z.enum(["changes", "destructive"]).optional(),
    deliver_to: deliverToSchema,
  }),
  z.object({ type: z.literal("notification") }),
  z.object({ type: z.literal("webhook"), url: z.string().url() }),
  z.object({
    type: z.literal("agent"),
    conversation_id: automationReferenceSchema,
  }),
]);
export type AutomationDelivery = z.infer<typeof automationDeliverySchema>;

const automationRunOutcomeSchema = z.enum([
  "pending",
  "started",
  "waiting",
  "completed",
  "failed",
  "skipped",
]);

export const automationRunSchema = z.object({
  id: automationIdSchema,
  scheduled_at: automationInstantSchema,
  started_at: automationInstantSchema.nullable(),
  finished_at: automationInstantSchema.nullable(),
  outcome: automationRunOutcomeSchema,
  execution_outcome: automationRunOutcomeSchema.nullish(),
  notification_delivery: z
    .object({
      state: z.string(),
      reason: z.string().nullish(),
      message: z.string().nullish(),
      attempts: z.number().int().nonnegative(),
      http_status: z.number().int().nullish(),
      retry_at: automationInstantSchema.nullish(),
    })
    .nullish(),
  coordinator_deadline: automationInstantSchema.nullish(),
  wait_kind: z.string().nullish(),
  can_cancel: z.boolean().optional(),
  missed: z
    .object({
      count: z.number().int().nonnegative(),
      from: automationInstantSchema,
      through: automationInstantSchema,
    })
    .nullish(),
  reason: z.string().nullable(),
  failure_reason: z.object({ code: z.string().nullish() }).nullish(),
  // Non-assistant scheduler deliveries persist an empty thread sentinel.
  // Normalize it so consumers offer thread navigation only for real threads.
  thread_id: z
    .union([automationReferenceSchema, z.literal("")])
    .nullable()
    .transform((value) => (value === "" ? null : value)),
  duration_ms: z.number().int().nonnegative().nullable(),
});
export type AutomationRun = z.infer<typeof automationRunSchema>;
export const automationRunsCursorSchema = z
  .object({
    before: automationInstantSchema,
    before_id: automationIdSchema,
  })
  .strict();
export type AutomationRunsCursor = z.infer<typeof automationRunsCursorSchema>;
export const automationRunsSchema = z.object({
  runs: z.array(automationRunSchema).max(100),
  next_cursor: automationRunsCursorSchema.nullish(),
});
export type AutomationRunsPage = z.infer<typeof automationRunsSchema>;

export const automationSchema = z.object({
  id: automationIdSchema,
  user_id: automationReferenceSchema,
  label: z.string().min(1),
  user_service_id: automationReferenceSchema.nullable(),
  status: automationStatusSchema,
  source: z.enum(["webhook", "schedule"]).optional(),
  schedule: scheduleSchema.nullish(),
  overlap: automationOverlapSchema.optional(),
  last_run: automationRunSchema.nullish(),
  next_runs: z.array(automationInstantSchema).optional(),
  next_run_at: automationInstantSchema.nullish(),
  pause_reason: z.string().nullish(),
  verification: automationVerificationSchema,
  delivery: automationDeliverySchema,
  inbound_url: z.string().url().nullable(),
  created_at: automationInstantSchema,
  updated_at: automationInstantSchema,
});
export type Automation = z.infer<typeof automationSchema>;
export const automationListSchema = z.object({
  triggers: z.array(automationSchema),
});

const automationLabelSchema = z
  .string()
  .trim()
  .min(1)
  .max(128)
  .refine((label) => utf8Length(label) <= 128);

export const createAutomationSchema = z
  .object({
    label: automationLabelSchema,
    source: z.enum(["schedule", "webhook"]).optional(),
    schedule: scheduleSchema.optional(),
    overlap: automationOverlapSchema.optional(),
    watch_id: automationIdSchema.optional(),
    user_service_id: automationReferenceSchema.optional(),
    target_org_id: automationIdSchema.optional(),
    verification: automationVerificationSchema,
    delivery: automationDeliverySchema,
  })
  .strict();
export type CreateAutomationInput = z.input<typeof createAutomationSchema>;

export const updateAutomationSchema = z
  .object({
    label: automationLabelSchema.optional(),
    status: automationStatusSchema.optional(),
    schedule: scheduleSchema.optional(),
    overlap: automationOverlapSchema.optional(),
    delivery: automationDeliverySchema.optional(),
  })
  .strict();
export type UpdateAutomationInput = z.input<typeof updateAutomationSchema>;

export const updateAutomationResultSchema = z.object({
  trigger: automationSchema,
  delivery_signing_secret: z.string().min(1).nullable(),
  delivery_signing_key_id: z.string().nullish(),
});
export type UpdateAutomationResult = z.infer<
  typeof updateAutomationResultSchema
>;

export const createAutomationResultSchema = updateAutomationResultSchema.extend(
  {
    secret: z.string().min(1).nullable(),
  },
);
export type CreateAutomationResult = z.infer<
  typeof createAutomationResultSchema
>;

export const deleteAutomationResultSchema = z.object({
  message: z.string(),
});

export const automationSchedulePreviewSchema = z.object({
  description: z.string().optional(),
  next_runs: z.array(automationInstantSchema),
});

export const automationSetupSchema = z.object({
  label: automationLabelSchema,
  instruction: z.string(),
  agent_id: automationReferenceSchema,
  thread_policy: z.enum(["home", "dedicated", "new"]).nullish(),
  confirmation_policy: z.enum(["changes", "destructive"]),
});
export type AutomationSetup = z.infer<typeof automationSetupSchema>;

export const automationChannelListSchema = z.object({
  channel_agents: z.array(z.object({ id: automationReferenceSchema })),
});

export const automationChannelChatListSchema = z.object({
  chats: z.array(
    z.object({
      id: automationReferenceSchema,
      bot_label: z.string(),
      title: z.string().nullable().default(null),
      kind: z.string().nullable().default(null),
      allow_posts: z.boolean().default(false),
    }),
  ),
});
/** Only the saved timezone is needed to display automation history. */
export const automationSettingsSchema = z.object({
  timezone: automationTimezoneSchema
    .nullish()
    .transform((value) => value ?? null),
});

export function automationRunsPath(id: string, cursor?: AutomationRunsCursor) {
  const path = `/triggers/${automationIdSchema.parse(id)}/runs`;
  return cursor
    ? `${path}?${new URLSearchParams(automationRunsCursorSchema.parse(cursor))}`
    : path;
}
