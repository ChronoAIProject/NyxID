import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { toast } from "sonner";
import { AddCtaButton } from "@/components/shared/add-cta-button";
import { CopyableField } from "@/components/shared/copyable-field";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import {
  useAdminCreditPage,
  useSaveOffer,
} from "@/hooks/use-admin-credit-offers";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { offerUrl } from "@/lib/credit-offer-url";
import { formatCreditAmount } from "@/lib/credits";
import { formatDateTime } from "@/lib/utils";
import {
  adminOffersSchema,
  offerClaimsSchema,
  type AdminOffer,
} from "@/schemas/credit-offers";
import { OfferDialog, type OfferServices } from "./offer-dialog";

type Action =
  | { kind: "create" }
  | { kind: "edit" | "share" | "end" | "claims"; offer: AdminOffer };

export function CreditOffers(services: OfferServices) {
  const { t } = useUiTranslation();
  const page = useAdminCreditPage(adminOffersSchema);
  const { query } = page;
  const [action, setAction] = useState<Action>();
  const update = useSaveOffer();
  const labels = {
    draft: t("Draft"),
    active: t("Active"),
    paused: t("Paused"),
    ended: t("Ended"),
  };
  function change(offer: AdminOffer, state: "active" | "paused" | "ended") {
    update.mutate(
      { id: offer.id, version: offer.version, changes: { state } },
      {
        onSettled: () => {
          if (state === "ended") setAction(undefined);
        },
      },
    );
  }
  return (
    <section className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="type-body text-muted-foreground">
          {t("Share a link so each person can claim credits once.")}
        </p>
        <AddCtaButton
          label={t("Create offer")}
          onClick={() => setAction({ kind: "create" })}
        />
      </div>
      {query.isError && (
        <ErrorBanner
          message={t("Could not load offers.")}
          onRetry={() => void query.refetch()}
        />
      )}
      {update.isError && (
        <ErrorBanner
          message={t(
            "Could not update this offer. Check its current status and try again.",
          )}
        />
      )}
      {query.isPending && <Skeleton className="h-24" />}
      {query.data?.items.length === 0 && (
        <p className="rounded-lg border border-dashed border-border p-6 text-center type-body text-muted-foreground">
          {t("No offers yet.")}
        </p>
      )}
      {query.data?.items.map((offer) => (
        <article
          key={offer.id}
          className="space-y-3 rounded-xl border border-border/50 bg-card p-4 shadow-sm"
        >
          <div className="flex flex-wrap items-center gap-2">
            <h3 className="type-card-title [overflow-wrap:anywhere]">
              {offer.title}
            </h3>
            <Badge variant={offer.state === "active" ? "success" : "secondary"}>
              {labels[offer.state]}
            </Badge>
            <span className="ml-auto type-body-strong tabular-nums">
              {formatCreditAmount(offer.amount, 12)}
            </span>
          </div>
          <div className="flex flex-wrap justify-between gap-2 type-body text-muted-foreground">
            <p>
              {formatDateTime(offer.starts_at)} –{" "}
              {formatDateTime(offer.ends_at)}
            </p>
            <p>
              {t("Claims: {{used}} of {{maximum}}", {
                used: offer.count,
                maximum: offer.max_claims,
              })}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {offer.state !== "draft" && (
              <>
                <Button onClick={() => setAction({ kind: "share", offer })}>
                  {t("Share")}
                </Button>
                <Button onClick={() => setAction({ kind: "claims", offer })}>
                  {t("View claims")}
                </Button>
              </>
            )}
            {offer.state !== "ended" && (
              <>
                <Button
                  disabled={update.isPending}
                  onClick={() => setAction({ kind: "edit", offer })}
                >
                  {t("Edit")}
                </Button>
                <Button
                  disabled={update.isPending}
                  onClick={() =>
                    change(
                      offer,
                      offer.state === "active" ? "paused" : "active",
                    )
                  }
                >
                  {offer.state === "active" ? t("Pause") : t("Start")}
                </Button>
                {offer.state !== "draft" && (
                  <Button
                    variant="destructive"
                    disabled={update.isPending}
                    onClick={() => setAction({ kind: "end", offer })}
                  >
                    {t("End")}
                  </Button>
                )}
              </>
            )}
          </div>
        </article>
      ))}
      <Pagination {...page} />
      {action &&
        (action.kind === "create" || action.kind === "edit" ? (
          <OfferDialog
            {...services}
            offer={action.kind === "edit" ? action.offer : undefined}
            onClose={(saved) => {
              if (saved && action.kind === "create") page.first();
              setAction(undefined);
            }}
          />
        ) : (
          <Dialog
            open
            onOpenChange={(open) => {
              if (!open && !update.isPending) setAction(undefined);
            }}
          >
            <DialogContent>
              <DialogHeader>
                <DialogTitle className="[overflow-wrap:anywhere]">
                  {action.offer.title}
                </DialogTitle>
                <DialogDescription>
                  {action.kind === "claims"
                    ? t("Claims")
                    : action.kind === "share"
                      ? t("Share offer")
                      : t(
                          "This ends the offer permanently. People keep the credits they already claimed.",
                        )}
                </DialogDescription>
              </DialogHeader>
              {action.kind === "end" && (
                <DialogFooter>
                  <Button
                    variant="outline"
                    disabled={update.isPending}
                    onClick={() => setAction(undefined)}
                  >
                    {t("Cancel")}
                  </Button>
                  <Button
                    variant="destructive"
                    isLoading={update.isPending}
                    onClick={() => change(action.offer, "ended")}
                  >
                    {t("End offer")}
                  </Button>
                </DialogFooter>
              )}
              {action.kind === "claims" && <Claims id={action.offer.id} />}
              {action.kind === "share" && <Share id={action.offer.id} />}
            </DialogContent>
          </Dialog>
        ))}
    </section>
  );
}

export function Pagination({
  previous,
  next,
}: {
  previous?: () => void;
  next?: () => void;
}) {
  const { t } = useUiTranslation();
  if (!previous && !next) return null;
  return (
    <div className="flex justify-end gap-2">
      <Button variant="outline" disabled={!previous} onClick={previous}>
        {t("Previous")}
      </Button>
      <Button variant="outline" disabled={!next} onClick={next}>
        {t("Next")}
      </Button>
    </div>
  );
}

function Claims({ id }: { id: string }) {
  const { t } = useUiTranslation();
  const page = useAdminCreditPage(
    offerClaimsSchema,
    `/admin/credits/offers/${id}/claims`,
  );
  const { query } = page;
  return (
    <DialogBody className="space-y-4">
      {query.isPending && <Skeleton className="h-24" />}
      {query.isError && (
        <ErrorBanner
          message={t("Could not load claims.")}
          onRetry={() => void query.refetch()}
        />
      )}
      {query.data?.items.length === 0 && (
        <p className="type-body text-muted-foreground">{t("No claims yet.")}</p>
      )}
      <ul className="divide-y divide-border">
        {query.data?.items.map((claim) => (
          <li
            key={claim.id}
            className="flex flex-wrap justify-between gap-2 py-3 type-body"
          >
            <div className="min-w-0 [overflow-wrap:anywhere]">
              <p>{claim.user_name || claim.user_email || claim.user_id}</p>
              {claim.user_name && claim.user_email && (
                <p className="type-secondary text-muted-foreground">
                  {claim.user_email}
                </p>
              )}
            </div>
            <time
              dateTime={claim.claimed_at}
              className="type-secondary text-muted-foreground"
            >
              {formatDateTime(claim.claimed_at)}
            </time>
          </li>
        ))}
      </ul>
      <Pagination {...page} />
    </DialogBody>
  );
}

function Share({ id }: { id: string }) {
  const { t } = useUiTranslation();
  const url = offerUrl(id);
  const qr = useQuery({
    queryKey: ["offer-qr", url],
    queryFn: async () =>
      (await import("qrcode")).toDataURL(url, { width: 512 }),
    staleTime: Infinity,
  });
  async function copy(image: string) {
    try {
      await navigator.clipboard.write([
        new ClipboardItem({
          "image/png": new Blob(
            [
              Uint8Array.from(atob(image.slice(image.indexOf(",") + 1)), (c) =>
                c.charCodeAt(0),
              ),
            ],
            { type: "image/png" },
          ),
        }),
      ]);
      toast.success(t("QR code copied"));
    } catch {
      toast.error(t("Failed to copy"));
    }
  }
  return (
    <DialogBody className="space-y-4">
      <CopyableField label={t("Offer link")} value={url} />
      {qr.isError && (
        <ErrorBanner
          message={t("Could not create a QR code.")}
          onRetry={() => void qr.refetch()}
        />
      )}
      {qr.data && (
        <div className="flex flex-col items-center gap-3">
          <img
            src={qr.data}
            alt={t("Offer QR code")}
            className="w-64 max-w-full rounded-lg"
          />
          <Button onClick={() => void copy(qr.data)}>
            {t("Copy QR code")}
          </Button>
        </div>
      )}
    </DialogBody>
  );
}
