import { onboardingText } from "../../../../../shared/onboardingCopy";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { Check, ShieldCheck, Sparkles, UsersRound } from "lucide-react";
import { AgentAvatar } from "@/components/assistant/nyxbot-agent-avatar";
import { Button } from "@/components/ui/button";
import { GroupedList, GroupedRow } from "@/components/ui/grouped-list";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { LanguageSelect } from "@/components/ui/language-select";
import { useSaveOnboarding } from "@/hooks/use-assistant-onboarding";
import { useAuthStore } from "@/stores/auth-store";
import { capture } from "@/lib/telemetry";
import { nyxBotGreeting } from "@/lib/assistant/welcome";
import { cn } from "@/lib/utils";
import type {
  AssistantOnboarding,
  NextStep,
  OnboardingChoice,
} from "@/schemas/assistant-onboarding";
import { NextStepCards } from "./next-step-cards";
import { OnboardingIcon } from "./onboarding-icons";
import { AccessModesPreview } from "./intro-previews";
import { LiveReplay } from "./live-replay";

/** The screens after the greeting; the progress bar counts these. */
const STEPS = ["interests", "chief", "specialists", "control", "next"] as const;
const FLOW = ["welcome", ...STEPS] as const;
type Step = (typeof FLOW)[number];
const LAST = FLOW.length - 1;
/** Leaving pills fade out before the shared ones move. */
const PILL_EXIT_MS = 140;

function reducedMotion() {
  return window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
}

/**
 * The first-run NyxBot intro: a greeting for first-timers, a light, skippable
 * interest picker, three short screens on how NyxBot and specialists work,
 * then one-click next steps ranked by the answers. Finishing or skipping
 * saves the answers once.
 */
export function FirstRunIntro({
  open,
  suspended = false,
  state,
  onOpenChange,
  onReturnHome,
  onStart,
  onTour,
}: {
  readonly open: boolean;
  /** Hide the dialog during a panel visit while keeping the intro session. */
  readonly suspended?: boolean;
  readonly state: AssistantOnboarding;
  readonly onOpenChange: (open: boolean) => void;
  /** Restore Home focus on dismissal only, leaving tours and new chats alone. */
  readonly onReturnHome?: () => void;
  /** Close the intro and send the step's prompt to NyxBot. */
  readonly onStart: (step: NextStep) => void;
  /** Close the intro and start the on-screen tour. */
  readonly onTour?: () => void;
}) {
  useUiTranslation();
  const save = useSaveOnboarding();
  const displayName = useAuthStore((auth) => auth.user?.display_name);
  const [index, setIndex] = useState(0);
  const [topics, setTopics] = useState<readonly string[]>(() => state.profile?.topics ?? []);
  const [workStyle, setWorkStyle] = useState<string | null>(() => state.profile?.work_style ?? null);
  // The audience the topic list shows; it follows `workStyle` once leaving
  // pills have faded, while the choice itself is selected at once.
  const [audience, setAudience] = useState<string>(() => state.profile?.work_style ?? "solo");
  const [nextSteps, setNextSteps] = useState<readonly NextStep[] | null>(null);
  const [exiting, setExiting] = useState<ReadonlySet<string>>(() => new Set());
  const styleSwitch = useRef<number | undefined>(undefined);
  const saved = useRef<string | undefined>(undefined);
  const openedAt = useRef(0);
  const body = useRef<HTMLDivElement>(null);
  const dismissed = useRef(false);
  const moved = useRef(false);
  const step: Step = FLOW[index] ?? "interests";

  useEffect(() => {
    if (!open) return;
    dismissed.current = false;
    saved.current = undefined;
    openedAt.current = Date.now();
    setIndex(0);
    setNextSteps(null);
    setTopics(state.profile?.topics ?? []);
    setWorkStyle(state.profile?.work_style ?? null);
    setAudience(state.profile?.work_style ?? "solo");
    void capture({ name: "ui.dialog_opened", props: { dialog_id: "nyxbot_intro", entry_point: "first_run" } });
    // Only a fresh open resets the intro; later state refreshes keep progress.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  // Keep focus inside the intro when the focused control leaves with its step.
  useEffect(() => {
    if (!moved.current) return;
    body.current?.focus({ preventScroll: true });
  }, [index]);

  // Saves when the answers differ from the last save, so revisiting a step
  // and changing a pick after reaching the end is kept too.
  function persist(outcome: "completed" | "skipped") {
    const answers = { outcome, topics, work_style: workStyle };
    const key = JSON.stringify(answers);
    if (saved.current === key) return Promise.resolve(undefined);
    saved.current = key;
    return save.mutateAsync(answers).catch(() => {
      // Retried on the next visit: the server still shows the intro.
      saved.current = undefined;
      return undefined;
    });
  }

  function skip() {
    dismissed.current = true;
    void capture({
      name: "ui.dialog_abandoned",
      props: { dialog_id: "nyxbot_intro", final_step: index, duration_ms: Date.now() - openedAt.current },
    });
    // Closing a replay early keeps an earlier completion.
    const finished = index === LAST || state.profile?.outcome === "completed";
    void persist(finished ? "completed" : "skipped");
    onOpenChange(false);
  }

  function goTo(target: number) {
    if (target < 0 || target > LAST || target === index) return;
    moved.current = true;
    setIndex(target);
    if (target === LAST) {
      // The current suggestions show at once; the save refreshes them.
      void persist("completed").then((result) => {
        if (result) setNextSteps(result.recommendations);
      });
    }
  }

  function next() {
    if (index >= LAST) return;
    void capture({
      name: "ui.dialog_step_completed",
      props: { dialog_id: "nyxbot_intro", step: index, total_steps: FLOW.length },
    });
    goTo(index + 1);
  }

  function back() {
    if (index > 0 && FLOW[index - 1] !== "welcome") goTo(index - 1);
  }

  function start(nextStep: NextStep) {
    void persist("completed");
    onOpenChange(false);
    onStart(nextStep);
  }

  function tour() {
    void persist("completed");
    onOpenChange(false);
    onTour?.();
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (event.target instanceof HTMLSelectElement || event.altKey || event.metaKey || event.ctrlKey) return;
    if (event.key === "ArrowRight" && index < LAST) {
      event.preventDefault();
      next();
    } else if (event.key === "ArrowLeft") {
      event.preventDefault();
      back();
    }
  }

  // Topics follow who NyxBot is for; personal topics until that is chosen.
  const offered = new Set(topicsFor(state.topics, audience).map((topic) => topic.id));

  // Switching audience runs in order: pills that leave fade out in place,
  // then the shared pills glide to their new places and new ones fade in.
  function chooseWorkStyle(id: string) {
    const next = workStyle === id ? null : id;
    const nextAudience = next ?? "solo";
    const kept = new Set(topicsFor(state.topics, nextAudience).map((topic) => topic.id));
    setWorkStyle(next);
    setTopics((current) => current.filter((topic) => kept.has(topic)));
    const apply = () => {
      styleSwitch.current = undefined;
      setExiting(new Set());
      setAudience(nextAudience);
    };
    window.clearTimeout(styleSwitch.current);
    const leaving = new Set([...offered].filter((topic) => !kept.has(topic)));
    if (!leaving.size || reducedMotion()) {
      apply();
      return;
    }
    setExiting(leaving);
    styleSwitch.current = window.setTimeout(apply, PILL_EXIT_MS);
  }
  useEffect(() => () => window.clearTimeout(styleSwitch.current), []);

  function toggleTopic(id: string) {
    setTopics((current) =>
      current.includes(id) ? current.filter((topic) => topic !== id) : [...current, id],
    );
  }

  if (suspended) return null;

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? onOpenChange(true) : skip())}>
      <DialogContent
        className="md:max-w-[40rem] md:p-0 md:pt-0"
        onKeyDown={onKeyDown}
        onCloseAutoFocus={(event) => {
          if (!dismissed.current || !onReturnHome) return;
          event.preventDefault();
          onReturnHome();
        }}
      >
        <div className="flex min-h-0 flex-1 flex-col md:min-h-[43.125rem]">
          {step === "welcome" ? null : (
            <Progress
              index={(STEPS as readonly string[]).indexOf(step)}
              onSelect={(position) => goTo(FLOW.indexOf(STEPS[position] ?? "interests"))}
            />
          )}
          <div
            key={step}
            ref={body}
            tabIndex={-1}
            className="flex-1 space-y-4 outline-none px-0 pt-4 pb-2 animate-in fade-in-0 slide-in-from-right-3 duration-300 motion-reduce:animate-none md:px-6"
          >
            {step === "welcome" ? (
              <Welcome greeting={nyxBotGreeting(displayName)} onStart={next} onSkip={skip} />
            ) : step === "interests" ? (
              <StepHeading
                title={translateUi("Let's set NyxBot up for you")}
                description={translateUi("Tell us who it's for and what it should help with. We'll tailor your first suggestions and NyxBot will remember. You can skip this.")}
              >
                <Overline>{translateUi("Who is it for?")}</Overline>
                <ChoiceGrid
                  label={translateUi("Who is it for")}
                  choices={state.work_styles}
                  selected={workStyle ? [workStyle] : []}
                  onToggle={chooseWorkStyle}
                />
                <Overline>{translateUi("What should it help with?")}</Overline>
                <ChoiceGrid
                  label={translateUi("Topics")}
                  choices={state.topics}
                  shown={offered}
                  exiting={exiting}
                  selected={topics}
                  onToggle={toggleTopic}
                  multi
                />
              </StepHeading>
            ) : step === "chief" ? (
              <StepHeading
                title={translateUi("Meet NyxBot, your chief of staff")}
                description={translateUi("Ask in plain words. NyxBot works across the apps you connect, keeps track of what matters and remembers how you like things done.")}
              >
                <LiveReplay
                  kind="chief-of-staff"
                  topics={topics}
                  label={translateUi("Example: the owner asks NyxBot a question about their day and NyxBot answers from their connected apps.")}
                />
                <Points
                  items={[
                    translateUi("Chat here, on your phone, or in Telegram, Slack and other chat apps."),
                    translateUi("It uses only the services you connect, through NyxID."),
                  ]}
                />
              </StepHeading>
            ) : step === "specialists" ? (
              <StepHeading
                title={translateUi("Specialists: experts with one job")}
                description={translateUi("Think of specialists as people who are great at one thing. Give each a fixed role and scope, so it does that job better than anyone. Work with them directly, or let NyxBot hand them the work.")}
              >
                <LiveReplay
                  kind="specialists"
                  label={translateUi("Example: the owner asks for urgent issues; NyxBot hands the job to the Research specialist, which reports back, and NyxBot answers.")}
                />
                <Points
                  items={[
                    translateUi("A role and scope you set: only the services and access you grant."),
                    translateUi("Chat with one directly, ask NyxBot to delegate, or put several in a crew."),
                  ]}
                />
              </StepHeading>
            ) : step === "control" ? (
              <StepHeading
                title={translateUi("You stay in control")}
                description={translateUi("NyxBot asks before it does anything sensitive. You choose how often it asks, and you can change it any time in NyxBot settings.")}
              >
                <LiveReplay
                  kind="control"
                  label={translateUi("Example: the owner asks NyxBot to delete an agent key; NyxBot shows a confirmation card, the owner allows it, and NyxBot finishes the deletion.")}
                />
                <AccessModesPreview />
              </StepHeading>
            ) : (
              <StepHeading
                title={translateUi("Pick your first step")}
                description={translateUi("One click and NyxBot takes it from there. These stay on your home page until you're done with them. New here? Take a quick tour of the screen first.")}
              >
                <NextStepCards steps={nextSteps ?? state.recommendations} onStart={start} />
              </StepHeading>
            )}
          </div>
          {step === "welcome" ? null : (
          <div className="mt-auto flex flex-wrap items-center gap-2 border-t border-border/50 py-3 pb-[max(0.75rem,env(safe-area-inset-bottom))] md:px-6">
            {index < LAST ? (
              <Button variant="ghost" size="sm" onClick={skip}>{translateUi("Skip intro")}</Button>
            ) : null}
            <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-2">
              {index > 0 && index < LAST && FLOW[index - 1] !== "welcome" ? (
                <Button variant="outline" size="sm" onClick={back}>{translateUi("Back")}</Button>
              ) : null}
              {index < LAST ? (
                <Button variant="primary" size="sm" onClick={next}>
                  {step === "interests" ? (topics.length || workStyle ? translateUi("Continue") : translateUi("Continue without picking")) : translateUi("Next")}
                </Button>
              ) : (
                <>
                  <Button variant="outline" size="sm" onClick={skip}>{translateUi("Explore on my own")}</Button>
                  {onTour ? (
                    <Button variant="primary" size="sm" onClick={tour}>{translateUi("Show me around")}</Button>
                  ) : null}
                </>
              )}
            </div>
          </div>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** The greeting a first-timer sees before any question. */
function Welcome({
  greeting,
  onStart,
  onSkip,
}: {
  readonly greeting: string;
  readonly onStart: () => void;
  readonly onSkip: () => void;
}) {
  useUiTranslation();
  const points = [
    { icon: Sparkles, text: translateUi("A chief of staff that works across your apps") },
    { icon: UsersRound, text: translateUi("Specialists with one job each, under your rules") },
    { icon: ShieldCheck, text: translateUi("Nothing sensitive happens without your say-so") },
  ];
  return (
    <div className="flex min-h-full flex-col items-center justify-center gap-6 pb-10 text-center md:pb-16">
      <LanguageSelect className="self-start" />
      <div className="relative animate-in fade-in-0 zoom-in-90 duration-500 ease-out motion-reduce:animate-none">
        <span
          aria-hidden="true"
          className="absolute inset-0 -m-3 rounded-full bg-nyx-500/15 blur-md motion-safe:animate-pulse"
        />
        <AgentAvatar agent={{ id: "nyxbot", name: "NyxBot", kind: "nyxbot" }} size="xl" className="relative h-16 w-16" />
      </div>
      <div
        className="max-w-md space-y-2 animate-in fade-in-0 slide-in-from-bottom-2 duration-500 fill-mode-both motion-reduce:animate-none"
        style={{ animationDelay: "120ms" }}
      >
        <DialogTitle className="type-compact-page-title text-foreground [overflow-wrap:anywhere] sm:type-page-title">
          {greeting}
        </DialogTitle>
        <DialogDescription className="text-14 text-muted-foreground">{translateUi("I'm NyxBot, your personal chief of staff. Give me a minute and I'll show you how we'll work together.")}</DialogDescription>
      </div>
      <GroupedList className="w-full max-w-sm text-left">
        {points.map(({ icon: Icon, text }, position) => (
          <GroupedRow
            key={text}
            leading={<Icon />}
            title={text}
            className="animate-in fade-in-0 slide-in-from-bottom-1 duration-400 fill-mode-both motion-reduce:animate-none"
            style={{ animationDelay: `${260 + position * 90}ms` }}
          />
        ))}
      </GroupedList>
      <div
        className="flex flex-col items-center gap-2 animate-in fade-in-0 duration-500 fill-mode-both motion-reduce:animate-none"
        style={{ animationDelay: "560ms" }}
      >
        <Button variant="primary" onClick={onStart}>{translateUi("Let's get started")}</Button>
        <Button variant="ghost" size="sm" onClick={onSkip}>{translateUi("Skip for now")}</Button>
      </div>
    </div>
  );
}

const STEP_LABELS: Readonly<Record<(typeof STEPS)[number], string>> = {
  interests: "Your picks",
  chief: "Chief of staff",
  specialists: "Specialists",
  control: "You stay in control",
  next: "First steps",
};

/** Every step is a target: click a bar to jump there. */
function Progress({
  index,
  onSelect,
}: {
  readonly index: number;
  readonly onSelect: (position: number) => void;
}) {
  useUiTranslation();
  return (
    <nav aria-label={translateUi("Intro steps")} className="-mx-0.75 flex items-center pt-1 md:mx-0 md:px-5.25 md:pt-4">
      {STEPS.map((step, position) => (
        <button
          key={step}
          type="button"
          title={translateUi(STEP_LABELS[step])}
          aria-label={translateUi("Step {{value1}} of {{value2}}: {{value3}}", { value1: position + 1, value2: STEPS.length, value3: translateUi(STEP_LABELS[step]) })}
          aria-current={position === index ? "step" : undefined}
          onClick={() => onSelect(position)}
          data-icon-button=""
          className="group flex items-center justify-center rounded-full px-0.75 py-2 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-input-focus"
        >
          <span
            aria-hidden="true"
            className={cn(
              "block h-1 rounded-full transition-all duration-300 motion-reduce:transition-none",
              position === index
                ? "w-6 bg-foreground"
                : position < index
                  ? "w-3 bg-muted-foreground group-hover:w-4 group-hover:bg-foreground"
                  : "w-3 bg-overlay-strong group-hover:w-4 group-hover:bg-muted-foreground",
            )}
          />
        </button>
      ))}
    </nav>
  );
}

function StepHeading({
  title,
  description,
  children,
}: {
  readonly title: string;
  readonly description: string;
  readonly children: ReactNode;
}) {
  useUiTranslation();
  return (
    <>
      <div className="space-y-1 pr-8 md:pr-6">
        <DialogTitle className="type-card-title text-foreground">{title}</DialogTitle>
        <DialogDescription className="text-14 text-muted-foreground">
          {description}
        </DialogDescription>
      </div>
      {children}
    </>
  );
}

function Points({ items }: { readonly items: readonly string[] }) {
  useUiTranslation();
  return (
    <ul className="space-y-1.5">
      {items.map((item) => (
        <li key={item} className="flex gap-2 text-14 text-muted-foreground">
          <Check aria-hidden="true" className="mt-0.5 size-3.5 shrink-0 text-success" />
          {item}
        </li>
      ))}
    </ul>
  );
}

/**
 * Pills in a stable order. With `shown`, only those pills render; `exiting`
 * pills fade out in place first. Pills that stay glide to their new places
 * (measured against the list, so the dialog's own entrance cannot skew it),
 * and new pills fade in one after another.
 */
function ChoiceGrid({
  label,
  choices,
  shown,
  exiting,
  selected,
  onToggle,
  multi,
}: {
  readonly label: string;
  readonly choices: readonly OnboardingChoice[];
  readonly shown?: ReadonlySet<string>;
  readonly exiting?: ReadonlySet<string>;
  readonly selected: readonly string[];
  readonly onToggle: (id: string) => void;
  readonly multi?: boolean;
}) {
  const { i18n } = useUiTranslation();
  const visible = shown ? choices.filter((choice) => shown.has(choice.id)) : choices;
  const nodes = useRef(new Map<string, HTMLElement>());
  const places = useRef(new Map<string, { x: number; y: number }>());
  const layoutKey = visible.map((choice) => choice.id).join(",");
  useLayoutEffect(() => {
    const animate = !reducedMotion();
    const next = new Map<string, { x: number; y: number }>();
    for (const [id, node] of nodes.current) {
      const place = { x: node.offsetLeft, y: node.offsetTop };
      next.set(id, place);
      const previous = places.current.get(id);
      if (!animate || !previous || (previous.x === place.x && previous.y === place.y)) continue;
      node.style.transition = "none";
      node.style.transform = `translate(${previous.x - place.x}px, ${previous.y - place.y}px)`;
      requestAnimationFrame(() => {
        node.style.transition = "transform 280ms cubic-bezier(0.2, 0, 0, 1)";
        node.style.transform = "";
      });
    }
    places.current = next;
  }, [layoutKey]);
  return (
    <div role={multi ? "group" : "radiogroup"} aria-label={label} className="relative flex flex-wrap gap-2">
      {visible.map((choice, position) => {
        const active = selected.includes(choice.id);
        const leaving = exiting?.has(choice.id) ?? false;
        return (
          <span
            key={choice.id}
            ref={(node) => {
              if (node) nodes.current.set(choice.id, node);
              else nodes.current.delete(choice.id);
            }}
            className="inline-flex max-w-full animate-in fade-in-0 zoom-in-95 duration-200 ease-out fill-mode-both motion-reduce:animate-none"
            style={{ animationDelay: `${shown ? 60 + position * 20 : 0}ms` }}
          >
            <button
              type="button"
              role={multi ? "checkbox" : "radio"}
              aria-checked={active}
              disabled={leaving}
              onClick={() => onToggle(choice.id)}
              className={cn(
                "inline-flex max-w-full items-center gap-2 rounded-full border py-1 pr-3 pl-1 text-left type-row-title transition-[background-color,border-color,opacity,transform] duration-150 active:scale-95 motion-reduce:transition-none motion-reduce:active:scale-100",
                "focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-input-focus",
                leaving && "scale-95 opacity-0",
                active
                  ? "border-input-focus bg-overlay-strong text-foreground"
                  : "border-hairline text-muted-foreground hover:border-hairline-strong hover:bg-overlay hover:text-foreground",
              )}
            >
              <ChoiceIcon name={choice.icon} active={active} />
              <span className="min-w-0 break-words">{onboardingText(i18n.resolvedLanguage, choice.label)}</span>
              {active ? <Check aria-hidden="true" className="size-3" /> : null}
            </button>
          </span>
        );
      })}
    </div>
  );
}

/** The next-step cards' icon tile, sized for a chip. */
function ChoiceIcon({ name, active }: { readonly name: string; readonly active: boolean }) {
  useUiTranslation();
  return (
    <span
      aria-hidden="true"
      className={cn(
        "flex h-6 w-6 shrink-0 items-center justify-center rounded-full border bg-overlay transition-colors motion-reduce:transition-none",
        active ? "border-hairline-strong text-foreground" : "border-hairline text-muted-foreground",
      )}
    >
      <OnboardingIcon name={name} className="size-3.5" />
    </span>
  );
}

function Overline({ children }: { readonly children: ReactNode }) {
  useUiTranslation();
  return (
    <p className="pt-1 type-group-label uppercase tracking-[0.125em] text-text-tertiary">{children}</p>
  );
}

/** Topics offered to a work style; topics without a list are offered to all. */
function topicsFor(topics: readonly OnboardingChoice[], style: string): readonly OnboardingChoice[] {
  return topics.filter((topic) => !topic.work_styles || topic.work_styles.includes(style));
}
