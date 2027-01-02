import { z } from "zod";
import {
  billingTargetKindSchema,
  refineBillingTargets,
} from "./billing-credits";
import { creditsSchema } from "./credits";

const choices = z.strictObject({
  schedule_id: z.uuid(),
  mode: z.enum(["fill", "add"]),
  target_kind: billingTargetKindSchema,
  target_user_ids: z.array(z.uuid()),
  target_org_ids: z.array(z.uuid()),
  target_group_ids: z.array(z.uuid()),
});

export const refillFormSchema = choices.superRefine(refineBillingTargets);
export type RefillForm = z.infer<typeof refillFormSchema>;

export const createRefillSchema = choices
  .extend({
    request_id: z.uuid(),
    expected_updated_at: z.iso.datetime(),
  })
  .superRefine(refineBillingTargets);
export type CreateRefill = z.infer<typeof createRefillSchema>;

const timestamp = z.iso.datetime({ precision: 3 });
const count = z.int().nonnegative();
const total = creditsSchema.refine((value) => !value.startsWith("-"));

export const refillJobSchema = choices.extend({
  id: z.uuid(),
  created_by: z.uuid(),
  created_at: timestamp,
  confirmed_at: timestamp.nullable(),
  state: z.enum([
    "previewing",
    "ready",
    "running",
    "completed",
    "stopped",
    "stale",
    "failed",
  ]),
  people: count,
  missing: count,
  nothing: count,
  maximum: total,
  processed: count,
  skipped: count,
  issued: total,
  confirm_by: timestamp.nullable(),
});
export type RefillJob = z.infer<typeof refillJobSchema>;

export const refillJobsSchema = z.strictObject({
  items: z.array(refillJobSchema),
  next: z.uuid().nullable(),
});
