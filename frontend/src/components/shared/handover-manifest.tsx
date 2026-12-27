import { useState } from "react";
import { Button } from "@/components/ui/button";
import { ErrorBanner } from "@/components/shared/error-banner";
import { useHandoverDetail, useReconnect, type ReviewedScope } from "@/hooks/use-handovers";
import { Check, ExternalLink, Link2, LoaderCircle, Plug } from "lucide-react";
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
    case "connect_bot": return translateUi("Connect a new bot with your own account.");
    case "link_bot": return translateUi("The bot will be disconnected from the specialist and stay with the sender.");
    default: return translateUi("Reconnect this service and restore the required access.");
  }
}

function Scope({ scope }: { readonly scope: ReviewedScope | null }) {
  if (!scope) return translateUi("All operations");
  if (!scope.operations.length) return translateUi("No operations");
  return <ul>{scope.operations.map(({ rule, inputs }) =>
    <li key={JSON.stringify(rule)}><code>{rule.method} {rule.path_template}</code>
      {inputs != null && <code className="block break-all">{JSON.stringify(inputs)}</code>}
    </li>)}</ul>;
}

interface ReviewProps {
  readonly invitation: string;
  readonly slot: string;
  readonly names: Map<string, string>;
  readonly existing: boolean;
  readonly close: () => void;
}

function GrantReview({ invitation, slot, names, existing, close }: ReviewProps) {
  const { review, confirm } = useReconnect(invitation, slot);
  const data = review.data;
  if (confirm.isSuccess) return <span role="status" className="text-13"><Check className="inline size-4" /> {translateUi("Resolved")}</span>;
  const guest = { read: translateUi("Read"), use: translateUi("Use"), all: translateUi("All") };
  return <section className="space-y-2 border-l border-hairline pl-3 text-13">
    <h5 className="type-row-title">{translateUi("Review access")}</h5>
    {review.isPending && <LoaderCircle aria-label={translateUi("Loading")} className="size-4 animate-spin" />}
    {(review.error || confirm.error) && <p role="alert">{translateUi("Close this review and check the connection again.")}</p>}
    {data && <>
      <p><bdi>{data.slug}</bdi> · {translateUi("Destination")} · <bdi>{data.owner}</bdi></p>
      {data.dropped.map((id) => <p key={id}>{translateUi("No longer part of setup")} · <bdi>{names.get(id) ?? id}</bdi></p>)}
      {data.guest_policy_blocked && <p role="alert">{translateUi("Restoring guest restrictions requires organization specialist channel access.")}</p>}
      {data.unsupported && <p role="alert">{translateUi("This provider cannot confirm the required permissions. Hosted setup is unsupported.")}</p>}
      {!existing && data.blocked_by && <p role="alert"><bdi>{data.blocked_by}</bdi> · {translateUi("This connection blocks Connect. Finish or delete it, or use an existing connection.")}</p>}
      {data.grants.map((grant) => <div key={grant.specialist}>
        <bdi className="font-medium">{names.get(grant.specialist) ?? grant.specialist}</bdi>
        <div>{translateUi("Operations")} · <Scope scope={grant.operations} /></div>
        <div>{translateUi("Guest access")} · {guest[grant.guest_level]}</div>
        <div>{translateUi("Guest operations")} · <Scope scope={grant.guest_operations} /></div>
      </div>)}
      {data.automations.map((id) => <p key={id}>{translateUi("Automation")} · <bdi>{names.get(id) ?? id}</bdi></p>)}
      {existing && !data.choices.length && <p>{translateUi("No compatible connection is available.")}</p>}
      {existing ? data.choices.map((choice) => <div key={choice.id} className="space-y-1">
        {choice.existing.map((grant) => <p key={grant.specialist}>
          <bdi>{names.get(grant.specialist) ?? grant.specialist}</bdi> · {grant.broader
            ? translateUi("Existing access may be broader. It will stay unchanged.")
            : translateUi("Existing access already satisfies this grant. It will stay unchanged.")}
        </p>)}
        <Button type="button" size="sm" className="h-auto max-w-full whitespace-normal break-all"
          disabled={confirm.isPending || !!confirm.error || data.guest_policy_blocked}
          onClick={() => confirm.mutate({ version: choice.version, connection_id: choice.id })}>
          <Check className="size-4 shrink-0" /><span>{translateUi("Confirm connection")} · <bdi>{choice.key_label}</bdi> · <bdi>{choice.endpoint_label}</bdi></span>
        </Button>
      </div>) : <Button type="button" size="sm" disabled={confirm.isPending || !!confirm.error || !!data.blocked_by || data.unsupported || data.guest_policy_blocked}
        onClick={() => confirm.mutate({ version: data.version })}>
        <ExternalLink className="size-4" />{translateUi("Confirm and connect")}
      </Button>}
    </>}
    {confirm.isPending && <LoaderCircle className="inline size-4 animate-spin" aria-label={translateUi("Connecting")} />}
    <Button variant="ghost" type="button" size="sm" disabled={confirm.isPending} onClick={close}>{translateUi("Cancel")}</Button>
  </section>;
}

function ChecklistAction({ item, invitation, names }: {
  readonly item: HandoverAction;
  readonly invitation: string;
  readonly names: Map<string, string>;
}) {
  const [mode, setMode] = useState<"connect" | "existing">();
  if (item.resolved) return <span className="text-13"><Check className="inline size-4" /> {translateUi("Resolved")}</span>;
  if (item.href) return <a className="text-13 underline" href={item.href}>{translateUi("Open")} <ExternalLink className="inline size-3" /></a>;
  if (mode) return <GrantReview existing={mode === "existing"} invitation={invitation} slot={item.slot} names={names} close={() => setMode(undefined)} />;
  return <div className="flex flex-wrap gap-2">
    <Button type="button" size="sm" variant="outline" onClick={() => setMode("connect")}><Plug className="size-4" />{translateUi("Connect")}</Button>
    <Button type="button" size="sm" variant="outline" onClick={() => setMode("existing")}><Link2 className="size-4" />{translateUi("Use existing")}</Button>
  </div>;
}

export function Checklist({ actions, names, invitation }: {
  readonly invitation?: string;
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
      {items.map((item) => <div key={item.slot + item.action} className="space-y-1 text-13">
        <p>{!item.resolved && actionText(item.action)}{" "}
        {item.affected.map((id) => names.get(id) ?? id).join(", ")}
        </p>
        {invitation && item.resolved !== undefined && <ChecklistAction item={item} invitation={invitation} names={names} />}
      </div>)}
    </div>)}
  </section>;
}

export function AcceptedHandover({ receipt, reviewed }: {
  readonly receipt: HandoverReceipt;
  readonly reviewed?: HandoverManifest;
}) {
  useUiTranslation();
  const labels = new Map(reviewed?.items.map((i) => [i.slot, i.name]));
  const names = new Map(receipt.items.map((i) => [i.slot, labels.get(i.slot) ?? (i.destination_id ? `${kindLabel(i.kind)} · ${i.destination_id}` : kindLabel(i.kind))]));
  for (const item of receipt.items) if (item.destination_id) names.set(item.destination_id, labels.get(item.slot) ?? item.destination_id);
  return <details id={`handover-${receipt.invitation_id}`} className="space-y-3 text-14" open>
    <summary className="cursor-pointer type-row-title">
      {translateUi("Handover accepted")} · {receipt.invitation_id}
    </summary>
    <Checklist actions={receipt.checklist} names={names} invitation={receipt.invitation_id} />
  </details>;
}

function kindLabel(kind: string) {
  if (kind === "specialist") return translateUi("Specialist");
  if (kind === "channel_bot" || kind === "channel_bot_setup") return translateUi("Channel bot");
  if (kind === "automation") return translateUi("Automation");
  return translateUi("Connection");
}

export function ManifestView({ manifest, onToggle, disabled, takeover }: {
  readonly takeover?: boolean;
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
        {takeover && item.selected && (item.kind === "connection" || item.kind === "channel_bot") &&
          <span className="text-muted-foreground">{translateUi("Administrative takeover")}</span>}
      </Label>
      {!item.selected && <p className="text-13 text-muted-foreground">
        {item.kind === "automation" && item.parents.length > 0
          ? translateUi("This automation stays with the sender and needs another agent.")
          : takeover && manifest.checklist.some((a) => a.slot === item.slot && a.action === "reconnect") ? actionText("reconnect")
          : item.kind === "channel_bot" && (!takeover || item.parents.length) ? actionText("link_bot") : translateUi("Excluded from this handover")}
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

export function HandoverCounts({ counts }: { readonly counts: Readonly<Record<string, number>> }) {
  useUiTranslation();
  return <>{Object.entries(counts).map(([kind, count]) => `${kindLabel(kind)} × ${count}`).join(" · ")}</>;
}

interface OfferProps {
  readonly takeover?: boolean;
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
      <HandoverCounts counts={summary.counts} />
      {summary.has_required_actions && <> · {translateUi("Setup required")}</>}
    </p>}
    <details className="space-y-2" onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary className="cursor-pointer type-row-title">{translateUi("Review handover")}</summary>
      {open && <LiveHandover {...props} />}
    </details>
  </>;
}

function LiveHandover({ transfer, onAccept, disabled, takeover }: OfferProps) {
  useUiTranslation();
  const review = useHandoverDetail(transfer.invitation_id, onAccept ? "incoming" : "outgoing");
  if (review.error) return <ErrorBanner message={translateUi(review.error.message)} onRetry={review.refetch} />;
  const manifest = review.data;
  if (!manifest) return <p role="status">{translateUi("Loading…")}</p>;
  return <>
    <p className="text-13">{translateUi("Review instructions and memory choices. Automations arrive paused.")}</p>
    {onAccept && takeover && manifest.items.some((i) => i.selected && (i.kind === "connection" || i.kind === "channel_bot")) &&
      <p role="note" className="border-l-2 border-destructive pl-3 text-13">
        {translateUi("The former owner may still have access to these credentials and see your prompts or messages. Only accept credentials from someone you trust. Rotate each credential at the provider after accepting, before using it.")}
      </p>}
    {!takeover && manifest.items.some((i) => i.kind === "connection" && i.selected) && <p className="text-13">
      {translateUi("The sender can still see and use this credential at the provider and may see your prompts or messages. Only accept from someone you trust. Rotate the credential at the provider after accepting, before using it.")}
    </p>}
    <ManifestView manifest={manifest} takeover={takeover} />
    {onAccept && <Button disabled={disabled || review.isFetching || manifest.blocked} onClick={() => onAccept(manifest)}>
      {translateUi("Accept transfer")}
    </Button>}
  </>;
}
