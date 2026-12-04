import { z } from "zod";
import { unitPriceSchema } from "./billing-metrics";
import { REMOTE_MACHINE_PROFILE, remoteMachineProfileSchema } from "./machines";

export const machineRuntimeRateSchema = z.object({
  rate_version: z.string().min(1),
  profile_version: z.literal(REMOTE_MACHINE_PROFILE),
  profile: remoteMachineProfileSchema,
  metric: z.literal("machine_running_seconds"),
  credits_per_second: unitPriceSchema,
  sync_status: z.enum(["pending", "synced", "failed"]),
  retired: z.boolean(),
  verified_at: z.string().nullable(),
  created_at: z.string(),
});
export const machineRuntimeBillingSchema = z.object({
  sku: z.string(),
  allowance_service_ref: z.string(),
  allowance_metrics: z.array(z.literal("machine_running_seconds")),
  credential_service: z.boolean(),
  no_instance_cap: z.boolean(),
  paused_storage_free: z.boolean(),
  rates: z.array(machineRuntimeRateSchema),
});
export const stageMachineRuntimeRateSchema = z.object({
  profile_version: z.literal(REMOTE_MACHINE_PROFILE),
  credits_per_second: z.literal("0.000040"),
});
export type StageMachineRuntimeRate = z.infer<
  typeof stageMachineRuntimeRateSchema
>;
