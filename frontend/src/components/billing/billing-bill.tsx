import { formatSgdCents } from "@/lib/billing-sgd";
import { useCappedItems } from "@/hooks/use-capped-items";
import { BILLING_FIELD_LABELS } from "@/lib/billing-sections";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { useState } from "react";
import { ApiError } from "@/lib/api-client";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { ErrorBanner } from "@/components/shared/error-banner";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import {
  BILLING_INVOICES_PAGE_SIZE,
  useCurrentBill,
  useBillingInvoices,
  downloadUsageInvoice,
  originalInvoiceReceiptUrl,
} from "@/hooks/use-billing";
import { decimalCredits, parseCredits } from "@/lib/credits";
import type { UsageInvoice } from "@/schemas/billing";

const date = (value: string) =>
  new Date(value).toLocaleDateString(getFormattingLocale(), { timeZone: "UTC" });
const money = (amount: string, currency: string) =>
  new Intl.NumberFormat(getFormattingLocale(), {
    style: "currency",
    currency,
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  }).format(Number(amount));
const percent = (value: string) => decimalCredits(parseCredits(value));
const PAYMENT_STATUS: Record<string, string> = {
  succeeded: "Invoice paid",
  pending: "Pending",
  failed: "Failed",
};
const paymentStatus = (status: string) => translateUi(PAYMENT_STATUS[status] ?? "Unknown");
const note =
  "Only wallet-funded usage appears on this bill. Usage covered by grants or allowances is excluded and is not taxed.";

export function BillingBill({ enabled, ownerId }: { enabled: boolean; ownerId?: string }) {
  useUiTranslation();
  const [page, setPage] = useState(1);
  const bill = useCurrentBill(enabled, ownerId);
  const currentBill = bill.data;
  const charges = useCappedItems(currentBill?.charges ?? []);
  const history = useBillingInvoices(page, enabled, ownerId);
  const [downloadErrors, setDownloadErrors] = useState<Record<string, string>>({});
  const [originals, setOriginals] = useState<Record<string, string>>({});
  const [downloading, setDownloading] = useState<string | null>(null);
  if (!enabled) return null;
  async function receipt(invoice: UsageInvoice) {
    setDownloading(invoice.id);
    setDownloadErrors(previous => ({ ...previous, [invoice.id]: "" }));
    setOriginals(previous => ({ ...previous, [invoice.id]: "" }));
    try {
      await downloadUsageInvoice(invoice.id, ownerId);
    } catch (error) {
      setDownloadErrors(previous => ({ ...previous, [invoice.id]: error instanceof Error
        ? error.message : "The receipt could not be downloaded. Try again shortly." }));
      const fallbackAvailable = error instanceof ApiError && (error.status === 404 || (
        error.status === 503 && error.errorResponse.error === "invoice_pdf_unavailable"
      ));
      if (fallbackAvailable) {
        try {
          const url = await originalInvoiceReceiptUrl(invoice.id, ownerId);
          setOriginals(previous => ({ ...previous, [invoice.id]: url }));
        } catch {
          // Keep the PDF error visible; the same download action can retry.
        }
      }
    } finally {
      setDownloading(null);
    }
  }

  return (
    <>
      <Card>
        <CardHeader>
          <CardTitle>{translateUi("Current bill")}</CardTitle>
        </CardHeader>
        <CardContent className="space-y-4 text-14">
          {bill.isLoading ? (
            <Skeleton className="h-40 w-full" />
          ) : bill.isError ? (
            <ErrorBanner
              message={translateUi("The current bill could not be loaded.")}
              onRetry={() => void bill.refetch()}
            />
          ) : (
            currentBill && (
              <>
                <p className="text-text-tertiary">
                  {date(currentBill.from)} – {date(currentBill.to)} ·{" "}
                  {currentBill.currency}
                </p>
                {currentBill.charges.length === 0 ? (
                  <p className="rounded-lg border border-dashed border-border p-4 text-muted-foreground">{translateUi("No wallet-funded usage this billing period.")}</p>
                ) : (
                  <Table>
                    <TableHeader>
                      <TableRow>
                        <TableHead>{translateUi("Charge")}</TableHead>
                        <TableHead className="text-right">{translateUi("Units")}</TableHead>
                        <TableHead className="text-right">{translateUi("Amount")}</TableHead>
                      </TableRow>
                    </TableHeader>
                    <TableBody>
                      {charges.items.map((charge, index) => (
                        <TableRow key={`${charge.metric_code}:${index}`}>
                          <TableCell className="whitespace-normal">
                            {charge.name}
                          </TableCell>
                          <TableCell className="text-right font-mono tabular-nums">
                            {charge.units}
                          </TableCell>
                          <TableCell className="text-right font-mono tabular-nums">
                            {money(charge.amount, currentBill.currency)}
                          </TableCell>
                        </TableRow>
                      ))}
                    </TableBody>
                  </Table>
                )}
                {charges.remaining > 0 && <Button variant="ghost" onClick={charges.showAll}>{translateUi("Show all")}</Button>}
                <dl className="ml-auto max-w-sm space-y-2">
                  <Amount
                    label={translateUi(BILLING_FIELD_LABELS.subtotal)}
                    amount={currentBill.subtotal}
                    currency={currentBill.currency}
                  />
                  {currentBill.tax_breakdown_available &&
                    currentBill.taxes.map((tax) => (
                      <Amount
                        key={`${tax.code}:${tax.rate_percent}`}
                        label={`${tax.name} (${percent(tax.rate_percent)}%)`}
                        amount={tax.amount}
                        currency={currentBill.currency}
                      />
                    ))}
                  {currentBill.tax_breakdown_available &&
                    parseCredits(currentBill.rounding) !== 0n && (
                      <Amount
                        label={translateUi("Tax rounding")}
                        amount={currentBill.rounding}
                        currency={currentBill.currency}
                      />
                    )}
                  <Amount
                    label={
                      currentBill.tax_breakdown_available ? translateUi("Total tax") : translateUi(BILLING_FIELD_LABELS.tax)
                    }
                    amount={currentBill.tax_total}
                    currency={currentBill.currency}
                  />
                  <Amount
                    label={translateUi(BILLING_FIELD_LABELS.total)}
                    amount={currentBill.total}
                    currency={currentBill.currency}
                    strong
                  />
                </dl>
                <p className="text-text-tertiary">{translateUi("This period is still open. Tax rows use your current tax configuration; the total comes from your bill.")}</p>
              </>
            )
          )}
          <p className="text-text-tertiary">{translateUi(note)}</p>
        </CardContent>
      </Card>
      <Card>
        <CardHeader>
          <CardTitle>{translateUi(BILLING_FIELD_LABELS.downloadInvoice)}</CardTitle>
        </CardHeader>
        <CardContent className="space-y-4 text-14">
          {history.isLoading ? (
            <Skeleton className="h-32 w-full" />
          ) : history.isError ? (
            <ErrorBanner
              message={translateUi("Usage invoices could not be loaded.")}
              onRetry={() => void history.refetch()}
            />
          ) : history.data?.invoices.length === 0 ? (
            <p className="rounded-lg border border-dashed border-border p-4 text-muted-foreground">{translateUi("No finalized usage invoices yet. Your first invoice is issued at the end of the billing period.")}</p>
          ) : (
            history.data?.invoices.map((invoice) => (
              <article
                key={invoice.id}
                className="rounded-lg border border-border p-4"
              >
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <div>
                    <p className="font-medium">{invoice.number}</p>
                    <p className="text-13 text-text-tertiary">
                      {date(invoice.issuing_date)} ·{" "}
                      {paymentStatus(invoice.payment_status)}
                    </p>
                  </div>
                  <Button
                    size="sm"
                    variant="outline"
                    isLoading={downloading === invoice.id}
                    disabled={downloading !== null}
                    onClick={() => void receipt(invoice)}
                  >{translateUi(BILLING_FIELD_LABELS.downloadReceipt)}</Button>
                </div>
                {downloadErrors[invoice.id] && <p role="alert" className="mt-3 type-secondary text-destructive">{translateErrorMessage(downloadErrors[invoice.id])}</p>}
                {originals[invoice.id] && <a className="type-button underline" href={originals[invoice.id]} target="_blank" rel="noopener noreferrer">{translateUi("Download original invoice (without SGD summary)")}</a>}
                <dl className="mt-3 space-y-2">
                  <Amount
                    label={translateUi(BILLING_FIELD_LABELS.subtotal)}
                    amount={invoice.subtotal}
                    currency={invoice.currency}
                  />
                  {invoice.taxes.map((tax) => (
                    <Amount
                      key={`${tax.code}:${tax.rate_percent}`}
                      label={`${tax.name} (${percent(tax.rate_percent)}%)`}
                      amount={tax.amount}
                      currency={invoice.currency}
                    />
                  ))}
                  <Amount
                    label={translateUi("Total tax")}
                    amount={invoice.tax_total}
                    currency={invoice.currency}
                  />
                  <Amount
                    label={translateUi("Invoice total")}
                    amount={invoice.total}
                    currency={invoice.currency}
                    strong
                  />
                  <Amount
                    label={translateUi("Prepaid credits applied")}
                    amount={invoice.prepaid_credits_applied}
                    currency={invoice.currency}
                  />
                  <Amount
                    label={translateUi("Amount due")}
                    amount={invoice.amount_due}
                    currency={invoice.currency}
                  />
                </dl>
                {invoice.sgd_equivalent && <section className="mt-4 space-y-3 border-t border-border pt-3" aria-label={translateUi("SGD Equivalent Summary")}>
                  <h3 className="type-card-title">{translateUi("SGD Equivalent Summary")}</h3>
                  <dl className="space-y-2">
                    <SgdAmount label={translateUi("Subtotal excl. GST")} cents={invoice.sgd_equivalent.subtotal_cents} />
                    <SgdAmount label={translateUi("GST")} cents={invoice.sgd_equivalent.tax_cents} />
                    {BigInt(invoice.sgd_equivalent.rounding_adjustment_cents) !== 0n && <SgdAmount label={translateUi("Rounding adjustment")} cents={invoice.sgd_equivalent.rounding_adjustment_cents} />}
                    <SgdAmount label={translateUi("Total incl. GST")} cents={invoice.sgd_equivalent.total_cents} strong />
                    <SgdAmount label={translateUi("Prepaid credits applied")} cents={invoice.sgd_equivalent.prepaid_credits_applied_cents} />
                    <SgdAmount label={translateUi("Amount due")} cents={invoice.sgd_equivalent.amount_due_cents} />
                  </dl>
                  <p className="type-secondary text-muted-foreground">{translateUi("1 USD = {{rate}} SGD · Effective {{date}} · Source: {{source}}", { rate: invoice.sgd_equivalent.fx_rate, date: date(invoice.sgd_equivalent.fx_effective_date), source: invoice.sgd_equivalent.fx_source })}</p>
                  <p className="type-secondary text-muted-foreground">{translateUi("Each amount is rounded half up to SGD cents. Any difference is shown as a rounding adjustment. Invoice emails and the original invoice download do not include this summary.")}</p>
                </section>}
              </article>
            ))
          )}
          {history.data && history.data.total > BILLING_INVOICES_PAGE_SIZE && (
            <div className="flex items-center justify-end gap-3">
              <span className="text-13 text-text-tertiary">{translateUi("Page ")}{page}{translateUi(" of")}{" "}
                {Math.ceil(history.data.total / BILLING_INVOICES_PAGE_SIZE)}
              </span>
              <Button
                size="sm"
                variant="outline"
                disabled={page === 1 || history.isFetching}
                onClick={() => setPage((p) => p - 1)}
              >{translateUi("Previous")}</Button>
              <Button
                size="sm"
                variant="outline"
                disabled={
                  page * BILLING_INVOICES_PAGE_SIZE >= history.data.total ||
                  history.isFetching
                }
                onClick={() => setPage((p) => p + 1)}
              >{translateUi("Next")}</Button>
            </div>
          )}
        </CardContent>
      </Card>
    </>
  );
}
function Amount({
  label,
  amount,
  currency,
  strong = false,
}: {
  label: string;
  amount: string;
  currency: string;
  strong?: boolean;
}) {
  useUiTranslation();
  return (
    <div
      className={`flex justify-between gap-4 ${strong ? "border-t border-border pt-2 font-semibold" : ""}`}
    >
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="font-mono tabular-nums">{money(amount, currency)}</dd>
    </div>
  );
}

function SgdAmount({ label, cents, strong = false }: { label: string; cents: string; strong?: boolean }) {
  return <div className={`flex flex-wrap justify-between gap-x-4 gap-y-1 ${strong ? "border-t border-border pt-2 type-body-strong" : ""}`}>
    <dt className="text-muted-foreground">{label}</dt>
    <dd className="break-all font-mono tabular-nums">{formatSgdCents(cents)}</dd>
  </div>;
}
