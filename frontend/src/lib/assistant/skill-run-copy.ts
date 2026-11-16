import { translateUi } from "@/i18n/use-ui-translation";
import type { SkillActionLine } from "@/lib/assistant/chat-types";

/**
 * Translated copy for skill cards and runs (#2331). The server sends fixed
 * codes only; every known code has its own sentence and unknown codes fall
 * back to a neutral one, so a newer server never shows a raw code.
 */

/** Why a card is stale or why it left an in-flight state. */
export function cardOutcomeText(code: string | null | undefined): string | undefined {
  switch (code) {
    case undefined:
    case null:
    case "":
      return undefined;
    case "stopped": return translateUi("The start was stopped.");
    case "start_lost": return translateUi("The start was interrupted before it began.");
    case "unavailable": return translateUi("Skill cards are not available here right now.");
    case "agent_unavailable": return translateUi("This agent is no longer available.");
    case "turn_failed": return translateUi("The turn that was starting this skill failed.");
    case "turn_lost": return translateUi("The turn that was starting this skill was interrupted.");
    case "pin_changed": return translateUi("The agent now uses another version of this skill.");
    case "pin_removed": return translateUi("This skill is no longer attached to the agent.");
    case "pin_disabled": return translateUi("This skill is turned off for the agent.");
    case "unreadable": return translateUi("This skill's package could not be read.");
    case "access_lost": return translateUi("You no longer have access to this skill.");
    case "outline_changed": return translateUi("This skill's steps changed since it was suggested.");
    case "attach_declined": return translateUi("Adding the skill was declined.");
    case "attach_expired": return translateUi("The request to add the skill expired.");
    case "attach_not_started": return translateUi("The agent did not ask to add the skill.");
    case "attach_selection_mismatch": return translateUi("The agent asked to add a different set of skills.");
    case "attach_failed": return translateUi("Adding the skill failed.");
    case "run_open": return translateUi("Another skill run is already open in this chat.");
    default: return translateUi("This suggestion can no longer start.");
  }
}

/** Why a run can no longer continue as it was (`stale`). */
export function runStaleText(code: string | null | undefined): string | undefined {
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
      return cardOutcomeText(code);
    default:
      return translateUi("This run can no longer continue as it was.");
  }
}

/** Why a step ended as failed or cancelled. */
export function stepOutcomeText(code: string): string {
  switch (code) {
    case "declined": return translateUi("You declined what this step needed.");
    case "expired": return translateUi("What this step needed expired.");
    case "turn_failed": return translateUi("The agent's turn failed during this step.");
    case "turn_lost": return translateUi("The agent's turn was interrupted during this step.");
    case "stopped": return translateUi("Stopped.");
    case "agent_unavailable": return translateUi("This agent is no longer available.");
    case "reported_failed": return translateUi("The agent reported that this step failed.");
    case "pin_changed": return translateUi("The agent now uses another version of this skill.");
    case "pin_removed": return translateUi("This skill is no longer attached to the agent.");
    case "pin_disabled": return translateUi("This skill is turned off for the agent.");
    default: return translateUi("This step ended.");
  }
}

/** Server reason codes worth a sentence; others are not shown. */
export function stepReasonText(reason: string | null | undefined): string | undefined {
  if (reason === "approval_wait_timed_out") {
    return translateUi("The approval was still pending when the turn ended.");
  }
  return undefined;
}

/** What a waiting step waits for. */
export function waitText(kind: string): string {
  switch (kind) {
    case "acknowledgement": return translateUi("Waiting for you to decide the action card.");
    case "approval": return translateUi("Waiting for your approval.");
    case "connect_link": return translateUi("Waiting for you to finish the connection link.");
    case "question": return translateUi("Waiting for your answer.");
    default: return translateUi("Waiting for you.");
  }
}

/** A human skill action, as a system line in the transcript. */
export function skillActionText(line: SkillActionLine): string {
  const name = line.name;
  switch (line.kind) {
    case "started":
      return name ? translateUi("You started {{name}}.", { name }) : translateUi("You started a suggested skill.");
    case "attach_requested":
      return name
        ? translateUi("You chose Add & start for {{name}}.", { name })
        : translateUi("You chose Add & start for a suggested skill.");
    case "refresh_requested":
      return name
        ? translateUi("You asked for an updated suggestion for {{name}}.", { name })
        : translateUi("You asked for an updated skill suggestion.");
    case "resumed":
      return name ? translateUi("You resumed {{name}}.", { name }) : translateUi("You resumed a skill run.");
    case "retried":
      return name ? translateUi("You retried {{name}}.", { name }) : translateUi("You retried a skill run.");
    default:
      return translateUi("You acted on a skill.");
  }
}

/** The fixed neutral event lines the server writes for these actions. */
export const NEUTRAL_SKILL_EVENT_LINES: readonly string[] = [
  "Started a suggested skill from its card.",
  "Add & start: adding a suggested skill to this agent, then starting it.",
  "Asked for a refreshed skill suggestion.",
  "Resumed a skill run.",
  "Retried a skill run.",
];

/** `m:ss` (or `h:mm:ss`) for a running step's elapsed time. */
export function formatElapsed(milliseconds: number): string {
  const total = Math.max(0, Math.floor(milliseconds / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = String(total % 60).padStart(2, "0");
  return hours ? `${hours}:${String(minutes).padStart(2, "0")}:${seconds}` : `${minutes}:${seconds}`;
}
