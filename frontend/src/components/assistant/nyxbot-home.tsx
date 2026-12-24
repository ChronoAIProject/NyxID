import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { Trans } from "react-i18next";
import { appI18n } from "@/i18n/instance";
import { agentOwnerSections, agentSectionTitle, crewOwnerSections, crewSectionTitle } from "@/lib/assistant/nyxbot-labels";
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { ArrowRight, MessageSquare, Plus, Sparkle } from "lucide-react";
import { AgentAvatar, AgentAvatarStack } from "@/components/assistant/nyxbot-agent-avatar";
import { rosterMoodFor, type AgentActivityMood } from "@/hooks/use-agent-activity";
import type { AgentRosterMood } from "../../../../shared/agent-avatars/activity";
import { AgentStatusDot } from "@/components/assistant/nyxbot-agent-panels";
import { nyxBotOf, useNyxBotAgent } from "@/hooks/use-nyxbot-agents";
import { useTriggers } from "@/hooks/use-triggers";
import { AWAY_PREVIEW, awayItems, type AwayItem } from "@/lib/assistant/nyxbot-away";
import {
  AGENT_STATUS_LABEL,
  agentTitle,
  greetingFor,
} from "@/lib/assistant/nyxbot-labels";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { cn, formatRelativeTime } from "@/lib/utils";
import type { AssistantAgent, AssistantAgentRequest, AssistantGroup } from "@/schemas/assistant-nyxagent";
import type { NextStep } from "@/schemas/assistant-onboarding";
import type { TriggerResponse } from "@/schemas/triggers";
import { AssistantButton } from "./ui/button";
import { ASSISTANT_BOX, ASSISTANT_LIST, ASSISTANT_QUIET_BOX, ASSISTANT_ROW_PRESS } from "./ui/surfaces";
import { HomeDither } from "./home-dither";
import { NextStepCards } from "./onboarding/next-step-cards";

const MEMORY_PREVIEW = 4;
const UP_NEXT_ROWS = 3;
const PENDING_CLASS = "aria-disabled:cursor-not-allowed aria-disabled:opacity-35";

/**
 * A Home section (DESIGN.md "Assistant Home"): a Host Grotesk
 * heading with an optional faint count, and a text action pulled out by its
 * own padding so its text meets the box edge below.
 */
function Section({
  id,
  title,
  count,
  action,
  children,
}: {
  readonly id: string;
  readonly title: string;
  readonly count?: number;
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
        {count !== undefined ? <span className="type-meta tabular-nums text-faint">{count.toLocaleString(getFormattingLocale())}</span> : null}
        {action ? <span className="ml-auto flex items-center">{action}</span> : null}
      </div>
      {children}
    </section>
  );
}

type WorkspacePath = "/assistant/automations" | "/assistant/approvals";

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
  return <p className={ASSISTANT_QUIET_BOX}>{children}</p>;
}

function MoreButton({
  onClick,
  disabled,
  children,
}: {
  readonly onClick: () => void;
  readonly disabled?: boolean;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      className="assistant-ui w-full px-4 py-2.5 text-left type-secondary text-faint transition-colors hover:bg-overlay hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep"
    >
      {children}
    </button>
  );
}

/** "14 min left", "2 h left", or "Expired" for a decision's deadline. */
function timeLeft(expiresAt: string, now: number): string {
  const ms = new Date(expiresAt).getTime() - now;
  if (Number.isNaN(ms)) return "";
  if (ms <= 0) return translateUi("Expired");
  const minutes = Math.ceil(ms / 60_000);
  if (minutes < 60) return translateUi("{{count}} min left", { count: minutes });
  const hours = Math.round(minutes / 60);
  if (hours < 48) return translateUi("{{count}} h left", { count: hours });
  return translateUi("{{count}} days left", { count: Math.round(hours / 24) });
}

/** "Needs a decision": one box per request, with the time left in amber. */
function DecisionList({
  items,
  onOpenConversation,
}: {
  readonly items: readonly Extract<AwayItem, { kind: "request" }>[];
  readonly onOpenConversation: (conversationId: string) => void;
}) {
  useUiTranslation();
  const [now] = useState(() => Date.now());
  return (
    <ul aria-label={translateUi("Requests that need a decision")} className="flex flex-col gap-2">
      {items.map(({ key, agent, request }) => (
        <DecisionRow key={key} agent={agent} request={request} now={now} onOpen={onOpenConversation} />
      ))}
    </ul>
  );
}

function DecisionRow({
  agent,
  request,
  now,
  onOpen,
}: {
  readonly agent: AssistantAgent;
  readonly request: AssistantAgentRequest;
  readonly now: number;
  readonly onOpen: (conversationId: string) => void;
}) {
  useUiTranslation();
  const left = timeLeft(request.expires_at, now);
  return (
    <li className={cn(ASSISTANT_BOX, "relative flex items-center gap-3.5 overflow-hidden px-4 py-3.5")}>
      <AgentAvatar agent={agent} size="lg" />
      <div className="min-w-0 flex-1">
        <p className="truncate type-card-title text-foreground">{request.summary}</p>
        <p className="truncate type-body text-muted-foreground">
          {agentTitle(agent)}
          {request.service_slug ? <> · {request.service_slug}</> : null}
          {left ? (
            <>
              {" · "}
              <span className="whitespace-nowrap type-row-title text-ask">
                <span aria-hidden="true" className="mr-1.5 mb-0.5 inline-block h-1.5 w-1.5 rounded-full bg-ask-dot align-middle" />
                {left}
              </span>
            </>
          ) : null}
        </p>
      </div>
      <AssistantButton
        size="sm"
        aria-label={translateUi("Review {{value1}}'s request: {{value2}}", { value1: agentTitle(agent), value2: request.summary })}
        onClick={() => onOpen(request.conversation_id)}
      >
        {translateUi("Review")}
        <ArrowRight aria-hidden="true" />
      </AssistantButton>
    </li>
  );
}

/**
 * "While you were away": each specialist's latest reply or current work.
 * By default it also lists requests; Home shows those under "Needs a
 * decision" instead and passes `requests={false}`.
 */
export function AwayList({
  agents,
  onOpenAgent,
  onOpenConversation,
  requests = true,
}: {
  readonly agents: readonly AssistantAgent[];
  readonly onOpenAgent: (agent: AssistantAgent) => void;
  readonly onOpenConversation: (conversationId: string) => void;
  readonly requests?: boolean;
}) {
  useUiTranslation();
  const items = awayItems(agents).filter((item) => requests || item.kind !== "request");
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

function MemoryPreview({
  nyxbot,
  onManage,
}: {
  readonly nyxbot: AssistantAgent | undefined;
  readonly onManage: () => void;
}) {
  useUiTranslation();
  const detail = useNyxBotAgent(nyxbot?.id);
  const notes = detail.data?.memory ?? [];
  return (
    <Section
      id="nyxbot-home-memory"
      title={translateUi("What NyxBot remembers")}
      action={<HeadingAction onClick={onManage} disabled={!nyxbot}>{translateUi("Manage")}</HeadingAction>}
    >
      {detail.isPending && nyxbot ? (
        <Quiet>{translateUi("Loading memory...")}</Quiet>
      ) : notes.length ? (
        <div className={ASSISTANT_LIST}>
          <ul aria-label={translateUi("NyxBot memory preview")} className="[&>*+*]:border-t [&>*+*]:border-line">
            {notes.slice(0, MEMORY_PREVIEW).map((note) => (
              <li key={note.id} className="flex items-start gap-3 px-4 py-[11px]">
                <Sparkle aria-hidden="true" className="mt-0.5 h-4 w-4 shrink-0 text-violet-deep" />
                <p className="min-w-0 flex-1 line-clamp-3 type-body text-muted-foreground">{note.text}</p>
              </li>
            ))}
          </ul>
          {notes.length > MEMORY_PREVIEW ? (
            <MoreButton onClick={onManage} disabled={!nyxbot}>
              {translateUi("and {{value1}} more", { value1: notes.length - MEMORY_PREVIEW })}
            </MoreButton>
          ) : null}
        </div>
      ) : (
        <Quiet>{translateUi("Nothing yet. Tell NyxBot “Remember …” and it keeps that across every chat.")}</Quiet>
      )}
    </Section>
  );
}

/** On the list item, not the tile's button: the global button size in app.css overrides a min-height utility there. */
const ROSTER_CARD_HEIGHT = "min-h-[158px]";

const NYXBOT_AVATAR = "rounded-full bg-[#F1EDFE] dark:bg-transparent";

function RosterCard({
  agent,
  mood,
  onChat,
}: {
  readonly agent: AssistantAgent;
  readonly mood: AgentRosterMood;
  readonly onChat: (agent: AssistantAgent) => void;
}) {
  useUiTranslation();
  const nyxbot = agent.kind === "nyxbot";
  const pending = agent.pending_requests.length;
  // NyxBot spans both columns and uses the shared light surface by day.
  const muted = "text-muted-foreground";
  return (
    <li className={cn(ASSISTANT_BOX, ROSTER_CARD_HEIGHT, "flex flex-col gap-2.5 p-4", nyxbot && "sm:col-span-2 dark:border-line dark:bg-[#15131F]")}>
      <div className="flex items-center gap-3">
        <AgentAvatar agent={agent} size="card" mood={mood} className={nyxbot ? NYXBOT_AVATAR : undefined} />
        <div className="min-w-0 flex-1">
          <p className="truncate type-card-title text-foreground">{agentTitle(agent)}</p>
          {/* The mockup's second line: NyxBot's role, or a specialist's @handle. */}
          <p className={cn("truncate type-secondary", muted)}>
            {nyxbot ? translateUi("Your personal agent") : `@${agent.name}`}
          </p>
        </div>
      </div>
      <p className={cn("line-clamp-2 min-h-[38px] type-body", muted)}>
        {agent.description ||
          (nyxbot
            ? translateUi("Full access to your services and account. Delegates to your specialists.")
            : translateUi("No role described yet."))}
      </p>
      <div className="mt-auto flex items-center justify-between gap-3">
        <p className="flex min-w-0 items-center gap-1.5 type-secondary text-muted-foreground">
          <AgentStatusDot status={agent.status} />
          {nyxbot && pending ? (
            <span className="truncate">
              {pending === 1
                ? translateUi("1 request waiting")
                : translateUi("{{count}} requests waiting", { count: pending })}
            </span>
          ) : (
            <span className="truncate">
              {translateUi(AGENT_STATUS_LABEL[agent.status])}
              {pending ? (
                <span className="text-ask">
                  {" "}· {pending} {pending === 1 ? translateUi("request") : translateUi("requests")}
                </span>
              ) : null}
            </span>
          )}
        </p>
        <AssistantButton
          variant="quiet"
          aria-label={translateUi("Chat with {{value1}}", { value1: agentTitle(agent) })}
          disabled={agent.can_use === false}
          onClick={() => onChat(agent)}
        >
          <MessageSquare aria-hidden="true" />{translateUi("Chat")}
        </AssistantButton>
      </div>
    </li>
  );
}

/** The mockup's dashed "Create new agent" card at the end of the roster. */
function CreateAgentCard({ onNewAgent }: { readonly onNewAgent: () => void }) {
  useUiTranslation();
  return (
    <li className={cn(ROSTER_CARD_HEIGHT, "flex")}>
      <button
        type="button"
        onClick={onNewAgent}
        className={cn(
          ASSISTANT_ROW_PRESS,
          "assistant-ui flex w-full flex-col items-center justify-center gap-2 rounded-[14px] border-[1.5px] border-dashed border-line-strong type-row-title text-muted-foreground transition-[border-color,color,background-color,transform,translate,scale] duration-150 ease-out-strong hover:border-violet hover:bg-overlay hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep",
        )}
      >
        <span aria-hidden="true" className="grid size-9 place-items-center rounded-full bg-tint text-tint-foreground">
          <Plus className="size-4" />
        </span>
        {translateUi("Create new agent")}
      </button>
    </li>
  );
}

function CrewCard({
  group,
  onOpen,
}: {
  readonly group: AssistantGroup;
  readonly onOpen: () => void;
}) {
  useUiTranslation();
  const working = group.working_agent_ids.length;
  return (
    <li>
      <button
        type="button"
        onClick={onOpen}
        aria-label={translateUi("Open crew {{value1}}", { value1: group.name })}
        className={cn(ASSISTANT_BOX, ASSISTANT_ROW_PRESS, "assistant-ui flex w-full items-center gap-3 px-4 py-3.5 text-left hover:shadow-lift")}
      >
        <AgentAvatarStack agents={group.members} size="lg" max={3} ring="ring-box" />
        {/* The crew card (DESIGN.md "Assistant Home"): who is in the crew and
            when it last talked, with a working count when an agent is busy. */}
        <span className="min-w-0 flex-1">
          <span className="flex min-w-0 items-center gap-2">
            <span className="min-w-0 truncate type-card-title text-foreground">{group.name}</span>
            {working ? (
              <span className="ml-auto flex shrink-0 items-center gap-1.5 type-secondary text-muted-foreground">
                <span aria-hidden="true" className="size-1.5 rounded-full bg-done motion-safe:animate-pulse" />
                {working}{translateUi(" working")}</span>
            ) : null}
          </span>
          {/* The names shorten first; the time always stays in view. */}
          <span className="flex min-w-0 type-body text-muted-foreground">
            <span className="min-w-0 truncate">
              {group.members.map((member) => agentTitle(member)).join(", ")}
            </span>
            {group.last_message_at ? (
              <span className="shrink-0 whitespace-pre">{translateUi(" · {{value}}", { value: formatRelativeTime(group.last_message_at) })}</span>
            ) : null}
          </span>
        </span>
      </button>
    </li>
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

/** "Up next": the next automation run large, the following ones as rows. */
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
      title={translateUi("Up next")}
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
 * The NyxBot home: a greeting, then a main column (suggestions, decisions,
 * what happened while the user was away, the roster) and a side column
 * (crews, the next automation runs, what NyxBot remembers). The side column
 * drops below the main column under 1180 px. The page renders the
 * "Message NyxBot" composer below it.
 */
export function NyxBotHome({
  userName,
  agents,
  activityMood = rosterMoodFor,
  agentsLoading,
  groups,
  bottomInset,
  onChat,
  onOpenConversation,
  onOpenGroup,
  onNewGroup,
  onNewAgent,
  onManageMemory,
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
  readonly activityMood?: AgentActivityMood;
  readonly agentsLoading: boolean;
  readonly groups: readonly AssistantGroup[];
  readonly bottomInset: number;
  readonly onChat: (agent: AssistantAgent) => void;
  readonly onOpenConversation: (conversationId: string) => void;
  readonly onOpenGroup: (groupId: string) => void;
  readonly onNewGroup: () => void;
  readonly onNewAgent: () => void;
  readonly onManageMemory: () => void;
  /** Suggested next steps; the section is hidden when there are none. */
  readonly nextSteps?: readonly NextStep[];
  readonly suggestionsHidden?: boolean;
  readonly suggestionsPending?: boolean;
  readonly suggestionsError?: "hide" | "show";
  readonly onStartNextStep?: (step: NextStep) => void;
  /** Folds the list away under its heading; Show brings it back. */
  readonly onHideNextSteps?: () => void;
  readonly onShowNextSteps?: () => void;
  /** Opens Automations or Approvals inside the app. */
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
  const firstName = userName?.trim().split(/\s+/)[0];
  const nyxbot = nyxBotOf(agents);
  const roster = agents.filter((agent) => agent.status !== "destroyed");
  const decisions = awayItems(agents).filter((item): item is Extract<AwayItem, { kind: "request" }> => item.kind === "request");
  const showSuggestionSection = Boolean(nextSteps?.length && (suggestionsHidden ? onShowNextSteps : onStartNextStep));
  const suggestionsListId = "nyxbot-home-next-steps-list";
  const date = new Intl.DateTimeFormat(getFormattingLocale(), { weekday: "long", day: "numeric", month: "long" }).format(now);
  return (
    <div
      data-chat-transcript=""
      data-scroll-fade=""
      data-composer-mask={bottomInset > 0 ? "" : undefined}
      className="assistant-scrollbar min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain px-4 sm:px-6 md:px-10"
      style={{ "--composer-fade": `${bottomInset}px` } as React.CSSProperties}
    >
      <div
        className="mx-auto w-full max-w-[var(--chat-content-width,758px)] pt-[34px] min-[1180px]:max-w-[calc(var(--chat-content-width,758px)+328px)]"
        style={{ paddingBottom: Math.max(bottomInset + 24, 96) }}
      >
        <header className="relative isolate mb-8">
          {/* The text blocks hug their text (w-fit), which tells the dither what space is free. */}
          <HomeDither />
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
            {translateUi("NyxBot is your personal agent. Ask it anything below, or check in on your team.")}
          </p>
        </header>

        <div className="sr-only" role="status" aria-live="polite" aria-atomic="true">
          {nextSteps?.length && !suggestionsPending && !suggestionsError
            ? suggestionNotice.announcedHidden === null
              ? null
              : suggestionNotice.announcedHidden ? translateUi("Suggestions hidden.") : translateUi("Suggestions shown.")
            : null}
        </div>

        <div className="grid grid-cols-[minmax(0,1fr)] items-start gap-x-7 gap-y-8 min-[1180px]:grid-cols-[minmax(0,1fr)_300px]">
          <div className="flex min-w-0 flex-col gap-8">
            {composerSlot ? <div ref={composerSlot} data-home-composer-slot="" /> : null}
            {showSuggestionSection ? (
              // "Suggested for you" as chips under the composer; Hide folds
              // them away and becomes Show in the same place.
              <section aria-label={translateUi("Suggested for you")} data-tour="nyxbot-home-next-steps" className="-mt-5 flex items-center gap-2">
                <div id={suggestionsListId} hidden={suggestionsHidden} className="min-w-0 flex-1">
                  {!suggestionsHidden && nextSteps && onStartNextStep ? (
                    <NextStepCards steps={nextSteps} onStart={onStartNextStep} variant="chips" />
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
                ) : onHideNextSteps ? (
                  <AssistantButton
                    variant="text"
                    ref={hideButton}
                    className={cn(PENDING_CLASS, "-mr-[9px] shrink-0")}
                    aria-disabled={suggestionsPending}
                    aria-expanded
                    aria-controls={suggestionsListId}
                    onClick={hideSuggestions}
                  >{translateUi("Hide")}</AssistantButton>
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

            {decisions.length ? (
              <Section
                id="nyxbot-home-decisions"
                title={translateUi("Needs a decision")}
                count={decisions.length}
                action={<HeadingLink to="/assistant/approvals" onNavigate={onNavigate}>{translateUi("All approvals")}</HeadingLink>}
              >
                <DecisionList items={decisions} onOpenConversation={onOpenConversation} />
              </Section>
            ) : null}

            <Section id="nyxbot-home-away" title={translateUi("While you were away")}>
              {agentsLoading ? (
                <Quiet>{translateUi("Loading your agents...")}</Quiet>
              ) : (
                <AwayList agents={agents} onOpenAgent={onChat} onOpenConversation={onOpenConversation} requests={false} />
              )}
            </Section>

            <Section
              id="nyxbot-home-agents"
              title={translateUi("Your agents")}
              count={roster.length || undefined}
              action={
                <HeadingAction onClick={onNewAgent}>
                  <Plus aria-hidden="true" />{translateUi("New agent")}
                </HeadingAction>
              }
            >
              {roster.length ? (
                <div aria-label={translateUi("Agents")} className="flex flex-col gap-4">
                  {agentOwnerSections(roster).map((section) => (
                    <section key={section.id} aria-label={agentSectionTitle(section)}>
                      <h3 className="mb-2 type-secondary-emphasis text-faint">{section.label}</h3>
                      <ul className="grid gap-3 sm:grid-cols-2">
                        {section.agents.map((agent) => (
                          <RosterCard key={agent.id} agent={agent} mood={activityMood(agent)} onChat={onChat} />
                        ))}
                        {/* New agents are personal, so the card closes the personal section. */}
                        {section.kind === "personal" ? <CreateAgentCard onNewAgent={onNewAgent} /> : null}
                      </ul>
                    </section>
                  ))}
                </div>
              ) : (
                <Quiet>{agentsLoading ? translateUi("Loading your agents...") : translateUi("No agents yet.")}</Quiet>
              )}
            </Section>
          </div>

          <aside aria-label={translateUi("Crews, schedule and memory")} className="flex min-w-0 flex-col gap-8">
            <Section
              id="nyxbot-home-groups"
              title={translateUi("Crews")}
              action={
                <AssistantButton variant="quiet" onClick={onNewGroup}>
                  <Plus aria-hidden="true" />{translateUi("New crew")}
                </AssistantButton>
              }
            >
              {groups.length ? (
                <div className="flex flex-col gap-4">
                  {crewOwnerSections(groups).map((section) => (
                    <section key={section.id} aria-label={crewSectionTitle(section)}>
                      <h3 className="mb-2 type-secondary-emphasis text-faint">{section.label}</h3>
                      <ul className="flex flex-col gap-2">
                        {section.crews.map((group) => (
                          <CrewCard key={group.id} group={group} onOpen={() => onOpenGroup(group.id)} />
                        ))}
                      </ul>
                    </section>
                  ))}
                </div>
              ) : (
                <Quiet>{translateUi("Put several agents in one chat. Mention one with @ to ask it directly; NyxBot answers the rest.")}</Quiet>
              )}
            </Section>
            <UpNext agents={agents} onNavigate={onNavigate} />
            <MemoryPreview nyxbot={nyxbot} onManage={onManageMemory} />
          </aside>
        </div>
      </div>
    </div>
  );
}
