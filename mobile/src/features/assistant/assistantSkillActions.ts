import { isApiError } from "../../lib/api/ApiError";
import { cardOutcomeText, runStaleText, type Translate } from "./assistantSkillCopy";

/**
 * Idempotency keys for skill presses (#2331): one key per press. A press
 * that failed on the network keeps its key, so pressing the same button again
 * retries that same request; any answer from the server ends it.
 */
export class SkillPressKeys {
  private readonly retained = new Map<string, { key: string; revision: number }>();
  private readonly newKey: () => string;

  constructor(newKey: () => string) {
    this.newKey = newKey;
  }

  /** The key for a press on `slot` (one action on one card or run). */
  claim(slot: string, revision: number): { key: string; revision: number } {
    const kept = this.retained.get(slot);
    if (kept) return kept;
    const press = { key: this.newKey(), revision };
    this.retained.set(slot, press);
    return press;
  }

  /** A server answer ends the press; a network failure keeps its key. */
  settle(slot: string, error?: unknown) {
    if (!isNetworkFailure(error)) this.retained.delete(slot);
  }
}

export function isNetworkFailure(error: unknown): boolean {
  return isApiError(error) && error.statusCode === 0;
}

/** A translated message for a failed skill action. */
export function skillActionErrorText(
  t: Translate,
  error: unknown,
  target: "card" | "run",
): string {
  if (isNetworkFailure(error)) return t("Couldn't reach NyxID. Try again.");
  if (isApiError(error)) {
    if (error.statusCode === 403)
      return t("Skill cards are not available for your account in this conversation.");
    if (error.statusCode === 503 && error.errorKey === "security_readiness_unavailable")
      return t("NyxID is finishing an update. Try again in a minute.");
    if (error.statusCode === 409)
      return target === "card"
        ? t("This skill card is closed.")
        : t("This skill run changed. Check its latest state.");
  }
  return t("Couldn't update the skill. Try again.");
}

/**
 * An answer worth a line (others already show as the record's state):
 * another open run, a full queue (nothing changed), or a Resume or Retry
 * refused as stale. A card that answers `stale` explains itself in its
 * out-of-date footer, so it gets no line.
 */
export function skillAnswerText(
  t: Translate,
  target: "card" | "run",
  outcome: string,
  reason?: string | null,
): string | undefined {
  if (outcome === "run_open") return cardOutcomeText(t, "run_open");
  if (outcome === "changed") return t("This changed. Check the latest state and try again.");
  if (outcome === "queue_full")
    return t("This chat has too much queued work right now. Try again once the agent has caught up.");
  if (outcome === "stale" && target === "run") return runStaleText(t, reason || "unknown");
  return undefined;
}
