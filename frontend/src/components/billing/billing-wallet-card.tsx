import { AddCreditsForm } from "./add-credits-form";
import { BILLING_FIELD_LABELS } from "@/lib/billing-sections";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { formatRelativeTime } from "@/lib/utils";
import { errorMessage } from "@/lib/error-messages";
import { ApiError } from "@/lib/api-client";
import { formatExactCredits, legacyCredits, hasCredits } from "@/lib/credits";
import { useState, type RefObject } from "react";
import { canRestoreFocus, restorePanelFocus } from "@/lib/assistant/panel-focus";
import { FundingLinkPanel, TransferForm } from "./billing-org-funding";
import { Plus } from "lucide-react";
import type { BillingWalletResponse, BillingWalletReadiness } from "@/schemas/billing";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Button, ButtonIcon } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";

interface BillingWalletActionsProps {
  readonly ownerId?: string;
  readonly fundingOrgId?: string;
  readonly wallet: BillingWalletResponse | undefined;
  readonly loading: boolean;
  readonly unavailable: boolean;
  readonly error: unknown;
  readonly readiness?: BillingWalletReadiness;
  readonly automaticRefreshPaused?: boolean;
  readonly onRetry: () => void;
  readonly onProvision: () => void;
  readonly provisioning: boolean;
  readonly billingReady: boolean;
  readonly needsSubscription?: boolean;
  readonly onTopUp: (amountCredits: number) => Promise<void>;
  readonly topUpPending: boolean;
  /** Controls the Add credits dialog when set (e.g. a top-up deep link). */
  readonly topUpOpen?: boolean;
  readonly onTopUpOpenChange?: (open: boolean) => void;
  /** Explicit invoker when a detail-page button opens the controlled dialog. */
  readonly topUpInvokerRef?: RefObject<HTMLElement | null>;
}

/** Existing checkout and provisioning controls, shared by the balance summary. */
export function BillingWalletActions({
  ownerId,
  fundingOrgId,
  wallet,
  loading,
  unavailable,
  error,
  readiness,
  automaticRefreshPaused,
  onRetry,
  onProvision,
  provisioning,
  billingReady,
  needsSubscription = false,
  onTopUp,
  topUpPending,
  topUpOpen,
  onTopUpOpenChange,
  topUpInvokerRef,
}: BillingWalletActionsProps) {
  useUiTranslation();
  if (loading)
    return (
      <Skeleton aria-label={translateUi("Loading wallet actions")} className="h-8 w-28" />
    );
  if (!ownerId && (!wallet || error))
    return <WalletReadinessNotice readiness={readiness} error={error} automaticRefreshPaused={automaticRefreshPaused} onRetry={onRetry} />;
  if (
    error &&
    (!wallet || (error instanceof ApiError && error.status === 403))
  ) {
    if (!unavailable)
      return (
        <ErrorBanner
          message={errorMessage(error, "Failed to load billing wallet.")}
          onRetry={onRetry}
        />
      );
  }
  if (ownerId && !wallet && unavailable)
    return (
      <Button
        variant="primary"
        disabled={!billingReady || provisioning}
        isLoading={provisioning}
        onClick={onProvision}
      >
        <ButtonIcon variant="primary">
          <Plus className="h-3 w-3" />
        </ButtonIcon>{translateUi("Provision Wallet")}</Button>
    );
  if (!wallet) return null;
  if (ownerId && needsSubscription)
    return (
      <div className="max-w-sm space-y-2">
        <p role="status" className="type-secondary text-muted-foreground">{translateUi("Finish setting up the organization subscription before adding credits or enabling guests.")}</p>
        <Button
          variant="primary"
          onClick={onProvision}
          disabled={!billingReady || provisioning}
          isLoading={provisioning}
        >{translateUi("Finish wallet setup")}</Button>
      </div>
    );
  return (
    <AddCreditsDialog
      ownerId={ownerId}
      fundingOrgId={fundingOrgId}
      offer={wallet.stripe_purchase_offer}
      billingReady={billingReady}
      purchaseAvailable={!wallet.stripe_funded || !!wallet.stripe_purchase_offer}
      pending={topUpPending}
      onTopUp={onTopUp}
      open={topUpOpen}
      onOpenChange={onTopUpOpenChange}
      invokerRef={topUpInvokerRef}
    />
  );
}

export function WalletReadinessNotice({ readiness, error, automaticRefreshPaused, onRetry }: {
  readonly readiness?: BillingWalletReadiness;
  readonly error?: unknown;
  readonly automaticRefreshPaused?: boolean;
  readonly onRetry: () => void;
}) {
  useUiTranslation();
  if (readiness?.status === "ready" && !error) return null;
  const unsupported = error instanceof ApiError && (error.status === 404 || error.status === 405);
  const denied = error instanceof ApiError && (error.status === 401 || error.status === 403);
  const message = unsupported
    ? "This server does not support wallet readiness yet. Try again after it is updated."
    : denied ? "You no longer have access to this billing account."
    : error ? "Wallet information could not be loaded. Check your connection and try again."
    : readiness?.status === "disabled" ? "Billing is not enabled for this account."
    : readiness?.status === "not_eligible" ? "This account is not eligible for a personal billing wallet."
    : readiness?.status === "failed" && !readiness.retryable ? "Wallet setup needs attention. Contact support before continuing."
    : automaticRefreshPaused ? "Wallet setup is still pending. Automatic checks are paused; check again to refresh."
    : readiness?.status === "failed" ? "Wallet setup is temporarily unavailable. Setup will retry automatically."
    : readiness?.status === "provisioning" ? "Preparing your billing wallet. Setup continues even if you close this page."
    : "Wallet information is unavailable. Check again to refresh.";
  return <div className="max-w-sm space-y-2">
    <p role="status" className="type-secondary text-muted-foreground">{translateUi(message)}</p>
    <Button variant="outline" onClick={onRetry}>{translateUi("Check again")}</Button>
  </div>;
}

export function BillingWalletBreakdown({
  wallet,
}: {
  wallet: BillingWalletResponse;
}) {
  useUiTranslation();
  return (
    <section aria-label={translateUi("Wallet breakdown")}>
      <h3 className="type-secondary-strong">{translateUi("Wallet")}</h3>
      <p className="mt-1 type-secondary text-muted-foreground">{translateUi("Updated ")}{formatRelativeTime(wallet.balance_synced_at)}
      </p>
      <div className="my-3">
        <BreakdownRow
          label={translateUi("Available")}
          hint={translateUi("Wallet credits available now")}
          value={formatCredits(wallet.available ?? wallet.available_credits)}
        />
      </div>
      <p className="type-secondary text-muted-foreground">{translateUi("Not all of your balance is spendable at any moment — requests in flight hold credits until they finish.")}</p>
      <div className="mt-3 space-y-1.5">
        <BreakdownRow
          label={translateUi(BILLING_FIELD_LABELS.purchasedCredits)}
          hint={translateUi("Last provider-synced balance")}
          value={formatCredits(wallet.balance ?? wallet.balance_credits)}
        />
        <BreakdownRow
          label={translateUi(BILLING_FIELD_LABELS.reserved)}
          hint={translateUi("Held for requests in flight")}
          value={formatCredits(wallet.reserved ?? wallet.reserved_credits)}
        />
        <BreakdownRow
          label={translateUi("Pending")}
          hint={translateUi("Charged, awaiting provider sync")}
          value={formatCredits(
            wallet.pending_debits ?? wallet.pending_lago_debits,
          )}
        />
        {hasCredits(
          wallet.pending_expiry ?? wallet.pending_topup_expiry_credits,
        ) && (
          <BreakdownRow
            label={translateUi("Expiring")}
            hint={translateUi("Held while expired purchases are removed")}
            value={formatCredits(
              wallet.pending_expiry ?? wallet.pending_topup_expiry_credits,
            )}
          />
        )}
        {hasCredits(wallet.pending_transfers) && <BreakdownRow
          label={translateUi("Pending transfers")}
          hint={translateUi("Held while a contribution completes")}
          value={formatCredits(wallet.pending_transfers ?? "0")}
        />}
        {hasCredits(wallet.overdraft_cap ?? wallet.overdraft_cap_credits) && (
          <BreakdownRow
            label={translateUi("Overdraft")}
            hint={translateUi("Extra capacity beyond your balance")}
            value={formatCredits(
              wallet.overdraft_cap ?? wallet.overdraft_cap_credits,
            )}
          />
        )}
      </div>
      <hr className="my-3 border-border" />
      <div className="flex items-center justify-between type-secondary text-muted-foreground">
        <span>{translateUi("Plan")}</span>
        <span className="text-foreground">{labelize(wallet.plan_kind)}</span>
      </div>
      <p className="mt-2 type-secondary text-muted-foreground">{translateUi("Available = Balance - Reserved - Pending - Expiring - Pending transfers.")}</p>
    </section>
  );
}

function AddCreditsDialog({
  ownerId,
  fundingOrgId,
  offer,
  purchaseAvailable,
  billingReady,
  pending,
  onTopUp,
  open: controlledOpen,
  onOpenChange,
  invokerRef,
}: {
  readonly ownerId?: string;
  readonly fundingOrgId?: string;
  readonly offer?: BillingWalletResponse["stripe_purchase_offer"];
  readonly purchaseAvailable: boolean;
  readonly billingReady: boolean;
  readonly pending: boolean;
  readonly onTopUp: (amountCredits: number) => Promise<void>;
  readonly open?: boolean;
  readonly onOpenChange?: (open: boolean) => void;
  readonly invokerRef?: RefObject<HTMLElement | null>;
}) {
  useUiTranslation();
  const [uncontrolledOpen, setUncontrolledOpen] = useState(false);
  const [mode, setMode] = useState<"buy" | "transfer" | "link">("buy");
  const open = controlledOpen ?? uncontrolledOpen;
  const setOpen = (next: boolean) => {
    if (!next) setMode("buy");
    setUncontrolledOpen(next);
    onOpenChange?.(next);
  };
  const trigger = (
    <Button variant="primary" disabled={!billingReady || pending} onClick={() => {
      if (invokerRef) invokerRef.current = null;
    }}>
      <ButtonIcon variant="primary">
        <Plus className="h-3 w-3" />
      </ButtonIcon>{translateUi(BILLING_FIELD_LABELS.addCredits)}</Button>
  );

  if (!billingReady) {
    return (
      <Tooltip>
        <TooltipTrigger asChild>
          <span tabIndex={0}>{trigger}</span>
        </TooltipTrigger>
        <TooltipContent side="left">{translateUi("Payments aren't enabled on this deployment yet.")}</TooltipContent>
      </Tooltip>
    );
  }

  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>{trigger}</DialogTrigger>
      <DialogContent
        className="sm:max-w-[420px]"
        onCloseAutoFocus={(event) => {
          // The registered summary trigger can be hidden behind a detail page.
          // Consume its explicit invoker after the modal releases its focus trap.
          const target = invokerRef?.current;
          if (invokerRef) invokerRef.current = null;
          if (canRestoreFocus(target)) {
            event.preventDefault();
            restorePanelFocus(target);
          }
        }}
      >
        {mode !== "buy" && <DialogHeader>
          <DialogTitle>{mode === "transfer" ? translateUi("Transfer my credits") : translateUi("Link funding")}</DialogTitle>
          <DialogDescription>{mode === "transfer" ? translateUi("Contribute available personal credits to this organization.") : translateUi("Authorize bounded automatic contributions to the organization.")}</DialogDescription>
        </DialogHeader>}
        {fundingOrgId && <div className="flex flex-wrap gap-2" aria-label={translateUi("Funding method")}>
          <Button size="sm" variant={mode === "buy" ? "secondary" : "outline"} onClick={() => setMode("buy")}>{translateUi("Buy credits")}</Button>
          <Button size="sm" variant={mode === "transfer" ? "secondary" : "outline"} onClick={() => setMode("transfer")}>{translateUi("Transfer my credits")}</Button>
          <Button size="sm" variant={mode === "link" ? "secondary" : "outline"} onClick={() => setMode("link")}>{translateUi("Link funding")}</Button>
        </div>}
        {fundingOrgId && mode === "transfer" && <TransferForm orgId={fundingOrgId} onClose={() => setOpen(false)} />}
        {fundingOrgId && mode === "link" && <FundingLinkPanel orgId={fundingOrgId} />}
        {mode === "buy" && <AddCreditsForm
          ownerId={ownerId}
          offer={offer}
          purchaseAvailable={purchaseAvailable}
          pending={pending}
          onTopUp={onTopUp}
          onCancel={() => setOpen(false)}
        />}
      </DialogContent>
    </Dialog>
  );
}

function BreakdownRow({
  label,
  hint,
  value,
}: {
  readonly label: string;
  readonly hint: string;
  readonly value: string;
}) {
  useUiTranslation();
  return (
    <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
      <div className="min-w-0">
        <div className="type-body">{label}</div>
        <div className="type-secondary text-muted-foreground">{hint}</div>
      </div>
      <div className="min-w-0 break-all type-body tabular-nums text-muted-foreground">
        {value}
      </div>
    </div>
  );
}

function formatCredits(value: string | number): string {
  const amount = typeof value === "string" ? value : legacyCredits(value, "whole");
  return translateUi("{{value}} credits", { value: formatExactCredits(amount) });
}

function labelize(value: string): string {
  return value
    .split(/[_-]/)
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
}
