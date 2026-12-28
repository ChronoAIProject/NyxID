import { billingSections } from "@/lib/billing-sections";
import { creditsSchema } from "./credits";
import { BILLING_METRICS } from "./billing-metrics";
import { z } from "zod";

export const BILLING_USAGE_PERIODS = [
  "24h",
  "7d",
  "30d",
  "90d",
  "all",
] as const;

export type BillingUsagePeriod = (typeof BILLING_USAGE_PERIODS)[number];

export const billingUsageGroupSchema = z.enum([
  "service", "operation", "model", "agent", "layer", "metric",
]);
export type BillingUsageGroup = z.infer<typeof billingUsageGroupSchema>;

export const BILLING_SERVICE_FILTER_LIMIT = 50;
const billingServiceKeySchema = z.string().trim().min(1).max(200);

export const billingSearchSchema = z.object({
  ownerId: z.string().uuid().optional().catch(undefined),
  section: z.unknown().transform(value => billingSections.normalize(value)).optional(),
  tab: z.enum(["billing", "usage"]).optional().catch(undefined),
  period: z.enum(BILLING_USAGE_PERIODS).optional().catch(undefined),
  usageGroup: billingUsageGroupSchema.optional().catch(undefined),
  /** Legacy single-service filter; `services` wins when both are present. */
  service: billingServiceKeySchema.optional().catch(undefined),
  services: z
    .array(z.unknown())
    .transform((values) =>
      [
        ...new Set(
          values.flatMap((value) => {
            const parsed = billingServiceKeySchema.safeParse(value);
            return parsed.success ? [parsed.data] : [];
          }),
        ),
      ].slice(0, BILLING_SERVICE_FILTER_LIMIT),
    )
    .optional()
    .catch(undefined),
  /** One-shot deep link: open the Add credits dialog on arrival. */
  action: z.enum(["topup"]).optional().catch(undefined),
});

export function normalizeBillingSearch(search: Record<string, unknown>) {
  const parsed = billingSearchSchema.parse(search);
  return {
    tab: parsed.tab ?? "billing",
    section: parsed.section,
    period: parsed.period ?? "30d",
    usageGroup: parsed.usageGroup,
    services:
      parsed.services ??
      (parsed.service && parsed.service !== "all" ? [parsed.service] : []),
    action: parsed.action,
    ownerId: parsed.ownerId,
  };
}
export type BillingSearch = ReturnType<typeof normalizeBillingSearch>;

// Optional for compatibility with servers predating exact settlement display.
const fundingBreakdownShape = {
  funding_pending: z.boolean().optional(),
  estimated_credits: creditsSchema.nullable().optional(),
  wallet_credits: creditsSchema.nullable().optional(),
  grant_credits: creditsSchema.nullable().optional(),
  allowance_credits: creditsSchema.nullable().optional(),
  wallet_credits_micros: z.number().int().nonnegative().nullable().optional(),
  grant_credits_micros: z.number().int().nonnegative().nullable().optional(),
  allowance_credits_micros: z
    .number()
    .int()
    .nonnegative()
    .nullable()
    .optional(),
  allowance_quantity: z.number().int().nonnegative().optional(),
};

export const billingMetricSchema = z.enum(BILLING_METRICS);
export const billingPlanKindSchema = z.enum([
  "prepaid",
  "subscription",
  "hybrid",
]);
export const billingCollectionStateSchema = z.enum([
  "good",
  "past_due",
  "suspended",
]);
export const billingTopUpStatusSchema = z.enum([
  "pending",
  "checkout_created",
  "failed",
]);

export const billingReadOnlyBlockSchema = z.object({
  org_credit_funding_available: z.boolean().optional(),
  charging_enabled: z.boolean(),
  lago_configured: z.boolean(),
  source: z.literal("usage_meter"),
  rates_are_approximate: z.literal(true),
});

export const billingTokenBreakdownSchema = z.object({
  prompt_tokens: z.number().int().nonnegative(),
  completion_tokens: z.number().int().nonnegative(),
  cached_tokens: z.number().int().nonnegative().optional().default(0),
  cache_creation_tokens: z.number().int().nonnegative().optional().default(0),
});

/** Verified gateway attribution of an existing service charge, not a runtime charge. */
export const billingMachineUsageSchema = z.object({
  node_id: z.string().min(1),
  job_id: z.string().min(1),
  runtime_id: z.string().min(1),
  runtime_generation: z.number().int().nonnegative().safe().nullable(),
  grant_id: z.string().min(1).nullable(),
  principal_kind: z.string().min(1),
});

export const billingUsageRowSchema = z.object({
  ...fundingBreakdownShape,
  org_channel_guest: z
    .object({ channel_id: z.string(), sender_hash: z.string() })
    .optional(),
  machine_usage: billingMachineUsageSchema.optional(),
  service_slug: z.string().nullable().optional(),
  service_id: z.string().nullable().optional(),
  metric: z.string(),
  lago_metric_code: z.string(),
  /** Operation price key, when one replaced the base request rate. */
  operation: z.string().nullable().optional(),
  layer: z.string(),
  // Optional so an older backend without the model/agent breakdown still
  // parses; the UI degrades to a service-level row.
  model: z.string().nullable().optional(),
  api_key_id: z.string().nullable().optional(),
  api_key_name: z.string().nullable().optional(),
  quantity: z.number().int(),
  requests: z.number().int(),
  bytes: z.number().int(),
  events: z.number().int().nonnegative(),
  lago_acked: z.boolean(),
  /** False when the row comes from a permanent summary without request detail. */
  detail_retained: z.boolean().optional().default(true),
  summarized_for_volume: z.boolean().optional(),
  billable: z.boolean().optional().default(true),
  estimated_credits_micros: z.number().int().nullable().optional(),
  token_breakdown: billingTokenBreakdownSchema.nullable().optional(),
  /** UTC day start, only when requested with `bucket=day`. */
  day: z.string().nullable().optional(),
});

export const billingUsageTotalsSchema = z.object({
  ...fundingBreakdownShape,
  quantity: z.number().int(),
  requests: z.number().int(),
  bytes: z.number().int(),
  events: z.number().int().nonnegative(),
  estimated_credits_micros: z.number().int().nullable().optional(),
});

export const billingUsageResponseSchema = z.object({
  machine_id: z.string().uuid().nullable().optional(),
  job_id: z.string().uuid().nullable().optional(),
  owner_id: z.string().min(1),
  period: z.string().min(1),
  /** Earliest source time covered by the answer. */
  covers_from: z.string().optional(),
  rows: z.array(billingUsageRowSchema),
  totals: billingUsageTotalsSchema,
  billing: billingReadOnlyBlockSchema,
});

// Match the backend's chars().count(): supplementary characters count once.
const nullableProfileText = (maximum: number, message?: string) => z.string().trim()
  .refine(value => Array.from(value).length <= maximum, message).nullable();
export const billingAddressSchema = z.object({
  line1: nullableProfileText(200),
  line2: nullableProfileText(200),
  city: nullableProfileText(100),
  state: nullableProfileText(100),
  postal_code: nullableProfileText(32),
  country: z.string().regex(/^[A-Z]{2}$/),
});
export const billingProfileUpdateSchema = z.object({
  customer_type: z.enum(["individual", "company"]),
  legal_name: nullableProfileText(200, "Use 200 characters or fewer for the legal name."),
  registration_number: nullableProfileText(64),
  tax_id: nullableProfileText(64),
  address: billingAddressSchema.nullable(),
}).strict().superRefine((profile, context) => {
  if (profile.customer_type === "company" && !profile.legal_name)
    context.addIssue({ code: "custom", path: ["legal_name"], message: "Enter the company legal name." });
});
export const billingProfileSchema = billingProfileUpdateSchema.safeExtend({
  owner_id: z.string().uuid(),
  version: z.number().int().nonnegative().safe(),
  source: z.literal("user_profile"),
  updated_at: z.string().nullable(),
  lago_sync_status: z.enum(["not_provisioned", "synced", "pending_retry", "held_tax_guard"]),
  lago_synced_version: z.number().int().nonnegative().safe(),
  lago_synced_at: z.string().nullable(),
}).strip();
export type BillingProfile = z.infer<typeof billingProfileSchema>;
export type BillingProfileUpdate = z.infer<typeof billingProfileUpdateSchema>;
export function billingProfileIsSynced(profile: BillingProfile): boolean {
  return profile.lago_sync_status === "synced" && profile.lago_synced_version >= profile.version;
}

export const billingWalletResponseSchema = z.object({
  balance: creditsSchema.optional(),
  reserved: creditsSchema.optional(),
  pending_debits: creditsSchema.optional(),
  pending_expiry: creditsSchema.optional(),
  pending_transfers: creditsSchema.optional(),
  available: creditsSchema.optional(),
  available_with_overdraft: creditsSchema.optional(),
  overdraft_cap: creditsSchema.optional(),

  owner_id: z.string().min(1),
  plan_kind: billingPlanKindSchema,
  collection_state: billingCollectionStateSchema,
  balance_credits: z.number().int(),
  reserved_credits: z.number().int(),
  pending_lago_debits: z.number().int(),
  pending_topup_expiry_credits: z.number().int().nonnegative().default(0),
  available_credits: z.number().int(),
  available_with_overdraft_credits: z.number().int(),
  has_payment_instrument: z.boolean(),
  overdraft_cap_credits: z.number().int(),
  suspended: z.boolean(),
  lago_customer_id: z.string().min(1),
  lago_subscription_id: z.string().nullable().optional(),
  lago_wallet_id: z.string().nullable().optional(),
  balance_synced_at: z.string().min(1),
  created_at: z.string().min(1),
  updated_at: z.string().min(1),
  created: z.boolean(),
  stripe_funded: z.boolean().optional(),
  stripe_purchase_offer: z
    .object({
      unit_amount_minor: z.number().int().positive(),
      minimum_credits: z.number().int().positive(),
      maximum_credits: z.number().int().positive(),
    })
    .optional(),
});

export const provisionBillingWalletRequestSchema = z.object({
  owner_id: z.string().min(1).optional(),
});

/** Personal display only: observing setup never creates a wallet. */
export const billingWalletReadinessSchema = z.object({
  status: z.enum(["ready", "provisioning", "failed", "disabled", "not_eligible"]),
  reason: z.enum([
    "setup_pending", "accounting_not_ready", "provider_unavailable", "setup_failed",
    "billing_disabled", "provider_not_configured", "rollout_disabled", "account_ineligible",
  ]).nullable(),
  retryable: z.boolean(),
  retry_after_seconds: z.number().int().nonnegative().safe().nullable(),
  wallet: billingWalletResponseSchema.nullable(),
}).refine(value => {
  if (value.status === "ready")
    return value.reason === null && !value.retryable && value.retry_after_seconds === null && value.wallet !== null && !value.wallet.created;
  if (value.wallet !== null) return false;
  const retry = value.retryable ? value.retry_after_seconds !== null : value.retry_after_seconds === null;
  if (!retry) return false;
  if (value.status === "provisioning") return value.retryable && ["setup_pending", "accounting_not_ready"].includes(value.reason ?? "");
  if (value.status === "failed") return ["provider_unavailable", "setup_failed"].includes(value.reason ?? "");
  if (value.retryable) return false;
  return value.status === "disabled"
    ? ["billing_disabled", "provider_not_configured", "rollout_disabled"].includes(value.reason ?? "")
    : value.reason === "account_ineligible";
}, "Invalid wallet readiness observation");
export type BillingWalletReadiness = z.infer<typeof billingWalletReadinessSchema>;

export const MIN_TOP_UP_CREDITS = 10;
export const MAX_TOP_UP_CREDITS = 10_000_000;
export const TOP_UP_PRESETS_USD = [20, 50, 100, 500] as const;
export const DEFAULT_TOP_UP_CREDITS = TOP_UP_PRESETS_USD[0];

export const topUpAmountSchema = z
  .number()
  .int()
  .min(MIN_TOP_UP_CREDITS)
  .max(MAX_TOP_UP_CREDITS);

function isWholeCreditText(text: string): boolean {
  const match = /^-?(\d+(?:\.\d+)?|\.\d+)(?:[eE]([+-]?\d+))?$/.exec(text);
  if (!match) return false;
  const [, mantissa = "", exponentText = "0"] = match;
  const exponent = Number(exponentText);
  if (!Number.isSafeInteger(exponent)) return false;

  const [whole = "", fraction = ""] = mantissa.split(".");
  const digits = whole + fraction;
  let lastNonzero = digits.length - 1;
  while (lastNonzero >= 0 && digits[lastNonzero] === "0") lastNonzero--;
  const trailingZeroes = digits.length - 1 - lastNonzero;

  // The exponent and trailing zeroes must account for every fractional place.
  return lastNonzero < 0 || exponent >= fraction.length - trailingZeroes;
}

export const topUpAmountInputSchema = z
  .string()
  .refine(isWholeCreditText)
  .transform(Number)
  .pipe(topUpAmountSchema);

export const topUpBillingRequestSchema = z.object({
  // The transport also supports retries of purchases below today's minimum.
  // New-purchase UI validation uses topUpAmountSchema; the server owns replay.
  amount_credits: z.number().int().positive().max(MAX_TOP_UP_CREDITS),
  idempotency_key: z.string().trim().min(8).max(128),
  owner_id: z.string().min(1).optional(),
});

export const topUpBillingResponseSchema = z.object({
  owner_id: z.string().min(1),
  amount_credits: z.number().int().positive(),
  idempotency_key: z.string().min(1),
  checkout_url: z.string().url(),
  payment_provider: z.string().nullable().optional(),
  lago_wallet_transaction_id: z.string().nullable().optional(),
  lago_invoice_id: z.string().nullable().optional(),
  status: billingTopUpStatusSchema,
  reused: z.boolean(),
});

export type BillingMetric = z.infer<typeof billingMetricSchema>;
export type BillingPlanKind = z.infer<typeof billingPlanKindSchema>;
export type BillingCollectionState = z.infer<
  typeof billingCollectionStateSchema
>;
export type BillingTopUpStatus = z.infer<typeof billingTopUpStatusSchema>;
export type BillingReadOnlyBlock = z.infer<typeof billingReadOnlyBlockSchema>;
export type BillingTokenBreakdown = z.infer<typeof billingTokenBreakdownSchema>;
export type BillingUsageRow = z.infer<typeof billingUsageRowSchema>;
export type BillingUsageTotals = z.infer<typeof billingUsageTotalsSchema>;
export type BillingUsageResponse = z.infer<typeof billingUsageResponseSchema>;
export const topUpHistoryEntrySchema = z.object({
  id: z.string().min(1),
  created_at: z.string().min(1),
  amount_credits: z.number().int(),
  status: z.enum([
    "paid",
    "pending",
    "expired",
    "failed",
    "voided",
    "paid_credits_pending",
    "credits_available",
    "reversal_review",
    "payment_reversed",
  ]),
  stripe: z
    .object({
      currency: z.literal("usd"),
      subtotal_minor: z.number().int().positive(),
      total_minor: z.number().int().positive().nullable(),
      document_available: z.boolean(),
      refunded_minor: z.number().int().nonnegative().optional(),
      reversals: z
        .array(
          z.object({
            returned_credits: z.number().int().nonnegative(),
          }),
        )
        .optional(),
    })
    .optional(),
  invoice_number: z.string().nullable().optional(),
  lago_invoice_id: z.string().nullable().optional(),
  checkout_url: z.string().nullable().optional(),
  receipt_available: z.boolean(),
  paid_at: z.string().nullable().optional(),
  credits_expire_at: z.string().nullable().optional(),
  expired_credits: creditsSchema.optional(),
  transferred_out_credits: creditsSchema.optional(),
  expired_credits_micros: z.number().int().nonnegative().default(0),
  credits_expired_at: z.string().nullable().optional(),
});

export const topUpHistoryResponseSchema = z.object({
  owner_id: z.string().min(1),
  topups: z.array(topUpHistoryEntrySchema),
  // Optional with defaults so older backends that omit pagination render
  // a single page instead of failing the parse and blanking the card.
  page: z.number().int().positive().optional().default(1),
  per_page: z.number().int().positive().optional().default(10),
  total: z.number().int().nonnegative().optional().default(0),
});

export const invoiceDownloadResponseSchema = z.object({
  file_url: z.string().min(1),
});

export type TopUpHistoryEntry = z.infer<typeof topUpHistoryEntrySchema>;
export type TopUpHistoryResponse = z.infer<typeof topUpHistoryResponseSchema>;

export type BillingWalletResponse = z.infer<typeof billingWalletResponseSchema>;
export type ProvisionBillingWalletRequest = z.infer<
  typeof provisionBillingWalletRequestSchema
>;
export type TopUpBillingRequest = z.infer<typeof topUpBillingRequestSchema>;
export type TopUpBillingResponse = z.infer<typeof topUpBillingResponseSchema>;

export const billTaxSchema = z.object({
  code: z.string(),
  name: z.string(),
  rate_percent: creditsSchema,
  amount: creditsSchema,
});
export const currentBillSchema = z.object({
  owner_id: z.string(),
  currency: z.string(),
  from: z.string(),
  to: z.string(),
  charges: z.array(
    z.object({
      metric_code: z.string(),
      name: z.string(),
      units: z.string(),
      amount: creditsSchema,
    }),
  ),
  subtotal: creditsSchema,
  taxes: z.array(billTaxSchema),
  tax_breakdown_available: z.boolean().default(false),
  tax_total: creditsSchema,
  rounding: creditsSchema,
  total: creditsSchema,
});
// Checked i64 cents on the wire; amounts stay strings through presentation.
const nonnegativeSgdCentsSchema = z.string().max(19).regex(/^(0|[1-9][0-9]*)$/)
  .refine(value => value.length <= 19 && /^(0|[1-9][0-9]*)$/.test(value) && BigInt(value) <= 9_223_372_036_854_775_807n);
const signedSgdCentsSchema = z.string().max(20).regex(/^(0|-?[1-9][0-9]*)$/)
  .refine(value => {
    // A refinement may follow a failed grammar check; never parse invalid input.
    if (value.length > 20 || !/^(0|-?[1-9][0-9]*)$/.test(value)) return false;
    const amount = BigInt(value);
    return amount >= -9_223_372_036_854_775_808n && amount <= 9_223_372_036_854_775_807n;
  });
export const sgdInvoiceEquivalentSchema = z.object({
  currency: z.literal("SGD"),
  fx_rate_id: z.string().min(1),
  fx_rate: creditsSchema.refine(value => !value.startsWith("-") && /[1-9]/.test(value)),
  fx_effective_date: z.string(),
  fx_source: z.string(),
  rounding_mode: z.literal("half_up_per_line"),
  subtotal_cents: nonnegativeSgdCentsSchema,
  tax_cents: nonnegativeSgdCentsSchema,
  rounding_adjustment_cents: signedSgdCentsSchema,
  total_cents: nonnegativeSgdCentsSchema,
  prepaid_credits_applied_cents: nonnegativeSgdCentsSchema,
  amount_due_cents: nonnegativeSgdCentsSchema,
});
export type SgdInvoiceEquivalent = z.infer<typeof sgdInvoiceEquivalentSchema>;
export const usageInvoiceSchema = z.object({
  sgd_equivalent: sgdInvoiceEquivalentSchema.nullable().optional(),
  id: z.string(),
  number: z.string(),
  issuing_date: z.string(),
  currency: z.string(),
  payment_status: z.string(),
  subtotal: creditsSchema,
  taxes: z.array(billTaxSchema),
  tax_total: creditsSchema,
  total: creditsSchema,
  prepaid_credits_applied: creditsSchema,
  amount_due: creditsSchema,
});
export const usageInvoicesSchema = z.object({
  owner_id: z.string(),
  page: z.number().int().positive(),
  per_page: z.number().int().positive(),
  total: z.number().int().nonnegative(),
  invoices: z.array(usageInvoiceSchema),
});
export type CurrentBill = z.infer<typeof currentBillSchema>;
export type UsageInvoice = z.infer<typeof usageInvoiceSchema>;
