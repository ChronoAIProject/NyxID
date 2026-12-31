import { useCardTranslation } from "@/components/assistant/card-language";
import { workspaceNames, workspaceQuestion } from "@/lib/assistant/notification-presentation";
import { useState, type ReactNode } from "react";
import { Link } from "@tanstack/react-router";
import {
  BellRing,
  CalendarClock,
  ChevronRight,
  ListChecks,
  MessageCircle,
  MessageSquareReply,
  PlugZap,
  Radio,
  ShieldCheck,
  ShieldQuestionMark,
  ShieldX,
} from "lucide-react";
import { AgentAvatar, type AvatarAgent } from "@/components/assistant/nyxbot-agent-avatar";
import { MessageTime } from "@/components/assistant/message-time";
import { ToolImage } from "./blocks/tool-image";
import type { ChatMessage } from "@/lib/assistant/chat-types";
import {
  describeChannelBot,
  describeEventNotice,
  eventNotices,
  type EventNotice,
  type EventNoticeTone,
} from "@/lib/assistant/nyxbot-labels";
import { cn } from "@/lib/utils";
import { ACCORDION_MAX_W, BANNER_CHEVRON, BANNER_FRAME, BANNER_NEUTRAL, BANNER_ROW } from "@/lib/assistant/banner";

const TONE: Record<EventNoticeTone, string> = {
  neutral: "text-text-tertiary",
  success: "text-success",
  warning: "text-warning",
  destructive: "text-destructive",
};

function NoticeIcon({ notice }: { readonly notice: EventNotice }) {
  const className = cn("h-3.5 w-3.5 shrink-0", TONE[notice.tone]);
  switch (notice.kind) {
    case "reply":
      return <MessageSquareReply aria-hidden="true" className={className} />;
    case "request":
      return <ShieldQuestionMark aria-hidden="true" className={className} />;
    case "decision":
    case "approval":
      return notice.tone === "success" ? (
        <ShieldCheck aria-hidden="true" className={className} />
      ) : (
        <ShieldX aria-hidden="true" className={className} />
      );
    case "connection":
      return <PlugZap aria-hidden="true" className={className} />;
    case "channel":
      return <Radio aria-hidden="true" className={className} />;
    case "message":
      return <MessageCircle aria-hidden="true" className={className} />;
    case "task":
      return <ListChecks aria-hidden="true" className={className} />;
    case "notice":
      return <BellRing aria-hidden="true" className={className} />;
  }
}

/** One NyxID notice as a compact row: icon, one line, details on demand. */
function EventRow({
  notice,
  icon,
  action,
}: {
  readonly notice: EventNotice;
  readonly icon?: ReactNode;
  readonly action?: ReactNode;
}) {
  const { t: translateUi } = useCardTranslation();
  const [open, setOpen] = useState(false);
  const head = (
    <>
      {icon ?? <NoticeIcon notice={notice} />}
      {notice.answerHref && !notice.detail
        ? <a className="min-w-0 flex-1 type-action-link text-violet-deep" href={notice.answerHref}>{notice.summary}</a>
        : <span className="min-w-0 flex-1 truncate text-muted-foreground">{notice.summary}</span>}
    </>
  );
  return (
    <div role="note" aria-label={translateUi("NyxID event: {{value1}}", { value1: notice.summary })}>
      {notice.detail ? (
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((value) => !value)}
          className={cn(BANNER_ROW, "transition-colors hover:bg-overlay")}
        >
          {head}
          <ChevronRight
            aria-hidden="true"
            className={cn(BANNER_CHEVRON, open && "rotate-90")}
          />
        </button>
      ) : (
        <div className={BANNER_ROW}>{head}</div>
      )}
      {open && notice.detail ? (
        <div className="border-t border-hairline px-3 py-2">
          <p className="max-h-64 overflow-y-auto whitespace-pre-wrap break-words text-muted-foreground">
            {notice.detail}
          </p>
          {action}
        </div>
      ) : null}
    </div>
  );
}

/** The message an automation run starts with: its name, the instruction on demand. */
function AutomationNotice({ message }: { readonly message: ChatMessage }) {
  const { t: translateUi } = useCardTranslation();
  // A webhook automation records the event payload as its own message.
  const payload = message.id.startsWith("trigger-event:");
  const label = message.automation?.label;
  const summary = `${payload ? "Webhook event" : "Automation"}${label ? ` · ${label}` : " run"}`;
  return (
    <div role="group" aria-label={translateUi("NyxID updates")} className={cn(ACCORDION_MAX_W, BANNER_FRAME, BANNER_NEUTRAL)}>
      <EventRow
        notice={{ kind: "notice", tone: "neutral", summary, detail: message.content.trim() || undefined }}
        icon={<CalendarClock aria-hidden="true" className="h-3.5 w-3.5 shrink-0 text-text-tertiary" />}
        action={
          <Link
            to="/assistant/automations"
            className="mt-2 inline-block type-row-title text-muted-foreground underline hover:text-foreground"
          >{translateUi("Open Automations")}</Link>
        }
      />
    </div>
  );
}

/**
 * The NyxID notices that woke the agent (a specialist replied or asked for
 * access, a decision was made, a connection or channel bot finished, a
 * background task returned) or the automation run that started it. Not
 * something the user said, so it is one compact frame with a row per notice
 * rather than a bubble.
 */
export function NyxBotEventNotice({ message }: { readonly message: ChatMessage }) {
  const { t: translateUi } = useCardTranslation();
  if (message.origin === "trigger" || message.automation) {
    return <AutomationNotice message={message} />;
  }
  const ask = message.workspaceAsk;
  if (ask) {
    const { actor, target } = workspaceNames(ask.sender, ask.title, ask, translateUi);
    const question = workspaceQuestion(ask.kind, ask.question, translateUi);
    const query = new URLSearchParams({ workspace: ask.workspace });
    if (ask.item) query.set("item", ask.item);
    query.set("ask", ask.ask);
    return (
      <div role="note" className={cn(ACCORDION_MAX_W, BANNER_FRAME, BANNER_NEUTRAL, "space-y-1 p-3 wrap-anywhere")}>
        {ask.count > 1 && <p className="type-secondary-emphasis">{translateUi("{{count}} requests need you", { count: ask.count })}</p>}
        <p className="type-secondary text-muted-foreground"><bdi>{actor}</bdi> · <bdi>{target}</bdi></p>
        <p className="text-16 text-foreground">{ask.shortened ? translateUi("{{question}} (shortened)", { question }) : question}</p>
        <a className="inline-block type-action-link text-violet-deep" href={`/assistant/workspaces?${query}`}>
          {translateUi("Open request")}
        </a>
      </div>
    );
  }
  const notices = eventNotices(message.content).map((text, index) => {
    const bot = message.channelBotNotices?.[index];
    return (bot && describeChannelBot(bot, translateUi, text)) ?? describeEventNotice(text, translateUi);
  });
  return (
    <div
      role="group"
      aria-label={translateUi("NyxID updates")}
      className={cn(ACCORDION_MAX_W, BANNER_FRAME, BANNER_NEUTRAL, "divide-y divide-hairline")}
    >
      {notices.map((notice, index) => (
        <EventRow key={index} notice={notice} action={notice.detail && notice.answerHref &&
          <a className="type-action-link text-violet-deep" href={notice.answerHref}>{translateUi("Answer")}</a>} />
      ))}
      {message.images?.length ? (
        <div className="flex flex-wrap gap-2 p-3">
          {message.images.map((image) => <ToolImage key={image.id} image={image} />)}
        </div>
      ) : null}
    </div>
  );
}

const NYXBOT_MARK = { id: "nyxbot", name: "NyxBot", kind: "nyxbot" } as const;

/** An instruction NyxBot sent to this specialist: shaped like a user turn, labelled as NyxBot's. */
export function NyxBotOrchestratorMessage({
  message,
  nyxbot,
}: {
  readonly message: ChatMessage;
  /** The owner's NyxBot, so the mark shows its chosen avatar. */
  readonly nyxbot?: AvatarAgent;
}) {
  const { t: translateUi } = useCardTranslation();
  return (
    <article aria-label={translateUi("Message from NyxBot")} className="group/message flex flex-col items-end gap-1">
      <div className="flex items-center gap-1.5 text-12 text-text-tertiary">
        <AgentAvatar agent={nyxbot ?? NYXBOT_MARK} size="xs" />{translateUi("From NyxBot")}</div>
      <div className="ml-auto max-w-[90%] whitespace-pre-wrap rounded-lg border border-hairline bg-overlay px-3 py-2 text-16 text-foreground [overflow-wrap:anywhere] sm:max-w-[78%]">
        {message.content}
      </div>
      <MessageTime value={message.timestamp} reveal />
    </article>
  );
}
