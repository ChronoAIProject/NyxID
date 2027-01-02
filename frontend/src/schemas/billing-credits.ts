import { CREDIT_SCALE, parseCredits } from "@/lib/credits";
import { creditsSchema } from "./credits";
import { z } from "zod";
import { billingMetricSchema } from "@/schemas/billing";

export const billingTargetKindSchema = z.enum([
  "all_users",
  "selected_users",
  "org_members",
  "groups",
]);
export const creditGrantStatusSchema = z.enum([
  "active",
  "consumed",
  "expired",
  "revoked",
]);
export const creditGrantActivationStateSchema = z.enum([
  "active",
  "pending_activation",
]);
export const allowanceRecurrenceSchema = z.enum([
  "one_time",
  "daily",
  "weekly",
  "monthly",
]);
export const scheduleRecurrenceSchema = z.enum(["daily", "weekly", "monthly"]);
export const scheduleTimingSchema = z.enum(["calendar", "recipient"]);
export const creditExpiryPolicySchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("end_of_period") }),
  z.object({
    kind: z.literal("after_days"),
    days: z.number().int().min(1).max(3_650),
  }),
  z.object({ kind: z.literal("never") }),
]);

export const billingServiceScopeSchema = z.object({
  all_services: z.boolean(),
  service_ids: z.array(z.string()),
  service_slugs: z.array(z.string()),
});

export const serviceLimitSchema = z.object({
  key: z.string(),
  label: z.string().nullable().optional(),
  service_ids: z.array(z.string()),
  service_slugs: z.array(z.string()),
  limit: creditsSchema,
  consumed: creditsSchema,
  reserved: creditsSchema,
  held: creditsSchema.optional(),
});

export const creditGrantSchema = z.object({
  allow_org_transfer: z.boolean().optional(),
  transferred_out: creditsSchema.optional(),
  transfer_source_grant_id: z.string().nullable().optional(),
  active_transferred_children_count: z.number().int().nonnegative().optional(),
  service_limits: z.array(serviceLimitSchema).optional(),
  id: z.string(),
  batch_id: z.string(),
  schedule_id: z.string().nullable().optional(),
  period_start: z.string().nullable().optional(),
  recipient_user_id: z.string(),
  recipient_email: z.string().nullable().optional(),
  recipient_display_name: z.string().nullable().optional(),
  recipient_billing_enabled: z.boolean().optional(),
  activation_state: creditGrantActivationStateSchema,
  target_kind: billingTargetKindSchema,
  target_org_ids: z.array(z.string()).optional(),
  target_group_ids: z.array(z.string()).optional(),
  reclaimed: creditsSchema.optional(),
  terminal_amount: creditsSchema.optional(),
  used: creditsSchema.optional(),
  held: creditsSchema.optional(),
  available: creditsSchema.optional(),
  revoke_requested_at: z.string().nullable().optional(),
  amount_credits: z.number().int().nonnegative(),
  amount: creditsSchema.optional(),
  amount_micros: z.number().int().nonnegative(),
  remaining: creditsSchema.optional(),
  remaining_micros: z.number().int().nonnegative(),
  reserved: creditsSchema.optional(),
  reserved_micros: z.number().int().nonnegative(),
  scope: billingServiceScopeSchema,
  expires_at: z.string().nullable().optional(),
  reason: z.string().nullable().optional(),
  granted_by: z.string(),
  status: creditGrantStatusSchema,
  created_at: z.string(),
  updated_at: z.string(),
  consumed_at: z.string().nullable().optional(),
  expired_at: z.string().nullable().optional(),
  revoked_at: z.string().nullable().optional(),
});

export const creditGrantListSchema = z.object({
  grants: z.array(creditGrantSchema),
  page: z.number().int().positive(),
  per_page: z.number().int().nonnegative(),
  total: z.number().int().nonnegative(),
});

export const adminCreditGrantSchema = creditGrantSchema.extend({
  recipient_billing_enabled: z.boolean(),
});

export const adminCreditGrantListSchema = creditGrantListSchema.extend({
  grants: z.array(adminCreditGrantSchema),
});

export const creditSchedulePeriodSchema = z.object({
  allow_org_transfer: z.boolean().optional(),
  service_limits: z.array(serviceLimitSchema).optional(),
  target_user_ids: z.array(z.string()).optional(),
  target_kind: billingTargetKindSchema.optional(),
  target_org_ids: z.array(z.string()).optional(),
  target_group_ids: z.array(z.string()).optional(),
  start: z.string(),
  end: z.string(),
  status: z.enum(["disbursing", "complete"]),
  disbursed_count: z.number().int().nonnegative(),
  amount: creditsSchema.optional(),
  amount_micros: z.number().int().nonnegative(),
  expires_at: z.string().nullable().optional(),
  completed_at: z.string().nullable().optional(),
});

export const creditScheduleRecipientSchema = z.object({
  recipient_user_id: z.string(),
  recipient_email: z.string().nullable().optional(),
  recipient_display_name: z.string().nullable().optional(),
  recipient_billing_enabled: z.boolean(),
});

export const creditScheduleSchema = z.object({
  allow_org_transfer: z.boolean().optional(),
  service_limits: z.array(serviceLimitSchema).optional(),
  id: z.string(),
  amount_credits: z.number().int().nonnegative(),
  amount: creditsSchema.optional(),
  amount_micros: z.number().int().nonnegative(),
  recurrence: scheduleRecurrenceSchema,
  timing: scheduleTimingSchema.optional(),
  expiry: creditExpiryPolicySchema,
  target_kind: billingTargetKindSchema,
  target_org_ids: z.array(z.string()).optional(),
  target_group_ids: z.array(z.string()).optional(),
  target_user_ids: z.array(z.string()),
  scope: billingServiceScopeSchema,
  reason: z.string().nullable().optional(),
  is_active: z.boolean(),
  created_by: z.string(),
  created_at: z.string(),
  updated_at: z.string(),
  last_period_start: z.string().nullable().optional(),
  last_disbursed_at: z.string().nullable().optional(),
  skipped_periods: z.number().int().nonnegative(),
  current_period: creditSchedulePeriodSchema.nullable().optional(),
  recipients: z.array(creditScheduleRecipientSchema).optional(),
});

export const creditScheduleListSchema = z.object({
  schedules: z.array(creditScheduleSchema),
});

const scheduleFormExpiryPolicySchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("end_of_period") }),
  z.object({
    kind: z.literal("after_days"),
    days: z.union([z.number(), z.nan()]),
  }),
  z.object({ kind: z.literal("never") }),
]);

export const serviceLimitInputSchema = z.object({
  label: z.string().trim().max(120),
  service_refs: z
    .array(z.string())
    .min(1, "Select at least one service")
    .max(100),
  amount: creditsSchema.refine(
    (v) => creditsSchema.safeParse(v).success && parseCredits(v) > 0n,
    "Enter a positive credit limit",
  ),
});
export const scheduleFormSchema = z
  .object({
    allow_org_transfer: z.boolean().optional(),
    amount: creditsSchema.optional(),
    service_limits: z.array(serviceLimitInputSchema).optional(),
    amount_credits: z.number().int().min(0).max(1_000_000),
    recurrence: scheduleRecurrenceSchema,
    timing: scheduleTimingSchema.optional(),
    expiry: scheduleFormExpiryPolicySchema,
    target_kind: billingTargetKindSchema,
    target_org_ids: z.array(z.string()).optional(),
    target_group_ids: z.array(z.string()).optional(),
    target_user_ids: z.array(z.string()).max(500),
    all_services: z.boolean(),
    service_refs: z.array(z.string()).max(100),
    reason: z.string().trim().max(2_000),
  })
  .superRefine((value, ctx) => {
    refineBillingTargets(value, ctx);
    if (
      value.amount === undefined
        ? value.amount_credits < 1
        : !creditsSchema.safeParse(value.amount).success ||
          parseCredits(value.amount) <= 0n ||
          parseCredits(value.amount) > 1_000_000n * CREDIT_SCALE
    )
      ctx.addIssue({
        code: "custom",
        path: [value.amount === undefined ? "amount_credits" : "amount"],
        message: "Enter a positive amount up to 1,000,000 credits",
      });
    if (value.service_limits && value.amount)
      refineServiceLimits(
        {
          ...value,
          amount: value.amount,
          service_limits: value.service_limits,
        },
        ctx,
      );
    if (
      value.expiry.kind === "after_days" &&
      (!Number.isInteger(value.expiry.days) ||
        value.expiry.days < 1 ||
        value.expiry.days > 3_650)
    ) {
      ctx.addIssue({
        code: "custom",
        path: ["expiry", "days"],
        message: "Enter 1 to 3,650 days",
      });
    }
    if (!value.all_services && value.service_refs.length === 0) {
      ctx.addIssue({
        code: "custom",
        path: ["service_refs"],
        message: "Select at least one service",
      });
    }
    if (value.all_services && value.service_refs.length > 0) {
      ctx.addIssue({
        code: "custom",
        path: ["service_refs"],
        message: "All-service schedules cannot include selected services",
      });
    }
  });

export const issueGrantFormSchema = z
  .object({
    allow_org_transfer: z.boolean().optional(),
    amount_credits: z.number().int().min(1).max(1_000_000),
    target_kind: billingTargetKindSchema,
    target_org_ids: z.array(z.string()).optional(),
    target_group_ids: z.array(z.string()).optional(),
    target_user_ids: z.array(z.string()).max(500),
    all_services: z.boolean(),
    service_refs: z.array(z.string()).max(100),
    expires_at: z.string(),
    reason: z.string().trim().max(2_000),
  })
  .superRefine((value, ctx) => {
    refineBillingTargets(value, ctx);
    if (!value.all_services && value.service_refs.length === 0) {
      ctx.addIssue({
        code: "custom",
        path: ["service_refs"],
        message: "Select at least one service",
      });
    }
    if (value.expires_at) {
      const expiry = new Date(value.expires_at).getTime();
      if (!Number.isFinite(expiry)) {
        ctx.addIssue({
          code: "custom",
          path: ["expires_at"],
          message: "Enter a valid expiry",
        });
      } else if (expiry <= Date.now()) {
        ctx.addIssue({
          code: "custom",
          path: ["expires_at"],
          message: "Expiry must be in the future",
        });
      }
    }
  });

export const issueGrantResponseSchema = z.object({
  target_kind: billingTargetKindSchema.optional(),
  target_org_ids: z.array(z.string()).optional(),
  target_group_ids: z.array(z.string()).optional(),
  batch_id: z.string(),
  created_count: z.number().int().positive(),
  activated_count: z.number().int().nonnegative(),
  pending_activation_count: z.number().int().nonnegative(),
  recipients: z.array(
    z.object({
      recipient_user_id: z.string(),
      recipient_billing_enabled: z.boolean(),
      activation_state: creditGrantActivationStateSchema,
    }),
  ),
});

export const usageAllowanceSchema = z.object({
  id: z.string(),
  bundle_id: z.string().nullable().optional(),
  service_id: z.string(),
  service_slug: z.string(),
  metric: billingMetricSchema,
  quantity: z.number().int().positive(),
  recurrence: allowanceRecurrenceSchema,
  target_kind: billingTargetKindSchema,
  target_org_ids: z.array(z.string()).optional(),
  target_group_ids: z.array(z.string()).optional(),
  target_user_ids: z.array(z.string()),
  is_active: z.boolean(),
  created_by: z.string(),
  created_at: z.string(),
  updated_at: z.string(),
});

export const usageAllowanceListSchema = z.object({
  allowances: z.array(usageAllowanceSchema),
});

export const allowanceFormSchema = z
  .object({
    metric: billingMetricSchema.optional(),
    service_ref: z.string().min(1, "Select a service"),
    quantity: z.number().int().min(1).max(1_000_000_000_000),
    recurrence: allowanceRecurrenceSchema,
    target_kind: billingTargetKindSchema,
    target_org_ids: z.array(z.string()).optional(),
    target_group_ids: z.array(z.string()).optional(),
    target_user_ids: z.array(z.string()).max(500),
  })
  .superRefine((value, ctx) => {
    refineBillingTargets(value, ctx);
  });

export const userAllowanceBalanceSchema = z.object({
  allowance: usageAllowanceSchema,
  period_start: z.string(),
  period_end: z.string().nullable().optional(),
  consumed_quantity: z.number().int().nonnegative(),
  reserved_quantity: z.number().int().nonnegative(),
  remaining_quantity: z.number().int().nonnegative(),
  held_quantity: z.number().int().nonnegative().optional(),
  total_quantity: z.number().int().nonnegative().optional(),
});

export const userAllowanceListSchema = z.object({
  allowances: z.array(userAllowanceBalanceSchema),
});

export type CreditGrant = z.infer<typeof creditGrantSchema>;
export type AdminCreditGrant = z.infer<typeof adminCreditGrantSchema>;
export type CreditGrantList = z.infer<typeof creditGrantListSchema>;
export type IssueGrantResponse = z.infer<typeof issueGrantResponseSchema>;
export type IssueGrantForm = z.infer<typeof issueGrantFormSchema>;
export type CreditExpiryPolicy = z.infer<typeof creditExpiryPolicySchema>;
export type CreditSchedule = z.infer<typeof creditScheduleSchema>;
export type ScheduleForm = z.infer<typeof scheduleFormSchema>;
export type UsageAllowance = z.infer<typeof usageAllowanceSchema>;
export type AllowanceForm = z.infer<typeof allowanceFormSchema>;
export type UserAllowanceBalance = z.infer<typeof userAllowanceBalanceSchema>;

export type BillingTargetKind = z.infer<typeof billingTargetKindSchema>;

export function refineBillingTargets(
  value: {
    target_kind: BillingTargetKind;
    allow_org_transfer?: boolean;
    target_user_ids: string[];
    target_org_ids?: string[];
    target_group_ids?: string[];
  },
  ctx: z.RefinementCtx,
) {
  if (value.allow_org_transfer && value.target_kind !== "selected_users") {
    ctx.addIssue({
      code: "custom",
      path: ["allow_org_transfer"],
      message:
        "Only individually selected people may receive transferable credits",
    });
  }
  for (const [kind, field, label] of [
    ["selected_users", "target_user_ids", "owner"],
    ["org_members", "target_org_ids", "organization"],
    ["groups", "target_group_ids", "group"],
  ] as const) {
    const ids = value[field] ?? [];
    if (kind === value.target_kind) {
      if (ids.length === 0 || ids.length > 500) {
        ctx.addIssue({
          code: "custom",
          path: [field],
          message: `Select 1 to 500 ${label}s`,
        });
      }
      if (
        ids.some((id) => !id.trim() || id !== id.trim()) ||
        new Set(ids).size !== ids.length
      ) {
        ctx.addIssue({
          code: "custom",
          path: [field],
          message: "Selections must be unique and non-empty",
        });
      }
    } else if (ids.length > 0) {
      ctx.addIssue({
        code: "custom",
        path: [field],
        message: "Clear selections for other recipient kinds",
      });
    }
  }
}

export const allowanceUnitSchema = z.object({
  metric: billingMetricSchema,
  quantity: z.number().int().min(1).max(1_000_000_000_000),
  recurrence: allowanceRecurrenceSchema,
});
export const allowanceBundleFormSchema = z
  .object({
    service_ref: z.string().min(1, "Select a service"),
    target_kind: billingTargetKindSchema,
    target_user_ids: z.array(z.string()).max(500),
    target_org_ids: z.array(z.string()).optional(),
    target_group_ids: z.array(z.string()).optional(),
    units: z.array(allowanceUnitSchema).min(1).max(16),
  })
  .superRefine((value, ctx) => {
    refineBillingTargets(value, ctx);
    if (new Set(value.units.map((u) => u.metric)).size !== value.units.length) {
      ctx.addIssue({
        code: "custom",
        path: ["units"],
        message: "Choose each unit only once",
      });
    }
  });
export const allowanceBundleResponseSchema = z.object({
  bundle_id: z.string(),
  allowances: z.array(usageAllowanceSchema),
});
export type AllowanceBundleForm = z.infer<typeof allowanceBundleFormSchema>;

export const allocationAmountSchema = creditsSchema.refine(
  (v) =>
    creditsSchema.safeParse(v).success &&
    parseCredits(v) > 0n &&
    parseCredits(v) <= 1_000_000n * CREDIT_SCALE,
  "Enter more than zero and at most 1,000,000 credits",
);

export const allocationFormSchema = z
  .object({
    allow_org_transfer: z.boolean().optional(),
    amount: allocationAmountSchema,
    recurrence: z.enum(["one_time", "daily", "weekly", "monthly"]),
    timing: scheduleTimingSchema.optional(),
    expires_at: z.string(),
    expiry: scheduleFormExpiryPolicySchema,
    target_kind: billingTargetKindSchema,
    target_user_ids: z.array(z.string()).max(500),
    target_org_ids: z.array(z.string()).max(500),
    target_group_ids: z.array(z.string()).max(500),
    all_services: z.boolean(),
    service_refs: z.array(z.string()).max(100),
    service_limits: z.array(serviceLimitInputSchema).max(20),
    reason: z.string().trim().max(2_000),
  })
  .superRefine((value, ctx) => {
    refineBillingTargets(value, ctx);
    if (!value.all_services && !value.service_refs.length)
      ctx.addIssue({
        code: "custom",
        path: ["service_refs"],
        message: "Select eligible services",
      });
    if (
      value.recurrence === "one_time" &&
      value.expires_at &&
      (!Number.isFinite(Date.parse(value.expires_at)) ||
        Date.parse(value.expires_at) <= Date.now())
    )
      ctx.addIssue({
        code: "custom",
        path: ["expires_at"],
        message: "Choose a future expiry",
      });
    if (
      value.recurrence !== "one_time" &&
      value.expiry.kind === "after_days" &&
      (!Number.isInteger(value.expiry.days) ||
        value.expiry.days < 1 ||
        value.expiry.days > 3650)
    )
      ctx.addIssue({
        code: "custom",
        path: ["expiry", "days"],
        message: "Enter 1 to 3,650 days",
      });
    refineServiceLimits(value, ctx);
  });
export type AllocationForm = z.infer<typeof allocationFormSchema>;

export function refineServiceLimits(
  value: {
    amount: string;
    all_services: boolean;
    service_refs: string[];
    service_limits: z.infer<typeof serviceLimitInputSchema>[];
  },
  ctx: z.RefinementCtx,
) {
  const seen = new Set<string>();
  value.service_limits.forEach((rule, index) => {
    if (
      creditsSchema.safeParse(rule.amount).success &&
      creditsSchema.safeParse(value.amount).success &&
      parseCredits(rule.amount) > parseCredits(value.amount)
    )
      ctx.addIssue({
        code: "custom",
        path: ["service_limits", index, "amount"],
        message: "A limit cannot exceed the shared total",
      });
    rule.service_refs.forEach((id) => {
      if (seen.has(id))
        ctx.addIssue({
          code: "custom",
          path: ["service_limits", index, "service_refs"],
          message: "Each service can belong to only one limit",
        });
      if (!value.all_services && !value.service_refs.includes(id))
        ctx.addIssue({
          code: "custom",
          path: ["service_limits", index, "service_refs"],
          message: "Limits must select eligible services",
        });
      seen.add(id);
    });
  });
}
export const allocationSummarySchema = z.object({
  allocations_v1: z.boolean(),
  recipient_schedules: z.boolean().optional(),
  schedule_seeding: z.boolean().optional(),
  summary: z.object({
    remaining: creditsSchema,
    unreserved: creditsSchema,
    held: creditsSchema,
    pending_activation: creditsSchema,
    pending_reclaim: creditsSchema,
    expired_awaiting_cleanup: creditsSchema,
    restricted: creditsSchema,
    generated_at: z.string(),
  }),
});

export const seedScheduleResponseSchema = z.object({
  period_start: z.string(),
  created_count: z.number().int().nonnegative(),
  existing_count: z.number().int().nonnegative(),
  pending_activation_count: z.number().int().nonnegative(),
  next_user_id: z.string().nullable(),
});

export const billingBenefitsSchema = z.object({
  summary: allocationSummarySchema.shape.summary,
  grants: z.array(creditGrantSchema),
  total_grants: z.number().int().nonnegative(),
  page: z.number().int().positive(),
  per_page: z.number().int().positive(),
  allowances: z.array(userAllowanceBalanceSchema),
});
