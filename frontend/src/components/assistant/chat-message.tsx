import { useCardTranslation } from "./card-language";
import { groupVoiceMessages } from "@/lib/assistant/voice-message-groups";
import { larkAttachmentFailureReason } from "../../../../shared/larkAttachmentDiagnostics";
import { activityPresentationStatus } from "@/schemas/assistant-history-compat";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { publicationFailureText } from "@/lib/assistant/skill-publication-copy";
import { activityDecisionPresentation } from "@/lib/assistant/activity-decision";
import { useRouter, useRouterState } from "@tanstack/react-router";
import { ReviewCardTarget, useReviewCardNavigation } from "./review-card-target";
import { useAccountPanel } from "@/hooks/use-account-panel";
import { isAssistantShellRoute } from "@/lib/assistant/account-panel-search";
import { CAPACITY_ACKNOWLEDGEMENT, formatCapacityWait } from "@/lib/assistant/capacity-wait";
import { billingError } from "@/lib/assistant/billing-error";
import { CreditContext } from "@/hooks/use-credit-notice";
import { CreditActions } from "./credit-notice";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  createContext,
  memo,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
  type UIEvent,
} from "react";
import {
  Brain,
  Check,
  ChevronRight,
  CircleAlert,
  Minus,
  Copy,
  MessageSquare,
  RotateCcw,
  ShieldCheck,
  X,
} from "lucide-react";
import { ArtifactBlock } from "@/components/assistant/blocks/artifact-block";
import { NyxBotHandoffContext } from "@/lib/assistant/nyxbot-handoff-context";
import { ConnectCard } from "@/components/assistant/blocks/connect-card";
import { TextBlock } from "@/components/assistant/blocks/text-block";
import { ArtifactDelivery } from "@/components/assistant/blocks/artifact-delivery";
import { ToolImage } from "@/components/assistant/blocks/tool-image";
import { UserMessageBubble } from "@/components/ui/user-message-bubble";
import { authorizationBlockerToConnectCard } from "@/lib/assistant/chat-authorization";
import { sanitizeAssistantMessageContent } from "@/lib/assistant/chat-content";
import { HostedConnectContext } from "@/lib/assistant/hosted-connect-link";
import { Button } from "@/components/ui/button";
import type { ChatMessage, ChatSessionState } from "@/lib/assistant/chat-types";
import { cn } from "@/lib/utils";
import { ACCORDION_MAX_W, BANNER_CHEVRON, BANNER_DESTRUCTIVE, BANNER_FRAME, BANNER_ICON, BANNER_NEUTRAL, BANNER_ROW, STATUS_CARD_MAX_W } from "@/lib/assistant/banner";
import { steeringNotice } from "@/lib/assistant/nyxagent-steering";
import type { RuntimeToolCallInfo } from "@/lib/assistant/runtime-event-semantics";
import { describeToolActivity } from "@/lib/assistant/tool-activity-text";
import {
  countDecisions,
  decisionLabel,
  decisionSummary,
  decisionText,
  decisionTitle,
  groupDecisions,
} from "@/lib/assistant/turn-decisions";
import type { NyxAgentAcknowledgement, ServiceToolOutcome } from "@/schemas/assistant-nyxagent";
import { MachineToolCard } from "./machine-tool-card";
import { MessageCopyAction } from "./message-copy-action";
import { MessageTime } from "./message-time";
import { useReplyFeedback } from "@/hooks/use-assistant-feedback";
import { ReplyFeedbackFollowUp, ReplyFeedbackVotes } from "./reply-feedback";
import { capture } from "@/lib/telemetry";
import { ChatIndexRail } from "./chat-index-rail";
import { JumpToLatestButton } from "./jump-to-latest-button";
import { JUMP_TO_LATEST_DISTANCE, glideToEnd, prefersReducedMotion } from "@/lib/assistant/jump-to-latest";

const EMPTY_MESSAGES: readonly ChatMessage[] = [];

function recoveryReason(reason: string): string {
  switch (reason) {
    case "turn_active": return translateUi("Another turn is active. Check its result before retrying.");
    case "already_retried": return translateUi("This reply was already retried. Review the newer result.");
    case "agent_destroyed": return translateUi("This agent's threads are read-only.");
    case "attachment_expired": return translateUi("An original attachment is no longer available.");
    case "activity_outcome_uncertain": return translateUi("A tool may have taken effect. Check its result before another attempt.");
    case "activity_evidence_incomplete":
    case "lineage_incomplete": return translateUi("Completed actions cannot be verified for this retry.");
    case "input_unavailable": return translateUi("The original request is no longer available.");
    case "status_unavailable": return translateUi("Retry availability could not be checked. Check again before retrying.");
    default: return translateUi("This reply cannot be retried automatically.");
  }
}

function PulseDot({ className }: { readonly className?: string }) {
  useUiTranslation();
  return (
    <span
      aria-hidden
      className={cn(
        "inline-block h-1.5 w-1.5 motion-safe:animate-pulse rounded-full bg-nyx-secondary-400",
        className,
      )}
    />
  );
}

function ThinkingBlock({
  text,
  streaming,
}: {
  readonly text: string;
  readonly streaming: boolean;
}) {
  useUiTranslation();
  const [open, setOpen] = useState(false);
  if (!text) return null;
  return (
    <div className="mb-2" role="status" aria-label={translateUi("Assistant reasoning")}>
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        className="flex items-center gap-1.5 py-1 text-13 text-text-tertiary transition-colors hover:text-muted-foreground"
      >
        <ChevronRight
          className={cn("h-3 w-3 transition-transform", open && "rotate-90")}
        />
        <Brain className="h-3 w-3" />{translateUi("Thinking")}{streaming ? <PulseDot /> : null}
      </button>
      {open ? (
        <div data-scroll-fade="" className="ml-3.5 max-h-56 overflow-auto border-l border-hairline pl-3 text-13 text-text-tertiary whitespace-pre-wrap">
          {text}
        </div>
      ) : null}
    </div>
  );
}

function toolFailureCopy(
  failure: { kind: string; status?: number; reason?: string; provider_detail?: string } | null | undefined,
  tool?: string,
): string {
  const reason = failure?.kind === "retry_duplicate_action" ? null : larkAttachmentFailureReason(tool, failure?.reason);
  if (reason) return translateUi("Lark attachment write: {{reason}}. Check the saved outcome before retrying.", { reason });
  if (failure?.kind === "tool_error" && (tool === "nyxid__set_agent_operations" || tool === "nyxid__request_agent_operations")) {
    switch (failure.reason) {
      case "scope_revision_changed":
      case "scope_conflict":
        return translateUi("The operation scope changed. Read its current revision before retrying.");
      case "scope_contract_changed":
        return translateUi("The operation contract changed. Review the current operations before retrying.");
      case "scope_endpoint_unavailable":
        return translateUi("A selected endpoint is unavailable. Choose an endpoint from the current service.");
      case "scope_inputs_invalid":
        return translateUi("The input limits must match the selected endpoints and their path, query and body rules.");
      case "scope_rules_invalid":
        return translateUi("The operation rules must match the service’s supported method and path format.");
      case "scope_selection_mixed":
        return translateUi("Choose one selection mode: all operations, read-only, or an explicit selection.");
      case "scope_size_limit":
        return translateUi("The operation selection exceeds the allowed size.");
      case "scope_revision_invalid":
        return translateUi("The selection needs the nonnegative revision returned by operation discovery.");
      case "scope_arguments_invalid":
        return translateUi("Check the specialist, service ID and operation selection fields.");
      case "scope_service_unavailable":
        return translateUi("The specialist needs an available service grant for this selection.");
      case "scope_access_denied":
        return translateUi("This caller cannot manage the requested operation scope.");
      case "scope_disabled":
        return translateUi("Operation scope configuration is disabled.");
      case "scope_acknowledgement_invalid":
        return translateUi("This confirmation does not match an approved operation change.");
      case "scope_write_unconfirmed":
        return translateUi("NyxID could not confirm the operation change. Read the saved scope before retrying.");
    }
  }
  // Fixed native diagnostics only. Unknown/legacy reasons keep the generic copy;
  // neither note contents nor arbitrary tool error messages reach this panel.
  switch (failure?.reason) {
    case "note_too_long": return "Validation: the note exceeds 500 characters. Shorten it or split it into smaller facts.";
    case "note_empty": return "Validation: the note is empty. Supply a non-empty fact.";
    case "secret_detected": return "Validation: the note resembles a credential or secret. Remove secret values before saving.";
    case "invalid_note": return "Validation: invalid memory arguments. Use 1–500 characters and a current note ID when replacing.";
    case "memory_full": return "Capacity: memory holds at most 50 notes. Replace or forget a note first.";
    case "replace_target_not_found": return "Conflict: the note to replace no longer exists. Inspect current notes before retrying.";
    case "memory_conflict": return "Conflict: memory or the agent changed. Inspect current notes before retrying.";
    case "memory_unauthorized": return "Authorization: memory is unavailable here or this caller cannot edit it. Use an authorized private thread.";
    case "memory_storage_error": return "Storage: the write could not be confirmed. Check current notes before retrying; it may already have saved.";
    case "memory_internal_error": return "Internal error: the write could not be confirmed. Check current notes before retrying.";
  }
  switch (failure?.kind) {
    case "retry_duplicate_action":
      return translateUi("Already done in the previous attempt; skipped this time.");
    case "resource_unavailable":
      return translateUi("A resource needed for this step is unavailable.");
    case "service_status":
      return failure.status == null
        ? translateUi("The service returned an error. No HTTP status is available.")
        : [`The service responded with HTTP ${failure.status}.`, failure.provider_detail].filter(Boolean).join(" ");
    case "refused":
      return translateUi("NyxID refused this call.");
    case "internal":
      return translateUi("NyxID could not complete this call.");
    case "tool_error":
      return translateUi("The tool reported an error.");
    default:
      return translateUi("This step did not complete. No additional error details are available.");
  }
}

function serviceOutcomeLabel(outcome: ServiceToolOutcome, t = translateUi): string {
  if (outcome.downstream_status != null) {
    return outcome.error_code
      ? `HTTP ${outcome.downstream_status} · ${outcome.error_code}`
      : `HTTP ${outcome.downstream_status}`;
  }
  switch (outcome.stage) {
    case "policy_refusal":
      return t("Refused by policy");
    case "invalid_request":
      return t("Invalid request");
    case "connection_unavailable":
      return t("Connection unavailable");
    case "transport_unreachable":
      return t("Service unreachable");
    case "transport_unknown":
      return t("Outcome unknown");
    case "response_body":
      return t("Response unreadable");
    case "turn_stopped":
      return t("Turn stopped");
    case "downstream":
      return t("Downstream response");
    default:
      return t("Outcome unavailable");
  }
}

function formatElapsed(seconds: number): string {
  if (seconds < 60) return `${seconds}s`;
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

function useElapsedNow(ticking = true) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!ticking) return;
    const update = () => setNow(Date.now());
    const timer = setInterval(update, 1000);
    window.addEventListener("focus", update);
    document.addEventListener("visibilitychange", update);
    return () => {
      clearInterval(timer);
      window.removeEventListener("focus", update);
      document.removeEventListener("visibilitychange", update);
    };
  }, [ticking]);
  return now;
}

function ToolElapsed({ startedAt, finishedAt, total = false }: {
  readonly startedAt: string;
  readonly finishedAt?: number;
  readonly total?: boolean;
}) {
  useUiTranslation();
  const now = useElapsedNow(finishedAt === undefined);
  const from = Date.parse(startedAt);
  if (!Number.isFinite(from)) return null;
  const seconds = Math.max(0, Math.floor(((finishedAt ?? now) - from) / 1000));
  if (seconds < 3) return null;
  return <span aria-hidden title={total ? translateUi("Time since this turn started") : translateUi("Time spent on this tool call")}> · {formatElapsed(seconds)}{total ? translateUi(" total") : ""}</span>;
}

function StatusLabel({ label, interrupted }: {
  readonly label: string;
  readonly interrupted?: boolean;
}) {
  useUiTranslation();
  return (
    <span role="status" aria-live="polite">
      {label}
      {interrupted ? (
        <span>{translateUi(" Connection interrupted; checking every few seconds")}</span>
      ) : null}
    </span>
  );
}

function ActivitySummaryIcon({ status }: { readonly status: ChatMessage["status"] }) {
  const { t: translateUi } = useCardTranslation();
  if (status === "streaming") return <span className={BANNER_ICON}><PulseDot /></span>;
  if (status === "error") {
    return <X className="h-3.5 w-3.5 shrink-0 text-destructive" aria-label={translateUi("Turn failed")} />;
  }
  if (status === "stopped") {
    return <CircleAlert className="h-3.5 w-3.5 shrink-0 text-muted-foreground" aria-label={translateUi("Stopped")} />;
  }
  if (status !== "complete") return <CircleAlert className="h-3.5 w-3.5 shrink-0 text-muted-foreground" aria-label={translateUi("Status unavailable")} />;
  return <Check className="h-3.5 w-3.5 shrink-0 text-success" aria-label={translateUi("Completed")} />;
}

function activitySummary(message: ChatMessage, t = translateUi): string {
  switch (message.status) {
    case "streaming":
      return message.turnStatus?.label ?? t("Working…");
    case "error":
      return billingError(message.errorCode)?.title ?? t("Turn failed");
    case "stopped":
      return t("Stopped");
    case "complete":
      return t("Completed");
    default:
      return t("Status unavailable");
  }
}

function ToolStatusIcon({
  status,
}: {
  readonly status: RuntimeToolCallInfo["status"] | "waiting" | "skipped";
}) {
  useUiTranslation();
  if (status === "skipped") return <Minus aria-label={translateUi("Skipped")} className="h-3 w-3 shrink-0 text-muted-foreground" />;
  if (status === "unknown") return <CircleAlert aria-label={translateUi("Status unavailable")} className="h-3 w-3 shrink-0 text-muted-foreground" />;
  if (status === "waiting") return <ShieldCheck aria-label={translateUi("Decision")} className="h-3 w-3 shrink-0 text-muted-foreground" />;
  if (status === "running") return <PulseDot className="mx-[3px]" />;
  if (status === "error") {
    return (
      <X aria-label={translateUi("Failed")} className="h-3 w-3 shrink-0 text-destructive" />
    );
  }
  return (
    <Check aria-label={translateUi("Succeeded")} className="h-3 w-3 shrink-0 text-success" />
  );
}

/** Channel delivery, in a few words; `undefined` when there is nothing to say. */
function deliveryText(delivery: NonNullable<ChatMessage["channelDelivery"]>): string {
  if (delivery.status === "interrupted_prefix" && delivery.heard_prefix_matches_sent) {
    return `Caller interrupted after a verified prefix of ${String(delivery.heard_prefix_chars ?? 0)} characters. The remaining answer is unconfirmed.`;
  }
  if (delivery.status === "delivered") return "Provider confirmed message delivery.";
  if (delivery.status === "failed") return "Provider reported delivery failure.";
  return "Generated reply; caller hearing or message delivery is unconfirmed.";
}

/** A decision on its tool call: a short pill, the full receipt on hover. */
function DecisionPill({ row }: { readonly row: NyxAgentAcknowledgement }) {
  const { t: translateUi } = useCardTranslation();
  const denied = row.status === "denied";
  return (
    <span
      title={decisionTitle(row, translateUi)}
      className={cn(
        "shrink-0 rounded border px-1 font-sans text-12 ",
        denied
          ? "border-warning/30 bg-warning/10 text-warning"
          : "border-hairline bg-overlay text-text-tertiary",
      )}
    >
      {decisionLabel(row, translateUi)}
    </span>
  );
}

/**
 * Everything a turn did besides its text, folded into one line: tool calls,
 * the permissions they used (Full access receipts and settled decisions,
 * each beside its tool call when the server recorded which one), capacity
 * waits and channel delivery. Denials and failures surface in the line
 * itself; the rest is on demand.
 */
function TurnSummary({ message, selectedDecisionId }: { readonly message: ChatMessage; readonly selectedDecisionId?: string }) {
  const { t: translateUi } = useCardTranslation();
  const steps = message.steps ?? [];
  const tools = (message.toolCalls ?? []).filter((tool) => !tool.machine || tool.decision);
  const decisions = message.decisions ?? [];
  const count = steps.length + tools.length;
  const total = Math.max(count, message.activityTotal ?? 0);
  const selected = decisions.some((row) => row.id === selectedDecisionId);
  const target = selected ? selectedDecisionId : undefined;
  const navigation = useReviewCardNavigation();
  const reveal = selected && !navigation?.handled;
  const [expansion, setExpansion] = useState({ target, navigation, open: reveal });
  if (expansion.target !== target || expansion.navigation !== navigation) {
    setExpansion({ target, navigation, open: expansion.open || reveal });
  }
  const open = expansion.open || ((expansion.target !== target || expansion.navigation !== navigation) && reveal);
  const capacityWaitMs = message.turnMetadata?.capacityWaitMs ?? 0;
  const attempts = message.turnMetadata?.attempts ?? 0;
  const waited = message.status === "complete" && (capacityWaitMs > 0 || attempts > 1);
  const delivery = message.role === "assistant" ? message.channelDelivery : undefined;
  if (!count && !decisions.length && !waited && !delivery) return null;
  const settled = message.status === "complete" || message.status === "error" || message.status === "stopped";
  const memoryRecoveries = new Map<string, { total: number; saved: Set<number>; firstRetainedId: string }>();
  const retainedMemoryFailures = new Set<string>();
  if (settled) {
    for (const tool of tools) {
      if (tool.name !== "nyxid__remember") continue;
      if (tool.status === "error") retainedMemoryFailures.add(tool.id);
      const part = tool.memoryRecovery;
      if (!part) continue;
      const recovery = memoryRecoveries.get(part.failed_activity_id) ?? {
        total: part.total,
        saved: new Set<number>(),
        firstRetainedId: tool.id,
      };
      if (part.committed && part.total === recovery.total) recovery.saved.add(part.part);
      memoryRecoveries.set(part.failed_activity_id, recovery);
    }
  }
  const failed = steps.filter((step) => step.status === "error").length
    + tools.filter((tool) => !(settled && tool.name === "nyxid__remember" && tool.memoryRecovery?.committed)
      && activityPresentationStatus(activityDecisionPresentation(tool.decision)?.status ?? tool.status, tool.failure?.kind) === "error").length;
  const onTool = new Map<string, NyxAgentAcknowledgement[]>();
  const loose: NyxAgentAcknowledgement[] = [];
  for (const row of decisions) {
    const tool = row.activity_id ? tools.find((candidate) => candidate.id === row.activity_id) : undefined;
    if (tool) onTool.set(tool.id, [...(onTool.get(tool.id) ?? []), row]);
    else loose.push(row);
  }
  const counts = countDecisions(decisions, tools.flatMap((tool) => tool.decision ? [tool.decision] : []));
  const parts = [
    { label: activitySummary(message, translateUi), warning: false },
    ...(total ? [{ label: translateUi("{{count}} actions", { count: total }), warning: false }] : []),
    ...decisionSummary(counts, translateUi),
    ...(capacityWaitMs > 0 && waited ? [{ label: translateUi("waited ") + formatCapacityWait(capacityWaitMs), warning: false }] : []),
  ];
  const deliveryFailed = delivery?.status === "failed";
  return (
    <div className={cn("mb-2", ACCORDION_MAX_W, BANNER_FRAME, BANNER_NEUTRAL)}>
      <button
        type="button"
        onClick={() => setExpansion({ target, navigation, open: !open })}
        aria-expanded={open}
        aria-label={translateUi("Turn details: {{value1}}", { value1: [...parts.map(part => part.label), failed ? translateUi("{{count}} failed", { count: failed }) : "", deliveryFailed ? translateUi("delivery failed") : ""].filter(Boolean).join(", ") })}
        className={cn(BANNER_ROW, "text-muted-foreground transition-colors hover:bg-overlay")}
      >
        <ActivitySummaryIcon status={message.status} />
        <span className="min-w-0 flex-1 truncate">
          {parts.map((part, index) => (
            <span
              key={part.label}
              className={cn(
                index > 0 && "before:mx-1 before:content-['·']",
                part.warning && "text-warning",
              )}
            >
              {part.label}
            </span>
          ))}
          {message.activityTotal && message.activityTotal > count ? (
            <span className="ml-1">{translateUi("· latest ")}{count}{translateUi(" of ")}{message.activityTotal}{translateUi(" shown")}</span>
          ) : null}
          {failed ? <span className="ml-1 text-warning">· {failed}{translateUi(" failed")}</span> : null}
          {deliveryFailed ? <span className="ml-1 text-warning">{translateUi("· delivery failed")}</span> : null}
        </span>
        <ChevronRight
          aria-hidden="true"
          className={cn(BANNER_CHEVRON, open && "rotate-90")}
        />
      </button>
      {open ? (
        <div className="space-y-1 border-t border-hairline px-3 py-2">
          {steps.map((step) => (
            <div key={step.id} className="flex items-start gap-2 text-13">
              {step.status === "running" ? (
                <PulseDot className="mt-1" />
              ) : step.status === "error" ? (
                <X className="mt-0.5 h-3 w-3 text-destructive" />
              ) : (
                <Check className="mt-0.5 h-3 w-3 text-success" />
              )}
              <span className={cn("min-w-0 flex-1 break-words", step.status === "error" ? "text-destructive" : "text-muted-foreground")}>
                {step.name || translateUi("Processing")}
              </span>
              {step.status === "error" ? (
                <span className="text-destructive opacity-70">{translateUi("Step failed. The assistant can continue after a failed step.")}</span>
              ) : null}
              {step.stepType ? (
                <span className={cn("shrink-0 font-mono text-12", step.status === "error" ? "text-destructive" : "text-text-tertiary")}>
                  {step.stepType}
                </span>
              ) : null}
            </div>
          ))}
          {tools.map((tool) => {
            const decision = activityDecisionPresentation(tool.decision);
            const outcome = activityPresentationStatus(decision?.status ?? tool.status, tool.failure?.kind);
            const part = settled && tool.name === "nyxid__remember" ? tool.memoryRecovery : undefined;
            const memoryUnconfirmed = part?.committed === false && (outcome === "done" || outcome === "running");
            const status = part?.committed ? "done" : memoryUnconfirmed ? "unknown" : outcome;
            const recovery = tool.name === "nyxid__remember" && status === "error" ? memoryRecoveries.get(tool.id) : undefined;
            const retainedRecovery = part && !retainedMemoryFailures.has(part.failed_activity_id)
              ? memoryRecoveries.get(part.failed_activity_id)
              : undefined;
            const skillReason = status === "error" && tool.name === "nyxid__draft_agent_skill" && tool.failure?.kind === "tool_error"
              ? tool.failure.reason : undefined;
            let skillDetail: string | undefined;
            if (skillReason === "publication_ambiguous") {
              skillDetail = translateUi("NyxID could not confirm the save and will not repeat it. Check Ornn or use Check again on the review card if you have one.");
            } else if (skillReason === "source_skill_unavailable") {
              skillDetail = translateUi("Ornn could not provide the source skill. Retry the draft when Ornn is available.");
            } else if (skillReason === "verify_failed") {
              skillDetail = translateUi("NyxID could not verify the saved version or attach it. Check the existing version in Ornn.");
            } else if (skillReason?.startsWith("ornn_")) {
              skillDetail = translateUi(publicationFailureText(skillReason, "publication_failed", "authored"));
            }
            let label = decision ? translateUi(decision.label) : describeToolActivity(tool.name || tool.id, tool.status);
            if (skillReason === "publication_ambiguous") label = translateUi("Skill save unconfirmed");
            else if (skillReason === "source_skill_unavailable") label = translateUi("Source skill unavailable");
            else if (skillReason === "ornn_unavailable") label = translateUi("Skill publication unavailable");
            else if (skillReason === "verify_failed") label = translateUi("Skill verification failed");
            else if (part?.committed) label = describeToolActivity(tool.name, "done");
            else if (memoryUnconfirmed) label = translateUi("Memory save unconfirmed");
            else if (status === "skipped") label = toolFailureCopy(tool.failure, tool.name);
            else if (status === "unknown") label = translateUi("Activity details unavailable in this app version.");
            return (
            <ReviewCardTarget key={tool.id} selected={Boolean(onTool.get(tool.id)?.some((row) => row.id === selectedDecisionId))} selectionKey={selectedDecisionId}>
            <details className="text-13 text-muted-foreground">
              <summary
                data-tool-status={status === "skipped" || status === "unknown" || part?.committed ? status : tool.decision?.state ?? tool.status}
                className="flex cursor-pointer list-none flex-col gap-1 py-0.5"
              >
                <span className="flex w-full min-w-0 items-center gap-2">
                  <ToolStatusIcon status={status} />
                  <span
                    className={cn(
                      "min-w-0 flex-1 truncate",
                      status === "error" && "text-destructive",
                    )}
                  >
                    {label}
                  </span>
                  {onTool.get(tool.id)?.map((row) => <DecisionPill key={row.id} row={row} />)}
                  <span className={cn("flex max-w-[45%] min-w-0 shrink-0 items-center font-mono text-12", status === "error" ? "text-destructive" : "text-text-tertiary")}>
                    <span className="truncate">{tool.name || tool.id}</span>
                    {Number.isFinite(tool.startedAt) ? <span className="shrink-0"><ToolElapsed
                      startedAt={new Date(tool.startedAt).toISOString()}
                      finishedAt={tool.status === "running" ? undefined : tool.finishedAt ?? tool.startedAt}
                    /></span> : null}
                  </span>
                </span>
                {skillDetail ? <span className="break-words pl-5">{skillDetail}</span> : decision && status !== "skipped" && status !== "unknown" ? <span className="break-words pl-5">{translateUi(decision.detail)}</span> : status === "error" ? (
                  <span className="break-words pl-5 text-destructive opacity-70">
                    {toolFailureCopy(tool.failure, tool.name)}{!recovery && translateUi(" The assistant can continue after a failed step.")}</span>
                ) : null}
                {tool.serviceOutcome ? (
                  <span className="break-words pl-5 font-mono text-12 text-text-tertiary">
                    {serviceOutcomeLabel(tool.serviceOutcome, translateUi)}
                  </span>
                ) : null}
                {recovery ? (
                  <span className="break-words pl-5">
                    {translateUi("Confirmed saves linked by NyxBot to this failure ({{saved}} of {{total}}).", {
                      saved: recovery.saved.size,
                      total: recovery.total,
                    })}
                  </span>
                ) : null}
                {retainedRecovery?.firstRetainedId === tool.id ? (
                  <span className="break-words pl-5">
                    {translateUi("Recent activity shows {{saved}} of {{total}} confirmed saves linked by NyxBot to an earlier failure.", {
                      saved: retainedRecovery.saved.size,
                      total: retainedRecovery.total,
                    })}
                  </span>
                ) : null}
              </summary>
              {tool.result ? (
                <pre data-scroll-fade="" className="ml-5 mt-1 max-h-32 overflow-auto whitespace-pre-wrap rounded-md bg-overlay px-2 py-1.5 font-mono text-14 text-text-tertiary">
                  {tool.result.slice(0, 500)}
                </pre>
              ) : null}
            </details>
            </ReviewCardTarget>
          );})}
          {loose.length ? (
            <ul aria-label={translateUi("Permissions used")} className="space-y-1 pt-0.5">
              {groupDecisions(loose, selectedDecisionId).map(({ row, count: times }) => (
                <li key={row.id} title={decisionTitle(row, translateUi)}>
                <ReviewCardTarget selected={row.id === selectedDecisionId}>
                <div className="flex items-start gap-2 text-13 text-muted-foreground">
                  {row.status === "denied" ? (
                    <X aria-hidden="true" className="mt-0.5 h-3 w-3 shrink-0 text-warning" />
                  ) : (
                    <Check aria-hidden="true" className="mt-0.5 h-3 w-3 shrink-0 text-text-tertiary" />
                  )}
                  <span className="min-w-0 flex-1 break-words">
                    <span className={cn(row.status === "denied" && "text-warning")}>{decisionLabel(row, translateUi)}</span>
                    {" · "}{decisionText(row)}
                    {row.reason?.trim() ? <span className="text-text-tertiary"> · {row.reason}</span> : null}
                  </span>
                  {times > 1 ? <span className="shrink-0 tabular-nums text-12 text-text-tertiary">×{times}</span> : null}
                </div>
                </ReviewCardTarget>
                </li>
              ))}
            </ul>
          ) : null}
          {waited || delivery ? (
            <dl className="grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 pt-0.5 text-12 text-text-tertiary">
              {waited ? <CapacityDetails attempts={message.turnMetadata?.attempts} capacityWaitMs={capacityWaitMs} /> : null}
              {delivery ? <><dt>{translateUi("delivery")}</dt><dd className={cn(deliveryFailed && "text-warning")}>{deliveryText(delivery)}</dd></> : null}
            </dl>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

type ErrorDetail = NonNullable<ChatMessage["errorDetail"]>;

function BillingRemedy() {
  useUiTranslation();
  const router = useRouter({ warn: false });
  return router ? <BillingRemedyWithRouter /> : null;
}

function BillingRemedyWithRouter() {
  useUiTranslation();
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  const panel = useAccountPanel();
  if (!isAssistantShellRoute(pathname)) return null;
  return <button type="button" className="mt-2 block type-row-title underline"
    onClick={() => void panel.open("billing", { panelTab: "overview" })}>{translateUi("Open Billing & Usage")}</button>;
}

function CapacityDetails({ attempts, capacityWaitMs }: { readonly attempts?: number | null; readonly capacityWaitMs?: number | null }) {
  useUiTranslation();
  return <>{attempts != null ? <><dt>{translateUi("attempts")}</dt><dd>{attempts}</dd></> : null}
    {capacityWaitMs != null && capacityWaitMs > 0 ? <><dt>{translateUi("capacity")}</dt><dd>{translateUi("waited ")}{formatCapacityWait(capacityWaitMs)}{translateUi(" for capacity")}</dd></> : null}</>;
}

/** Metadata-only diagnostics of a failed turn, with a copyable ID. */
function ErrorDetails({ detail }: { readonly detail: ErrorDetail }) {
  useUiTranslation();
  const failure = detail.failureReason;
  const failureLabel = failure ? [failure.source, failure.stage, failure.code,
    failure.http_status != null ? `HTTP ${failure.http_status}` : null,
    failure.nyxid_error_code != null ? `NyxID ${failure.nyxid_error_code}` : null,
  ].filter(Boolean).join(" / ") : null;
  const diagnosticId = [
    `turn ${detail.turnId}`,
    detail.attempts != null ? `attempts ${detail.attempts}` : null,
    detail.capacityWaitMs != null ? `capacity_wait_ms ${detail.capacityWaitMs}` : null,
    detail.upstreamCode ? `upstream ${detail.upstreamCode}` : null,
    failureLabel ? `cause ${failureLabel}` : null,
    detail.responseId ? `response ${detail.responseId}` : null,
    detail.upstreamRequestId ? `request ${detail.upstreamRequestId}` : null,
  ]
    .filter(Boolean)
    .join(" / ");
  return (
    <details className="mt-2 max-w-[900px] text-13 text-text-tertiary">
      <summary className="cursor-pointer">{translateUi("Details")}</summary>
      {failure?.source === "nyxid" && (failure.code === "guest_model_route_required" || failure.stage === "guest_setup") ? (
        <p className="mt-1">{failure.model_route?.reason === "credits_unavailable"
          ? translateUi("Add credits to the linking owner's account. Visitor setup retries automatically.")
          : translateUi("Check this assistant's configured model and model connection. Visitor setup retries automatically.")}</p>
      ) : null}
      <dl className="mt-1 grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 rounded border border-hairline p-2 font-mono">
        <CapacityDetails attempts={detail.attempts} capacityWaitMs={detail.capacityWaitMs} />
        <dt>{translateUi("stage")}</dt>
        <dd>{detail.stage}</dd>
        {failureLabel ? <><dt>{translateUi("cause")}</dt><dd>{failureLabel}</dd></> : null}
        {detail.httpStatus != null ? (
          <>
            <dt>{translateUi("http")}</dt>
            <dd>{detail.httpStatus}</dd>
          </>
        ) : null}
        {detail.upstreamCode ? <><dt>{translateUi("upstream")}</dt><dd>{detail.upstreamCode}</dd></> : null}
        <dt>{translateUi("turn")}</dt>
        <dd>{detail.turnId}</dd>
        {detail.responseId ? (
          <>
            <dt>{translateUi("response")}</dt>
            <dd>{detail.responseId}</dd>
          </>
        ) : null}
        {detail.upstreamRequestId ? (
          <>
            <dt>{translateUi("request")}</dt>
            <dd>{detail.upstreamRequestId}</dd>
          </>
        ) : null}
        <dt>{translateUi("continuations")}</dt>
        <dd>{detail.continuations}</dd>
        {detail.occurredAt ? (
          <>
            <dt>{translateUi("at")}</dt>
            <dd>
              <time dateTime={detail.occurredAt}>{new Date(detail.occurredAt).toLocaleString(getFormattingLocale())}</time>
            </dd>
          </>
        ) : null}
      </dl>
      <button
        type="button"
        className="mt-1 underline"
        onClick={() => void navigator.clipboard?.writeText(diagnosticId)}
      >{translateUi("Copy diagnostic ID")}</button>
    </details>
  );
}

/**
 * What the reply is waiting on, with the seconds since it started waiting: the
 * model can think for many seconds before its first word, which must not read
 * as a frozen page. Ticks only itself, never the transcript.
 */
function WaitingStatus({ label, interrupted, startedAt, capacity, queued, capacityStartedAt, capacityDeadline }: {
  readonly label?: string;
  readonly interrupted?: boolean;
  readonly startedAt?: string;
  readonly capacity?: boolean;
  readonly queued?: boolean;
  readonly capacityStartedAt?: string | null;
  readonly capacityDeadline?: string | null;
}) {
  useUiTranslation();
  const [started] = useState(Date.now);
  const now = useElapsedNow();
  const fromTurn = Date.parse(startedAt ?? "");
  const seconds = Math.max(0, Math.floor((now - (Number.isFinite(fromTurn) ? fromTurn : started)) / 1000));
  if (capacity) {
    const from = Date.parse(capacityStartedAt ?? "");
    const to = Date.parse(capacityDeadline ?? "");
    const clock = (value: number) => `${Math.floor(value / 60)}:${String(value % 60).padStart(2, "0")}`;
    const bound = Math.max(0, Math.ceil((to - from) / 1000));
    const waited = Math.min(bound, Math.max(0, Math.floor((now - from) / 1000)));
    return (
      <span data-waiting-status>
        <StatusLabel label={queued ? translateUi("Queued until another reply finishes") : translateUi("Waiting for the assistant")} interrupted={interrupted} />
        {Number.isFinite(from) && Number.isFinite(to)
          ? <span aria-hidden> · {clock(waited)}{translateUi(" of up to ")}{clock(bound)}</span>
          : seconds >= 3 ? <span aria-hidden> · {formatElapsed(seconds)}</span> : null}
      </span>
    );
  }
  return (
    <span data-waiting-status={!label && seconds >= 3 ? true : undefined}>
      <StatusLabel label={label ?? translateUi("Thinking")} interrupted={interrupted} />
      {seconds >= 3 ? <span aria-hidden title={startedAt ? translateUi("Time since this turn started") : undefined}> · {formatElapsed(seconds)}{startedAt ? translateUi(" total") : ""}</span> : null}
    </span>
  );
}

function ConversationMessageFooter({
  message,
  content,
  conversationId,
  showFeedback,
  streaming,
}: {
  readonly message: ChatMessage;
  readonly content: string;
  readonly conversationId?: string;
  readonly showFeedback: boolean;
  readonly streaming: boolean;
}) {
  const feedback = useReplyFeedback({
    scope: "conversation",
    parentId: conversationId ?? "",
    messageId: message.anchorId ?? message.id,
    initialVote: message.feedback?.vote,
    initialComment: message.feedback?.comment,
    onVoted: (vote) =>
      capture({
        name: "ui.assistant_feedback_submitted",
        props: { message_id: message.anchorId ?? message.id, vote },
      }),
  });
  return (
    <>
      {streaming ? null : (
        <div className="mt-2 flex flex-wrap items-center gap-1 empty:hidden">
          <MessageCopyAction text={content} format="markdown" />
          {showFeedback ? <ReplyFeedbackVotes feedback={feedback} /> : null}
          <MessageTime
            value={message.timestamp}
            reveal
            className={showFeedback ? "ml-1" : undefined}
          />
        </div>
      )}
      {showFeedback ? <ReplyFeedbackFollowUp feedback={feedback} /> : null}
    </>
  );
}

/**
 * The face shown beside each reply (DESIGN.md "Chat heading": a 24 px
 * avatar in a 30 px column). Chat pages that talk to one agent provide it;
 * without a provider replies take the full width as before.
 */
export const ReplyAvatarContext = createContext<ReactNode>(null);

export function ChatMessageBubble({
  message,
  contentOverride,
  interactiveCards = true,
  onRetry,
  onCheckRecovery,
  conversationId,
  feedbackEnabled = true,
  selectedDecisionId,
}: {
  readonly message: ChatMessage;
  readonly contentOverride?: ReactNode;
  readonly interactiveCards?: boolean;
  readonly onRetry?: () => Promise<void> | void;
  readonly onCheckRecovery?: () => Promise<unknown> | void;
  readonly conversationId?: string;
  readonly feedbackEnabled?: boolean;
  readonly selectedDecisionId?: string;
}) {
  useUiTranslation();
  const streaming = message.status === "streaming";
  const handoffController = useContext(NyxBotHandoffContext);
  const issued = message.role === "assistant" ? message.connectLinks : undefined;
  const links = issued?.length
    ? [...new Map(issued.map((link) => [link.service_slug, link])).values()]
    : [];
  const replyAvatar = useContext(ReplyAvatarContext);
  const credit = useContext(CreditContext);
  const capacityNote = streaming && message.systemNote === "capacity_wait";
  const [retrying, setRetrying] = useState(false);
  const [retryConfirmed, setRetryConfirmed] = useState(false);
  const [retryError, setRetryError] = useState<string>();
  const [reviewOpen, setReviewOpen] = useState(false);
  const [copyState, setCopyState] = useState<"copied" | "failed">();
  const [checking, setChecking] = useState(false);
  const [checkError, setCheckError] = useState<string>();
  const retry = async () => {
    if (!onRetry) return;
    if (message.actionOutcome?.retry_warning && !retryConfirmed) {
      setRetryConfirmed(true);
      return;
    }
    setRetrying(true);
    setRetryError(undefined);
    try {
      await onRetry();
    } catch (error) {
      setRetryError(error instanceof Error && error.message ? error.message : translateUi("Retry failed. Try again."));
    } finally {
      setRetrying(false);
    }
  };
  const content =
    message.role === "assistant"
      ? sanitizeAssistantMessageContent(message.content)
      : message.content;
  if (message.continuation_of) {
    return <p role="status" className="px-[7px] text-13 text-muted-foreground">{translateUi("Continuing after your decision")}</p>;
  }
  if (message.role === "user") {
    return (
      <div className="group/message ml-auto flex min-w-0 max-w-[90%] flex-col items-end gap-1 sm:max-w-[78%]">
        <UserMessageBubble className="max-w-full px-[15px] py-2.5 text-16 [overflow-wrap:anywhere]">
          {message.steering && (
            <p className="mb-1 text-13" role="note">{translateUi("Steering ·")}{" "}
              {translateUi(steeringNotice(message.steering.code, message.steering.outcome))}
            </p>
          )}
          {message.images?.length ? (
            <div className={cn("flex flex-wrap gap-2", content && "mb-2")}>
              {message.images.map((image) => (
                <ToolImage key={image.id} image={image} />
              ))}
            </div>
          ) : null}
          {content}
        </UserMessageBubble>
        <div className="flex max-w-full flex-wrap items-center justify-end gap-x-2 gap-y-1 opacity-0 transition-opacity group-hover/message:opacity-100 group-focus-within/message:opacity-100 [@media(hover:none)]:opacity-100">
          <MessageTime value={message.timestamp} />
          <MessageCopyAction text={content} />
        </div>
      </div>
    );
  }
  const printable = Boolean(
    content ||
    message.steps?.length ||
    message.toolCalls?.length ||
    message.images?.length ||
    message.artifacts?.length ||
    message.authorizationBlockers?.length,
  );
  const thinking = streaming && !printable;
  // Machine screenshots render inside their tool card.
  const replyImages = (message.images ?? []).filter(
    (image) => !message.toolCalls?.some((tool) => tool.machine?.screenshot_id === image.id),
  );
  const runningTool = streaming
    ? message.toolCalls?.find((tool) => tool.status === "running")
    : undefined;
  const lastTool = streaming ? message.toolCalls?.at(-1) : undefined;
  let statusLabel: string | undefined;
  if (message.turnStatus && message.turnStatus.phase !== "tool") {
    statusLabel = message.turnStatus.label;
  } else if (runningTool) {
    statusLabel = `${describeToolActivity(runningTool.name, "running")}…`;
  } else if (lastTool) {
    statusLabel = describeToolActivity(lastTool.name, lastTool.status);
  } else {
    statusLabel = message.turnStatus?.label;
  }
  const toolStartedAt = message.turnStatus?.phase === "tool"
    ? message.turnStatus.toolStartedAt
    : undefined;
  const insufficient = message.errorCode === "insufficient_credits" && credit !== undefined;
  const billing = message.status === "error" ? billingError(message.errorCode, credit?.own_key) : undefined;
  const errorMessage = billing?.message ?? message.error;
  const showFeedback = Boolean(
    feedbackEnabled &&
    conversationId &&
    message.status === "complete" &&
    !message.errorCode &&
    !message.systemNote &&
    message.id,
  );
  return (
    <article
      role={thinking ? "status" : undefined}
      aria-label={capacityNote ? translateUi("Assistant is waiting for capacity") : thinking ? translateUi("Assistant is thinking") : undefined}
      data-system-note={capacityNote ? "capacity_wait" : undefined}
      className="group/message flex items-start gap-2.5"
    >
      {replyAvatar ? <div aria-hidden="true" data-reply-avatar="" className="flex w-[30px] shrink-0 justify-start pt-0.5">{replyAvatar}</div> : null}
      <div className="min-w-0 w-full pt-0.5">
        {message.continuedAfterRestart && (
          <p role="note" className="mb-1 text-13 text-muted-foreground">
            {translateUi("Continued after a restart.")}
          </p>
        )}
        <ThinkingBlock text={message.thinking ?? ""} streaming={streaming} />
        <TurnSummary message={message} selectedDecisionId={selectedDecisionId} />
        {message.toolCalls
          ?.filter((tool) => tool.machine)
          .map((tool) => (
            <MachineToolCard
              key={tool.id}
              receipt={tool.machine!}
              decision={tool.decision}
              conversationId={tool.conversationId}
              images={message.images}
            />
          ))}
        {message.artifactDelivery && <ArtifactDelivery delivery={message.artifactDelivery} />}
        {replyImages.length ? (
          <div className={cn("flex flex-wrap gap-2", content ? "mb-2" : "mt-2")}>
            {replyImages.map((image) => (
              <ToolImage key={image.id} image={image} />
            ))}
          </div>
        ) : null}
        {capacityNote ? (
          <p role="note" className="text-14 text-foreground">{CAPACITY_ACKNOWLEDGEMENT}</p>
        ) : (
          <HostedConnectContext.Provider value={links.length > 0}>
            {content ? (contentOverride ?? <TextBlock text={content} streaming={streaming} handoffMessageId={message.id} allowHandoff={handoffController?.eligible === true && message.role === "assistant" && message.status === "complete" && message.origin === "user" && !message.via} />) : null}
          </HostedConnectContext.Provider>
        )}
        {links.length > 0 && (
          <div className="mt-2 flex flex-wrap gap-2">
            {links.map((link) => (
              <Button key={link.id} asChild size="sm" className="h-auto max-w-full whitespace-normal py-1 text-center">
                <a href={`/connect/nyx_clk_ref_${link.id}`} target="_blank" rel="noopener noreferrer">
                  {translateUi("Connect {{value1}}", { value1: link.service_name || link.service_slug })}
                </a>
              </Button>
            ))}
          </div>
        )}
        {message.status === "error" && errorMessage ? (
          <div role={billing ? "alert" : undefined} className={cn("mt-2", STATUS_CARD_MAX_W, BANNER_FRAME, BANNER_DESTRUCTIVE)}>
            <div className={BANNER_ROW}>
              <CircleAlert aria-hidden className="h-3.5 w-3.5 shrink-0" />
              <div className="min-w-0">
                {billing ? <p className="font-medium">{translateUi(billing.title)}</p> : null}
                <p>{billing ? translateUi(billing.message) : errorMessage}</p>
              </div>
            </div>
          </div>
        ) : null}
        {billing?.openBilling && insufficient ? (
          credit && <CreditActions ownKey={credit.own_key} />
        ) : billing?.openBilling ? (
          <BillingRemedy />
        ) : null}
        {message.status === "error" && message.errorDetail ? (
          <ErrorDetails detail={message.errorDetail} />
        ) : null}
        {message.status === "error" && message.actionOutcome ? (
          <div role="note" className="mt-2 space-y-1 text-13 text-muted-foreground">
            <p>{message.actionOutcome.summary === "Nothing was changed. You can try again."
              ? translateUi("Nothing was changed. You can try again.")
              : message.actionOutcome.summary}</p>
            {message.actionOutcome.actions.length > 0 ? (
              <ul className="list-disc space-y-1 pl-5">
                {message.actionOutcome.actions.map((action) => (
                  <li key={action.activity_id}>
                    {action.status === "refused"
                      ? translateUi("Refused: {{label}}", { label: action.label })
                      : action.status === "failed"
                        ? translateUi("Failed: {{label}}", { label: action.label })
                        : action.summary}
                  </li>
                ))}
              </ul>
            ) : null}
            {!message.actionOutcome.complete ? <p>{translateUi("The action record may be incomplete.")}</p> : null}
          </div>
        ) : null}
        {message.status === "error" && onRetry ? (
          <div className="mt-2">
            {message.actionOutcome?.retry_warning ? (
              <p role="note" className="mb-1 text-13 text-muted-foreground">{message.actionOutcome.retry_warning}</p>
            ) : null}
            <button
              type="button"
              className="inline-flex items-center gap-1 type-row-title underline disabled:opacity-50"
              disabled={retrying}
              onClick={() => void retry()}
            >
              <RotateCcw className="size-3" aria-hidden />
              {retrying ? translateUi("Retrying…") : retryConfirmed ? translateUi("Retry anyway") : translateUi("Retry")}
            </button>
            {retryError ? (
              <p role="alert" className="mt-1 text-13 text-destructive">
                {translateUi(retryError)}
              </p>
            ) : null}
          </div>
        ) : null}
        {message.status === "error" && message.recovery?.status === "review" ? (
          <div className="mt-2 space-y-2 text-13 text-muted-foreground">
            <p>{recoveryReason(message.recovery.reason)}</p>
            {message.recovery.text !== null ? (
              <>
                <button type="button" className="inline-flex items-center gap-1 underline"
                  onClick={() => setReviewOpen((open) => !open)} aria-expanded={reviewOpen}>
                  <ChevronRight className={cn("size-3", reviewOpen && "rotate-90")} aria-hidden />{translateUi("Review request")}</button>
                {reviewOpen ? (
                  <div data-scroll-fade="" className="max-h-56 overflow-auto rounded-md border border-border p-2">
                    <p className="whitespace-pre-wrap break-words text-foreground">{message.recovery.text}</p>
                    {message.recovery.attachments.length ? (
                      <p className="mt-2 break-all">{translateUi("Attachments: ")}{message.recovery.attachments.join(", ")}</p>
                    ) : null}
                    <button type="button" className="mt-2 inline-flex items-center gap-1 underline"
                      onClick={() => {
                        const text = message.recovery?.text;
                        if (text === null || text === undefined) return;
                        void (async () => {
                          try {
                            await navigator.clipboard.writeText(text);
                            setCopyState("copied");
                          } catch {
                            setCopyState("failed");
                          }
                        })();
                      }}>
                      <Copy className="size-3" aria-hidden />{translateUi(" Copy request")}</button>
                    {copyState ? <p role="status" className="mt-1">
                      {copyState === "copied" ? translateUi("Request copied.") : translateUi("Copy failed. Select the text above.")}
                    </p> : null}
                  </div>
                ) : null}
              </>
            ) : null}
          </div>
        ) : null}
        {message.status === "error" && onCheckRecovery ? (
          <div className="mt-2 text-13">
            <button type="button" className="inline-flex items-center gap-1 underline disabled:opacity-50"
              disabled={checking} onClick={() => {
                setChecking(true);
                setCheckError(undefined);
                void Promise.resolve().then(onCheckRecovery).catch((error: unknown) => {
                  setCheckError(error instanceof Error ? error.message : translateUi("Could not check retry availability."));
                }).finally(() => setChecking(false));
              }}>
              <RotateCcw className="size-3" aria-hidden />
              {checking ? translateUi("Checking…") : translateUi("Check retry availability")}
            </button>
            {checkError ? <p role="alert" className="mt-1 text-destructive">{translateUi(checkError)}</p> : null}
          </div>
        ) : null}
        {interactiveCards
          ? message.authorizationBlockers?.map((blocker) => (
              <div className="mt-2" key={blocker.serviceSlug}>
                <ConnectCard
                  block={authorizationBlockerToConnectCard(blocker)}
                />
              </div>
            ))
          : null}
        {message.artifacts?.map((artifact) => (
          <div className="mt-2" key={artifact.block_id}>
            <ArtifactBlock block={artifact} />
          </div>
        ))}
        {streaming ? (
          <div
            data-turn-status
            className="flex min-h-5 items-center gap-1 text-13 text-muted-foreground"
          >
            {!content ? <span data-streaming-dots {...(thinking ? { "data-assistant-halo": "" } : {})}><PulseDot /></span> : null}
            <span
              {...(!content && runningTool ? { "data-running-tool": runningTool.name } : {})}
              {...(!runningTool && lastTool ? { "data-last-tool": true } : {})}
            >
              {toolStartedAt && !(capacityNote || message.waitingForCapacity) ? (
                <>
                  <StatusLabel
                    label={statusLabel ?? translateUi("Thinking")}
                    interrupted={message.turnStatus?.interrupted}
                  />
                  <ToolElapsed startedAt={message.turnStatus?.startedAt ?? toolStartedAt} total={Boolean(message.turnStatus?.startedAt)} />
                </>
              ) : (
                <WaitingStatus
                  label={statusLabel}
                  interrupted={message.turnStatus?.interrupted}
                  startedAt={message.turnStatus?.startedAt}
                  capacity={capacityNote || message.waitingForCapacity}
                  queued={message.queued}
                  capacityStartedAt={message.capacityWaitStartedAt}
                  capacityDeadline={message.capacityWaitDeadline}
                />
              )}
            </span>
          </div>
        ) : null}
        {message.status === "stopped" ? (
          <p
            role="status"
            aria-label={translateUi("Turn stopped")}
            className="flex min-h-5 items-center gap-1 text-13 text-muted-foreground"
          >
            <CircleAlert aria-hidden="true" className="h-3 w-3" />{translateUi("Stopped")}</p>
        ) : null}
        {/* The time joins the feedback line once the reply settles; a
            streaming reply has no settled instant yet. */}
        <ConversationMessageFooter
          key={message.anchorId ?? message.id}
          message={message}
          content={content}
          conversationId={conversationId}
          showFeedback={showFeedback}
          streaming={streaming}
        />
      </div>
    </article>
  );
}

export function ChatMessageEntry({
  message,
  contentOverride,
  interactiveCards = true,
  conversationId,
  feedbackEnabled = true,
  onRetry,
  onCheckRecovery,
  selectedDecisionId,
}: {
  readonly message: ChatMessage;
  readonly contentOverride?: ReactNode;
  readonly interactiveCards?: boolean;
  readonly conversationId?: string;
  readonly feedbackEnabled?: boolean;
  readonly onRetry?: () => Promise<void> | void;
  readonly onCheckRecovery?: () => Promise<unknown> | void;
  readonly selectedDecisionId?: string;
}) {
  useUiTranslation();
  if (
    message.role === "system" &&
    (message.id.startsWith("nyxagent-context-reset:") || message.id.startsWith("machine-handoff:"))
  ) {
    return (
      <p
        role="note"
        aria-label={message.id.startsWith("nyxagent-context-reset:") ? translateUi("Conversation context reset") : undefined}
        className="text-13 text-text-tertiary"
      >
        {message.content}
      </p>
    );
  }
  const authorName = [
    message.authorName?.trim(),
    message.role === "assistant" && message.voice ? translateUi("Voice") : undefined,
  ].filter(Boolean).join(" · ");
  if (message.role === "user" || message.role === "assistant") {
    return (
      <div className="flex flex-col gap-1">
        {authorName ? (
          <div
            className={cn(
              "text-12 text-text-tertiary",
              message.role === "user" ? "self-end" : undefined,
            )}
          >
            {authorName}
          </div>
        ) : null}
        <ChatMessageBubble
          message={message}
          contentOverride={contentOverride}
          selectedDecisionId={selectedDecisionId}
          interactiveCards={interactiveCards}
          conversationId={conversationId}
          feedbackEnabled={feedbackEnabled}
          onRetry={onRetry}
          onCheckRecovery={onCheckRecovery}
        />
      </div>
    );
  }
  const roleLabel = message.role.trim() || "Message";
  const displayName = authorName || roleLabel;
  return (
    <article
      aria-label={translateUi("{{value1}} {{value2}} message", { value1: displayName, value2: roleLabel })}
      className="flex gap-2.5"
    >
      <div className="mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-hairline bg-overlay text-text-tertiary">
        <MessageSquare className="h-3 w-3" />
      </div>
      <div className="min-w-0 max-w-[84%] flex-1 wrap-anywhere">
        <div className="type-secondary-emphasis text-foreground">{displayName}</div>
        {message.thinking ? (
          <p className="mt-1 text-13 italic text-text-tertiary">
            {message.thinking}
          </p>
        ) : null}
        {message.content ? (
          <div className="mt-1 text-14 text-foreground whitespace-pre-wrap">
            {message.content}
          </div>
        ) : null}
      </div>
    </article>
  );
}

function EmptyState({ children }: { readonly children?: ReactNode }) {
  useUiTranslation();
  return (
    <div className="flex flex-1 items-center justify-center px-6 text-center text-14 text-text-tertiary">
      {children ??
        translateUi("Ask NyxID to help with services, access, and account operations.")}
    </div>
  );
}

interface MessageRowProps {
  readonly message: ChatMessage;
  readonly conversationId: string | undefined;
  readonly feedbackEnabled: boolean;
  readonly renderMessage?: (message: ChatMessage) => ReactNode;
  readonly projectionVersion?: string | number;
  /** Windowed lists measure each mounted row. */
  readonly index?: number;
  readonly measure?: (element: HTMLDivElement | null) => void;
}

/**
 * A row renders again only when its message or the projection changes: a
 * streamed token re-renders the streaming row, not the whole transcript.
 * `renderMessage` is rebuilt on every parent render, so it must derive its
 * output from the message and state named in `projectionVersion`.
 */
const MessageRow = memo(
  function MessageRow({
    message,
    conversationId,
    feedbackEnabled,
    renderMessage,
    index,
    measure,
  }: MessageRowProps) {
    return (
      <div id={`message-${message.id}`} data-index={index} data-chat-message-index={index} ref={measure}>
        {renderMessage?.(message) ?? (
          <ChatMessageEntry
            message={message}
            conversationId={conversationId}
            feedbackEnabled={feedbackEnabled}
          />
        )}
      </div>
    );
  },
  (previous, next) =>
    previous.message === next.message &&
    previous.conversationId === next.conversationId &&
    previous.feedbackEnabled === next.feedbackEnabled &&
    previous.projectionVersion === next.projectionVersion &&
    previous.index === next.index &&
    previous.measure === next.measure &&
    Boolean(previous.renderMessage) === Boolean(next.renderMessage),
);

/**
 * Longer transcripts mount only the rows near the viewport, so a long thread
 * opens, streams and scrolls with a bounded DOM. Shorter ones stay whole, which
 * keeps the browser's find-in-page working where it matters most.
 */
export const WINDOW_AFTER_MESSAGES = 30;
/** `gap-4` at default display spacing; the rendered gap is read back. */
const DEFAULT_ROW_GAP_PX = 16;
const ROW_OVERSCAN = 6;

/** A first guess at a row's height; real heights replace it once measured. */
function estimateRowHeight(message: ChatMessage | undefined): number {
  if (!message) return 80;
  const lines = Math.ceil(message.content.length / (message.role === "user" ? 70 : 95));
  return Math.min(2400, (message.role === "user" ? 44 : 64) + 20 * lines);
}

/** `#message-<id>` links (voice transcripts) may point at an unmounted row. */
function hashMessageId(): string | undefined {
  const hash = typeof window === "undefined" ? "" : window.location.hash;
  if (!hash.startsWith("#message-")) return undefined;
  try {
    return decodeURIComponent(hash.slice("#message-".length));
  } catch {
    return undefined;
  }
}

export function ChatMessageList({
  session,
  bottomInset,
  emptyDescription,
  footer,
  notice,
  introduction,
  projectionVersion,
  renderMessage,
  feedbackEnabled = false,
  focusMessageId,
}: {
  readonly session: ChatSessionState | null;
  readonly bottomInset: number;
  readonly emptyDescription?: ReactNode;
  readonly footer?: ReactNode;
  readonly notice?: ReactNode;
  readonly introduction?: ReactNode;
  readonly projectionVersion?: string | number;
  readonly renderMessage?: (message: ChatMessage) => ReactNode;
  readonly feedbackEnabled?: boolean;
  /** A row to bring into view once (a linked review card), even when unmounted. */
  readonly focusMessageId?: string;
}) {
  useUiTranslation();
  const [detectedMessageId, setDetectedMessageId] = useState<string>();
  const scrollRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const followingRef = useRef(true);
  const lastScrollTopRef = useRef(0);
  const [awayFromLatest, setAwayFromLatest] = useState(false);
  const stopGlideRef = useRef<(() => void) | null>(null);
  useEffect(() => () => stopGlideRef.current?.(), []);
  const previousConversationRef = useRef<string | undefined>(undefined);
  const previousUserMessageRef = useRef<string | undefined>(undefined);
  const previousLastMessageRef = useRef<string | undefined>(undefined);
  const previousWindowedRef = useRef(false);
  const messages = useMemo(
    () => groupVoiceMessages(session?.messages ?? EMPTY_MESSAGES),
    [session?.messages],
  );
  // Windowing starts when a thread opens long, or while the reader follows the
  // newest message; never under a reader who scrolled up, whose place a mode
  // switch would lose. Once on, it stays on for that thread.
  const long = messages.length > WINDOW_AFTER_MESSAGES;
  const conversationKey = session?.conversationId ?? session?.clientId;
  const modeRef = useRef<{ readonly conversation?: string; readonly windowed: boolean }>({
    windowed: false,
  });
  if (modeRef.current.conversation !== conversationKey) {
    modeRef.current = { conversation: conversationKey, windowed: long };
  } else if (!modeRef.current.windowed && long && followingRef.current) {
    modeRef.current = { conversation: conversationKey, windowed: true };
  }
  const windowed = modeRef.current.windowed;
  const [scrollMargin, setScrollMargin] = useState(0);
  const [rowGap, setRowGap] = useState(DEFAULT_ROW_GAP_PX);
  const virtualizer = useVirtualizer({
    count: messages.length,
    enabled: windowed,
    getScrollElement: () => scrollRef.current,
    estimateSize: (index) => estimateRowHeight(messages[index]),
    getItemKey: (index) => messages[index]?.renderKey ?? messages[index]?.id ?? index,
    overscan: ROW_OVERSCAN,
    gap: rowGap,
    scrollMargin,
    // Match unwindowed jumps and reach scrollTop=0 for the first row, so
    // expanding the compact toolbar preserves the beginning of the thread.
    scrollPaddingStart: 24,
    // Keep the rows on screen in place when older messages load above them.
    anchorTo: "end",
    // A transcript opens at its newest message.
    initialOffset: () => (followingRef.current ? Number.MAX_SAFE_INTEGER : 0),
    useFlushSync: false,
  });
  const windowedRef = useRef(windowed);
  windowedRef.current = windowed;

  /**
   * A jump (opening a thread, sending) tells a windowed list where it is at
   * once, so the newest rows render without a blank frame. Following a growing
   * reply only moves the scrollbar: the rows at the end are already mounted.
   */
  const pinToBottom = (jump: boolean) => {
    const element = scrollRef.current;
    if (!element) return;
    if (jump && windowedRef.current) virtualizer.scrollToEnd();
    else element.scrollTop = element.scrollHeight;
    lastScrollTopRef.current = element.scrollTop;
    setAwayFromLatest(false);
  };
  const pinRef = useRef(pinToBottom);
  pinRef.current = pinToBottom;

  useLayoutEffect(() => {
    const element = scrollRef.current;
    const content = contentRef.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    // The viewport resizing, a streamed reply growing, or an image loading.
    const observer = new ResizeObserver(() => {
      // Display spacing scales the gap between rows; keep the windowed
      // geometry on the rendered value.
      if (content) {
        const gap = Number.parseFloat(getComputedStyle(content).rowGap);
        if (Number.isFinite(gap)) setRowGap((current) => (current === gap ? current : gap));
      }
      // An expanded introduction moves the windowed rows without resizing them.
      if (windowedRef.current) setScrollMargin(listRef.current?.offsetTop ?? 0);
      if (followingRef.current) pinRef.current(false);
      else setAwayFromLatest(element.scrollHeight - element.clientHeight - element.scrollTop > JUMP_TO_LATEST_DISTANCE);
    });
    observer.observe(element);
    if (content) observer.observe(content);
    return () => observer.disconnect();
  }, []);
  // Rows are positioned below the notice; the virtualizer needs that offset.
  useLayoutEffect(() => {
    const offset = windowed ? (listRef.current?.offsetTop ?? 0) : 0;
    if (offset !== scrollMargin) setScrollMargin(offset);
  }, [notice, scrollMargin, windowed]);
  const terminalAssistant = messages.at(-1);
  const emptyTerminal = Boolean(
    session &&
      session.status !== "streaming" &&
      session.status !== "draft" &&
      session.status !== "stopped" &&
      terminalAssistant?.role === "assistant" &&
      terminalAssistant.status !== "stopped" &&
      !terminalAssistant.content.trim() &&
      !terminalAssistant.error &&
      !(
        terminalAssistant.steps?.length ||
        terminalAssistant.toolCalls?.length ||
        terminalAssistant.images?.length
      ) &&
      !(terminalAssistant.artifacts?.length ||
        terminalAssistant.authorizationBlockers?.length ||
        terminalAssistant.connectLinks?.length),
  );
  useEffect(() => {
    if (!emptyTerminal) return;
    const messageId = terminalAssistant?.id;
    const timer = setTimeout(() => setDetectedMessageId(messageId), 700);
    return () => clearTimeout(timer);
  }, [emptyTerminal, terminalAssistant?.id]);
  const emptyTurnDetected =
    emptyTerminal && detectedMessageId === terminalAssistant?.id;

  const latestUserMessageId = [...messages]
    .reverse()
    .find((message) => message.role === "user" && !message.steering)?.id;
  useLayoutEffect(() => {
    const conversationChanged =
      previousConversationRef.current !== session?.conversationId;
    const previousTail = messages.findIndex((message) => (message.renderKey ?? message.id) === previousLastMessageRef.current);
    const latestUser = messages.findIndex((message) => message.id === latestUserMessageId);
    const newUserMessage = Boolean(
      latestUserMessageId &&
      previousUserMessageRef.current !== latestUserMessageId &&
      (!previousLastMessageRef.current || (previousTail >= 0 && latestUser > previousTail)),
    );
    const windowedChanged = previousWindowedRef.current !== windowed;
    const jump = conversationChanged || newUserMessage || windowedChanged;
    if (conversationChanged || newUserMessage) followingRef.current = true;
    previousConversationRef.current = session?.conversationId;
    previousUserMessageRef.current = latestUserMessageId;
    previousLastMessageRef.current = messages.at(-1)?.renderKey ?? messages.at(-1)?.id;
    previousWindowedRef.current = windowed;
    if (followingRef.current) pinRef.current(jump);
  }, [
    windowed,
    bottomInset,
    latestUserMessageId,
    messages,
    projectionVersion,
    session?.conversationId,
  ]);

  // Bring a linked row into view once, mounting it first when it is windowed out.
  const focusIndex = focusMessageId
    ? messages.findIndex((message) =>
        message.id === focusMessageId ||
        message.voiceGroup?.some((segment) => segment.id === focusMessageId))
    : -1;
  const focusedRef = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (!focusMessageId) {
      focusedRef.current = undefined;
      return;
    }
    if (focusIndex < 0 || focusedRef.current === focusMessageId) return;
    focusedRef.current = focusMessageId;
    followingRef.current = false;
    if (windowed) virtualizer.scrollToIndex(focusIndex, { align: "center" });
    else scrollRef.current?.querySelector(`[data-chat-message-index="${focusIndex}"]`)?.scrollIntoView({ block: "center" });
  }, [focusIndex, focusMessageId, virtualizer, windowed]);
  const messagesRef = useRef(messages);
  messagesRef.current = messages;
  const revealedHashRef = useRef<string | undefined>(undefined);
  const revealHash = useCallback(() => {
    const id = hashMessageId();
    const index = id
      ? messagesRef.current.findIndex((message) =>
          message.id === id || message.voiceGroup?.some((segment) => segment.id === id))
      : -1;
    if (index < 0 || !windowedRef.current) return;
    revealedHashRef.current = id;
    followingRef.current = false;
    virtualizer.scrollToIndex(index, { align: "center" });
  }, [virtualizer]);
  useEffect(() => {
    window.addEventListener("hashchange", revealHash);
    return () => window.removeEventListener("hashchange", revealHash);
  }, [revealHash]);
  // A link opened with the hash already set: reveal it once its row has loaded.
  const hashTargetLoaded = messages.some((message) =>
    message.id === hashMessageId() ||
    message.voiceGroup?.some((segment) => segment.id === hashMessageId()));
  useEffect(() => {
    if (hashTargetLoaded && windowed && revealedHashRef.current !== hashMessageId()) revealHash();
  }, [hashTargetLoaded, revealHash, windowed]);

  function handleScroll(event: UIEvent<HTMLDivElement>) {
    const element = event.currentTarget;
    const distance =
      element.scrollHeight - element.clientHeight - element.scrollTop;
    if (distance <= 48) followingRef.current = true;
    else if (element.scrollTop < lastScrollTopRef.current - 1) {
      followingRef.current = false;
    }
    lastScrollTopRef.current = element.scrollTop;
    setAwayFromLatest(distance > JUMP_TO_LATEST_DISTANCE);
  }

  function jumpToLatest() {
    const element = scrollRef.current;
    if (!element) return;
    stopGlideRef.current?.();
    followingRef.current = true;
    // A windowed list jumps: its rows near the end are not mounted yet.
    if (windowed || prefersReducedMotion()) pinRef.current(true);
    else {
      stopGlideRef.current = glideToEnd(element, () => {
        followingRef.current = true;
        pinRef.current(false);
      });
    }
  }

  const rows = windowed
    ? virtualizer.getVirtualItems().map((item) => ({ index: item.index, start: item.start }))
    : messages.map((_, index) => ({ index, start: 0 }));
  const firstStart = rows[0]?.start ?? scrollMargin;

  function navigateToMessage(index: number) {
    const element = scrollRef.current;
    if (!element) return;
    followingRef.current = index === messages.length - 1;
    if (followingRef.current) pinRef.current(true);
    else if (windowed) virtualizer.scrollToIndex(index, { align: "start" });
    else {
      const row = element.querySelector<HTMLElement>(`[data-chat-message-index="${index}"]`);
      if (row) element.scrollTop += row.getBoundingClientRect().top - element.getBoundingClientRect().top - 24;
    }
    lastScrollTopRef.current = element.scrollTop;
  }

  return (
    <div data-chat-transcript-viewport="" className="relative flex min-h-0 min-w-0 flex-1">
      <div
        ref={scrollRef}
        onScroll={handleScroll}
        data-chat-transcript=""
        data-scroll-fade=""
        data-composer-mask={bottomInset > 0 ? "" : undefined}
        className="relative min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain px-4 sm:pl-6 sm:pr-[calc(var(--spacing)*6+var(--chat-index-width,0px))] md:pl-10 md:pr-[calc(var(--spacing)*10+var(--chat-index-width,0px))]"
        // The windowed list anchors rows itself; the browser's anchoring would double it.
        style={{ ...(windowed ? { overflowAnchor: "none" } : {}), "--composer-fade": `${bottomInset}px` } as CSSProperties}
      >
        <div
          ref={contentRef}
          className="mx-auto flex min-h-full w-full max-w-[var(--chat-content-width,758px)] flex-col gap-4 pt-6"
          style={{ paddingBottom: Math.max(bottomInset + 24, 96) }}
        >
          {introduction ? <div className="shrink-0" onClickCapture={(event) => {
            const summary = event.target instanceof Element ? event.target.closest("summary") : null;
            // Pause before a native summary toggle and its async content resize.
            if (summary?.parentElement instanceof HTMLDetailsElement && event.currentTarget.contains(summary)) followingRef.current = false;
          }}>{introduction}</div> : null}
          {notice ? (
            <div
              role="status"
              className={cn(STATUS_CARD_MAX_W, BANNER_FRAME, BANNER_NEUTRAL, "text-muted-foreground")}
            >
              <div className={BANNER_ROW}>{notice}</div>
            </div>
          ) : null}
          {!messages.length && !introduction ? <EmptyState>{emptyDescription}</EmptyState> : null}
          {/* One element tree in both modes, so crossing the threshold never
              remounts a row (or restarts a streaming reply's reveal). */}
          <div
            ref={listRef}
            className={windowed ? "relative w-full" : "contents"}
            style={windowed ? { height: virtualizer.getTotalSize() } : undefined}
          >
            <div
              className={windowed ? "absolute inset-x-0 top-0 flex flex-col gap-4" : "contents"}
              style={
                windowed ? { transform: `translateY(${String(firstStart - scrollMargin)}px)` } : undefined
              }
            >
              {rows.map(({ index }) => {
                const message = messages[index]!;
                return (
                  <MessageRow
                    key={message.renderKey ?? message.id}
                    message={message}
                    conversationId={session?.conversationId}
                    feedbackEnabled={feedbackEnabled}
                    renderMessage={renderMessage}
                    projectionVersion={projectionVersion}
                    index={index}
                    measure={windowed ? virtualizer.measureElement : undefined}
                  />
                );
              })}
            </div>
          </div>
          {footer}
          {emptyTurnDetected ? (
            <span data-empty-turn-error className="sr-only" aria-hidden="true" />
          ) : null}
        </div>
      </div>
      <ChatIndexRail key={conversationKey} messages={messages} scrollRef={scrollRef} bottomInset={bottomInset} onNavigate={navigateToMessage} />
      <JumpToLatestButton visible={awayFromLatest} bottomInset={bottomInset} onJump={jumpToLatest} />
    </div>
  );
}
