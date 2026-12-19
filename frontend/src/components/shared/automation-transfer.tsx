import { useState } from "react";
import { ArrowRightLeft, RefreshCw } from "lucide-react";
import { useOutgoingTransfers, useOwnershipTransferAuthorization } from "@/hooks/use-ownership-transfers";
import { MoreSentTransfers, SentTransfer } from "./ownership-transfer-actions";
import { useRotateTriggerSecret } from "@/hooks/use-triggers";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { useAuthStore } from "@/stores/auth-store";
import type { TriggerResponse } from "@/schemas/triggers";
import type { AutomationManifest, AutomationPolicyReset } from "@/types/ownership-transfers";
import { Button } from "@/components/ui/button";
import { OwnershipTransferDialog } from "./ownership-transfer-dialog";

const webhookNote = "Rotate the webhook secret and reconfigure the external sender with the new URL and secret.";
const agentNote = "Choose one of your own agents.";
const deliveryNote = "Chat delivery was cleared. Choose where to send results.";

function PolicyResets({ policies }: { readonly policies?: readonly AutomationPolicyReset[] }) {
  useUiTranslation();
  if (!policies?.length) return null;
  return (
    <span className="block space-y-1">
      {policies.includes("thread_policy") && (
        <span className="block">{translateUi("Webhook thread reset from Home to a dedicated thread.")}</span>
      )}
      {policies.includes("confirmation_policy") && (
        <span className="block">{translateUi("Webhook confirmations reset to the safe default of approval for every changing action.")}</span>
      )}
      <span className="block">{translateUi("You can choose again in the automation’s settings.")}</span>
    </span>
  );
}

export function AutomationReview({ manifest: a }: { readonly manifest: AutomationManifest }) {
  useUiTranslation();
  const s = a.schedule;
  return (
    <div className="space-y-2 break-words text-13">
      <p className="font-medium">{translateUi("Arrives paused. Review the instruction before turning it on.")}</p>
      <p>{translateUi("Instruction written by the sender")}</p>
      <blockquote className="whitespace-pre-wrap border-l-2 pl-3 [overflow-wrap:anywhere]" dir="auto">{a.instruction}</blockquote>
      {s && (
        <p>
          {s.kind === "cron" ? <bdi>{s.expression} · {s.timezone}</bdi>
            : s.kind === "at" ? s.at : <bdi>{translateUi("Every")} {s.amount} {translateUi(s.unit)} · {s.anchor}</bdi>}
          {s.start && <> · {translateUi("Start")} {s.start}</>}
          {s.end && <> · {translateUi("End")} {s.end}</>}
          {s.max_runs && <> · {translateUi("Maximum runs")} {s.max_runs}</>}
          {s.grace_seconds && <> · {translateUi("Grace period (seconds)")} {s.grace_seconds}</>}
          {" · "}{translateUi("Occurrences so far")} {a.occurrences} · {a.overlap === "queue" ? translateUi("Queue one") : translateUi("Skip")}
        </p>
      )}
      {a.webhook && <p>{translateUi("Webhook")} · {a.verification.header_name ?? a.verification.location} · {translateUi(webhookNote)}</p>}
      <PolicyResets policies={a.reset_policies} />
      <p>{a.thread_policy === "new" ? translateUi("New thread each run")
        : a.webhook || a.thread_policy === "dedicated" ? translateUi("One thread for this automation")
        : a.thread_policy === "home" ? translateUi("Home thread")
        : translateUi("Default (NyxBot home, specialist dedicated)")}</p>
      <p>{!a.webhook && a.confirmation_policy === "destructive" ? translateUi("Only destructive actions") : translateUi("Every changing action (recommended)")}</p>
      <p>{a.nyxbot ? translateUi("Targets the recipient’s NyxBot.") : a.choose_agent ? translateUi(agentNote)
        : translateUi("A specialist follows its completed transfer. Otherwise the recipient must choose an agent.")}</p>
      <p>{translateUi("Threads, setup links and run history stay with the sender.")}</p>
      <p>{a.chat_cleared ? translateUi(deliveryNote) : a.notification ? translateUi("Mobile push") : translateUi("Web thread")}</p>
      {a.connection && <p>{!a.connection_slug ? translateUi("The original connection is unavailable. Its reference is cleared. Review the instruction for service requirements.") : a.reconnect ? translateUi("Reconnect the service before turning on this automation.")
        : translateUi("Only a usable personal connection with the same slug is linked. Other references are cleared.")} <bdi>{a.connection_slug}</bdi></p>}
    </div>
  );
}

export function AutomationTransferAction({ row }: { readonly row: TriggerResponse }) {
  useUiTranslation();
  const actor = useAuthStore((state) => state.user?.id);
  const { data } = useOwnershipTransferAuthorization("automation", row.id, actor);
  const [open, setOpen] = useState(false);
  const outgoing = useOutgoingTransfers("automation", row.id);
  const resource = data?.can_transfer ? data.resource : null;
  if (!resource && !outgoing.data?.length) return null;
  return (
    <>
      {outgoing.data?.map((transfer) => <SentTransfer key={transfer.invitation_id} transfer={transfer} />)}
      <MoreSentTransfers query={outgoing} />
      {resource && <Button size="sm" variant="outline" onClick={() => setOpen(true)}>
        <ArrowRightLeft aria-hidden />{translateUi("Transfer ownership")}
      </Button>}
      {open && resource && <OwnershipTransferDialog resource={resource} kind="automation" onClose={() => setOpen(false)} />}
    </>
  );
}

export function AutomationTransferNote({ row }: { readonly row: TriggerResponse }) {
  useUiTranslation();
  const setup = row.transfer_setup;
  if (!setup) return null;
  return (
    <span className="block type-body text-ask">
      {setup.was_active ? translateUi("Paused after transfer. Previously on.") : translateUi("Paused after transfer. Previously off.")}
      {row.delivery.type === "assistant" && !row.delivery.agent_id && <> {translateUi(agentNote)}</>}
      {setup.choose_delivery && <> {translateUi(deliveryNote)}</>}
      {setup.connection_missing && <> {setup.connection_slug ? translateUi("Reconnect the service before turning on this automation.") : translateUi("The original connection is unavailable. Its reference is cleared. Review the instruction for service requirements.")} <bdi>{setup.connection_slug}</bdi></>}
      {setup.connection_missing && setup.handover_invitation && <> <a className="underline" href={`/orgs#handover-${encodeURIComponent(setup.handover_invitation)}`}>{translateUi("Reconnect checklist")}</a></>}
      <PolicyResets policies={setup.reset_policies} />
      {setup.rotate_webhook && <> {translateUi(webhookNote)}</>}
    </span>
  );
}

export function AutomationWebhookSetup({ row, onSecrets }: {
  readonly row: TriggerResponse;
  readonly onSecrets: (items: { label: string; value: string }[]) => void;
}) {
  useUiTranslation();
  const rotate = useRotateTriggerSecret();
  return (
    <>
      <Button size="sm" variant="outline" disabled={rotate.isPending} onClick={() => rotate.mutate(row.id, {
        onSuccess: ({ trigger, secret }) => {
          if (trigger.inbound_url) onSecrets([{ label: "Inbound URL", value: trigger.inbound_url }, { label: "Inbound secret", value: secret }]);
          rotate.reset();
        },
      })}>
        <RefreshCw aria-hidden />{translateUi("Rotate webhook secret")}
      </Button>
      {rotate.error && <p role="alert">{translateUi("Webhook rotation failed. Try again.")}</p>}
    </>
  );
}
