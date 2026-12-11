import { z } from "zod";
import { creditsSchema } from "./billingContracts";

const calendarDay = z.union([z.iso.date(), z.iso.datetime({ offset: true })]);
const currency = z.string().regex(/^[A-Z]{3}$/);
const recordId = z
  .string()
  .regex(/^[A-Za-z0-9_-]+$/)
  .max(128);
const owner = z.object({ owner_id: z.string().min(1) });
const page = owner.extend({
  page: z.number().int().positive(),
  per_page: z.number().int().positive(),
  total: z.number().int().nonnegative(),
});
const tax = z.object({
  code: z.string(),
  name: z.string(),
  amount: creditsSchema,
});

export const billSchema = owner.extend({
  currency,
  from: calendarDay,
  to: calendarDay,
  charges: z.array(
    z.object({
      metric_code: z.string(),
      name: z.string(),
      units: z.string(),
      amount: creditsSchema,
    }),
  ),
  subtotal: creditsSchema,
  taxes: z.array(tax),
  tax_breakdown_available: z.boolean().default(false),
  tax_total: creditsSchema,
  rounding: creditsSchema,
  total: creditsSchema,
});

export const invoicesSchema = page.extend({
  invoices: z.array(
    z.object({
      id: recordId,
      number: z.string(),
      issuing_date: calendarDay,
      currency,
      payment_status: z.string(),
      total: creditsSchema,
      tax_total: creditsSchema,
      prepaid_credits_applied: creditsSchema,
      amount_due: creditsSchema,
    }),
  ),
});

export const topupsSchema = page.extend({
  topups: z.array(
    z.object({
      id: recordId,
      created_at: z.iso.datetime({ offset: true }),
      amount_credits: z.number().int(),
      status: z.string(),
      lago_invoice_id: recordId.nullish(),
      invoice_number: z.string().nullish(),
      receipt_available: z.boolean().default(false),
      stripe: z.object({ document_available: z.boolean() }).nullish(),
    }),
  ),
});

export const billingPageSize = 10;
export type BillingOwner = { accountId: string; organizationId?: string };
export type BillingDocument = {
  kind: "invoice" | "originalInvoice" | "stripeReceipt";
  id: string;
};

export function billingOwnerPath(path: string, organizationId?: string) {
  if (organizationId === undefined) return path;
  const separator = path.includes("?") ? "&" : "?";
  return `${path}${separator}owner_id=${encodeURIComponent(z.uuid().parse(organizationId))}`;
}

export function billingDocumentPath(
  document: BillingDocument,
  owner: BillingOwner,
) {
  const id = recordId.parse(document.id);
  const path =
    document.kind === "stripeReceipt"
      ? `/billing/topups/${id}/document`
      : `/billing/invoices/${id}/${document.kind === "invoice" ? "pdf" : "download"}`;
  return billingOwnerPath(path, owner.organizationId);
}
