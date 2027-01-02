import { CmaConsentTerms, useCmaReview } from "./cma-consent";
import { cardSummary } from "@/lib/assistant/card-text";
import { WorkspaceDecision } from "./workspace-action";
import { scheduleDeadline } from "@/lib/schedule-deadline";
import { useCardTranslation } from "@/components/assistant/card-language";
import type { translateUi as translate } from "@/i18n/use-ui-translation";
import { AssistantLinkModal } from "./assistant-link-modals";
import { useCreateAssistantConnectLink } from "@/hooks/use-connect-links";
import { KeyServiceAccess } from "@/components/shared/key-service-access";
import { DecisionReceipt } from "./decision-receipt";
import { STATUS_CARD_MAX_W } from "@/lib/assistant/banner";
import { AuthoredSkillCard } from "./authored-skill-card";
import { AutomationUpdateReviewCard } from "./automation-update-review";
import { usePinnedDecisionCard } from "./decision-card-presentation";
import { ownerConfirmationBypassed } from "@/lib/assistant/pending-decisions";
import { DecisionCardActions } from "./decision-card-actions";
import { ToolImage } from "./blocks/tool-image";
import { DecisionReview } from "./decision-review";
import { useEffect, useState } from "react";
import { Check, RotateCcw, X } from "lucide-react";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_BOX } from "./ui/surfaces";
import { TimeLeft, URGENT_THRESHOLD_MS, remainingLabel } from "./blocks/approval-card";
import { cn } from "@/lib/utils";
import { actionRiskLabel, confirmationReason } from "@/lib/assistant/nyxbot-labels";
import { ComputerDecision } from "./workspace-computer";
import { StartLimitDecision } from "./workspace-start-limit";
import { RoleDecision } from "./workspace-roles";
import { LeaveDecision } from "./workspace-leave";
import { CmaDecision } from "./workspace-setup/cma-decision";
import type { NyxAgentAcknowledgement, NyxAgentAccessMode } from "@/schemas/assistant-nyxagent";

// Only the card's fixed labels are translated. Names, identifiers and
// preload paths are literal values from the original review.
function skillReview(translateUi: typeof translate, row: NyxAgentAcknowledgement) {
  if (row.kind !== "skills" && row.tool_name !== "nyxid__set_agent_skills") return;
  const [header = "", ...lines] = row.summary.split("\n");
  const selection = /^Skills for (.+) at revision (\d+):$/.exec(header);
  const proposal = /^Skill for (.+):$/.exec(header);
  if (!lines.length || (!selection && !proposal)) return;
  const heading = selection
    ? translateUi("Skills for {{agent}} · Revision {{revision}}", { agent: selection[1], revision: selection[2] })
    : translateUi("Requested skill for {{agent}}", { agent: proposal?.[1] });
  const details = lines.map((line) => {
    if (line === "Skill unavailable") return translateUi("Skill unavailable");
    if (line.startsWith("Skill unavailable @ ")) return translateUi("Skill unavailable @ {{version}}", { version: line.slice("Skill unavailable @ ".length) });
    if (line === "  Disabled") return translateUi("Disabled");
    if (line === "  Preload off") return translateUi("Preload off");
    if (line.startsWith("  Preload ")) return translateUi("Preload {{paths}}", { paths: line.slice("  Preload ".length) });
    if (line.startsWith("  Keep available preload files ")) return translateUi("Keep available preload files {{paths}}", { paths: line.slice("  Keep available preload files ".length) });
    return line.trimStart();
  });
  return {
    heading,
    summary: [heading, ...details].join("\n"),
    preview: <div className="my-2 break-words">
      {details.map((detail, i) => <p key={i} dir="auto" className={lines[i]?.startsWith("  ")
        ? "type-secondary text-muted-foreground" : "mt-2 type-row-title text-foreground"}>{detail}</p>)}
    </div>,
  };
}

function RequestDetails({ row }: { readonly row: NyxAgentAcknowledgement }) {
  const { t } = useCardTranslation();
  const ids = new Set([...(row.review_ids ?? []), ...(row.confirmation?.presentation?.identifiers ?? [])]);
  if (row.confirmation?.presentation) {
    for (const service of row.confirmation.key_request?.services ?? []) ids.add(service.slug);
  }
  const request = row.status === "pending" ? row.workspace_arguments : undefined;
  if (!ids.size && !request) return null;
  return <details className="my-2 break-words type-secondary text-muted-foreground">
    <summary className="cursor-pointer type-secondary-emphasis">{t("Details")}</summary>
    {ids.size > 0 && <ul>{[...ids].map(id => <li key={id}><code>{id}</code></li>)}</ul>}
    {request && <pre tabIndex={0} className="max-h-80 overflow-auto whitespace-pre-wrap [overflow-wrap:anywhere]">
      {request}
    </pre>}
  </details>;
}

function title(translateUi: typeof translate, row: NyxAgentAcknowledgement): string {
  const key = row.confirmation?.key_request;
  if (key) {
    return row.tool_name === "nyxid__request_key_rotation"
      ? translateUi("Prepare a replacement for “{{name}}”?", { name: key.name })
      : translateUi("Prepare the Agent Key “{{name}}”?", { name: key.name });
  }
  if (row.confirmation?.presentation?.lines.length) return cardSummary(row, translateUi);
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
  conversationId,
  onRequestAgain,
}: {
  readonly acknowledgement: NyxAgentAcknowledgement;
  readonly accessMode?: NyxAgentAccessMode;
  readonly deciding: boolean;
  readonly onRequestAgain?: () => void;
  readonly conversationId?: string;
  readonly onDecision: (choice: "allow" | "deny", acceptReducedScope?: boolean, consentReview?: string) => Promise<unknown>;
}) {
  const { t: translateUi, language } = useCardTranslation();
  const pinned = usePinnedDecisionCard();
  const [error, setError] = useState<string>();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const deadline = Date.parse(acknowledgement.expires_at);
    if (!["pending", "allowed"].includes(acknowledgement.status)) return;
    // A pending card shows the time left, so it ticks every 30 s; an allowed
    // action only needs to wake at its deadline.
    if (!Number.isFinite(deadline)) return;
    return scheduleDeadline(deadline, setNow, acknowledgement.status === "pending" ? 30_000 : undefined);
  }, [acknowledgement.expires_at, acknowledgement.status]);
  const expired = acknowledgement.decided_by !== "access_mode" &&
    (acknowledgement.status === "pending" || (acknowledgement.status === "allowed" && acknowledgement.kind === "action")) &&
    Date.parse(acknowledgement.expires_at) <= now;

  const creation = acknowledgement.confirmation?.mandatory === "cma_creation";
  const access = useCmaReview(conversationId, creation && !expired && acknowledgement.status === "pending" ? acknowledgement.id : undefined);
  const confirmationsBypassed = ownerConfirmationBypassed(acknowledgement, accessMode);
  if (acknowledgement.authored_skill) return <AuthoredSkillCard acknowledgement={acknowledgement} confirmationsBypassed={confirmationsBypassed} deciding={deciding} onDecision={onDecision} />;
  if (!expired && acknowledgement.status === "pending" && acknowledgement.tool_name === "nyxid__workspace_add_computer") {
    return <ComputerDecision proposal={acknowledgement.id} key={acknowledgement.id}
      disabled={deciding} deny={() => onDecision("deny")} />;
  }
  if (!expired && acknowledgement.status === "pending" && acknowledgement.tool_name === "nyxid__workspace_action") {
    return <WorkspaceDecision proposal={acknowledgement.id} key={acknowledgement.id}
      disabled={deciding} deny={() => onDecision("deny")} />;
  }
  if (!expired && acknowledgement.status === "pending" && acknowledgement.tool_name === "nyxid__workspace_role") {
    return <RoleDecision proposal={acknowledgement.id} key={acknowledgement.id}
      disabled={deciding} deny={() => onDecision("deny")} />;
  }
  if (!expired && acknowledgement.status === "pending" && acknowledgement.tool_name === "nyxid__workspace_settings") {
    return <StartLimitDecision proposal={acknowledgement.id} key={acknowledgement.id}
      disabled={deciding} deny={() => onDecision("deny")} />;
  }
  if (!expired && acknowledgement.status === "pending" && acknowledgement.tool_name === "nyxid__workspace_leave") {
    return <LeaveDecision proposal={acknowledgement.id} key={acknowledgement.id}
      disabled={deciding} deny={() => onDecision("deny")} />;
  }
  if (!expired && acknowledgement.status === "pending" &&
      (acknowledgement.tool_name === "nyxid__workspace_cma_link" || acknowledgement.tool_name === "nyxid__workspace_cma_end")) {
    return <CmaDecision id={acknowledgement.id} key={acknowledgement.id}
      disabled={deciding} deny={() => onDecision("deny")} />;
  }
  const key = acknowledgement.confirmation?.key_request;
  const request = acknowledgement.confirmation?.workspace_request;
  const message = request?.text ?? acknowledgement.confirmation?.workspace_message?.text;
  const workTitle = request?.title && <p dir="auto" className="mt-2 whitespace-pre-wrap break-words type-row-title">{request.title}</p>;
  const messagePreview = message && <>
    {workTitle}
    <blockquote dir="auto" className="my-3 whitespace-pre-wrap break-words border-l-2 border-line pl-3 type-body text-foreground">{message}</blockquote>
    {request?.criteria?.length ? <>
      <p className="type-secondary-emphasis">{translateUi("Acceptance criteria")}</p>
      <ul className="mb-3 list-disc space-y-1 pl-5 type-body">
        {request.criteria.map((criterion, index) => (
          <li key={index} dir="auto" className="whitespace-pre-wrap break-words">{criterion}</li>
        ))}
      </ul>
    </> : null}
  </>;
  const skills = skillReview(translateUi, acknowledgement);
  const label = skills?.heading ?? title(translateUi, acknowledgement);
  const routed = acknowledgement.decider === "orchestrator";
  if (acknowledgement.status !== "pending" || confirmationsBypassed || expired) {
    const row = expired && !confirmationsBypassed ? { ...acknowledgement, status: "expired" as const } : acknowledgement;
    const receiptSummary = row.tool_name === "nyxid__workspace_settings" ? translateUi("Change workspace limits")
      : row.tool_name === "nyxid__workspace_action" ? translateUi("Workspace action")
      : row.tool_name === "nyxid__workspace_role" ? translateUi("Change role")
      : row.tool_name === "nyxid__workspace_leave" ? translateUi("Leave workspace")
      : row.tool_name === "nyxid__workspace_add_computer" ? translateUi("Add an agent from your computer")
      : row.automation_update
      ? translateUi("Update automation: {{name}}", { name: row.automation_update.current.label })
      : key ? translateUi("Agent Key “{{name}}”", { name: key.name }) : skills?.summary;
    return <section lang={language} className={`${STATUS_CARD_MAX_W} ml-[30px] space-y-2`}>
      <DecisionReceipt acknowledgement={row} summary={receiptSummary}
        retired={confirmationsBypassed && acknowledgement.status === "pending"} />
      <RequestDetails row={row} />
      {messagePreview}
      {key?.services.length ? <KeyServiceAccess compact={!!row.confirmation?.presentation} services={key.services} t={translateUi} /> : null}
      {row.status === "allowed" && row.automation_update?.stale ? (
        <p role="alert" className="text-13 text-stop">
          {translateUi("This automation changed after this confirmation was requested. This approval can no longer be used.")}
        </p>
      ) : null}
      {row.status === "expired" && !confirmationsBypassed ? <>
        <p className="text-13 text-muted-foreground">{translateUi("This confirmation can no longer be allowed. Ask for a new request to retry.")}</p>
        {onRequestAgain ? <AssistantButton variant="quiet" disabled={deciding} onClick={onRequestAgain}><RotateCcw aria-hidden />{translateUi("Ask for a new confirmation")}</AssistantButton> : null}
      </> : null}
      {row.review_path ? <a className="type-row-title underline" href={row.review_path}>{translateUi("Open request")}</a> : null}
    </section>;
  }

  async function decide(choice: "allow" | "deny") {
    if (Date.parse(acknowledgement.expires_at) <= Date.now()) { setNow(Date.now()); return; }
    setError(undefined);
    try {
      if (choice === "allow" && creation) {
        if (!access.consent) return;
        await onDecision(choice, undefined, access.consent.review);
      } else {
        await onDecision(choice);
      }
    } catch (cause) {
      if (creation) access.refresh();
      setError(cause instanceof Error ? cause.message : "Could not save your decision. Try again.");
    }
  }

  if (acknowledgement.automation_update) {
    return (
      <AutomationUpdateReviewCard
        acknowledgement={acknowledgement}
        review={acknowledgement.automation_update}
        pinned={pinned}
        now={now}
        deciding={deciding}
        error={error}
        onDecision={(choice) => void decide(choice)}
      />
    );
  }

  const remainingMs = Date.parse(acknowledgement.expires_at) - now;
  // The same look as an approval card (DESIGN.md "Approval cards"): main
  // action first, then Deny, then the reassurance.
  const actions = <div className="flex flex-wrap items-center gap-2">
    <AssistantButton size="sm" disabled={deciding || (creation && !access.consent)} onClick={() => void decide("allow")}>
      <Check aria-hidden />{access.consent?.replaces_all ? translateUi("Allow only these") : translateUi("Allow")}
    </AssistantButton>
    <AssistantButton variant="deny" disabled={deciding} onClick={() => void decide("deny")}>
      <X aria-hidden />{translateUi("Deny")}</AssistantButton>
    <span className="type-body text-faint">{translateUi("Nothing happens until you decide.")}</span>
  </div>;
  const content = <>
      <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1 type-secondary-emphasis text-muted-foreground">
        <span>{routed ? translateUi("Requested from NyxBot") : translateUi("Waiting for your OK")}</span>
        <TimeLeft label={remainingLabel(translateUi, remainingMs)} urgent={remainingMs < URGENT_THRESHOLD_MS} />
      </div>
      <h3 className="mt-2.5 whitespace-pre-wrap break-words type-assistant-request-title-compact text-foreground">{label}</h3>
      <RequestDetails row={acknowledgement} />
      {creation && <div className="my-3">
        {access.consent ? <CmaConsentTerms consent={access.consent} t={translateUi} /> : access.failed ? <div role="alert">
          <p className="[overflow-wrap:anywhere]">{access.missing
            ? translateUi("CMA needs the {{service}} connection. Check it in Services, then refresh.", { service: access.missing })
            : translateUi("We couldn’t verify the services for this Sandbox. Refresh to review access.")}</p>
          <AssistantButton variant="quiet" onClick={access.refresh}>{translateUi("Refresh")}</AssistantButton>
        </div> : <p role="status">{translateUi("Loading…")}</p>}
      </div>}
      {messagePreview}
      {skills?.preview}
      {acknowledgement.confirmation?.image_publication ? <div className="mt-3"><PublicationPreview preview={acknowledgement.confirmation.image_publication} /></div> : null}
      {acknowledgement.confirmation ? (
        <p className="mt-1.5 break-words text-15 text-muted-foreground">
          <span
            className={cn(
              "font-medium",
              acknowledgement.confirmation.risk === "destructive"
                ? "text-stop"
                : acknowledgement.confirmation.risk === "sensitive"
                  ? "text-ask"
                  : "text-foreground",
            )}
          >
            {actionRiskLabel(acknowledgement.confirmation.risk, translateUi)}
          </span>
          {" · "}
          {confirmationReason(acknowledgement.confirmation, translateUi, acknowledgement.tool_name)}
        </p>
      ) : null}
      {key && (
        <div className="my-3.5 space-y-3 type-body text-muted-foreground">
          {key.services.length > 0 ? <>
            <KeyServiceAccess compact={!!acknowledgement.confirmation?.presentation} services={key.services} t={translateUi} />
            <p>{translateUi("This key lasts 90 days and has no machine access.")}</p>
          </> : <p>{translateUi("Issuing the replacement disables the old key immediately. Access and expiry stay the same.")}</p>}
          <p>{translateUi("Allowing prepares a private link. Only you can issue the key there.")}</p>
        </div>
      )}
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
      {!key && <p className="my-3.5 border-y border-line py-3 type-body text-muted-foreground">
        {creation ? translateUi("This creation runs once. The app permission lasts beyond this action.")
          : acknowledgement.kind === "skills"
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
      </p>}
      {acknowledgement.review_path ? <a className="mb-3.5 inline-block rounded-sm type-secondary-emphasis text-violet-deep underline underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep" href={acknowledgement.review_path}>{translateUi("Open request")}</a> : null}
      {error ? (
        <p role="alert" className="mb-3.5 type-body text-stop">
          {translateUi(error)}
        </p>
      ) : null}
      {acknowledgement.connect_own?.supported && acknowledgement.connect_own.service_slug ? (
        <div className="mb-3.5 space-y-2"><ConnectOwnAction slug={acknowledgement.connect_own.service_slug} /></div>
      ) : null}
  </>;
  const reviewText = message
    ? [label, request?.title, message, ...(request?.criteria ?? [])].filter(Boolean).join("\n")
    : skills?.summary ?? label;
  const longRequest = reviewText.length > 200 || reviewText.split("\n").length > 3;
  if ((pinned && (creation || acknowledgement.workspace_arguments || acknowledgement.review_ids?.length || acknowledgement.confirmation?.presentation?.identifiers.length || key?.services.length || acknowledgement.kind === "account" || longRequest)) || (request && longRequest)) {
    return <DecisionReview title={translateUi("Review action")} busy={deciding} onDeny={() => void decide("deny")} actions={actions}
      summary={<><p className="line-clamp-2 break-words">{label}</p>{workTitle}{error ? <p role="alert" className="text-destructive">{translateUi(error)}</p> : null}</>}
    ><div>{content}</div></DecisionReview>;
  }
  return <section lang={language} aria-label={label} className={pinned ? "p-4" : cn(ASSISTANT_BOX, STATUS_CARD_MAX_W, "ml-[30px] rounded-[18px] p-5")}>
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
    <AssistantButton variant="quiet" disabled={connect.isPending} onClick={() => {
      setError(undefined);
      void connect.mutateAsync({ serviceSlug: slug, personal: true }).then(setHref).catch((cause: unknown) => {
        setError(cause instanceof Error ? cause.message : "Could not create connection link.");
      });
    }}>{translateUi("Connect your own")}</AssistantButton>
    {error ? <p role="alert" className="type-body text-stop">{translateUi(error)}</p> : null}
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
