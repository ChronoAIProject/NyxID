import { z } from "zod";
import {
  allocationAmountSchema,
  refineServiceLimits,
  serviceLimitInputSchema,
} from "./billing-credits";
import { offerId } from "@/lib/credit-offer-url";

const timestamp = z.iso.datetime({ precision: 3 });
const expiry = z.union([
  z.strictObject({ at: timestamp }),
  z.strictObject({ days: z.int().min(1).max(3650) }),
]);
const offer = z.strictObject({
  id: offerId,
  version: z.int().positive(),
  title: z
    .string()
    .trim()
    .refine(
      (value) => value.length > 0 && Array.from(value).length <= 120,
      "Enter a title of up to 120 characters.",
    ),
  amount: allocationAmountSchema,
  starts_at: timestamp,
  ends_at: timestamp,
  expiry,
});
const publicOffer = offer.extend({ restricted: z.boolean() });
export const offerViewSchema = z.discriminatedUnion("state", [
  publicOffer.extend({
    state: z.literal("claimed"),
    receipt: z.strictObject({
      id: z.uuid(),
      expires_at: timestamp,
      pending: z.boolean(),
    }),
  }),
  publicOffer.extend({
    state: z.enum([
      "ended",
      "paused",
      "not_started",
      "all_claimed",
      "signed_out",
      "verify_email",
      "not_eligible",
      "claimable",
    ]),
    receipt: z.null(),
  }),
]);
export type OfferView = z.infer<typeof offerViewSchema>;
export const offerListSchema = z.strictObject({
  enabled: z.boolean(),
  refills: z.boolean(),
  items: z.array(offerViewSchema),
});

export const adminOfferSchema = offer.extend({
  state: z.enum(["draft", "active", "paused", "ended"]),
  count: z.int().nonnegative(),
  created_at: timestamp,
  audience: z.enum(["both", "after", "before"]),
  join_at: timestamp,
  max_claims: z.int().positive(),
  all_services: z.boolean(),
  service_refs: z.array(z.string()).max(100),
  service_limits: z
    .array(
      serviceLimitInputSchema.extend({
        label: serviceLimitInputSchema.shape.label
          .nullish()
          .transform((value) => value ?? ""),
      }),
    )
    .max(20),
});
export function offerFormSchema(count: number) {
  return z
    .object({
      title: offer.shape.title,
      amount: z
        .string()
        .refine(
          (value) => allocationAmountSchema.safeParse(value).success,
          "Enter a positive credit amount, with up to 12 decimal places",
        ),
      starts_at: z.string(),
      ends_at: z.string(),
      expiryKind: z.enum(["days", "at"]),
      days: z.string(),
      at: z.string(),
      audience: adminOfferSchema.shape.audience,
      join_at: z.string(),
      max_claims: z
        .string()
        .regex(/^[1-9]\d*$/, "Enter a whole number above zero"),
      all_services: z.boolean(),
      service_refs: adminOfferSchema.shape.service_refs,
      service_limits: z.array(serviceLimitInputSchema).max(20),
    })
    .superRefine((value, ctx) => {
      const issue = (field: string, message: string) =>
        ctx.addIssue({ code: "custom", path: [field], message });
      const start = Date.parse(value.starts_at);
      const end = Date.parse(value.ends_at);
      if (!Number.isFinite(start)) issue("starts_at", "Choose a start time.");
      if (!(end > Date.now() && end > start))
        issue("ends_at", "Choose a future time after the start.");
      if (value.expiryKind === "at" && !(Date.parse(value.at) >= end))
        issue("at", "Credits cannot expire before the offer ends.");
      if (
        value.expiryKind === "days" &&
        (!/^[1-9]\d*$/.test(value.days) || Number(value.days) > 3650)
      )
        issue("days", "Enter a whole number from 1 to 3650.");
      if (value.join_at && !Number.isFinite(Date.parse(value.join_at)))
        issue("join_at", "Choose a valid date.");
      if (
        !Number.isSafeInteger(Number(value.max_claims)) ||
        Number(value.max_claims) < count
      )
        issue("max_claims", "The maximum must cover all existing claims.");
      if (!value.all_services && !value.service_refs.length)
        issue("service_refs", "Select at least one service");
      refineServiceLimits(value, ctx);
    });
}

export type OfferForm = z.infer<ReturnType<typeof offerFormSchema>>;
export type AdminOffer = z.infer<typeof adminOfferSchema>;
export type OfferTerms = Omit<
  AdminOffer,
  "id" | "version" | "state" | "count" | "created_at"
>;
const cursor = z.uuid().nullable();
export const adminOffersSchema = z.strictObject({
  items: z.array(adminOfferSchema),
  next: cursor,
});
export const offerClaimsSchema = z.strictObject({
  items: z.array(
    z.strictObject({
      id: z.uuid(),
      user_id: z.uuid(),
      user_name: z.string().nullable(),
      user_email: z.string().nullable(),
      claimed_at: timestamp,
    }),
  ),
  next: cursor,
});
