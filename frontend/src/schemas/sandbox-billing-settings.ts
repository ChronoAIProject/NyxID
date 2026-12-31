import { z } from "zod";
import { creditsSchema } from "./credits";

export const sandboxBillingSettingsSchema = z.object({
  service_id: z.string().uuid(),
  authorized_producer_service_account_id: z.string().uuid().nullable(),
  standing_receiver_client_id: z.string().uuid().nullish(),
  standing_low_limit_credits: creditsSchema.nullish(),
  revision: z.number().int().nonnegative(),
});
export type SandboxBillingSettings = z.infer<
  typeof sandboxBillingSettingsSchema
>;
const optionalId = z.union([z.literal(""), z.string().uuid()]);

export const sandboxProducerFormSchema = z
  .object({
    producer: optionalId,
    receiver: optionalId,
    limit: z.string().trim().refine(
      (value) =>
        value === "" ||
        (/^\d{1,22}(?:\.\d{1,12})?$/.test(value) && /[1-9]/.test(value)),
      "Enter a positive amount with up to 12 decimal places.",
    ),
  })
  .refine(({ receiver, producer }) => !receiver || !!producer, {
    path: ["producer"],
    message: "Select a producer before enabling credit standing.",
  })
  .refine(({ receiver, limit }) => !receiver || !!limit, {
    path: ["limit"],
    message: "Set a low credit limit before enabling credit standing.",
  });
export type SandboxProducerForm = z.infer<typeof sandboxProducerFormSchema>;
export type SandboxBillingSettingsUpdate = {
  readonly authorized_producer_service_account_id: string | null;
  readonly standing_receiver_client_id?: string | null;
  readonly standing_low_limit_credits?: string | null;
  readonly expected_revision: number;
};
