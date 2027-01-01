import { z } from "zod";
import { creditsSchema } from "./credits";

const streamSchema = z.object({
  stream_id: z.string().uuid(),
  sequence: z.number().int().positive(),
  digest: z.string(),
});
export const sandboxPolicySchema = z.object({
  version: z.number().int().positive(),
  account_id: z.string(),
  effective_from: z.string(),
  buffer_credits: creditsSchema,
  stream_count: z.number().int().positive(),
  created_at: z.string(),
});
export const sandboxPolicyPreviewSchema = z.object({
  version: z.number().int().nonnegative(),
  account_id: z.string(),
  earliest_effective_from: z.string(),
  latest_effective_from: z.string(),
  low_limit_credits: creditsSchema,
  peak_credits_per_minute: creditsSchema,
  minimum_buffer_credits: creditsSchema,
  streams: z.array(streamSchema),
  streams_truncated: z.boolean(),
});
export type SandboxPolicy = z.infer<typeof sandboxPolicySchema>;
export type SandboxPolicyPreview = z.infer<typeof sandboxPolicyPreviewSchema>;

const wholeNumber = z
  .string()
  .trim()
  .regex(/^[1-9]\d{0,8}$/, "Enter a whole number above zero.");
export const sandboxSizingFormSchema = z.object({
  account: z.string().uuid("Choose a person."),
  sandboxes: wholeNumber,
  cpu: wholeNumber,
  memory: wholeNumber,
  disk: wholeNumber,
  lag: wholeNumber,
  stop: wholeNumber,
});
export type SandboxSizingForm = z.infer<typeof sandboxSizingFormSchema>;

/** The page asks for seconds, the API takes milliseconds. */
export function previewRequest(form: SandboxSizingForm) {
  return {
    account_id: form.account,
    sizing: {
      concurrent_sandboxes: Number(form.sandboxes),
      cpu_millis: Number(form.cpu),
      memory_mib: Number(form.memory),
      disk_gib: Number(form.disk),
      reporting_lag_ms: Number(form.lag) * 1000,
      stop_ms: Number(form.stop) * 1000,
    },
  };
}
export type SandboxPreviewRequest = ReturnType<typeof previewRequest>;

export const sandboxPolicyFormSchema = z.object({
  start: z
    .string()
    .refine((value) => Number.isFinite(Date.parse(value)), "Choose a start."),
  buffer: z
    .string()
    .trim()
    .regex(
      /^\d{1,22}(?:\.\d{1,12})?$/,
      "Enter a positive amount with up to 12 decimal places.",
    ),
  streams: z.array(z.string()).min(1, "Select at least one usage stream."),
});
export type SandboxPolicyForm = z.infer<typeof sandboxPolicyFormSchema>;
export type SandboxPublishRequest = SandboxPreviewRequest & {
  readonly expected_version: number;
  readonly effective_from: string;
  readonly buffer_credits: string;
  readonly streams: SandboxPolicyPreview["streams"];
};
