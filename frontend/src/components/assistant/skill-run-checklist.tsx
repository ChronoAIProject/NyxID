import { Ban, Check, Circle, Loader2, MessageCircleQuestion, Pause, SkipForward, X } from "lucide-react";
import { CARD_ACTION_FOCUS, STATUS_CARD_MAX_W } from "@/lib/assistant/banner";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { cn } from "@/lib/utils";

export type SkillRunStepStatus =
  | "pending"
  | "running"
  | "needs_you"
  | "paused"
  | "done"
  | "failed"
  | "skipped"
  | "cancelled";

/** The run as the server derives it; `unknown` for a state this client does not know. */
export type SkillRunState = "running" | "waiting" | "paused" | "done" | "failed" | "cancelled" | "unknown";

/** A step of the skill a running step uses, shown one level deep. */
export interface SkillRunSubstep {
  readonly id: string;
  readonly title: string;
  readonly status: SkillRunStepStatus;
}

/** What a waiting step waits for, and how to get to it. */
export interface SkillRunStepWait {
  /** Translated: what the step waits for. */
  readonly text: string;
  /** Translated button label when the item is on screen (an action card or approval). */
  readonly actionLabel?: string;
  readonly onShow?: () => void;
}

export interface SkillRunStep {
  readonly id: string;
  readonly title: string;
  readonly status: SkillRunStepStatus;
  readonly uses?: { readonly name: string; readonly version: string } | null;
  /** What the step is doing now, what it produced, or what it needs from you. */
  readonly detail?: string | null;
  /** The used skill's own steps, read when this step starts. */
  readonly substeps?: readonly SkillRunSubstep[];
  /** Translated: why the step failed or was cancelled. */
  readonly outcome?: string | null;
  readonly wait?: SkillRunStepWait | null;
}

export interface SkillRunChecklistProps {
  readonly name: string;
  readonly version: string;
  readonly kind: "skill" | "skillset";
  readonly steps: readonly SkillRunStep[];
  /** The run's state from the server; without it the state is read from the steps. */
  readonly state?: SkillRunState;
  /** Elapsed time of the running step, already formatted. */
  readonly elapsed?: string;
  readonly onStop?: () => void;
  readonly onResume?: () => void;
  readonly onRetry?: () => void;
  /** An action on this run is in flight. */
  readonly busy?: boolean;
  /** Translated notes: why it cannot continue, a queued resume, the last answer. */
  readonly notices?: readonly string[];
  /** A translated failure of the last action on this run. */
  readonly error?: string | null;
}

const ICON = "size-3.5 shrink-0";

function StepIcon({ status, small = false }: { readonly status: SkillRunStepStatus; readonly small?: boolean }) {
  const { t } = useUiTranslation();
  const size = small ? "size-3 shrink-0" : ICON;
  switch (status) {
    case "running":
      return (
        <Loader2
          aria-label={t("Running")}
          className={cn(size, "text-nyx-secondary-400 motion-safe:animate-spin")}
        />
      );
    case "done":
      return <Check aria-label={t("Done")} className={cn(size, "text-success")} />;
    case "needs_you":
      return <MessageCircleQuestion aria-label={t("Needs you")} className={cn(size, "text-warning")} />;
    case "paused":
      return <Pause aria-label={t("Paused")} className={cn(size, "text-muted-foreground")} />;
    case "failed":
      return <X aria-label={t("Failed")} className={cn(size, "text-destructive")} />;
    case "cancelled":
      return <Ban aria-label={t("Cancelled")} className={cn(size, "text-text-tertiary")} />;
    case "skipped":
      return <SkipForward aria-label={t("Skipped")} className={cn(size, "text-text-tertiary")} />;
    case "pending":
    default:
      return <Circle aria-label={t("Not started")} className={cn(size, "text-text-tertiary/60")} />;
  }
}

const LIVE: readonly SkillRunStepStatus[] = ["running", "needs_you", "paused"];

/**
 * The step the run is on: a running, waiting or paused step, else the next
 * pending one. With no live step, a failed or cancelled step means the run
 * stopped there; `-1` when the run has ended.
 */
function currentStep(steps: readonly SkillRunStep[]): number {
  const live = steps.findIndex((step) => LIVE.includes(step.status));
  if (live !== -1) return live;
  if (steps.some((step) => step.status === "failed" || step.status === "cancelled")) return -1;
  return steps.findIndex((step) => step.status === "pending");
}

/** The run's state read from its steps, for callers without a server state. */
function derivedState(steps: readonly SkillRunStep[]): SkillRunState {
  const current = currentStep(steps);
  if (current !== -1) {
    const status = steps[current]?.status;
    return status === "needs_you" ? "waiting" : status === "paused" ? "paused" : "running";
  }
  if (steps.some((step) => step.status === "failed")) return "failed";
  if (steps.some((step) => step.status === "cancelled")) return "cancelled";
  return "done";
}

/**
 * The live checklist of a skill run: the skill's own Approach steps, with the
 * current one marked. Titles come from the skill's outline; details are the
 * agent's short progress notes, shown as plain text. It shows progress only:
 * confirmations still arrive as their own cards, and the wait points at them.
 * One polite live region announces step changes, never detail updates or the
 * elapsed time.
 */
export function SkillRunChecklist({
  name,
  version,
  kind,
  steps,
  state,
  elapsed,
  onStop,
  onResume,
  onRetry,
  busy = false,
  notices = [],
  error = null,
}: SkillRunChecklistProps) {
  const { t } = useUiTranslation();
  const legacy = state === undefined;
  // Without a server state the run reads as it always has: a failed step
  // stops it, a later live step carries on.
  const runState: SkillRunState = state ?? derivedState(steps);
  const done = steps.filter((step) => step.status === "done" || step.status === "skipped").length;
  const current = currentStep(steps);
  const failed = steps.findIndex((step) => step.status === "failed");
  const cancelled = steps.findIndex((step) => step.status === "cancelled");
  const ended = runState === "done" || runState === "failed" || runState === "cancelled";
  const active = current === -1 ? undefined : steps[current];
  const total = steps.length;
  const heading = (() => {
    switch (runState) {
      case "running":
        return kind === "skillset" ? t("Running skillset") : t("Running skill");
      case "waiting":
        return legacy ? (kind === "skillset" ? t("Running skillset") : t("Running skill")) : t("Waiting for you");
      case "paused":
        return t("Paused");
      case "done":
        return t("Done");
      case "failed":
        return legacy ? t("Stopped") : t("Failed");
      case "cancelled":
        return t("Stopped");
      case "unknown":
        return t("Skill run");
    }
  })();
  const label = (() => {
    if (runState === "done") return t("Finished · {{count}} steps", { count: total });
    if (runState === "failed" && failed !== -1) {
      return t("Step {{current}} of {{total}} failed", { current: failed + 1, total });
    }
    if (runState === "cancelled") {
      const at = cancelled !== -1 ? cancelled : Math.max(0, steps.findIndex((step) => step.status === "pending"));
      return t("Stopped at step {{current}} of {{total}}", { current: at + 1, total });
    }
    if (current !== -1) return t("Step {{current}} of {{total}}", { current: current + 1, total });
    return t("{{count}} steps", { count: total });
  })();
  const stepWord = (status: SkillRunStepStatus) => {
    switch (status) {
      case "running": return t("Running");
      case "needs_you": return t("Needs you");
      case "paused": return t("Paused");
      case "done": return t("Done");
      case "failed": return t("Failed");
      case "skipped": return t("Skipped");
      case "cancelled": return t("Cancelled");
      case "pending": return t("Not started");
    }
  };
  // What a screen reader hears: the step and its state, not its detail.
  const announcement = active && !ended
    ? t("{{name}}: {{label}}, {{title}}. {{state}}.", { name, label, title: active.title, state: stepWord(active.status) })
    : t("{{name}}: {{label}}.", { name, label });
  const stopped = runState === "failed" || runState === "cancelled";
  // Without a server state, Stop shows while the run is still going.
  const showStop = Boolean(onStop) && (!legacy || !ended);
  return (
    <section
      aria-label={t("{{name}} run", { name })}
      className={`${STATUS_CARD_MAX_W} space-y-3 rounded-xl border border-border/50 bg-card p-4`}
    >
      <p role="status" aria-live="polite" className="sr-only">
        {announcement}
      </p>
      <div className="space-y-2">
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0 space-y-1">
            <p className="type-group-label uppercase tracking-[1.5px] text-text-tertiary">{heading}</p>
            <p className="type-card-title break-words text-foreground">
              {name} <span className="font-mono font-normal text-text-tertiary">{version}</span>
            </p>
          </div>
          <span
            data-testid="skill-run-label"
            className={cn("type-secondary shrink-0 pt-0.5", stopped ? "text-destructive" : "text-muted-foreground")}
          >
            {label}
            {active?.status === "running" && elapsed ? ` · ${elapsed}` : ""}
          </span>
        </div>
        <div
          role="progressbar"
          aria-label={t("Steps done")}
          aria-valuemin={0}
          aria-valuemax={total}
          aria-valuenow={done}
          className="h-1 overflow-hidden rounded-full bg-overlay"
        >
          <div
            className={cn(
              "h-full rounded-full transition-[width] duration-500 motion-reduce:transition-none",
              stopped ? "bg-destructive" : runState === "done" ? "bg-success" : "nyx-gradient-vivid",
            )}
            style={{ width: `${total ? (done / total) * 100 : 0}%` }}
          />
        </div>
      </div>

      <ol aria-label={t("Steps")} className="space-y-1">
        {steps.map((step) => {
          const live = step.status === "running";
          const asking = step.status === "needs_you";
          return (
            <li
              key={step.id}
              aria-current={live || asking ? "step" : undefined}
              className={cn(
                "flex gap-2.5 rounded-lg px-2 py-1.5",
                live && "bg-overlay/50",
                asking && "bg-warning/[0.06]",
              )}
            >
              <span className="mt-[3px]">
                <StepIcon status={step.status} />
              </span>
              <div className="min-w-0 flex-1 space-y-1">
                <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                  <span
                    className={cn(
                      "type-row-title break-words",
                      live
                        ? "skill-step-shimmer"
                        : step.status === "pending" || step.status === "cancelled"
                          ? "text-text-tertiary"
                          : "text-foreground",
                    )}
                  >
                    {step.title}
                  </span>
                  {asking ? <Badge variant="warning">{t("Needs you")}</Badge> : null}
                  {step.status === "paused" ? <Badge variant="secondary">{t("Paused")}</Badge> : null}
                  {step.uses ? (
                    <span className="type-secondary font-mono text-text-tertiary">{step.uses.name}</span>
                  ) : null}
                </div>
                {step.detail ? (
                  <p className={cn("type-secondary break-words", asking ? "text-foreground" : "text-muted-foreground")}>
                    {step.detail}
                  </p>
                ) : null}
                {step.wait ? (
                  <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span className="type-secondary text-foreground">{step.wait.text}</span>
                    {step.wait.onShow && step.wait.actionLabel ? (
                      <Button size="sm" variant="link" className={`${CARD_ACTION_FOCUS} h-auto p-0`} onClick={step.wait.onShow}>
                        {step.wait.actionLabel}
                      </Button>
                    ) : null}
                  </div>
                ) : null}
                {step.outcome ? (
                  <p
                    className={cn(
                      "type-secondary break-words",
                      step.status === "failed" ? "text-destructive" : "text-text-tertiary",
                    )}
                  >
                    {step.outcome}
                  </p>
                ) : null}
                {(live || asking) && step.substeps?.length ? (
                  <ul aria-label={t("{{name}} steps", { name: step.uses?.name ?? step.title })} className="space-y-1 border-l border-hairline py-0.5 pl-2.5">
                    {step.substeps.map((substep) => (
                      <li key={substep.id} className="flex min-w-0 items-center gap-1.5">
                        <StepIcon status={substep.status} small />
                        <span
                          className={cn(
                            "type-secondary min-w-0 break-words",
                            substep.status === "running"
                              ? "skill-step-shimmer"
                              : substep.status === "pending"
                                ? "text-text-tertiary"
                                : "text-muted-foreground",
                          )}
                        >
                          {substep.title}
                        </span>
                      </li>
                    ))}
                  </ul>
                ) : null}
              </div>
            </li>
          );
        })}
      </ol>

      {notices.map((notice) => (
        <p key={notice} className="type-secondary break-words text-muted-foreground">
          {notice}
        </p>
      ))}
      {error ? (
        <p role="alert" className="type-secondary break-words text-destructive">
          {error}
        </p>
      ) : null}
      {showStop || onResume || onRetry ? (
        <div className="flex justify-end gap-2">
          {showStop ? (
            <Button className={CARD_ACTION_FOCUS} size="sm" variant="outline" disabled={busy} onClick={onStop}>
              {t("Stop")}
            </Button>
          ) : null}
          {onResume ? (
            <Button className={CARD_ACTION_FOCUS} size="sm" variant="primary" disabled={busy} onClick={onResume}>
              {t("Resume")}
            </Button>
          ) : null}
          {onRetry ? (
            <Button className={CARD_ACTION_FOCUS} size="sm" variant="primary" disabled={busy} onClick={onRetry}>
              {t("Retry")}
            </Button>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}
