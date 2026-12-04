import { stepStateText, type Translate } from "./assistantSkillCopy";
import type { SkillRun } from "./assistantSkillTypes";

const OPEN = new Set<SkillRun["state"]>(["running", "waiting", "paused"]);

/** The step the run is on: a running, waiting or paused step, else the next to-do one. */
export function currentStepIndex(run: SkillRun): number {
  const live = run.steps.findIndex((step) =>
    ["running", "waiting", "paused"].includes(step.state),
  );
  if (live !== -1) return live;
  return OPEN.has(run.state)
    ? run.steps.findIndex((step) => step.state === "to_do")
    : -1;
}

/** Heading and step label, from the server's run state. */
export function runLabels(
  t: Translate,
  run: SkillRun,
): { heading: string; label: string } {
  const total = run.steps.length;
  const current = currentStepIndex(run);
  const failed = run.steps.findIndex((step) => step.state === "failed");
  const cancelled = run.steps.findIndex((step) => step.state === "cancelled");
  const heading = {
    running: t("Running skill"),
    waiting: t("Waiting for you"),
    paused: t("Paused"),
    done: t("Done"),
    failed: t("Failed"),
    cancelled: t("Stopped"),
    unknown: t("Skill run"),
  }[run.state];
  if (run.state === "done")
    return { heading, label: t("Finished · {{count}} steps", { count: total }) };
  if (run.state === "failed" && failed !== -1)
    return {
      heading,
      label: t("Step {{current}} of {{total}} failed", { current: failed + 1, total }),
    };
  if (run.state === "cancelled") {
    const at =
      cancelled !== -1
        ? cancelled
        : Math.max(0, run.steps.findIndex((step) => step.state === "to_do"));
    return {
      heading,
      label: t("Stopped at step {{current}} of {{total}}", { current: at + 1, total }),
    };
  }
  if (current !== -1)
    return {
      heading,
      label: t("Step {{current}} of {{total}}", { current: current + 1, total }),
    };
  return { heading, label: t("{{count}} steps", { count: total }) };
}

/**
 * What a screen reader hears when the run moves: the current step and its
 * state, never a detail update or the elapsed time.
 */
export function runAnnouncement(t: Translate, run: SkillRun): string {
  const { label } = runLabels(t, run);
  const step = run.steps[currentStepIndex(run)];
  return step && OPEN.has(run.state)
    ? t("{{name}}: {{label}}, {{title}}. {{state}}.", {
        name: run.skill.name,
        label,
        title: step.title,
        state: stepStateText(t, step.state),
      })
    : t("{{name}}: {{label}}.", { name: run.skill.name, label });
}
