import { useState } from "react";
import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { useAppForm } from "@/components/ui/form";
import { ErrorBanner } from "@/components/shared/error-banner";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { useAuthStore } from "@/stores/auth-store";
import { ApiError } from "@/lib/api-error";
import { decimalCredits, parseCredits } from "@/lib/credits";
import {
  useSubmitTransfer,
  useTransferSources,
  useFundingLinks,
  useSaveFundingLink,
  useTransferHistory,
  useTransferReceipt,
} from "@/hooks/use-billing-funding";
import {
  fundingFormSchema,
  transferFormSchema,
  type FundingLink,
  transferSchema,
} from "@/schemas/billing-funding";

export function ContributeCredits({
  orgId,
  label,
}: {
  orgId: string;
  label?: string;
}) {
  useUiTranslation();
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button variant="outline">
          {label ?? translateUi("Contribute credits")}
        </Button>
      </DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{translateUi("Transfer my credits")}</DialogTitle>
          <DialogDescription>
            {translateUi(
              "Contribute available personal credits to this organization.",
            )}
          </DialogDescription>
        </DialogHeader>
        {open && <TransferForm orgId={orgId} onClose={() => setOpen(false)} />}
      </DialogContent>
    </Dialog>
  );
}

const reviewedTransferSchema = transferFormSchema.extend({
  key: z.string(),
  remaining: z.string(),
  sourceLabel: z.string(),
});
type ReviewedTransfer = z.infer<typeof reviewedTransferSchema>;

function transferStatus(status: z.infer<typeof transferSchema>["status"]) {
  switch (status) {
    case "completed":
      return translateUi("Completed");
    case "failed":
      return translateUi("Failed");
    case "manual_review_required":
      return translateUi("Manual review required");
    default:
      return translateUi("Transfer in progress");
  }
}

function failureText(code: string) {
  switch (code) {
    case "provider_transfer_rejected":
      return translateUi(
        "The provider rejected this contribution. No credits were transferred.",
      );
    case "provider_receipt_conflict":
      return translateUi("This contribution requires operator review.");
    case "limit_reached":
      return translateUi("The funding contribution limit has been reached.");
    case "funding_source_insufficient_or_unavailable":
      return translateUi("An eligible personal funding source is unavailable.");
    case "provider_unavailable":
      return translateUi("Automatic contribution is currently unavailable.");
    default:
      return translateUi("Automatic contribution is currently unavailable.");
  }
}

export function TransferForm({
  orgId,
  onClose,
}: {
  orgId: string;
  onClose: () => void;
}) {
  const sources = useTransferSources(orgId, true);
  const transfer = useSubmitTransfer();
  const form = useAppForm<z.infer<typeof transferFormSchema>>({
    resolver: zodResolver(transferFormSchema),
    defaultValues: { source: "", amount: "", note: "" },
  });
  const actor = useAuthStore((state) => state.user?.id);
  const storageKey = actor
    ? "credit-transfer-in-flight:" + actor + ":" + orgId
    : undefined;
  const [review, setReview] = useState<ReviewedTransfer | undefined>(() => {
    try {
      const value = storageKey && sessionStorage.getItem(storageKey);
      return value
        ? reviewedTransferSchema.parse(JSON.parse(value))
        : undefined;
    } catch {
      return undefined;
    }
  });
  const [uncertain, setUncertain] = useState(Boolean(review));
  const [submitted, setSubmitted] = useState<z.infer<typeof transferSchema>>();
  const receipt = useTransferReceipt(submitted?.id);
  const source = form.watch("source");
  const amount = form.watch("amount");
  const grant = sources.data?.grants.find(
    (row) => row.grant_id === (review?.source ?? source),
  );
  const available =
    source === "wallet" ? sources.data?.wallet?.transferable : grant?.available;
  let valid = false;
  let remaining = "";
  try {
    const exact = parseCredits(amount);
    if (available) {
      valid =
        exact > 0n &&
        exact <= parseCredits(available) &&
        (source !== "wallet" || exact % 10_000_000_000n === 0n) &&
        (!grant?.full_transfer_only ||
          (exact === parseCredits(grant.remaining) &&
            !grant.full_transfer_blocked_by_holds));
      remaining = decimalCredits(parseCredits(available) - exact);
    }
  } catch {
    /* Wait for a complete exact amount. */
  }
  if (submitted) {
    const row = receipt.data ?? submitted;
    return (
      <>
        <p role="status">
          {translateUi("Transfer status")} · {transferStatus(row.status)}
        </p>
        <p className="type-secondary break-all">
          {translateUi("Transfer receipt")} · {row.id}
        </p>
        {row.failure_code && (
          <p className="type-secondary">{failureText(row.failure_code)}</p>
        )}
        {receipt.isError && (
          <ErrorBanner
            message={translateUi("Transfer status could not be refreshed.")}
            onRetry={() => void receipt.refetch()}
          />
        )}
        <DialogFooter>
          <Button onClick={onClose}>{translateUi("Close")}</Button>
        </DialogFooter>
      </>
    );
  }
  if (sources.isPending && !review)
    return <p role="status">{translateUi("Loading eligible credits…")}</p>;
  if (sources.isError && !review)
    return (
      <ErrorBanner
        message={translateUi("Eligible credits could not be loaded.")}
        onRetry={() => void sources.refetch()}
      />
    );
  const data = sources.data;
  if (data && !data.destination_ready && !review)
    return (
      <p role="status">
        {translateUi(
          "The organization must finish wallet setup before accepting credits.",
        )}
      </p>
    );
  if (review)
    return (
      <div className="space-y-3">
        <p>{translateUi("Review contribution")}</p>
        <dl className="space-y-1 type-body">
          <div>
            {translateUi("Source")} · {translateUi("Personal")} ·{" "}
            {review.sourceLabel}
          </div>
          <div>
            {translateUi("Destination")} · {data?.destination_org_name ?? orgId}
          </div>
          <div>
            {translateUi("Amount")} · {review.amount}
          </div>
          <div>
            {translateUi("Source balance after contribution")} ·{" "}
            {review.remaining}
          </div>
          {grant?.expires_at && (
            <div>
              {translateUi("Expires")} ·{" "}
              {new Date(grant.expires_at).toLocaleDateString(
                getFormattingLocale(),
              )}
            </div>
          )}
          {grant && (
            <div>
              {translateUi("Services")} ·{" "}
              {grant.scope.all_services
                ? translateUi("All services")
                : grant.scope.service_slugs.join(", ")}
            </div>
          )}
        </dl>
        <p className="type-secondary text-muted-foreground">
          {translateUi(
            "Completed contributions belong to the organization. Leaving the organization does not refund them.",
          )}
        </p>
        {transfer.isError && <ErrorBanner message={transfer.error.message} />}
        {uncertain && (
          <p role="status" className="type-secondary">
            {translateUi(
              "The transfer outcome is unresolved. Retry this same request to check its result.",
            )}
          </p>
        )}
        <DialogFooter>
          <Button
            variant="outline"
            disabled={transfer.isPending || uncertain}
            onClick={() => setReview(undefined)}
          >
            {translateUi("Back")}
          </Button>
          <Button
            variant="primary"
            isLoading={transfer.isPending}
            onClick={() => {
              if (storageKey) {
                try {
                  sessionStorage.setItem(storageKey, JSON.stringify(review));
                } catch {
                  /* In-memory retry remains available. */
                }
              }
              transfer.mutate(
                {
                  destination_org_id: orgId,
                  source_kind: review.source === "wallet" ? "wallet" : "grant",
                  source_grant_id:
                    review.source === "wallet" ? undefined : review.source,
                  amount: review.amount,
                  idempotency_key: review.key,
                  note: review.note || undefined,
                },
                {
                  onSuccess: (row) => {
                    if (storageKey) sessionStorage.removeItem(storageKey);
                    setSubmitted(row);
                  },
                  onError: (error) => {
                    const ambiguous =
                      !(error instanceof ApiError) ||
                      error.status === 408 ||
                      error.status === 429 ||
                      (error.status >= 500 && error.status !== 501);
                    setUncertain(ambiguous);
                    if (!ambiguous && storageKey)
                      sessionStorage.removeItem(storageKey);
                  },
                },
              );
            }}
          >
            {translateUi("Confirm transfer")}
          </Button>
        </DialogFooter>
      </div>
    );
  if (!data) return null;
  return (
    <form
      className="space-y-3"
      onSubmit={form.handleSubmit((values) => {
        if (valid)
          setReview({
            ...values,
            remaining,
            key: crypto.randomUUID(),
            sourceLabel:
              values.source === "wallet"
                ? translateUi("Purchased credits")
                : (grant?.reason ?? translateUi("Credit grant")),
          });
      })}
    >
      <p className="type-body">{data.destination_org_name}</p>
      {!data.wallet_transfer_supported && (
        <p className="type-secondary text-muted-foreground">
          {translateUi(
            "Purchased credit transfers are unavailable on this deployment.",
          )}
        </p>
      )}
      {data.wallet_transfer_supported &&
        data.wallet_transfer_unavailable_reason && (
          <p className="type-secondary text-muted-foreground">
            {translateUi(
              "Purchased credits cannot be transferred between these wallets right now.",
            )}
          </p>
        )}
      <Label htmlFor="funding-source">
        {translateUi("Personal credit source")}
      </Label>
      <NativeSelect id="funding-source" {...form.register("source")}>
        <option value="">{translateUi("Select credits")}</option>
        {data.wallet_transfer_supported &&
          data.wallet &&
          !data.wallet_transfer_unavailable_reason && (
            <option value="wallet">
              {translateUi("Purchased credits")} · {data.wallet.transferable}
            </option>
          )}
        {data.grants.map((row) => (
          <option
            key={row.grant_id}
            value={row.grant_id}
            disabled={row.full_transfer_blocked_by_holds}
          >
            {row.reason ?? translateUi("Credit grant")} · {row.available}
            {row.full_transfer_only
              ? " · " + translateUi("Full transfer only")
              : ""}
          </option>
        ))}
      </NativeSelect>
      <Label htmlFor="funding-amount">{translateUi("Amount")}</Label>
      <Input
        id="funding-amount"
        inputMode="decimal"
        {...form.register("amount")}
      />
      {available && (
        <p className="type-secondary text-muted-foreground">
          {translateUi("Available")} · {available}
        </p>
      )}
      <Label htmlFor="funding-note">{translateUi("Note (optional)")}</Label>
      <Input id="funding-note" {...form.register("note")} />
      <DialogFooter>
        <Button type="submit" variant="primary" disabled={!valid}>
          {translateUi("Review contribution")}
        </Button>
      </DialogFooter>
    </form>
  );
}

export function TransferHistory({
  orgId,
  mineOnly = false,
}: {
  orgId?: string;
  mineOnly?: boolean;
}) {
  useUiTranslation();
  const [page, setPage] = useState(1);
  const history = useTransferHistory(orgId, mineOnly, page);
  return (
    <section className="rounded-lg border border-border p-4 space-y-3">
      <h2 className="type-section-heading">
        {translateUi("Credit contributions")}
      </h2>
      {history.isError && (
        <ErrorBanner
          message={translateUi("Contributions could not be loaded.")}
          onRetry={() => void history.refetch()}
        />
      )}
      {history.data?.transfers.length === 0 && (
        <p className="type-secondary text-muted-foreground">
          {translateUi("No contributions yet.")}
        </p>
      )}
      {history.data?.transfers.map((row) => (
        <div
          key={row.id}
          className="flex flex-wrap justify-between gap-2 border-b border-border/50 py-2 type-body"
        >
          <span>
            {row.source_kind === "wallet"
              ? translateUi("Purchased credits")
              : translateUi("Credit grant")}{" "}
            · {row.amount}
          </span>
          <span>
            {transferStatus(row.status)} ·{" "}
            {new Date(row.created_at).toLocaleDateString(getFormattingLocale())}
          </span>
          {row.failure_code && (
            <p className="w-full type-secondary text-muted-foreground">
              {failureText(row.failure_code)}
            </p>
          )}
          <span className="w-full type-secondary break-all text-muted-foreground">
            {translateUi("Transfer receipt")} · {row.id}
          </span>
        </div>
      ))}
      {history.data && history.data.total > history.data.per_page && (
        <div className="flex items-center justify-between gap-2">
          <Button
            variant="outline"
            disabled={page === 1}
            onClick={() => setPage(page - 1)}
          >
            {translateUi("Previous")}
          </Button>
          <span className="type-secondary">
            {page} / {Math.ceil(history.data.total / history.data.per_page)}
          </span>
          <Button
            variant="outline"
            disabled={page * history.data.per_page >= history.data.total}
            onClick={() => setPage(page + 1)}
          >
            {translateUi("Next")}
          </Button>
        </div>
      )}
    </section>
  );
}

export function FundingLinkPanel({
  orgId,
  mineOnly = false,
  orgNames = {},
}: {
  orgId?: string;
  mineOnly?: boolean;
  orgNames?: Readonly<Record<string, string>>;
}) {
  useUiTranslation();
  const query = useFundingLinks(mineOnly ? undefined : orgId);
  const save = useSaveFundingLink();
  const [edit, setEdit] = useState<FundingLink | "new" | undefined>();
  const links = (query.data?.links ?? []).filter(
    (link) => !orgId || link.org_id === orgId,
  );
  const orgAdmin = Boolean(orgId && !mineOnly);
  const accepted = links.find(
    (link) => link.status === "active" || link.status === "paused",
  );
  const hasOwn = links.some(
    (link) => link.is_caller_donor && link.status !== "revoked",
  );
  return (
    <section className="rounded-lg border border-border p-4 space-y-3">
      <h2 className="type-section-heading">
        {translateUi(orgId ? "Linked funding" : "Linked organizations")}
      </h2>
      {query.isError && (
        <ErrorBanner
          message={translateUi("Funding links could not be loaded.")}
          onRetry={() => void query.refetch()}
        />
      )}
      {links.map((link) => (
        <div key={link.id} className="space-y-2 border-b border-border/50 py-2">
          {!orgId && (
            <p className="type-body">
              {link.org_name ?? orgNames[link.org_id] ?? link.org_id}
            </p>
          )}
          {orgAdmin && (
            <p className="type-body">
              {link.is_caller_donor
                ? translateUi("You")
                : (link.donor_display_name ?? link.donor_user_id)}
            </p>
          )}
          <p className="type-body">
            {link.status === "pending_org_approval"
              ? translateUi("Pending organization approval")
              : link.status === "active"
                ? translateUi("Active")
                : link.status === "paused"
                  ? translateUi("Paused")
                  : translateUi("Revoked")}{" "}
            · {link.total_transferred} / {link.total_limit}
          </p>
          <p className="type-secondary">
            {translateUi("Replenish")} {link.replenish_amount} ·{" "}
            {translateUi("Below")} {link.threshold}
          </p>
          <p className="type-secondary">
            {link.allowed_source_kinds
              .map((kind) =>
                kind === "grant"
                  ? translateUi("Credit grants")
                  : translateUi("Purchased credits"),
              )
              .join(" → ")}
          </p>
          {!!link.period_limit && (
            <p className="type-secondary">
              {translateUi("Period limit")} · {link.current_period_transferred}{" "}
              / {link.period_limit} ·{" "}
              {link.period_kind === "daily"
                ? translateUi("Daily")
                : link.period_kind === "weekly"
                  ? translateUi("Weekly")
                  : translateUi("Monthly")}
            </p>
          )}
          <p className="type-secondary">
            {translateUi("Cooldown in seconds")} · {link.cooldown_secs}
            {link.expires_at && (
              <>
                {" "}
                · {translateUi("Expires")}{" "}
                {new Date(link.expires_at).toLocaleString(
                  getFormattingLocale(),
                )}
              </>
            )}
          </p>
          {link.last_failure_code && (
            <p role="status" className="type-secondary text-muted-foreground">
              {failureText(link.last_failure_code)}
            </p>
          )}
          <div className="flex flex-wrap gap-2">
            {link.is_caller_donor && link.status !== "revoked" && (
              <Button variant="outline" onClick={() => setEdit(link)}>
                {translateUi("Edit")}
              </Button>
            )}
            {orgAdmin && link.status === "pending_org_approval" && (
              <Button
                disabled={Boolean(accepted) || save.isPending}
                variant="primary"
                onClick={() =>
                  save.mutate({
                    id: link.id,
                    action: "attach",
                    body: { expected_consent_revision: link.consent_revision },
                  })
                }
              >
                {translateUi("Accept funding")}
              </Button>
            )}
            {(link.status === "active" || link.status === "paused") &&
              (() => {
                const legacyPause =
                  link.status === "paused" &&
                  !link.paused_by_donor &&
                  !link.paused_by_org;
                const callerPaused =
                  (link.is_caller_donor &&
                    (link.paused_by_donor || legacyPause)) ||
                  (orgAdmin && (link.paused_by_org || legacyPause));
                return (
                  <Button
                    variant="outline"
                    disabled={save.isPending}
                    onClick={() =>
                      save.mutate({
                        id: link.id,
                        action: callerPaused ? "resume" : "pause",
                        body: { expected_revision: link.revision },
                      })
                    }
                  >
                    {callerPaused
                      ? translateUi("Resume")
                      : translateUi("Pause")}
                  </Button>
                );
              })()}
            {link.status !== "revoked" && (
              <Button
                variant="outline"
                disabled={save.isPending}
                onClick={() =>
                  save.mutate({
                    id: link.id,
                    action: "disconnect",
                    body: { expected_revision: link.revision },
                  })
                }
              >
                {translateUi("Disconnect")}
              </Button>
            )}
          </div>
        </div>
      ))}
      {orgAdmin && accepted && (
        <p className="type-secondary text-muted-foreground">
          {translateUi(
            "This organization already has an accepted funding link. Disconnect it before accepting another offer.",
          )}
        </p>
      )}
      {orgId && query.isSuccess && !hasOwn && (
        <Button variant="outline" onClick={() => setEdit("new")}>
          {translateUi("Link my credits")}
        </Button>
      )}
      {save.isError && <ErrorBanner message={save.error.message} />}
      {edit && (
        <Dialog open onOpenChange={() => setEdit(undefined)}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>{translateUi("Link personal funding")}</DialogTitle>
              <DialogDescription>
                {translateUi(
                  "Authorize bounded automatic contributions to the organization.",
                )}
              </DialogDescription>
            </DialogHeader>
            <FundingForm
              orgId={orgId ?? (edit !== "new" ? edit.org_id : "")}
              existing={edit === "new" ? undefined : edit}
              walletSupported={query.data?.wallet_transfer_supported ?? false}
              canAttach={
                orgAdmin &&
                (!accepted || (edit !== "new" && accepted.id === edit.id))
              }
              close={() => setEdit(undefined)}
            />
          </DialogContent>
        </Dialog>
      )}
    </section>
  );
}

export function FundingForm({
  orgId,
  existing,
  walletSupported,
  canAttach = false,
  close,
}: {
  orgId: string;
  existing?: FundingLink;
  walletSupported: boolean;
  canAttach?: boolean;
  close: () => void;
}) {
  const save = useSaveFundingLink();
  const [attachNow, setAttachNow] = useState(false);
  const form = useAppForm<z.infer<typeof fundingFormSchema>>({
    resolver: zodResolver(fundingFormSchema),
    defaultValues: {
      source:
        existing?.allowed_source_kinds.length === 2
          ? (existing.allowed_source_kinds.join(",") as
              | "grant,wallet"
              | "wallet,grant")
          : (existing?.allowed_source_kinds[0] ?? "grant"),
      threshold: existing?.threshold ?? "10",
      replenish_amount: existing?.replenish_amount ?? "50",
      total_limit: existing?.total_limit ?? "100",
      period_kind: existing?.period_kind ?? "none",
      period_limit: existing?.period_limit ?? "",
      cooldown_secs: String(existing?.cooldown_secs ?? 300),
      expires_at: existing?.expires_at ?? "",
      consent: false,
    },
  });
  const period = form.watch("period_kind");
  return (
    <form
      className="space-y-3"
      onSubmit={form.handleSubmit((values) =>
        save.mutate(
          {
            id: existing?.id,
            body: {
              org_id: orgId,
              attach_now: canAttach && attachNow,
              expected_revision: existing?.revision,
              allowed_source_kinds: values.source.split(","),
              threshold: values.threshold,
              replenish_amount: values.replenish_amount,
              total_limit: values.total_limit,
              period_kind:
                values.period_kind === "none" ? null : values.period_kind,
              period_limit:
                values.period_kind === "none" ? null : values.period_limit,
              consent_confirmed: values.consent,
              cooldown_secs: Number(values.cooldown_secs),
              expires_at: values.expires_at
                ? new Date(values.expires_at).toISOString()
                : null,
            },
          },
          { onSuccess: close },
        ),
      )}
    >
      <Label htmlFor="linked-source">{translateUi("Funding source")}</Label>
      <NativeSelect id="linked-source" {...form.register("source")}>
        <option value="grant">{translateUi("Credit grants")}</option>
        {(walletSupported || form.watch("source").includes("wallet")) && (
          <>
            <option value="wallet" disabled={!walletSupported}>
              {translateUi("Purchased credits")}
            </option>
            <option value="grant,wallet" disabled={!walletSupported}>
              {translateUi("Credit grants, then purchased credits")}
            </option>
            <option value="wallet,grant" disabled={!walletSupported}>
              {translateUi("Purchased credits, then credit grants")}
            </option>
          </>
        )}
      </NativeSelect>
      {!walletSupported && (
        <p className="type-secondary text-muted-foreground">
          {translateUi(
            "Purchased credit transfers are unavailable on this deployment.",
          )}
        </p>
      )}
      <Label htmlFor="linked-threshold">{translateUi("Replenish below")}</Label>
      <Input
        id="linked-threshold"
        {...form.register("threshold")}
        inputMode="decimal"
      />
      <Label htmlFor="linked-amount">
        {translateUi("Contribution amount")}
      </Label>
      <Input
        id="linked-amount"
        {...form.register("replenish_amount")}
        inputMode="decimal"
      />
      <Label htmlFor="linked-total">
        {translateUi("Lifetime contribution limit")}
      </Label>
      <Input
        id="linked-total"
        {...form.register("total_limit")}
        inputMode="decimal"
      />
      <Label htmlFor="linked-period">{translateUi("Period limit")}</Label>
      <NativeSelect id="linked-period" {...form.register("period_kind")}>
        <option value="none">{translateUi("None")}</option>
        <option value="daily">{translateUi("Daily")}</option>
        <option value="weekly">{translateUi("Weekly")}</option>
        <option value="monthly">{translateUi("Monthly")}</option>
      </NativeSelect>
      {period !== "none" && (
        <>
          <Label htmlFor="linked-period-limit">
            {translateUi("Maximum per period")}
          </Label>
          <Input
            id="linked-period-limit"
            {...form.register("period_limit")}
            inputMode="decimal"
          />
        </>
      )}
      <Label htmlFor="linked-cooldown">
        {translateUi("Cooldown in seconds")}
      </Label>
      <Input
        id="linked-cooldown"
        inputMode="numeric"
        {...form.register("cooldown_secs")}
      />
      <Label htmlFor="linked-expires">
        {translateUi("Expiry (optional, UTC)")}
      </Label>
      <Input
        id="linked-expires"
        placeholder="2027-01-01T00:00:00Z"
        {...form.register("expires_at")}
      />
      {Object.keys(form.formState.errors).length > 0 && (
        <p role="alert" className="type-secondary text-destructive">
          {translateUi(
            "Check contribution amounts, limits, cooldown and expiry. Purchased contributions require increments of 0.01 credits.",
          )}
        </p>
      )}
      <div className="flex items-start gap-2">
        <Checkbox
          id="funding-consent"
          checked={form.watch("consent")}
          onCheckedChange={(value) => form.setValue("consent", value === true)}
        />
        <Label htmlFor="funding-consent">
          {translateUi(
            "I authorize automatic transfers from my personal credits up to the limits above.",
          )}
        </Label>
      </div>
      {canAttach && (
        <div className="flex items-start gap-2">
          <Checkbox
            id="funding-attach-now"
            checked={attachNow}
            onCheckedChange={(value) => setAttachNow(value === true)}
          />
          <Label htmlFor="funding-attach-now">
            {translateUi("Accept immediately as organization administrator")}
          </Label>
        </div>
      )}
      {(!canAttach || !attachNow) && (
        <p className="type-secondary text-muted-foreground">
          {translateUi(
            "An organization administrator must accept these terms before automatic contributions begin.",
          )}
        </p>
      )}
      {save.isError && <ErrorBanner message={save.error.message} />}
      <DialogFooter>
        <Button
          type="submit"
          variant="primary"
          isLoading={save.isPending}
          disabled={
            !form.watch("consent") ||
            (!walletSupported && form.watch("source").includes("wallet"))
          }
        >
          {translateUi("Save funding consent")}
        </Button>
      </DialogFooter>
    </form>
  );
}
