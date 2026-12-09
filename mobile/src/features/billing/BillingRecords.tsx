import { useLayoutEffect, useRef, useState } from "react";
import { AppState } from "react-native";
import { useIsFocused } from "@react-navigation/native";
import { useQuery } from "@tanstack/react-query";
import { Directory, File, Paths } from "expo-file-system";
import * as Sharing from "expo-sharing";
import * as WebBrowser from "expo-web-browser";
import {
  SettingsGroup,
  SettingsRow,
} from "../../components/settings/SettingsList";
import { SkeletonRows } from "../../components/Skeleton";
import { Notice } from "../../components/workspace/WorkspaceUI";
import { translateApp as t } from "../../i18n/appTranslation";
import { billingApi } from "../../lib/api/billingApi";
import { requestAuthenticatedBytes } from "../../lib/api/http";
import { ApiError } from "../../lib/api/ApiError";
import { getAuthAccountId } from "../../lib/auth/authAccount";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { billingDate, formatExactCredits, formatQuantity } from "./credits";
import {
  billingDocumentPath,
  billingPageSize,
  type BillingDocument,
  type BillingOwner,
} from "./billingRecordContracts";
import type { BillingRead } from "./billingTransport";

export function useBillingRecords(
  owner: BillingOwner | undefined,
  root: readonly unknown[],
  enabled: boolean,
) {
  const [invoicePage, setInvoicePage] = useState(1);
  const [topupPage, setTopupPage] = useState(1);
  const options = {
    enabled: enabled && !!owner,
    retry: false,
    staleTime: 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  } as const;
  const bill = useQuery({
    ...options,
    queryKey: [...root, "bill"],
    queryFn: ({ signal }) => billingApi.bill(owner!, signal),
  });
  const invoices = useQuery({
    ...options,
    queryKey: [...root, "invoices", invoicePage],
    queryFn: ({ signal }) => billingApi.invoices(owner!, invoicePage, signal),
  });
  const topups = useQuery({
    ...options,
    queryKey: [...root, "topups", topupPage],
    queryFn: ({ signal }) => billingApi.topups(owner!, topupPage, signal),
  });
  return {
    bill,
    invoices,
    topups,
    invoicePage,
    topupPage,
    setInvoicePage,
    setTopupPage,
    fetching: bill.isFetching || invoices.isFetching || topups.isFetching,
    refresh: () => [bill.refetch(), invoices.refetch(), topups.refetch()],
  };
}

const amount = (value: string, currency: string) =>
  `${formatExactCredits(value)} ${currency}`;

function paymentStatus(value: string) {
  switch (value) {
    case "paid_credits_pending":
      return t("Paid, credits pending");
    case "credits_available":
      return t("Credits available");
    case "reversal_review":
      return t("Payment under review");
    case "payment_reversed":
      return t("Payment reversed");
    case "paid":
    case "succeeded":
      return t("Paid");
    case "pending":
      return t("Pending");
    case "expired":
      return t("Expired");
    case "failed":
      return t("Failed");
    case "voided":
      return t("Voided");
    case "refunded":
      return t("Refunded");
    default:
      return t("Status unavailable");
  }
}

function RecordStatus({
  query,
}: {
  query: { data?: BillingRead<unknown>; isError: boolean; error: unknown };
}) {
  if (query.isError) {
    const denied =
      query.error instanceof ApiError &&
      [401, 403].includes(query.error.statusCode);
    return (
      <Notice
        tone="error"
        message={
          denied
            ? t("You do not have access to these billing details.")
            : t("Could not load billing details. Please try again.")
        }
      />
    );
  }
  if (!query.data)
    return (
      <SkeletonRows
        rows={2}
        icon={false}
        title
        accessibilityLabel={t("Loading billing records")}
      />
    );
  if (query.data.kind === "ready") return null;
  const message =
    query.data.kind === "disabled"
      ? t("Billing records are unavailable for this account.")
      : t("Billing isn't available on this server.");
  return <Notice message={message} />;
}

function Pagination({
  page,
  total,
  change,
}: {
  page: number;
  total: number;
  change: (page: number) => void;
}) {
  return (
    <>
      {page > 1 && (
        <SettingsRow
          tone="action"
          label={t("Previous page")}
          onPress={() => change(page - 1)}
        />
      )}
      {page * billingPageSize < total && (
        <SettingsRow
          tone="action"
          label={t("Next page")}
          onPress={() => change(page + 1)}
        />
      )}
    </>
  );
}

let invoiceCacheSequence = 0;

export function BillingRecords({
  owner,
  records,
  active,
}: {
  owner: BillingOwner;
  records: ReturnType<typeof useBillingRecords>;
  active: boolean;
}) {
  const focused = useIsFocused();
  const pending = useRef<AbortController | null>(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<{ originalId?: string }>();
  const epoch = getAuthEpoch();
  const bill =
    !records.bill.isError && records.bill.data?.kind === "ready"
      ? records.bill.data.data
      : undefined;
  const invoices =
    !records.invoices.isError && records.invoices.data?.kind === "ready"
      ? records.invoices.data.data
      : undefined;
  const topups =
    !records.topups.isError && records.topups.data?.kind === "ready"
      ? records.topups.data.data
      : undefined;

  useLayoutEffect(() => {
    if (!active || !focused) {
      pending.current?.abort();
      setFailure(undefined);
    }
    const subscription = AppState.addEventListener("change", (state) => {
      if (state !== "active") pending.current?.abort();
    });
    return () => {
      pending.current?.abort();
      subscription.remove();
    };
  }, [active, focused, epoch, owner.accountId, owner.organizationId]);

  async function open(document: BillingDocument) {
    if (
      !active ||
      !focused ||
      pending.current ||
      getAuthAccountId() !== owner.accountId ||
      getAuthEpoch() !== epoch ||
      AppState.currentState !== "active"
    )
      return;
    const controller = new AbortController();
    const current = () =>
      !controller.signal.aborted &&
      getAuthAccountId() === owner.accountId &&
      getAuthEpoch() === epoch &&
      AppState.currentState === "active";
    pending.current = controller;
    setBusy(true);
    setFailure(undefined);
    let cache: Directory | undefined;
    try {
      if (document.kind === "invoice") {
        const bytes = await requestAuthenticatedBytes(
          billingDocumentPath(document, owner),
          controller.signal,
        );
        if (!current()) return;
        cache = new Directory(
          Paths.cache,
          `nyx-invoice-${Date.now()}-${++invoiceCacheSequence}`,
        );
        cache.create();
        const file = new File(cache, "invoice.pdf");
        file.create();
        file.write(bytes);
        await Sharing.shareAsync(file.uri, {
          mimeType: "application/pdf",
          UTI: "com.adobe.pdf",
        });
      } else {
        const link = await billingApi.documentLink(
          { id: document.id, kind: document.kind },
          owner,
          controller.signal,
        );
        if (!current()) return;
        if (link.kind !== "ready")
          throw new Error("billing_document_unavailable");
        await WebBrowser.openBrowserAsync(link.data.file_url);
      }
    } catch (error) {
      if (current()) {
        const mayOpenOriginal =
          document.kind === "invoice" &&
          error instanceof ApiError &&
          (error.errorKey === "invoice_pdf_unavailable" ||
            error.statusCode === 404);
        setFailure({ originalId: mayOpenOriginal ? document.id : undefined });
      }
    } finally {
      try {
        if (cache?.exists) cache.delete();
      } catch {
        /* The OS cache is disposable. */
      }
      if (pending.current === controller) {
        pending.current = null;
        if (getAuthEpoch() === epoch) setBusy(false);
      }
    }
  }

  return (
    <>
      {failure && (
        <SettingsGroup inset={false}>
          <Notice
            tone="error"
            message={t(
              "Could not open the billing document. Please try again.",
            )}
          />
          {failure.originalId && (
            <SettingsRow
              tone="action"
              label={t("Open original invoice without SGD summary")}
              disabled={!active || busy}
              onPress={() =>
                void open({ kind: "originalInvoice", id: failure.originalId! })
              }
            />
          )}
        </SettingsGroup>
      )}
      <SettingsGroup title={t("Current bill")} inset={false}>
        <RecordStatus query={records.bill} />
        {bill && (
          <>
            <SettingsRow
              label={t("Billing period")}
              value={`${billingDate(bill.from)} – ${billingDate(bill.to)}`}
            />
            {bill.charges.map((charge, index) => (
              <SettingsRow
                key={`${charge.metric_code}:${index}`}
                label={charge.name}
                detail={charge.units}
                value={amount(charge.amount, bill.currency)}
              />
            ))}
            <SettingsRow
              label={t("Subtotal")}
              value={amount(bill.subtotal, bill.currency)}
            />
            <SettingsRow
              label={t("Tax total")}
              value={amount(bill.tax_total, bill.currency)}
            />
            {bill.tax_breakdown_available &&
              bill.taxes.map((tax, index) => (
                <SettingsRow
                  key={`${tax.code}:${index}`}
                  label={tax.name}
                  value={amount(tax.amount, bill.currency)}
                />
              ))}
            {bill.rounding !== "0" && (
              <SettingsRow
                label={t("Rounding adjustment")}
                value={amount(bill.rounding, bill.currency)}
              />
            )}
            <SettingsRow
              label={t("Total")}
              value={amount(bill.total, bill.currency)}
            />
          </>
        )}
      </SettingsGroup>
      <SettingsGroup title={t("Invoices")} inset={false}>
        <RecordStatus query={records.invoices} />
        {invoices && (
          <>
            {invoices.invoices.length === 0 && (
              <SettingsRow label={t("No invoices on this page")} />
            )}
            {invoices.invoices.map((invoice) => (
              <SettingsRow
                key={invoice.id}
                label={invoice.number}
                detail={t("{{date}} · {{status}} · {{amount}} due", {
                  date: billingDate(invoice.issuing_date),
                  status: paymentStatus(invoice.payment_status),
                  amount: amount(invoice.amount_due, invoice.currency),
                })}
                value={amount(invoice.total, invoice.currency)}
                accessibilityHint={t("Opens the invoice PDF")}
                disabled={!active || busy}
                onPress={() => void open({ kind: "invoice", id: invoice.id })}
              />
            ))}
            <Pagination
              page={records.invoicePage}
              total={invoices.total}
              change={records.setInvoicePage}
            />
          </>
        )}
      </SettingsGroup>
      <SettingsGroup title={t("Recharge history")} inset={false}>
        <RecordStatus query={records.topups} />
        {topups && (
          <>
            {topups.topups.length === 0 && (
              <SettingsRow label={t("No recharges on this page")} />
            )}
            {topups.topups.map((topup) => {
              const receipt = topup.stripe?.document_available
                ? { kind: "stripeReceipt" as const, id: topup.id }
                : topup.receipt_available && topup.lago_invoice_id
                  ? {
                      kind: "originalInvoice" as const,
                      id: topup.lago_invoice_id,
                    }
                  : undefined;
              return (
                <SettingsRow
                  key={topup.id}
                  label={topup.invoice_number ?? billingDate(topup.created_at)}
                  detail={
                    topup.invoice_number
                      ? `${billingDate(topup.created_at)} · ${paymentStatus(topup.status)}`
                      : paymentStatus(topup.status)
                  }
                  value={t("{{credits}} credits", {
                    credits: formatQuantity(topup.amount_credits),
                  })}
                  accessibilityHint={
                    receipt ? t("Opens the recharge receipt") : undefined
                  }
                  disabled={receipt ? !active || busy : undefined}
                  onPress={receipt ? () => void open(receipt) : undefined}
                />
              );
            })}
            <Pagination
              page={records.topupPage}
              total={topups.total}
              change={records.setTopupPage}
            />
          </>
        )}
      </SettingsGroup>
    </>
  );
}
