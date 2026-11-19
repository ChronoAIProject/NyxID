import type { TranslationValues } from "../../i18n/translate";
import type { SkillAction, SkillRunStep } from "./assistantSkillTypes";

/** The app's `t` from `useAppLanguage`; every phrase here is a catalog key. */
export type Translate = (phrase: string, values?: TranslationValues) => string;

/**
 * Translated copy for skill cards and runs (#2331). The server sends fixed
 * codes only; every known code has its own sentence and unknown codes fall
 * back to a neutral one, so a newer server never shows a raw code.
 */
export function cardOutcomeText(t: Translate, code: string | null | undefined): string | undefined {
  switch (code) {
    case undefined:
    case null:
    case "":
      return undefined;
    case "stopped": return t("The start was stopped.");
    case "start_lost": return t("The start was interrupted before it began.");
    case "unavailable": return t("Skill cards are not available here right now.");
    case "agent_unavailable": return t("This agent is no longer available.");
    case "turn_failed": return t("The turn that was starting this skill failed.");
    case "turn_lost": return t("The turn that was starting this skill was interrupted.");
    case "pin_changed": return t("The agent now uses another version of this skill.");
    case "pin_removed": return t("This skill is no longer attached to the agent.");
    case "pin_disabled": return t("This skill is turned off for the agent.");
    case "unreadable": return t("This skill's package could not be read.");
    case "access_lost": return t("You no longer have access to this skill.");
    case "outline_changed": return t("This skill's steps changed since it was suggested.");
    case "attach_declined": return t("Adding the skill was declined.");
    case "attach_expired": return t("The request to add the skill expired.");
    case "attach_not_started": return t("The agent did not ask to add the skill.");
    case "attach_selection_mismatch": return t("The agent asked to add a different set of skills.");
    case "attach_failed": return t("Adding the skill failed.");
    case "run_open": return t("Another skill run is already open in this chat.");
    default: return t("This suggestion can no longer start.");
  }
}

/** Why a run can no longer continue as it was (`stale`). */
export function runStaleText(t: Translate, code: string | null | undefined): string | undefined {
  switch (code) {
    case undefined:
    case null:
    case "":
      return undefined;
    case "agent_unavailable":
    case "pin_changed":
    case "pin_removed":
    case "pin_disabled":
    case "unreadable":
    case "access_lost":
    case "outline_changed":
      return cardOutcomeText(t, code);
    default:
      return t("This run can no longer continue as it was.");
  }
}

/** Why a step ended as failed or cancelled, with a known server reason. */
export function stepOutcomeText(t: Translate, outcome: NonNullable<SkillRunStep["outcome"]>): string {
  const base = (() => {
    switch (outcome.code) {
      case "declined": return t("You declined what this step needed.");
      case "expired": return t("What this step needed expired.");
      case "turn_failed": return t("The agent's turn failed during this step.");
      case "turn_lost": return t("The agent's turn was interrupted during this step.");
      case "stopped": return t("Stopped.");
      case "agent_unavailable": return t("This agent is no longer available.");
      case "reported_failed": return t("The agent reported that this step failed.");
      case "pin_changed": return t("The agent now uses another version of this skill.");
      case "pin_removed": return t("This skill is no longer attached to the agent.");
      case "pin_disabled": return t("This skill is turned off for the agent.");
      default: return t("This step ended.");
    }
  })();
  return outcome.reason === "approval_wait_timed_out"
    ? t("{{outcome}} The approval was still pending when the turn ended.", { outcome: base })
    : base;
}

/** What a waiting step waits for. */
export function waitText(t: Translate, kind: string): string {
  switch (kind) {
    case "acknowledgement": return t("Waiting for you to decide the action card.");
    case "approval": return t("Waiting for your approval.");
    case "connect_link": return t("Waiting for you to finish the connection link.");
    case "question": return t("Waiting for your answer.");
    default: return t("Waiting for you.");
  }
}

/** A step's state as words (labels and announcements, never colour alone). */
export function stepStateText(t: Translate, state: SkillRunStep["state"]): string {
  switch (state) {
    case "running": return t("Running");
    case "waiting": return t("Needs you");
    case "paused": return t("Paused");
    case "done": return t("Done");
    case "skipped": return t("Skipped");
    case "failed": return t("Failed");
    case "cancelled": return t("Cancelled");
    default: return t("Not started");
  }
}

/** A human skill action, as a system line in the transcript. */
export function skillActionText(t: Translate, line: { kind: SkillAction["kind"]; name?: string }): string {
  const name = line.name;
  switch (line.kind) {
    case "started":
      return name ? t("You started {{name}}.", { name }) : t("You started a suggested skill.");
    case "attach_requested":
      return name
        ? t("You chose Add & start for {{name}}.", { name })
        : t("You chose Add & start for a suggested skill.");
    case "refresh_requested":
      return name
        ? t("You asked for an updated suggestion for {{name}}.", { name })
        : t("You asked for an updated skill suggestion.");
    case "resumed":
      return name ? t("You resumed {{name}}.", { name }) : t("You resumed a skill run.");
    case "retried":
      return name ? t("You retried {{name}}.", { name }) : t("You retried a skill run.");
    default:
      return t("You acted on a skill.");
  }
}

/** `m:ss` (or `h:mm:ss`) for a running step's elapsed time. */
export function formatElapsed(milliseconds: number): string {
  const total = Math.max(0, Math.floor(milliseconds / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = String(total % 60).padStart(2, "0");
  return hours ? `${hours}:${String(minutes).padStart(2, "0")}:${seconds}` : `${minutes}:${seconds}`;
}
