import { z } from "zod";
import { parseCredits } from "@/lib/credits";

const exactCredits = z.string().regex(/^\d+(?:\.\d{1,12})?$/);
export const fundingSourceKind = z.enum(["grant", "wallet"]);
const scope = z.object({
  all_services: z.boolean(),
  service_ids: z.array(z.string()),
  service_slugs: z.array(z.string()),
});
export const transferSourcesSchema = z.object({
  destination_org_id: z.string(),
  destination_org_name: z.string(),
  destination_ready: z.boolean(),
  wallet_transfer_supported: z.boolean(),
  wallet_transfer_unavailable_reason: z.string().nullable().optional(),
  wallet_transfer_step_credits: exactCredits,
  wallet: z
    .object({ available: exactCredits, transferable: exactCredits })
    .nullable(),
  grants: z.array(
    z.object({
      grant_id: z.string(),
      reason: z.string().nullable(),
      available: exactCredits,
      remaining: exactCredits,
      scope,
      expires_at: z.string().nullable(),
      full_transfer_only: z.boolean(),
      full_transfer_blocked_by_holds: z.boolean(),
    }),
  ),
});
export const transferSchema = z.object({
  id: z.string(),
  source_owner_id: z.string(),
  destination_owner_id: z.string(),
  source_kind: fundingSourceKind,
  amount: exactCredits,
  status: z.enum([
    "pending",
    "source_held",
    "provider_committed",
    "completed",
    "failed",
    "manual_review_required",
  ]),
  created_at: z.string(),
  grant_expires_at: z.string().nullable(),
  failure_code: z.string().nullable(),
});
export const transferListSchema = z.object({
  transfers: z.array(transferSchema),
  total: z.number(),
  page: z.number(),
  per_page: z.number(),
});
export const fundingLinkSchema = z.object({
  id: z.string(),
  org_id: z.string(),
  donor_user_id: z.string(),
  is_caller_donor: z.boolean(),
  donor_display_name: z.string().nullable().optional(),
  org_name: z.string().nullable().optional(),
  paused_by_donor: z.boolean().optional(),
  paused_by_org: z.boolean().optional(),
  revision: z.number(),
  consent_revision: z.number(),
  status: z.enum(["pending_org_approval", "active", "paused", "revoked"]),
  allowed_source_kinds: z.array(fundingSourceKind),
  threshold: exactCredits,
  replenish_amount: exactCredits,
  period_kind: z.enum(["daily", "weekly", "monthly"]).nullable(),
  period_limit: exactCredits.nullable(),
  total_limit: exactCredits,
  total_transferred: exactCredits,
  total_reserved: exactCredits,
  current_period_transferred: exactCredits,
  expires_at: z.string().nullable(),
  cooldown_secs: z.number(),
  last_failure_code: z.string().nullable(),
  last_replenished_at: z.string().nullable(),
});
export const fundingLinkListSchema = z.object({
  links: z.array(fundingLinkSchema),
  wallet_transfer_supported: z.boolean(),
});
export type FundingLink = z.infer<typeof fundingLinkSchema>;

export const transferFormSchema = z.object({
  source: z.string().min(1),
  amount: exactCredits,
  note: z.string().max(280),
});
export const fundingFormSchema = z
  .object({
    source: z.enum(["grant", "wallet", "grant,wallet", "wallet,grant"]),
    threshold: exactCredits,
    replenish_amount: exactCredits,
    total_limit: exactCredits,
    period_kind: z.enum(["none", "daily", "weekly", "monthly"]),
    period_limit: z.string(),
    cooldown_secs: z.string().regex(/^\d+$/),
    expires_at: z.string(),
    consent: z.boolean().refine(Boolean),
  })
  .superRefine((values, ctx) => {
    const issue = (path: string) =>
      ctx.addIssue({
        code: "custom",
        path: [path],
        message: "Invalid funding terms",
      });
    try {
      const step = parseCredits(values.replenish_amount);
      const total = parseCredits(values.total_limit);
      if (step <= 0n || step > 1_000_000n * 1_000_000_000_000n)
        issue("replenish_amount");
      if (total < step || total > 10_000_000n * 1_000_000_000_000n)
        issue("total_limit");
      if (parseCredits(values.threshold) > 10_000_000n * 1_000_000_000_000n)
        issue("threshold");
      if (values.period_kind !== "none") {
        const period = exactCredits.safeParse(values.period_limit);
        if (
          !period.success ||
          parseCredits(period.data) < step ||
          parseCredits(period.data) > total
        )
          issue("period_limit");
      }
      if (values.source.includes("wallet") && step % 10_000_000_000n !== 0n)
        issue("replenish_amount");
      if (
        Number(values.cooldown_secs) < 60 ||
        Number(values.cooldown_secs) > 86400
      )
        issue("cooldown_secs");
      if (
        values.expires_at &&
        !(new Date(values.expires_at).getTime() > Date.now())
      )
        issue("expires_at");
    } catch {
      issue("replenish_amount");
    }
  });
