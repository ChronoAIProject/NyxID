import { CheckCircle2, Gift } from "lucide-react";
import { NyxidIcon } from "@/components/brand/nyxid-icon";
import { ResendVerification } from "@/components/auth/resend-verification";
import { ErrorBanner } from "@/components/shared/error-banner";
import { NotFoundPage } from "@/components/shared/not-found-page";
import { PageHeader } from "@/components/shared/page-header";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useCreditOffer, useCreditOffers } from "@/hooks/use-credit-offers";
import { useApplyTheme } from "@/hooks/use-theme";
import { useBillingIdentityRevision } from "@/hooks/use-wallet-readiness";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-client";
import { offerId, offerLoginUrl } from "@/lib/credit-offer-url";
import { formatCreditAmount } from "@/lib/credits";
import { formatDateTime } from "@/lib/utils";
import type { OfferView } from "@/schemas/credit-offers";
import { useAuthStore } from "@/stores/auth-store";

const busyMessage =
  "Many people are claiming right now. Try again in a moment.";

export function BillingOfferPage({ id }: { id: string }) {
  useApplyTheme();
  const { t } = useUiTranslation();
  const revision = useBillingIdentityRevision();
  const offers = useCreditOffers();
  const valid = offerId.safeParse(id).success;
  return (
    <main className="flex min-h-dvh items-center justify-center bg-background p-4 text-foreground">
      <div className="w-full max-w-md">
        {offers.isPending ? (
          <Skeleton className="h-64" />
        ) : offers.isError ? (
          <ErrorBanner
            message={t("Could not load this offer.")}
            onRetry={() => void offers.refetch()}
          />
        ) : !offers.data.enabled ? (
          <NotFoundPage />
        ) : !valid ? (
          <NotFoundPage title={t("Offer not found")} />
        ) : (
          <OfferCard key={`${revision}:${id}`} id={id} />
        )}
      </div>
    </main>
  );
}

function statusMessage(view: OfferView) {
  switch (view.state) {
    case "claimed":
      return translateUi("You’ve claimed these credits.");
    case "ended":
      return translateUi("This offer has ended.");
    case "paused":
      return translateUi("This offer is paused.");
    case "all_claimed":
      return translateUi("All credits have been claimed.");
    case "not_started":
      return translateUi("Starts {{time}}", {
        time: formatDateTime(view.starts_at),
      });
    case "not_eligible":
      return translateUi("This offer is not available for your account.");
    case "verify_email":
      return translateUi("Verify your email before claiming.");
    default:
      return translateUi("Claim by {{time}}", {
        time: formatDateTime(view.ends_at),
      });
  }
}

function OfferCard({ id }: { id: string }) {
  const { t } = useUiTranslation();
  const email = useAuthStore((s) => s.user?.email);
  const { offer, claim, submit, waiting, verification } = useCreditOffer(id);
  const view = offer.data;
  if (offer.error instanceof ApiError && offer.error.status === 404)
    return <NotFoundPage title={t("Offer not found")} />;
  if (offer.isError && !view?.receipt)
    return (
      <ErrorBanner
        message={waiting ? t(busyMessage) : t("Could not load this offer.")}
        onRetry={() => void offer.refetch()}
      />
    );
  if (!view)
    return waiting ? (
      <p role="status">{t(busyMessage)}</p>
    ) : (
      <Skeleton className="h-64" />
    );

  const { receipt, expiry, state } = view;
  const expires = receipt?.expires_at ?? ("at" in expiry ? expiry.at : null);
  return (
    <section className="space-y-6 rounded-xl border border-border/50 bg-card p-6 shadow-sm [overflow-wrap:anywhere]">
      <div className="flex items-center gap-2 type-assistant-logo">
        <NyxidIcon className="size-6" alt="" />
        <span>NyxID</span>
      </div>
      <PageHeader
        titleAs="h1"
        title={view.title}
        leading={
          receipt ? (
            <CheckCircle2 className="size-7 shrink-0 text-success" />
          ) : (
            <Gift className="size-7 shrink-0 text-muted-foreground" />
          )
        }
      />
      <div className="space-y-2">
        <p className="type-metric tabular-nums">
          {formatCreditAmount(view.amount, 12)}
        </p>
        <p className="type-body text-muted-foreground">
          {expires
            ? t("Expires {{time}}", { time: formatDateTime(expires) })
            : "days" in expiry &&
              t("Valid for {{count}} days after you claim", {
                count: expiry.days,
              })}
        </p>
        {view.restricted && (
          <p className="type-body text-muted-foreground">
            {t("Some services have limits or are excluded.")}
          </p>
        )}
      </div>
      <div
        role="status"
        className="space-y-2 border-t border-border/50 pt-4 type-body"
      >
        <p>{statusMessage(view)}</p>
        {receipt?.pending && (
          <p>{t("Your credits will arrive in a moment.")}</p>
        )}
        {waiting && <p>{t(busyMessage)}</p>}
        {state === "claimable" &&
          claim.isError &&
          !waiting &&
          !verification && <p>{t("Check the offer and try again.")}</p>}
      </div>
      {offer.isError && (
        <ErrorBanner
          message={t("Could not refresh your receipt.")}
          onRetry={() => void offer.refetch()}
        />
      )}
      {state === "signed_out" && (
        <Button
          asChild
          className="h-auto min-h-[44px]! w-full"
          variant="primary"
        >
          <a href={offerLoginUrl(id)}>{t("Sign in to claim")}</a>
        </Button>
      )}
      {state === "verify_email" && (
        <ResendVerification email={email} offerId={id} />
      )}
      {verification ??
        (state === "claimable" && (
          <Button
            className="h-auto min-h-[44px]! w-full"
            variant="primary"
            onClick={submit}
            isLoading={claim.isPending}
            disabled={waiting || offer.isFetching || claim.isPending}
          >
            {t("Claim")}
          </Button>
        ))}
      {receipt && !receipt.pending && (
        <Button asChild className="h-auto min-h-[44px]! w-full">
          <a href="/billing">{t("View balance")}</a>
        </Button>
      )}
    </section>
  );
}
