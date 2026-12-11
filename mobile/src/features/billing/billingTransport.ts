import { localizedError } from "../../i18n/localizedError";
import { z } from "zod";
import { ApiError } from "../../lib/api/ApiError";
import {
  allowancesSchema, billingOrganizationsSchema, billingPeriodSchema,
  grantsSchema, usageSchema, walletSchema, walletReadinessSchema, type BillingPeriod,
} from "./billingContracts";
import {
  billSchema, billingDocumentPath, billingOwnerPath, billingPageSize, invoicesSchema, topupsSchema,
  type BillingDocument, type BillingOwner,
} from "./billingRecordContracts";

export type BillingRead<T> =
  | { kind: "ready"; data: T } | { kind: "disabled" } | { kind: "unsupported" };
type ReadOptions = { method: "GET"; signal?: AbortSignal };
export type BillingRequest = (path: string, options: ReadOptions) => Promise<unknown>;

/** The boundary admits GET only and never provisions a wallet or creates a checkout. */
export function createBillingApi(request: BillingRequest) {
  async function read<T>(path: string, schema: z.ZodType<T>, signal?: AbortSignal, allowMethodUnsupported = false): Promise<BillingRead<T>> {
    try {
      const payload = await request(path, { method: "GET", signal });
      if (payload && typeof payload === "object" && (
        ("enabled" in payload && payload.enabled === false) ||
        ("billing_enabled" in payload && payload.billing_enabled === false)
      )) return { kind: "disabled" };
      return { kind: "ready", data: schema.parse(payload) };
    } catch (cause) {
      if (cause instanceof ApiError) {
        if (cause.statusCode === 404 || (allowMethodUnsupported && cause.statusCode === 405)) return { kind: "unsupported" };
        if (cause.errorKey === "billing_not_configured" || cause.errorKey === "billing_disabled" ||
          (cause.statusCode === 403 && [
            "Billing is not enabled for this account",
            "Forbidden: Billing is not enabled for this account",
          ].includes(cause.message))) return { kind: "disabled" };
      }
      throw cause;
    }
  }
  async function readOwner<T extends { owner_id: string }>(
    path: string, schema: z.ZodType<T>, owner: BillingOwner, signal?: AbortSignal,
  ) {
    const result = await read(billingOwnerPath(path, owner.organizationId), schema, signal);
    if (result.kind === "ready" && result.data.owner_id !== (owner.organizationId ?? owner.accountId)) {
      throw localizedError("The server returned a different billing account");
    }
    return result;
  }
  async function readPage<T extends { owner_id: string; page: number; per_page: number }>(
    path: string, schema: z.ZodType<T>, owner: BillingOwner, page: number, signal?: AbortSignal,
  ) {
    const pageNumber = z.number().int().positive().max(100_000).parse(page);
    const result = await readOwner(`${path}?page=${pageNumber}&per_page=${billingPageSize}`, schema, owner, signal);
    if (result.kind === "ready" && (result.data.page !== pageNumber || result.data.per_page !== billingPageSize)) {
      throw localizedError("The server returned a different billing page");
    }
    return result;
  }
  return {
    readiness(signal?: AbortSignal) {
      return read("/billing/wallet/readiness", walletReadinessSchema, signal, true);
    },
    wallet(signal?: AbortSignal) {
      // The legacy GET /wallet provisions absent wallets. Older servers return
      // 404 for this distinct read route; never fall back to the legacy GET.
      return read("/billing/wallet/view", walletSchema.nullable(), signal);
    },
    async usage(period: BillingPeriod, signal?: AbortSignal, owner?: BillingOwner) {
      const path = `/billing/usage?period=${billingPeriodSchema.parse(period)}`;
      const result = owner ? await readOwner(path, usageSchema, owner, signal) : await read(path, usageSchema, signal);
      if (result.kind === "ready" && result.data.period !== period) throw localizedError("The server returned a different usage period");
      return result;
    },
    grants(ownerId?: string, signal?: AbortSignal) {
      return read(billingOwnerPath("/billing/grants", ownerId), grantsSchema, signal);
    },
    allowances(ownerId?: string, signal?: AbortSignal) {
      return read(billingOwnerPath("/billing/allowances", ownerId), allowancesSchema, signal);
    },
    organizations(signal?: AbortSignal) {
      return read("/orgs", billingOrganizationsSchema, signal);
    },
    bill(owner: BillingOwner, signal?: AbortSignal) {
      return readOwner("/billing/bill", billSchema, owner, signal);
    },
    invoices(owner: BillingOwner, page: number, signal?: AbortSignal) {
      return readPage("/billing/invoices", invoicesSchema, owner, page, signal);
    },
    topups(owner: BillingOwner, page: number, signal?: AbortSignal) {
      return readPage("/billing/topups", topupsSchema, owner, page, signal);
    },
    documentLink(document: BillingDocument & { kind: "originalInvoice" | "stripeReceipt" }, owner: BillingOwner, signal?: AbortSignal) {
      return read(billingDocumentPath(document, owner), z.object({
        file_url: z.url({ protocol: /^https$/ }).refine((value) => {
          const url = new URL(value);
          return !url.username && !url.password;
        }),
      }), signal);
    },
  };
}
