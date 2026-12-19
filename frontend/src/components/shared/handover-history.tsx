import { useHandoverReceipts } from "@/hooks/use-handovers";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { AcceptedHandover } from "./handover-manifest";

export function HandoverHistory() {
  useUiTranslation();
  const receipts = useHandoverReceipts();
  if (!receipts.data?.length) return null;
  return <details className="space-y-3" open={window.location.hash.startsWith("#handover-") || undefined}>
    <summary className="cursor-pointer type-card-title">{translateUi("Accepted handovers")}</summary>
    {receipts.data.map((receipt) => <AcceptedHandover key={receipt.invitation_id} receipt={receipt} />)}
  </details>;
}
