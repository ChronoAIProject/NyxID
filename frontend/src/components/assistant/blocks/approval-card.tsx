import { useCardTranslation } from "@/components/assistant/card-language";
import type { translateUi as translate } from "@/i18n/use-ui-translation";
import { ExecutionPermissionCard } from "./execution-permission-card";
import { usePinnedDecisionCard } from "../decision-card-presentation";
import { DecisionCardActions } from "../decision-card-actions";
import { DecisionReview } from "../decision-review";
import { useEffect, useRef, useState } from "react";
import { Ban, Bot, Check, Clock3, Loader2, RotateCcw, X } from "lucide-react";
import { ServiceIcon } from "@/components/service-icon";
import { AssistantButton } from "../ui/button";
import { ASSISTANT_BOX } from "../ui/surfaces";
import type { ApprovalKind } from "@/lib/assistant/approvals";
import { cn } from "@/lib/utils";
import { formatApprovalHeadline } from "@/lib/approval-labels";
import type {
  ApprovalCardContentBlock,
  ApprovalDecision,
} from "@/types/assistant";

const CLICK_THROTTLE_MS = 750;
/** Under this much time left, the countdown turns from amber to red. */
export const URGENT_THRESHOLD_MS = 5 * 60_000;

/**
 * Time left in the Approvals list's words ("14 min left", "2 h left"). A
 * per-request card counts down in seconds, since its window is short and the
 * card ticks every second. Under a minute the others say so plainly.
 */
export function remainingLabel(translateUi: typeof translate, remainingMs: number, perRequest = false): string {
  // NaN when the server didn't send a parseable expiry (e.g. an older
  // backend without expires_at on the listing) — omit the countdown.
  if (Number.isNaN(remainingMs)) return "";
  if (remainingMs <= 0) return translateUi("Waiting for the server");
  if (perRequest) return translateUi("Approve within {{seconds}} seconds", { seconds: Math.ceil(remainingMs / 1000) });
  if (remainingMs < 60_000) return translateUi("Less than a minute left");
  const minutes = Math.ceil(remainingMs / 60_000);
  if (minutes < 60) return translateUi("{{count}} min left", { count: minutes });
  const hours = Math.round(minutes / 60);
  if (hours < 48) return translateUi("{{count}} h left", { count: hours });
  return translateUi("{{count}} days left", { count: Math.round(hours / 24) });
}

function grantDurationLabel(translateUi: typeof translate, seconds: number | null): string {
  if (seconds === null) return translateUi("grant");
  if (seconds < 3600) return translateUi("{{minutes}} min", { minutes: Math.round(seconds / 60) });
  if (seconds < 86_400) return translateUi("{{hours}} h", { hours: Math.round(seconds / 3600) });
  return translateUi("{{days}} d", { days: Math.round(seconds / 86_400) });
}

function approvalBody(block: ApprovalCardContentBlock, translateUi: typeof translate) {
  const template = block.body_template;
  switch (template?.kind) {
    case "approval":
      return translateUi("The assistant is requesting your approval to continue.");
    case "tool":
      return translateUi("The assistant wants to run {{tool}}.", { tool: template.tool });
    case "target":
      return template.action
        ? translateUi("{{action}} on {{target}}", { action: template.action, target: template.target })
        : translateUi("on {{target}}", { target: template.target });
    default:
      return block.body;
  }
}

/** "What kind" in plain words (DESIGN.md "Approval cards"). */
const KIND_LABEL: Record<ApprovalKind, string> = {
  look: "Only looks",
  change: "Makes a change",
  undo: "Can't be undone",
};

/** How the card is framed: inside a chat ("Waiting for your OK") or on the Approvals page ("… is asking"). */
export type ApprovalCardVariant = "chat" | "page";

/** The box every approval card state shares: no header strip, one lifted surface. */
function cardFrame(variant: ApprovalCardVariant) {
  return variant === "page"
    ? cn(ASSISTANT_BOX, "w-full rounded-[22px] p-5")
    : cn(ASSISTANT_BOX, "max-w-[560px] rounded-[18px] p-5");
}

/** Up to two initials from a requester label such as "claude-code-agent" → "CC". */
function initials(label: string): string {
  const words = label.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  const letters = (words.length > 1 ? [words[0]!, words[1]!] : [words[0] ?? ""]).map((word) => [...word][0] ?? "");
  return letters.join("").toUpperCase() || "?";
}

/** Initials from the requester's label, or a plain bot mark when the request has no label. */
function RequesterAvatar({ label }: { readonly label: string | null }) {
  return (
    <span aria-hidden="true" className="grid size-8 shrink-0 place-items-center rounded-full bg-lilac-soft type-avatar-initials text-violet-deep">
      {label ? initials(label) : <Bot className="size-4" />}
    </span>
  );
}

/** Time left, amber while there is time and red once it is short. */
export function TimeLeft({ label, urgent }: { readonly label: string; readonly urgent: boolean }) {
  if (!label) return null;
  return (
    <span className={cn("ml-auto inline-flex items-center gap-1.5 whitespace-nowrap tabular-nums type-row-title", urgent ? "text-stop" : "text-ask")}>
      <span aria-hidden="true" className={cn("size-[7px] shrink-0 rounded-full", urgent ? "bg-stop" : "bg-ask-dot")} />
      {label}
    </span>
  );
}

/** Where / Uses / What kind: three facts that scan on their own. */
function Facts({
  block,
  serviceName,
  requester,
  kind,
  variant,
}: {
  readonly block: ApprovalCardContentBlock;
  readonly serviceName?: string;
  readonly requester: string | null;
  readonly kind?: ApprovalKind | null;
  readonly variant: ApprovalCardVariant;
}) {
  const { t: translateUi } = useCardTranslation();
  // Chat blocks are built from live payloads, so a missing slug or key must not break the card.
  const slug = typeof block.service_slug === "string" ? block.service_slug.trim() : "";
  const where = serviceName?.trim() || slug;
  // On the Approvals page the top line already names the requester; when the key is that same name, say it once.
  const key = typeof block.agent_key_prefix === "string" ? block.agent_key_prefix.trim() : "";
  const uses = key === requester ? "" : key;
  // A fact the request does not carry is left out rather than shown empty.
  if (!where && !uses && !kind) return <div className={variant === "page" ? "h-[18px]" : "h-3.5"} />;
  return (
    <dl className={cn("grid grid-cols-3 gap-3 border-y border-line", variant === "page" ? "my-[18px] py-3.5" : "my-3.5 py-3")}>
      {where ? (
        <div className="min-w-0">
          <dt className="mb-1 type-secondary-emphasis text-faint">{translateUi("Where")}</dt>
          <dd className="flex min-w-0 items-center gap-1.5 type-body text-foreground">
            {slug ? <ServiceIcon slug={`api-${slug}`} size="xs" /> : null}
            <span className="min-w-0 break-words">{where}</span>
          </dd>
        </div>
      ) : null}
      {uses ? (
        <div className="min-w-0">
          <dt className="mb-1 type-secondary-emphasis text-faint">{translateUi("Uses")}</dt>
          <dd className="min-w-0 break-words type-body text-foreground">{uses}</dd>
        </div>
      ) : null}
      {kind ? (
        <div className="min-w-0">
          <dt className="mb-1 type-secondary-emphasis text-faint">{translateUi("What kind")}</dt>
          <dd>
            <span className={cn("inline-flex h-[26px] items-center whitespace-nowrap rounded-full px-2.5 type-secondary", kind === "undo" ? "bg-stop-soft text-stop" : "bg-overlay-strong text-muted-foreground")}>
              {translateUi(KIND_LABEL[kind])}
            </span>
          </dd>
        </div>
      ) : null}
    </dl>
  );
}

const DECIDED_STYLE: Record<
  ApprovalDecision,
  { icon: string; title: string }
> = {
  approved: { icon: "text-done", title: "Approved" },
  denied: { icon: "text-stop", title: "Request denied" },
  expired: { icon: "text-faint", title: "Request expired" },
  cancelled: { icon: "text-faint", title: "Request cancelled" },
};

function DecidedIcon({ decision }: { readonly decision: ApprovalDecision }) {
  const className = cn("mt-0.5 size-3.5 shrink-0", DECIDED_STYLE[decision].icon);
  switch (decision) {
    case "approved":
      return <Check aria-hidden className={className} />;
    case "denied":
      return <X aria-hidden className={className} />;
    case "expired":
      return <Clock3 aria-hidden className={className} />;
    case "cancelled":
      return <Ban aria-hidden className={className} />;
  }
}

function AgentNoteLine({
  note,
  className,
}: {
  readonly note: string;
  readonly className?: string;
}) {
  const { t: translateUi } = useCardTranslation();
  return (
    <p className={className ?? "mt-1.5 type-secondary text-faint"}>
      <span className="font-medium text-muted-foreground">{translateUi("Agent's note")}</span>
      {": "}
      <span className="break-words">{note}</span>
    </p>
  );
}

function RawRequestDetails({
  rawRequest,
  className,
}: {
  readonly rawRequest: string;
  readonly className?: string;
}) {
  const { t: translateUi } = useCardTranslation();
  return (
    <details className={className ?? "mt-2"}>
      <summary className="inline-flex min-h-6 cursor-pointer select-none items-center gap-1 type-secondary text-faint hover:text-foreground">
        {translateUi("Details")}
      </summary>
      <code className="mt-1 block break-all rounded-lg border border-line bg-overlay px-2.5 py-1.5 font-mono text-12 text-muted-foreground">
        {rawRequest}
      </code>
    </details>
  );
}

function ReviewLink({ href }: { readonly href: string }) {
  const { t: translateUi } = useCardTranslation();
  return (
    <a
      className="inline-block rounded-sm type-secondary-emphasis text-violet-deep underline underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep"
      href={href}
    >
      {translateUi("Open Approvals")}
    </a>
  );
}

function DecidedCard({
  block,
  onRequestAgain,
  disabled,
  reviewPath,
}: {
  readonly block: ApprovalCardContentBlock;
  readonly onRequestAgain?: () => void;
  readonly disabled?: boolean;
  readonly reviewPath?: string;
}) {
  const { t: translateUi, language } = useCardTranslation();
  const decision = block.decision;
  if (decision === null) return null;
  const style = DECIDED_STYLE[decision];
  const headline = formatApprovalHeadline({
    serviceName: block.service_name,
    presentation: block.presentation,
    fallback: approvalBody(block, translateUi),
  });
  const rawRequest = block.presentation?.raw_request?.trim() || null;
  const agentNote = block.presentation?.agent_note?.trim() || null;
  const showNothingSent =
    decision === "denied" ||
    (decision === "expired" && block.approval_mode === "per_request");

  return (
    <div lang={language} role="status" className="max-w-[560px] space-y-1.5">
      <p className="flex items-start gap-1.5 type-secondary text-muted-foreground">
        <DecidedIcon decision={decision} />
        <span className="min-w-0 flex-1 break-words">
          <span className="font-medium text-foreground">{translateUi(style.title)}</span>
          {" · "}
          <span>{headline}</span>
          {block.decision_channel ? (
            <>
              {" · "}
              <span className="text-faint">
                {translateUi("via {{channel}}", { channel: block.decision_channel })}
              </span>
            </>
          ) : null}
          {showNothingSent ? (
            <>
              {" · "}
              <span className="text-faint">{translateUi("Nothing was sent.")}</span>
            </>
          ) : null}
          {reviewPath ? (
            <>
              {" · "}
              <a
                className="rounded-sm text-violet-deep underline underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep"
                href={reviewPath}
              >
                {translateUi("Open Approvals")}
              </a>
            </>
          ) : null}
        </span>
      </p>
      {agentNote ? <AgentNoteLine note={agentNote} className="pl-5 type-secondary text-faint" /> : null}
      {rawRequest ? <RawRequestDetails rawRequest={rawRequest} className="pl-5" /> : null}
      {decision === "expired" && onRequestAgain ? (
        <div className="pl-5">
          <AssistantButton variant="quiet" disabled={disabled} onClick={onRequestAgain}>
            <RotateCcw aria-hidden />{translateUi("Ask for a new confirmation")}</AssistantButton>
        </div>
      ) : null}
    </div>
  );
}

function SubmittedCard({
  block,
  variant,
}: {
  readonly block: ApprovalCardContentBlock;
  readonly variant: ApprovalCardVariant;
}) {
  const { t: translateUi, language } = useCardTranslation();
  const pinned = usePinnedDecisionCard();
  if (!block.decision_submission) return null;
  return (
    <section lang={language} className={pinned ? "p-4" : cardFrame(variant)}>
      <div className="flex items-center gap-2 type-body-strong text-foreground">
        <Loader2 aria-hidden className="size-4 shrink-0 animate-spin text-ask" />{translateUi("Decision sent")}</div>
      <p className="mt-2 break-words type-body text-muted-foreground">
        {approvalBody(block, translateUi)}
      </p>
      <p className="mt-1.5 type-secondary text-faint">{block.decision_submission === "approved"
        ? translateUi("Waiting for the committed approved decision.")
        : translateUi("Waiting for the committed denied decision.")}</p>
    </section>
  );
}

function LegacyApprovalCard({
  block,
  disabled = false,
  onDecide,
  onRequestAgain,
  reviewPath,
  variant = "chat",
  serviceName,
  requester,
  kind,
}: {
  readonly block: ApprovalCardContentBlock;
  readonly disabled?: boolean;
  readonly onRequestAgain?: () => void;
  readonly reviewPath?: string;
  readonly onDecide: (approved: boolean) => Promise<void> | void;
  /** "page" on the Approvals page; "chat" (the default) everywhere else. */
  readonly variant?: ApprovalCardVariant;
  /** The service's display name for "Where"; the slug is shown when absent. */
  readonly serviceName?: string;
  /** Who asked, for the page's "… is asking" line. */
  readonly requester?: string | null;
  /** "What kind", when the request says. The fact is left out when unknown. */
  readonly kind?: ApprovalKind | null;
}) {
  const { t: translateUi, language } = useCardTranslation();
  const pinned = usePinnedDecisionCard();
  const [pendingAction, setPendingAction] = useState<"approve" | "deny" | null>(
    null,
  );
  const [now, setNow] = useState(Date.now());
  const lastClick = useRef(Number.NEGATIVE_INFINITY);

  const deadline = Date.parse(block.expires_at);
  const perRequest = block.approval_mode === "per_request";
  const pending = block.decision === null && !block.decision_submission && now < deadline;
  useEffect(() => {
    if (!pending) return;
    const interval = perRequest ? 1000 : 30_000;
    let timer: ReturnType<typeof setTimeout>;
    const schedule = () => {
      timer = setTimeout(() => {
        const current = Date.now();
        setNow(current);
        if (current < deadline) schedule();
      }, Math.min(interval, Math.max(0, deadline - Date.now())));
    };
    schedule();
    return () => clearTimeout(timer);
  }, [pending, perRequest, deadline]);

  async function decide(approved: boolean) {
    const clickedAt = Date.now();
    if (
      Date.parse(block.expires_at) <= clickedAt ||
      block.decision !== null ||
      block.decision_submission != null ||
      block.decision_destination === "originating_owner_chat" ||
      disabled ||
      pendingAction !== null ||
      clickedAt - lastClick.current < CLICK_THROTTLE_MS
    ) {
      return;
    }
    lastClick.current = clickedAt;
    setPendingAction(approved ? "approve" : "deny");
    try {
      await onDecide(approved);
    } catch {
      // Delivery failures surface via the mutation's own error toast; the
      // card only needs to re-enable its buttons. Swallowing here also
      // keeps the fire-and-forget click handler from raising an
      // unhandled rejection.
    } finally {
      setPendingAction(null);
    }
  }

  if (block.decision !== null) {
    return (
      <DecidedCard
        block={block}
        onRequestAgain={block.decision_destination === "originating_owner_chat" ? undefined : onRequestAgain}
        disabled={disabled}
        reviewPath={reviewPath}
      />
    );
  }
  if (block.decision_submission) {
    return <SubmittedCard block={block} variant={variant} />;
  }

  const headline = formatApprovalHeadline({
    serviceName: block.service_name,
    presentation: block.presentation,
    fallback: approvalBody(block, translateUi),
  });
  const rawRequest = block.presentation?.raw_request?.trim() || null;
  const agentNote = block.presentation?.agent_note?.trim() || null;

  const remainingMs = new Date(block.expires_at).getTime() - now;
  const expired = remainingMs <= 0;
  const urgent = expired || remainingMs < URGENT_THRESHOLD_MS;
  const busy = pendingAction !== null;
  const page = variant === "page";
  const who = requester?.trim() || null;

  if (block.decision_destination === "originating_owner_chat") {
    if (deadline <= now) {
      return <DecidedCard block={{ ...block, decision: "expired" }} disabled={disabled} reviewPath={reviewPath} />;
    }
    return <section lang={language} className={pinned ? "p-4" : cardFrame(variant)}>
      <h3 className={cn("break-words text-foreground", page ? "type-assistant-request-title" : "type-assistant-request-title-compact")}>
        {translateUi("Decide in the original owner chat")}
      </h3>
      <p className="mt-2 break-words type-body text-muted-foreground">{headline}</p>
      {agentNote ? <AgentNoteLine note={agentNote} /> : null}
      {rawRequest ? <RawRequestDetails rawRequest={rawRequest} /> : null}
      <Facts block={block} serviceName={serviceName ?? block.service_name} requester={page ? who : null} kind={kind} variant={variant} />
      <p className="mt-3 type-secondary text-muted-foreground">
        {translateUi(Number.isFinite(deadline) ? "Review this request in your original private chat with NyxBot." : "Waiting for the server")}
      </p>
    </section>;
  }

  const content = <>
      <div className={cn("flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1", page ? "type-body text-muted-foreground" : "type-secondary-emphasis text-muted-foreground")}>
        {page ? (
          <>
            <RequesterAvatar label={who} />
            <span className="min-w-0 break-words">
              {who
                ? <><span className="type-body-strong text-foreground">{who}</span> {translateUi("is asking")}</>
                : translateUi("An agent is asking")}
            </span>
          </>
        ) : (
          <span>{translateUi("Waiting for your OK")}</span>
        )}
        <TimeLeft label={remainingLabel(translateUi, remainingMs, perRequest)} urgent={urgent} />
      </div>
      <h3 className={cn("break-words text-foreground", page ? "mt-4 type-assistant-request-title" : "mt-2.5 type-assistant-request-title-compact")}>
        {headline}
      </h3>
      {agentNote ? <AgentNoteLine note={agentNote} /> : null}
      {rawRequest ? <RawRequestDetails rawRequest={rawRequest} /> : null}
      <p className={cn("break-words text-muted-foreground", page ? "mt-2 type-chat-message" : "mt-1.5 text-15")}>
        {block.approval_mode === "grant"
          ? translateUi("Approving also allows repeat {{service}} writes for the next {{duration}} without asking again.", {
              service: block.service_slug, duration: grantDurationLabel(translateUi, block.grant_duration_sec),
            })
          : translateUi("Per-request approval: this OK covers only this request.")}
      </p>
      <Facts block={block} serviceName={serviceName ?? block.service_name} requester={page ? who : null} kind={kind} variant={variant} />
      {reviewPath ? <div className="mb-3.5"><ReviewLink href={reviewPath} /></div> : null}
  </>;
  const actions = <div className="flex flex-wrap items-center gap-2">
        <AssistantButton
          size="sm"
          disabled={busy || disabled || expired}
          onClick={() => void decide(true)}
        >
          {pendingAction === "approve" ? (
            <Loader2 aria-hidden className="animate-spin" />
          ) : (
            <Check aria-hidden />
          )}{translateUi("Approve")}</AssistantButton>
        <AssistantButton
          variant="deny"
          disabled={busy || disabled || expired}
          onClick={() => void decide(false)}
        >
          {pendingAction === "deny" ? (
            <Loader2 aria-hidden className="animate-spin" />
          ) : (
            <X aria-hidden />
          )}{translateUi("Deny")}</AssistantButton>
        {!expired && <span className="type-body text-faint">{translateUi("Nothing happens until you decide.")}</span>}
      </div>;
  if (pinned && (headline.length > 160 || headline.split("\n").length > 3)) {
    return <DecisionReview title={translateUi("Approval required")} busy={busy || disabled} actions={actions} onDeny={() => void decide(false)}
      summary={<p className="line-clamp-2 break-words">{headline}</p>}
    >{content}</DecisionReview>;
  }
  return <section lang={language} aria-label={translateUi("Approval required")} className={pinned ? "p-4" : cardFrame(variant)}>
    {content}
    <DecisionCardActions>{actions}</DecisionCardActions>
  </section>;
}

export function ApprovalCard(props: Parameters<typeof LegacyApprovalCard>[0] & { readonly onExecutionChange?: () => void }) {
  return props.block.execution_proposal && props.block.decision_destination !== "originating_owner_chat"
    ? <ExecutionPermissionCard requestId={props.block.approval_request_id} proposal={props.block.execution_proposal} disabled={props.disabled} onStateChange={props.onExecutionChange} variant={props.variant} />
    : <LegacyApprovalCard {...props} />;
}
