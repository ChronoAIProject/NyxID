import { useState } from "react";
import { Button } from "@/components/ui/button";
import { ErrorBanner } from "@/components/shared/error-banner";
import { useHandoverDetail } from "@/hooks/use-handovers";
import type { OutgoingOwnershipTransfer } from "@/types/ownership-transfers";
import { Label } from "@/components/ui/label";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import type { HandoverAction, HandoverItem, HandoverManifest, HandoverReceipt } from "@/types/ownership-transfers";
import { AutomationReview } from "./automation-transfer";
import { SpecialistReview } from "./specialist-transfer";

function actionText(action: string) {
  switch (action) {
    case "choose_agent": return translateUi("Choose an agent before enabling this automation.");
    case "rotate_webhook": return translateUi("Rotate the webhook and update the external sender.");
    case "verify_bot": return translateUi("Verify the bot and check its channel assignment.");
    case "link_bot": return translateUi("The bot will be disconnected from the specialist and stay with the sender.");
    default: return translateUi("Reconnect this service and restore the required access.");
  }
}

export function Checklist({ actions, names }: {
  readonly actions: readonly HandoverAction[];
  readonly names: Map<string, string>;
}) {
  useUiTranslation();
  if (!actions.length) return null;
  const groups = new Map<string, HandoverAction[]>();
  for (const item of actions) {
    const key = item.slug ?? names.get(item.slot) ?? (item.action === "reconnect" ? translateUi("Connection") : translateUi("Channel bot"));
    groups.set(key, [...(groups.get(key) ?? []), item]);
  }
  return <section className="space-y-2 break-words">
    <h4 className="type-row-title">{translateUi("Reconnect checklist")}</h4>
    {[...groups].map(([key, items]) => <div key={key}>
      <bdi className="font-medium">{key}</bdi>
      {items.map((item) => <p key={item.slot + item.action} className="text-13">
        {actionText(item.action)}{" "}
        {item.affected.map((id) => names.get(id) ?? id).join(", ")}
      </p>)}
    </div>)}
  </section>;
}

export function AcceptedHandover({ receipt, reviewed }: {
  readonly receipt: HandoverReceipt;
  readonly reviewed?: HandoverManifest;
}) {
  useUiTranslation();
  const labels = new Map(reviewed?.items.map((i) => [i.slot, i.name]));
  const names = new Map(receipt.items.map((i) => [i.slot, labels.get(i.slot) ?? `${kindLabel(i.kind)} · ${i.destination_id}`]));
  return <details className="space-y-3 text-14" open>
    <summary className="cursor-pointer type-row-title">
      {translateUi("Handover accepted")} · {receipt.invitation_id}
    </summary>
    <Checklist actions={receipt.checklist} names={names} />
  </details>;
}

function kindLabel(kind: string) {
  if (kind === "specialist") return translateUi("Specialist");
  if (kind === "channel_bot") return translateUi("Channel bot");
  if (kind === "automation") return translateUi("Automation");
  return translateUi("Connection");
}

export function ManifestView({ manifest, onToggle, disabled }: {
  readonly manifest: HandoverManifest;
  readonly onToggle?: (slot: string, checked: boolean) => void;
  readonly disabled?: boolean;
}) {
  useUiTranslation();
  const names = new Map(manifest.items.map((item) => [item.slot, item.name]));
  function row(item: HandoverItem) {
    return <div key={item.slot} className="space-y-1 break-words py-1">
      <Label className="flex items-center gap-2">
        {onToggle && item.kind !== "specialist" && <input type="checkbox" checked={item.selected}
          disabled={disabled || (!item.selected && item.blockers.length > 0)}
          onChange={(e) => onToggle(item.slot, e.target.checked)} />}
        <span>{kindLabel(item.kind)} · <bdi>{item.name}</bdi></span>
      </Label>
      {!item.selected && <p className="text-13 text-muted-foreground">
        {item.kind === "automation" && item.parents.length > 0
          ? translateUi("This automation stays with the sender and needs another agent.")
          : item.kind === "channel_bot" ? actionText("link_bot") : translateUi("Excluded from this handover")}
      </p>}
      {item.blockers.map((blocker, index) => <p key={index} role={item.selected ? "alert" : undefined} className="text-13 text-destructive">{translateUi(blocker)}</p>)}
      {item.selected && (item.specialist || item.automation) && <details>
        <summary className="cursor-pointer text-13">{translateUi("Review details")}</summary>
        {item.specialist && <SpecialistReview manifest={item.specialist} />}
        {item.automation && <AutomationReview manifest={item.automation} />}
      </details>}
    </div>;
  }
  return <div className="space-y-3 text-14">
    {manifest.blockers.map((reason) => <p key={reason} role="alert" className="text-13 text-destructive">{translateUi(reason)}</p>)}
    {manifest.items.filter((item) => item.parents.length === 0).map((item) => <div key={item.slot}>
      {row(item)}
      <div className="ml-3 border-l pl-3">
        {manifest.items.filter((child) => child.parents.includes(item.slot)).map(row)}
      </div>
    </div>)}
    <Checklist actions={manifest.checklist.filter((item) => item.action !== "link_bot")} names={names} />
  </div>;
}

interface OfferProps {
  readonly transfer: OutgoingOwnershipTransfer;
  readonly onAccept?: (manifest: HandoverManifest) => void;
  readonly disabled?: boolean;
}

export function OfferedHandover(props: OfferProps) {
  useUiTranslation();
  const [open, setOpen] = useState(false);
  const summary = props.transfer.handover_summary;
  return <>
    {summary && <p className="text-13 text-muted-foreground">
      {Object.entries(summary.counts).map(([kind, count]) => `${kindLabel(kind)} × ${count}`).join(" · ")}
      {summary.has_required_actions && <> · {translateUi("Setup required")}</>}
    </p>}
    <details className="space-y-2" onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary className="cursor-pointer type-row-title">{translateUi("Review handover")}</summary>
      {open && <LiveHandover {...props} />}
    </details>
  </>;
}

function LiveHandover({ transfer, onAccept, disabled }: OfferProps) {
  useUiTranslation();
  const review = useHandoverDetail(transfer.invitation_id, onAccept ? "incoming" : "outgoing");
  if (review.error) return <ErrorBanner message={translateUi(review.error.message)} onRetry={review.refetch} />;
  const manifest = review.data;
  if (!manifest) return <p role="status">{translateUi("Loading…")}</p>;
  return <>
    <p className="text-13">{translateUi("Review instructions and memory choices. Automations arrive paused.")}</p>
    {manifest.items.some((i) => i.kind === "connection" && i.selected) && <p className="text-13">
      {translateUi("The sender can still see and use this credential at the provider and may see your prompts or messages. Only accept from someone you trust. Rotate the credential at the provider after accepting, before using it.")}
    </p>}
    <ManifestView manifest={manifest} />
    {onAccept && <Button disabled={disabled || review.isFetching || manifest.blocked} onClick={() => onAccept(manifest)}>
      {translateUi("Accept transfer")}
    </Button>}
  </>;
}
