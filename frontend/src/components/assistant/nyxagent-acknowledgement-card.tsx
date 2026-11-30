import { useCardTranslation } from "@/components/assistant/card-language";
import type { translateUi as translate } from "@/i18n/use-ui-translation";
import { AssistantLinkModal } from "./assistant-link-modals";
import { useCreateAssistantConnectLink } from "@/hooks/use-connect-links";
import { DecisionReceipt } from "./decision-receipt";
import { STATUS_CARD_MAX_W } from "@/lib/assistant/banner";
import { AuthoredSkillCard } from "./authored-skill-card";
import { usePinnedDecisionCard } from "./decision-card-presentation";
import { ownerConfirmationBypassed } from "@/lib/assistant/pending-decisions";
import { DecisionCardActions } from "./decision-card-actions";
import { ToolImage } from "./blocks/tool-image";
import { DecisionReview } from "./decision-review";
import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { actionRiskLabel, confirmationReason } from "@/lib/assistant/nyxbot-labels";
import type { NyxAgentAcknowledgement, NyxAgentAccessMode } from "@/schemas/assistant-nyxagent";

function title(translateUi: typeof translate, row: NyxAgentAcknowledgement): string {
  // A specialist's request that NyxBot decides.
  if (row.decider === "orchestrator") {
    if (row.kind === "service") {
      return translateUi("Allow this agent to use {{service}}?", {
        service: row.service_name ?? row.service_slug ?? translateUi("this service"),
      });
    }
    if (row.kind === "account") return translateUi("Allow this agent to read your NyxID account?");
    return translateUi("Confirm: {{summary}}", { summary: row.summary });
  }
  if (row.kind === "service")
    return translateUi("Allow this chat to use {{service}}?", {
      service: row.service_name ?? translateUi("this service"),
    });
  if (row.kind === "account") {
    return translateUi("Allow this chat to manage your NyxID account (keys, channel bots, services, nodes, approval settings)?");
  }
  return translateUi("Confirm: {{summary}}", { summary: row.summary });
}

export function NyxAgentAcknowledgementCard({
  acknowledgement,
  accessMode,
  deciding,
  onDecision,
  onRequestAgain,
}: {
  readonly acknowledgement: NyxAgentAcknowledgement;
  readonly accessMode?: NyxAgentAccessMode;
  readonly deciding: boolean;
  readonly onRequestAgain?: () => void;
  readonly onDecision: (choice: "allow" | "deny", acceptReducedScope?: boolean) => Promise<unknown>;
}) {
  const { t: translateUi, language } = useCardTranslation();
  const pinned = usePinnedDecisionCard();
  const [error, setError] = useState<string>();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const delay = Date.parse(acknowledgement.expires_at) - Date.now();
    if (delay <= 0 || delay > 2_147_483_647 || !["pending", "allowed"].includes(acknowledgement.status)) return;
    const timer = setTimeout(() => setNow(Date.now()), delay);
    return () => clearTimeout(timer);
  }, [acknowledgement.expires_at, acknowledgement.status]);
  const expired = acknowledgement.decided_by !== "access_mode" &&
    (acknowledgement.status === "pending" || (acknowledgement.status === "allowed" && acknowledgement.kind === "action")) &&
    Date.parse(acknowledgement.expires_at) <= now;

  const confirmationsBypassed = ownerConfirmationBypassed(acknowledgement, accessMode);
  if (acknowledgement.authored_skill) return <AuthoredSkillCard acknowledgement={acknowledgement} confirmationsBypassed={confirmationsBypassed} deciding={deciding} onDecision={onDecision} />;
  const label = title(translateUi, acknowledgement);
  const routed = acknowledgement.decider === "orchestrator";
  if (acknowledgement.status !== "pending" || confirmationsBypassed || expired) {
    const row = expired && !confirmationsBypassed ? { ...acknowledgement, status: "expired" as const } : acknowledgement;
    return <section lang={language} className={`${STATUS_CARD_MAX_W} ml-[30px] space-y-2`}>
      <DecisionReceipt acknowledgement={row}
        retired={confirmationsBypassed && acknowledgement.status === "pending"} />
      {row.status === "expired" && !confirmationsBypassed ? <>
        <p className="text-13 text-muted-foreground">{translateUi("This confirmation can no longer be allowed. Ask for a new request to retry.")}</p>
        {onRequestAgain ? <Button variant="outline" size="sm" disabled={deciding} onClick={onRequestAgain}>{translateUi("Ask for a new confirmation")}</Button> : null}
      </> : null}
      {row.review_path ? <a className="type-row-title underline" href={row.review_path}>{translateUi("Open request")}</a> : null}
    </section>;
  }

  async function decide(choice: "allow" | "deny") {
    if (Date.parse(acknowledgement.expires_at) <= Date.now()) { setNow(Date.now()); return; }
    setError(undefined);
    try {
      await onDecision(choice);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not save your decision. Try again.");
    }
  }

  const actions = <div className="flex flex-wrap justify-end gap-2">
    <Button variant="outline" disabled={deciding} onClick={() => void decide("deny")}>{translateUi("Deny")}</Button>
    <Button variant="primary" disabled={deciding} onClick={() => void decide("allow")}>{translateUi("Allow")}</Button>
  </div>;
  const content = <>
      {routed ? (
        <p className="type-group-label uppercase tracking-[1.5px] text-text-tertiary">{translateUi("Requested from NyxBot")}</p>
      ) : null}
      <p className="type-card-title text-foreground">{label}</p>
      {acknowledgement.confirmation?.image_publication ? <PublicationPreview preview={acknowledgement.confirmation.image_publication} /> : null}
      {acknowledgement.confirmation ? (
        <p className="text-13 text-muted-foreground">
          <span
            className={
              acknowledgement.confirmation.risk === "destructive"
                ? "font-medium text-destructive"
                : acknowledgement.confirmation.risk === "sensitive"
                  ? "font-medium text-warning"
                  : "font-medium text-foreground"
            }
          >
            {actionRiskLabel(acknowledgement.confirmation.risk, translateUi)}
          </span>
          {" · "}
          {confirmationReason(acknowledgement.confirmation, translateUi, acknowledgement.tool_name)}
        </p>
      ) : null}
      {/*
        Help is selected by kind first and by `routed` (NyxBot decides) after.
        The `skills` and `operations` kinds exist only for a specialist's
        routed request: a specialist you talk to directly raises no card and
        gets a plain missing-access result instead, so naming NyxBot on a routed
        card is accurate. A `skills` card without that routing (an unrouted row
        from an older replica) must not promise that NyxBot resolves it:
        allowing it attaches nothing and wakes nobody. Orchestrator-card help
        (the `routed` branch) is unchanged.
      */}
      <p className="text-14 text-muted-foreground">
        {acknowledgement.kind === "skills"
          ? routed
            ? translateUi("Allowing this proposal asks NyxBot to resolve the exact version. Adding or re-pinning the skill follows NyxBot's permission mode.")
            : translateUi("Allowing records your decision only; it attaches nothing by itself. Add the skill in the agent's Skills editor.")
          : acknowledgement.kind === "operations"
          ? translateUi("This changes the specialist's operations on every thread. Widening follows NyxBot's permission mode.")
          : routed
          ? <>{translateUi("NyxBot decides this specialist's request against what you asked for.")}{" "}
            {translateUi("You can decide it here instead; the agent resumes on its own.")}</>
          : acknowledgement.kind === "action"
            ? translateUi("This confirmation applies once, to this action only.")
            : translateUi("This permission applies to this chat only.")}
        {routed ? "" : translateUi(" Allowing lets the assistant continue as soon as it finishes its reply.")}
      </p>
      {acknowledgement.review_path ? <a className="type-row-title underline" href={acknowledgement.review_path}>{translateUi("Open request")}</a> : null}
      {error ? (
        <p role="alert" className="text-14 text-destructive">
          {translateUi(error)}
        </p>
      ) : null}
      {acknowledgement.connect_own?.supported && acknowledgement.connect_own.service_slug ? (
        <ConnectOwnAction slug={acknowledgement.connect_own.service_slug} />
      ) : null}
  </>;
  if (pinned && (acknowledgement.kind === "account" || label.length > 200 || label.split("\n").length > 3)) {
    return <DecisionReview title={translateUi("Review action")} busy={deciding} onDeny={() => void decide("deny")} actions={actions}
      summary={<><p className="line-clamp-2 break-words">{label}</p>{error ? <p role="alert" className="text-destructive">{translateUi(error)}</p> : null}</>}
    ><div className="space-y-3">{content}</div></DecisionReview>;
  }
  return <section lang={language} aria-label={label} className={pinned ? "space-y-3 p-4" : `${STATUS_CARD_MAX_W} ml-[30px] space-y-3 rounded-xl border border-border/50 bg-card p-4`}>
    {content}
    <DecisionCardActions>{actions}</DecisionCardActions>
  </section>;
}

function ConnectOwnAction({ slug }: { readonly slug: string }) {
  const { t: translateUi } = useCardTranslation();
  const [href, setHref] = useState<string | null>(null);
  const [error, setError] = useState<string>();
  const connect = useCreateAssistantConnectLink();
  return <>
    <Button variant="outline" disabled={connect.isPending} onClick={() => {
      setError(undefined);
      void connect.mutateAsync({ serviceSlug: slug, personal: true }).then(setHref).catch((cause: unknown) => {
        setError(cause instanceof Error ? cause.message : "Could not create connection link.");
      });
    }}>{translateUi("Connect your own")}</Button>
    {error ? <p role="alert" className="text-14 text-destructive">{translateUi(error)}</p> : null}
    <AssistantLinkModal href={href} onClose={() => setHref(null)} />
  </>;
}

function PublicationPreview({ preview }: { readonly preview: NonNullable<NonNullable<NyxAgentAcknowledgement["confirmation"]>["image_publication"]> }) {
  const endpoint = `/assistant/nyxagent/conversations/${encodeURIComponent(preview.conversation_id)}/attachments/${encodeURIComponent(preview.attachment_id)}`;
  return <div className="space-y-3">
    <p className="break-words font-medium">{preview.company_url ? <a href={preview.company_url} target="_blank" rel="noopener noreferrer" className="underline">{preview.company}</a> : preview.company}</p>
    <p className="whitespace-pre-wrap break-words">{preview.caption}</p>
    <ToolImage key={preview.attachment_id} image={{ id: preview.attachment_id, endpoint, contentType: preview.content_type, label: preview.label, origin: "user_upload" }} />
  </div>;
}
