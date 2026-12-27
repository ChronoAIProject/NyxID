import { OfferedHandover } from "./handover-manifest";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog, DialogContent, DialogDescription, DialogFooter,
  DialogHeader, DialogTitle, DialogTrigger,
} from "@/components/ui/dialog";
import { useCloseTransfer, type useOutgoingTransfers } from "@/hooks/use-ownership-transfers";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { formatDateTime } from "@/lib/utils";
import type { OutgoingOwnershipTransfer } from "@/types/ownership-transfers";

export function CloseTransfer({
  transfer, action, disabled,
}: {
  readonly transfer: OutgoingOwnershipTransfer;
  readonly action: "decline" | "withdraw";
  readonly disabled?: boolean;
}) {
  useUiTranslation();
  const [open, setOpen] = useState(false);
  const close = useCloseTransfer(action);
  const declining = action === "decline";

  return (
    <Dialog open={open} onOpenChange={(next) => {
      if (close.isPending) return;
      close.reset();
      setOpen(next);
    }}>
      <DialogTrigger asChild>
        <Button variant="outline" disabled={disabled || close.isPending}>
          {declining ? translateUi("Decline") : translateUi("Withdraw")}
        </Button>
      </DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {declining ? translateUi("Decline transfer?") : translateUi("Withdraw transfer?")}
          </DialogTitle>
          <DialogDescription className="break-words">
            {translateUi("This closes the offer for {{resource}}. Ownership stays with the current owner.", {
              resource: transfer.resource_name,
            })}
          </DialogDescription>
        </DialogHeader>
        {close.error && <p role="alert" className="text-14 text-destructive">{translateUi(close.error.message)}</p>}
        <DialogFooter>
          <Button variant="outline" disabled={close.isPending} onClick={() => setOpen(false)}>
            {translateUi("Cancel")}
          </Button>
          <Button variant="primary" disabled={close.isPending} onClick={() => {
            close.mutate(transfer.invitation_id, {
              onSuccess: () => setOpen(false),
            });
          }}>
            {declining ? translateUi("Confirm decline") : translateUi("Confirm withdrawal")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export function MoreSentTransfers({ query }: { readonly query: ReturnType<typeof useOutgoingTransfers> }) {
  useUiTranslation();
  if (!query.hasNextPage) return null;
  return (
    <Button variant="outline" disabled={query.isFetching} onClick={() => void query.fetchNextPage()}>
      {translateUi("Show more")}
    </Button>
  );
}

export function SentTransfer({ transfer }: { readonly transfer: OutgoingOwnershipTransfer }) {
  useUiTranslation();
  return (
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div className="min-w-0 space-y-1 break-words text-13 text-muted-foreground">
        <p className="type-row-title text-foreground"><bdi>{transfer.resource_kind === "handover" ? translateUi("Handover") : transfer.resource_name}</bdi></p>
        {transfer.takeover_org_id && <>
          <p className="font-medium text-foreground">{translateUi("Administrative takeover")} · <bdi>{transfer.invitation_id}</bdi></p>
          <p>{translateUi("Organization {{org}} · Former member {{source}}", {
            org: transfer.takeover_org_id, source: transfer.previous_owner_user_id,
          })}</p>
        </>}
        <p>{translateUi("To {{recipient}}", { recipient: transfer.new_owner_user_id })}</p>
        <time dateTime={transfer.expires_at}>
          {translateUi("Expires {{date}}", { date: formatDateTime(transfer.expires_at) })}
        </time>
        {transfer.resource_kind === "handover" && <OfferedHandover transfer={transfer} takeover={!!transfer.takeover_org_id} />}
      </div>
      <CloseTransfer transfer={transfer} action="withdraw" />
    </div>
  );
}
