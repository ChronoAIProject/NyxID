import { z } from "zod";
import { unitPriceSchema } from "./billing-metrics";
import { parseCredits } from "@/lib/credits";

const boundedText = (max: number) =>
  z
    .string()
    .trim()
    .min(1)
    .refine(
      (value) =>
        new TextEncoder().encode(value).length <= max &&
        !Array.from(value).some((character) => {
          const code = character.charCodeAt(0);
          return code < 32 || (code >= 127 && code <= 159);
        }),
      "Use text without control characters and within the byte limit",
    );
export const fxRateValueSchema = unitPriceSchema.refine((value) => {
  try {
    const rate = parseCredits(value);
    return rate > 0n && rate <= parseCredits("100");
  } catch {
    return false;
  }
}, "Exchange rate must be greater than zero and at most 100");
export const fxRateSchema = z.object({
  id: z.string(),
  base_currency: z.literal("USD"),
  quote_currency: z.literal("SGD"),
  rate_decimal: fxRateValueSchema,
  effective_date: z.string(),
  source: z.string(),
  status: z.string(),
  superseded_by_id: z.string().nullable(),
  created_at: z.string(),
});
export const createFxRateSchema = z.object({
  base_currency: z.literal("USD"),
  quote_currency: z.literal("SGD"),
  rate_decimal: fxRateValueSchema,
  effective_date: z.iso.date(),
  source: boundedText(200),
});
export const correctFxRateSchema = z.object({
  rate_decimal: fxRateValueSchema,
  reason: boundedText(500),
});
export const rederiveFxSchema = z.object({
  fx_rate_id: z.string().min(1),
  reason: boundedText(500),
  lago_invoice_ids: z
    .array(boundedText(200))
    .min(1)
    .max(20)
    .refine(
      (ids) => new Set(ids).size === ids.length,
      "Invoice IDs must be unique",
    ),
});
