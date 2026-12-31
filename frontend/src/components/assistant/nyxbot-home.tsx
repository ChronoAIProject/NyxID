import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Trans } from "react-i18next";
import { appI18n } from "@/i18n/instance";
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { AgentStatusDot } from "@/components/assistant/nyxbot-agent-panels";
import { nyxBotOf } from "@/hooks/use-nyxbot-agents";
import { useTriggers } from "@/hooks/use-triggers";
import { AWAY_PREVIEW, awayItems } from "@/lib/assistant/nyxbot-away";
import {
  AGENT_STATUS_LABEL,
  agentTitle,
  greetingFor,
} from "@/lib/assistant/nyxbot-labels";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { cn, formatRelativeTime } from "@/lib/utils";
import type { AssistantAgent } from "@/schemas/assistant-nyxagent";
import type { NextStep } from "@/schemas/assistant-onboarding";
import type { TriggerResponse } from "@/schemas/triggers";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_CHIP_CONTROL, ASSISTANT_LIST, ASSISTANT_QUIET_BOX } from "./ui/surfaces";
import { HomeDither } from "./home-dither";
import { NextStepCards } from "./onboarding/next-step-cards";

const UP_NEXT_ROWS = 3;
const PENDING_CLASS = "aria-disabled:cursor-not-allowed aria-disabled:opacity-35";

/**
 * A Home section (DESIGN.md "Assistant Home"): a Host Grotesk heading and a
 * text action pulled out by its own padding so its text meets the box edge
 * below.
 */
function Section({
  id,
  title,
  action,
  children,
}: {
  readonly id: string;
  readonly title: string;
  readonly action?: ReactNode;
  readonly children?: ReactNode;
}) {
  useUiTranslation();
  return (
    <section aria-labelledby={id} data-tour={id}>
      <div className="mb-2.5 flex min-h-8 items-center gap-2">
        <h2 id={id} className="type-assistant-section text-foreground">
          {title}
        </h2>
        {action ? <span className="ml-auto flex items-center">{action}</span> : null}
      </div>
      {children}
    </section>
  );
}

type WorkspacePath = "/assistant/automations";

/**
 * A heading-row link to another workspace page. It keeps a real address (Tab
 * reaches it, middle-click opens a tab) and hands plain clicks to the router.
 */
function HeadingLink({
  to,
  onNavigate,
  children,
}: {
  readonly to: WorkspacePath;
  readonly onNavigate?: (to: WorkspacePath) => void;
  readonly children: ReactNode;
}) {
  return (
    <HeadingAction asChild>
      <a
        href={to}
        onClick={(event) => {
          if (!onNavigate || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
          event.preventDefault();
          onNavigate(to);
        }}
      >
        {children}
      </a>
    </HeadingAction>
  );
}

/** A heading-row text button whose text, not its hover fill, meets the box edge. */
function HeadingAction(props: React.ComponentProps<typeof AssistantButton>) {
  return <AssistantButton variant="text" {...props} className={cn("-mr-[9px]", props.className)} />;
}

function Quiet({ children }: { readonly children: ReactNode }) {
  useUiTranslation();
  return <p className={cn(ASSISTANT_QUIET_BOX, "bg-box")}>{children}</p>;
}

function MoreButton({
  onClick,
  children,
}: {
  readonly onClick: () => void;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  return (
    <button
      type="button"
      onClick={onClick}
      className="assistant-ui w-full px-4 py-2.5 text-left type-secondary text-faint transition-colors hover:bg-overlay hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep"
    >
      {children}
    </button>
  );
}

/**
 * "While you were away": requests that still need the user first, then each
 * specialist's latest reply or current work.
 */
export function AwayList({
  agents,
  onOpenAgent,
  onOpenConversation,
}: {
  readonly agents: readonly AssistantAgent[];
  readonly onOpenAgent: (agent: AssistantAgent) => void;
  readonly onOpenConversation: (conversationId: string) => void;
}) {
  useUiTranslation();
  const items = awayItems(agents);
  const [shown, setShown] = useState(AWAY_PREVIEW);
  if (!items.length) {
    return (
      <Quiet>{translateUi("All caught up. Replies and requests from your specialists show up here.")}</Quiet>
    );
  }
  return (
    <div className={ASSISTANT_LIST}>
      <ul className="[&>*+*]:border-t [&>*+*]:border-line">
        {items.slice(0, shown).map((item) => (
          <li key={item.key} className="flex items-center gap-3 px-4 py-[13px]">
            <AgentAvatar agent={item.agent} size="lg" />
            <div className="min-w-0 flex-1">
              <p className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                <span className="type-assistant-row-title text-foreground">{agentTitle(item.agent)}</span>
                {item.kind === "request" ? (
                  <span className="rounded-full bg-ask-soft px-2 type-badge text-ask">{translateUi("Needs a decision")}</span>
                ) : (
                  <span className="flex items-center gap-1.5 type-secondary text-muted-foreground">
                    <AgentStatusDot status={item.agent.status} />
                    {translateUi(AGENT_STATUS_LABEL[item.agent.status])}
                    <span aria-hidden="true">·</span>
                    {formatRelativeTime(item.at)}
                  </span>
                )}
              </p>
              <p className="line-clamp-2 type-body text-muted-foreground">
                {item.kind === "request" ? item.request.summary : item.text}
              </p>
            </div>
            {item.kind === "request" ? (
              <AssistantButton
                size="sm"
                aria-label={translateUi("Review {{value1}}'s request: {{value2}}", { value1: agentTitle(item.agent), value2: item.request.summary })}
                onClick={() => onOpenConversation(item.request.conversation_id)}
              >{translateUi("Review")}</AssistantButton>
            ) : (
              <AssistantButton
                variant="text"
                aria-label={translateUi("Open {{value1}}", { value1: agentTitle(item.agent) })}
                onClick={() => onOpenAgent(item.agent)}
              >{translateUi("Open")}</AssistantButton>
            )}
          </li>
        ))}
      </ul>
      {items.length > AWAY_PREVIEW ? (
        <MoreButton onClick={() => setShown(shown < items.length ? shown + AWAY_PREVIEW : AWAY_PREVIEW)}>
          {shown < items.length ? translateUi("and {{value1}} more", { value1: items.length - shown }) : translateUi("Show less")}
        </MoreButton>
      ) : null}
    </div>
  );
}

/** Splits "8:00 AM" into its time and its small AM/PM, in the user's locale. */
function clockParts(date: Date): { readonly time: string; readonly period: string } {
  const parts = new Intl.DateTimeFormat(getFormattingLocale(), { hour: "numeric", minute: "2-digit" }).formatToParts(date);
  const period = parts.find((part) => part.type === "dayPeriod")?.value ?? "";
  const time = parts.filter((part) => part.type !== "dayPeriod").map((part) => part.value).join("").trim();
  return { time, period };
}

/** "Today", "Tomorrow" or the weekday and date. */
function dayLabel(date: Date, now: Date): string {
  const start = (value: Date) => new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime();
  const days = Math.round((start(date) - start(now)) / 86_400_000);
  if (days <= 0) return translateUi("Today");
  if (days === 1) return translateUi("Tomorrow");
  return new Intl.DateTimeFormat(getFormattingLocale(), { weekday: "long", day: "numeric", month: "short" }).format(date);
}

interface UpcomingRun {
  readonly id: string;
  readonly label: string;
  readonly at: Date;
  readonly agent: AssistantAgent | undefined;
}

function upcomingRuns(triggers: readonly TriggerResponse[], agents: readonly AssistantAgent[], now: number): UpcomingRun[] {
  return triggers
    .filter((trigger) => trigger.status === "active" && trigger.next_run_at)
    .map((trigger) => ({
      id: trigger.id,
      label: trigger.label,
      at: new Date(trigger.next_run_at!),
      agent: trigger.delivery.type === "assistant"
        ? agents.find((agent) => agent.id === (trigger.delivery as { agent_id: string }).agent_id)
        : undefined,
    }))
    .filter((run) => !Number.isNaN(run.at.getTime()) && run.at.getTime() >= now - 60_000)
    .sort((a, b) => a.at.getTime() - b.at.getTime());
}

/** "What's next": the next automation run large, the following ones as rows. */
function UpNext({
  agents,
  onNavigate,
}: {
  readonly agents: readonly AssistantAgent[];
  readonly onNavigate?: (to: WorkspacePath) => void;
}) {
  useUiTranslation();
  const triggers = useTriggers();
  const [now] = useState(() => new Date());
  const runs = upcomingRuns(triggers.data?.triggers ?? [], agents, now.getTime()).slice(0, UP_NEXT_ROWS);
  const [first, ...rest] = runs;
  return (
    <Section
      id="nyxbot-home-up-next"
      title={translateUi("What's next")}
      action={<HeadingLink to="/assistant/automations" onNavigate={onNavigate}>{translateUi("All")}</HeadingLink>}
    >
      {triggers.isPending ? (
        <Quiet>{translateUi("Loading automations...")}</Quiet>
      ) : triggers.isError ? (
        <Quiet>{translateUi("Could not load automations.")}</Quiet>
      ) : !first ? (
        <Quiet>{translateUi("Nothing scheduled. Automations you set up show their next run here.")}</Quiet>
      ) : (
        <div className={ASSISTANT_LIST}>
          <div className="px-4 pt-4 pb-3.5">
            <p className="mb-1.5 type-assistant-count tracking-[0.02em] text-violet-deep">{dayLabel(first.at, now)}</p>
            <div className="flex items-center gap-3">
              <UpNextTime at={first.at} large />
              <div className="min-w-0 flex-1">
                <p className="truncate type-row-title text-foreground">{first.label}</p>
                {first.agent ? <p className="truncate type-secondary text-faint">{agentTitle(first.agent)}</p> : null}
              </div>
              {first.agent ? <AgentAvatar agent={first.agent} size="md" /> : null}
            </div>
          </div>
          {rest.length ? (
            <ul aria-label={translateUi("Later runs")} className="py-1">
              {rest.map((run) => (
                <li key={run.id} className="flex items-center gap-3 px-4 py-[9px]">
                  <UpNextTime at={run.at} />
                  <div className="min-w-0 flex-1">
                    <p className="truncate type-row-title text-foreground">{run.label}</p>
                    <p className="truncate type-secondary text-faint">
                      {dayLabel(run.at, now)}
                      {run.agent ? <> · {agentTitle(run.agent)}</> : null}
                    </p>
                  </div>
                  {run.agent ? <AgentAvatar agent={run.agent} size="md" /> : null}
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      )}
    </Section>
  );
}

function UpNextTime({ at, large = false }: { readonly at: Date; readonly large?: boolean }) {
  const { time, period } = clockParts(at);
  return (
    <time
      dateTime={at.toISOString()}
      className={cn(
        "shrink-0 whitespace-nowrap tabular-nums",
        large ? "min-w-16 type-subheading tracking-[-0.02em] text-foreground" : "min-w-[42px] type-row-title text-muted-foreground",
      )}
    >
      {time}
      {period ? <small className="ml-[3px] type-secondary-strong tracking-normal text-muted-foreground">{period}</small> : null}
    </time>
  );
}

/**
 * The NyxBot home (DESIGN.md "Assistant Home"), one column at the chat's
 * width: a greeting, the composer with its suggestions, what happened while
 * the user was away, and the next automation runs. Agents, crews, memory and
 * the approvals list stay in the sidebar and in NyxBot's details.
 */
export function NyxBotHome({
  userName,
  agents,
  agentsLoading,
  bottomInset,
  onChat,
  onOpenConversation,
  nextSteps,
  suggestionsHidden = false,
  suggestionsPending = false,
  suggestionsError,
  onStartNextStep,
  onHideNextSteps,
  onShowNextSteps,
  onNavigate,
  composerSlot,
}: {
  readonly userName: string | undefined;
  readonly agents: readonly AssistantAgent[];
  readonly agentsLoading: boolean;
  readonly bottomInset: number;
  readonly onChat: (agent: AssistantAgent) => void;
  readonly onOpenConversation: (conversationId: string) => void;
  /** Suggested next steps; the section is hidden when there are none. */
  readonly nextSteps?: readonly NextStep[];
  readonly suggestionsHidden?: boolean;
  readonly suggestionsPending?: boolean;
  readonly suggestionsError?: "hide" | "show";
  readonly onStartNextStep?: (step: NextStep) => void;
  /** Folds the list away under its heading; Show brings it back. */
  readonly onHideNextSteps?: () => void;
  readonly onShowNextSteps?: () => void;
  /** Opens Automations inside the app. */
  readonly onNavigate?: (to: WorkspacePath) => void;
  /** Receives the element under the greeting where the page puts its composer. */
  readonly composerSlot?: (element: HTMLDivElement | null) => void;
}) {
  useUiTranslation();
  const [now] = useState(() => new Date());
  const [hiddenThisSession, setHiddenThisSession] = useState(false);
  const [suggestionNotice, setSuggestionNotice] = useState<{
    pending: boolean;
    requestedHidden: boolean | null;
    announcedHidden: boolean | null;
  }>({ pending: suggestionsPending, requestedHidden: null, announcedHidden: null });
  const requestSucceeded = suggestionNotice.requestedHidden !== null
    && !suggestionsPending && !suggestionsError
    && suggestionNotice.requestedHidden === suggestionsHidden;
  const announcementStale = suggestionNotice.requestedHidden === null && !suggestionsPending
    && suggestionNotice.announcedHidden !== null
    && suggestionNotice.announcedHidden !== suggestionsHidden;
  if (suggestionNotice.pending !== suggestionsPending || requestSucceeded || announcementStale) {
    setSuggestionNotice({
      pending: suggestionsPending,
      requestedHidden: suggestionsPending ? suggestionNotice.requestedHidden : null,
      announcedHidden: requestSucceeded ? suggestionNotice.requestedHidden : announcementStale ? null : suggestionNotice.announcedHidden,
    });
  }
  const restoreButton = useRef<HTMLButtonElement>(null);
  const hideButton = useRef<HTMLButtonElement>(null);
  const focusedVisibilityControl = useRef<HTMLButtonElement | null>(null);
  const focusSuggestions = useRef(false);
  useEffect(() => {
    const rememberFocus = () => {
      const active = document.activeElement;
      focusedVisibilityControl.current = active === restoreButton.current
        ? restoreButton.current
        : active === hideButton.current ? hideButton.current : null;
      if (!focusedVisibilityControl.current && active && active !== document.body) {
        focusSuggestions.current = false;
      }
    };
    document.addEventListener("focusin", rememberFocus);
    return () => document.removeEventListener("focusin", rememberFocus);
  }, []);
  const hideSuggestions = () => {
    if (suggestionsPending) return;
    setHiddenThisSession(true);
    setSuggestionNotice({ pending: false, requestedHidden: true, announcedHidden: null });
    focusSuggestions.current = true;
    onHideNextSteps?.();
  };
  const showSuggestions = () => {
    if (suggestionsPending) return;
    setSuggestionNotice({ pending: false, requestedHidden: false, announcedHidden: null });
    focusSuggestions.current = true;
    onShowNextSteps?.();
  };
  useLayoutEffect(() => {
    const previous = focusedVisibilityControl.current;
    const lostControlFocus = previous && !previous.isConnected
      && (!document.activeElement || document.activeElement === document.body);
    if (!focusSuggestions.current && !lostControlFocus) return;
    const target = suggestionsHidden ? restoreButton.current : hideButton.current;
    if (target) {
      if (focusSuggestions.current) target.focus();
      else target.focus({ preventScroll: true });
      focusSuggestions.current = suggestionsPending;
    }
  }, [suggestionsHidden, suggestionsPending]);
  const scroller = useRef<HTMLDivElement>(null);
  const firstName = userName?.trim().split(/\s+/)[0];
  const nyxbot = nyxBotOf(agents);
  const showSuggestionSection = Boolean(nextSteps?.length && (suggestionsHidden ? onShowNextSteps : onStartNextStep));
  const suggestionsListId = "nyxbot-home-next-steps-list";
  const date = new Intl.DateTimeFormat(getFormattingLocale(), { weekday: "long", day: "numeric", month: "long" }).format(now);
  return (
    <div className="relative isolate flex min-h-0 flex-1 flex-col overflow-hidden">
    <HomeDither scroller={scroller} />
    <div
      ref={scroller}
      data-chat-transcript=""
      data-scroll-fade=""
      data-composer-mask={bottomInset > 0 ? "" : undefined}
      // Boxes are solid here, so the dither never shows through them, and need
      // no backdrop blur, which would be redrawn with every frame of it.
      className="assistant-scrollbar min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain px-4 [--color-box:var(--color-panel)] sm:px-6 md:px-10 [&_*]:backdrop-filter-none!"
      style={{ "--composer-fade": `${bottomInset}px` } as React.CSSProperties}
    >
      <div
        className="mx-auto w-full max-w-[var(--chat-content-width,758px)] pt-[34px]"
        style={{ paddingBottom: Math.max(bottomInset + 24, 96) }}
      >
        {/* The text blocks hug their words (w-fit), which tells the dither what space is free. */}
        <header className="mb-8">
          <div className="mb-3 flex w-fit items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
            <AgentAvatar agent={nyxbot ?? { id: "nyxbot", name: "NyxBot", kind: "nyxbot" }} size="sm" animated mood="idle" />
            <span>{date}</span>
          </div>
          <h1 className="w-fit max-w-[20ch] type-assistant-greeting text-foreground">
            {firstName
              ? translateUi("{{greeting}}, {{name}}. ", { greeting: translateUi(greetingFor(now)), name: firstName })
              : translateUi("{{greeting}}. ", { greeting: translateUi(greetingFor(now)) })}
            <Trans i18n={appI18n} ns="app" i18nKey="Here is what got <em>done</em>." components={{ em: <em /> }} />
          </h1>
          <p className="mt-3 w-fit max-w-[58ch] type-assistant-intro text-muted-foreground">
            {translateUi("NyxBot is your personal agent. Ask it anything below.")}
          </p>
        </header>

        <div className="sr-only" role="status" aria-live="polite" aria-atomic="true">
          {nextSteps?.length && !suggestionsPending && !suggestionsError
            ? suggestionNotice.announcedHidden === null
              ? null
              : suggestionNotice.announcedHidden ? translateUi("Suggestions hidden.") : translateUi("Suggestions shown.")
            : null}
        </div>

        <div className="flex min-w-0 flex-col gap-8">
          {composerSlot ? <div ref={composerSlot} data-home-composer-slot="" /> : null}
          {showSuggestionSection ? (
            // "Suggested for you" as chips under the composer, with Hide at the
            // end of the row or under a full one. Hidden, one line offers them back.
            <section aria-label={translateUi("Suggested for you")} data-tour="nyxbot-home-next-steps" className="-mt-5">
              <div id={suggestionsListId} hidden={suggestionsHidden}>
                {!suggestionsHidden && nextSteps && onStartNextStep ? (
                  <NextStepCards
                    steps={nextSteps}
                    onStart={onStartNextStep}
                    variant="chips"
                    controls={onHideNextSteps ? (
                      <AssistantButton
                        variant="text"
                        ref={hideButton}
                        className={cn(ASSISTANT_CHIP_CONTROL, PENDING_CLASS, "px-2")}
                        aria-disabled={suggestionsPending}
                        aria-expanded
                        aria-controls={suggestionsListId}
                        onClick={hideSuggestions}
                      >{translateUi("Hide")}</AssistantButton>
                    ) : undefined}
                  />
                ) : null}
              </div>
              {suggestionsHidden ? (
                // Dev's wording: "Suggestions hidden. Undo" right after
                // hiding, "Suggestions are hidden. Show suggestions" later.
                <span className="flex flex-wrap items-center gap-x-1 type-body text-muted-foreground">
                  <span>{hiddenThisSession ? translateUi("Suggestions hidden.") : translateUi("Suggestions are hidden.")}</span>
                  <AssistantButton
                    variant="text"
                    ref={restoreButton}
                    className={PENDING_CLASS}
                    aria-disabled={suggestionsPending}
                    aria-expanded={false}
                    aria-controls={suggestionsListId}
                    onClick={showSuggestions}
                  >{hiddenThisSession ? translateUi("Undo") : translateUi("Show suggestions")}</AssistantButton>
                </span>
              ) : null}
            </section>
          ) : null}
          {nextSteps?.length && suggestionsError ? (
            <div role="alert" className="-mt-5 flex flex-wrap items-center gap-2 type-secondary text-destructive">
              <p>{suggestionsError === "hide" ? translateUi("Couldn't hide suggestions. Try again.") : translateUi("Couldn't show suggestions. Try again.")}</p>
              <AssistantButton variant="text" className={PENDING_CLASS} aria-disabled={suggestionsPending} onClick={suggestionsError === "hide" ? hideSuggestions : showSuggestions}>
                {translateUi("Retry")}
              </AssistantButton>
            </div>
          ) : null}

          <Section id="nyxbot-home-away" title={translateUi("While you were away")}>
            {agentsLoading ? (
              <Quiet>{translateUi("Loading your agents...")}</Quiet>
            ) : (
              <AwayList agents={agents} onOpenAgent={onChat} onOpenConversation={onOpenConversation} />
            )}
          </Section>

          <UpNext agents={agents} onNavigate={onNavigate} />
        </div>
      </div>
    </div>
    </div>
  );
}
