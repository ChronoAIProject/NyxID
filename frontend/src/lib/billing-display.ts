import { translateUi } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import {
  decimalCredits,
  exactCredits,
  formatExactCredits,
  parseCredits,
} from "./credits";
import type { BillingUsagePeriod, BillingUsageRow } from "@/schemas/billing";
import type { CatalogEntry } from "@/types/keys";

export type BillingCatalog = readonly Pick<
  CatalogEntry,
  "slug" | "name" | "inference"
>[];

export const periods: Record<BillingUsagePeriod, string> = {
  "24h": "Last 24 hours",
  "7d": "Last 7 days",
  "30d": "Last 30 days",
  "90d": "Last 90 days",
  all: "All time",
};
export const number = (value: number) =>
  new Intl.NumberFormat(getFormattingLocale(), { maximumFractionDigits: 6 }).format(value);
export const credits = (value: string | number | null | undefined) => {
  const exact =
    typeof value === "string" ? value : exactCredits(undefined, value);
  return exact === null ? translateUi("Unavailable") : formatExactCredits(exact);
};
export const compact = (value: number) =>
  new Intl.NumberFormat(getFormattingLocale(), {
    notation: "compact",
    maximumFractionDigits: 1,
  }).format(value);
export const timestamp = (value: string) => new Date(value).toLocaleString(getFormattingLocale());
export const serviceName = (catalog: BillingCatalog, slug?: string | null) =>
  catalog.find((entry) => entry.slug === slug)?.name ??
  (slug ? slug.replace(/[-_]+/g, " ") : translateUi("Unavailable service"));
export const serviceCategory = (catalog: BillingCatalog, slug: string) => {
  const entry = catalog.find((service) => service.slug === slug);
  return entry
    ? entry.inference
      ? "AI models"
      : "Connected apps"
    : "Other services";
};

export type CreditField =
  | "estimated_credits_micros"
  | "wallet_credits_micros"
  | "grant_credits_micros"
  | "allowance_credits_micros";

/**
 * The exact sum of the priced rows in picocredits, and how many rows could not
 * be priced. Exact decimal strings win; older servers fall back to micros.
 */
export function knownTotal(
  rows: readonly BillingUsageRow[],
  field: CreditField,
): { sum: bigint; unknown: number; unpricedReturn: boolean } {
  const exactField = field.replace(/_micros$/, "") as
    | "estimated_credits"
    | "wallet_credits"
    | "grant_credits"
    | "allowance_credits";
  let sum = 0n;
  let unknown = 0;
  let unpricedReturn = false;
  for (const row of rows) {
    const value = exactCredits(row[exactField], row[field]);
    if (value === null) {
      unknown += 1;
      if (row.quantity < 0) unpricedReturn = true;
    } else sum += parseCredits(value);
  }
  return { sum, unknown, unpricedReturn };
}

/** The exact decimal sum, or null when any row could not be priced. */
export function total(
  rows: readonly BillingUsageRow[],
  field: CreditField,
): string | null {
  const { sum, unknown } = knownTotal(rows, field);
  return unknown > 0 ? null : decimalCredits(sum);
}

export type CreditsLabel = { text: string; partial: boolean; unknown: number };

/**
 * Credits summed across `fields`. A partial sum is a lower bound shown as
 * "≥ n" (non-breaking, so the sign never wraps away from its number). Free
 * rows always cost 0, so they add to the sum but never make it known: the
 * label is unavailable when there is a charged row and every charged value is
 * missing. Only free rows (or none) read "0".
 */
export function creditsSumLabel(
  rows: readonly BillingUsageRow[],
  fields: readonly CreditField[],
): CreditsLabel {
  if (
    fields.some((field) => field !== "estimated_credits_micros") &&
    rows.some((row) => row.funding_pending)
  ) {
    return { text: translateUi("Pending"), partial: false, unknown: 0 };
  }
  let sum = 0n;
  let unknown = 0;
  let unpricedReturn = false;
  for (const field of fields) {
    const known = knownTotal(rows, field);
    sum += known.sum;
    unknown += known.unknown;
    if (known.unpricedReturn) unpricedReturn = true;
  }
  const charged = rows.filter((row) => row.billable);
  // An unpriced return can reduce the sum, so the known part is no lower bound.
  if (
    (charged.length > 0 && unknown === charged.length * fields.length) ||
    unpricedReturn
  )
    return { text: translateUi("Unavailable"), partial: false, unknown };
  const text = formatExactCredits(decimalCredits(sum));
  return unknown > 0
    ? { text: `≥\u00a0${text}`, partial: true, unknown }
    : { text, partial: false, unknown };
}

export const creditsLabel = (
  rows: readonly BillingUsageRow[],
  field: CreditField,
) => creditsSumLabel(rows, [field]);

const DAY_MS = 86_400_000;
/** Expiry dates this close also show a relative hint. */
const SOON_DAYS = 14;

/** e.g. "Oct 31 · in 5 days"; the year only when it is not this year. */
export function expiryLabel(expiresAt: string | null | undefined, now: number) {
  if (!expiresAt) return translateUi("No expiry");
  const date = new Date(expiresAt);
  const text = date.toLocaleDateString(getFormattingLocale(), {
    month: "short",
    day: "numeric",
    ...(date.getFullYear() !== new Date(now).getFullYear()
      ? { year: "numeric" }
      : {}),
  });
  const days = Math.ceil((date.getTime() - now) / DAY_MS);
  if (days > SOON_DAYS) return text;
  const relative =
    days <= 0
      ? translateUi("today")
      : new Intl.RelativeTimeFormat(getFormattingLocale(), { numeric: "auto" }).format(
          days,
          "day",
        );
  return `${text} · ${relative}`;
}
