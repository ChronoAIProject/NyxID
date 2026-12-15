import { BillingProfileFields, BillingProfileFeedback, BillingProfileStatus, PROFILE_SYNC_PENDING, useBillingProfileEditor } from "./billing-profile-fields";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { errorMessage, translateErrorMessage } from "@/lib/error-messages";
import { ApiError } from "@/lib/api-client";
import { Button, ButtonIcon } from "@/components/ui/button";
import { DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import { ExternalLink } from "lucide-react";
import { useState } from "react";
import {
  DEFAULT_TOP_UP_CREDITS,
  MAX_TOP_UP_CREDITS,
  MIN_TOP_UP_CREDITS,
  TOP_UP_PRESETS_USD,
  topUpAmountInputSchema,
  type BillingWalletResponse,
} from "@/schemas/billing";

// DialogContent mounts the form on each opening, including controlled opens.
// Submission failures keep it mounted so the amount stays editable.
export function AddCreditsForm({
  ownerId,
  offer,
  purchaseAvailable,
  pending,
  onTopUp,
  onCancel,
}: {
  readonly ownerId?: string;
  readonly pending: boolean;
  readonly onTopUp: (amountCredits: number) => Promise<void>;
  readonly onCancel: () => void;
  readonly purchaseAvailable: boolean;
  readonly offer?: BillingWalletResponse["stripe_purchase_offer"];
}) {
  useUiTranslation();
  const editor = useBillingProfileEditor(ownerId);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [checkoutError, setCheckoutError] = useState<string>();
  const busy = pending || editor.busy;
  const minimum = Math.max(MIN_TOP_UP_CREDITS, offer?.minimum_credits ?? MIN_TOP_UP_CREDITS);
  const maximum = Math.min(MAX_TOP_UP_CREDITS, offer?.maximum_credits ?? MAX_TOP_UP_CREDITS);
  const unitMinor = offer?.unit_amount_minor ?? 100;
  const quantityForBudget = (usd: number) => Math.floor((usd * 100) / unitMinor);
  const initial = Math.min(maximum, Math.max(minimum, quantityForBudget(DEFAULT_TOP_UP_CREDITS)));
  const [credits, setCredits] = useState(String(initial));
  const parsed = topUpAmountInputSchema.safeParse(credits);
  const amount = parsed.success && parsed.data >= minimum && parsed.data <= maximum ? parsed.data : null;
  const exceedsMaximum = parsed.success
    ? parsed.data > maximum
    : parsed.error.issues.some(issue => issue.code === "too_big");
  const checkoutBlocked = !purchaseAvailable || busy || editor.query.isLoading;

  async function submit() {
    if (amount === null || checkoutBlocked) return;
    const quantity = amount;
    setCheckoutError(undefined);
    if (await editor.prepare()) {
      try { await onTopUp(quantity); }
      catch (error) {
        if (error instanceof ApiError && error.errorResponse.error === "billing_profile_sync_pending") {
          setCheckoutError(PROFILE_SYNC_PENDING);
          void editor.query.refetch();
        } else setCheckoutError(translateErrorMessage(errorMessage(error, "Failed to create top-up checkout")));
      }
    }
  }

  return (
    <>
      <DialogHeader>
        <DialogTitle>{translateUi("Add credits")}</DialogTitle>
        <DialogDescription>{offer
          ? translateUi("Minimum purchase: {{minimum}} credits. Top-ups are untaxed prepayments. GST is charged when credits are used. Purchased credits expire one year after payment.", { minimum: formatNumber(minimum) })
          : translateUi("1 credit = 1 USD. Minimum purchase: {{minimum}} credits. Purchased credits expire one year after payment.", { minimum: formatNumber(minimum) })}</DialogDescription>
      </DialogHeader>
      <div className="space-y-4">
        <div className="space-y-2">
          <span className="type-row-title">{translateUi("Amount")}</span>
          <div className="flex flex-wrap gap-2">
            {TOP_UP_PRESETS_USD.map((preset) => (
              <Button
                key={preset}
                variant={amount === quantityForBudget(preset) ? "secondary" : "outline"}
                aria-pressed={amount === quantityForBudget(preset)}
                size="sm"
                disabled={busy || quantityForBudget(preset) < minimum || quantityForBudget(preset) > maximum}
                onClick={() => setCredits(String(quantityForBudget(preset)))}
              >
                {translateUi("US${{amount}}", { amount: formatNumber(preset) })}
              </Button>
            ))}
          </div>
        </div>
        <div className="space-y-2">
          <Label htmlFor="topup-credits">{translateUi("Or enter credits")}</Label>
          <Input
            id="topup-credits"
            type="number"
            min={minimum}
            max={maximum}
            step={1}
            value={credits}
            onChange={(event) => setCredits(event.target.value)}
            disabled={busy}
            aria-invalid={exceedsMaximum || undefined}
            aria-describedby={exceedsMaximum ? "topup-total topup-limit" : "topup-total"}
          />
          <div className="min-w-0 break-all type-body tabular-nums text-muted-foreground">
            <p id="topup-total">
              {amount !== null ? translateUi("{{quantity}} credits · Subtotal: {{amount}}", {
                quantity: formatNumber(amount),
                amount: formatUsd((amount * unitMinor) / 100),
              }) : exceedsMaximum ? null : "—"}
            </p>
            {exceedsMaximum && (
              <p id="topup-limit">
                {translateUi("Maximum purchase: {{maximum}} credits.", { maximum: formatNumber(maximum) })}
              </p>
            )}
          </div>
        </div>
        <details open={detailsOpen} onToggle={event => setDetailsOpen(event.currentTarget.open)} className="space-y-3 rounded-lg border border-border p-3">
          <summary className="type-button cursor-pointer">{translateUi("Company / invoice details (optional)")}</summary>
          {editor.query.data && <BillingProfileStatus profile={editor.query.data} />}
          {editor.query.isLoading && <Skeleton className="h-20 w-full" />}
          {!editor.query.isLoading && <BillingProfileFields form={editor.form} disabled={busy} />}
        </details>
        <BillingProfileFeedback editor={editor} />
        {checkoutError && <p role="alert" className="type-secondary text-destructive">{checkoutError === PROFILE_SYNC_PENDING ? translateUi(PROFILE_SYNC_PENDING) : checkoutError}</p>}
        <p className="type-secondary text-muted-foreground">{translateUi("We'll hand you to Stripe to pay, then bring you back here. Credits land once the payment clears.")}</p>
      </div>
      <DialogFooter>
        <Button variant="outline" onClick={onCancel}>{translateUi("Cancel")}</Button>
        <Button
          variant="primary"
          disabled={amount === null || checkoutBlocked}
          isLoading={busy}
          onClick={() => void submit()}
        >
          <ButtonIcon variant="primary">
            <ExternalLink className="h-3 w-3" />
          </ButtonIcon>{translateUi("Continue to payment")}</Button>
      </DialogFooter>
    </>
  );
}

function formatNumber(value: number): string {
  return new Intl.NumberFormat(getFormattingLocale()).format(value);
}

function formatUsd(credits: number): string {
  if (!Number.isFinite(credits) || credits <= 0) return "—";
  return new Intl.NumberFormat(getFormattingLocale(), {
    style: "currency",
    currency: "USD",
    currencyDisplay: "code",
  }).format(credits);
}
