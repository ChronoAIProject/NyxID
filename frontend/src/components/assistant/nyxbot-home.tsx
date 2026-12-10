import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Trans } from "react-i18next";
import { Plus } from "lucide-react";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { rosterMoodFor, type AgentActivityMood } from "@/hooks/use-agent-activity";
import { nyxBotOf } from "@/hooks/use-nyxbot-agents";
import { awayItems, type AwayItem } from "@/lib/assistant/nyxbot-away";
import { agentOwnerSections, greetingFor } from "@/lib/assistant/nyxbot-labels";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { cn } from "@/lib/utils";
import type { AssistantAgent, AssistantGroup } from "@/schemas/assistant-nyxagent";
import type { NextStep } from "@/schemas/assistant-onboarding";
import { AssistantButton } from "./ui/button";
import { NextStepCards } from "./onboarding/next-step-cards";
import { AwayList, DecisionList } from "./nyxbot-home-away";
import { CreateAgentCard, RosterCard } from "./nyxbot-home-roster";
import { HeadingAction, HeadingLink, Quiet, Section, type WorkspacePath } from "./nyxbot-home-section";
import { CrewCard, MemoryPreview, UpNext } from "./nyxbot-home-sidebar";

export { AwayList };

const PENDING_CLASS = "aria-disabled:cursor-not-allowed aria-disabled:opacity-35";

function homeGreetingKey(now: Date, named: boolean) {
  switch (greetingFor(now)) {
    case "Good morning":
      return named
        ? "Good morning, <name />. Here is what got <emphasis>done</emphasis>."
        : "Good morning. Here is what got <emphasis>done</emphasis>.";
    case "Good afternoon":
      return named
        ? "Good afternoon, <name />. Here is what got <emphasis>done</emphasis>."
        : "Good afternoon. Here is what got <emphasis>done</emphasis>.";
    default:
      return named
        ? "Good evening, <name />. Here is what got <emphasis>done</emphasis>."
        : "Good evening. Here is what got <emphasis>done</emphasis>.";
  }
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
  const { i18n } = useUiTranslation();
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
  const greetingKey = homeGreetingKey(now, Boolean(firstName));
  const nyxbot = nyxBotOf(agents);
  const roster = agents
    .filter((agent) => agent.status !== "destroyed")
    .sort((a, b) => Number(b.kind === "nyxbot") - Number(a.kind === "nyxbot"));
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
        <header className="mb-8">
          <div className="mb-3 flex items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
            <AgentAvatar agent={nyxbot ?? { id: "nyxbot", name: "NyxBot", kind: "nyxbot" }} size="sm" animated mood="idle" />
            <span>{date}</span>
          </div>
          <h1 className="max-w-[20ch] type-assistant-greeting text-foreground">
            <Trans
              i18n={i18n}
              ns="app"
              i18nKey={greetingKey}
              defaults={greetingKey}
              tOptions={{ keySeparator: false, nsSeparator: false }}
              components={{ name: <span>{firstName}</span>, emphasis: <em /> }}
            />
          </h1>
          <p className="mt-3 max-w-[58ch] type-assistant-intro text-muted-foreground">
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
                  {agentOwnerSections(roster).map((section, index) => (
                    <section key={section.id} aria-label={section.label}>
                      <h3 className="mb-2 type-secondary-emphasis text-faint">{section.label}</h3>
                      <ul className="grid gap-3 sm:grid-cols-2">
                        {section.agents.map((agent) => (
                          <RosterCard key={agent.id} agent={agent} mood={activityMood(agent)} onChat={onChat} />
                        ))}
                        {/* New agents are personal, so the card closes the first (personal) section. */}
                        {index === 0 ? <CreateAgentCard onNewAgent={onNewAgent} /> : null}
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
                <ul aria-label={translateUi("Crews")} className="flex flex-col gap-2">
                  {groups.map((group) => (
                    <CrewCard key={group.id} group={group} onOpen={() => onOpenGroup(group.id)} />
                  ))}
                </ul>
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
