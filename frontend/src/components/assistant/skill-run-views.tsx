import { useEffect, useState } from "react";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import {
  skillActionErrorMessage,
  useSkillCardAction,
  useSkillRunAction,
  type SkillCardActionKind,
  type SkillRunActionKind,
} from "@/hooks/use-skill-runs";
import {
  cardOutcomeText,
  formatElapsed,
  runStaleText,
  stepOutcomeText,
  stepReasonText,
  waitText,
} from "@/lib/assistant/skill-run-copy";
import type { SkillCard, SkillRun, SkillRunStepRecord } from "@/schemas/assistant-skill-runs";
import { SkillRunChecklist, type SkillRunStep, type SkillRunStepStatus } from "./skill-run-checklist";
import { SkillTemplateCard } from "./skill-template-card";

/** At most this many alternatives show beside the main suggestion. */
export const MAX_ALTERNATIVES = 2;

/**
 * A line for an answer the record's own state does not already show: another
 * open run, a full queue or a record that changed since it was pressed
 * (nothing moved in either), or a Resume or Retry refused as stale. A card
 * that answers `stale` explains itself (its out-of-date footer), so only a
 * Resume or Retry refused as stale gets the run's reason.
 */
function answerNotice(
  target: "card" | "run",
  outcome: string | undefined,
  reason?: string | null,
): string | undefined {
  if (outcome === "run_open") return cardOutcomeText("run_open");
  if (outcome === "changed") return translateUi("This changed. Check the latest state and try again.");
  if (outcome === "queue_full") {
    return translateUi("This chat has too much queued work right now. Try again once the agent has caught up.");
  }
  if (outcome === "stale" && target === "run") return runStaleText(reason || "unknown");
  return undefined;
}

/**
 * One proposal under the reply that made it: the main card in full and up to
 * two alternatives in brief. Start, Add & start, Not now and Refresh are
 * offered only as the server allows (`actions`).
 */
export function SkillProposalView({
  conversationId,
  cards,
}: {
  readonly conversationId: string | undefined;
  readonly cards: readonly SkillCard[];
}) {
  const { t } = useUiTranslation();
  const action = useSkillCardAction();
  const [main, ...rest] = cards;
  if (!main) return null;
  const alternatives = rest.slice(0, MAX_ALTERNATIVES);
  const press = (card: SkillCard, kind: SkillCardActionKind) => () =>
    action.mutate({ conversationId, cardId: card.id, action: kind, revision: card.revision });
  // A click's state shows only on its own card in its own conversation.
  const forCard = (card: SkillCard) =>
    action.variables?.cardId === card.id && action.variables.conversationId === conversationId;
  const render = (card: SkillCard, compact: boolean) => (
    <SkillTemplateCard
      key={card.id}
      label={compact ? t("Another option") : t("Suggested skill")}
      name={card.skill.name}
      version={card.skill.version}
      // NyxBot pins skills only: a combined skill shows Uses badges on its steps.
      kind="skill"
      outline={{
        overview: card.outline.overview,
        steps: card.outline.steps.map((step) => ({
          id: step.id,
          title: step.title,
          text: step.text,
          uses: step.uses ? { name: step.uses.name, version: step.uses.version } : null,
          asks_you: step.asks_you,
        })),
        needs: card.outline.needs,
        produces: card.outline.produces,
      }}
      needsAttach={card.start_mode === "add_and_start"}
      state={card.status}
      outcome={card.outcome}
      reason={card.reason}
      refreshPending={card.refresh_pending}
      compact={compact || undefined}
      expandable={compact}
      blocked={card.start_blocked ? t("Finish or stop the current skill first.") : null}
      busy={action.isPending && forCard(card)}
      error={action.isError && forCard(card) ? skillActionErrorMessage(action.error, "card") : null}
      notice={action.isSuccess && forCard(card) ? answerNotice("card", action.data.outcome) : null}
      onStart={card.actions.start ? press(card, "start") : undefined}
      onDismiss={card.actions.dismiss ? press(card, "dismiss") : undefined}
      onRefresh={card.actions.refresh ? press(card, "refresh") : undefined}
    />
  );
  return (
    <div role="group" aria-label={t("Suggested skills")} className="space-y-2">
      {render(main, false)}
      {alternatives.length ? (
        <div className="space-y-2">
          <p className="type-group-label px-1 text-text-tertiary">{t("Other options")}</p>
          {alternatives.map((card) => render(card, true))}
        </div>
      ) : null}
    </div>
  );
}

const STEP_STATUS: Record<SkillRunStepRecord["state"], SkillRunStepStatus> = {
  to_do: "pending",
  running: "running",
  waiting: "needs_you",
  paused: "paused",
  done: "done",
  skipped: "skipped",
  failed: "failed",
  cancelled: "cancelled",
  unknown: "pending",
};

/**
 * The running step's elapsed time since it last became running
 * (`running_since`), so it survives a reload and restarts on Resume. An older
 * server sends no such time: then it counts from when this page first saw
 * the step running. The clock ticks once a second while the run is open.
 */
function useElapsed(run: SkillRun): string | undefined {
  const running = run.steps.find((step) => step.state === "running");
  const since = running?.running_since ? Date.parse(running.running_since) : Number.NaN;
  const key = running ? `${run.id}:${running.id}:${String(run.attempts)}:${running.running_since ?? ""}` : undefined;
  const open = run.state === "running" || run.state === "waiting" || run.state === "paused";
  const [now, setNow] = useState(() => Date.now());
  const [observed, setObserved] = useState(() => ({ key, at: now }));
  if (observed.key !== key) setObserved({ key, at: now });
  useEffect(() => {
    if (!open) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [open]);
  if (!key || observed.key !== key) return undefined;
  return formatElapsed(Math.max(0, now - (Number.isFinite(since) ? since : observed.at)));
}

/**
 * A run's checklist under the reply of the turn that started it. Each
 * waiting step points at what it waits for by ID; Stop, Resume and Retry
 * follow the server's `actions`.
 */
export function SkillRunView({
  conversationId,
  run,
  onShowWait,
}: {
  readonly conversationId: string | undefined;
  readonly run: SkillRun;
  /** Bring the action card or approval with this ID into view. */
  readonly onShowWait?: (kind: "acknowledgement" | "approval", id: string) => void;
}) {
  const { t } = useUiTranslation();
  const action = useSkillRunAction();
  const elapsed = useElapsed(run);
  const press = (kind: SkillRunActionKind) => () =>
    action.mutate({ conversationId, runId: run.id, action: kind, revision: run.revision });
  // A click's state shows only on its own run in its own conversation.
  const forRun = action.variables?.runId === run.id && action.variables.conversationId === conversationId;
  const steps: SkillRunStep[] = run.steps.map((step) => {
    const status = STEP_STATUS[step.state];
    const wait = step.wait && status === "needs_you"
      ? (() => {
          const { kind, id } = step.wait;
          const target = (kind === "acknowledgement" || kind === "approval") && id ? { kind, id } : undefined;
          return {
            text: waitText(kind),
            actionLabel: target?.kind === "acknowledgement"
              ? t("Show the action card")
              : target?.kind === "approval" ? t("Show the approval") : undefined,
            onShow: target && onShowWait ? () => onShowWait(target.kind, target.id) : undefined,
          };
        })()
      : null;
    const outcome = step.outcome && (status === "failed" || status === "cancelled")
      ? [stepOutcomeText(step.outcome.code), stepReasonText(step.outcome.reason)].filter(Boolean).join(" ")
      : null;
    return {
      id: step.id,
      title: step.title,
      status,
      uses: step.uses ? { name: step.uses.name, version: step.uses.version } : null,
      detail: step.detail,
      outcome,
      wait,
    };
  });
  const notices = [
    runStaleText(run.stale),
    run.resume_pending ? t("Queued. It continues as soon as the agent is free.") : undefined,
    action.isSuccess && forRun
      ? answerNotice("run", action.data.outcome, action.data.reason)
      : undefined,
  ].filter((notice): notice is string => Boolean(notice));
  return (
    <SkillRunChecklist
      name={run.skill.name}
      version={run.skill.version}
      kind="skill"
      state={run.state}
      steps={steps}
      elapsed={elapsed}
      busy={action.isPending && forRun}
      notices={[...new Set(notices)]}
      error={action.isError && forRun ? skillActionErrorMessage(action.error, "run") : null}
      onStop={run.actions.stop ? press("stop") : undefined}
      onResume={run.actions.resume ? press("resume") : undefined}
      onRetry={run.actions.retry ? press("retry") : undefined}
    />
  );
}
