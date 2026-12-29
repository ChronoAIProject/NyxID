import { useState, type ReactNode } from "react";
import { Check, X } from "lucide-react";
import { useCardTranslation } from "@/components/assistant/card-language";
import type { translateUi as translate } from "@/i18n/use-ui-translation";
import { Badge } from "@/components/ui/badge";
import { STATUS_CARD_MAX_W } from "@/lib/assistant/banner";
import { actionRiskLabel, confirmationReason } from "@/lib/assistant/nyxbot-labels";
import { cn } from "@/lib/utils";
import type {
  AutomationReviewDeliverTo,
  AutomationReviewSchedule,
  AutomationReviewState,
  NyxAgentAcknowledgement,
  NyxAgentAutomationUpdateReview,
} from "@/schemas/assistant-nyxagent";
import { TimeLeft, URGENT_THRESHOLD_MS, remainingLabel } from "./blocks/approval-card";
import { DecisionCardActions } from "./decision-card-actions";
import { DecisionReview } from "./decision-review";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_BOX } from "./ui/surfaces";

const PROPOSED_PREVIEW_CHARS = 320;
const PROPOSED_PREVIEW_LINES = 6;
const CURRENT_PREVIEW_CHARS = 200;
const CURRENT_PREVIEW_LINES = 4;
const STACK_PREVIEW_CHARS = 180;
const STACK_PREVIEW_LINES = 3;

function truncatePreview(text: string, maxChars: number, maxLines: number): {
  readonly truncated: boolean;
  readonly preview: string;
} {
  const lines = text.split("\n");
  const overLines = lines.length > maxLines;
  const lineCapped = overLines ? lines.slice(0, maxLines).join("\n") : text;
  if (lineCapped.length > maxChars) {
    return { truncated: true, preview: `${lineCapped.slice(0, maxChars).trimEnd()}…` };
  }
  if (overLines) {
    return { truncated: true, preview: `${lineCapped.trimEnd()}…` };
  }
  return { truncated: false, preview: text };
}

function fieldLabel(translateUi: typeof translate, field: string): string {
  switch (field) {
    case "label":
      return translateUi("Name");
    case "paused":
      return translateUi("Status");
    case "schedule":
      return translateUi("Schedule");
    case "agent":
      return translateUi("Target agent");
    case "thread_policy":
      return translateUi("Thread");
    case "instruction":
      return translateUi("Instruction");
    case "deliver_to":
      return translateUi("Delivery");
    case "overlap":
      return translateUi("If still running");
    case "confirmation_policy":
      return translateUi("Confirm webhook actions");
    default:
      return field;
  }
}

function formatSchedule(
  translateUi: typeof translate,
  schedule: AutomationReviewSchedule | null | undefined,
): string {
  if (!schedule) return "—";
  const parts = [schedule.description];
  if (schedule.expression) {
    parts[0] = `${schedule.description} (${schedule.expression})`;
  }
  if (schedule.start) {
    parts.push(translateUi("from {{value}}", { value: schedule.start }));
  }
  if (schedule.end) {
    parts.push(translateUi("until {{value}}", { value: schedule.end }));
  }
  if (schedule.max_runs != null) {
    parts.push(translateUi("max {{count}} runs", { count: schedule.max_runs }));
  }
  if (schedule.grace_seconds != null) {
    parts.push(translateUi("grace {{seconds}}s", { seconds: schedule.grace_seconds }));
  }
  return parts.join(" · ");
}

function formatDeliverTo(
  translateUi: typeof translate,
  deliverTo: AutomationReviewDeliverTo | null | undefined,
): string {
  if (!deliverTo) return "—";
  switch (deliverTo.type) {
    case "thread":
      return translateUi("Web thread");
    case "notification":
      return translateUi("Mobile push delivery");
    case "chat": {
      const meta = [deliverTo.platform, deliverTo.label].filter(Boolean).join(" · ");
      return meta || translateUi("Chat");
    }
  }
}

function formatStateField(
  translateUi: typeof translate,
  field: string,
  state: AutomationReviewState,
  other?: AutomationReviewState,
): string {
  switch (field) {
    case "label":
      return state.label;
    case "paused":
      return state.status === "disabled" ? translateUi("Paused") : translateUi("Active");
    case "schedule":
      return formatSchedule(translateUi, state.schedule);
    case "agent": {
      const name = state.agent_name || translateUi("Agent unavailable");
      return other && state.agent_id && state.agent_id !== other.agent_id && state.agent_name === other.agent_name
        ? `${name} (${state.agent_id})` : name;
    }
    case "thread_policy":
      switch (state.thread_policy) {
        case "home":
          return translateUi("Home thread");
        case "dedicated":
          return translateUi("One thread for this automation");
        case "new":
          return translateUi("New thread each run");
        default:
          return "—";
      }
    case "instruction":
      return state.instruction ?? "";
    case "deliver_to": {
      const target = state.deliver_to;
      const name = formatDeliverTo(translateUi, target);
      return target?.type === "chat" && other?.deliver_to?.type === "chat" &&
        target.chat_id !== other.deliver_to.chat_id && name === formatDeliverTo(translateUi, other.deliver_to)
        ? `${name} (${target.chat_id})` : name;
    }
    case "overlap":
      return state.overlap === "queue" ? translateUi("Queue one") : translateUi("Skip");
    case "confirmation_policy":
      return state.confirmation_policy === "destructive"
        ? translateUi("Only destructive actions")
        : translateUi("Every changing action (recommended)");
    default:
      return "—";
  }
}

function InstructionDiff({
  currentText,
  proposedText,
}: {
  readonly currentText: string;
  readonly proposedText: string;
}) {
  const { t: translateUi } = useCardTranslation();
  const [showFullProposed, setShowFullProposed] = useState(false);
  const [showFullCurrent, setShowFullCurrent] = useState(false);
  const proposed = truncatePreview(proposedText, PROPOSED_PREVIEW_CHARS, PROPOSED_PREVIEW_LINES);
  const current = truncatePreview(currentText, CURRENT_PREVIEW_CHARS, CURRENT_PREVIEW_LINES);

  return (
    <div className="space-y-2">
      <div className="space-y-1">
        <p className="text-12 text-text-tertiary">{translateUi("Current instruction")}</p>
        <pre className="whitespace-pre-wrap break-words rounded-lg border border-line bg-muted/40 p-2.5 font-mono text-12 text-muted-foreground">
          {showFullCurrent || !current.truncated ? currentText : current.preview}
        </pre>
        {current.truncated ? (
          <AssistantButton
            variant="text"
            aria-expanded={showFullCurrent}
            onClick={() => setShowFullCurrent((open) => !open)}
          >
            {showFullCurrent
              ? translateUi("Hide full current instruction")
              : translateUi("Show full current instruction")}
          </AssistantButton>
        ) : null}
      </div>
      <div className="space-y-1">
        <p className="text-12 text-muted-foreground">{translateUi("Proposed instruction")}</p>
        <pre className="whitespace-pre-wrap break-words rounded-lg border border-border bg-muted p-3 font-mono text-13 text-foreground">
          {showFullProposed || !proposed.truncated ? proposedText : proposed.preview}
        </pre>
        {proposed.truncated ? (
          <AssistantButton
            variant="text"
            aria-expanded={showFullProposed}
            onClick={() => setShowFullProposed((open) => !open)}
          >
            {showFullProposed
              ? translateUi("Show less")
              : translateUi("Show full instruction")}
          </AssistantButton>
        ) : null}
      </div>
    </div>
  );
}

function UnchangedInstruction({ text }: { readonly text: string }) {
  const { t: translateUi } = useCardTranslation();
  const [expanded, setExpanded] = useState(false);
  const preview = truncatePreview(text, CURRENT_PREVIEW_CHARS, CURRENT_PREVIEW_LINES);

  return (
    <div className="space-y-1">
      <pre className="whitespace-pre-wrap break-words rounded-md bg-muted/40 p-2 font-mono text-12 text-muted-foreground">
        {expanded || !preview.truncated ? text : preview.preview}
      </pre>
      {preview.truncated ? (
        <AssistantButton
          variant="text"
          aria-expanded={expanded}
          onClick={() => setExpanded((open) => !open)}
        >
          {expanded ? translateUi("Show less") : translateUi("Show full instruction")}
        </AssistantButton>
      ) : null}
    </div>
  );
}

function ReviewMetaRow({
  acknowledgement,
  review,
  now,
}: {
  readonly acknowledgement: NyxAgentAcknowledgement;
  readonly review: NyxAgentAutomationUpdateReview;
  readonly now: number;
}) {
  const { t: translateUi } = useCardTranslation();
  const remainingMs = Date.parse(acknowledgement.expires_at) - now;
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1 type-secondary-emphasis text-muted-foreground">
      <Badge variant={review.stale ? "destructive" : "secondary"}>
        {review.stale ? translateUi("Stale") : translateUi("Pending")}
      </Badge>
      <span>
        {review.source === "webhook"
          ? translateUi("Webhook automation")
          : translateUi("Scheduled automation")}
      </span>
      <TimeLeft
        label={remainingLabel(translateUi, remainingMs)}
        urgent={remainingMs < URGENT_THRESHOLD_MS}
      />
    </div>
  );
}

function ReviewIdentifiers({ review }: { readonly review: NyxAgentAutomationUpdateReview }) {
  const { t: translateUi } = useCardTranslation();
  const chatIds = new Set<string>();
  const agentIds = new Set<string>();
  for (const state of [review.current, review.proposed]) {
    if (state.deliver_to?.type === "chat") chatIds.add(state.deliver_to.chat_id);
    if (state.agent_id) agentIds.add(state.agent_id);
  }
  return <details className="break-words type-secondary text-muted-foreground">
    <summary className="cursor-pointer type-secondary-emphasis">{translateUi("Details")}</summary>
    <dl className="mt-2 space-y-1">
      <div><dt className="inline">{translateUi("Trigger ID")} · </dt><dd className="inline"><code>{review.trigger_id}</code></dd></div>
      {[...agentIds].map(id => <div key={`agent-${id}`}><dt className="inline">{translateUi("Agent")} · </dt><dd className="inline"><code>{id}</code></dd></div>)}
      {[...chatIds].map(id => <div key={`chat-${id}`}><dt className="inline">{translateUi("Chat ID")} · </dt><dd className="inline"><code>{id}</code></dd></div>)}
    </dl>
  </details>;
}

function ReviewDetails({
  acknowledgement,
  review,
  now,
  error,
  showTitle,
}: {
  readonly acknowledgement: NyxAgentAcknowledgement;
  readonly review: NyxAgentAutomationUpdateReview;
  readonly now: number;
  readonly error?: string;
  readonly showTitle: boolean;
}) {
  const { t: translateUi } = useCardTranslation();
  const cardTitle = translateUi("Update automation: {{name}}", { name: review.current.label });
  return (
    <div className="space-y-3">
      <ReviewMetaRow acknowledgement={acknowledgement} review={review} now={now} />
      {showTitle ? (
        <h3 className="break-words type-assistant-request-title-compact text-foreground">
          {cardTitle}
        </h3>
      ) : null}
      <ReviewIdentifiers review={review} />
      {acknowledgement.confirmation ? (
        <p className="break-words text-13 text-muted-foreground">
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
      {review.stale ? (
        <p
          role="alert"
          className="rounded-lg border border-stop/30 bg-stop-soft px-3 py-2 text-13 text-stop"
        >
          {translateUi(
            "This automation changed after this confirmation was requested. Deny this request and ask NyxBot to review the current automation.",
          )}
        </p>
      ) : null}
      <div className="space-y-2 rounded-lg border border-line bg-background/50 p-3">
        <p className="type-group-label uppercase tracking-[1.5px] text-text-tertiary">
          {translateUi("Changes")}
        </p>
        {review.changed_fields.length === 0 ? (
          <p className="text-13 text-muted-foreground">{translateUi("No fields change.")}</p>
        ) : (
          <dl className="space-y-2.5">
            {review.changed_fields.map((field) => (
              <div key={field} className="space-y-1">
                <dt className="type-row-title text-foreground">{fieldLabel(translateUi, field)}</dt>
                <dd className="text-13">
                  {field === "instruction" ? (
                    <InstructionDiff
                      currentText={review.current.instruction ?? ""}
                      proposedText={review.proposed.instruction ?? ""}
                    />
                  ) : (
                    <span className="break-words">
                      <span className="text-text-tertiary line-through">
                        {formatStateField(translateUi, field, review.current, review.proposed)}
                      </span>
                      {" → "}
                      <span className="text-foreground">
                        {formatStateField(translateUi, field, review.proposed, review.current)}
                      </span>
                    </span>
                  )}
                </dd>
              </div>
            ))}
          </dl>
        )}
      </div>
      {review.unchanged_fields.length > 0 ? (
        <div className="space-y-2 rounded-lg border border-line bg-muted/20 p-3">
          <p className="type-group-label uppercase tracking-[1.5px] text-text-tertiary">
            {translateUi("Unchanged")}
          </p>
          <dl className="space-y-1.5">
            {review.unchanged_fields.map((field) => (
              <div
                key={field}
                className={
                  field === "instruction"
                    ? "space-y-1"
                    : "flex flex-wrap items-baseline justify-between gap-x-3 gap-y-0.5 text-13"
                }
              >
                <dt className="text-13 text-muted-foreground">{fieldLabel(translateUi, field)}</dt>
                <dd className="min-w-0 break-words text-13 text-foreground">
                  {field === "instruction" ? (
                    <UnchangedInstruction text={review.current.instruction ?? ""} />
                  ) : (
                    formatStateField(translateUi, field, review.current)
                  )}
                </dd>
              </div>
            ))}
          </dl>
        </div>
      ) : null}
      <p className="border-y border-line py-3 type-body text-muted-foreground">
        {translateUi("This confirmation applies once, to this action only.")}
        {translateUi(" Allowing lets the assistant continue as soon as it finishes its reply.")}
      </p>
      {acknowledgement.review_path ? (
        <a
          className="inline-block rounded-sm type-secondary-emphasis text-violet-deep underline underline-offset-4 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep"
          href={acknowledgement.review_path}
        >
          {translateUi("Open request")}
        </a>
      ) : null}
      {error ? (
        <p role="alert" className="type-body text-stop">
          {translateUi(error)}
        </p>
      ) : null}
    </div>
  );
}

export function AutomationUpdateReviewCard({
  acknowledgement,
  review,
  pinned,
  now,
  deciding,
  error,
  onDecision,
}: {
  readonly acknowledgement: NyxAgentAcknowledgement;
  readonly review: NyxAgentAutomationUpdateReview;
  readonly pinned: boolean;
  readonly now: number;
  readonly deciding: boolean;
  readonly error?: string;
  readonly onDecision: (choice: "allow" | "deny") => void;
}) {
  const { t: translateUi, language } = useCardTranslation();
  const cardTitle = translateUi("Update automation: {{name}}", { name: review.current.label });
  const actions: ReactNode = (
    <div className="flex flex-wrap items-center gap-2">
      <AssistantButton
        size="sm"
        disabled={deciding || review.stale}
        onClick={() => onDecision("allow")}
      >
        <Check aria-hidden />
        {translateUi("Allow")}
      </AssistantButton>
      <AssistantButton variant="deny" disabled={deciding} onClick={() => onDecision("deny")}>
        <X aria-hidden />
        {translateUi("Deny")}
      </AssistantButton>
      <span className="type-body text-faint">
        {translateUi("Nothing happens until you decide.")}
      </span>
    </div>
  );

  if (pinned) {
    const changedLabels = review.changed_fields.map((field) => fieldLabel(translateUi, field));
    const unchangedLabels = review.unchanged_fields.map((field) => fieldLabel(translateUi, field));
    const instructionChanged = review.changed_fields.includes("instruction");
    const stackPreview = instructionChanged && review.proposed.instruction
      ? (
        <pre className="whitespace-pre-wrap break-words rounded-md bg-muted p-2 font-mono text-12 text-foreground">
          {truncatePreview(review.proposed.instruction, STACK_PREVIEW_CHARS, STACK_PREVIEW_LINES).preview}
        </pre>
      )
      : review.changed_fields.length > 0
        ? (
          <div className="space-y-1 text-12">
            {review.changed_fields.slice(0, 2).map((field) => (
              <p key={field} className="truncate">
                <span className="text-muted-foreground">{fieldLabel(translateUi, field)}: </span>
                <span className="text-text-tertiary line-through">
                  {formatStateField(translateUi, field, review.current, review.proposed)}
                </span>
                {" → "}
                <span className="text-foreground">
                  {formatStateField(translateUi, field, review.proposed, review.current)}
                </span>
              </p>
            ))}
          </div>
        )
        : undefined;

    return (
      <DecisionReview
        title={cardTitle}
        busy={deciding}
        onDeny={() => onDecision("deny")}
        actions={actions}
        summary={
          <>
            <ReviewMetaRow acknowledgement={acknowledgement} review={review} now={now} />
            {changedLabels.length > 0 ? (
              <p className="break-words">
                {translateUi("Changes: {{fields}}", { fields: changedLabels.join(", ") })}
              </p>
            ) : null}
            {unchangedLabels.length > 0 ? (
              <p className="break-words">
                {translateUi("Unchanged: {{fields}}", { fields: unchangedLabels.join(", ") })}
              </p>
            ) : null}
            {review.stale ? (
              <p role="alert" className="text-stop">
                {translateUi(
                  "This automation changed after this confirmation was requested. Deny this request and ask NyxBot to review the current automation.",
                )}
              </p>
            ) : null}
            {error ? (
              <p role="alert" className="text-stop">
                {translateUi(error)}
              </p>
            ) : null}
          </>
        }
        preview={stackPreview}
      >
        <ReviewDetails
          acknowledgement={acknowledgement}
          review={review}
          now={now}
          error={error}
          showTitle={false}
        />
      </DecisionReview>
    );
  }

  return (
    <section
      lang={language}
      aria-label={cardTitle}
      className={cn(ASSISTANT_BOX, STATUS_CARD_MAX_W, "ml-[30px] space-y-3 rounded-[18px] p-5")}
    >
      <ReviewDetails
        acknowledgement={acknowledgement}
        review={review}
        now={now}
        error={error}
        showTitle={true}
      />
      <DecisionCardActions>{actions}</DecisionCardActions>
    </section>
  );
}
