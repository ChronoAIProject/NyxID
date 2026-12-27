import { useHandoverReceipts, useTakeoverHistory } from "@/hooks/use-handovers";
import { Button } from "@/components/ui/button";
import { formatDateTime } from "@/lib/utils";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { AcceptedHandover, HandoverCounts } from "./handover-manifest";

export function HandoverHistory() {
  useUiTranslation();
  const receipts = useHandoverReceipts();
  const history = useTakeoverHistory();
  return <>
    {!!history.data?.length && <details className="space-y-3">
      <summary className="cursor-pointer type-card-title">{translateUi("Administrative handover history")}</summary>
      {history.data.map((notice, index) => <div key={index} className="break-words text-14">
        <p><bdi>{notice.organization}</bdi> · {formatDateTime(notice.at)} · {
          notice.outcome === "accepted" ? translateUi("Accepted") : notice.outcome === "offered" ? translateUi("Offered") : translateUi("Cancelled")
        }</p>
        <p>{translateUi("Admin")} · <bdi>{notice.admin}</bdi> · {translateUi("Recipient")} · <bdi>{notice.recipient}</bdi></p>
        <p><HandoverCounts counts={notice.counts} /></p>
      </div>)}
      {history.hasNextPage && <Button variant="outline" isLoading={history.isFetchingNextPage} onClick={() => void history.fetchNextPage()}>{translateUi("Load more")}</Button>}
    </details>}
    {!!receipts.data?.length && <details className="space-y-3" open={window.location.hash.startsWith("#handover-") || undefined}>
    <summary className="cursor-pointer type-card-title">{translateUi("Accepted handovers")}</summary>
    {receipts.data.map((receipt) => <AcceptedHandover key={receipt.invitation_id} receipt={receipt} />)}
  </details>}
  </>;
}
