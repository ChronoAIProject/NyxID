import { OfferedHandover, AcceptedHandover } from "./handover-manifest";
import { AutomationReview } from "./automation-transfer";
import type { HandoverManifest } from "@/types/ownership-transfers";
import { useState } from "react";
import { SpecialistReview } from "./specialist-transfer";
import { useAcceptTransfer, useIncomingTransfers, useOutgoingTransfers } from "@/hooks/use-ownership-transfers";
import { CloseTransfer, MoreSentTransfers, SentTransfer } from "./ownership-transfer-actions";
import { formatDateTime } from "@/lib/utils";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { ErrorBanner } from "@/components/shared/error-banner";
import { Button } from "@/components/ui/button";

export function IncomingOwnershipTransfers() {
  useUiTranslation();
  const [choices, setChoices] = useState<Record<string, Record<string, string>>>({});
  const [reviewed, setReviewed] = useState<{ id: string; manifest: HandoverManifest }>();
  const incoming = useIncomingTransfers();
  const outgoing = useOutgoingTransfers();
  const acceptTransfer = useAcceptTransfer();
  return (
    <>
      {acceptTransfer.data?.handover && <AcceptedHandover receipt={acceptTransfer.data.handover}
        reviewed={reviewed?.id === acceptTransfer.data.handover.invitation_id ? reviewed.manifest : undefined} />}
      {acceptTransfer.isPending && <p role="status">{translateUi("Accepting transfer…")}</p>}
      {acceptTransfer.data?.channels_paused && (
        <p role="alert" className="text-14">{translateUi("Transfer accepted. One or more bots are paused. Check Channel bots to reconnect them.")}</p>
      )}
      {incoming.error && <ErrorBanner message={incoming.error.message} onRetry={incoming.refetch} />}
      {incoming.data && incoming.data.length > 0 && (
        <section className="space-y-3">
          <h2 className="type-card-title">{translateUi("Incoming ownership transfers")}</h2>
          {incoming.data.map((transfer) => (
            <div key={transfer.invitation_id} className="space-y-2 rounded-lg border p-3">
              <h3 className="type-row-title">{transfer.resource_kind === "handover" ? translateUi("Handover") : transfer.resource_name}</h3>
              {transfer.takeover_admin && <p className="break-words font-medium">
                {translateUi("Administrative takeover from a former member, initiated by {{admin}}.", { admin: transfer.takeover_admin })}
              </p>}
              <p className="text-13 text-muted-foreground">
                {transfer.resource_kind === "handover" ? translateUi("Handover") : transfer.resource_kind === "automation" ? translateUi("Automation") : transfer.resource_kind === "connection" ? translateUi("Connection") : transfer.resource_kind === "service" ? translateUi("Service") : transfer.resource_kind === "specialist" ? translateUi("Specialist") : translateUi("Channel bot")} · {transfer.resource_id}
              </p>
              <p className="break-words">{translateUi("From {{sender}} to {{recipient}}", {
                sender: transfer.previous_owner_user_id, recipient: transfer.new_owner_user_id,
              })}</p>
              <time className="text-13 text-muted-foreground" dateTime={transfer.expires_at}>
                {translateUi("Expires {{date}}", { date: formatDateTime(transfer.expires_at) })}
              </time>
              {(transfer.resource_kind === "handover" || transfer.resource_kind === "automation" || transfer.resource_kind === "connection" || transfer.resource_kind === "specialist") && (
                <p className="break-words font-medium">
                  <bdi>{transfer.sender_display_name}</bdi>{" "}
                  <bdi>{transfer.sender_email}</bdi>
                </p>
              )}
              {transfer.resource_kind === "connection" && (
                <>
                  <p>{translateUi("Accepting creates a connection with this exact slug and the sender’s app credential. Access grants stay with the sender.")}</p>
                  <p role="note" className="border-l-2 border-destructive pl-3 text-13">
                    {translateUi("The sender can still see and use this credential at the provider and may see your prompts or messages. Only accept from someone you trust. Rotate the credential at the provider after accepting, before using it.")}
                  </p>
                </>
              )}
              {transfer.routes_to_retire > 0 && <p>{translateUi("Routes to retire: {{count}}", { count: transfer.routes_to_retire })}</p>}
              {transfer.resource_kind === "handover" && <OfferedHandover transfer={transfer} takeover={!!transfer.takeover_admin} disabled={acceptTransfer.isPending}
                onAccept={(manifest) => {
                  setReviewed({ id: transfer.invitation_id, manifest });
                  acceptTransfer.mutate(transfer.invitation_id);
                }} />}
              {transfer.automation && <AutomationReview manifest={transfer.automation} />}
              {transfer.specialist && (
                <SpecialistReview manifest={transfer.specialist} disabled={acceptTransfer.isPending}
                  mappings={choices[transfer.invitation_id] ?? {}}
                  onChange={(mappings) => setChoices((current) => ({ ...current, [transfer.invitation_id]: mappings }))} />
              )}
              {transfer.blockers?.map((reason, index) => (
                <p key={index} role="alert" className="text-13 text-destructive">{translateUi(reason)}</p>
              ))}
              <div className="flex flex-wrap gap-2">
                {transfer.resource_kind !== "handover" && <Button disabled={acceptTransfer.isPending || Boolean(transfer.blockers?.length) ||
                  (transfer.resource_kind === "automation" && !transfer.automation) ||
                  (transfer.resource_kind === "specialist" && !transfer.specialist)} onClick={() => {
                  acceptTransfer.mutate(transfer.specialist ? { id: transfer.invitation_id, grant_mappings: choices[transfer.invitation_id] ?? {} } : transfer.invitation_id);
                }}>{translateUi("Accept transfer")}</Button>}
                <CloseTransfer transfer={transfer} action="decline" disabled={acceptTransfer.isPending} />
              </div>
            </div>
          ))}
        </section>
      )}
      {acceptTransfer.error && <p role="alert">{acceptTransfer.error.message}</p>}
      {outgoing.error && <ErrorBanner message={outgoing.error.message} onRetry={outgoing.refetch} />}
      {outgoing.data && outgoing.data.length > 0 && (
        <section className="space-y-3">
          <h2 className="type-card-title">{translateUi("Sent")}</h2>
          {outgoing.data.map((transfer) => (
            <div key={transfer.invitation_id} className="rounded-lg border p-3">
              <SentTransfer transfer={transfer} />
            </div>
          ))}
          <MoreSentTransfers query={outgoing} />
        </section>
      )}
    </>
  );
}
